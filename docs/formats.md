<!-- The contract for the trace and the manifest, for writing your own tools: the bundle that holds them, the
     manifest's fields, the trace's records, what a trace means, and the optional metadata of software producers'
     manifests. -->

# Trace and manifest formats

A trace is meaningful only with its design's manifest. The trace format, ETBF (EventTrace binary format), described
below, is the same for every design. The manifest, written by the design's producer (see [Bundles](#bundles) for
when), names what the trace's numbers refer to: each site's event, each event's fields, the object types, and the
enums.

To read traces from Rust, use the reader's library rather than parsing them yourself. It is the `eventtrace-reader`
crate in `reader/`, imported as `eventtrace_reader`: `Manifest::load` reads a manifest, and `Events::open` reads a trace
with it, one decoded event at a time.

## Bundles

A run's trace and its design's manifest travel together in a bundle, a folder holding one run:

```
dhrystone/
  TracedRocketConfig.eventtrace.json   the design's manifest
  dhrystone.etbf                       the run's trace
  dhrystone.waterfall                  converted from the trace
```

- The manifest is `<design>.eventtrace.json`, named after the design, so that a copy still says what it describes.
- The trace is `<workload>.etbf`, with `.gz` or `.zst` added when it is compressed. `<workload>` says what ran,
  usually the program, since viewers title a recording by its file name.
- A file converted from the trace keeps its name: `<workload>.waterfall` and `<workload>.perfetto-trace`.
- A bundle holds one run, so that no two runs write one file, even when they run at the same time.

A producer given the trace's path, as in `+eventtrace=dhrystone/dhrystone.etbf`, writes the bundle in the trace's
folder. SystemVerilog OET and the software producers write the manifest there themselves when the trace opens, named
as the design's C++ or the model names the design. Chisel OET writes the manifest once, at elaboration, so the build
flow copies it into each run's bundle, as Chipyard's does.

## The manifest

The manifest is a JSON object with four lists, `events`, `objects`, `enums`, and `sites`. A software producer's
manifest may add a fifth, [`counters`](#optional-metadata-from-software-producers).

`events`: one entry per event name, sorted by name:

```json
{
  "name": "fetch.lookup",
  "subject": "fetch",
  "lifecycle": "create",
  "fields": [
    {"name": "pc", "type": "UInt", "width": 40},
    {"name": "stage", "type": "Enum", "enum": "FetchStage", "width": 3}
  ]
}
```

- `subject` is the type of the event's subject, and is missing for an event without one.
- `lifecycle` is `create`, `complete` (the event ends its subject normally), or `abort` (it ends its subject before
  the subject finished its work), and is missing for any other event.
- `fields` are sorted by name. That is the order the trace's values follow. A field's `type` is `Bool`, `UInt`,
  `SInt`, `Enum` (with `enum`, the enum's name), or `Id` (with `object`, the type of the object it names, and no
  width). A field that some site leaves `Absent` has `"optional": true`. The field `by` of `abort` or `blocked` has
  `"role": "aborted_by"` or `"role": "blocked_by"`.

`objects`: one entry per object type, sorted by name, with its fields in declaration order. In an RTL manifest, each
field also has its `property`: `const`, `setOnce`, or `mutable`, which the RTL runtime enforces; a software producer's
manifest leaves `property` out, since nothing checks it there. A field declared with `parent` has `"role": "parent"`.

`enums`: each enum that some field uses, by its simple name, with its variants' values in declaration order, which
views use as the order of an enum's stages:

```json
{"name": "FetchStage", "values": {"S1": 0, "S2": 1, "Miss": 2, "Queue": 3, "Buffer": 4}}
```

`sites`: one line per site, mapping the site ID that every event carries to its event name, its module's instance
path, and its source location. `instance` and `source` are optional: a producer whose sites have no single place in
the design leaves them out. A site whose records find their subject blocked has `"blocks": true`:

```json
{"site_id": 0, "event_name": "fetch.lookup", "instance": "TestHarness.chiptop0.system.tile_prci_domain.element_reset_domain.rockettile.frontend", "source": "generators/rocket-chip/src/main/scala/rocket/Frontend.scala:399"}
```

`blocks: true` observes blocking during the event's own cycle `c`. Unlike an
object-field assignment, this observation is not delayed to `c+1`. Emit once on
entering a wait, or when its cause changes; repeated observations coalesce.
Blocking clears on an actual change of the view's stage field or on object
termination. Reassigning the same stage leaves it active. The cycle containing
the stage-changing or ending event is the progress/departure cycle and is not
counted as held; its field/lifetime effects still take effect from `c+1`.
For example, blocking observed at 3 and issue at 6 yields held cycles 3, 4, 5,
with the next stage starting at 7. No separate resume event is required. A wait
without a closing transition is drawn through the recorded window. This rule is
shared by all producers.

## The trace

A trace is an ETBF file, written as the simulation runs: a header, then chunks of records. Records carry no field
names or tags, since the manifest gives each site's layout, and no cycle per event, since each cycle's events follow
a cycle marker.

Integers are either fixed-size, little-endian, or varints: unsigned LEB128, seven bits per byte from the lowest, with
the top bit set on every byte but the last, at most 10 bytes, and a value that fits 64 bits.

### The header

The first 40 bytes:

| Bytes | Contents |
|---|---|
| 0–5 | The magic, the ASCII text `UCBOET`. |
| 6–7 | The format's version, 2, as a 16-bit integer. |
| 8–39 | The SHA-256 of the manifest file's bytes, exactly as written, as 32 bytes. |

A reader refuses a trace with another magic or version, or whose hash does not match its manifest.

### Chunks

The rest of the file is chunks, one after another. A chunk is a 12-byte header and a payload:

| Bytes | Contents |
|---|---|
| 0–7 | The cycle of the chunk's first events, as a 64-bit integer. |
| 8–11 | The payload's length in bytes, as a 32-bit integer. |

A chunk holds at least one event and ends at the end of a cycle, so a cycle's events are never split between chunks,
and a reader can decode any chunk by itself. A reader can also skip a chunk by its length, to find the one holding a
given cycle without decoding the others. The writer chooses the chunks' sizes; a writer keeps one chunk in memory
until it is complete, so a small size, such as 1 MiB, also bounds what a crash loses.

### Records

A payload is a sequence of records, each starting with a varint code:

- `0`, a cycle marker, followed by a varint Δ of at least 1: the events after it are at the previous cycle plus Δ.
  A payload starts with an event, at the chunk's cycle.
- `1`, `2`, and `3` are reserved. A reader refuses a trace with one.
- Any other code `c` is an event of the site `c − 4`, which the manifest must list, followed by:
  1. its subject's ID, as a varint, if the event has a subject;
  2. its absent mask, as a varint, if the event has optional fields: bit j is set when its j-th optional field, in
     the event's field order, is absent, and no bit beyond the event's optional fields is set;
  3. the value of each of its fields that is present, as a varint, in the event's field order. A `UInt`, `Bool`, or
     enum is its value, and an `Id` the object's ID. An `SInt` is its 64-bit two's-complement value, ZigZag-encoded:
     0, −1, 1, −2, and so on become 0, 1, 2, 3.

Cycles increase through the trace, and each appears once. Every value fits its field's width. For example, Rocket's
`fetch.lookup` at site 0, creating fetch packet 0 with `pc` 0x10000 and `stage` `S2`, is the six bytes
`04 00 80 80 04 01`: the code, the subject, then `pc` and `stage`; and a cycle marker for the next cycle is `00 01`.

Event IDs are not stored. Events are numbered from 0 in the order the trace holds them, through the whole trace.

A reader refuses a trace that breaks a rule of this section, of its chunks, or of its varints. It gives the events
before the first record that breaks one, and then stops with an error.

A trace may end in the middle of a chunk, if its simulation stopped without finishing it. A reader decodes the
chunk's complete records and reports that the trace is cut off. A trace may also be compressed as a whole, with gzip
or zstd; readers detect it by its first bytes.

## What a trace means

- An object is its type and ID. IDs are unsigned 64-bit values, unique within their object type for the recording.
  The RTL runtime allocates them from 0; a software model supplies its own, which may be sparse.
- An object lives from the event that the manifest marks as its `create` to the one marked as `complete` or `abort`,
  or to the end of the trace if it has none. Its events are those with it as their subject.
- An event at cycle c sees the state from before clock edge c. Its effects, such as creating or ending its
  subject or assigning a field, hold from cycle c+1.
- The events of one cycle happen together. Their order, by site ID, is not causal, so an object's ending event may
  come before another of its events in the same cycle.
- An event's fields include both the values its site captured and the values it assigned to its subject's fields.
- A trace may hold only a window of the simulation. Objects keep the IDs they had from the start of the simulation,
  and an object created before the window appears without its create event, so a reader only knows the fields that
  later events give.

## Optional metadata from software producers

A software producer's manifest may also declare `counters`. They are optional and do not change the trace format or
its version.

```json
{
  "counters": [
    {"event": "RegisterTrace.write", "value": "value", "keys": ["regfile", "index"]}
  ]
}
```

A counter is a subjectless numeric event. Its event, emitting scope, and ordered
key values identify a Perfetto counter track. Its value is plotted at the event's
cycle. Raw unsigned values retain all 64 bits; Perfetto counter plotting uses
floating point for values above signed 64-bit range.

RTL manifests do not declare counters.
