//! `eventtrace waterfall`: converts a trace into a waterfall file for the illilouette viewer, one row per object, with
//! its stages, label, how it ended, and its events, all already derived, so the viewer applies none of the trace's
//! rules. The file is illilouette's waterfall.proto, of which proto/waterfall.proto is a copy.
//!
//! The view, as `view.rs` describes it, gives each object type to draw, in the order the viewer offers them, with the
//! field whose value is an object's stage, its label, the instruction to disassemble, the event that ends an object
//! normally, and the field naming its parent. Rows are in parent order: objects created before the trace begins
//! first, by type and ID, then the others in the order they were created; each followed by its children, the objects
//! naming it as their parent, in the same order. An object whose parent is not in the file is a root. An object set
//! to a stage at cycle c is in it from cycle c+1, and one destroyed at cycle c leaves after cycle c. An object created
//! at cycle c is drawn in c only in the stage the view gives its create event, which the stage it enters continues
//! when the two are the same. An object's blocked cycles are those that any of its waits holds, whatever its stage;
//! each run of them within a stage segment starts a display segment of that stage, whose `held` counts the run. A
//! row's fields are the object's const fields, as its create event set them, or, with a manifest that does not list
//! the object's fields, every field its create event set; the stage is left out either way.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

use eventtrace_reader::manifest::{FieldSchema, FieldType, Lifecycle, Property, Role};
use eventtrace_reader::objects::Key;
use eventtrace_reader::text;
use eventtrace_reader::{Error, Event, Events, Manifest, Record, Result, Value, Waits};
use indexmap::IndexMap;
use prost::Message;

use crate::disasm::Disassembler;
use crate::{bundle, output};
use crate::view::{self, View};

/// illilouette's messages, generated from proto/waterfall.proto.
mod pb {
    include!(concat!(env!("OUT_DIR"), "/illilouette.rs"));
}

use pb::event::Effect;

/// What a field naming another object means to the viewer: the role the manifest gives an event's `by` field, or, for
/// the object's parent field in its create event, its parent.
fn role_of(field: &FieldSchema, is_parent: bool) -> pb::Role {
    match field.role {
        Some(Role::AbortedBy) => pb::Role::AbortedBy,
        Some(Role::BlockedBy) => pb::Role::BlockedBy,
        _ if is_parent => pb::Role::Parent,
        _ => pb::Role::None,
    }
}

const FORMAT_VERSION: u32 = 1;

/// The file's text table: each text once, index 0 the empty text.
struct Texts {
    index: IndexMap<String, u32>,
}

impl Texts {
    /// The index of `text` in the table, adding it if new.
    fn get(&mut self, text: &str) -> u32 {
        if let Some(&i) = self.index.get(text) {
            return i;
        }
        let i = self.index.len() as u32;
        self.index.insert(text.to_string(), i);
        i
    }
}

/// The arguments of `eventtrace waterfall`: the view, the trace in a bundle or with its manifest, and the file to
/// write.
#[derive(clap::Args)]
pub struct Args {
    /// The design's view, a JSON file described in docs/reader.md
    view: PathBuf,
    /// A bundle, the folder of one run holding its design's manifest and its trace, or the manifest, then the trace,
    /// a file or a named pipe; then the waterfall file to write
    #[arg(required = true, num_args = 2..=3, value_name = "PATHS")]
    inputs: Vec<PathBuf>,
}

/// Converts the trace by the view, writing the waterfall file to the last of `args.inputs`.
pub fn run(args: Args) -> Result<()> {
    let (output, inputs) = args.inputs.split_last().expect("clap requires two or three paths");
    let (manifest, trace) = bundle::inputs(inputs)?;
    let manifest = Manifest::load(&manifest)?;
    let views = view::load(&args.view, &manifest)?;
    let events = Events::open(&manifest, &trace)?;
    let out = output::create(output)?;
    // The viewer titles the file with the trace's name.
    let title = trace.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    convert(&views, &manifest, events, title, out)
}

/// What a view draws of its object type.
struct Drawn<'a> {
    view: &'a View,
    /// Its index in the file's types.
    index: u32,
    stage_of: HashMap<Value, u32>,
    /// The object's const fields, if the manifest gives its type's fields properties, as an RTL manifest does; a row
    /// shows those of its create event's fields, or all of them but the track when this is `None`.
    consts: Option<Vec<&'a str>>,
    /// By create event's short name, the stage its object is in during that event's cycle.
    created_in: HashMap<&'a str, u32>,
    dasm: Option<Disassembler>,
}

/// What a row needs besides its message: whether its create event is in the trace, the order of that event among the
/// file's, its parent, and its fields so far, each with the schema of the event that set it, for its label.
#[derive(Default)]
struct Origin<'a> {
    created: Option<usize>,
    parent: Option<Key<'a>>,
    known: HashMap<&'a str, (&'a FieldSchema, Value)>,
}

/// Converts `events` into one waterfall message titled `title`, written to `out`: the manifest's sites, a type per
/// view, and a row per object drawn, in parent order, with its stages, events, fields, and label.
fn convert<W: Write>(
    views: &[View],
    manifest: &Manifest,
    records: impl Iterator<Item = Result<Record>>,
    title: String,
    mut out: W,
) -> Result<()> {
    // The whole file is one message, so the drawn objects' events and waits are read first.
    let (mut first, mut last) = (None, None);
    let mut mine: Vec<Event> = Vec::new();
    let mut waits = Waits::new(manifest);
    let mut ended = Vec::new();
    for record in records {
        let record = record?;
        first.get_or_insert(record.cycle());
        last = Some(record.cycle());
        ended.extend(waits.record(&record));
        if let Record::Event(event) = record
            && Key::subject(manifest, &event).is_some_and(|key| views.iter().any(|v| v.object == key.object_type))
        {
            mine.push(event);
        }
    }
    ended.extend(waits.finish());
    // Each drawn object's blocked cycles, as runs [from, to) in increasing order: the union of its waits.
    let mut blocked: HashMap<Key, Vec<(u64, u64)>> = HashMap::new();
    for wait in &ended {
        let Some(key) = Key::subject(manifest, &wait.begin) else { continue };
        if views.iter().any(|v| v.object == key.object_type) && wait.from < wait.to {
            blocked.entry(key).or_default().push((wait.from, wait.to));
        }
    }
    for runs in blocked.values_mut() {
        runs.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(runs.len());
        for &(from, to) in runs.iter() {
            match merged.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => merged.push((from, to)),
            }
        }
        *runs = merged;
    }

    let mut texts = Texts { index: IndexMap::from([(String::new(), 0)]) };
    let mut file = pb::Waterfall { version: FORMAT_VERSION, title, ..Default::default() };
    for site in &manifest.sites {
        let event = texts.get(&site.event_name);
        let instance = texts.get(site.instance.as_deref().unwrap_or_default());
        let source = texts.get(site.source.as_deref().unwrap_or_default());
        file.sites.push(pb::Site { event, instance, source, blocks: site.blocks });
    }
    let mut drawn: IndexMap<&str, Drawn> = IndexMap::new();
    for (index, view) in views.iter().enumerate() {
        let object = view.object.as_str();
        let track = view.tracks.as_str();
        let track_type = manifest
            .events
            .iter()
            .filter(|e| e.subject.as_deref() == Some(object))
            .find_map(|e| e.fields.iter().find(|f| f.name == track))
            .ok_or_else(|| Error(format!("no event of {object} sets a field named {track}")))?;
        // Stages: an enum's variants in their order; otherwise the values seen, in numeric order.
        let stage_values: Vec<Value> = match (track_type.ty, &track_type.enum_name) {
            (FieldType::Enum, Some(enum_name)) => manifest
                .enums
                .iter()
                .find(|e| &e.name == enum_name)
                .map(|e| e.values.values().map(|&v| Value::Unsigned(v)).collect())
                .unwrap_or_default(),
            _ => {
                let of_object = mine.iter().filter(|e| Key::subject(manifest, e).unwrap().object_type == object);
                let mut values: Vec<Value> = of_object.filter_map(|e| e.get(manifest, track)).collect();
                values.sort_by_key(|v| match *v {
                    Value::Unsigned(v) => i128::from(v),
                    Value::Signed(v) => i128::from(v),
                });
                values.dedup();
                values
            }
        };
        let stage_of: HashMap<Value, u32> = stage_values.iter().enumerate().map(|(i, &v)| (v, i as u32)).collect();
        let created_in = view
            .created_in
            .keys()
            .filter_map(|event| Some((event.as_str(), stage_of[&Value::Unsigned(view.created_in(manifest, event)?)])))
            .collect();
        let name = texts.get(object);
        let stages = stage_values.iter().map(|&v| texts.get(&text::value(manifest, track_type, v).to_string())).collect();
        file.types.push(pb::Type { name, stages });
        if view.focus {
            file.focus = index as u32;
        }
        let dasm = view.disassemble.as_ref().map(Disassembler::new).transpose()?;
        let consts = manifest.object(object).filter(|o| o.fields.iter().any(|f| f.property.is_some())).map(|o| {
            let consts = o.fields.iter().filter(|f| f.property == Some(Property::Const));
            consts.map(|f| f.name.as_str()).collect()
        });
        drawn.insert(object, Drawn { view, index: index as u32, stage_of, consts, created_in, dasm });
    }
    // Each field is written as its own event declares it: two events of one type may each have a field of one name,
    // such as `trap`'s UInt `cause` and `mark_replay`'s enum `cause`.
    let text_of = |field: &FieldSchema, value: Value| text::value(manifest, field, value).to_string();

    let mut rows: IndexMap<Key, pb::Row> = IndexMap::new();
    let mut origins: HashMap<Key, Origin> = HashMap::new();
    let mut refs = Vec::new(); // (object, event, field, object named), resolved once every row exists
    for (order, e) in mine.iter().enumerate() {
        let key = Key::subject(manifest, e).unwrap();
        let d = &drawn[key.object_type];
        let track = d.view.tracks.as_str();
        let schema = &manifest.events[e.event];
        let row = rows.entry(key).or_insert_with(|| pb::Row { r#type: d.index, id: key.id, ..Default::default() });
        let origin = origins.entry(key).or_default();
        let lifecycle = schema.lifecycle;
        let mut event = pb::Event { cycle: e.cycle, site: e.site_id, ..Default::default() };
        if lifecycle == Some(Lifecycle::Create) {
            if let Some(&stage) = d.created_in.get(schema.short_name()) {
                row.segments.push(pb::Segment { from: e.cycle, stage, ..Default::default() });
            }
        }
        if lifecycle.is_some_and(Lifecycle::ends) {
            event.effect = Some(Effect::Ends(true));
            row.end = Some(e.cycle + 1);
            row.ended_by = texts.get(schema.short_name());
            row.normal_end = lifecycle == Some(Lifecycle::Complete);
        } else if let Some(value) = e.get(manifest, track) {
            let stage = *d
                .stage_of
                .get(&value)
                .ok_or_else(|| Error(format!("{track} {value} at cycle {} is not one of the stages", e.cycle)))?;
            event.effect = Some(Effect::Enters(stage));
            // A create cycle's segment in the same stage continues into the next cycle.
            if row.segments.last().is_none_or(|s| s.from != e.cycle || s.stage != stage) {
                if let Some(last) = row.segments.last_mut().filter(|s| s.from == e.cycle + 1) {
                    last.stage = stage;
                } else {
                    row.segments.push(pb::Segment { from: e.cycle + 1, stage, ..Default::default() });
                }
            }
        } else {
            event.effect = Some(Effect::Observes(true));
        }
        let fields: Vec<(&FieldSchema, Value)> = e.present_fields(manifest).collect();
        let parent_field = manifest.object(&d.view.object).and_then(|o| o.parent()).map(|f| f.name.as_str());
        for &(field, value) in &fields {
            if field.name == track && !lifecycle.is_some_and(Lifecycle::ends) {
                continue;
            }
            let name_text = texts.get(&field.name);
            let value_text = texts.get(&text_of(field, value));
            let role = role_of(field, lifecycle == Some(Lifecycle::Create) && parent_field == Some(field.name.as_str()));
            event.fields.push(pb::Field { name: name_text, text: value_text, row: None, role: role as i32 });
            if let (FieldType::Id, Some(object_type), Some(id)) = (field.ty, &field.object, value.unsigned()) {
                refs.push((key, row.events.len(), event.fields.len() - 1, Key { object_type, id }));
            }
        }
        origin.known.extend(fields.iter().map(|&(field, value)| (field.name.as_str(), (field, value))));
        if lifecycle == Some(Lifecycle::Create) {
            origin.created = Some(order);
            if let Some(parent) = parent_field {
                origin.parent = fields.iter().find(|(f, _)| f.name == parent).and_then(|&(field, value)| {
                    Some(Key { object_type: field.object.as_deref()?, id: value.unsigned()? })
                });
            }
            // Whether the row shows a field of the create event: not the stage, and a const field if the manifest
            // gives the type's fields properties.
            let shown = |name: &str| name != track && d.consts.as_ref().is_none_or(|consts| consts.contains(&name));
            for &(field, value) in fields.iter().filter(|(f, _)| shown(&f.name)) {
                let name_text = texts.get(&field.name);
                let value_text = texts.get(&text_of(field, value));
                row.fields.push(pb::Field { name: name_text, text: value_text, ..Default::default() });
            }
        }
        row.events.push(event);
    }

    // Parent order: the roots, objects created before the trace by type and ID, then the others as created, each
    // followed by its children in the order they were created.
    let mut before: Vec<Key> = rows.keys().copied().filter(|k| origins[k].created.is_none()).collect();
    before.sort_by_key(|k| (drawn[k.object_type].index, k.id));
    let mut created: Vec<Key> = rows.keys().copied().filter(|k| origins[k].created.is_some()).collect();
    created.sort_by_key(|k| origins[k].created);
    let mut children: HashMap<Key, Vec<Key>> = HashMap::new();
    let mut roots = before;
    for key in created {
        match origins[&key].parent.filter(|p| rows.contains_key(p)) {
            Some(parent) => children.entry(parent).or_default().push(key),
            None => roots.push(key),
        }
    }
    let mut order: Vec<Key> = Vec::with_capacity(rows.len());
    let mut pending: Vec<Key> = roots.into_iter().rev().collect();
    while let Some(key) = pending.pop() {
        order.push(key);
        pending.extend(children.get(&key).into_iter().flatten().rev());
    }
    let index: HashMap<Key, u64> = order.iter().enumerate().map(|(i, &key)| (key, i as u64)).collect();
    for (key, event, field, other) in refs {
        if let Some(&row) = index.get(&other) {
            rows[&key].events[event].fields[field].row = Some(row);
        }
    }
    for (key, row) in rows.iter_mut() {
        let d = drawn.get_mut(key.object_type).unwrap();
        let origin = &origins[key];
        row.parent = origin.parent.and_then(|parent| index.get(&parent).copied());
        let fields = &origin.known;
        for name in d.view.label.fields() {
            row.label.push(fields.get(name).map_or(0, |&(field, value)| texts.get(&text_of(field, value))));
        }
        if let (Some(dis), Some(dasm)) = (&d.view.disassemble, d.dasm.as_mut()) {
            let bits = fields.get(dis.bits.as_str()).and_then(|(_, v)| v.unsigned());
            let pc = fields.get(dis.pc.as_str()).and_then(|(_, v)| v.unsigned());
            row.label.push(match (bits, pc) {
                (Some(bits), Some(pc)) => texts.get(dasm.text(bits, pc)?),
                _ => 0,
            });
        }
        // Reassigning the same stage does not begin another residence.
        let mut segments: Vec<pb::Segment> = Vec::new();
        for segment in row.segments.drain(..) {
            if row.end.is_some_and(|end| segment.from >= end) { continue; }
            if segments.last().is_none_or(|previous| previous.stage != segment.stage) {
                segments.push(segment);
            }
        }
        // Each run of blocked cycles within a stage segment starts a display segment of the same stage, whose held
        // prefix is the run; the cycles after it, up to the next run or stage, are not held.
        let runs = blocked.get(key).map(Vec::as_slice).unwrap_or_default();
        let mut displayed = Vec::new();
        for (i, segment) in segments.iter().enumerate() {
            let to = segments.get(i + 1).map(|s| s.from).or(row.end).unwrap_or(last.unwrap_or(0) + 1);
            let within = runs.iter().filter_map(|&(from, until)| {
                let (from, until) = (from.max(segment.from), until.min(to));
                (from < until).then_some((from, until))
            });
            let mut first = true;
            for (from, until) in within {
                if first && from > segment.from {
                    displayed.push(*segment);
                }
                displayed.push(pb::Segment { from, stage: segment.stage, held: until - from });
                first = false;
            }
            if first {
                displayed.push(*segment);
            }
        }
        row.segments = displayed;
    }

    file.rows = order.iter().map(|key| rows.swap_remove(key).unwrap()).collect();
    file.first_cycle = first.unwrap_or(0);
    file.last_cycle = last.unwrap_or(0);
    file.strings = texts.index.into_keys().collect();
    out.write_all(&file.encode_to_vec()).and_then(|()| out.flush()).map_err(output::error)
}
