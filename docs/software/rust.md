<!-- How to add the Rust producer to a model and record its events with it: object types on the model's own structs,
     values, events, recording through the object or a plain handle, sources without a subject, the writer, timing,
     what is checked, and what differs from the RTL implementations. -->

# Recording from Rust

The Rust producer, the `eventtrace-rs` crate in `software/rust/`, records a Rust model's events. A software model
already owns its time and its objects, so the producer only declares them and records what the model reports: it keeps
no copy of the objects' state and has no collections or queries. It writes the same trace and manifest as the RTL
implementations, so the reader and viewers read the recording as they read an RTL design's (see
[Overview](../overview.md)).

## Installing

The crate needs Rust 1.88 or newer, and no Chipyard, Chisel, or Python. Add a release from git,
by its tag, to the model's `Cargo.toml`:

```toml
[dependencies]
eventtrace-rs = { git = "https://github.com/ucb-oet/eventtrace", tag = "rust/v7.0.0" }
```

To work on the crate itself, depend on an EventTrace checkout instead, as
`eventtrace-rs = { path = "<checkout>/software/rust" }`.

## An example

The model marks its own struct as an object type, and declares the type's events in a trait beside it. It calls the
events through the object's `et()` as it runs:

```rust
use eventtrace_rs::{Enum, Writer, events, object};

#[derive(Enum, Clone, Copy)]
enum Stage {
    Fetch = 0,
    Execute = 1,
}

#[object(name = "instruction", extra_fields(stage: Stage))]
struct Instruction {
    #[id]
    id: u64,
    #[field]
    pc: u64,   // the instruction holds it, so events read it
    word: u32, // the model's own: not traced
}

#[events(Instruction)]
trait InstructionEvents {
    #[event(create, stage = Stage::Fetch)]
    fn fetch(&self, cycle: u64, pc: u64);
    #[event]
    fn issue(&self, cycle: u64, stage: Stage);
    #[event(complete)]
    fn complete(&self, cycle: u64);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let writer = Writer::builder("run/run.etbf", "model")
        .register::<InstructionEvents>("core")
        .open()?;
    writer.enable();
    let i = Instruction { id: 42, pc: 0x100, word: 0x13 };
    i.et().fetch(1); // pc read from the instruction
    i.et().issue(2, Stage::Execute);
    i.et().complete(5);
    writer.close()?;
    Ok(())
}
```

This writes the run's [bundle](../formats.md#bundles), `run/`: the trace, `run.etbf`, and beside it the model's
manifest, `model.eventtrace.json`. Instruction 42 is created at cycle 1 in `Fetch` at PC 0x100, moves to `Execute` at
cycle 2, and completes at cycle 5.

## Object types

`#[object(name = "...")]` makes one of the model's structs an object type, named in the trace by `name`. The struct is
otherwise unchanged: the model builds, stores, and passes it as before. It must have named fields and no generics.

- Its ID is the field marked `#[id]`, or what a method returns, as `#[object(name = "uop", id = Self::trace_id)]` for
  an object whose ID the model computes, such as from its instruction's ID and its index. Every object type has
  exactly one. The model chooses the IDs; they must be unique within the type for the recording, and each create's ID
  higher than the earlier ones of its type (see [Objects' lives](../formats.md#objects-lives)). They may be sparse.
- A field marked `#[field]` is one the object holds. Events read it from the object.
- A field marked `#[parent(Type)]` holds the ID of the object it came from, of the object type `Type`. It is a field
  the object holds, and its create event must record it.
- `extra_fields(name: Type, ...)` in the attribute declares trace-only fields, which the struct does not hold, such as
  the stage of a model that knows where an object is from the register holding it. Events take them as parameters, or
  set them by a constant.

Fields without a marker are the model's own and are not traced. `#[width(n)]` narrows a held integer field to `n` bits.
The manifest lists the fields without the RTL's properties (see [the manifest](../formats.md#the-manifest)).

## Values

A field's type is one of:

- `bool`;
- an unsigned integer, `u8` to `u64`, or a signed one, `i8` to `i64`, of its type's width, which `#[width(n)]`
  narrows to `n` bits;
- an enum that derives `Enum`;
- `Id<T>`, the ID of an object of the object type `T`, made with `Id::new(id)` or `id.into()`. `T` must be registered
  with the writer.

`Option<T>` makes an event's field optional, and `None` records it as absent; an event may have at most 64 optional
fields.

`#[derive(Enum)]` makes a fieldless enum a field type. Its width is that of its largest value, and the manifest names it
by its Rust name, or by `#[enum_name = "..."]`, so two enums of one name must have the same variants. A model that
traces an enum of another of its crates derives `Enum` in that crate.

## Events

`#[events(Type)]` on a trait declares the events of the object type `Type`, an `#[object]` struct in scope. Each
method is an event, marked `#[event]`, without a body. Its first parameters are `&self` and `cycle: u64`, and each other
parameter is a field. The event's name is the object type's name and the method's, as `instruction.issue`.

- `#[event(create)]`, `#[event(complete)]`, or `#[event(abort)]` makes the event create or end its subject.
- A parameter with the name of one of the object's fields assigns it, from the next cycle, must have its type, and is
  marked `"assigns": true` in the manifest; `None` for an optional one assigns nothing. A held field, `#[field]` or
  `#[parent]`, is read from the object, as `pc` in `fetch`. An extra field is a parameter, as `stage` in `issue`, or a
  constant given to `#[event]`, as `stage = Stage::Fetch` in `fetch`.
- Any other parameter is a field of the event alone. `#[width(n)]` narrows it.
- `#[event(blocks)]` says that the event finds its subject blocked, waiting rather than making progress. Record it in
  every cycle the wait holds; the writer writes where each wait begins and ends, as [Waits](producers.md#waits)
  describes. Only an object's event blocks. A field marked `#[blocked_by]` names what it waits on:

  ```rust
  #[event(blocks)]
  fn stall(&self, cycle: u64, #[blocked_by] by: Option<Id<Instruction>>);
  ```
- A field marked `#[aborted_by]` names the object that aborted the subject.

The macro replaces the trait with a struct of its name, the plain handle, and gives the object `et()`, which the
model records through.

## Recording

`obj.et().event(cycle, ...)` records an event of `obj`. It reads the object's ID and the held fields the event records,
and takes the rest as arguments, in the order the trait declares them. It records through the writer enabled on the
thread, and records nothing while none is.

A trait registered under several scopes is recorded through `obj.et_in(scope)`, which names the scope.

Where the model has an object's ID but not the object, it records through the plain handle, which the writer hands out:

```rust
let et: InstructionEvents = writer.events("core");
et.fetch(1, 42, 0x100); // the cycle, the subject's ID, then every field, the held ones too
```

## Sources without a subject

`#[events(name = "...")]` on a trait declares events without a subject, named after `name`, as `Registers.write`. They
cannot have a lifecycle. They are recorded through the plain handle.

```rust
#[events(name = "Registers")]
trait RegisterEvents {
    #[event]
    fn write(&self, cycle: u64, index: u8, value: u64);
}

let registers: RegisterEvents = writer.events("core");
registers.write(7, 3, 0x2a); // at cycle 7, register 3 is written 0x2a
```

To plot such an event's values over time, the model's [view file](../reader.md#view-files) names it as a counter,
as in `{"counter": "Registers.write", "value": "value", "keys": ["index"]}`.

## The writer

`Writer::builder(path, design)` starts opening a trace. `design` names the model, for its manifest's file.

- `.register::<E>(scope)` registers the events trait `E` with a scope, a name for where in the model its events
  happen, such as `"core"`, which stands for an instance path. A trait may be registered under several scopes, but
  not twice under one. The writer must know every trait before the trace opens: the trace's header holds a hash of
  the manifest, so no declaration can be added during the run.
- `.unordered()` makes the writer unordered, as [Timing](#timing) describes.
- `.chunk_bytes(n)` sets the chunk size, 1 MiB by default; a size of 0 counts as 1.
- `.windowed()` starts the writer with its [recording window](producers.md#recording-window) closed. The model opens
  it with `writer.start_window(cycle)` and closes it with `writer.stop_window(cycle)`, both cycles written, as in
  `if pc == roi_begin { writer.start_window(cycle) }`. Without `.windowed()`, the window is open from the first cycle,
  and `stop_window` still ends it. A call that misuses the window panics.
- `.open()` writes the manifest and opens the trace. It returns an `OpenError`: `Declaration` for a declaration the
  manifest cannot hold or a trace path ending in `.gz` or `.zst`, and `Io` for a file that cannot be written.

The manifest has every event of the registered traits, recorded or not, and one site for each event of each
registration. A site's `instance` is its scope and its `source` the method's file and line. Sites are numbered in
registration order, and within a trait in declaration order.

The manifest goes beside the trace, as `<design>.eventtrace.json`, so that the trace's folder is the run's bundle; the
writer creates the folder if it does not exist. Give each run a folder of its own. The trace is plain ETBF; see
[Output](producers.md#output) for compressing it. The writer holds only the chunk being built and the cycles it has
not advanced past, so a run that ends without `close()` loses at most those.

`writer.enable()` turns tracing on for the thread, so that `obj.et()` records through the writer, until
`writer.disable()`, `close()`, or the writer is dropped. Enabling a second writer on the thread panics. A writer
records on the thread that opened it; it cannot be sent to another.

`writer.flush()` writes the cycles the writer has advanced past to the file, and keeps the others. `writer.close()`
writes the last cycle and closes the trace. Both may be called again, and do nothing then. Without `close()`, the
trace closes when the writer and every plain handle taken from it are dropped, ignoring write errors; dropped while a
panic unwinds, it instead keeps only the cycles the writer has advanced past, and drops the ones it holds (see
[Abnormal end](producers.md#timing)). With `panic = "abort"`, nothing runs, and the trace keeps only the chunks
already written.

The first error writing the trace ends it: the writer writes nothing more and retries nothing, and the next `flush()`
or `close()` returns the error. Recording calls return nothing, so they keep accepting events, which are not written.
A cycle that would make a chunk's payload pass 4 GiB ends the trace in the same way, with an `InvalidData` error.

## Timing

The model passes each event's cycle, a `u64` from 0 to 2^64 − 2, the last valid cycle, as it is. A site may record any
number of events in one cycle. The writer follows the [timing rules](producers.md#timing) that every software producer shares:

- The writer is ordered by default. A model that records events ahead of the cycle it simulates opens it with
  `.unordered()`, and calls `writer.advance(cycle)`.
- A call the rules reject panics.

The timing is the RTL implementations': an event's effects, such as assignments and its subject's creation or end,
hold from the next cycle, while a blocked event describes its own cycle (see [Timing](../overview.md#timing)).

## What is checked

When the model compiles:

- each field's type, its marker, and its role, which needs an `Id`: `#[blocked_by]` only on an `#[event(blocks)]`,
  `#[aborted_by]` only on an `#[event(abort)]`, and at most one field with a role per event; a parameter named after a
  `#[parent]` field assigns it, and the parent role stays the object field's;
- that no field, of an object or an event, is named `cycle`, `event_id`, `site_id`, or `subject`, which every record
  already has;
- one ID per object type;
- that each event method starts with `&self` and `cycle: u64`, has no body, names each parameter, and has at most one
  lifecycle;
- that an event's constants set its object's extra fields, that a parameter named after an object field has its type,
  and that a create event records the object's parent, if it has one;
- that an event has at most 64 optional fields, and that an event without a subject has no lifecycle and does not
  block;
- that `obj.et()` is not given a field the object holds.

When the writer opens:

- that every `Id` field's object type is registered;
- that declarations of one object type, event, or enum name agree;
- that no trait is registered twice under one scope, that `design` names a file, without a `/`, and that the trace and
  the manifest have different paths.

When an event is recorded: that the writer is open, that the cycle is at most 2^64 − 2 and not before the last the
writer advanced to,
that every value fits its width, and, through the plain handle, that the subject's ID fits its object's ID type, such
as 8 bits for an `#[id]` field of type `u8`. A call that fails panics before recording anything, so the trace stays as
it was. `obj.et()` also panics if the enabled writer did not register the object's events trait.

Release builds, without `debug_assertions`, skip the checks of values and subject IDs, and a wrong one makes a trace
the reader refuses. They still check the rest.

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

## Testing the crate

From the EventTrace checkout:

```sh
cargo test --manifest-path software/rust/Cargo.toml
cargo test --release --manifest-path software/rust/Cargo.toml --test record   # what release builds skip
```

The tests record with the crate and read the recordings back with the reader's library. `tests/ui/` holds misuses
that must not compile. Each names, on a `// expect: ` line, text the compiler's output must contain: the macros' own
message, or the rustc error code, such as `E0308`, for a misuse that rustc itself rejects. Only that text is compared,
so the tests pass on any Rust version; after changing a message, update the cases that name it.

## What differs from the RTL implementations

- The model owns its objects: it chooses their IDs, and nothing tracks their lifetimes or fields, so the model must
  keep the rules the RTL implementations check.
- There are no collections or queries. The model calls an event on the object it acts on.
- An object's fields have no properties, `const`, `setOnce`, or `mutable`: those are what the RTL runtime enforces.
- Declarations are checked when the model compiles and when the writer opens, and values when they are recorded,
  rather than at elaboration.
