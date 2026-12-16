<!-- The Python producer's package page: what it records, how to install it, an example, and where its full
     documentation, the reader, and its tests are. -->

# EventTrace Python producer

The `eventtrace-py` package, imported as `eventtrace_py`, records a Python model's events as an EventTrace trace and
its JSON manifest. A software model already owns its time and object identity, so the package only declares the
model's object types and events and records what the model reports: each call gives the cycle and the object's ID. It
needs Python 3.11 or newer and has no dependencies: no Chipyard, Chisel, or Rust toolchain.

## Installing

Install a release from git, by its tag:

```sh
python3 -m pip install \
  "eventtrace-py @ git+https://github.com/ucb-oet/eventtrace@python/v4.1.0#subdirectory=software/python"
```

[Installing](https://github.com/ucb-oet/eventtrace/blob/main/docs/software/python.md#installing) also gives the uv
form, and how to install from a checkout to work on the package.

## An example

The model declares its object types on its own classes, and each one's events in a class nested in it, `et`, so that
they never clash with the model's own methods. It binds each object to a `Writer`, and calls the events through `et`
as it runs. Event methods are declarations that the package replaces with recorders, so their bodies stay empty.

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
    pc: Field[U32]          # the instruction holds it, so events read it
    stage: Extra[Stage]     # trace-only, so events take it or set it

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
    i.et.fetch(1)
    i.et.issue(2)
    i.et.complete(5)
```

The writer streams the trace as plain ETBF, holding only the chunk being built; compress it outside the writer, if at
all. Beside the
trace it writes the model's manifest, `model.eventtrace.json`, so that `run/` is the run's bundle, which the reader
takes as a whole.

## More

- [Recording from Python](https://github.com/ucb-oet/eventtrace/blob/main/docs/software/python.md), the full
  documentation: the declarations, sources without a subject, the writer and its timing, what is checked, and testing
  the package.
- [Reading traces](https://github.com/ucb-oet/eventtrace/blob/main/docs/reader.md): the reader, built separately
  from the repository's `reader/`, prints a trace or converts it for Perfetto or the illilouette waterfall viewer.
- [Trace and manifest formats](https://github.com/ucb-oet/eventtrace/blob/main/docs/formats.md), for writing your
  own tools.
