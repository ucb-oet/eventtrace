"""A streaming, cycle-buffered encoder for docs/formats.md's trace format, version 2."""

from __future__ import annotations

import gzip
import hashlib
import json
from pathlib import Path

from .schema import U64, Lifecycle, TracedObject, field


MAGIC = b"UCBOET"
VERSION = 2
CYCLE_CODE = 0  # a record's code for a cycle marker
FIRST_SITE_CODE = 4  # the code of site 0's events; codes 1 to 3 are reserved


def varint(value):
    """Encodes a non-negative integer as a varint: seven bits per byte, lowest first."""
    out = bytearray()
    while value >= 128:
        out.append((value & 127) | 128)
        value >>= 7
    out.append(value)
    return bytes(out)


class Writer:
    """Register all (source class, scope) pairs before opening a trace.

    TracedObject sources have model-owned IDs; other TraceSource instances emit
    subjectless events. No live-object or field-state store is maintained.
    """

    def __init__(
        self,
        path,
        *,
        design,
        sources,
        chunk_bytes=1 << 20,
        ordered=True,
    ):
        """Writes the manifest of `sources`, (class, scope) pairs, and opens the trace.

        The manifest goes in the trace's folder, created if missing, as
        <design>.eventtrace.json, which makes the folder the run's bundle. The
        trace, gzipped if `path` ends in .gz, starts with its header. Its chunks are
        written once they reach `chunk_bytes`, at the end of a cycle. An `ordered` model records events in
        cycle order, so each event advances the writer to its cycle; one that is not
        records events ahead and calls advance(). Raises for a declaration it cannot
        record, such as a conflicting or duplicate one, or a design name that is no
        file name.
        """
        if not design or "/" in design:
            raise ValueError(f"design {design!r} must name a file, without a /")
        self.path = Path(path)
        self.manifest_path = self.path.parent / f"{design}.eventtrace.json"
        if self.path.absolute() == self.manifest_path.absolute():
            raise ValueError("trace and manifest paths must differ")
        self._sites = {}
        schemas, objects, enums, counters = {}, {}, {}, {}
        sites = []
        sources = list(sources)
        for cls, scope in sources:
            is_object = issubclass(cls, TracedObject)
            name = getattr(cls, "__eventtrace_name__", cls.__name__)
            if is_object:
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
                schema = {
                    "name": event_name,
                    "fields": [
                        {k: v for k, v in f.schema.items() if k != "property"}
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
                values = [f for f in fields if f.counter]
                if values:
                    if len(values) != 1 or is_object:
                        raise TypeError(
                            "a counter event has one Counter field and no subject"
                        )
                    counters[event_name] = {
                        "event": event_name,
                        "value": values[0].name,
                        "keys": [
                            n
                            for n in descriptor.signature.parameters
                            if n not in ("self", "cycle", values[0].name)
                        ],
                    }
                key = (cls, scope, descriptor)
                if key in self._sites:
                    raise ValueError(
                        f"duplicate source registration: {cls.__name__} {scope}"
                    )
                site_id = len(sites)
                self._sites[key] = site_id, fields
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
        self.manifest = {
            "events": [schemas[n] for n in sorted(schemas)],
            "objects": [objects[n] for n in sorted(objects)],
            "enums": [{"name": n, "values": enums[n]} for n in sorted(enums)],
            "sites": sites,
        }
        if counters:
            self.manifest["counters"] = list(counters.values())
        data = (json.dumps(self.manifest, indent=2, ensure_ascii=False) + "\n").encode()
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.manifest_path.write_bytes(data)
        digest = hashlib.sha256(data).digest()
        self._out = (
            gzip.open(self.path, "wb")  # noqa: SIM115 -- Writer owns and closes the stream.
            if str(self.path).endswith(".gz")
            else self.path.open("wb")
        )
        try:
            self._out.write(MAGIC + VERSION.to_bytes(2, "little") + digest)
        except BaseException:
            self._out.close()
            raise
        self._pending = {}  # by cycle, the events of cycles not yet advanced past
        self._waterline = 0  # no event may be recorded before this cycle
        self._ordered = ordered
        self._chunk = bytearray()  # complete cycles, after the first with cycle markers
        self._chunk_cycle = self._chunk_last = None
        self._chunk_bytes = chunk_bytes
        self._closed = False
        self._cycle_field = field("cycle", U64)

    def _emit(self, source, descriptor, cycle, values):
        """Encodes one event of `source` and holds it with the events of its cycle.

        The cycle may be any at or after the last that the writer advanced to; the
        writer holds it until it advances past it. An ordered writer advances to each
        event's cycle. The event is checked whole before it is held.
        """
        if self._closed:
            raise ValueError("trace writer is closed")
        cycle = self._cycle_field.encode(cycle)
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
        site, fields = self._sites[key]
        if descriptor.lifecycle is Lifecycle.CREATE:
            for f in source.__eventtrace_fields__:
                if f.schema.get("property") == "const":
                    values[f.name] = getattr(source, f.name)
        # The code, the subject if the event has one, the mask of absent optional
        # fields if it has any, where bit j stands for its j-th optional field, and
        # the present values.
        data = bytearray(varint(site + FIRST_SITE_CODE))
        if isinstance(source, TracedObject):
            data += varint(source.trace_identity())
        encoded, absent, optional = bytearray(), 0, 0
        for f in fields:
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
        if self._ordered:
            self.advance(cycle)
        self._pending.setdefault(cycle, []).append((site, bytes(data)))

    def advance(self, cycle):
        """Declares that no event will be recorded before `cycle`.

        The writer then writes the cycles before it, which it held until now. Raises
        for a cycle before the last one given.
        """
        if self._closed:
            raise ValueError("trace writer is closed")
        cycle = self._cycle_field.encode(cycle)
        if cycle < self._waterline:
            raise ValueError(
                f"advance() was given cycle {cycle} after cycle {self._waterline}"
            )
        for c in sorted(c for c in self._pending if c < cycle):
            self._add_cycle(c, self._pending.pop(c))
        self._waterline = cycle

    def _add_cycle(self, cycle, events):
        """Adds the events of `cycle`, a later cycle than the chunk's, in site order.

        The chunk starts at its first cycle, and each later cycle follows a marker
        with its distance from the one before. A chunk that reaches its size is
        written.
        """
        if self._chunk_cycle is None:
            self._chunk_cycle = cycle
        else:
            self._chunk += varint(CYCLE_CODE) + varint(cycle - self._chunk_last)
        self._chunk_last = cycle
        events.sort(key=lambda e: e[0])
        self._chunk += b"".join(data for _, data in events)
        if len(self._chunk) >= self._chunk_bytes:
            self._write_chunk()

    def _write_chunk(self):
        """Writes the chunk, if it has events: its first cycle, length, and payload."""
        if self._chunk_cycle is None:
            return
        header = self._chunk_cycle.to_bytes(8, "little")
        header += len(self._chunk).to_bytes(4, "little")
        self._out.write(header + self._chunk)
        self._chunk.clear()
        self._chunk_cycle = self._chunk_last = None

    def flush(self):
        """Writes the cycles that advance() has passed; the writer keeps the others."""
        if not self._closed:
            self._write_chunk()
            self._out.flush()

    def close(self):
        """Writes every cycle held and closes the trace; a second call does nothing."""
        if not self._closed:
            try:
                for c in sorted(self._pending):
                    self._add_cycle(c, self._pending.pop(c))
                self._write_chunk()
            finally:
                self._closed = True
                self._out.close()

    def __enter__(self):
        """Returns the writer, for a with block."""
        return self

    def __exit__(self, *_):
        """Closes the trace, whether or not the block raised."""
        self.close()
