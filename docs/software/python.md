<!-- How to install the Python producer and record a Python model's events with it: object types, values, events,
     sources without a subject, the writer, timing, what is checked, and what differs from the RTL implementations. -->

# Recording from Python

The Python producer, the `eventtrace-py` package in `software/python/`, imported as `eventtrace_py`, records a Python
model's events. A software model already owns its time and its objects, so the producer only declares them and
records what the model reports: it keeps no copy of the objects' state and has no collections or queries. It writes
the same trace and manifest as the RTL implementations, so the reader and viewers read the recording as they read an
RTL design's (see
[Overview](../overview.md)).

## Installing

The package needs Python 3.11 or newer and nothing else: no Chipyard, Chisel, or Rust toolchain. Install a release
from git, by its tag:

```sh
python3 -m pip install \
  "eventtrace-py @ git+https://github.com/ucb-oet/eventtrace@python/v7.0.0#subdirectory=software/python"
# or, in a uv project:
uv add "eventtrace-py @ git+https://github.com/ucb-oet/eventtrace@python/v7.0.0#subdirectory=software/python"
```

To work on the package itself, install it from an EventTrace checkout instead:

```sh
python3 -m pip install -e ./software/python
```

## An example

The model declares its object types on its own classes, and each one's events in a class nested in it, `et`. It calls
the events through that name as it runs:

```python
from enum import IntEnum
from eventtrace_py import (
    Events, Extra, Field, Identity, Lifecycle, TracedObject, U32, U64,
    Writer, event, object_type,
)

class Stage(IntEnum):
    Fetch = 0
    Execute = 1

@object_type(name="instruction")
class Instruction(TracedObject):
    id: Identity[U64]
    pc: Field[U32]          # the instruction holds it
    stage: Extra[Stage]     # trace-only: the instruction does not hold it

    def __init__(self, id, pc, writer):
        self.id, self.pc = id, pc
        self.bind_trace(writer, scope="core")

    class et(Events):
        @event(lifecycle=Lifecycle.CREATE, stage=Stage.Fetch)
        def fetch(self, cycle: int, pc: U32): ...

        @event
        def issue(self, cycle: int, stage: Stage = Stage.Execute): ...

        @event(lifecycle=Lifecycle.COMPLETE)
        def complete(self, cycle: int): ...

with Writer("run/run.etbf", design="model", sources=[(Instruction, "core")]) as writer:
    i = Instruction(42, 0x100, writer)
    i.et.fetch(1)       # pc read from the instruction
    i.et.issue(2)
    i.et.complete(5)
```

This writes the run's [bundle](../formats.md#bundles), `run/`: the trace, `run.etbf`, and beside it the model's
manifest, `model.eventtrace.json`. Instruction 42 is created at cycle 1 in `Fetch` at PC 0x100, moves to `Execute` at
cycle 2, and completes at cycle 5.

## Object types

`@object_type(name=...)` declares a subclass of `TracedObject` as an object type, named in the trace by `name`. Its
fields are its annotations, and the return annotations of its properties, that carry one of these markers:

- `Identity[T]`: the object's ID. Every object type has exactly one, of an unsigned type. The model chooses the IDs;
  they must be unique within the type for the recording, and each create's ID higher than the earlier ones of its type
  (see [Objects' lives](../formats.md#objects-lives)). They may be sparse.
- `Field[T]`: a field the object holds, as an attribute or a property, such as a `bits` property that returns the
  instruction's encoding. An event parameter of its name is read from the object: the call leaves it out, and passing
  it raises.
- `Extra[T]`: a trace-only field, which the object does not hold, such as the stage of a model that knows where an
  instruction is from the structure holding it. Events record it as a parameter, or set it by a constant.

Annotations without a marker are the model's own and are not traced. A `Field` that is an `Id` with `Role.PARENT`
names the object's parent, as `parent: Field[Annotated[Id[Packet], Role.PARENT]]`, and the create event must record
it, as a parameter of its name. The manifest lists the fields without the RTL's properties (see
[the manifest](../formats.md#the-manifest)).

## Values

A field's type is one of:

- `bool`;
- an unsigned integer, `U8`, `U16`, `U32`, `U64`, or `Annotated[int, UInt(w)]` for a width `w` from 1 to 64;
- a signed integer, `I32`, `I64`, or `Annotated[int, SInt(w)]`;
- an `IntEnum`, whose values must be unsigned 64-bit; its width is that of its largest value, and the manifest names
  it by its class name, so two enums of one name must have the same variants;
- `Id[T]`, the ID of an object of type `T`, given either as the object or as its ID. `T` must be registered with the
  writer.

A plain `int` has no width and is rejected. `T | None` makes a field optional, and `None` then records it as absent; an
event may have at most 64 optional fields. `Annotated[Id[T], role]` gives an `Id` field a role: `Role.BLOCKED_BY` for
the object a blocked subject waits on, `Role.ABORTED_BY` for the object that aborted it, and `Role.PARENT`.

## Events

A source class declares its events in one class nested in it, a subclass of `Events`, named `et` by convention. The
nested class gives the events a namespace of their own, so an event may share its name with one of the model's own
methods: `uop.et.fetch(cycle)` records the event, and `uop.fetch()` is the model's. Read from an instance, `et` is the
events bound to that instance, which they record for; read from the class, it is the nested class itself.

- An `@event` method declared on the source class itself, or a second nested `Events` class, is an error.
- A subclass that declares no nested class inherits its base's events. One that adds events extends its base's class,
  as `class et(Base.et)`, and has its base's events as well.

`@event` turns a method of the nested class into an event. Its body is never run, so it holds only `...`; the method
records the event instead. Its first parameters are `self` and `cycle`, and each other parameter is a field, annotated
with its type. `*args` and `**kwargs` are not allowed. The event's name is the object type's name and the method's, as
`instruction.issue`.

- `lifecycle=Lifecycle.CREATE`, `COMPLETE`, or `ABORT` makes the event create or end its subject.
- A field with the name of one of the subject's fields assigns it, from the next cycle, has its type, and is marked
  `"assigns": true` in the manifest; `None` for an optional one assigns nothing. A `Field` is read from the object,
  as `pc` in `fetch`. An `Extra` field is a parameter, with or without a default, as `stage` in `issue`, or a constant
  given to `@event`, as `stage=Stage.Fetch` in `fetch`.
- `blocks=True` says that the event finds its subject blocked, waiting rather than making progress. Record it in every
  cycle the wait holds; the writer writes where each wait begins and ends, as [Waits](producers.md#waits) describes.
  Only an object's event blocks. A field with `Role.BLOCKED_BY` names what it waits on:

  ```python
  @event(blocks=True)
  def stall(self, cycle: int, by: Annotated[Id[Instruction] | None, Role.BLOCKED_BY] = None): ...
  ```

## Sources without a subject

A subclass of `TraceSource` that is not an object type records events without a subject, named after its class, as
`Registers.write`. They cannot have a lifecycle.

```python
class Registers(TraceSource):
    class et(Events):
        @event
        def write(self, cycle: int, index: U32, value: U64): ...

registers = Registers().bind_trace(writer, scope="core")
registers.et.write(7, 3, 0x2a)  # at cycle 7, register 3 is written 0x2a
```

To plot such an event's values over time, the model's [view file](../reader.md#view-files) names it as a counter,
as in `{"counter": "Registers.write", "value": "value", "keys": ["index"]}`.

## The writer

`Writer(path, design=name, sources=[(cls, scope), ...])` writes the manifest and opens the trace. `design` names the
model, for its manifest's file. `sources` registers each class whose events the model records, with a scope, a name
for where in the model its events happen, such as `"core"`, which stands for an instance path. A class may be
registered under several scopes, but not twice under one. The writer must know every class before the trace opens:
the trace's header holds a hash of the manifest, so no declaration can be added during the run.

- The manifest has every declared event, recorded or not, and one site for each event method of each registered
  pair. A site's `instance` is its scope and its `source` the method's file and line. Sites are numbered in
  registration order, and within a class in the definition order of its nested `Events` class, base classes first.
- The manifest goes beside the trace, as `<design>.eventtrace.json`, so that the trace's folder is the run's
  bundle; the writer creates the folder if it does not exist. Give each run a folder of its own. The trace is plain
  ETBF, and a path ending in `.gz` or `.zst` is refused; see [Output](producers.md#output) for compressing it.
- The trace is written in chunks, each once it reaches `chunk_bytes`, 1 MiB by default and at least 1, at the end of
  a cycle. The writer holds only the chunk being built and the cycles it has not advanced past, so a run that ends
  without `close()` loses at most those.
- `windowed=True` starts the writer with its [recording window](producers.md#recording-window) closed. The model
  opens it with `writer.start_window(cycle)` and closes it with `writer.stop_window(cycle)`, both cycles written, as
  in `if pc == roi_begin: writer.start_window(cycle)`. Without `windowed`, the window is open from the first cycle,
  and `stop_window` still ends it. A call that misuses the window raises `ValueError`.

Each instance records through `bind_trace(writer, scope=...)`, which returns the instance. Its class must be registered
with that scope. Until it is bound, or while it is bound to `None`, its events record nothing and do not read its
fields, so a run that does not trace binds its instances to `None`.

`flush()` writes the cycles the writer has advanced past to the file, and keeps the others. `close()`, or the end of a
`with` block, writes the last cycle and closes the trace. Both may be called again, and do nothing then. A `with` block
that ends with an exception instead keeps only the cycles the writer has advanced past, and drops the ones it holds
(see [Abnormal end](producers.md#timing)).

The first error writing the trace raises `OSError` from the call that wrote, and ends the trace: the writer writes
nothing more, and later recording, advancing, or flushing raises `ValueError`, while `close()` only closes the file. A
cycle that would make a chunk's payload pass 4 GiB ends the trace in the same way, with `ValueError`.

## Timing

The model passes each event's cycle, an integer from 0 to 2^64 − 2, the last valid cycle, as it is. A site may record
any number of events in one cycle. The writer follows the [timing rules](producers.md#timing) that every software producer shares:

- The writer is ordered by default. A model that records events ahead of the cycle it simulates opens it with
  `ordered=False`, and calls `writer.advance(cycle)`.
- A call the rules reject raises `ValueError`.

The timing is the RTL implementations': an event's effects, such as assignments and its subject's creation or end,
hold from the next cycle, while a blocked event describes its own cycle (see [Timing](../overview.md#timing)).

## What is checked

When a class is declared:

- each object field's type, its marker, and its role, which needs an `Id`;
- that no field, of an object or an event, is named `cycle`, `event_id`, `site_id`, or `subject`, which every record
  already has (an event's fields when the writer opens);
- one unsigned `Identity` per object type;
- that a source class declares its events in one nested `Events` class, and none on itself;
- that each event method starts with `self` and `cycle`, annotates every other parameter, has no `*args` or
  `**kwargs`, and has a `Lifecycle`, if any.

When the writer opens:

- each event field's type and role: `Role.BLOCKED_BY` only on a blocking event, `Role.ABORTED_BY` only on an abort
  event, `Role.PARENT` only on an object's field, and at most one field with a role per event, not counting the fields
  named after the object's, which assign them and whose role stays the object field's;
- that an event's constants name its subject's `Extra` fields, that event fields named after an object field have
  its type, and that a create event records the object's parent, if it has one;
- that an event has at most 64 optional fields;
- that every `Id` field's type is registered;
- that declarations of one object type, event, or enum name agree;
- that a lifecycle or blocking event has a subject;
- that no class is registered twice under one scope, that `design` names a file, without a `/`, that the trace and
  the manifest have different paths, and that `chunk_bytes` is at least 1.

When an event is recorded: that its source is registered with its scope, that the cycle is from 0 to 2^64 − 2 and
not before the last the writer advanced to, that the writer is open, and that every value, and the subject's
`Identity`, has its field's type and fits its width, or is absent only where the field is optional. A call that fails
raises before recording anything, so the trace stays as it was.

Under `python -O`, which clears `__debug__`, the writer skips the checks of values and identities, and a wrong one
makes a trace the reader refuses. It still checks the rest.

The producer keeps no state of the objects beyond the waits they report and the objects created inside the
[recording window](producers.md#recording-window), whose events alone it writes. It checks none of the rules of
[Objects' lives](../formats.md#objects-lives), so the model guarantees them: among others, that each create's ID is
unique and higher than the earlier ones of its type, that an object is created before its other events and has none
after it ends, that no event changes an object in the cycle it ends, that no field is assigned twice in one cycle,
and that an `Id` field names an object that exists.

## Converting a recording

The model keeps its own [view file](../reader.md#view-files) with its declarations, and the reader converts the
recording with it:

```sh
reader/target/release/eventtrace perfetto <view> run run/run.perfetto-trace
reader/target/release/eventtrace waterfall <view> run run/run.waterfall
```

## Testing the package

From the EventTrace checkout. The checks that read the recordings back with the reader, and with `protoc`, are
skipped when those are missing:

```sh
cargo build --release --manifest-path reader/Cargo.toml
PYTHONPATH=software/python EVENTTRACE_BIN=$PWD/reader/target/release/eventtrace python3 -m unittest discover \
  -s software/python/tests -v
```

Run them again with `python3 -O`, which checks what the writer skips without checks.

## What differs from the RTL implementations

- The model owns its objects: it chooses their IDs, and nothing tracks their lifetimes or fields, so the model must
  keep the rules the RTL implementations check.
- There are no collections or queries. The model calls an event on the object it acts on.
- An object's fields have no properties, `const`, `setOnce`, or `mutable`: those are what the RTL runtime enforces.
- Declarations are checked when the class is declared and when the writer opens, and values when they are recorded,
  rather than at elaboration.
