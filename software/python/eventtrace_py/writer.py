"""A streaming, cycle-buffered encoder for docs/formats.md's trace format, version 4, and the level form of waits
above it, which turns a wait reported in every cycle it holds into the records that begin and end it."""

from __future__ import annotations

import hashlib
import json
from dataclasses import dataclass
from pathlib import Path

from .schema import Lifecycle, Role, TracedObject


MAGIC = b"UCBOET"
VERSION = 4
CYCLE_CODE = 0  # a record's code for a cycle marker
END_CODE = 1  # a record's code for the end of a wait
FIRST_SITE_CODE = 4  # the code of site 0's events; codes 2 and 3 are reserved
MAX_PAYLOAD = (1 << 32) - 1  # a chunk's payload length, as its 32-bit header field gives it
LAST_CYCLE = (1 << 64) - 2  # the last valid cycle, so that the cycle after any event's, where its effects hold, is one


def varint(value):
    """Encodes a non-negative integer as a varint: seven bits per byte, lowest first."""
    out = bytearray()
    while value >= 128:
        out.append((value & 127) | 128)
        value >>= 7
    out.append(value)
    return bytes(out)


@dataclass(frozen=True)
class _Site:
    """A registered site: its ID and fields; its event's name if its records begin waits; whether its event ends or
    creates its subject; and the names of the subject's fields its event assigns."""

    id: int
    fields: list
    blocking: str | None
    ends: bool
    creates: bool
    assigns: frozenset


@dataclass(frozen=True)
class _Record:
    """One encoded event: its site, its bytes, its subject as (object type, ID), the wait it reports as (event, bytes
    after its code), whether it ends or creates its subject, and whether it assigns a field of its subject."""

    site: int
    data: bytes
    subject: tuple | None
    wait: tuple | None
    ends: bool
    creates: bool
    assigns: bool


class _LevelWaits:
    """The level form: a model reports a wait in every cycle it holds, and this works out where each begins and ends.

    It takes complete cycles in increasing order. A wait's first report passes on as its begin, and its next reports
    are left out while it holds, unless an event of a cycle after its begin assigned a field of its subject: then the
    report is written as the wait's end and a new begin in the same cycle, so that no assignment is lost. A wait ends
    in the first cycle without its report; its subject's end ends it with no end record.
    """

    def __init__(self):
        """No open waits."""
        self._open = {}  # by wait: [subject, cycle of its begin, cycle of its last report]
        self._waiting = {}  # by subject: its open waits
        self._assigned = {}  # by subject with open waits: the last cycle an event assigned one of its fields

    def ends_before(self, cycle):
        """Removes the waits whose last report was before cycle - 1, and returns their ends, each (cycle, wait), in
        increasing order of cycle: each ends in the cycle after its last report, which had none."""
        gone = sorted((w[2] + 1, key) for key, w in self._open.items() if w[2] + 1 < cycle)
        for _, key in gone:
            self._forget(key)
        return [(end, key) for end, key in gone]

    def complete(self, cycle, records):
        """Takes the records of `cycle`, the next complete cycle, after `ends_before(cycle)`. Returns the waits that end
        in it and the records to write, in their order."""
        reported = {r.wait for r in records if r.wait is not None}
        ends = [key for key in self._open if key not in reported]
        for key in ends:
            self._forget(key)
        kept = []
        for r in records:
            wait = self._open.get(r.wait) if r.wait is not None else None
            if r.wait is None:
                kept.append(r)
            elif wait is None:
                self._open[r.wait] = [r.subject, cycle, cycle]
                self._waiting.setdefault(r.subject, set()).add(r.wait)
                kept.append(r)
            elif wait[2] < cycle:
                wait[2] = cycle
                if self._assigned.get(r.subject, -1) > wait[1]:
                    ends.append(r.wait)
                    wait[1] = cycle
                    kept.append(r)
        for r in kept:
            if r.subject in self._waiting and r.assigns:
                self._assigned[r.subject] = cycle
        for r in kept:
            if r.subject is not None and r.ends:
                for key in self._waiting.pop(r.subject, ()):
                    del self._open[key]
                self._assigned.pop(r.subject, None)
        return ends, kept

    def _forget(self, key):
        """Removes the open wait `key`, and its subject's last assignment once the subject has no open waits."""
        subject = self._open.pop(key)[0]
        waits = self._waiting[subject]
        waits.discard(key)
        if not waits:
            del self._waiting[subject]
            self._assigned.pop(subject, None)


class Writer:
    """Register all (source class, scope) pairs before opening a trace.

    TracedObject sources have model-owned IDs; other TraceSource instances emit
    subjectless events. The writer keeps no field state and checks none of the
    rules of objects' lives, which the model guarantees; it keeps only the objects
    created inside the recording window, the only ones whose events it writes.
    """

    def __init__(
        self,
        path,
        *,
        design,
        sources,
        chunk_bytes=1 << 20,
        ordered=True,
        windowed=False,
    ):
        """Writes the manifest of `sources`, (class, scope) pairs, and opens the trace.

        The manifest goes in the trace's folder, created if missing, as
        <design>.eventtrace.json, which makes the folder the run's bundle. The
        trace, plain ETBF, starts with its header. Its chunks are
        written once they reach `chunk_bytes`, at the end of a cycle. An `ordered` model records events in
        cycle order, so each event advances the writer to its cycle; one that is not
        records events ahead and calls advance(). A `windowed` writer starts with its
        recording window closed, and writes nothing until the model calls
        start_window(); without it, the window is open from the first cycle.
        Raises for a declaration it cannot record, such as a conflicting or
        duplicate one, a design name that is no file name, a `chunk_bytes` below
        1, or a path ending in .gz or .zst.
        """
        if not design or "/" in design:
            raise ValueError(f"design {design!r} must name a file, without a /")
        if not isinstance(chunk_bytes, int) or chunk_bytes < 1:
            raise ValueError(f"chunk_bytes {chunk_bytes!r} must be an integer of at least 1")
        self.path = Path(path)
        if self.path.suffix in (".gz", ".zst"):
            raise ValueError(
                f"{self.path}: the writer writes plain ETBF; compress the trace afterwards, "
                "or through a named pipe, instead"
            )
        self.manifest_path = self.path.parent / f"{design}.eventtrace.json"
        if self.path.absolute() == self.manifest_path.absolute():
            raise ValueError("trace and manifest paths must differ")
        self._sites = {}
        schemas, objects, enums = {}, {}, {}
        sites = []
        sources = list(sources)
        for cls, scope in sources:
            is_object = issubclass(cls, TracedObject)
            name = getattr(cls, "__eventtrace_name__", cls.__name__)
            if is_object:
                for f in cls.__eventtrace_fields__:
                    if f.schema.get("role", Role.PARENT.value) != Role.PARENT.value:
                        raise TypeError(f"{name}.{f.name}: an object's field may have only Role.PARENT")
                entry = {
                    "name": name,
                    "fields": [f.schema for f in cls.__eventtrace_fields__],
                }
                if name in objects and objects[name] != entry:
                    raise ValueError(f"conflicting object schema {name}")
                objects[name] = entry
            # The nested Events class's definition order, its bases first, gives the
            # sites' order; instances share sites.
            events = getattr(cls, "__eventtrace_events__", None)
            methods = {}
            for base in reversed(events.__mro__ if events else ()):
                methods.update(
                    {
                        n: v
                        for n, v in vars(base).items()
                        if hasattr(v, "__eventtrace_event__")
                    }
                )
            for method_name, method in methods.items():
                descriptor = method.__eventtrace_event__
                if descriptor.lifecycle and not is_object:
                    raise TypeError("lifecycle events require an object source")
                if descriptor.blocks and not is_object:
                    raise TypeError("a blocking event needs an object source, whose wait it begins")
                fields = descriptor.fields(cls)
                if sum(f.optional for f in fields) > 64:
                    raise ValueError("an event may have at most 64 optional fields")
                for f in fields:
                    if f.reference and f.reference not in [c for c, _ in sources]:
                        raise ValueError(
                            f"unregistered referenced type {f.reference.__name__}"
                        )
                    if f.enum:
                        variants = {v.name: v.value for v in f.enum}
                        if (
                            f.enum.__name__ in enums
                            and enums[f.enum.__name__] != variants
                        ):
                            raise ValueError(f"conflicting enum {f.enum.__name__}")
                        enums[f.enum.__name__] = variants
                event_name = name + "." + method_name
                # A field named after one of the subject's fields assigns it, and the role, a parent's, stays the
                # object field's. Of the event's own fields, at most one has a role, which fits the event.
                held = {f.name for f in getattr(cls, "__eventtrace_fields__", [])}
                roles = [f for f in fields if f.name not in held and "role" in f.schema]
                if len(roles) > 1:
                    raise TypeError(f"{event_name}: an event has at most one field with a role")
                for f in roles:
                    role = Role(f.schema["role"])
                    if role is Role.PARENT:
                        raise TypeError(f"{event_name}.{f.name}: Role.PARENT belongs on an object's field")
                    if role is Role.BLOCKED_BY and not descriptor.blocks:
                        raise TypeError(f"{event_name}.{f.name}: Role.BLOCKED_BY needs a blocking event, blocks=True")
                    if role is Role.ABORTED_BY and descriptor.lifecycle is not Lifecycle.ABORT:
                        raise TypeError(f"{event_name}.{f.name}: Role.ABORTED_BY needs an abort event")
                schema = {
                    "name": event_name,
                    "fields": [
                        {k: v for k, v in f.schema.items() if k != "role"} | {"assigns": True}
                        if f.name in held
                        else f.schema
                        for f in fields
                    ],
                }
                if is_object:
                    schema["subject"] = name
                if descriptor.lifecycle:
                    schema["lifecycle"] = descriptor.lifecycle.value
                if event_name in schemas and schemas[event_name] != schema:
                    raise ValueError(f"conflicting event schema {event_name}")
                schemas[event_name] = schema
                key = (cls, scope, descriptor)
                if key in self._sites:
                    raise ValueError(
                        f"duplicate source registration: {cls.__name__} {scope}"
                    )
                site_id = len(sites)
                # A blocking site keeps its event's name, which, with the record's subject and values, identifies the
                # wait it reports.
                self._sites[key] = _Site(
                    site_id,
                    fields,
                    event_name if descriptor.blocks else None,
                    descriptor.lifecycle in (Lifecycle.COMPLETE, Lifecycle.ABORT),
                    descriptor.lifecycle == Lifecycle.CREATE,
                    frozenset(f.name for f in fields if f.name in held),
                )
                code = descriptor.function.__code__
                site = {
                    "site_id": site_id,
                    "event_name": event_name,
                    "instance": scope,
                    "source": f"{code.co_filename}:{code.co_firstlineno}",
                }
                if descriptor.blocks:
                    site["blocks"] = True
                sites.append(site)
        # Object-only enums must be described even if no event currently carries them.
        for cls, _ in sources:
            for f in getattr(cls, "__eventtrace_fields__", []):
                if f.enum:
                    variants = {v.name: v.value for v in f.enum}
                    if f.enum.__name__ in enums and enums[f.enum.__name__] != variants:
                        raise ValueError(f"conflicting enum {f.enum.__name__}")
                    enums[f.enum.__name__] = variants
        # The recording window, from its first cycle to its last, both written; None until the model gives them. A
        # writer that is not windowed is open from the first cycle.
        self._window_start = None if windowed else 0
        self._window_stop = None
        self.manifest = {
            "events": [schemas[n] for n in sorted(schemas)],
            "objects": [objects[n] for n in sorted(objects)],
            "enums": [{"name": n, "values": enums[n]} for n in sorted(enums)],
            "sites": sites,
        }
        data = (json.dumps(self.manifest, indent=2, ensure_ascii=False) + "\n").encode()
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.manifest_path.write_bytes(data)
        digest = hashlib.sha256(data).digest()
        # Unbuffered, so that each write reaches the file whole or fails, and nothing is left to retry.
        self._out = self.path.open("wb", buffering=0)  # noqa: SIM115 -- Writer owns and closes the stream.
        self._pending = {}  # by cycle, the events of cycles not yet advanced past
        self._closed = False
        self._error = None  # the error that ended the trace, if any
        self._write(MAGIC + VERSION.to_bytes(2, "little") + digest)
        self._waterline = 0  # no event may be recorded before this cycle
        self._last_recorded = None  # the last cycle an event was recorded at
        self._ordered = ordered
        self._chunk = bytearray()  # complete cycles, after the first with cycle markers
        self._chunk_cycle = self._chunk_last = None
        self._last_written = None  # the last cycle written, in any chunk
        self._chunk_bytes = chunk_bytes
        self._level = _LevelWaits()
        # The encoder's open waits, by wait: the number of the event that began it, and its subject; each subject's
        # open waits; and the number of events written.
        self._waits = {}
        self._waiting = {}
        self._written = 0
        # The objects created inside the recording window, until they end: the trace holds only their events.
        self._recorded = set()
        self._window_ended = False  # whether the window's stop cycle is complete and its chunks written

    def _emit(self, source, descriptor, cycle, values):
        """Encodes one event of `source` and holds it with the events of its cycle.

        The cycle may be any at or after the last that the writer advanced to; the
        writer holds it until it advances past it. An ordered writer advances to each
        event's cycle. The event is checked whole before it is held.
        """
        self._check_open()
        cycle = self._cycle(cycle)
        if cycle < self._waterline:
            if self._ordered:
                raise ValueError(f"cycle {cycle} arrived after cycle {self._waterline}")
            raise ValueError(
                f"cycle {cycle} is before cycle {self._waterline}, "
                "which advance() was given"
            )
        key = type(source), getattr(source, "_eventtrace_scope", ""), descriptor
        if key not in self._sites:
            raise ValueError(
                f"unregistered trace source {type(source).__name__} in scope {key[1]!r}"
            )
        site = self._sites[key]
        # The code, the subject if the event has one, the mask of absent optional
        # fields if it has any, where bit j stands for its j-th optional field, and
        # the present values.
        code = varint(site.id + FIRST_SITE_CODE)
        data = bytearray(code)
        subject = None
        if isinstance(source, TracedObject):
            subject = type(source).__eventtrace_name__, source.trace_identity()
            data += varint(subject[1])
        encoded, absent, optional = bytearray(), 0, 0
        for f in site.fields:
            v = f.encode(values.get(f.name))
            if f.optional:
                if v is None:
                    absent |= 1 << optional
                optional += 1
            if v is not None:
                encoded.extend(varint(v))
        if optional:
            data += varint(absent)
        data += encoded
        # A blocking record's wait: its event, then its subject, mask, and values.
        wait = (site.blocking, bytes(data[len(code) :])) if site.blocking else None
        assigns = any(values.get(name) is not None for name in site.assigns)
        if self._ordered:
            self.advance(cycle)
        self._pending.setdefault(cycle, []).append(
            _Record(site.id, bytes(data), subject, wait, site.ends, site.creates, assigns)
        )
        self._last_recorded = cycle if self._last_recorded is None else max(self._last_recorded, cycle)

    def advance(self, cycle):
        """Declares that no event will be recorded before `cycle`.

        The writer then writes the cycles before it, which it held until now, and
        the ends of the waits that no longer hold in them. Raises for a cycle
        before the last one given.
        """
        self._check_open()
        cycle = self._cycle(cycle)
        if cycle < self._waterline:
            raise ValueError(
                f"advance() was given cycle {cycle} after cycle {self._waterline}"
            )
        self._complete(cycle)
        self._waterline = cycle

    def _complete(self, cycle):
        """Appends every cycle before `cycle`: the held ones, each after the ends of the cycles before it, then the
        ends of the cycles after the last held one. Once the window's stop cycle is complete, writes its chunks."""
        for c in sorted(c for c in self._pending if c < cycle):
            self._ends_before(c)
            # In site order, so that the first site to report a wait in a cycle begins it.
            records = self._keep_recorded(c, sorted(self._pending.pop(c), key=lambda r: r.site))
            ends, kept = self._level.complete(c, records)
            self._add_cycle(c, ends, kept)
        self._ends_before(cycle)
        stop = self._window_stop
        if stop is not None and stop < cycle and not self._window_ended:
            self._end_window(stop)

    def _keep_recorded(self, cycle, records):
        """Returns the records of `cycle` that the trace holds: none outside the recording window, and inside it those
        without a subject and those of the objects created inside it. An object created before the window is left out
        of the trace, as is the subject of an event that no create event made."""
        if not self._in_window(cycle):
            self._recorded.clear()
            return []
        for r in records:
            if r.creates:
                self._recorded.add(r.subject)
        kept = [r for r in records if r.subject is None or r.subject in self._recorded]
        # An object ended in this cycle exists in it, so its other events of the cycle are kept whatever their order.
        for r in kept:
            if r.ends:
                self._recorded.discard(r.subject)
        return kept

    def _ends_before(self, cycle):
        """Appends the ends that the level form finds before `cycle`, each in a cycle of its own ends."""
        ends = self._level.ends_before(cycle)
        for c in sorted({c for c, _ in ends}):
            self._add_cycle(c, [key for e, key in ends if e == c], [])

    @staticmethod
    def _cycle(cycle):
        """Returns `cycle`, raising unless it is an integer from 0 to LAST_CYCLE, as every cycle is."""
        if not isinstance(cycle, int) or isinstance(cycle, bool):
            raise TypeError("cycle must be an integer")
        if not 0 <= cycle <= LAST_CYCLE:
            raise ValueError(f"cycle {cycle} is outside the valid cycles, 0 to {LAST_CYCLE}")
        return cycle

    def _check_open(self):
        """Raises if the trace has ended, at close() or at an error."""
        if self._error is not None:
            raise ValueError(f"the trace ended at an error: {self._error}")
        if self._closed:
            raise ValueError("trace writer is closed")

    def start_window(self, cycle):
        """Opens the recording window at `cycle`, the first cycle it writes.

        Only a writer opened with `windowed=True` starts with its window closed, and
        the window opens once. Raises for a writer that is not windowed, a second
        start, a start after the window stopped, and a cycle before the waterline,
        which may already be written.
        """
        self._check_open()
        cycle = self._window_cycle("start_window", cycle)
        if self._window_stop is not None:
            raise ValueError("start_window(): the window has stopped, and never opens again")
        if self._window_start is not None:
            raise ValueError("start_window(): the window is already open")
        self._window_start = cycle

    def stop_window(self, cycle):
        """Closes the recording window after `cycle`, the last cycle it writes.

        The window never opens again. Raises for a window that has not started or
        has stopped, a cycle before the window's start, and a cycle before the
        waterline, which may already be written.
        """
        self._check_open()
        cycle = self._window_cycle("stop_window", cycle)
        if self._window_stop is not None:
            raise ValueError("stop_window(): the window has already stopped")
        if self._window_start is None:
            raise ValueError("stop_window(): the window has not started")
        if cycle < self._window_start:
            raise ValueError(f"stop_window({cycle}) is before the window's start, cycle {self._window_start}")
        self._window_stop = cycle

    def _window_cycle(self, call, cycle):
        """Returns `cycle`, given to `call`, raising unless it is a cycle the writer has not written yet."""
        cycle = self._cycle(cycle)
        if cycle < self._waterline:
            raise ValueError(f"{call}({cycle}) is before cycle {self._waterline}, which the writer may have written")
        return cycle

    def _add_cycle(self, cycle, ends, events):
        """Adds `cycle`, a later cycle than any added, with the waits `ends` ends and its `events`, which
        _keep_recorded chose, in site order, then recording order.

        The encoder ends the waits, begins the waits of the events from blocking sites, and ends its subjects' waits
        after an event that ends them; it writes what the recording window holds. Each end names its wait's begin by
        how many events back it is.
        """
        window = self._in_window(cycle)
        written = []
        for key in ends:
            wait = self._waits.pop(key, None)
            if wait is None:
                continue
            self._waiting[wait[1]].discard(key)
            if window:
                written.append(wait[0])
        payload = b"".join(varint(END_CODE) + varint(self._written - begin) for begin in sorted(written))
        # _keep_recorded left events only in the window's cycles, so each is written.
        for e in events:
            if e.wait is not None:
                self._waits[e.wait] = [self._written, e.subject]
                self._waiting.setdefault(e.subject, set()).add(e.wait)
            payload += e.data
            self._written += 1
        for e in events:
            if e.subject is not None and e.ends:
                for key in self._waiting.pop(e.subject, ()):
                    self._waits.pop(key, None)
        if window:
            self._append(cycle, payload)
            if self._window_stop is not None and cycle >= self._window_stop:
                self._write_chunk()

    def _in_window(self, cycle):
        """Whether the recording window holds `cycle`: from its first cycle through its last, both included."""
        start, stop = self._window_start, self._window_stop
        return start is not None and start <= cycle and (stop is None or cycle <= stop)

    def _append(self, cycle, payload):
        """Appends the records of `cycle`, if any, to the chunk.

        The chunk starts at its first cycle, and each later cycle follows a marker
        with its distance from the one before. A chunk that reaches its size is
        written. A cycle that would make the chunk's payload pass 4 GiB, the most
        its header can give, ends the trace after the chunk of the cycles before it.
        """
        if not payload:
            return
        marker = b""
        if self._chunk_cycle is not None:
            marker = varint(CYCLE_CODE) + varint(cycle - self._chunk_last)
        if len(self._chunk) + len(marker) + len(payload) > MAX_PAYLOAD:
            self._write_chunk()
            self._fail(
                ValueError(f"cycle {cycle} would make a chunk's payload pass 4 GiB, the most a chunk holds")
            )
        if self._chunk_cycle is None:
            self._chunk_cycle = cycle
        self._chunk += marker + payload
        self._chunk_last = self._last_written = cycle
        if len(self._chunk) >= self._chunk_bytes:
            self._write_chunk()

    def _write_chunk(self):
        """Writes the chunk, if it has records: its first cycle, length, and payload."""
        if self._chunk_cycle is None:
            return
        data = self._chunk_cycle.to_bytes(8, "little")
        data += len(self._chunk).to_bytes(4, "little") + self._chunk
        self._chunk = bytearray()
        self._chunk_cycle = self._chunk_last = None
        self._write(data)

    def _write_last(self, cycle):
        """Writes the trace's last cycle, `cycle`, as a final empty chunk, after the chunk being built, unless it is
        the last cycle written; nothing is written after it."""
        self._write_chunk()
        if self._last_written is None or cycle > self._last_written:
            self._write(cycle.to_bytes(8, "little") + bytes(4))
            self._last_written = cycle

    def _end_window(self, stop):
        """Ends the recording window, whose stop cycle `stop` is complete: writes its chunks and its last cycle."""
        self._window_ended = True
        self._write_last(stop)

    def _write(self, data):
        """Writes all of `data` to the file, ending the trace at the first error."""
        view = memoryview(data)
        try:
            while view:
                view = view[self._out.write(view) :]
        except OSError as error:
            self._fail(error)

    def _fail(self, error):
        """Ends the trace at `error`, an I/O error or a chunk too large, and raises it.

        The writer writes nothing more and retries nothing: the file keeps what was
        written, and the cycles held are dropped. Later calls raise, but close().
        """
        self._error = error
        self._closed = True
        self._pending.clear()
        try:
            self._out.close()
        except OSError:
            pass
        raise error

    def flush(self):
        """Writes the cycles that advance() has passed; the writer keeps the others.

        Does nothing after close(), and raises after an error ended the trace.
        """
        if self._error is not None:
            self._check_open()
        if not self._closed:
            self._write_chunk()
            self._out.flush()

    def close(self):
        """Writes every cycle held and closes the trace; a second call does nothing.

        The trace's last cycle is the later of the last recorded and the one before
        the last that advance() was given; a wait still open there is left open,
        and the trace ends with that cycle, as a final empty chunk, when it is after
        the last cycle written.
        """
        if not self._closed:
            try:
                last = self._last_recorded
                if self._waterline > 0:
                    last = max(last or 0, self._waterline - 1)
                if last is not None:
                    self._complete(last + 1)
                    if not self._window_ended and self._in_window(last):
                        self._write_last(last)
                self._write_chunk()
            finally:
                if not self._closed:
                    self._closed = True
                    self._out.close()

    def _abort(self):
        """Ends the trace abnormally: writes the cycles already appended, all before
        the waterline, and drops the cycles held."""
        if not self._closed:
            self._pending.clear()
            try:
                self._write_chunk()
            finally:
                if not self._closed:
                    self._closed = True
                    self._out.close()

    def __enter__(self):
        """Returns the writer, for a with block."""
        return self

    def __exit__(self, exc_type, *_):
        """Closes the trace when the block ends normally; ends it abnormally when the block raised."""
        if exc_type is None:
            self.close()
        else:
            self._abort()
