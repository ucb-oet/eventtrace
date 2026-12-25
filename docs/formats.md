<!-- The contract for the trace and the manifest, for writing your own tools: the bundle that holds them, the
     manifest's fields, the trace's records, and what a trace means. -->

# Trace and manifest formats

A trace is meaningful only with its design's manifest. The trace format, ETBF (EventTrace binary format), described
below, is the same for every design. The manifest, written by the design's producer (see [Bundles](#bundles) for
when), names what the trace's numbers refer to: each site's event, each event's fields, the object types, and the
enums.

To read traces from Rust, use the reader's library rather than parsing them yourself. It is the `eventtrace-reader`
crate in `reader/`, imported as `eventtrace_reader`: `Manifest::load` reads a manifest, `Events::open` reads a trace
with it, one decoded record at a time, and `Waits` pairs the records that begin and end each wait.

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
- A file converted from the trace keeps its name: `<workload>.waterfall` and `<workload>.perfetto-trace`, and
  `<workload>.tables` for the folder of its tables.
- A bundle holds one run, so that no two runs write one file, even when they run at the same time.

A producer given the trace's path, as in `+eventtrace=dhrystone/dhrystone.etbf`, writes the bundle in the trace's
folder, creating it if missing: every producer writes the manifest there when the trace opens, named as the design is
named, by the Chisel flow, the design's C++ for SystemVerilog OET, or the model. Chisel OET's generated C++ carries
the manifest from elaboration, so no flow copies it.

## The manifest

The manifest is a JSON object with four lists, `events`, `objects`, `enums`, and `sites`.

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
  width); every other type has a `width`, its bits, from 1 to 64. A field that some site leaves `Absent` has
  `"optional": true`. No field is named `cycle`, `event_id`,
  `site_id`, or `subject`, which every record already has.
- An `Id` field that names what the subject waits on has `"role": "blocked_by"`, and one that names what aborted it
  `"role": "aborted_by"`, whatever the field's name; RTL names it `by`. Only an event with a blocking site has a
  `blocked_by` field, and only an `abort` event an `aborted_by` field. An event has at most one field with a role, and
  none with `parent`, which only an object's field has.
- A field that assigns its subject's field of the same name has `"assigns": true`; any other field is a value the
  event captures. The sites of one event agree on it, except that a site leaving a captured field `Absent` may share
  an event whose other sites assign it. A record that leaves such a field absent assigns nothing.

`objects`: one entry per object type, sorted by name, with its fields in declaration order. In an RTL manifest, each
field also has its `property`: `const`, `setOnce`, or `mutable`, which the RTL runtime enforces; a software producer's
manifest leaves `property` out, since nothing checks it there. A field declared with `parent` has `"role": "parent"`,
the only role an object's field may have. No field takes a name that every record already has, as for events.

`enums`: each enum that some field uses, by its simple name, with its variants' values in declaration order:

```json
{"name": "FetchStage", "values": {"S1": 0, "S2": 1, "Miss": 2, "Queue": 3, "Buffer": 4}}
```

The variants' order carries no meaning in a trace; a view may use it as its default order of stages. A field of an
enum may hold a value that is no variant, as a hardware register can; readers show it by its number, as `FetchStage(6)`.

`sites`: one line per site, mapping the site ID that every event carries to its event name, where the site is, and its
source location. Site IDs are numbered from 0 without gaps, and listed in ID order, so the n-th line is site n − 1.
A site is one annotation in one instance of its module in an RTL design, and one event recorded under one scope in a
software model. `instance` is the module's instance path, or the scope, which stands for one.
`instance` and `source` are optional: SystemVerilog OET, whose sites have no single place in the design, leaves them
out. A site whose records find their subject blocked, and so begin [waits](#waits), has
`"blocks": true`:

```json
{"site_id": 0, "event_name": "fetch.lookup", "instance": "TestHarness.chiptop0.system.tile_prci_domain.element_reset_domain.rockettile.frontend", "source": "generators/rocket-chip/src/main/scala/rocket/Frontend.scala:399"}
```

## The trace

A trace is an ETBF file, written as the simulation runs: a header, then chunks of records. Records carry no field
names or tags, since the manifest gives each site's layout, and no cycle per record, since each cycle's records
follow a cycle marker. A record is an event, or the end of a [wait](#waits).

Integers are either fixed-size, little-endian, or varints: unsigned LEB128, seven bits per byte from the lowest, with
the top bit set on every byte but the last, at most 10 bytes, and a value that fits 64 bits.

### The header

The first 40 bytes:

| Bytes | Contents |
|---|---|
| 0–5 | The magic, the ASCII text `UCBOET`. |
| 6–7 | The format's version, 4, as a 16-bit integer. |
| 8–39 | The SHA-256 of the manifest file's bytes, exactly as written, as 32 bytes. |

A reader refuses a trace with another magic or version, or whose hash does not match its manifest.

### Chunks

The rest of the file is chunks, one after another. A chunk is a 12-byte header and a payload:

| Bytes | Contents |
|---|---|
| 0–7 | The cycle of the chunk's first records, as a 64-bit integer. |
| 8–11 | The payload's length in bytes, as a 32-bit integer. |

A chunk holds at least one record and ends at the end of a cycle, so a cycle's records are never split between
chunks, and a reader can decode any chunk by itself; pairing an end with the event that began its wait takes the
chunks before it. A reader can also skip a chunk by its length, to find the one holding a given cycle without decoding
the others. The writer chooses the chunks' sizes; a writer keeps one chunk in memory until it is complete, so a small
size, such as 1 MiB, also bounds what a crash loses.

The last chunk alone may have an empty payload. Its cycle, after the last cycle of the chunks before it, is the
trace's last cycle: the last cycle its writer completed, when no record of it was written. Writers write it when they
close the trace, and when the recording window stops.

### Records

A payload is a sequence of records, each starting with a varint code:

- `0`, a cycle marker, followed by a varint Δ of at least 1: the records after it are at the previous cycle plus Δ.
  A payload starts with a record other than a cycle marker, at the chunk's cycle.
- `1`, the end of a wait, followed by a varint d of at least 1: with N events before it in the trace, it ends the
  wait that event N − d began. It is not an event, and takes no number. A cycle's ends come before its events, in the
  order of the events that began their waits, and a cycle may hold ends only.
- `2` and `3` are reserved. A reader refuses a trace with one.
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

A reader refuses a trace that breaks a rule of this section, of its chunks, or of its varints. That includes an end
whose d is 0 or more than the events before it, an end naming an event that began no wait still open (one not from a
blocking site, or whose wait an end or its subject's end already ended), an end after an event of its cycle, and a
cycle past 2^64 − 2. It gives the records before the first record that breaks one, and then stops with an error.

A reader also refuses a manifest that breaks a rule of [the manifest](#the-manifest), when it loads it, before any
record. It checks every rule the manifest alone can show: the lists' order and unique names; each field's type, its
width, and the object type or enum it names; reserved names; where roles go and how many; that a field marked
`assigns` names a field of its subject's type, of the same type; that each create event of a type with a parent
assigns the parent field and no other event does; that only events with a subject have a lifecycle or a blocking
site; at most 64 optional fields per event; that every enum listed is used; and the sites' numbering and events.

A trace may end in the middle of a chunk, if its simulation stopped without finishing it. A reader decodes the
chunk's complete records and reports that the trace is cut off. A trace may also be compressed as a whole, with gzip
or zstd; readers detect it by its first bytes.

## What a trace means

- An object is its type and ID. IDs are unsigned 64-bit values, unique within their object type for the recording, so
  an ID is never used again. The RTL runtime allocates them from 0; a software model supplies its own, which may be
  sparse.
- An object lives from the event that the manifest marks as its `create` to the one marked as `complete` or `abort`,
  or to the end of the trace if it has none. Its events are those with it as their subject.
- A trace has one clock. A cycle is an edge of the clock that every traced site runs on, counted from the start of
  the simulation; a software model gives each event its cycle. Cycles run from 0 to 2^64 − 2, the last valid cycle,
  so that the cycle after any event's, from which its effects hold, is a cycle too.
- A trace starts at its first record, and says nothing about the cycles before it.
- An event at cycle c sees the state from before clock edge c. Its effects, such as creating or ending its
  subject or assigning a field, hold from cycle c+1.
- The events of one cycle happen together. Their order, by site ID, is not causal, so an object's ending event may
  come before another of its events in the same cycle.
- An event's fields include both the values its site captured and the values it assigned to its subject's fields,
  which the manifest marks `assigns`.
- A trace may hold only a window of the simulation. The objects created before the window are not in the trace: none
  of their events is written, inside the window or after it, so every object in a trace has its create event there.
  Objects keep the IDs they had from the start of the simulation.

### Objects' lives

Every producer guarantees these rules, which follow from the timing above. Chisel OET and SystemVerilog OET check them
as their pages say; the software producers' writers check none of them, so the model keeps them.

- An object created at cycle c exists from cycle c + 1. In cycle c, only its create event names it.
- An object ended at cycle e, by an event that completes or aborts it, still exists in e. Other events of e may name
  it, but none may change it: no event assigns one of its fields, and it neither joins nor leaves a collection. No
  event names it after e.
- No field of an object is assigned twice in one cycle. Assigning a field the value it already holds is still an
  assignment.
- Each ID is created once. Each create's ID is higher than that of every earlier create of its type in the trace, in
  the order the trace holds them: by cycle, then by site, then in recording order. IDs may skip values.
- A field of type `Id` names an object that exists at its event: one created in an earlier cycle and not ended before
  it, so one that ends in the event's cycle may be named. The value stays valid after that object ends. Such a field
  may also name an object created before the recording window, which the trace does not hold.
- An object type has at most one field with the role `parent`. Its create event sets it, and no other event assigns
  it.

A reader checks two of them, and refuses a trace that breaks one: a create whose ID is not above the latest ID created
of its type, and any other event whose subject is not live, created in an earlier cycle and not ended before the
event's cycle, which takes in events on an object never created in the trace and events after an object's end. As for
the trace's other rules, it gives the records before the event, and then stops with an error. It cannot tell an `Id`
field naming an object created before the window from one naming no object, so it checks no field.

### Waits

A wait is a time its subject is blocked: waiting, rather than making progress. The trace and the manifest alone say
when, whatever a view draws.

- A wait is identified by its subject, its blocking event's name, and that event's field values, from any site of the
  event with `"blocks": true`. A record from such a site begins a wait, and holds from its cycle on.
- An end at cycle e ends the wait whose beginning it names: the wait holds through cycle e − 1.
- An event at cycle c that completes or aborts a subject ends the subject's open waits at c + 1, with no end.
- A wait still open when the trace ends holds through the trace's last cycle: the cycle of the final empty chunk, if
  the trace has one, else the last cycle decoded. This holds alike for a trace closed normally, one cut off, and one
  whose recording window stopped.
- A subject is blocked in exactly the cycles that any of its waits holds. Stages take no part: a wait goes on across a
  change of stage, and a stage need not end one.

A producer reports a wait in every cycle it holds, and its writer writes the first report, which begins the wait, and
an end in the first cycle without one, as [Waits](software/producers.md#waits) describes for every writer. Since an
object created before a recording window is not in the trace, neither are its waits.
