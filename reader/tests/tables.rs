//! `eventtrace tables`, run on a small trace built here byte by byte, with its Parquet files read back: the tables and
//! columns the manifest and view call for, their rows and order, and that a failed run leaves no folder.

use std::path::{Path, PathBuf};
use std::process::Command;

use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Instructions, created by `fetch` and moved by `move`, whose `stall` blocks; `tick`, without a subject; and `uop`, a
/// type of which the trace has no object.
fn manifest() -> Value {
    let stage = json!({"name": "stage", "type": "Enum", "enum": "Stage", "width": 2, "assigns": true});
    json!({
        "events": [
            {"name": "insn.fetch", "subject": "insn", "lifecycle": "create", "fields": [
                {"name": "pc", "type": "UInt", "width": 8, "assigns": true}, stage]},
            {"name": "insn.move", "subject": "insn", "fields": [stage]},
            {"name": "insn.retire", "subject": "insn", "lifecycle": "complete", "fields": []},
            {"name": "insn.squash", "subject": "insn", "lifecycle": "abort", "fields": [
                {"name": "by", "type": "Id", "object": "insn", "optional": true, "role": "aborted_by"}]},
            {"name": "insn.stall", "subject": "insn", "fields": [{"name": "delta", "type": "SInt", "width": 4}]},
            {"name": "tick", "fields": [{"name": "count", "type": "UInt", "width": 8}]},
            {"name": "uop.make", "subject": "uop", "lifecycle": "create", "fields": [
                {"name": "insn", "type": "Id", "object": "insn", "assigns": true}]}
        ],
        "objects": [
            {"name": "insn", "fields": [
                {"name": "pc", "type": "UInt", "width": 8},
                {"name": "stage", "type": "Enum", "enum": "Stage", "width": 2}]},
            {"name": "uop", "fields": [{"name": "insn", "type": "Id", "object": "insn", "role": "parent"}]}
        ],
        "enums": [{"name": "Stage", "values": {"Decode": 0, "Execute": 1}}],
        "sites": [
            {"site_id": 0, "event_name": "insn.fetch", "instance": "core", "source": "Core.scala:1"},
            {"site_id": 1, "event_name": "insn.move"},
            {"site_id": 2, "event_name": "insn.retire"},
            {"site_id": 3, "event_name": "insn.squash"},
            {"site_id": 4, "event_name": "insn.stall", "blocks": true},
            {"site_id": 5, "event_name": "tick"},
            {"site_id": 6, "event_name": "uop.make"}
        ]
    })
}

/// Record codes: a cycle marker, a wait's end, and each site's event.
const MARK: u8 = 0;
const END: u8 = 1;
const FETCH: u8 = 4;
const MOVE: u8 = 5;
const RETIRE: u8 = 6;
const SQUASH: u8 = 7;
const STALL: u8 = 8;
const TICK: u8 = 9;

/// Cycles 10 to 16, then the trace's last cycle, 20. Instruction 2 ends before the older instruction 1, and 3 is live
/// when the trace ends.
#[rustfmt::skip]
const TRACE: [(u64, &[u8]); 2] = [
    (10, &[
        FETCH, 1, 5, 0, FETCH, 2, 6, 1,                 // 10: 1 is assigned Decode (event 0), and 2 Execute (event 1)
        MARK, 1, STALL, 1, 1, TICK, 7,                  // 11: 1 stalls, with delta -1 (event 2), and a tick (event 3)
        MARK, 1, RETIRE, 2,                             // 12: 2 retires (event 4)
        MARK, 1, END, 3, MOVE, 1, 1,                    // 13: event 2's wait ends, and 1 moves to Execute (event 5)
        MARK, 1, MOVE, 1, 1,                            // 14: 1 is assigned Execute again (event 6)
        MARK, 1, STALL, 1, 2,                           // 15: 1 stalls, with delta 1 (event 7)
        MARK, 1, FETCH, 3, 7, 3, SQUASH, 1, 1,          // 16: 3 is assigned stage 3 (event 8), and 1 is squashed (event 9)
    ]),
    (20, &[]),
];

/// A folder of `test`'s own holding the view and a bundle: `manifest`, and a trace of `chunks`.
fn inputs(test: &str, manifest: &Value, chunks: &[(u64, &[u8])]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("eventtrace-tables-{}-{test}", std::process::id()));
    std::fs::create_dir_all(dir.join("bundle")).unwrap();
    let view = json!({"object": "insn", "tracks": "stage", "created_in": {"fetch": "Decode"}});
    std::fs::write(dir.join("view.json"), view.to_string()).unwrap();
    let manifest = manifest.to_string();
    std::fs::write(dir.join("bundle/design.eventtrace.json"), &manifest).unwrap();
    let mut trace = b"UCBOET".to_vec();
    trace.extend(4u16.to_le_bytes());
    trace.extend(Sha256::digest(manifest.as_bytes()));
    for (cycle, payload) in chunks {
        trace.extend(cycle.to_le_bytes());
        trace.extend((payload.len() as u32).to_le_bytes());
        trace.extend(*payload);
    }
    std::fs::write(dir.join("bundle/run.etbf"), trace).unwrap();
    dir
}

/// Runs `eventtrace tables` on `inputs`' files, and gives the error it prints if it fails.
fn tables(dir: &Path) -> Result<PathBuf, String> {
    let folder = dir.join("tables");
    let mut command = Command::new(env!("CARGO_BIN_EXE_eventtrace"));
    let output = command.arg("tables").args([&dir.join("view.json"), &dir.join("bundle"), &folder]).output().unwrap();
    if output.status.success() { Ok(folder) } else { Err(String::from_utf8(output.stderr).unwrap()) }
}

/// A table as text: its columns' names, then each row, with `-` for an empty cell.
fn read(folder: &Path, table: &str) -> Vec<String> {
    let file = std::fs::File::open(folder.join(format!("{table}.parquet"))).unwrap();
    let reader = SerializedFileReader::new(file).unwrap();
    let schema = reader.metadata().file_metadata().schema_descr();
    let names: Vec<&str> = schema.columns().iter().map(|c| c.name()).collect();
    let mut lines = vec![names.join(" ")];
    for row in reader.get_row_iter(None).unwrap() {
        let cells = row.unwrap().get_column_iter().map(|(_, cell)| match cell {
            Field::Null => "-".to_string(),
            Field::Str(text) => text.clone(),
            other => other.to_string(),
        }).collect::<Vec<_>>();
        lines.push(cells.join(" "));
    }
    lines
}

#[test]
fn a_trace_becomes_its_tables() {
    let folder = tables(&inputs("rows", &manifest(), &TRACE)).unwrap();
    let mut files: Vec<String> =
        std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
    files.sort();
    assert_eq!(
        files,
        [
            "event.insn.fetch.parquet",
            "event.insn.move.parquet",
            "event.insn.retire.parquet",
            "event.insn.squash.parquet",
            "event.insn.stall.parquet",
            "event.tick.parquet",
            "event.uop.make.parquet",
            "history.insn.stage.parquet",
            "object.insn.parquet",
            "object.uop.parquet",
            "sites.parquet",
            "waits.parquet",
        ]
    );
    let expect = |table: &str, lines: &[&str]| assert_eq!(read(&folder, table), lines, "{table}");
    expect("object.insn", &[
        "id created_cycle ended_cycle ended_by aborted pc",
        "1 10 16 insn.squash true 5",
        "2 10 12 insn.retire false 6",
        "3 16 - - - 7",
    ]);
    // `created_in` gives each its create cycle, and a value assigned again goes on.
    expect("history.insn.stage", &[
        "id value from_cycle to_cycle",
        "1 Decode 10 14",
        "1 Execute 14 17",
        "2 Decode 10 11",
        "2 Execute 11 13",
        "3 Decode 16 17",
        "3 Stage(3) 17 21",
    ]);
    // The first wait ends by its end record, and the second by its subject's end.
    expect("waits", &[
        "object id event event_id from_cycle to_cycle",
        "insn 1 insn.stall 2 11 13",
        "insn 1 insn.stall 7 15 17",
    ]);
    expect("event.insn.fetch", &[
        "event_id cycle site_id subject pc stage",
        "0 10 0 1 5 Decode",
        "1 10 0 2 6 Execute",
        "8 16 0 3 7 Stage(3)",
    ]);
    expect("event.insn.squash", &["event_id cycle site_id subject by", "9 16 3 1 -"]);
    expect("event.insn.stall", &["event_id cycle site_id subject delta", "2 11 4 1 -1", "7 15 4 1 1"]);
    expect("event.tick", &["event_id cycle site_id count", "3 11 5 7"]);
    // Tables without rows still have their columns.
    expect("object.uop", &["id created_cycle ended_cycle ended_by aborted insn"]);
    expect("event.uop.make", &["event_id cycle site_id subject insn"]);
    assert_eq!(read(&folder, "sites")[..3], [
        "site_id event instance source blocks",
        "0 insn.fetch core Core.scala:1 false",
        "1 insn.move - - false",
    ]);
}

#[test]
fn a_failed_run_leaves_no_folder() {
    // The second chunk moves an instruction that was never created.
    let dir = inputs("failed", &manifest(), &[TRACE[0], (20, &[MOVE, 9, 0])]);
    tables(&dir).unwrap_err();
    assert!(!dir.join("tables").exists());
}

#[test]
fn an_existing_folder_is_refused_and_kept() {
    let dir = inputs("existing", &manifest(), &TRACE);
    std::fs::create_dir(dir.join("tables")).unwrap();
    std::fs::write(dir.join("tables/kept"), "").unwrap();
    assert!(tables(&dir).unwrap_err().contains("cannot create the folder"));
    assert!(dir.join("tables/kept").exists());
}

#[test]
fn a_field_named_as_an_object_tables_column_is_refused() {
    let mut manifest = manifest();
    manifest["objects"][1]["fields"][0]["name"] = json!("id");
    manifest["events"][6]["fields"][0]["name"] = json!("id");
    let error = tables(&inputs("names", &manifest, &TRACE)).unwrap_err();
    assert!(error.contains("uop has a field named id"), "{error}");
}
