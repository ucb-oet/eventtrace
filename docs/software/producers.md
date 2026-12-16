<!-- The rules every software producer follows, whatever its language: when the writer writes each cycle, in the
     ordered and unordered modes, what its calls require and check, how a run ends, its plain output and how to
     compress it, its recording window, and how it coalesces blocking events. Each producer's page gives its own
     names for them. -->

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
   a cycle. The size is 1 MiB unless the model sets it, and at least 1 byte.
6. **Flush.** `flush()` writes the chunks of the cycles already appended, all of them before W, and never a cycle the
   writer holds, then flushes the file. After `close()` it does nothing.
7. **Close.** `close()` appends every cycle the writer holds, in increasing order, writes the last chunk, and closes
   the trace. After it, recording or advancing fails, and a second `close()` does nothing.
8. **Failures.** A call that fails changes neither the trace nor the events the writer holds.
9. **Checks.** A software model's values are host values, not fixed-width wires, so the writer checks each event
   against its declaration: each value's type and width, that only an optional field is left absent, and the
   subject's ID. A build or run without checks (each producer's page names the switch) skips these and guarantees
   nothing: a wrong value makes a trace the reader refuses. The writer always checks the rules above, the cycle's
   range, and that the event's source is registered. The RTL implementations differ: Chisel OET's generated C++
   guarantees each value by construction, and SystemVerilog OET checks its records unless built with
   `EVENTTRACE_UNCHECKED` (see [What is checked](../rtl/systemverilog.md#what-is-checked)).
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
- A coalescing writer leaves out repeated blocking events only within the window, so it starts afresh at the window's
  first cycle, and a wait going on when the window opens is written there.
- Once the window's last cycle is appended, its chunk is written at once. Objects keep the IDs the model gave them;
  one created before the window appears without its create event.

## Coalescing blocking events

A blocking event is meant to be recorded when a wait begins and again only when its cause changes (see
[the manifest's `blocks`](../formats.md#the-manifest)). A model that finds its waits afresh each cycle would have to
keep state of its own to do that. A writer opened to coalesce blocking events does it instead, so the model can record
a wait in every cycle it holds.

Such a writer leaves out a blocking event when an identical one, the same event with the same subject and field
values, was recorded earlier in its cycle or in the cycle before, whether that one was written or itself left out.
The site does not count, so the same wait recorded under two scopes is one wait. The writer does this as it appends
each cycle, so ordered and unordered writers give the same trace.

- A wait that holds for many cycles is written once, at its first cycle.
- A wait whose cause changes is written again, since its blocker or another field differs. An object waiting on two
  things at once has one event for each, written when that wait begins.
- A wait that stops for a cycle and then resumes is written again.
- Events that do not block are never left out.

A model that records only where waits begin gets the same trace from either writer. Coalescing is off unless the model
opens the writer with it.

With a coalescing writer, do not record a wait in the cycle the object's stage changes. That cycle counts as progress,
not as waiting, and the writer cannot see the stage: it would leave out the same wait in the next cycle, so the new
stage would show none.
