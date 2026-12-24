//! The reader's records, from traces built here byte by byte: waits paired by end records, by their subject's end,
//! and by the trace's end, the final empty chunk, and each rule of docs/formats.md about ends, empty chunks, and
//! objects' lives that makes a reader refuse a trace.

use std::path::PathBuf;

use eventtrace_reader::waits::{self, Ended};
use eventtrace_reader::{Events, Manifest, Record};
use sha2::{Digest, Sha256};

/// Site 0 begins waits of `instruction.stall`, whose `by` names a blocker; site 1 records `instruction.issue`, site 2
/// `instruction.retire`, which completes its subject, site 3 `instruction.stall` without blocking, and site 4
/// `instruction.fetch`, which creates its subject.
const MANIFEST: &str = r#"{
  "events": [
    {"name": "instruction.fetch", "subject": "instruction", "lifecycle": "create", "fields": []},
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
    {"site_id": 3, "event_name": "instruction.stall"},
    {"site_id": 4, "event_name": "instruction.fetch"}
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
const FETCH: u8 = 8;

/// The chunk at cycle 0 that every trace here starts with: instructions 1 and 2 are created, events 0 and 1, so the
/// events of the chunks after it are numbered from 2.
const CREATED: (u64, &[u8]) = (0, &[FETCH, 1, FETCH, 2]);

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
    bytes.extend(4u16.to_le_bytes());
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
    // Cycle 10: instruction 1 stalls on 0 (event 2), and 2 issues (event 3). Cycle 13: the wait ends, two events back.
    let bytes = trace(&[CREATED, (10, &[STALL, 1, 0, ISSUE, 2, MARK, 3, END, 2, ISSUE, 1])]);
    let (records, error) = read(&m, bytes);
    assert_eq!(error, None);
    assert!(matches!(records[4], Record::End(end) if end.cycle == 13 && end.begin == 2));
    assert_eq!(waits_of(&m, &records), vec![(2, 10, 13, Ended::Record)]);
}

#[test]
fn a_subject_end_ends_its_waits_after_its_cycle() {
    let m = manifest("subject");
    // Instruction 1 retires at cycle 4 before, in site order, its stall begins in the same cycle; its waits end at 5.
    let bytes = trace(&[CREATED, (2, &[STALL, 1, 0, MARK, 2, STALL, 1, 3, RETIRE, 1, MARK, 1, ISSUE, 2])]);
    let (records, error) = read(&m, bytes);
    assert_eq!(error, None);
    assert_eq!(waits_of(&m, &records), vec![(2, 2, 5, Ended::Subject), (3, 4, 5, Ended::Subject)]);
}

#[test]
fn a_wait_still_open_holds_through_the_last_cycle() {
    let m = manifest("open");
    let (records, _) = read(&m, trace(&[CREATED, (3, &[STALL, 1, 0])]));
    assert_eq!(waits_of(&m, &records), vec![(2, 3, 4, Ended::Trace)]);
    // A final empty chunk moves the last cycle on.
    let (records, error) = read(&m, trace(&[CREATED, (3, &[STALL, 1, 0]), (90, &[])]));
    assert_eq!(error, None);
    assert!(matches!(records.last(), Some(Record::LastCycle(90))));
    assert_eq!(waits_of(&m, &records), vec![(2, 3, 91, Ended::Trace)]);
}

#[test]
fn a_cycle_may_hold_only_ends_and_a_chunk_may_start_with_one() {
    let m = manifest("only-ends");
    let bytes = trace(&[CREATED, (1, &[STALL, 1, 0, STALL, 2, 0]), (5, &[END, 2, MARK, 2, END, 1])]);
    let (records, error) = read(&m, bytes);
    assert_eq!(error, None);
    assert_eq!(waits_of(&m, &records), vec![(2, 1, 5, Ended::Record), (3, 1, 7, Ended::Record)]);
}

#[test]
fn a_cut_off_trace_keeps_its_records_before_the_cut() {
    let m = manifest("cut");
    let mut bytes = trace(&[CREATED, (1, &[STALL, 1, 0, MARK, 1, ISSUE, 2])]);
    bytes.truncate(bytes.len() - 1);
    let (records, error) = read(&m, bytes);
    assert!(error.unwrap().contains("cut off"));
    assert_eq!(waits_of(&m, &records), vec![(2, 1, 2, Ended::Trace)]);
}

#[test]
fn an_object_ending_may_be_named_in_its_cycle_and_a_field_may_name_an_object_never_created() {
    let m = manifest("named");
    // Instruction 1 retires at cycle 1 and issues in the same cycle, at a later site. Instruction 2 stalls on 9, an
    // object created before the trace, if it holds a window, which the trace does not hold.
    let bytes = trace(&[CREATED, (1, &[ISSUE, 1, RETIRE, 1, STALL, 2, 9])]);
    let (records, error) = read(&m, bytes);
    assert_eq!(error, None);
    assert_eq!(records.len(), 5);
}

/// The error reading `payloads` as chunks from cycle 1 on, one per payload, each 10 cycles after the one before,
/// after the chunk that creates instructions 1 and 2.
fn refused(test: &str, payloads: &[&[u8]]) -> String {
    let m = manifest(test);
    let mut chunks = vec![CREATED];
    chunks.extend(payloads.iter().enumerate().map(|(i, p)| (1 + 10 * i as u64, *p)));
    read(&m, trace(&chunks)).1.expect("the reader refuses the trace")
}

#[test]
fn the_reader_refuses_an_end_naming_no_open_wait() {
    assert!(refused("zero", &[&[STALL, 1, 0, MARK, 1, END, 0]]).contains("goes back 0 events"));
    assert!(refused("far", &[&[STALL, 1, 0, MARK, 1, END, 4]]).contains("goes back 4 events, but 3 came"));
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
fn the_reader_refuses_a_create_whose_id_is_not_above_its_types_latest() {
    let again = refused("again", &[&[FETCH, 2]]);
    assert!(again.contains("instruction.fetch at cycle 1 creates instruction#2, which is not above instruction#2"), "{again}");
    let lower = refused("lower", &[&[FETCH, 3, FETCH, 1]]);
    assert!(lower.contains("creates instruction#1, which is not above instruction#3"), "{lower}");
    let ended = refused("recreated", &[&[RETIRE, 1, MARK, 1, FETCH, 1]]);
    assert!(ended.contains("creates instruction#1, which is not above instruction#2"), "{ended}");
}

#[test]
fn the_reader_refuses_an_event_on_an_object_that_is_not_live() {
    let never = refused("never", &[&[ISSUE, 9]]);
    assert!(never.contains("instruction.issue at cycle 1 names instruction#9, which is not live"), "{never}");
    let ended = refused("ended", &[&[RETIRE, 1, MARK, 1, ISSUE, 1]]);
    assert!(ended.contains("instruction.issue at cycle 2 names instruction#1, which is not live"), "{ended}");
    let new = refused("new", &[&[FETCH, 3, ISSUE, 3]]);
    assert!(new.contains("names instruction#3, created in that cycle, which exists only from the next"), "{new}");
    // The reader gives the records before the one it refuses.
    let m = manifest("before");
    let (records, error) = read(&m, trace(&[CREATED, (1, &[ISSUE, 1, ISSUE, 9])]));
    assert!(error.is_some());
    assert_eq!(records.len(), 3);
}

#[test]
fn the_reader_takes_cycles_up_to_the_last_valid_one() {
    let last = u64::MAX - 1;
    let m = manifest("last");
    let (records, error) = read(&m, trace(&[CREATED, (last, &[ISSUE, 1])]));
    assert_eq!((records.len(), error), (3, None));
    let past = refused_at(&m, &[CREATED, (last, &[ISSUE, 1, MARK, 1, ISSUE, 2])]);
    assert!(past.contains("passes the last valid cycle, 18446744073709551614"), "{past}");
    let chunk = refused_at(&m, &[CREATED, (u64::MAX, &[ISSUE, 1])]);
    assert!(chunk.contains("a chunk starts at cycle 18446744073709551615, past the last valid cycle"), "{chunk}");
}

/// The error reading the trace of `chunks`.
fn refused_at(m: &Manifest, chunks: &[(u64, &[u8])]) -> String {
    read(m, trace(chunks)).1.expect("the reader refuses the trace")
}

/// The error loading `text` as a manifest, written for `test`.
fn manifest_refused(test: &str, text: &str) -> String {
    let dir: PathBuf = std::env::temp_dir().join(format!("eventtrace-reader-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("design.eventtrace.json");
    std::fs::write(&path, text).unwrap();
    Manifest::load(&path).err().expect("the reader refuses the manifest").0
}

#[test]
fn the_reader_refuses_sites_not_numbered_from_0_in_order() {
    // Sites 1 and 2 swap IDs, so the list reads 0, 2, 1, 3, 4: every ID once, out of order.
    let swapped = MANIFEST.replace(r#""site_id": 1,"#, r#""site_id": 9,"#).replace(r#""site_id": 2,"#, r#""site_id": 1,"#);
    let error = manifest_refused("swapped", &swapped.replace(r#""site_id": 9,"#, r#""site_id": 2,"#));
    assert!(error.contains("the site at position 1 has ID 2; sites are numbered from 0 and listed in ID order"), "{error}");
    let gap = manifest_refused("gap", &MANIFEST.replace(r#""site_id": 4,"#, r#""site_id": 5,"#));
    assert!(gap.contains("the site at position 4 has ID 5"), "{gap}");
}

#[test]
fn the_reader_refuses_a_field_with_a_reserved_name() {
    let error = manifest_refused("reserved", &MANIFEST.replace(r#"{"name": "by","#, r#"{"name": "subject","#));
    assert!(error.contains("instruction.stall has a field named subject, a name every record already has"), "{error}");
}

#[test]
fn the_reader_refuses_another_format_version() {
    let m = manifest("version");
    let mut bytes = trace(&[CREATED, (1, &[ISSUE, 1])]);
    bytes[6] = 3;
    let error = Events::new(&m, bytes.as_slice(), "trace".to_string()).err().unwrap();
    assert!(error.0.contains("format version 3"));
}
