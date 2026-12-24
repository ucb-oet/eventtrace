from __future__ import annotations

import gzip
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from enum import IntEnum
from pathlib import Path
from typing import Annotated

from eventtrace_py import (
    I64,
    U32,
    U64,
    Events,
    Extra,
    Field,
    Id,
    Identity,
    Lifecycle,
    Role,
    TracedObject,
    TraceSource,
    Writer,
    event,
    object_type,
)


class Location(IntEnum):
    Fetch = 0
    S1 = 1
    Execute = 2


@object_type(name="instruction")
class Instruction(TracedObject):
    id: Identity[U64]
    pc: Field[U32]
    location: Extra[Location]

    def __init__(self, id, pc, writer=None, scope="core"):
        self.id, self.pc = id, pc
        self.bind_trace(writer, scope=scope)
        self.extractions = 0

    @property
    def bits(self) -> Field[U32]:
        self.extractions += 1
        return 0x13

    class et(Events):
        @event(lifecycle=Lifecycle.CREATE, location=Location.Fetch)
        def fetch(self, cycle: int, pc: U32, bits: U32): ...

        @event(location=Location.S1)
        def enter_s1(self, cycle: int): ...

        @event
        def issue(self, cycle: int, location: Location = Location.Execute): ...

        @event(blocks=True)
        def blocked(
            self,
            cycle: int,
            by: Annotated[Id[Instruction] | None, Role.BLOCKED_BY] = None,
        ): ...

        @event
        def sample(self, cycle: int, value: I64, flag: bool): ...

        @event(lifecycle=Lifecycle.COMPLETE)
        def complete(self, cycle: int): ...

        @event(lifecycle=Lifecycle.ABORT)
        def abort(self, cycle: int): ...

    def fetch(self):
        """The model's own fetch, beside the fetch event."""
        return "fetched"


class Registers(TraceSource):
    class et(Events):
        @event
        def write(self, cycle: int, index: U32, value: U64): ...


@object_type(name="packet")
class Packet(TracedObject):
    id: Identity[U64]

    def __init__(self, id):
        self.id = id


@object_type(name="child")
class Child(TracedObject):
    id: Identity[U64]
    packet: Field[Annotated[Id[Packet], Role.PARENT]]

    def __init__(self, id, packet):
        self.id, self.packet = id, packet

    class et(Events):
        @event(lifecycle=Lifecycle.CREATE)
        def make(self, cycle: int, packet: Annotated[Id[Packet], Role.PARENT]): ...


@object_type(name="orphan")
class Orphan(TracedObject):
    id: Identity[U64]
    packet: Field[Annotated[Id[Packet], Role.PARENT]]

    class et(Events):
        @event(lifecycle=Lifecycle.CREATE)
        def make(self, cycle: int): ...


@object_type(name="fixed")
class Fixed(TracedObject):
    id: Identity[U64]
    pc: Field[U32]

    class et(Events):
        @event(pc=4)
        def go(self, cycle: int): ...


@object_type(name="uop")
class Uop(TracedObject):
    """An object whose stage, `phase`, is a number rather than an enum, and whose create event blocks."""

    id: Identity[U64]
    slot: Field[U32]
    phase: Extra[U32]

    def __init__(self, id, slot, writer):
        self.id, self.slot = id, slot
        self.bind_trace(writer, scope="core")

    class et(Events):
        @event(lifecycle=Lifecycle.CREATE, blocks=True)
        def make(self, cycle: int, slot: U32, cause: U32): ...

        @event
        def move(self, cycle: int, phase: U32): ...

        @event(blocks=True)
        def wait(self, cycle: int): ...

        @event(lifecycle=Lifecycle.COMPLETE)
        def done(self, cycle: int): ...


class Probe(TraceSource):
    class et(Events):
        @event
        def reading(self, cycle: int, value: U32, lane: U32 | None = None): ...


def chunk_cycles(trace):
    """The first cycle of each chunk of `trace`, which, written with a chunk size of 1, is each cycle's."""
    cycles, pos = [], 40
    while pos < len(trace):
        cycles.append(int.from_bytes(trace[pos : pos + 8], "little"))
        pos += 12 + int.from_bytes(trace[pos + 8 : pos + 12], "little")
    return cycles


class SDKTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.binary = os.environ.get("EVENTTRACE_BIN")

    def tearDown(self):
        self.temp.cleanup()

    def writer(self, name="run.etbf", **kwargs):
        return Writer(
            self.root / name,
            design="core",
            sources=[(Instruction, "core"), (Registers, "core")],
            **kwargs,
        )

    def fixture(self, name="run.etbf", **kwargs):
        writer = self.writer(name, **kwargs)
        a, b = Instruction(42, 0x100, writer), Instruction(900, 0x104, writer)
        a.et.fetch(1)
        b.et.fetch(1)  # same site and cycle, distinct caller-owned IDs
        a.et.enter_s1(2)
        a.et.issue(2)  # last transition defines the next cycle's interval
        b.et.blocked(2, by=a)
        a.et.sample(2, -(1 << 63), True)
        b.et.sample(2, (1 << 63) - 1, False)
        b.et.blocked(3)  # optional reference absent
        Registers().bind_trace(writer, scope="core").et.write(3, 7, 123)
        a.et.complete(4)
        b.et.abort(4)
        writer.close()
        self.assertEqual(a.extractions, 1)
        self.assertEqual(b.extractions, 1)
        return writer

    def test_manifest_includes_unexecuted_methods_and_exact_hash(self):
        writer = self.fixture()
        manifest = json.loads(writer.manifest_path.read_bytes())
        self.assertEqual(len(manifest["events"]), 8)
        self.assertEqual(manifest["objects"][0]["name"], "instruction")
        blocked = next(
            e for e in manifest["events"] if e["name"] == "instruction.blocked"
        )
        self.assertEqual(blocked["fields"][0]["role"], "blocked_by")
        self.assertTrue(blocked["fields"][0]["optional"])
        self.assertNotIn("assigns", blocked["fields"][0])
        events = {e["name"]: e for e in manifest["events"]}
        # Fields named after the subject's fields assign them, whether read from the object or given as a constant.
        self.assertEqual(
            [f.get("assigns") for f in events["instruction.fetch"]["fields"]], [True, True, True]
        )
        self.assertEqual(
            [f.get("assigns") for f in events["instruction.sample"]["fields"]], [None, None]
        )
        site = next(
            s for s in manifest["sites"] if s["event_name"] == "instruction.blocked"
        )
        self.assertEqual(
            set(site), {"site_id", "event_name", "instance", "source", "blocks"}
        )
        self.assertNotIn("counters", manifest)
        digest = hashlib.sha256(writer.manifest_path.read_bytes()).digest()
        self.assertEqual(writer.path.read_bytes()[:40], b"UCBOET\x04\x00" + digest)

    def test_disabled_methods_do_not_extract_fields(self):
        a = Instruction(42, 0x100)
        a.et.fetch(1)
        a.et.issue(2)
        self.assertEqual(a.extractions, 0)

    def test_invalid_calls_do_not_advance_writer(self):
        with self.writer() as writer:
            a = Instruction(1, 0x100, writer)
            a.et.fetch(1)
            if __debug__:  # the checks of values, which python -O skips
                with self.assertRaises(TypeError):
                    a.et.issue(99, location=2)
                with self.assertRaises(ValueError):
                    a.et.sample(99, 1 << 63, False)
                with self.assertRaises(TypeError):
                    a.et.sample(99, 0, 1)
            with self.assertRaises(ValueError):
                a.et.issue(-1)
            with self.assertRaises(ValueError):
                a.et.issue(1 << 64)
            # The last valid cycle is 2^64 - 2: an event's effects hold from the cycle after it.
            with self.assertRaises(ValueError):
                a.et.issue((1 << 64) - 1)
            with self.assertRaises(ValueError):
                writer.advance((1 << 64) - 1)
            with self.assertRaises(ValueError):
                Instruction(1, 4, writer, scope="other").et.fetch(99)
            a.et.issue(2)
            with self.assertRaises(ValueError):
                a.et.issue(1)
            with self.assertRaises(ValueError):
                writer.advance(1)
        with self.assertRaises(ValueError):
            a.et.complete(3)
        writer.close()

    def test_ordered_writer_writes_each_cycle_once_a_later_one_arrives(self):
        writer = self.writer(chunk_bytes=1)
        a = Instruction(1, 0x100, writer)
        a.et.fetch(1)
        header = len(writer.path.read_bytes())
        a.et.issue(2)  # cycle 1 is complete, and its one-event chunk is written
        writer.flush()
        self.assertGreater(len(writer.path.read_bytes()), header)
        writer.close()

    def test_events_ahead_of_cycle_order_are_written_in_order(self):
        if not self.binary:
            self.skipTest("set EVENTTRACE_BIN to read traces back")

        def record(name, ahead):
            writer = self.writer(name, chunk_bytes=8, ordered=not ahead)
            a, b = Instruction(1, 0x100, writer), Instruction(2, 0x104, writer)
            if ahead:  # each instruction's whole life at once, as a model that plans it
                a.et.fetch(1)
                a.et.issue(3)
                a.et.complete(6)
                writer.advance(2)
                b.et.fetch(2)
                b.et.issue(4)
                b.et.complete(5)
            else:
                a.et.fetch(1)
                b.et.fetch(2)
                a.et.issue(3)
                b.et.issue(4)
                b.et.complete(5)
                a.et.complete(6)
            writer.close()
            command = [self.binary, "dump", str(writer.manifest_path), str(writer.path)]
            return subprocess.check_output(command, text=True)

        ahead, in_order = record("ahead.etbf", True), record("in_order", False)
        self.assertEqual(ahead, in_order)

    def dump(self, writer):
        """The trace of `writer`, as `eventtrace dump` prints it."""
        command = [self.binary, "dump", str(writer.manifest_path), str(writer.path)]
        return subprocess.check_output(command, text=True)

    def test_a_wait_reported_in_every_cycle_is_written_as_its_begin_and_end(self):
        def record(name, ordered=True, twice=False):
            # b waits on a in cycles 2 to 4, and again in cycle 6. The first wait ends in cycle 5, which has no events,
            # and the second in cycle 7, before the next event, in cycle 9.
            writer = Writer(
                self.root / name / "run.etbf",
                design="core",
                sources=[(Instruction, "mxu0"), (Instruction, "mxu1")],
                ordered=ordered,
            )
            a = Instruction(1, 0x100, writer, scope="mxu0")
            b = Instruction(2, 0x104, writer, scope="mxu0")
            other = Instruction(2, 0x104, writer, scope="mxu1")  # b, seen from the other scope's site
            calls = [(1, lambda c: a.et.fetch(c)), (1, lambda c: b.et.fetch(c)), (3, lambda c: a.et.sample(c, 5, True))]
            calls += [(c, lambda c: b.et.blocked(c, by=a)) for c in (2, 3, 4, 6)]
            if twice:  # each report again, from the other scope's site, which the first one's site precedes
                calls += [(c, lambda c: other.et.blocked(c, by=a)) for c in (2, 3, 4, 6)]
            calls.append((9, lambda c: a.et.sample(c, 5, True)))
            calls.sort(key=lambda call: call[0], reverse=not ordered)
            for cycle, call in calls:
                call(cycle)
            writer.close()
            return writer

        once = record("once")
        trace = once.path.read_bytes()
        self.assertEqual(record("twice", twice=True).path.read_bytes(), trace)
        self.assertEqual(record("ahead", ordered=False, twice=True).path.read_bytes(), trace)
        if self.binary:
            lines = [line.split(" ", 2)[1:] for line in self.dump(once).splitlines()]
            self.assertEqual(
                [cycle for cycle, _ in lines],
                ["cycle=1", "cycle=1", "cycle=2", "cycle=3", "cycle=5", "cycle=6", "cycle=7", "cycle=9"],
            )
            self.assertTrue(lines[2][1].startswith("event_id=2 site_id=3 instruction.blocked subject=instruction#2"))
            self.assertEqual(lines[4][1], "end begin_id=2 instruction.blocked subject=instruction#2")
            self.assertEqual(lines[6][1], "end begin_id=4 instruction.blocked subject=instruction#2")

    def test_a_wait_whose_subject_changed_is_written_again(self):
        writer = self.writer()
        a, b = Instruction(1, 0x100, writer), Instruction(2, 0x104, writer)
        a.et.fetch(1)
        b.et.fetch(1)
        for cycle in range(2, 6):
            b.et.blocked(cycle, by=a)
            if cycle == 3:
                b.et.issue(cycle)  # assigns b's location, so its wait's next report is written again
        b.et.complete(7)
        writer.close()
        if self.binary:
            lines = [line.split(" ", 2)[1:] for line in self.dump(writer).splitlines()]
            waits = [(cycle, text.split(" ")[0]) for cycle, text in lines if "blocked" in text]
            self.assertEqual(
                waits,
                [("cycle=2", "event_id=2"), ("cycle=4", "end"), ("cycle=4", "event_id=4"), ("cycle=6", "end")],
            )

    def test_a_subject_end_ends_its_waits_without_an_end_record(self):
        writer = self.writer()
        a, b = Instruction(1, 0x100, writer), Instruction(2, 0x104, writer)
        a.et.fetch(1)
        b.et.fetch(1)
        for cycle in range(2, 5):
            b.et.blocked(cycle, by=a)
        b.et.abort(4)
        a.et.sample(8, 5, True)
        writer.close()
        if self.binary:
            self.assertNotIn(" end ", self.dump(writer))

    def test_only_an_object_event_blocks(self):
        class Bus(TraceSource):
            class et(Events):
                @event(blocks=True)
                def busy(self, cycle: int, index: U32): ...

        with self.assertRaisesRegex(TypeError, "a blocking event needs an object source"):
            Writer(self.root / "bus.etbf", design="core", sources=[(Bus, "core")])

    def test_close_leaves_a_wait_open_and_writes_the_last_cycle(self):
        writer = self.writer(chunk_bytes=1, ordered=False)
        a, b = Instruction(1, 0x100, writer), Instruction(2, 0x104, writer)
        a.et.fetch(1)
        b.et.fetch(1)
        for cycle in (2, 3):
            b.et.blocked(cycle, by=a)  # ends in cycle 4, which has no events
        a.et.blocked(3, by=b)  # still open when the trace ends
        writer.advance(100)
        writer.close()
        trace = writer.path.read_bytes()
        self.assertEqual(chunk_cycles(trace), [1, 2, 3, 4, 99])
        self.assertEqual(trace[-12:], (99).to_bytes(8, "little") + bytes(4), "the last chunk is empty")
        if self.binary:
            self.assertEqual(self.dump(writer).splitlines()[-1], "eventtrace cycle=99 last")

    def test_chunk_size_is_at_least_one_byte(self):
        for size in (0, -1, 1.5):
            with self.assertRaisesRegex(ValueError, "chunk_bytes"):
                self.writer(chunk_bytes=size)

    def test_scope_and_id_validation(self):
        with self.writer() as writer:
            if __debug__:  # the checks of values, which python -O skips
                with self.assertRaises(ValueError):
                    Instruction(-1, 4, writer).et.fetch(1)
                with self.assertRaises(ValueError):
                    Instruction(1, 1 << 32, writer).et.fetch(1)
            with self.assertRaises(ValueError):
                Instruction(1, 4, writer, scope="other").et.fetch(1)

    def test_an_exception_keeps_only_the_complete_cycles(self):
        def record(name, fail, **kwargs):
            writer = self.writer(name, **kwargs)
            try:
                with writer:
                    a = Instruction(1, 0x100, writer)
                    a.et.fetch(1)
                    if kwargs.get("ordered", True):
                        a.et.issue(2)  # completes cycle 1, and is held
                    else:
                        a.et.issue(5)  # held ahead
                        writer.advance(3)  # completes cycle 1
                    if fail:
                        raise RuntimeError("the model failed")
            except RuntimeError:
                pass
            return writer.path.read_bytes()

        def only_cycle_1(name):
            writer = self.writer(name)
            Instruction(1, 0x100, writer).et.fetch(1)
            writer.close()
            return writer.path.read_bytes()

        self.assertEqual(record("ordered.etbf", True), only_cycle_1("one.etbf"))
        self.assertEqual(record("ahead.etbf", True, ordered=False), only_cycle_1("one.etbf"))
        self.assertNotEqual(record("normal.etbf", False), only_cycle_1("one.etbf"))

    def test_the_first_write_error_ends_the_trace(self):
        # The trace's file may grow to 50 bytes once the writer has opened, so the
        # 18-byte chunk of cycle 1 fails part way.
        script = "\n".join(
            [
                "import resource, signal, sys",
                f"sys.path.insert(0, {str(Path(__file__).parent)!r})",
                "from test_sdk import Instruction, Registers",
                "from eventtrace_py import Writer",
                f"writer = Writer({str(self.root / 'full' / 'run.etbf')!r}, design='core',",
                "                sources=[(Instruction, 'core'), (Registers, 'core')], chunk_bytes=1)",
                "signal.signal(signal.SIGXFSZ, signal.SIG_IGN)",
                "resource.setrlimit(resource.RLIMIT_FSIZE, (50, resource.RLIM_INFINITY))",
                "a = Instruction(1, 0x100, writer)",
                "a.et.fetch(1)",
                "try:",
                "    a.et.issue(2)",
                "except OSError as e:",
                "    print('raised', e.errno)",
                "for call in (lambda: a.et.complete(3), writer.flush):",
                "    try:",
                "        call()",
                "    except ValueError as e:",
                "        print(e)",
                "writer.close()",
                "print('closed')",
            ]
        )
        env = dict(os.environ, PYTHONPATH=os.pathsep.join(sys.path))
        out = subprocess.run(
            [sys.executable, "-c", script], env=env, capture_output=True, text=True, check=True
        ).stdout.splitlines()
        self.assertEqual(out[0], "raised 27")  # EFBIG
        self.assertEqual(len(out), 4)
        for line in out[1:3]:
            self.assertTrue(line.startswith("the trace ended at an error"), line)
        self.assertEqual(out[3], "closed")
        self.assertEqual(len((self.root / "full" / "run.etbf").read_bytes()), 50)

    def test_a_chunk_past_4_gib_ends_the_trace(self):
        import eventtrace_py.writer as module

        limit, module.MAX_PAYLOAD = module.MAX_PAYLOAD, 30  # 4 GiB is too much to record here
        try:
            writer = self.writer()
            cycle = 1
            with self.assertRaisesRegex(ValueError, "pass 4 GiB"):
                for cycle in range(1, 100):
                    Instruction(cycle, 0x100, writer).et.fetch(cycle)
            self.assertGreater(cycle, 2)
            self.assertGreater(len(writer.path.read_bytes()), 40, "the cycles before it are written")
            with self.assertRaisesRegex(ValueError, "ended at an error"):
                Instruction(cycle, 0x100, writer).et.fetch(cycle + 1)
            writer.close()
        finally:
            module.MAX_PAYLOAD = limit

    @unittest.skipIf(__debug__, "run the tests with python -O to check what it skips")
    def test_python_O_records_values_unchecked(self):
        with self.writer() as writer:
            a = Instruction(1, 0x100, writer)
            a.et.fetch(1)
            a.et.sample(2, 1 << 63, False)  # too wide for its I64, which only checks catch
            a.et.issue(3, location=2)  # an int, not a Location
        self.assertGreater(len(writer.path.read_bytes()), 40)

    def test_event_fields_need_annotations(self):
        message = "^index: event fields need a type annotation$"
        with self.assertRaisesRegex(TypeError, message):

            class Unannotated(TraceSource):
                class et(Events):
                    @event
                    def write(self, cycle: int, index): ...

    def test_held_fields_are_read_and_extra_fields_passed(self):
        with self.writer() as writer:
            a = Instruction(1, 0x100, writer)
            with self.assertRaises(TypeError):
                a.et.fetch(1, pc=0x104)  # a field the object holds is read, not passed
            a.et.fetch(1)
            a.et.issue(2, location=Location.Execute)  # an Extra field is passed
        manifest = json.loads(writer.manifest_path.read_bytes())
        instruction = next(o for o in manifest["objects"] if o["name"] == "instruction")
        self.assertEqual([f["name"] for f in instruction["fields"]], ["pc", "location", "bits"])
        self.assertTrue(all("property" not in f for f in instruction["fields"]))
        if self.binary:
            dump = subprocess.check_output(
                [self.binary, "dump", str(writer.manifest_path), str(writer.path)], text=True
            )
            self.assertIn("bits=0x00000013 location=Fetch pc=0x00000100", dump)

    def test_the_parent_is_read_at_create(self):
        sources = [(Packet, "core"), (Child, "core")]
        with Writer(self.root / "run.etbf", design="core", sources=sources) as writer:
            Child(5, 3).bind_trace(writer, scope="core").et.make(1)
        if self.binary:
            dump = subprocess.check_output(
                [self.binary, "dump", str(writer.manifest_path), str(writer.path)], text=True
            )
            self.assertIn("child.make subject=child#5 packet=packet#3", dump)
        # The parent role is the object field's; the create event's field assigns it, with no role of its own.
        manifest = json.loads(writer.manifest_path.read_bytes())
        make = next(e for e in manifest["events"] if e["name"] == "child.make")
        self.assertEqual(make["fields"], [{"name": "packet", "type": "Id", "object": "packet", "assigns": True}])
        child = next(o for o in manifest["objects"] if o["name"] == "child")
        self.assertEqual(child["fields"][0]["role"], "parent")
        with self.assertRaisesRegex(TypeError, "records the object's parent"):
            Writer(self.root / "orphan.etbf", design="core", sources=[(Packet, "core"), (Orphan, "core")])
        with self.assertRaisesRegex(TypeError, "sets one of the object's Extra fields"):
            Writer(self.root / "fixed.etbf", design="core", sources=[(Fixed, "core")])

    def test_roles_fit_their_events(self):
        """An event's own field may have Role.BLOCKED_BY on a blocking event, Role.ABORTED_BY on an abort event, and
        no Role.PARENT; one field at most has a role; an object's field may have only Role.PARENT."""

        def opened(events, fields=None):
            """Opens a writer for an object type with `events` as its events, and `fields`, if any, as its own."""
            namespace = {"__annotations__": {"id": Identity[U64], **(fields or {})}, "et": events}
            cls = object_type(name="probe")(type("Probe", (TracedObject,), namespace))
            Writer(self.root / "probe.etbf", design="core", sources=[(Instruction, "core"), (cls, "probe")]).close()

        # The annotations are written out in full, since this file's annotations are resolved in its module.
        class NotBlocking(Events):
            @event
            def stall(self, cycle: int, by: Annotated[Id[Instruction] | None, Role.BLOCKED_BY] = None): ...

        class NotAborting(Events):
            @event(lifecycle=Lifecycle.COMPLETE)
            def retire(self, cycle: int, by: Annotated[Id[Instruction] | None, Role.ABORTED_BY] = None): ...

        class OwnParent(Events):
            @event
            def note(self, cycle: int, of: Annotated[Id[Instruction], Role.PARENT]): ...

        class TwoRoles(Events):
            @event(blocks=True)
            def stall(
                self,
                cycle: int,
                by: Annotated[Id[Instruction] | None, Role.BLOCKED_BY] = None,
                also: Annotated[Id[Instruction] | None, Role.BLOCKED_BY] = None,
            ): ...

        class Fine(Events):
            @event(blocks=True)
            def stall(self, cycle: int, by: Annotated[Id[Instruction] | None, Role.BLOCKED_BY] = None): ...

        with self.assertRaisesRegex(TypeError, r"probe\.stall\.by: Role\.BLOCKED_BY needs a blocking event"):
            opened(NotBlocking)
        with self.assertRaisesRegex(TypeError, r"probe\.retire\.by: Role\.ABORTED_BY needs an abort event"):
            opened(NotAborting)
        with self.assertRaisesRegex(TypeError, r"probe\.note\.of: Role\.PARENT belongs on an object's field"):
            opened(OwnParent)
        with self.assertRaisesRegex(TypeError, "probe.stall: an event has at most one field with a role"):
            opened(TwoRoles)
        with self.assertRaisesRegex(TypeError, r"probe\.waits: an object's field may have only Role\.PARENT"):
            opened(Fine, {"waits": Field[Annotated[Id[Instruction] | None, Role.BLOCKED_BY]]})
        opened(Fine)

    def test_reserved_names_are_refused(self):
        with self.assertRaisesRegex(TypeError, "subject is a reserved name: every record already has cycle, event_id"):

            @object_type(name="named")
            class Named(TracedObject):
                id: Identity[U64]
                subject: Field[U32]

        class Reserved(TraceSource):
            class et(Events):
                @event
                def write(self, cycle: int, site_id: U32): ...

        with self.assertRaisesRegex(TypeError, "site_id is a reserved name"):
            Writer(self.root / "reserved.etbf", design="core", sources=[(Reserved, "core")])

    def test_events_have_their_own_namespace(self):
        with self.writer() as writer:
            a = Instruction(1, 0x100, writer)
            self.assertEqual(a.fetch(), "fetched")  # the model's own method
            a.et.fetch(1)  # the event of the same name
        self.assertIs(Instruction.et, Instruction.__eventtrace_events__)
        names = [e["name"] for e in json.loads(writer.manifest_path.read_bytes())["events"]]
        self.assertIn("instruction.fetch", names)

    def test_events_are_declared_in_one_nested_class(self):
        with self.assertRaisesRegex(TypeError, r"^Direct\.write: declare events in a nested"):

            class Direct(TraceSource):
                @event
                def write(self, cycle: int, index: U32): ...

        with self.assertRaisesRegex(TypeError, r"^Twice: .* not et, more$"):

            class Twice(TraceSource):
                class et(Events):
                    pass

                class more(Events):
                    pass

    def test_subclasses_inherit_and_extend_events(self):
        class Base(TraceSource):
            class et(Events):
                @event
                def first(self, cycle: int, index: U32): ...

        class Same(Base):
            pass

        class Extended(Base):
            class et(Base.et):
                @event
                def second(self, cycle: int, index: U32): ...

        sources = [(Same, "core"), (Extended, "core")]
        with Writer(self.root / "run.etbf", design="core", sources=sources) as writer:
            Same().bind_trace(writer, scope="core").et.first(1, 0)
            Extended().bind_trace(writer, scope="core").et.second(1, 0)
        sites = json.loads(writer.manifest_path.read_bytes())["sites"]
        self.assertEqual(
            [s["event_name"] for s in sites],
            ["Same.first", "Extended.first", "Extended.second"],
        )

    def window_cycles(self, start=None, stop=None, windowed=False):
        """Creates an instruction in each of cycles 5 to 9, starting the window as cycle `start` begins and stopping
        it after cycle `stop`'s events, as a model does in its own code, and returns the cycles written."""
        writer = self.writer(chunk_bytes=1, windowed=windowed)
        for cycle in range(5, 10):
            if cycle == start:
                writer.start_window(cycle)
            Instruction(cycle, 0x100, writer).et.fetch(cycle)
            if cycle == stop:
                writer.stop_window(cycle)
        writer.close()
        return chunk_cycles(writer.path.read_bytes())

    def test_a_recording_window_holds_its_first_and_last_cycles(self):
        self.assertEqual(self.window_cycles(), [5, 6, 7, 8, 9])
        self.assertEqual(self.window_cycles(start=7, windowed=True), [7, 8, 9])
        self.assertEqual(self.window_cycles(start=6, stop=7, windowed=True), [6, 7])
        self.assertEqual(self.window_cycles(start=7, stop=7, windowed=True), [7])
        self.assertEqual(self.window_cycles(stop=6), [5, 6])  # open from the first cycle
        self.assertEqual(self.window_cycles(windowed=True), [])  # never started

    def test_an_unordered_writer_applies_the_window_as_it_appends(self):
        # The model plans every cycle's events first, then sets the window.
        writer = self.writer(chunk_bytes=1, ordered=False, windowed=True)
        for cycle in range(5, 10):
            Instruction(cycle, 0x100, writer).et.fetch(cycle)
        writer.start_window(6)
        writer.stop_window(8)
        writer.close()
        self.assertEqual(chunk_cycles(writer.path.read_bytes()), [6, 7, 8])

    def test_a_recording_window_rejects_misuse(self):
        cases = (
            ("open from the first cycle", {}, lambda w: w.start_window(5), "already open"),
            ("started twice", {"windowed": True}, lambda w: (w.start_window(5), w.start_window(6)), "already open"),
            ("restarted", {"windowed": True},
             lambda w: (w.start_window(5), w.stop_window(6), w.start_window(7)), "never opens again"),
            ("stopped twice", {}, lambda w: (w.stop_window(5), w.stop_window(6)), "already stopped"),
            ("stopped unstarted", {"windowed": True}, lambda w: w.stop_window(5), "has not started"),
            ("stopped before its start", {"windowed": True},
             lambda w: (w.start_window(6), w.stop_window(5)), "before the window's start"),
            ("started below the waterline", {"windowed": True},
             lambda w: (Instruction(1, 0x100, w).et.sample(5, 0, True), w.start_window(4)), "may have written"),
            ("stopped below the waterline", {"ordered": False},
             lambda w: (w.advance(10), w.stop_window(9)), "may have written"),
        )
        for label, options, calls, error in cases:
            with self.subTest(label), self.writer(**options) as writer, self.assertRaisesRegex(ValueError, error):
                calls(writer)

    def test_a_window_leaves_out_the_objects_created_before_it(self):
        # a, created in cycle 2 and waiting from 2 to 7, is left out with its wait, its issue, and its end. The window
        # from cycle 4 to 6 writes b, created in its first cycle, b's wait on a, and a register write; b's wait still
        # holds after the window's last cycle, which gets no end, but a final empty chunk.
        writer = self.writer(chunk_bytes=1, windowed=True)
        a, b = Instruction(1, 0x100, writer), Instruction(2, 0x104, writer)
        registers = Registers().bind_trace(writer, scope="core")
        a.et.fetch(2)
        for cycle in range(2, 8):
            if cycle == 4:
                writer.start_window(cycle)
                b.et.fetch(cycle)
                registers.et.write(cycle, 1, 5)
            a.et.blocked(cycle)
            if cycle == 5:
                a.et.issue(cycle)
            if cycle in (5, 6, 7):
                b.et.blocked(cycle, by=a)
            if cycle == 6:
                writer.stop_window(cycle)
        a.et.complete(8)
        writer.close()
        trace = writer.path.read_bytes()
        self.assertEqual(chunk_cycles(trace), [4, 5, 6])
        self.assertEqual(trace[-12:], (6).to_bytes(8, "little") + bytes(4), "the last chunk is empty")
        if self.binary:
            lines = [line.split(" ", 1)[1] for line in self.dump(writer).splitlines()]
            self.assertEqual(
                lines,
                [
                    "cycle=4 event_id=0 site_id=0 instruction.fetch subject=instruction#2 bits=0x00000013 "
                    "location=Fetch pc=0x00000104",
                    "cycle=4 event_id=1 site_id=7 Registers.write index=0x00000001 value=0x0000000000000005",
                    "cycle=5 event_id=2 site_id=3 instruction.blocked subject=instruction#2 by=instruction#1",
                    "cycle=6 last",
                ],
            )

    def test_the_writer_writes_plain_etbf_only(self):
        for name in ("run.etbf.gz", "run.etbf.zst"):
            with self.assertRaisesRegex(ValueError, "plain ETBF"):
                self.writer(name)

    def test_flush_writes_complete_cycles_and_close_is_idempotent(self):
        writer = self.writer()
        a = Instruction(1, 0x100, writer)
        a.et.fetch(1)
        writer.flush()
        self.assertEqual(len(writer.path.read_bytes()), 40, "cycle 1 is still held")
        a.et.issue(2)
        writer.flush()
        held = len(writer.path.read_bytes())
        self.assertGreater(held, 40, "cycle 1 is written once cycle 2 arrives")
        writer.close()
        self.assertGreater(len(writer.path.read_bytes()), held, "close writes cycle 2")
        writer.close()
        writer.flush()
        with self.assertRaisesRegex(ValueError, "closed"):
            a.et.complete(3)

    def test_waterfall_blocked_cycles_are_the_union_of_waits_cut_by_stages(self):
        if not self.binary or not shutil.which("protoc"):
            self.skipTest("set EVENTTRACE_BIN and install protoc for waterfall checks")
        writer = self.writer()
        a, b, c, fast, d = [Instruction(i, i * 4, writer) for i in range(1, 6)]
        # Each wait is (object, blocker, first cycle, last cycle), reported in every cycle it holds.
        waits = [(a, None, 4, 9), (b, None, 2, 2), (c, a, 4, 5), (c, b, 5, 6), (d, None, 15, 20)]
        for cycle in range(1, 21):
            for x, by, first, last in waits:
                if first <= cycle <= last:
                    x.et.blocked(cycle, by=by)
            if cycle == 1:
                for x in (a, b, c, fast, d):
                    x.et.fetch(1)
            if cycle == 2:
                for x in (a, c, d):
                    x.et.issue(2)
                fast.et.enter_s1(2)
                fast.et.complete(2)  # its next stage would start after its life ends
            if cycle == 4:
                b.et.abort(4)
            if cycle == 7:
                a.et.enter_s1(7)  # a's wait goes on into S1
            if cycle == 10:
                a.et.issue(10)
            if cycle == 20:
                for x in (a, c):
                    x.et.complete(20)  # d's wait is still open when the trace ends
        writer.close()
        view = self.root / "view.json"
        view.write_text(
            json.dumps(
                {
                    "object": "instruction",
                    "tracks": "location",
                    "label": "pc",
                    "created_in": {"fetch": "Fetch"},
                }
            )
        )
        output = self.root / "stalls.waterfall"
        subprocess.run(
            [
                self.binary,
                "waterfall",
                str(view),
                str(writer.manifest_path),
                str(writer.path),
                str(output),
            ],
            check=True,
        )
        protos = Path(__file__).resolve().parents[3] / "proto"
        decoded = subprocess.check_output(
            [
                "protoc",
                "--decode=illilouette.Waterfall",
                f"--proto_path={protos}",
                "waterfall.proto",
            ],
            input=output.read_bytes(),
        ).decode()
        self.assertTrue(decoded.startswith("version: 1\n"))
        self.assertNotIn("blocked {", decoded)
        rows = re.findall(r"^rows \{\n(.*?)^\}", decoded, re.MULTILINE | re.DOTALL)
        segments = []
        for row in rows:
            display = []
            for body in re.findall(
                r"^  segments \{\n(.*?)^  \}", row, re.MULTILINE | re.DOTALL
            ):
                fields = dict(re.findall(r"(from|stage|held): (\d+)", body))
                display.append(
                    tuple(int(fields.get(f, 0)) for f in ("from", "stage", "held"))
                )
            segments.append(display)
        self.assertEqual(
            segments,
            [
                [(1, 0, 0), (3, 2, 0), (4, 2, 4), (8, 1, 2), (11, 2, 0)],
                [(1, 0, 0), (2, 0, 1)],
                [(1, 0, 0), (3, 2, 0), (4, 2, 3)],
                [(1, 0, 0)],
                [(1, 0, 0), (3, 2, 0), (15, 2, 6)],
            ],
        )

    def convert(self, command, view, writer):
        """Converts `writer`'s recording with `view`, a view file's JSON, by `command`, and returns the output decoded
        as text by protoc, or the reader's error as a CalledProcessError."""
        path = self.root / f"{command}.view.json"
        path.write_text(json.dumps(view))
        output = self.root / f"out.{command}"
        subprocess.run(
            [self.binary, command, str(path), str(writer.manifest_path), str(writer.path), str(output)],
            check=True,
            capture_output=True,
            text=True,
        )
        message = {"waterfall": "illilouette.Waterfall", "perfetto": "perfetto.protos.Trace"}[command]
        protos = Path(__file__).resolve().parents[3] / "proto"
        return subprocess.check_output(
            ["protoc", f"--decode={message}", f"--proto_path={protos}", f"{command}.proto"],
            input=output.read_bytes(),
        ).decode()

    @staticmethod
    def waterfall_rows(decoded):
        """Each row of a decoded waterfall file: its segments as (from, stage, held), and its field names."""
        rows = []
        for row in re.findall(r"^rows \{\n(.*?)^\}", decoded, re.MULTILINE | re.DOTALL):
            segments = [
                tuple(int(dict(re.findall(r"(from|stage|held): (\d+)", body)).get(f, 0)) for f in ("from", "stage", "held"))
                for body in re.findall(r"^  segments \{\n(.*?)^  \}", row, re.MULTILINE | re.DOTALL)
            ]
            fields = re.findall(r"^  fields \{\n    name: (\d+)", row, re.MULTILINE)
            rows.append((segments, [int(f) for f in fields]))
        return rows

    @staticmethod
    def waterfall_texts(decoded):
        """A decoded waterfall file's text table, and its types' stages as texts."""
        strings = [json.loads(s) for s in re.findall(r'^strings: (".*")$', decoded, re.MULTILINE)]
        stages = [
            [strings[int(i)] for i in re.findall(r"stages: (\d+)", body)]
            for body in re.findall(r"^types \{\n(.*?)^\}", decoded, re.MULTILINE | re.DOTALL)
        ]
        return strings, stages

    def test_views_draw_every_wait_and_the_create_events_assignments(self):
        if not self.binary or not shutil.which("protoc"):
            self.skipTest("set EVENTTRACE_BIN and install protoc for converter checks")
        writer = Writer(self.root / "run.etbf", design="core", sources=[(Uop, "core")])
        u = Uop(1, 3, writer)
        u.et.make(1, cause=9)  # blocked in its create cycle
        u.et.wait(2)
        u.et.wait(3)  # blocked before its first stage, which holds from 4
        u.et.move(3, phase=5)
        u.et.move(6, phase=5)  # the stage it is already in
        u.et.move(8, phase=7)
        u.et.done(10)
        writer.close()
        # The waterfall: the uop starts in `created`, where its waits from cycle 1 to 3 show; reassigning phase 5
        # changes no segment; the row's fields are those make assigned, slot but not the captured cause.
        decoded = self.convert("waterfall", {"object": "uop", "tracks": "phase", "label": "slot"}, writer)
        strings, stages = self.waterfall_texts(decoded)
        self.assertEqual(stages, [["created", "0x00000005", "0x00000007"]])  # a 32-bit UInt is shown in hex
        [(segments, fields)] = self.waterfall_rows(decoded)
        self.assertEqual(segments, [(1, 0, 3), (4, 1, 0), (9, 2, 0)])
        self.assertEqual([strings[f] for f in fields], ["slot"])
        # created_in names the start stage by a number, for a field that is not an enum.
        decoded = self.convert("waterfall", {"object": "uop", "tracks": "phase", "created_in": {"make": 2}}, writer)
        self.assertEqual(self.waterfall_texts(decoded)[1], [["0x00000002", "0x00000005", "0x00000007"]])
        self.assertEqual(self.waterfall_rows(decoded)[0][0], [(1, 0, 3), (4, 1, 0), (9, 2, 0)])
        # Without tracks, the uop stays in `created` all its life.
        decoded = self.convert("waterfall", {"object": "uop"}, writer)
        self.assertEqual(self.waterfall_texts(decoded)[1], [["created"]])
        self.assertEqual(self.waterfall_rows(decoded)[0][0], [(1, 0, 3)])
        # Perfetto: a `created` track; the hidden wait event still draws its wait; the reassignment is a mark.
        decoded = self.convert("perfetto", {"object": "uop", "tracks": "phase", "hide": ["wait"]}, writer)
        self.assertIn('name: "created"', decoded)
        begins = re.findall(r'type: TYPE_SLICE_BEGIN\n.*?name: "(\w+)', decoded, re.DOTALL)
        self.assertIn("wait", begins)
        self.assertIn("make", begins)
        self.assertEqual(len(re.findall(r'type: TYPE_INSTANT\n(?:.*\n)*?\s*name: "move"', decoded)), 1)
        self.assertEqual(decoded.count("TYPE_SLICE_BEGIN"), decoded.count("TYPE_SLICE_END"))
        # created_in needs tracks.
        with self.assertRaises(subprocess.CalledProcessError) as refused:
            self.convert("waterfall", {"object": "uop", "created_in": {"make": 2}}, writer)
        self.assertIn("names no tracks field", refused.exception.stderr)

    def test_a_counter_with_an_optional_field_is_refused(self):
        if not self.binary or not shutil.which("protoc"):
            self.skipTest("set EVENTTRACE_BIN and install protoc for converter checks")
        with Writer(self.root / "run.etbf", design="core", sources=[(Probe, "core")]) as writer:
            Probe().bind_trace(writer, scope="core").et.reading(1, 7)
        with self.assertRaises(subprocess.CalledProcessError) as refused:
            self.convert("perfetto", {"counter": "Probe.reading", "value": "value", "keys": ["lane"]}, writer)
        self.assertIn("field lane is optional", refused.exception.stderr)
        self.assertIn("counter_value: 7", self.convert("perfetto", {"counter": "Probe.reading", "value": "value"}, writer))

    @unittest.skipIf(__debug__, "run the tests with python -O, which writes a value no variant has")
    def test_the_waterfall_shows_a_stage_no_variant_has(self):
        if not self.binary or not shutil.which("protoc"):
            self.skipTest("set EVENTTRACE_BIN and install protoc for converter checks")
        with self.writer() as writer:
            a = Instruction(1, 0x100, writer)
            a.et.fetch(1)
            a.et.issue(2, location=3)  # fits Location's 2 bits, but no variant has it
            a.et.complete(4)
        decoded = self.convert("waterfall", {"object": "instruction", "tracks": "location"}, writer)
        self.assertEqual(self.waterfall_texts(decoded)[1], [["created", "Fetch", "S1", "Execute", "Location(3)"]])
        self.assertEqual(self.waterfall_rows(decoded)[0][0], [(1, 0, 0), (2, 1, 0), (3, 4, 0)])

    def test_small_chunks_read_back_whole(self):
        if not self.binary:
            self.skipTest("set EVENTTRACE_BIN to read traces back")
        whole = self.fixture()
        chunked = self.fixture("chunked.etbf", chunk_bytes=1)
        self.assertGreater(len(chunked.path.read_bytes()), len(whole.path.read_bytes()))

        def dump(writer):
            command = [self.binary, "dump", str(writer.manifest_path), str(writer.path)]
            return subprocess.check_output(command, text=True)

        self.assertEqual(dump(chunked), dump(whole))

    def test_rust_reader_and_exporters(self):
        if not self.binary:
            self.skipTest("set EVENTTRACE_BIN to run reader interoperability checks")
        writer = self.fixture()
        zipped = self.root / "run.etbf.gz"  # compressed outside the writer, as a model's flow would
        zipped.write_bytes(gzip.compress(writer.path.read_bytes()))
        for trace in (writer.path, zipped):
            dump = subprocess.check_output(
                [self.binary, "dump", str(writer.manifest_path), str(trace)],
                text=True,
            )
            self.assertIn("subject=instruction#42", dump)
            self.assertIn("subject=instruction#900", dump)
            self.assertIn("by=instruction#42", dump)
            self.assertIn("value=-9223372036854775808", dump)
            self.assertIn("value=9223372036854775807", dump)
            self.assertIn("flag=0", dump)
            view = self.root / "view.json"
            # The view file draws instructions and plots Registers.write as a counter, which the waterfall ignores.
            view.write_text(
                json.dumps(
                    [
                        {
                            "object": "instruction",
                            "tracks": "location",
                            "label": "pc",
                            "created_in": {"fetch": "Fetch"},
                            "disassemble": {"bits": "bits", "pc": "pc", "isa": "rv32i"},
                        },
                        {"counter": "Registers.write", "value": "value", "keys": ["index"]},
                    ]
                )
            )
            for command, proto, message in (
                ("perfetto", "perfetto", "perfetto.protos.Trace"),
                ("waterfall", "waterfall", "illilouette.Waterfall"),
            ):
                out = self.root / command
                subprocess.run(
                    [
                        self.binary,
                        command,
                        str(view),
                        str(writer.manifest_path),
                        str(trace),
                        str(out),
                    ],
                    check=True,
                )
                self.assertGreater(out.stat().st_size, 0)
                if shutil.which("protoc"):
                    protos = Path(__file__).resolve().parents[3] / "proto"
                    text = subprocess.check_output(
                        [
                            "protoc",
                            f"--decode={message}",
                            f"--proto_path={protos}",
                            f"{proto}.proto",
                        ],
                        input=out.read_bytes(),
                    ).decode()
                    self.assertIn("addi zero,zero,0", text)
                    if command == "perfetto":
                        self.assertIn("counter_value: 123", text)
                        self.assertIn("terminating_flow_ids", text)
                        # Coalescing S1+Execute must not leak an unterminated slice.
                        self.assertEqual(
                            text.count("type: TYPE_SLICE_BEGIN"),
                            text.count("type: TYPE_SLICE_END"),
                        )
                        self.assertNotIn('name: "S1"', text)
            # A view file of counters only converts to Perfetto, and the waterfall, which needs a view, refuses it.
            counters = self.root / "counters.json"
            counters.write_text(json.dumps({"counter": "Registers.write", "value": "value", "keys": ["index"]}))
            inputs = [str(counters), str(writer.manifest_path), str(trace)]
            out = self.root / "counters.perfetto-trace"
            subprocess.run([self.binary, "perfetto", *inputs, str(out)], check=True)
            self.assertIn(b"Counters", out.read_bytes())
            refused = subprocess.run(
                [self.binary, "waterfall", *inputs, str(self.root / "counters.waterfall")],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn("has no view of an object type", refused.stderr)

    def test_disassembler_command(self):
        if not self.binary:
            self.skipTest("set EVENTTRACE_BIN to run reader interoperability checks")
        writer = self.writer()
        a, b = Instruction(1, 0x100, writer), Instruction(2, 0x104, writer)
        a.et.fetch(1)
        b.et.fetch(2)
        a.et.complete(3)
        b.et.complete(4)
        writer.close()
        # Answers every instruction but the one at 0x104, which it leaves undecoded.
        stub = self.root / "dasm.py"
        stub.write_text(
            "import sys\n"
            "for line in sys.stdin:\n"
            "    pc, bits = line.split()\n"
            "    print('' if pc == '104' else f'insn {bits} at {pc}', flush=True)\n"
        )

        def convert(command, disassemble):
            view = self.root / "view.json"
            view.write_text(
                json.dumps(
                    {
                        "object": "instruction",
                        "tracks": "location",
                        "label": "pc",
                        "created_in": {"fetch": "Fetch"},
                        "disassemble": {"bits": "bits", "pc": "pc", **disassemble},
                    }
                )
            )
            out = self.root / command
            args = [str(view), str(writer.manifest_path), str(writer.path), str(out)]
            result = subprocess.run(
                [self.binary, command, *args], capture_output=True, text=True
            )
            return result, out

        for command, message in (
            ("perfetto", "perfetto.protos.Trace"),
            ("waterfall", "illilouette.Waterfall"),
        ):
            result, out = convert(command, {"command": [sys.executable, str(stub)]})
            self.assertEqual(result.returncode, 0, result.stderr)
            if shutil.which("protoc"):
                protos = Path(__file__).resolve().parents[3] / "proto"
                text = subprocess.check_output(
                    [
                        "protoc",
                        f"--decode={message}",
                        f"--proto_path={protos}",
                        f"{command}.proto",
                    ],
                    input=out.read_bytes(),
                ).decode()
                self.assertIn("insn 13 at 100", text)
                self.assertIn("unknown 0x13", text)

        for disassemble, error in (
            ({"command": [str(self.root / "missing")]}, "cannot run the disassembler"),
            ({"command": [sys.executable], "isa": "rv32i"}, "exactly one of them"),
        ):
            result, _ = convert("waterfall", disassemble)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(error, result.stderr)

    def test_reader_takes_a_bundle(self):
        if not self.binary:
            self.skipTest("set EVENTTRACE_BIN to run reader interoperability checks")
        bundle = self.root / "bundle"
        bundle.mkdir()
        writer = self.fixture("bundle/run.etbf")
        self.assertEqual(writer.manifest_path, bundle / "core.eventtrace.json")

        def dump(*paths):
            return subprocess.run(
                [self.binary, "dump", *map(str, paths)], capture_output=True, text=True
            )

        whole = dump(writer.manifest_path, writer.path)
        self.assertEqual(whole.returncode, 0, whole.stderr)
        self.assertEqual(dump(bundle).stdout, whole.stdout)
        (bundle / "run.waterfall").write_bytes(b"")  # converted files may sit beside
        self.assertEqual(dump(bundle).stdout, whole.stdout)
        shutil.copy(writer.path, bundle / "other.etbf.gz")
        result = dump(bundle)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("traces: other.etbf.gz, run.etbf", result.stderr)
        (bundle / "other.etbf.gz").unlink()
        writer.manifest_path.unlink()
        result = dump(bundle)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("manifests: none", result.stderr)

if __name__ == "__main__":
    unittest.main()
