<!-- How to read traces with the `eventtrace` command: building it, its text output, the view files and the
     disassemblers they name, and the Perfetto, waterfall, and tables converters. -->

# Reading traces

The reader is the `eventtrace` command, in `reader/`, written in Rust. Build it with Cargo:

```sh
cargo build --release --manifest-path reader/Cargo.toml
```

Every subcommand reads a run's [bundle](formats.md#bundles), the folder holding its design's manifest and its trace:

| Command | Output |
|---|---|
| `eventtrace dump <bundle>` | Every event as a line of text, on standard output. |
| `eventtrace perfetto <view> <bundle> <output>` | A Perfetto trace, to open at https://ui.perfetto.dev. |
| `eventtrace waterfall <view> <bundle> <output>` | A waterfall file for the illilouette viewer. |
| `eventtrace tables <view> <bundle> <folder>` | A new folder of Parquet tables, to query with a tool such as DuckDB. |

A bundle must hold exactly one manifest, `*.eventtrace.json`, and one trace, `*.etbf`, `*.etbf.gz`, or `*.etbf.zst`;
other files, such as converted ones, may sit beside them. In place of `<bundle>`, a command also takes the manifest and
the trace as two paths, `<manifest> <trace>`, and the trace may then be a named pipe. Plain, gzip, and zstd traces are
told apart by their bytes, not their names. The reader refuses the traces that [the format](formats.md#the-trace)
says a reader refuses, after printing the events before the error, and a manifest that breaks a rule of
[the manifest](formats.md#the-manifest), before reading any record.

## Text output

`dump` prints one line per event: its cycle, its event and site IDs, its name, its subject, and its present fields,
sorted by name:

```
eventtrace cycle=399 event_id=0 site_id=1 instruction.decode subject=instruction#0 bits=0x00000517 pc=0x00010000 stage=Decode
```

and one line per end of a [wait](formats.md#waits): its cycle, and the ID, name, and subject of the event that began
it:

```
eventtrace cycle=407 end begin_id=12 instruction.stall subject=instruction#3
```

When the trace ends with a final empty chunk, which gives its last cycle, the last line says so:

```
eventtrace cycle=1000 last
```

Every command writes a value the same way:

- an enum value by its variant name, or as `Stage(6)` for a value that no variant has;
- an object ID as `type#id`;
- a `UInt` wider than 16 bits, such as an address, in hex padded to its width;
- any other number in decimal.

A field that a site leaves `Absent` is left out of the line.

## View files

The converters need to know how to draw each object type, and which events to plot as counters, beyond what the
manifest says. A view file gives this as JSON: either one view, or a list of views, one per object type, in the order
the viewer offers them, and counters. `tables` uses only a view's `object`, `tracks`, `created_in`, and `disassemble`.
Rocket's is:

```json
[
  {
    "object": "fetch",
    "tracks": "stage",
    "label": "pc",
    "hide": ["use"],
    "created_in": {"lookup": "S1"}
  },
  {
    "object": "instruction",
    "focus": true,
    "tracks": "stage",
    "label": "pc",
    "hide": ["retire"],
    "disassemble": {"bits": "bits", "pc": "pc", "isa": "rv64gc"},
    "created_in": {"decode": "Decode"}
  }
]
```

| Key | Meaning |
|---|---|
| `object` | The object type to draw. A single view may leave it out when the manifest has only one type. |
| `tracks` | Optional. The object's field whose value is its stage, or in Perfetto its track: the events whose manifest entry marks a field of that name `assigns` change it. An enum field's stages follow the order of its variants, then come the values the trace assigns that no variant has; another field's stages are the values it takes, in numeric order. Without it, no object has a stage. An object without a stage, or before an event assigns its first one, is drawn under the name `no stage`. |
| `label` | Optional. The field, or list of fields, that labels each object. By default, Perfetto labels an object by its ID. |
| `hide` | Optional. In Perfetto, the object's events that are neither marked nor draw arrows. A wait that a hidden event begins is still drawn. |
| `disassemble` | Optional. The fields that hold an instruction and its PC, and what decodes it: `isa`, a RISC-V core's ISA string, of which only XLEN and the C extension change decoding, or `command`, a program for another instruction set, as [Other instruction sets](#other-instruction-sets) describes. Each object's label is followed by the instruction. A RISC-V instruction is written as `objdump -M no-aliases` writes it, with a PC-relative target made absolute. |
| `created_in` | Optional, and only with `tracks`. The create events whose object is already in a stage in the cycle of the event, each with that stage: a variant name for an enum field, as in `{"decode": "Decode"}`, or a number for another field. Such an object is drawn from the cycle of its create event, in that stage; any other is drawn from the next cycle, in the stage its create event assigns. The trace does not say which case holds, so the view does. A create event that can block must have an entry, since its wait starts in the cycle of the event; the reader refuses a view without one. |
| `focus` | Optional. `true` for the object type in focus when a waterfall file opens, drawn in full; at most one view may set it. Without it, the first type is in focus. |

A list may also hold counters: events without a subject whose values `perfetto` plots over time, as in
`{"counter": "Registers.write", "value": "value", "keys": ["index"]}`. `counter` names the event, `value` the field
holding its value, and `keys`, optional, the fields whose values, with the scope of the site that records it, pick its
track. Neither the value nor a key may be an optional field, so that every record has both. A file may be one counter, or a list of counters only, for a design without objects; the waterfall, which draws
no counters, needs at least one view.

A view names a design's object types, fields, events, and stages, so it lives with the design's annotations. Chipyard
keeps the views of Rocket, Saturn, and Sodor in `generators/chipyard/src/main/resources/eventtrace/views/`.

What an object's end means, which field names its parent, and which events find it blocked are not in the view: they
come from the manifest, as the annotations declared them with `complete` or `abort`, `parent`, and `blocked`.

### Other instruction sets

A core whose instructions are not RISC-V's, such as an accelerator's, names a disassembler that its instruction set's
owner provides, in place of an ISA string:

```json
"disassemble": {"bits": "bits", "pc": "pc", "command": ["atlas-dasm"]}
```

`command` is a program and its arguments, and the program is found on `PATH` unless it is a path. The reader starts it
once, and for each instruction it has not seen yet, writes a line with the PC and the bits in hex, such as `100 13`,
and reads one line back: the instruction's text, or an empty line if the bits do not decode, which the label shows as
`unknown 0x13`. The program must flush each answer. The reader stops with an error if the program cannot start or
stops answering.

## Perfetto

`perfetto` draws one track per stage of each object type, with a slice for each object while it is in that stage: the
track `no stage` first, if some object is drawn without a stage, then one per value of the `tracks` field. Every field that an
object's create event sets, except the track field, becomes an argument of its slices.

An event that changes the track field's value begins a new slice. The object's other events, except its create event
and those that the view hides, are marked at their cycle on its track, and so is an event that sets the stage the
object is already in. An Id field names another object. If the view draws that object's type, the field draws an arrow
from a mark on that object's track to the event, for example from the blocker to a stall.

A [wait](formats.md#waits) is a slice inside its object's slice, named after the event that began it, even one the
view hides, with the event's fields as arguments, from the wait's first cycle to its end; the blocker's arrow ends
at it, unless the view hides the event. Slices on a track nest, so a wait is cut where its object's slice changes, and where a wait of the object that
began before it ends; each piece continues it, and only the first ends its arrows.

Time is one nanosecond per cycle, so Perfetto's time axis reads in cycles. Objects that hold the same value at the
same time get separate lanes.

`perfetto` plots each counter that the view file names, as [View files](#view-files) describes, under a track
`Counters`: one track for each scope and each set of the counter's key values, set to the counter's value at each of its
records' cycles. An unsigned value above the signed 64-bit range is plotted as floating point.

## Waterfall

`waterfall` writes one row per object, with its stages, label, how it ended, and its events. The rows are in parent
order: each object is followed by its children, the objects that name it as their parent. The file is illilouette's
`waterfall.proto`, of which `proto/waterfall.proto` is a copy. Open it in illilouette.

A row's stages are its type's: `no stage` first, if some object is drawn without a stage, then those of the `tracks` field, as
[View files](#view-files) gives them; setting the stage an object is already in starts no new segment. A row's fields are the object's fields as its create event assigned them, the
create event's fields marked `assigns` but the stage, for every producer.

An object's blocked cycles are those that any of its [waits](formats.md#waits) holds, whatever its stage. Each run of
them within a stage starts a display segment of that stage, whose `held` counts the run; the cycles after it, up to
the next run or stage, are not held.

## Tables

`tables` writes a trace as Parquet files, one per table, for queries over a whole run. It creates the folder, which must
not exist yet, and removes it again if it fails, as on a trace that is cut off. Which tables there are, and their
columns, follow from the manifest and the view alone, so every run of a design has the same ones. A table without rows is
still written: its event never happened.

| Table | A row for each | Columns |
|---|---|---|
| `object.<type>` | object | `id`, `created_cycle`, `ended_cycle`, `ended_by`, `aborted`, then the type's fields that only create events assign, and `disassembly` if the view gives `disassemble` |
| `history.<type>.<field>` | time a field held one value | `id`, `value`, `from_cycle`, `to_cycle` |
| `event.<name>` | event | `event_id`, `cycle`, `site_id`, `subject` if the event has one, then the event's fields |
| `waits` | [wait](formats.md#waits) | `object` (the subject's type), `id`, `event` and `event_id` (the event that began it), `from_cycle`, `to_cycle` |
| `sites` | site | `site_id`, `event`, `instance`, `source`, `blocks` |

- `created_cycle` and `ended_cycle` are the cycles of the events that created and ended the object, and `ended_by` is the
  latter's name. The object exists from the cycle after `created_cycle` through `ended_cycle`. The three columns about its
  end are empty for an object still live when the trace ends.
- A field that some later event assigns has a history, and so does the view's `tracks` field. Assigning the value a field
  already holds starts no new row. The history starts in the cycle after the create event, or, for the `tracks` field, in
  the cycle of a create event that `created_in` names. Until a field is first assigned it has no row.
- `from_cycle` is the first cycle that a row covers, and `to_cycle` the first after it, so `to_cycle - from_cycle` is its
  length. What is still open when the trace ends runs through the trace's last cycle.
- A wait's cause and blocker are fields of the event that began it: join `waits` with that event's table on `event_id`.
  An object may be in several waits at once, so the sum of their lengths can exceed its blocked cycles.
- A `Bool` is a boolean, an `Enum` its text as `dump` writes it, an `Id` the ID alone, whose object type the manifest
  gives, and a `UInt` or `SInt` a 64-bit integer. Only a value that a row may lack makes a column nullable.
- Tables about objects are in the order of the objects' IDs, then of time, and `waits` has each object type in turn. The
  tables of events without a subject are in the trace's order, and `sites` in the order of site IDs.

For example, the PCs that spent the most cycles in waits begun by Rocket's `instruction.stall`, by cause, in DuckDB:

```sql
SELECT hex(i.pc) AS pc, i.disassembly, s.cause, sum(w.to_cycle - w.from_cycle) AS cycles
FROM 'tables/waits.parquet' w
JOIN 'tables/event.instruction.stall.parquet' s USING (event_id)
JOIN 'tables/object.instruction.parquet' i ON i.id = w.id
GROUP BY ALL ORDER BY cycles DESC LIMIT 10;
```

An object type with a field named as one of the object table's own columns, such as `id`, is refused. An object's rows are
kept in memory until every older object of its type has ended, so an object that lives long, or never ends, makes the
command use more memory.
