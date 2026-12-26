<!-- How to trace a Chipyard simulation: enabling tracing in a config, building, recording a trace or a window
     of it, what happens when the runtime stops a run, and the same steps for flows outside Chipyard. -->

# Using EventTrace in Chipyard

EventTrace is a submodule of Chipyard at `tools/eventtrace`, and Chipyard's `build.sbt` builds Chisel OET,
`rtl/chisel/`, as the `eventtrace` project. A generator that carries annotations depends on that project.

## Enabling tracing

Tracing is off unless a config adds `chipyard.config.WithEventTrace`:

```scala
class TracedRocketConfig extends Config(
  new chipyard.config.WithEventTrace ++
  new RocketConfig)
```

The harness turns tracing on before any chip elaborates. A config without `WithEventTrace` builds no tracing hardware,
so the generators can carry their annotations at no cost to anyone else.

These configs are traced so far:

| Config | Defined in | Traces |
|---|---|---|
| `TracedRocketConfig` | Chipyard | Rocket's instructions and fetch packets |
| `TracedMINV128D64RocketConfig` | Chipyard | The same, and the micro-ops of Saturn, the vector unit, with the memory requests of its loads and stores |
| `TracedSodor5StageConfig` | riscv-sodor | The five-stage Sodor core's instructions |

## Building

Build the simulator as usual:

```sh
make -C sims/verilator CONFIG=TracedRocketConfig
```

Elaboration writes the runtime's C++, the DPI adapter, and the generated `eventtrace_sites.h` next to the RTL, as it
does any black box's files, so the simulator build compiles them with nothing added.

The generated C++ carries the design's manifest, and the runtime writes it beside each trace when the trace opens, as
`<design>.eventtrace.json`, so that the trace's folder is the run's [bundle](../formats.md#bundles). `<design>` is the
name given to `EventTrace.enable(design = ...)`, or the elaborated top module's name when none is given. The reader
needs the manifest with each trace, and refuses a trace whose header names a different manifest.

Chipyard's build also writes the manifest, `<long name>.eventtrace.json`, next to the `.dts`, for tools outside a run,
for example:

```
sims/verilator/generated-src/chipyard.harness.TestHarness.TracedRocketConfig/chipyard.harness.TestHarness.TracedRocketConfig.eventtrace.json
```

## Recording a trace

A simulation records only when it is given `+eventtrace=<path>`, and the runtime creates the path's folder if it is
missing. Without it, the sinks still call the runtime, which ignores them and checks no rules. Chipyard's make targets
pass it when `EVENTTRACE_OUT` names a folder: each run then records its bundle in `<folder>/<program>/`, the trace,
`<program>.etbf`, and the manifest the runtime writes beside it. A relative folder is taken from `sims/verilator`,
where the simulator runs.

```sh
make -C sims/verilator CONFIG=TracedRocketConfig run-binary BINARY=<elf> EVENTTRACE_OUT=$PWD/traces
tools/eventtrace/reader/target/release/eventtrace waterfall <view> traces/dhrystone traces/dhrystone/dhrystone.waterfall
```

The trace may also go to a named pipe that the reader reads from as the simulation runs, so that a long run never
stores the whole trace. The reader then takes the manifest and the pipe apart, and the run takes the plusarg through
`EXTRA_SIM_FLAGS`, with an absolute path:

```sh
mkfifo dhrystone.etbf
tools/eventtrace/reader/target/release/eventtrace waterfall <view> <manifest> dhrystone.etbf dhrystone.waterfall &
make -C sims/verilator ... EXTRA_SIM_FLAGS=+eventtrace=$PWD/dhrystone.etbf
```

The trace is plain ETBF. To store it compressed, compress it afterwards, or let a compressor read the pipe, as in
`zstd < dhrystone.etbf > dhrystone/dhrystone.etbf.zst &`; the reader reads gzip and zstd.

### Chunks and flushing

The runtime writes the trace in chunks of whole cycles, each once it reaches 1 MiB at the end of a cycle, so a run
that crashes loses at most the chunk being built. `+eventtrace_chunk_bytes=<n>` sets another size, at least 1 byte,
in decimal or with `0x` in hex. A testbench that wants the trace written up to now, such as during a long run that a
reader follows, imports and calls `eventtrace_flush`:

```sv
import "DPI-C" function void eventtrace_flush();
```

It writes the cycles complete so far, every one before the cycle being recorded, and flushes the file.

### Recording a window

`+eventtrace_start=<trigger>` and `+eventtrace_stop=<trigger>` limit the trace to a window of the simulation. A
trigger is one of:

- `cycle:<n>`, which fires at cycle n;
- `event:<name>`, which fires at the first event of that name, as in `event:instruction.retire`;
- `event:<name>,<field>=<value>,...`, which fires at the first event of that name whose listed fields hold those
  values, as in `event:instruction.decode,pc=0x80000000` or `event:instruction.mark_replay,cause=cache_miss`.

A value is a number, in decimal or with `0x` in hex (a leading `0` reads it as octal), or a variant name for an enum
field. A trigger cannot match an event's subject ID.

The window opens at the cycle where the start trigger fires. It closes after the cycle where the stop trigger fires,
and a stop trigger only counts events from the cycle the window opened. Either trigger may be left out, to record
from the first cycle or to the last. The runtime still tracks every cycle, so objects keep the IDs they had from the
start of the simulation. The trace holds only the objects created inside the window: an object created before it is
left out, with all its events and waits, though a field of a later object may still name it.

If a trigger never fires, the runtime says so when the simulation ends.

## When the runtime stops a simulation

If the records break a rule of the model, such as `.only` finding two members, the runtime stops the simulation with
a message that names the event, the site, and the cycle; see
[What the runtime checks](chisel.md#what-the-runtime-checks). The trace keeps every cycle before that one. An error
writing the trace stops the simulation the same way.

The runtime writes its messages to standard error. Chipyard's `run-binary` sends the simulator's standard error
through `spike-dasm` into `<binary>.out` in its output directory, so look there for them, and for the message about a
trigger that never fired.

## Other flows

Outside Chipyard, a flow does what Chipyard's harness does:

1. Call `EventTrace.enable()` before elaborating the design, with `design = "<name>"` to name its manifest other than
   after the top module.
2. Elaborate into a target directory, for example with `ChiselStage.emitSystemVerilogFile`, and pass firtool
   `--split-verilog`, as the examples do, so that it writes each file separately. With the RTL, firtool writes the
   sinks' SystemVerilog, the runtime's C++, and the generated `eventtrace_sites.h`.
3. Build the simulator from every `.sv` and `.cc` file in the target directory, with the directory on the C++ include
   path.
4. Give each run a folder of its own as its [bundle](../formats.md#bundles), and record with
   `+eventtrace=<folder>/<program>.etbf`; the runtime creates the folder and writes the manifest there.
   `rtl/examples/common.mk` does this.

For tools outside a run, a flow may also write `EventTrace.manifest` after elaborating; the examples' mains do.

The examples do exactly this with Verilator: see any example's `Main`, the top-level `Makefile`, which elaborates them,
and `rtl/examples/common.mk`, which builds and runs them.
