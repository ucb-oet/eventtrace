// Records with eventtrace-rs and reads the recordings back with the reader's library.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use eventtrace_reader::waits::Ended;
use eventtrace_reader::{Events, Manifest, Record, Waits, text};
use eventtrace_rs::{Enum, Id, OpenError, Writer, events, object};

#[derive(Enum, Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    Fetch = 0,
    Decode = 1,
    Execute = 4,
}

#[derive(Enum, Clone, Copy, Debug, PartialEq, Eq)]
#[enum_name = "TrapCause"]
pub enum Cause {
    Misaligned = 0,
    Illegal = 2,
}

/// A fetch packet, the parent of the instructions it holds.
#[object(name = "fetch")]
pub struct Packet {
    #[id]
    id: u64,
    #[field]
    #[width(40)]
    pc: u64,
}

#[events(Packet)]
pub trait PacketEvents {
    #[event(create)]
    fn lookup(&self, cycle: u64, pc: u64);
    #[event(complete)]
    fn take(&self, cycle: u64);
}

/// A model's instruction: it holds its ID, its packet's, and its PC; its stage is trace-only.
#[object(name = "instruction", extra_fields(stage: Stage))]
pub struct Inst {
    #[id]
    id: u64,
    #[parent(Packet)]
    packet: u64,
    #[field]
    #[width(40)]
    pc: u64,
    word: u32,
}

/// An instruction's events.
#[events(Inst)]
pub trait InstEvents {
    #[event(create, stage = Stage::Fetch)]
    fn fetch(&self, cycle: u64, packet: Id<Packet>, pc: u64, bits: u32);
    #[event(stage = Stage::Decode)]
    fn decode(&self, cycle: u64);
    #[event]
    fn issue(&self, cycle: u64, stage: Stage);
    #[event(blocks)]
    fn stall(&self, cycle: u64, #[blocked_by] by: Option<Id<Inst>>);
    #[event]
    fn sample(&self, cycle: u64, value: i64, flag: bool);
    #[event(complete)]
    fn retire(&self, cycle: u64);
    #[event(abort)]
    fn flush(&self, cycle: u64, #[aborted_by] by: Id<Inst>);
    #[event(abort)]
    fn trap(&self, cycle: u64, cause: Cause);
}

#[events(name = "Registers")]
pub trait RegisterEvents {
    #[event]
    fn write(&self, cycle: u64, index: u8, value: u64);
}

#[events(name = "Waits")]
pub trait WaitEvents {
    #[event]
    fn wait(&self, cycle: u64, on: Id<Inst>);
}

/// A vector lane, whose IDs are 8 bits wide.
#[object(name = "lane")]
pub struct Lane {
    #[id]
    id: u8,
}

#[events(Lane)]
pub trait LaneEvents {
    #[event(create)]
    fn start(&self, cycle: u64);
}

fn temp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir.join(format!("{name}.etbf"))
}

fn open(path: &Path) -> eventtrace_rs::Builder {
    Writer::builder(path, "core")
        .register::<PacketEvents>("core")
        .register::<InstEvents>("core")
        .register::<RegisterEvents>("core")
}

/// The fixture's events through the plain handles, every field passed.
fn record_plain(path: &Path) -> Writer {
    let writer = open(path).open().unwrap();
    let packets: PacketEvents = writer.events("core");
    let et: InstEvents = writer.events("core");
    let regs: RegisterEvents = writer.events("core");
    packets.lookup(1, 7, 0x100);
    et.fetch(1, 42, Id::new(7), 0x100, 0x13);
    et.fetch(1, 900, Id::new(7), 0x104, 0x13); // same site and cycle, distinct IDs
    packets.take(2, 7);
    et.decode(2, 42);
    et.stall(2, 900, Some(Id::new(42)));
    et.sample(2, 42, i64::MIN, true);
    et.sample(2, 900, i64::MAX, false);
    et.stall(3, 900, None); // the optional reference absent
    regs.write(3, 7, 123);
    et.issue(3, 42, Stage::Execute);
    et.retire(4, 42);
    et.flush(4, 900, Id::new(42));
    writer.close().unwrap();
    writer
}

/// The first cycle of each chunk of the trace at `path`, which, written with a chunk size of 1, is each cycle's.
fn chunk_cycles(path: &Path) -> Vec<u64> {
    let trace = std::fs::read(path).unwrap();
    let (mut cycles, mut pos) = (Vec::new(), 40);
    while pos < trace.len() {
        cycles.push(u64::from_le_bytes(trace[pos..pos + 8].try_into().unwrap()));
        pos += 12 + u32::from_le_bytes(trace[pos + 8..pos + 12].try_into().unwrap()) as usize;
    }
    cycles
}

/// Creates an instruction in each of cycles 5 to 9, starting the window as cycle `start` begins and stopping it after
/// cycle `stop`'s events, as a model does in its own code, and returns the cycles written.
fn window(start: Option<u64>, stop: Option<u64>, windowed: bool) -> Vec<u64> {
    let path = temp(&format!("window-{start:?}-{stop:?}-{windowed}").replace(['(', ')'], "_"));
    let builder = open(&path).chunk_bytes(1);
    let writer = if windowed { builder.windowed() } else { builder }.open().unwrap();
    let et: InstEvents = writer.events("core");
    for cycle in 5..=9 {
        if Some(cycle) == start {
            writer.start_window(cycle);
        }
        et.fetch(cycle, cycle, Id::new(0), 0x100, 0x13);
        if Some(cycle) == stop {
            writer.stop_window(cycle);
        }
    }
    writer.close().unwrap();
    chunk_cycles(&path)
}

#[test]
fn a_recording_window_holds_its_first_and_last_cycles() {
    assert_eq!(window(None, None, false), [5, 6, 7, 8, 9]);
    assert_eq!(window(Some(7), None, true), [7, 8, 9]);
    assert_eq!(window(Some(6), Some(7), true), [6, 7]);
    assert_eq!(window(Some(7), Some(7), true), [7]);
    assert_eq!(window(None, Some(6), false), [5, 6], "open from the first cycle");
    assert!(window(None, None, true).is_empty(), "never started");
}

#[test]
fn an_unordered_writer_applies_the_window_as_it_appends() {
    // The model plans every cycle's events first, then sets the window.
    let path = temp("window-ahead");
    let writer = open(&path).chunk_bytes(1).unordered().windowed().open().unwrap();
    let et: InstEvents = writer.events("core");
    for cycle in 5..=9 {
        et.fetch(cycle, cycle, Id::new(0), 0x100, 0x13);
    }
    writer.start_window(6);
    writer.stop_window(8);
    writer.close().unwrap();
    assert_eq!(chunk_cycles(&path), [6, 7, 8]);
}

#[test]
fn a_recording_window_rejects_misuse() {
    type Calls = fn(&Writer, &InstEvents);
    let cases: [(&str, bool, bool, Calls, &str); 8] = [
        ("open from the first cycle", false, false, |w, _| w.start_window(5), "already open"),
        ("started twice", true, false, |w, _| (w.start_window(5), w.start_window(6)).1, "already open"),
        ("restarted", true, false, |w, _| (w.start_window(5), w.stop_window(6), w.start_window(7)).2,
         "never opens again"),
        ("stopped twice", false, false, |w, _| (w.stop_window(5), w.stop_window(6)).1, "already stopped"),
        ("stopped unstarted", true, false, |w, _| w.stop_window(5), "has not started"),
        ("stopped before its start", true, false, |w, _| (w.start_window(6), w.stop_window(5)).1,
         "before the window's start"),
        ("started below the waterline", true, false, |w, et| {
            et.sample(5, 1, 0, true);
            w.start_window(4)
        }, "may have written"),
        ("stopped below the waterline", false, true, |w, _| (w.advance(10), w.stop_window(9)).1, "may have written"),
    ];
    for (label, windowed, unordered, calls, error) in cases {
        let path = temp("window-misuse");
        let mut builder = open(&path);
        if windowed {
            builder = builder.windowed();
        }
        if unordered {
            builder = builder.unordered();
        }
        let writer = builder.open().unwrap();
        let et: InstEvents = writer.events("core");
        let panic = catch_unwind(AssertUnwindSafe(|| calls(&writer, &et))).expect_err(label);
        let message = (panic.downcast_ref::<String>().cloned())
            .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        assert!(message.contains(error), "{label}: {message}");
    }
}

#[test]
fn a_window_leaves_out_the_objects_created_before_it() {
    // 1, created in cycle 2 and waiting from 2 to 7, is left out with its wait, its issue, and its end. The window from
    // cycle 4 to 6 writes 2, created in its first cycle, 2's wait on 1, and a register write; 2's wait still holds
    // after the window's last cycle, which gets no end, but a final empty chunk.
    let path = temp("window-objects");
    let writer = open(&path).chunk_bytes(1).windowed().open().unwrap();
    let et: InstEvents = writer.events("core");
    let regs: RegisterEvents = writer.events("core");
    et.fetch(2, 1, Id::new(0), 0x100, 0x13);
    for cycle in 2..=7 {
        if cycle == 4 {
            writer.start_window(cycle);
            et.fetch(cycle, 2, Id::new(0), 0x104, 0x13);
            regs.write(cycle, 1, 5);
        }
        et.stall(cycle, 1, None);
        if cycle == 5 {
            et.issue(cycle, 1, Stage::Execute);
        }
        if cycle >= 5 {
            et.stall(cycle, 2, Some(Id::new(1)));
        }
        if cycle == 6 {
            writer.stop_window(cycle);
        }
    }
    et.retire(8, 1);
    writer.close().unwrap();
    assert_eq!(chunk_cycles(&path), [4, 5, 6]);
    let trace = std::fs::read(&path).unwrap();
    assert_eq!(trace[trace.len() - 12..], [6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "the last chunk is empty");
    let text = dump(writer.manifest_path(), &path);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[0].contains("cycle=4") && lines[0].contains("instruction.fetch subject=instruction#2"), "{text}");
    assert!(lines[1].contains("cycle=4") && lines[1].contains("Registers.write"), "{text}");
    assert!(lines[2].contains("cycle=5 ") && lines[2].contains("subject=instruction#2 by=instruction#1"), "{text}");
    assert!(!text.contains("subject=instruction#1"), "{text}");
}

/// The text the reader prints for the trace at `path`: one line per event and per wait's end, as `eventtrace dump`
/// prints them, and its last cycle, when a final empty chunk gives it.
fn dump(manifest: &Path, path: &Path) -> String {
    let manifest = Manifest::load(manifest).unwrap();
    let mut waits = Waits::new(&manifest);
    let mut out = Vec::new();
    for record in Events::open(&manifest, path).unwrap() {
        let record = record.unwrap();
        let ended = waits.record(&record);
        match &record {
            Record::Event(event) => text::write_line(&manifest, event, &mut out).unwrap(),
            Record::End(end) => {
                let wait = ended.iter().find(|w| w.ended == Ended::Record).unwrap();
                text::write_end(&manifest, end.cycle, &wait.begin, &mut out).unwrap();
            }
            Record::LastCycle(cycle) => text::write_last(*cycle, &mut out).unwrap(),
        }
    }
    String::from_utf8(out).unwrap()
}

#[test]
fn the_reader_reads_every_event_back() {
    let path = temp("round");
    let writer = record_plain(&path);
    let text = dump(writer.manifest_path(), &path);
    let lines: Vec<&str> = text.lines().collect();
    // The 13 events, and the ends of 900's two waits, in cycles 3 and 4.
    assert_eq!(lines.len(), 15, "{text}");
    assert!(
        lines[0].contains("cycle=1") && lines[0].contains("fetch.lookup subject=fetch#7"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("instruction.fetch subject=instruction#42"),
        "{}",
        lines[1]
    );
    assert!(
        lines[1].contains("packet=fetch#7") && lines[1].contains("stage=Fetch"),
        "{}",
        lines[1]
    );
    assert!(lines[2].contains("subject=instruction#900"));
    assert!(text.contains("instruction.decode subject=instruction#42 stage=Decode"));
    assert!(text.contains("by=instruction#42"));
    assert!(text.contains("value=-9223372036854775808") && text.contains("value=9223372036854775807"));
    assert!(text.contains("flag=1") && text.contains("flag=0"));
    assert!(text.contains("Registers.write index=7 value=0x000000000000007b"));
    assert!(text.contains("instruction.issue subject=instruction#42 stage=Execute"));
    assert!(lines[8].contains("cycle=3 end begin_id=5 instruction.stall subject=instruction#900"), "{}", lines[8]);
    assert!(lines[12].contains("cycle=4 end begin_id=9 instruction.stall subject=instruction#900"), "{}", lines[12]);
    assert!(lines[14].contains("instruction.flush") && lines[14].contains("cycle=4"));
}

#[test]
fn the_manifest_declares_objects_without_properties() {
    let path = temp("manifest");
    let writer = record_plain(&path);
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(writer.manifest_path()).unwrap()).unwrap();
    assert_eq!(
        writer.manifest_path(),
        path.parent().unwrap().join("core.eventtrace.json")
    );
    let event = |name: &str| {
        manifest["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap()
            .clone()
    };
    let fetch = event("instruction.fetch");
    assert_eq!(fetch["lifecycle"], "create");
    let names: Vec<&str> = fetch["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["bits", "packet", "pc", "stage"]); // the trace's order, by name
    // The parent role is the object's field's; the event's field assigns it, with no role of its own.
    assert!(fetch["fields"][1].get("role").is_none());
    assert_eq!(fetch["fields"][2]["width"], 40); // the held field's width
    assert_eq!(fetch["fields"][3]["width"], 3); // Execute = 4
    // The fields named after the instruction's fields assign them; bits is the event's own.
    let assigns: Vec<bool> = fetch["fields"].as_array().unwrap().iter().map(|f| f["assigns"] == true).collect();
    assert_eq!(assigns, [false, true, true, true]);
    let stall = event("instruction.stall");
    assert_eq!(stall["fields"][0]["role"], "blocked_by");
    assert_eq!(stall["fields"][0]["optional"], true);
    assert!(stall["fields"][0].get("assigns").is_none());
    let site = manifest["sites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["event_name"] == "instruction.stall")
        .unwrap();
    assert_eq!(site["blocks"], true);
    assert_eq!(site["instance"], "core");
    assert!(site["source"].as_str().unwrap().contains("tests/record.rs:"));
    let object = manifest["objects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["name"] == "instruction")
        .unwrap();
    let fields: Vec<&str> = object["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(fields, ["packet", "pc", "stage"]);
    assert_eq!(object["fields"][0]["role"], "parent");
    assert!(
        object["fields"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f.get("property").is_none())
    );
    let stage = manifest["enums"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "Stage")
        .unwrap();
    assert_eq!(
        serde_json::to_string(&stage["values"]).unwrap(),
        r#"{"Fetch":0,"Decode":1,"Execute":4}"#
    );
    assert!(
        manifest["enums"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "TrapCause")
    );
    assert!(manifest.get("counters").is_none());
    let header = std::fs::read(&path).unwrap();
    let digest = <sha2::Sha256 as sha2::Digest>::digest(std::fs::read(writer.manifest_path()).unwrap());
    assert_eq!(&header[..8], b"UCBOET\x04\x00");
    assert_eq!(&header[8..40], &digest[..]);
}

#[test]
fn objects_record_what_the_plain_handles_record() {
    let plain = temp("plain");
    record_plain(&plain);
    let traced = temp("traced");
    let writer = open(&traced).open().unwrap();
    let p = Packet { id: 7, pc: 0x100 };
    let a = Inst {
        id: 42,
        packet: 7,
        pc: 0x100,
        word: 0x13,
    };
    let b = Inst {
        id: 900,
        packet: 7,
        pc: 0x104,
        word: 0x13,
    };
    writer.enable();
    p.et().lookup(1); // pc read from the packet
    a.et().fetch(1, a.word); // packet and pc read from the instruction, bits passed
    b.et().fetch(1, b.word);
    p.et().take(2);
    a.et().decode(2);
    b.et().stall(2, Some(Id::new(a.id)));
    a.et().sample(2, i64::MIN, true);
    b.et().sample(2, i64::MAX, false);
    b.et().stall(3, None);
    RegisterEvents::enabled().write(3, 7, 123);
    a.et().issue(3, Stage::Execute);
    a.et().retire(4);
    b.et().flush(4, Id::new(a.id));
    writer.close().unwrap();
    assert_eq!(std::fs::read(&traced).unwrap(), std::fs::read(&plain).unwrap());
}

#[test]
fn without_an_enabled_writer_objects_record_nothing() {
    let a = Inst {
        id: 1,
        packet: 0,
        pc: 0,
        word: 0,
    };
    a.et().fetch(1, 0);
    a.et().retire(2);
    let path = temp("disabled");
    let writer = open(&path).open().unwrap();
    writer.enable();
    writer.close().unwrap(); // closing turns tracing off
    a.et().fetch(3, 0);
}

#[test]
fn an_unordered_writer_writes_what_an_ordered_one_does() {
    let record = |name: &str, ahead: bool| {
        let path = temp(name);
        let builder = open(&path).chunk_bytes(8);
        let writer = if ahead {
            builder.unordered().open().unwrap()
        } else {
            builder.open().unwrap()
        };
        let et: InstEvents = writer.events("core");
        if ahead {
            // Each instruction's whole life at once, as a model that plans it.
            et.fetch(1, 1, Id::new(0), 0x100, 0x13);
            et.issue(3, 1, Stage::Execute);
            et.retire(6, 1);
            writer.advance(2);
            et.fetch(2, 2, Id::new(0), 0x104, 0x13);
            et.issue(4, 2, Stage::Execute);
            et.retire(5, 2);
        } else {
            et.fetch(1, 1, Id::new(0), 0x100, 0x13);
            et.fetch(2, 2, Id::new(0), 0x104, 0x13);
            et.issue(3, 1, Stage::Execute);
            et.issue(4, 2, Stage::Execute);
            et.retire(5, 2);
            et.retire(6, 1);
        }
        writer.close().unwrap();
        dump(writer.manifest_path(), &path)
    };
    assert_eq!(record("ahead", true), record("in-order", false));
}

/// The lines of `dump`, each without its leading `eventtrace`, split at its first space after that: the cycle, then
/// the rest.
fn lines(manifest: &Path, path: &Path) -> Vec<(String, String)> {
    dump(manifest, path)
        .lines()
        .map(|line| {
            let line = line.strip_prefix("eventtrace ").unwrap_or(line);
            let (cycle, rest) = line.split_once(' ').unwrap();
            (cycle.to_owned(), rest.to_owned())
        })
        .collect()
}

#[test]
fn a_wait_reported_in_every_cycle_is_written_as_its_begin_and_end() {
    let record = |name: &str, ordered: bool, twice: bool| {
        // 2 waits on 1 in cycles 2 to 4, and again in cycle 6. The first wait ends in cycle 5, which has no events,
        // and the second in cycle 7, before the next event, in cycle 9.
        let path = temp(name);
        let builder = Writer::builder(&path, "core")
            .register::<PacketEvents>("core")
            .register::<InstEvents>("mxu0")
            .register::<InstEvents>("mxu1");
        let writer = if ordered { builder } else { builder.unordered() }.open().unwrap();
        let (mxu0, mxu1): (InstEvents, InstEvents) = (writer.events("mxu0"), writer.events("mxu1"));
        type Call<'a> = (u64, Box<dyn Fn(u64) + 'a>);
        let mut calls: Vec<Call> = vec![
            (1, Box::new(|c| mxu0.fetch(c, 1, Id::new(0), 0x100, 0x13))),
            (1, Box::new(|c| mxu0.fetch(c, 2, Id::new(0), 0x104, 0x13))),
            (3, Box::new(|c| mxu0.sample(c, 1, 5, true))),
            (9, Box::new(|c| mxu0.sample(c, 1, 5, true))),
        ];
        for cycle in [2, 3, 4, 6] {
            calls.push((cycle, Box::new(|c| mxu0.stall(c, 2, Some(Id::new(1))))));
            if twice {
                // Each report again, from the other scope's site, which the first one's site precedes.
                calls.push((cycle, Box::new(|c| mxu1.stall(c, 2, Some(Id::new(1))))));
            }
        }
        calls.sort_by_key(|&(cycle, _)| if ordered { cycle } else { u64::MAX - cycle });
        for (cycle, call) in &calls {
            call(*cycle);
        }
        writer.close().unwrap();
        (writer.manifest_path().to_owned(), path)
    };
    let (manifest, once) = record("level-once", true, false);
    let trace = std::fs::read(&once).unwrap();
    assert_eq!(std::fs::read(record("level-twice", true, true).1).unwrap(), trace);
    assert_eq!(std::fs::read(record("level-ahead", false, true).1).unwrap(), trace);
    let lines = lines(&manifest, &once);
    let cycles: Vec<&str> = lines.iter().map(|(cycle, _)| cycle.as_str()).collect();
    assert_eq!(cycles, ["cycle=1", "cycle=1", "cycle=2", "cycle=3", "cycle=5", "cycle=6", "cycle=7", "cycle=9"]);
    assert!(lines[2].1.starts_with("event_id=2 site_id=5 instruction.stall subject=instruction#2"), "{}", lines[2].1);
    assert_eq!(lines[4].1, "end begin_id=2 instruction.stall subject=instruction#2");
    assert_eq!(lines[6].1, "end begin_id=4 instruction.stall subject=instruction#2");
}

#[test]
fn a_wait_whose_subject_changed_is_written_again() {
    let path = temp("level-changed");
    let writer = open(&path).open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 0x100, 0x13);
    et.fetch(1, 2, Id::new(0), 0x104, 0x13);
    for cycle in 2..=5 {
        et.stall(cycle, 2, Some(Id::new(1)));
        if cycle == 3 {
            et.issue(cycle, 2, Stage::Execute); // assigns 2's stage, so its wait's next report is written again
        }
    }
    et.retire(7, 2);
    writer.close().unwrap();
    let waits: Vec<(String, String)> = lines(writer.manifest_path(), &path)
        .into_iter()
        .filter(|(_, rest)| rest.contains("stall"))
        .map(|(cycle, rest)| (cycle, rest.split(' ').next().unwrap().to_owned()))
        .collect();
    let expected = [("cycle=2", "event_id=2"), ("cycle=4", "end"), ("cycle=4", "event_id=4"), ("cycle=6", "end")];
    assert_eq!(waits, expected.map(|(c, r)| (c.to_owned(), r.to_owned())));
}

#[test]
fn a_subject_end_ends_its_waits_without_an_end_record() {
    let path = temp("level-subject");
    let writer = open(&path).open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 0x100, 0x13);
    et.fetch(1, 2, Id::new(0), 0x104, 0x13);
    for cycle in 2..=4 {
        et.stall(cycle, 2, Some(Id::new(1)));
    }
    et.flush(4, 2, Id::new(1));
    et.sample(8, 1, 5, true);
    writer.close().unwrap();
    assert!(!dump(writer.manifest_path(), &path).contains(" end "));
}

#[test]
fn close_leaves_a_wait_open_and_writes_the_last_cycle() {
    let path = temp("level-close");
    let writer = open(&path).chunk_bytes(1).unordered().open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 0x100, 0x13);
    et.fetch(1, 2, Id::new(0), 0x104, 0x13);
    for cycle in [2, 3] {
        et.stall(cycle, 2, Some(Id::new(1))); // ends in cycle 4, which has no events
    }
    et.stall(3, 1, Some(Id::new(2))); // still open when the trace ends
    writer.advance(100);
    writer.close().unwrap();
    assert_eq!(chunk_cycles(&path), [1, 2, 3, 4, 99]);
    let trace = std::fs::read(&path).unwrap();
    assert_eq!(trace[trace.len() - 12..], [99, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "the last chunk is empty");
}

#[test]
fn small_chunks_read_back_the_same() {
    let whole = temp("whole");
    let writer = record_plain(&whole);
    let expected = dump(writer.manifest_path(), &whole);
    {
        let path = temp("small");
        let writer = open(&path).chunk_bytes(1).open().unwrap();
        let packets: PacketEvents = writer.events("core");
        let et: InstEvents = writer.events("core");
        let regs: RegisterEvents = writer.events("core");
        packets.lookup(1, 7, 0x100);
        et.fetch(1, 42, Id::new(7), 0x100, 0x13);
        et.fetch(1, 900, Id::new(7), 0x104, 0x13);
        packets.take(2, 7);
        et.decode(2, 42);
        et.stall(2, 900, Some(Id::new(42)));
        et.sample(2, 42, i64::MIN, true);
        et.sample(2, 900, i64::MAX, false);
        et.stall(3, 900, None);
        regs.write(3, 7, 123);
        et.issue(3, 42, Stage::Execute);
        et.retire(4, 42);
        et.flush(4, 900, Id::new(42));
        writer.close().unwrap();
        assert_eq!(dump(writer.manifest_path(), &path), expected);
    }
}

#[test]
fn the_writer_writes_plain_etbf_only() {
    for name in ["run.etbf.gz", "run.etbf.zst"] {
        let path = temp("compressed").with_file_name(name);
        let opened = open(&path).open();
        assert!(matches!(opened, Err(OpenError::Declaration(m)) if m.contains("plain ETBF")), "{name}");
    }
}

#[test]
fn flush_writes_complete_cycles_and_close_is_idempotent() {
    let path = temp("flush");
    let writer = open(&path).open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 0x100, 0x13);
    writer.flush().unwrap();
    assert_eq!(std::fs::read(&path).unwrap().len(), 40, "cycle 1 is still held");
    et.retire(2, 1);
    writer.flush().unwrap();
    let held = std::fs::read(&path).unwrap().len();
    assert!(held > 40, "cycle 1 is written once cycle 2 arrives");
    writer.close().unwrap();
    assert!(std::fs::read(&path).unwrap().len() > held, "close writes cycle 2");
    writer.close().unwrap();
    writer.flush().unwrap();
}

#[test]
fn a_rejected_call_leaves_the_trace_as_it_was() {
    let good = temp("good");
    let writer = open(&good).open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 0x100, 0x13);
    et.retire(5, 1);
    writer.close().unwrap();

    let path = temp("rejected");
    let writer = open(&path).open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 0x100, 0x13);
    if cfg!(debug_assertions) {
        // Release builds skip the checks of values.
        let wide = catch_unwind(AssertUnwindSafe(|| et.fetch(9, 2, Id::new(0), 1 << 40, 0x13)));
        assert!(wide.is_err(), "a pc wider than 40 bits panics");
    }
    et.retire(5, 1); // the panic neither recorded nor advanced to cycle 9
    let early = catch_unwind(AssertUnwindSafe(|| et.retire(4, 1)));
    assert!(early.is_err(), "an event before the last event's cycle panics");
    writer.close().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), std::fs::read(&good).unwrap());
    let late = catch_unwind(AssertUnwindSafe(|| et.retire(6, 1)));
    assert!(late.is_err(), "recording after close panics");
}

#[test]
fn cycles_stop_at_the_last_valid_one() {
    let path = temp("last_cycle");
    let writer = open(&path).unordered().open().unwrap();
    let et: InstEvents = writer.events("core");
    // The last valid cycle is 2^64 - 2, so that an event's effects, from the cycle after it, fall on a cycle too.
    for call in [
        Box::new(|| et.retire(u64::MAX, 1)) as Box<dyn Fn()>,
        Box::new(|| writer.advance(u64::MAX)),
        Box::new(|| writer.stop_window(u64::MAX)),
    ] {
        let refused = catch_unwind(AssertUnwindSafe(call)).unwrap_err();
        let message = refused.downcast_ref::<String>().unwrap();
        assert!(message.contains("is past the last valid cycle, 18446744073709551614"), "{message}");
    }
    et.decode(u64::MAX - 1, 1);
    writer.close().unwrap();
}

#[test]
#[should_panic(expected = "which advance() was given")]
fn an_unordered_writer_rejects_events_before_advance() {
    let path = temp("advance");
    let writer = open(&path).unordered().open().unwrap();
    let et: InstEvents = writer.events("core");
    writer.advance(5);
    et.retire(4, 1);
}

#[test]
#[should_panic(expected = "another EventTrace writer is already enabled")]
fn one_writer_is_enabled_per_thread() {
    let (a, b) = (temp("first"), temp("second"));
    let (first, second) = (open(&a).open().unwrap(), open(&b).open().unwrap());
    first.enable();
    second.enable();
}

#[test]
fn events_in_several_scopes_name_their_scope() {
    let path = temp("scopes");
    let writer = Writer::builder(&path, "core")
        .register::<PacketEvents>("core")
        .register::<InstEvents>("mxu0")
        .register::<InstEvents>("mxu1")
        .open()
        .unwrap();
    writer.enable();
    let a = Inst {
        id: 1,
        packet: 0,
        pc: 0,
        word: 0,
    };
    a.et_in("mxu1").fetch(1, 0);
    let ambiguous = catch_unwind(AssertUnwindSafe(|| a.et().retire(2)));
    assert!(ambiguous.is_err(), "et() without a scope panics when there are several");
    writer.close().unwrap();
    assert!(dump(writer.manifest_path(), &path).contains("site_id=10 instruction.fetch"));
}

#[test]
fn open_rejects_what_the_manifest_cannot_hold() {
    let path = temp("rejects");
    let twice = open(&path).register::<RegisterEvents>("core").open();
    assert!(matches!(twice, Err(OpenError::Declaration(m)) if m.contains("registered twice")));
    let unregistered = Writer::builder(&path, "core").register::<WaitEvents>("core").open();
    assert!(
        matches!(unregistered, Err(OpenError::Declaration(m)) if m.contains("no registered events trait declares"))
    );
    let design = Writer::builder(&path, "a/b").open();
    assert!(matches!(design, Err(OpenError::Declaration(m)) if m.contains("must name a file")));
    let same = Writer::builder(path.with_file_name(".").join("core.eventtrace.json"), "core").open();
    assert!(matches!(same, Err(OpenError::Declaration(m)) if m.contains("must differ")));
}

#[test]
fn a_subject_id_must_fit_its_objects_ids() {
    let path = temp("lanes");
    let writer = Writer::builder(&path, "core").register::<LaneEvents>("core").open().unwrap();
    let lanes: LaneEvents = writer.events("core");
    lanes.start(1, 255);
    let wide = catch_unwind(AssertUnwindSafe(|| lanes.start(1, 256)));
    // Debug builds check it; release builds record it, as a trace takes any 64-bit ID.
    assert_eq!(wide.is_err(), cfg!(debug_assertions), "a lane's ID above 8 bits panics in debug builds only");
    writer.close().unwrap();
    let recorded = if cfg!(debug_assertions) { 1 } else { 2 };
    assert_eq!(dump(writer.manifest_path(), &path).lines().count(), recorded);
}

#[test]
#[cfg(not(debug_assertions))]
fn release_builds_record_values_unchecked() {
    let path = temp("unchecked");
    let writer = open(&path).open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 1 << 40, 0x13); // a pc wider than its 40 bits
    writer.close().unwrap();
    let manifest = Manifest::load(writer.manifest_path()).unwrap();
    let read: Result<Vec<_>, _> = Events::open(&manifest, &path).unwrap().collect();
    assert!(read.is_err(), "the reader refuses the value");
}

#[test]
fn a_panic_keeps_only_the_complete_cycles() {
    let record = |name: &str, panics: bool, ahead: bool| {
        let path = temp(name);
        let run = catch_unwind(AssertUnwindSafe(|| {
            let builder = open(&path);
            let writer = if ahead { builder.unordered() } else { builder }.open().unwrap();
            let et: InstEvents = writer.events("core");
            et.fetch(1, 1, Id::new(0), 0x100, 0x13);
            et.retire(5, 1); // held; an ordered writer completes cycle 1
            if ahead {
                writer.advance(3); // completes cycle 1
            }
            if panics {
                panic!("the model failed");
            }
        }));
        assert_eq!(run.is_err(), panics);
        std::fs::read(&path).unwrap()
    };
    let one = temp("one");
    let writer = open(&one).open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 0x100, 0x13);
    writer.close().unwrap();
    let one = std::fs::read(&one).unwrap();
    assert_eq!(record("panic-ordered", true, false), one);
    assert_eq!(record("panic-ahead", true, true), one);
    assert_ne!(record("dropped", false, false), one, "a writer dropped without a panic writes every cycle");
}

#[test]
fn the_first_write_error_ends_the_trace() {
    let path = temp("full");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/dev/full", &path).unwrap();
    let writer = open(&path).chunk_bytes(1).open().unwrap();
    let et: InstEvents = writer.events("core");
    et.fetch(1, 1, Id::new(0), 0x100, 0x13);
    et.retire(2, 1);
    let error = writer.flush().unwrap_err();
    assert_eq!(error.raw_os_error(), Some(28), "ENOSPC: {error}");
    et.retire(3, 1); // recorded, but never written
    writer.flush().unwrap();
    writer.close().unwrap();
}

#[test]
#[should_panic(expected = "did not register instruction")]
fn an_object_whose_events_the_writer_did_not_register_panics() {
    let path = temp("unregistered");
    let writer = Writer::builder(&path, "core").register::<PacketEvents>("core").open().unwrap();
    writer.enable();
    let a = Inst {
        id: 1,
        packet: 0,
        pc: 0,
        word: 0,
    };
    a.et().retire(2);
}
