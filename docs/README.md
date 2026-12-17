<!-- The documentation map: each page under docs/ and what it covers. -->

# EventTrace documentation

The model, the reader, and the formats are shared. The other pages are for one side: `rtl/` for RTL designs, traced
with Chisel OET or SystemVerilog OET, and `software/` for software models, which record through a producer.

- [Overview](overview.md): what EventTrace records, its model of events, objects, and collections, and how a trace
  is produced.
- [Reading traces](reader.md): the `eventtrace` command, its text output, and the view files that its converters
  use.
- [Trace and manifest formats](formats.md): for writing your own tools.

RTL designs:

- [Annotating Chisel](rtl/chisel.md): events, object types, creating and changing objects, collections (sets,
  queues, ROBs, and maps), queries, and the rules that elaboration and the runtime check.
- [Sharing collections between modules](rtl/sharing-collections.md): passing a collection to the modules that use
  it.
- [Annotating SystemVerilog](rtl/systemverilog.md): tracing a SystemVerilog design with SystemVerilog OET, through
  DPI calls to a C++ library with Chisel OET's model.
- [Using EventTrace in Chipyard](rtl/chipyard.md): enabling tracing, running a simulation, and recording a window of
  it. It also covers other flows.

Software models:

- [Software producers](software/producers.md): the rules every producer follows, whatever its language: when the
  writer writes each cycle, in the ordered and unordered modes, and how it writes the waits a model reports.
- [Recording from Python](software/python.md): the Python producer's object types, events, sources without a subject,
  and writer, its timing, and what it checks.
- [Recording from Rust](software/rust.md): the Rust producer's object types on the model's own structs, events,
  recording through the object or a plain handle, the writer, its timing, and what it checks.
