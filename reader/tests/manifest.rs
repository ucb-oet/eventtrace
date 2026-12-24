//! The manifest rules of docs/formats.md that the reader checks when it loads a manifest: one valid manifest, and for
//! each rule, the same manifest changed to break it, which the reader must refuse with its own message.

use eventtrace_reader::Manifest;
use serde_json::{Value, json};

/// A manifest that keeps every rule: an event without a subject, `Tick`; instructions, created by `decode` with their
/// parent packet and a stage, moved by `issue`, aborted by `squash`, and blocked by `stall` at its blocking site 4;
/// and packets, created by `fetch`.
fn valid() -> Value {
    json!({
        "events": [
            {"name": "Tick", "fields": [{"name": "count", "type": "UInt", "width": 8}]},
            {"name": "insn.decode", "subject": "insn", "lifecycle": "create", "fields": [
                {"name": "packet", "type": "Id", "object": "packet", "assigns": true},
                {"name": "stage", "type": "Enum", "enum": "Stage", "width": 2, "assigns": true}]},
            {"name": "insn.issue", "subject": "insn", "fields": [
                {"name": "stage", "type": "Enum", "enum": "Stage", "width": 2, "assigns": true}]},
            {"name": "insn.squash", "subject": "insn", "lifecycle": "abort", "fields": [
                {"name": "by", "type": "Id", "object": "insn", "optional": true, "role": "aborted_by"}]},
            {"name": "insn.stall", "subject": "insn", "fields": [
                {"name": "by", "type": "Id", "object": "insn", "role": "blocked_by"}]},
            {"name": "packet.fetch", "subject": "packet", "lifecycle": "create", "fields": []}
        ],
        "objects": [
            {"name": "insn", "fields": [
                {"name": "packet", "type": "Id", "object": "packet", "role": "parent"},
                {"name": "stage", "type": "Enum", "enum": "Stage", "width": 2}]},
            {"name": "packet", "fields": []}
        ],
        "enums": [{"name": "Stage", "values": {"Decode": 0, "Execute": 1}}],
        "sites": [
            {"site_id": 0, "event_name": "Tick"},
            {"site_id": 1, "event_name": "insn.decode"},
            {"site_id": 2, "event_name": "insn.issue"},
            {"site_id": 3, "event_name": "insn.squash"},
            {"site_id": 4, "event_name": "insn.stall", "blocks": true},
            {"site_id": 5, "event_name": "packet.fetch"}
        ]
    })
}

/// Loads `manifest`, written to a file of its own for `test`.
fn load(test: &str, manifest: &Value) -> Result<Manifest, String> {
    let dir = std::env::temp_dir().join(format!("eventtrace-manifest-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("design.eventtrace.json");
    std::fs::write(&path, serde_json::to_vec_pretty(manifest).unwrap()).unwrap();
    Manifest::load(&path).map_err(|e| e.0)
}

/// The value at `pointer` in `manifest`, to change.
fn at<'a>(manifest: &'a mut Value, pointer: &str) -> &'a mut Value {
    manifest.pointer_mut(pointer).unwrap_or_else(|| panic!("the manifest has no {pointer}"))
}

/// Sets `key` to `value` in the object at `pointer` in `manifest`, adding the key if it is missing.
fn put(manifest: &mut Value, pointer: &str, key: &str, value: Value) {
    at(manifest, pointer).as_object_mut().unwrap().insert(key.to_string(), value);
}

#[test]
fn a_manifest_keeping_every_rule_loads() {
    let manifest = load("valid", &valid()).unwrap();
    assert_eq!(manifest.events[1].short_name(), "decode");
    assert_eq!(manifest.events[0].short_name(), "Tick");
}

#[test]
fn a_manifest_breaking_a_rule_is_refused() {
    // Each case: its name, how it changes the valid manifest, and the text the reader's error must contain.
    let cases: Vec<(&str, Box<dyn Fn(&mut Value)>, &str)> = vec![
        ("events unsorted", Box::new(|m| at(m, "/events").as_array_mut().unwrap().swap(1, 2)),
            "the events are not sorted by name: insn.issue comes before insn.decode"),
        ("event twice", Box::new(|m| {
            *at(m, "/events/2/name") = json!("insn.decode");
            *at(m, "/sites/2/event_name") = json!("insn.decode");
        }), "two events are named insn.decode"),
        ("objects unsorted", Box::new(|m| at(m, "/objects").as_array_mut().unwrap().swap(0, 1)),
            "the object types are not sorted by name"),
        ("enum twice", Box::new(|m| at(m, "/enums").as_array_mut().unwrap().push(json!({"name": "Stage", "values": {}}))),
            "two enums are named Stage"),
        ("fields unsorted", Box::new(|m| at(m, "/events/1/fields").as_array_mut().unwrap().swap(0, 1)),
            "event insn.decode's fields are not sorted by name"),
        ("object field twice", Box::new(|m| {
            at(m, "/objects/0/fields").as_array_mut().unwrap().push(json!({"name": "stage", "type": "Bool", "width": 1}))
        }), "object type insn has two fields named stage"),
        ("unlisted subject", Box::new(|m| *at(m, "/events/5/subject") = json!("pkt")),
            "event packet.fetch has the subject pkt, which is not a listed object type"),
        ("lifecycle without subject", Box::new(|m| put(m, "/events/0", "lifecycle", json!("create"))),
            "event Tick has a lifecycle but no subject"),
        ("65 optional fields", Box::new(|m| {
            let fields: Vec<Value> = (0..65)
                .map(|i| json!({"name": format!("f{i:02}"), "type": "Bool", "width": 1, "optional": true}))
                .collect();
            *at(m, "/events/0/fields") = Value::Array(fields);
        }), "event Tick has more than 64 optional fields"),
        ("no width", Box::new(|m| { at(m, "/events/0/fields/0").as_object_mut().unwrap().remove("width"); }),
            "event Tick's field count needs a width from 1 to 64 bits"),
        ("width 0", Box::new(|m| *at(m, "/events/0/fields/0/width") = json!(0)), "needs a width from 1 to 64 bits"),
        ("width 65", Box::new(|m| *at(m, "/events/0/fields/0/width") = json!(65)), "needs a width from 1 to 64 bits"),
        ("Id with a width", Box::new(|m| put(m, "/events/4/fields/0", "width", json!(64))),
            "event insn.stall's field by is an Id, which has no width"),
        ("Id of an unlisted type", Box::new(|m| *at(m, "/events/4/fields/0/object") = json!("uop")),
            "is an Id, which names a listed object type and no enum"),
        ("unlisted enum", Box::new(|m| *at(m, "/events/2/fields/0/enum") = json!("Phase")),
            "event insn.issue's field stage is an Enum, which names a listed enum and no object type"),
        ("UInt naming an enum", Box::new(|m| put(m, "/events/0/fields/0", "enum", json!("Stage"))),
            "event Tick's field count names an object type or an enum, which only an Id or an Enum does"),
        ("role on a UInt", Box::new(|m| put(m, "/events/0/fields/0", "role", json!("blocked_by"))),
            "event Tick's field count has a role, which only an Id field has"),
        ("reserved name", Box::new(|m| *at(m, "/events/0/fields/0/name") = json!("subject")),
            "event Tick's field subject has a name every record already has"),
        ("two roles", Box::new(|m| {
            at(m, "/events/4/fields").as_array_mut().unwrap().push(json!(
                {"name": "on", "type": "Id", "object": "insn", "role": "blocked_by"}))
        }), "event insn.stall has more than one field with a role"),
        ("blocked_by without a blocking site", Box::new(|m| *at(m, "/sites/4/blocks") = json!(false)),
            "event insn.stall's field by has the role blocked_by, but no site of the event blocks"),
        ("aborted_by without abort", Box::new(|m| *at(m, "/events/3/lifecycle") = json!("complete")),
            "event insn.squash's field by has the role aborted_by, but the event does not abort"),
        ("parent on an event field", Box::new(|m| put(m, "/events/1/fields/0", "role", json!("parent"))),
            "event insn.decode's field packet has the role parent, which only object fields have"),
        ("blocked_by on an object field", Box::new(|m| *at(m, "/objects/0/fields/0/role") = json!("blocked_by")),
            "object type insn's field packet has a role other than parent"),
        ("two parents", Box::new(|m| {
            at(m, "/objects/0/fields").as_array_mut().unwrap().push(json!(
                {"name": "origin", "type": "Id", "object": "packet", "role": "parent"}))
        }), "object type insn has more than one parent field"),
        ("assigns without a subject", Box::new(|m| put(m, "/events/0/fields/0", "assigns", json!(true))),
            "event Tick's field count assigns, but the event has no subject"),
        ("assigns a field the type lacks", Box::new(|m| {
            at(m, "/events/2/fields").as_array_mut().unwrap().push(json!(
                {"name": "unit", "type": "UInt", "width": 2, "assigns": true}))
        }), "event insn.issue's field unit assigns, but insn has no field unit"),
        ("assigns with another type", Box::new(|m| *at(m, "/events/2/fields/0/width") = json!(3)),
            "event insn.issue's field stage assigns insn's field of that name, but has another type"),
        ("create without the parent", Box::new(|m| { at(m, "/events/1/fields").as_array_mut().unwrap().remove(0); }),
            "event insn.decode creates its subject but does not assign its parent field packet"),
        ("parent assigned after create", Box::new(|m| {
            at(m, "/events/2/fields").as_array_mut().unwrap().insert(0, json!(
                {"name": "packet", "type": "Id", "object": "packet", "assigns": true}))
        }), "event insn.issue assigns the parent field packet, which only create events assign"),
        ("blocking site without a subject", Box::new(|m| put(m, "/sites/0", "blocks", json!(true))),
            "site 0 blocks, but its event Tick has no subject"),
        ("unused enum", Box::new(|m| {
            at(m, "/enums").as_array_mut().unwrap().push(json!({"name": "Unused", "values": {"A": 0}}))
        }), "the enum Unused is used by no field"),
        ("sites out of order", Box::new(|m| {
            *at(m, "/sites/1/site_id") = json!(2);
            *at(m, "/sites/2/site_id") = json!(1);
        }), "the site at position 1 has ID 2; sites are numbered from 0 and listed in ID order"),
        ("a gap in the sites", Box::new(|m| *at(m, "/sites/5/site_id") = json!(6)), "the site at position 5 has ID 6"),
        ("a site of an unlisted event", Box::new(|m| *at(m, "/sites/0/event_name") = json!("Tock")),
            "site 0 emits Tock, which it does not list"),
        ("no object list", Box::new(|m| { m.as_object_mut().unwrap().remove("objects"); }), "missing field `objects`"),
    ];
    for (name, change, expected) in cases {
        let mut manifest = valid();
        change(&mut manifest);
        let test = name.replace(' ', "_");
        match load(&test, &manifest) {
            Ok(_) => panic!("{name}: the reader loaded the manifest"),
            Err(error) => assert!(error.contains(expected), "{name}: expected \"{expected}\" in \"{error}\""),
        }
    }
}
