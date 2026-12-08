<!-- The rules every software producer follows, whatever its language: when the writer writes each cycle, in the
     ordered and unordered modes, and what its calls require. Each producer's page gives its own names for them. -->

# Software producers

A software producer writes the trace and manifest of [Trace and manifest formats](../formats.md) for a model that owns
its time and its objects. This page holds the rules that every producer follows, whatever its language. Each
producer's page gives its own names for the calls below:

- [Recording from Python](python.md)
- [Recording from Rust](rust.md)

## Timing

The model gives each event its cycle. The writer holds the events of the cycles it has not written yet, and keeps a
waterline W, which starts at 0: no event may be recorded before cycle W.

1. **Record.** An event at cycle c needs c ≥ W; for c < W, the call fails. Otherwise the writer holds the event with
   the other events of c.
2. **Advance.** `advance(c)` says that no event will be recorded before c. It needs c ≥ W. The writer appends the
   cycles it holds before c to the trace, in increasing order, and sets W to c. Cycle c itself stays open.
3. **Ordered or not.** A writer is ordered unless the model opens it otherwise.
   - Ordered: recording an event at c first advances to c. A model that records its events in cycle order never
     calls `advance`, and an event before the last event's cycle fails.
   - Unordered: recording never advances. A model that records events ahead of the cycle it simulates, such as a
     planned instruction's whole life when it issues, calls `advance` itself. Without it, the writer holds every event
     until the trace closes.

   An ordered writer also accepts `advance`, which lets it append the last cycle without waiting for the next event.
4. **Order within a cycle.** A cycle's events are written in site order, and one site's events in the order they were
   recorded, so the events' numbers are the same in every run.
5. **Chunks.** The writer appends whole cycles only, and writes a chunk once it reaches the chunk size, at the end of
   a cycle.
6. **Flush.** `flush()` writes the chunks of the cycles already appended, all of them before W, and never a cycle the
   writer holds.
7. **Close.** `close()` appends every cycle the writer holds, in increasing order, writes the last chunk, and closes
   the trace. After it, recording or advancing fails, and a second `close()` does nothing.
8. **Failures.** A call that fails changes neither the trace nor the events the writer holds.

A cycle is appended only once it is before W, so no event can join it later. The trace's cycles therefore increase,
and each appears once, as the format requires. An ordered writer holds one cycle; an unordered one holds every cycle
from W on, until the model advances past them.

Record each event at the cycle in which the model observes it, never at the next cycle to express its effect: the
format already makes an event's effects hold from the next cycle (see [Timing](../overview.md#timing)). An ordered
writer given an event at c+1 during cycle c advances past c, so the rest of cycle c's events fail.
