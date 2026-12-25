<!-- EventTrace's front page: what it is, where to start for each kind of design or model, how the repository is laid
     out, how to read a trace, how to build and check it, and how its packages are versioned. -->

# EventTrace

EventTrace records the events of a hardware design or a performance model, such as each instruction's pass through a
pipeline, and turns the recordings into views. RTL designs are annotated, in Chisel or SystemVerilog; software models
in Python or Rust call a producer. Both write the same trace format, which one reader prints or converts.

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

## Where to start

- Chisel generators: [Annotating Chisel](docs/rtl/chisel.md), with Chisel OET, as above, and
  [Using EventTrace in Chipyard](docs/rtl/chipyard.md).
- SystemVerilog designs: [Annotating SystemVerilog](docs/rtl/systemverilog.md), with SystemVerilog OET, a C++ library,
  `oet`, that a design calls from its own C++ through DPI. It implements Chisel OET's model and shares its runtime.
- Python models: the [Python producer](software/python/README.md).
- Rust models: [Recording from Rust](docs/software/rust.md), with the Rust producer.
- Reading traces: [Reading traces](docs/reader.md), and [below](#reading-traces).

The [documentation](docs/README.md) lists every page, including the trace and manifest formats.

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
| `software/rust/` | The Rust producer crate, its macros in `macros/`, and its tests, which read recordings back with the reader's library. |
| `proto/` | Copies of the formats the reader writes: Perfetto's and illilouette's waterfall. [docs/formats.md](docs/formats.md) gives the trace's own format. |
| `reader/` | The `eventtrace` command, in Rust: `dump`, `perfetto`, `waterfall`, and `tables`. |
| `docs/` | The documentation. |

## Use in Chipyard

EventTrace is a submodule of Chipyard at `tools/eventtrace`, and Chipyard builds `rtl/chisel/` as its `eventtrace`
project. To trace a design, add `chipyard.config.WithEventTrace` to its config. Elaboration then also writes
`<long name>.eventtrace.json`, the manifest that describes the traced events, next to the `.dts`. A run with
`EVENTTRACE_OUT` set records its [bundle](docs/formats.md#bundles), the manifest and the trace, in
`<folder>/<program>/`:

```sh
make -C sims/verilator CONFIG=TracedRocketConfig run-binary BINARY=<elf> EVENTTRACE_OUT=$PWD/traces
```

The traced configs so far are `TracedRocketConfig` and `TracedMINV128D64RocketConfig` (Rocket with Saturn) in
Chipyard, and `TracedSodor5StageConfig` in riscv-sodor. Their annotations are on the `eventtrace` branches of the
[ucb-oet](https://github.com/ucb-oet) forks of rocket-chip, saturn-vectors, and riscv-sodor.

## Reading traces

To read a trace, from any producer, build the reader and pass it the run's bundle:

```sh
cargo build --release --manifest-path reader/Cargo.toml
reader/target/release/eventtrace dump <bundle>
reader/target/release/eventtrace waterfall <view> <bundle> run.waterfall
reader/target/release/eventtrace perfetto <view> <bundle> run.perfetto-trace
reader/target/release/eventtrace tables <view> <bundle> run.tables
```

A [view file](docs/reader.md#view-files) tells the converters how to draw each object type. Chipyard keeps its
traced designs' views in `generators/chipyard/src/main/resources/eventtrace/views/`.

## Building and testing

Run these from this directory inside a Chipyard checkout, after sourcing Chipyard's `env.sh` (for firtool,
Verilator, and protoc). Cargo must also be installed, for the reader.

The tests also run outside Chipyard, as CI runs them (`.github/workflows/ci.yml`). They then need Verilator, protoc,
cargo, a JDK of version 20 or lower (CI uses 17; sbt's Scala fails on 21), and sbt, passed as `SBT=sbt`, such as
`make test SBT=sbt`. When no firtool is on PATH, Chisel's resolver fetches its own.

```sh
make test         # the fast tier, for every change
make test-full    # the fast tier and the checks of paths that rarely change, before a merge
cargo build --release --manifest-path reader/Cargo.toml    # the reader alone
```

Both test targets run in parallel, one job per core (set `JOBS` to change it), and redo only what a change affects.
The top-level `Makefile` elaborates every Chisel design in one sbt session. Each suite's own Makefile still runs that
suite alone, such as `make -C rtl/systemverilog test` or `make -C rtl/examples/collections check`.

This directory's `build.sbt` builds Chisel OET, its tests, and the examples on their own. It uses Chipyard's sbt
launcher and caches, and the same Chisel version as Chipyard: Chisel 6 by default, or Chisel 7 with
`USE_CHISEL7` set.

## Versions

The Python producer, `eventtrace-py`, the Rust producer, `eventtrace-rs`, and the reader, `eventtrace-reader`, each
have their own version, in `software/python/pyproject.toml`, `software/rust/Cargo.toml`, and `reader/Cargo.toml`, and a
release of one is a tag on `main` named for it, such as `python/v1.0.0`, `rust/v3.0.0`, or `reader/v1.0.0`. The Rust
producer's macros, `eventtrace-rs-macros`, share its version.
A change that keeps compatibility moves only the changed package's minor or patch version. A breaking change, such as
a new trace format, moves every package's major version together, so packages that share a major version read and
write the same traces.
