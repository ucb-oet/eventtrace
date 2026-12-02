<!-- EventTrace's front page: what it is, how the repository is laid out, and how to build and check it. -->

# EventTrace

EventTrace records hardware events from annotations in Chisel generators, such as each instruction's pass through a
pipeline, and turns the recordings into views.

You annotate a generator with events. An event can create an object, such as an instruction, which later events move
through stages and finally end, by completing its work or by aborting; collections and queries find the object an
event acts on. A config that enables tracing elaborates capture hardware for the annotations, and a simulation then
writes every event to a trace. The reader prints a trace, or converts it for [Perfetto](https://ui.perfetto.dev) or
the [illilouette](https://github.com/ucb-oet/illilouette) waterfall viewer. A config that does not enable tracing
elaborates no tracing hardware.

```scala
import eventtrace.EventTrace
import eventtrace.EventTrace.syntax._

object Stage extends ChiselEnum {
  val Decode  = Value
  val Execute = Value
}

class Instruction extends EventTrace.ObjectType("instruction") {
  val pc    = const(UInt(32.W))
  val stage = mutable(Stage())
}

// In the module:
val active = EventTrace.collection(new Instruction)
when (enterDecode) {
  EventTrace.create(new Instruction, event = "decode") { i => i.pc := pc; i.stage := Stage.Decode; active.add(i) }
}
when (retire) {
  val i = active.head
  i.event("retire") { active.remove(i); i.complete() }
}
```

EventTrace has two implementations of one model, which share the runtime, the trace format, and the reader: Chisel OET,
above, for Chisel generators, and SystemVerilog OET, a C++ library, `oet`, for SystemVerilog designs, which call it from
their own C++ through DPI; see [Annotating SystemVerilog](docs/rtl/systemverilog.md).

The [documentation](docs/README.md) covers annotating Chisel and SystemVerilog, using EventTrace in
Chipyard, recording from Python models, reading traces, and the trace and manifest formats.

## Layout

`rtl/` holds the implementations for RTL designs, Chisel OET and SystemVerilog OET, with the runtime they share and
their examples. `software/` holds the producers for software models, which own their time and object identity and
write the trace format directly.

| Directory | Contents |
|---|---|
| `rtl/chisel/` | Chisel OET. It also ships the runtime's C++, which elaboration writes next to the RTL. Its tests, in `test/`, check the designs it must reject and the runtime's violations. |
| `rtl/systemverilog/` | SystemVerilog OET, the C++ library `oet`: `oet.h`, which includes its parts in `oet/`, and its implementation in `src/`; `oet.svh`, the macros a design calls it through; and the library's tests, which need no simulator. |
| `rtl/runtime/` | The runtime's C++, in `src/`, which Chisel OET and SystemVerilog OET share, and its tests, which need no simulator. |
| `rtl/examples/` | Small RTL designs that elaborate, simulate, and check their traces. `collections` and `structures` also have SystemVerilog versions in `sv/`. |
| `software/python/` | The standalone Python producer package and its interoperability tests. |
| `proto/` | Copies of the formats the reader writes: Perfetto's and illilouette's waterfall. [docs/formats.md](docs/formats.md) gives the trace's own format. |
| `reader/` | The `eventtrace` command, in Rust: `dump`, `perfetto`, and `waterfall`. |
| `docs/` | The documentation. |

## Use in Chipyard

EventTrace is a submodule of Chipyard at `tools/eventtrace`, and Chipyard builds `rtl/chisel/` as its `eventtrace`
project. To trace a design, add `chipyard.config.WithEventTrace` to its config. Elaboration then also writes
`<long name>.eventtrace.json`, the manifest that describes the traced events, next to the `.dts`. A simulation run
with `+eventtrace=<path>` writes the trace to that path:

```sh
make -C sims/verilator CONFIG=TracedRocketConfig run-binary BINARY=<elf> EXTRA_SIM_FLAGS=+eventtrace=$PWD/run.eventtrace
```

The traced configs so far are `TracedRocketConfig` and `TracedMINV128D64RocketConfig` (Rocket with Saturn) in
Chipyard, and `TracedSodor5StageConfig` in riscv-sodor. Their annotations are on the `eventtrace` branches of the
[ucb-oet](https://github.com/ucb-oet) forks of rocket-chip, saturn-vectors, and riscv-sodor.

To read a trace, build the reader and pass it the manifest:

```sh
cargo build --release --manifest-path reader/Cargo.toml
reader/target/release/eventtrace dump <manifest> <trace>
reader/target/release/eventtrace waterfall <view> <manifest> <trace> run.waterfall
reader/target/release/eventtrace perfetto <view> <manifest> <trace> run.perfetto-trace
```

A [view file](docs/reader.md#view-files) tells the converters how to draw each object type. Chipyard keeps the
traced designs' views in `generators/chipyard/src/main/resources/eventtrace/views/`.

## Building and testing

Run these from this directory inside a Chipyard checkout, after sourcing Chipyard's `env.sh` (for firtool and
Verilator). Cargo must also be installed, for the reader.

```sh
make -C rtl/runtime test
make -C rtl/systemverilog test
make -C rtl/chisel/test check
make -C rtl/examples/collections check    # likewise stage0, stage1, objects, and structures
cargo build --release --manifest-path reader/Cargo.toml
PYTHONPATH=software/python EVENTTRACE_BIN=$PWD/reader/target/release/eventtrace python3 -m unittest discover \
  -s software/python/tests
```

This directory's `build.sbt` builds Chisel OET, its tests, and the examples on their own. It uses Chipyard's sbt
launcher and caches, and the same Chisel version as Chipyard: Chisel 6 by default, or Chisel 7 with
`USE_CHISEL7` set.

## Python models

`software/python/` is the Python producer, a dependency-free package for software models that own their time and
object identity. Install it from git, as in [Recording from Python](docs/software/python.md#installing), declare the
model's object types and events on its own classes, and record them through a `Writer`:

```python
from enum import IntEnum
from eventtrace import (
    Const, Identity, Lifecycle, Mutable, TracedObject, U32, U64,
    Writer, event, object_type,
)

class Stage(IntEnum):
    Fetch = 0
    Execute = 1

@object_type(name="instruction")
class Instruction(TracedObject):
    id: Identity[U64]
    pc: Const[U32]
    stage: Mutable[Stage]

    def __init__(self, id, pc, writer):
        self.id, self.pc = id, pc
        self.bind_trace(writer, scope="core")

    @event(lifecycle=Lifecycle.CREATE, stage=Stage.Fetch)
    def fetch(self, cycle: int): ...

    @event
    def issue(self, cycle: int, stage: Stage = Stage.Execute): ...

    @event(lifecycle=Lifecycle.COMPLETE)
    def complete(self, cycle: int): ...

with Writer("run.eventtrace", sources=[(Instruction, "core")]) as writer:
    i = Instruction(42, 0x100, writer)
    i.fetch(1)
    i.issue(2)
    i.complete(5)
```

[Recording from Python](docs/software/python.md) covers the declarations, the writer, the timing, what is checked,
and testing the package.

## Versions

The Python producer and the reader each have their own version, in `software/python/pyproject.toml` and
`reader/Cargo.toml`, and a release of one is a tag on `main` named for it, such as `python/v1.0.0` or `reader/v1.0.0`.
A change that keeps compatibility moves only the changed package's minor or patch version. A breaking change, such as
a new trace format, moves every package's major version together, so packages that share a major version read and
write the same traces.
