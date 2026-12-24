<!-- What EventTrace records, its model of events, objects, and collections, its timing, and how a traced
     simulation produces a trace. -->

# Overview

EventTrace records what happens inside a design during a simulation as a list of events, such as "instruction 12 moved
to Execute" or "fetch packet 5 missed in the I-cache". You describe the events where they happen: with annotations in an
RTL design, through Chisel OET or SystemVerilog OET, or with declarations on a software model's own types, through its
language's producer, in Python or Rust. A traced simulation writes every event to a trace file, and the reader prints
the trace or converts it into views for [Perfetto](https://ui.perfetto.dev) or the
[illilouette](https://github.com/ucb-oet/illilouette) waterfall viewer.

## The model

- **Event.** A named record that a site emits at a cycle, such as on every clock edge at which a Chisel annotation's
  `when` conditions hold. An event has fields: values it captures, such as a cause or an address.
- **Site.** Where an event comes from. In an RTL design, a site is one annotation in one instance of its module; in a
  software model, one event recorded under one scope, a name the model gives for where in it the event happens, such
  as `"core0"`, which stands for an instance path. Several sites may emit the same event name, for example a retire in
  two different places; they then must declare the same fields.
- **Object.** Something with a lifetime, such as an instruction or a fetch packet. An object has a type, declared as
  a class, and an ID that is unique within its type and never used again, each higher than the IDs created before it:
  the RTL runtime counts IDs from 0, and a software model supplies its own. A create event starts its life, later
  events change its fields, and an event ends it, either normally, having completed its work, or by aborting it. In
  an RTL design, each field also has a property, `const` (set when it is created), `setOnce`, or `mutable`, which the
  RTL implementations check; it is not part of what a trace means.
- **Subject.** The object an event is about. An event without a subject records values only.
- **Collection.** A set of live objects, in the order they joined it. Queries over a collection find the object an
  event acts on, such as "the instruction in Execute" or "the oldest instruction". Only the RTL implementations have
  collections: hardware has no object identity, so they find an event's object by a query. A software model already
  holds its objects and names them itself.
- **Effect.** A change an event makes to its subject: assigning a field, joining or leaving a collection, or ending
  its life.
- **Wait.** An event may say that its subject is blocked, waiting rather than making progress, and by which object.
  Such an event is reported in every cycle the wait holds, and the trace holds where each wait begins and ends; a
  subject is blocked in exactly the cycles one of its waits holds, whatever its stage. Together with aborts, waits
  are what viewers highlight.

A short example, from a pipeline in Chisel:

```scala
val active = EventTrace.collection(new Instruction)

when (enter) {
  EventTrace.create(new Instruction, event = "decode") { i =>
    i.pc := count; i.stage := Stage.Decode
    active.add(i)
  }
}
when (issue) {
  val i = active.where(_.stage === Stage.Decode).only
  i.event("issue") { i.stage := Stage.Execute }
}
when (retire) {
  val i = active.head
  i.event("retire") { active.remove(i); i.complete() }
}
```

## Timing

An event at cycle c sees the state from before clock edge c. Its effects hold from cycle c+1. So a query at cycle c
does not see an object created at cycle c, and it sees a field's value from before any assignment at cycle c.

So an object created at cycle c exists from c+1, and only its create event names it in c. An object ended at cycle e
still exists in e, where other events may name it but not change it, and no event names it after e. A field that
holds an ID names an object that exists at its event. [Objects' lives](formats.md#objects-lives) gives these rules
in full.

The events of one cycle happen together, and are recorded in site order. In an RTL design, the runtime handles them
in that order, which is the order in which the sites were elaborated, or declared in SystemVerilog OET, and numbers
them in it. That order is not causal: an object's ending event may come before another of its events in the same
cycle.

## How a trace is produced

### In an RTL design

1. **Elaboration.** With tracing enabled, each site becomes a capture sink: a small SystemVerilog block that calls the
   runtime through DPI. The sink's enable is the site's `when` conditions, and its payload is the hardware values
   the site captures. Constants and object references are not sent, because elaboration already knows them or the
   runtime works them out. Elaboration also generates C++ that describes every site and its queries. It also
   generates the manifest, a JSON file that names the events, their fields, the object types, and the enums.
2. **Simulation.** Each enabled sink hands its payload to the runtime, which is C++ compiled into the simulator. At
   the end of each cycle, the runtime evaluates the queries against the objects it tracks and checks the rules of
   the model. It numbers the events and new objects, applies the effects, and writes the cycle's events to the trace.
   Of the reports of a wait, it writes the first, which begins it, and an end in the first cycle without one.
3. **Reading.** The reader takes the trace and the manifest, and prints the events or converts them for a viewer.

Queries run in the runtime, not in hardware. The hardware only sends what the sites capture, so tracking objects
adds no hardware beyond the sinks. How often a sink calls the runtime depends only on its `when` conditions.

A build that does not enable tracing builds no sinks and does not even run the annotations' blocks. Its Verilog is
the same as without the annotations, apart from source line numbers in messages and one case to avoid, described in
[Builds that do not trace](rtl/chisel.md#builds-that-do-not-trace).

SystemVerilog OET produces the same trace without elaboration: the design calls DPI functions of its own, and its C++
declares the sites, runs a handler for each call, and writes the trace through the same runtime; see [Annotating
SystemVerilog](rtl/systemverilog.md).

### In a software model

The model calls its producer at each event, with the cycle and the objects involved, which the model already owns.
The producer writes the manifest from the model's declarations when the trace opens, and then each cycle's events.
There is no runtime and there are no queries: the model is responsible for its objects' IDs, lifetimes, and fields,
and keeps the rules of [Objects' lives](formats.md#objects-lives), which the producer does not check. The reader reads
the trace as it reads an RTL design's.
