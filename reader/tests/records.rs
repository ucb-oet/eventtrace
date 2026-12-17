//! The reader's records, from traces built here byte by byte: waits paired by end records, by their subject's end,
//! and by the trace's end, the final empty chunk, and each rule of docs/formats.md about ends and empty chunks that
//! makes a reader refuse a trace.

use std::path::PathBuf;

use eventtrace_reader::waits::{self, Ended};
use eventtrace_reader::{Events, Manifest, Record};
use sha2::{Digest, Sha256};

/// Site 0 begins waits of `instruction.stall`, whose `by` names a blocker; site 1 records `instruction.issue`, site 2
/// `instruction.retire`, which completes its subject, and site 3 `instruction.stall` without blocking.
const MANIFEST: &str = r#"{
  "events": [
    {"name": "instruction.issue", "subject": "instruction", "fields": []},
    {"name": "instruction.retire", "subject": "instruction", "lifecycle": "complete", "fields": []},
    {"name": "instruction.stall", "subject": "instruction", "fields": [
      {"name": "by", "type": "Id", "object": "instruction", "role": "blocked_by"}]}
  ],
  "objects": [],
  "enums": [],
  "sites": [
    {"site_id": 0, "event_name": "instruction.stall", "blocks": true},
    {"site_id": 1, "event_name": "instruction.issue"},
    {"site_id": 2, "event_name": "instruction.retire"},
    {"site_id": 3, "event_name": "instruction.stall"}
  ]
}
"#;

/// Record codes: a cycle marker, a wait's end, and site s's event, `4 + s`.
const MARK: u8 = 0;
const END: u8 = 1;
const STALL: u8 = 4;
const ISSUE: u8 = 5;
const RETIRE: u8 = 6;
const PLAIN_STALL: u8 = 7;

/// The manifest, written to a file of its own, for `test`.
fn manifest(test: &str) -> Manifest {
    let dir: PathBuf = std::env::temp_dir().join(format!("eventtrace-reader-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("design.eventtrace.json");
    std::fs::write(&path, MANIFEST).unwrap();
    Manifest::load(&path).unwrap()
}

/// A trace of `chunks`, each its first cycle and payload, behind a header for the manifest.
fn trace(chunks: &[(u64, &[u8])]) -> Vec<u8> {
    let mut bytes = b"UCBOET".to_vec();
    bytes.extend(3u16.to_le_bytes());
    bytes.extend(Sha256::digest(MANIFEST.as_bytes()));
    for (cycle, payload) in chunks {
        bytes.extend(cycle.to_le_bytes());
        bytes.extend((payload.len() as u32).to_le_bytes());
        bytes.extend(*payload);
    }
    bytes
}

/// The records of `bytes`, or the first error reading them, with the records before it.
fn read(manifest: &Manifest, bytes: Vec<u8>) -> (Vec<Record>, Option<String>) {
    let mut records = Vec::new();
    for record in Events::new(manifest, bytes.as_slice(), "trace".to_string()).unwrap() {
        match record {
            Ok(record) => records.push(record),
            Err(e) => return (records, Some(e.0)),
        }
    }
    (records, None)
}

/// The waits of `records`, as (begin's event number, from, to, what ended it), in the order they ended.
fn waits_of(manifest: &Manifest, records: &[Record]) -> Vec<(u64, u64, u64, Ended)> {
    waits::all(manifest, records).iter().map(|w| (w.begin.event_id, w.from, w.to, w.ended)).collect()
}

#[test]
fn an_end_record_ends_the_wait_it_names() {
    let m = manifest("end");
    // Cycle 10: instruction 1 stalls on 0 (event 0), and 2 issues (event 1). Cycle 13: the wait ends, two events back.
    let bytes = trace(&[(10, &[STALL, 1, 0, ISSUE, 2, MARK, 3, END, 2, ISSUE, 1])]);
    let (records, error) = read(&m, bytes);
    assert_eq!(error, None);
    assert!(matches!(records[2], Record::End(end) if end.cycle == 13 && end.begin == 0));
    assert_eq!(waits_of(&m, &records), vec![(0, 10, 13, Ended::Record)]);
}

#[test]
fn a_subject_end_ends_its_waits_after_its_cycle() {
    let m = manifest("subject");
    // Instruction 1 retires at cycle 4 before, in site order, its stall begins in the same cycle; its waits end at 5.
    let bytes = trace(&[(2, &[STALL, 1, 0, MARK, 2, STALL, 1, 3, RETIRE, 1, MARK, 1, ISSUE, 0])]);
    let (records, error) = read(&m, bytes);
    assert_eq!(error, None);
    assert_eq!(waits_of(&m, &records), vec![(0, 2, 5, Ended::Subject), (1, 4, 5, Ended::Subject)]);
}

#[test]
fn a_wait_still_open_holds_through_the_last_cycle() {
    let m = manifest("open");
    let (records, _) = read(&m, trace(&[(3, &[STALL, 1, 0])]));
    assert_eq!(waits_of(&m, &records), vec![(0, 3, 4, Ended::Trace)]);
    // A final empty chunk moves the last cycle on.
    let (records, error) = read(&m, trace(&[(3, &[STALL, 1, 0]), (90, &[])]));
    assert_eq!(error, None);
    assert!(matches!(records.last(), Some(Record::LastCycle(90))));
    assert_eq!(waits_of(&m, &records), vec![(0, 3, 91, Ended::Trace)]);
}

#[test]
fn a_cycle_may_hold_only_ends_and_a_chunk_may_start_with_one() {
    let m = manifest("only-ends");
    let bytes = trace(&[(1, &[STALL, 1, 0, STALL, 2, 0]), (5, &[END, 2, MARK, 2, END, 1])]);
    let (records, error) = read(&m, bytes);
    assert_eq!(error, None);
    assert_eq!(waits_of(&m, &records), vec![(0, 1, 5, Ended::Record), (1, 1, 7, Ended::Record)]);
}

#[test]
fn a_cut_off_trace_keeps_its_records_before_the_cut() {
    let m = manifest("cut");
    let mut bytes = trace(&[(1, &[STALL, 1, 0, MARK, 1, ISSUE, 2])]);
    bytes.truncate(bytes.len() - 1);
    let (records, error) = read(&m, bytes);
    assert!(error.unwrap().contains("cut off"));
    assert_eq!(waits_of(&m, &records), vec![(0, 1, 2, Ended::Trace)]);
}

/// The error reading `payloads` as chunks from cycle 1 on, one per payload, each 10 cycles after the one before.
fn refused(test: &str, payloads: &[&[u8]]) -> String {
    let m = manifest(test);
    let chunks: Vec<(u64, &[u8])> = payloads.iter().enumerate().map(|(i, p)| (1 + 10 * i as u64, *p)).collect();
    read(&m, trace(&chunks)).1.expect("the reader refuses the trace")
}

#[test]
fn the_reader_refuses_an_end_naming_no_open_wait() {
    assert!(refused("zero", &[&[STALL, 1, 0, MARK, 1, END, 0]]).contains("goes back 0 events"));
    assert!(refused("far", &[&[STALL, 1, 0, MARK, 1, END, 2]]).contains("goes back 2 events, but 1 came"));
    assert!(refused("plain", &[&[PLAIN_STALL, 1, 0, MARK, 1, END, 1]]).contains("began no wait still open"));
    assert!(refused("twice", &[&[STALL, 1, 0, MARK, 1, END, 1, MARK, 1, END, 1]]).contains("began no wait still open"));
    let after_retire: &[u8] = &[STALL, 1, 0, MARK, 1, RETIRE, 1, MARK, 1, END, 2];
    assert!(refused("retired", &[after_retire]).contains("began no wait still open"));
}

#[test]
fn the_reader_refuses_an_end_after_an_event_of_its_cycle() {
    assert!(refused("order", &[&[STALL, 1, 0, MARK, 1, ISSUE, 2, END, 2]]).contains("comes after an event"));
}

#[test]
fn the_reader_refuses_an_empty_chunk_before_the_last() {
    assert!(refused("empty", &[&[ISSUE, 1], &[], &[ISSUE, 1]]).contains("empty chunk at cycle 11 is not the last"));
}

#[test]
fn the_reader_refuses_another_format_version() {
    let m = manifest("version");
    let mut bytes = trace(&[(1, &[ISSUE, 1])]);
    bytes[6] = 2;
    let error = Events::new(&m, bytes.as_slice(), "trace".to_string()).err().unwrap();
    assert!(error.0.contains("format version 2"));
}
