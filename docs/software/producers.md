<!-- The rules every software producer follows, whatever its language: when the writer writes each cycle, in the
     ordered and unordered modes, what its calls require and check, how a run ends, its plain output and how to
     compress it, its recording window, and how it writes the waits a model reports. Each producer's page gives its
     own names for them. -->

# Software producers

A software producer writes the trace and manifest of [Trace and manifest formats](../formats.md) for a model that owns
its time and its objects. This page holds the rules that every producer follows, whatever its language. Each
producer's page gives its own names for the calls below:

- [Recording from Python](python.md)
- [Recording from Rust](rust.md)

## Timing

The model gives each event its cycle, from 0 to 2^64 − 2, the last valid cycle; every call that takes a cycle refuses
2^64 − 1. The writer holds the events of the cycles it has not written yet, and keeps a waterline W, which starts at
0: no event may be recorded before cycle W.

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
   a cycle. The size is 1 MiB unless the model sets it, and at least 1 byte.
6. **Flush.** `flush()` writes the chunks of the cycles already appended, all of them before W, and never a cycle the
   writer holds, then flushes the file. After `close()` it does nothing.
7. **Close.** `close()` appends every cycle the writer holds, in increasing order, writes the last chunk, and closes
   the trace, which ends with its last cycle (see [Waits](#waits)). After it, recording or advancing fails, and a
   second `close()` does nothing.
8. **Failures.** A call that fails changes neither the trace nor the events the writer holds.
9. **Checks.** A software model's values are host values, not fixed-width wires, so the writer checks each event
   against its declaration: each value's type and width, that only an optional field is left absent, and the
   subject's ID. A build or run without checks (each producer's page names the switch) skips these and guarantees
   nothing: a wrong value makes a trace the reader refuses. The writer always checks the rules above, the cycle's
   range, and that the event's source is registered. The RTL implementations differ: Chisel OET's generated C++
   guarantees each value by construction, and SystemVerilog OET checks its records unless built with
   `EVENTTRACE_UNCHECKED` (see [What is checked](../rtl/systemverilog.md#what-is-checked)). The writer checks none of
   the rules of [Objects' lives](../formats.md#objects-lives): the model keeps them, as it owns its objects.
10. **Abnormal end.** When the model ends through an exception or a panic, the writer keeps exactly the cycles it has
    appended, all those before W, and drops the cycles it holds. Only `close()` appends every held cycle.
11. **Write errors.** The first error writing the trace ends it: the writer writes nothing more and retries nothing,
    and reports the error at once. A cycle that would make a chunk's payload pass 4 GiB, the most a chunk's header
    can give, ends the trace in the same way, after the chunk of the cycles before it.

A cycle is appended only once it is before W, so no event can join it later. The trace's cycles therefore increase,
and each appears once, as the format requires. An ordered writer holds one cycle; an unordered one holds every cycle
from W on, until the model advances past them.

Record each event at the cycle in which the model observes it, never at the next cycle to express its effect: the
format already makes an event's effects hold from the next cycle (see [Timing](../overview.md#timing)). An ordered
writer given an event at c+1 during cycle c advances past c, so the rest of cycle c's events fail.

## Output

A writer writes plain ETBF, never compressed, and refuses a trace path ending in `.gz` or `.zst`. The reader reads a
trace compressed as a whole with gzip or zstd, so compress it outside the writer: afterwards, as with
`zstd --rm run/run.etbf`, or while the model runs, by giving the writer a named pipe that a compressor reads:

```sh
mkdir run && mkfifo run/run.etbf
zstd < run/run.etbf > run/run.etbf.zst &
python3 model.py   # writes run/run.etbf, through the pipe
wait && rm run/run.etbf
```

## Recording window

A model records only a window of its run by saying, in its own code, where the window starts and stops:
`start_window(c)` opens it at cycle c, the first cycle written, and `stop_window(c)` closes it after cycle c, the last
one written, as the RTL's stop trigger does. The model decides when, from whatever it knows, such as a region of the
program reached:

```python
writer = Writer("run/run.etbf", design="model", sources=sources, windowed=True)
for cycle in range(cycles):
    if pc == roi_begin and not started:
        writer.start_window(cycle)
        started = True
    ...  # simulate the cycle and record its events
    if pc == roi_end:
        writer.stop_window(cycle)
```

- A writer opened windowed starts with its window closed, since cycles before the start may already be written by the
  time the model calls `start_window`. Without it, the window is open from the first cycle, and the model may still
  call `stop_window`.
- The window opens once: a second `start_window`, or one after `stop_window`, fails, as does a `stop_window` before
  the window starts, a second one, or one before the window's start. A window cycle before W, which the writer may
  have written already, fails too. These checks stay on in every build.
- The writer applies the window to whole cycles as it appends them, so ordered and unordered writers give the same
  trace, and an unordered model may set the window after recording the events it plans.
- The trace holds only the objects created inside the window: the writer leaves out every event of an object created
  before it, with its waits, inside the window and after it. For that, it keeps the objects created inside the window
  until they end. An event on an object that no create event made is left out too. Events without a subject are
  written, and a field may name an object created before the window.
- A wait still open after the window's last cycle gets no end.
- Once the window's last cycle is appended, its chunk is written at once, and the trace ends with that cycle, as a
  final empty chunk, unless a record of it was written. Objects keep the IDs the model gave them.

## Waits

A blocking event says that its subject is blocked, and the model records it in every cycle the wait holds (see
[Waits](../formats.md#waits)). The writer works out where each wait begins and ends, as the RTL runtime does, as it
appends each cycle, so ordered and unordered writers give the same trace:

- A wait is its subject, its event, and its field values. The site does not count, so the same wait recorded under
  two scopes, or twice in one cycle, is one wait, written once, from the first site.
- A wait's first report is written: it is the event that begins the wait. Its next reports are left out while it
  holds, with one exception: a report after an event of a later cycle than the wait's begin assigned a field of its
  subject is written as the wait's end and a new begin, in the report's cycle, so that the trace loses no assignment.
  The blocked cycles stay the same.
- The first cycle without a report ends the wait: the writer writes an end there, before the cycle's events, even in
  a cycle without events.
- An object waiting on two things at once has a wait for each. A wait whose cause changes is a new wait, since its
  blocker or another field differs, and the old one ends.
- The subject's end, by an event that completes or aborts it, ends its waits with no end.
- At `close()`, a wait still reported in the trace's last cycle stays open, with no end. That last cycle is the later
  of the last cycle recorded and the one before W, and the trace ends with it, as a final empty chunk, unless a record
  of it was written.
- Events that do not block are never left out.

A blocking event that creates its subject cannot be reported again, so its wait lasts the one cycle of the create.
Report a longer wait through another event, such as `stall`, in every cycle it holds.
