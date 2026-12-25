//! `eventtrace waterfall`: converts a trace into the waterfall file that docs/reader.md#waterfall describes, with
//! everything already derived, so that the viewer applies none of the trace's rules. An object whose parent is not in
//! the file, such as one created before a recording window, is a root.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

use eventtrace_reader::manifest::{FieldSchema, FieldType, Lifecycle, Role};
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
    let views = view::load(&args.view, &manifest)?.views;
    if views.is_empty() {
        return Err(Error(format!("{} has no view of an object type, which the waterfall draws", args.view.display())));
    }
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
    /// Each stage's index in its type's stages, by the tracks field's value; `None` is `no stage`, present only if some
    /// object is drawn without one.
    stage_of: HashMap<Option<Value>, u32>,
    dasm: Option<Disassembler>,
}

/// What a row needs besides its message: its parent, and its fields so far, each with the schema of the event that set
/// it, for its label.
#[derive(Default)]
struct Origin<'a> {
    parent: Option<Key<'a>>,
    known: HashMap<&'a str, (&'a FieldSchema, Value)>,
}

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
        let mut stage_values: Vec<Option<Value>> = Vec::new();
        let stageless = |e: &Event| {
            let schema = &manifest.events[e.event];
            let assigned = view.tracks.as_deref().and_then(|t| schema.assignment(t)).and_then(|f| e.get(manifest, &f.name));
            schema.subject.as_deref() == Some(object)
                && schema.lifecycle == Some(Lifecycle::Create)
                && view.start(schema.short_name()).is_none()
                && assigned.is_none()
        };
        if mine.iter().any(stageless) {
            stage_values.push(None);
        }
        let track_field = view.tracks.as_deref().and_then(|tracks| view::tracks_field(manifest, object, tracks));
        if let (Some(tracks), Some(field)) = (view.tracks.as_deref(), track_field) {
            let variants: Vec<Value> = match (field.ty, &field.enum_name) {
                (FieldType::Enum, Some(enum_name)) => manifest
                    .enums
                    .iter()
                    .find(|e| &e.name == enum_name)
                    .map(|e| e.values.values().map(|&v| Value::Unsigned(v)).collect())
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            let of_object = mine.iter().filter(|e| Key::subject(manifest, e).unwrap().object_type == object);
            let assigned = of_object.filter(|e| manifest.events[e.event].assignment(tracks).is_some());
            let seen = assigned.filter_map(|e| e.get(manifest, tracks)).chain(view.created_in.values().copied());
            let mut others: Vec<Value> = seen.filter(|v| !variants.contains(v)).collect();
            others.sort_by_key(|v| match *v {
                Value::Unsigned(v) => i128::from(v),
                Value::Signed(v) => i128::from(v),
            });
            others.dedup();
            stage_values.extend(variants.into_iter().chain(others).map(Some));
        }
        let stage_of: HashMap<Option<Value>, u32> =
            stage_values.iter().enumerate().map(|(i, &v)| (v, i as u32)).collect();
        let name = texts.get(object);
        let stages = stage_values
            .iter()
            .map(|&v| match (v, track_field) {
                (Some(v), Some(field)) => texts.get(&text::value(manifest, field, v).to_string()),
                _ => texts.get(view::NO_STAGE),
            })
            .collect();
        file.types.push(pb::Type { name, stages });
        if view.focus {
            file.focus = index as u32;
        }
        let dasm = view.disassemble.as_ref().map(Disassembler::new).transpose()?;
        drawn.insert(object, Drawn { view, index: index as u32, stage_of, dasm });
    }
    // Each field is written as its own event declares it: two events of one type may each have a field of one name,
    // such as `trap`'s UInt `cause` and `mark_replay`'s enum `cause`.
    let text_of = |field: &FieldSchema, value: Value| text::value(manifest, field, value).to_string();

    let mut rows: IndexMap<Key, pb::Row> = IndexMap::new();
    let mut origins: HashMap<Key, Origin> = HashMap::new();
    let mut refs = Vec::new(); // (object, event, field, object named), resolved once every row exists
    // An object's first event is its create, so the rows are in the order the objects were created.
    for e in &mine {
        let key = Key::subject(manifest, e).unwrap();
        let d = &drawn[key.object_type];
        let track = d.view.tracks.as_deref();
        // Whether `field` is the one that assigns the object's stage.
        let is_track = |field: &FieldSchema| field.assigns && Some(field.name.as_str()) == track;
        let schema = &manifest.events[e.event];
        let row = rows.entry(key).or_insert_with(|| pb::Row { r#type: d.index, id: key.id, ..Default::default() });
        let origin = origins.entry(key).or_default();
        let lifecycle = schema.lifecycle;
        let mut event = pb::Event { cycle: e.cycle, site: e.site_id, ..Default::default() };
        let assigned = track.and_then(|track| schema.assignment(track)).and_then(|f| e.get(manifest, &f.name));
        if lifecycle == Some(Lifecycle::Create) {
            // The create cycle is drawn only in a stage the view gives; else the object is drawn from the next cycle.
            let start = d.view.start(schema.short_name());
            if start.is_some() {
                row.segments.push(pb::Segment { from: e.cycle, stage: d.stage_of[&start], ..Default::default() });
            } else if assigned.is_none() {
                row.segments.push(pb::Segment { from: e.cycle + 1, stage: d.stage_of[&None], ..Default::default() });
            }
        }
        if lifecycle.is_some_and(Lifecycle::ends) {
            event.effect = Some(Effect::Ends(true));
            row.end = Some(e.cycle + 1);
            row.ended_by = texts.get(schema.short_name());
            row.normal_end = lifecycle == Some(Lifecycle::Complete);
        } else if let Some(value) = assigned {
            // Every value the trace assigns is a stage, those of no variant included.
            let stage = d.stage_of[&Some(value)];
            event.effect = Some(Effect::Enters(stage));
            if let Some(last) = row.segments.last_mut().filter(|s| s.from == e.cycle + 1) {
                last.stage = stage;
            } else {
                row.segments.push(pb::Segment { from: e.cycle + 1, stage, ..Default::default() });
            }
        } else {
            event.effect = Some(Effect::Observes(true));
        }
        let fields: Vec<(&FieldSchema, Value)> = e.present_fields(manifest).collect();
        let parent_field = manifest.object(&d.view.object).and_then(|o| o.parent()).map(|f| f.name.as_str());
        for &(field, value) in &fields {
            if is_track(field) && !lifecycle.is_some_and(Lifecycle::ends) {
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
            if let Some(parent) = parent_field {
                origin.parent = fields.iter().find(|(f, _)| f.name == parent).and_then(|&(field, value)| {
                    Some(Key { object_type: field.object.as_deref()?, id: value.unsigned()? })
                });
            }
            // The row shows the object's fields as its create event assigned them, but its stage.
            for &(field, value) in fields.iter().filter(|(f, _)| f.assigns && !is_track(f)) {
                let name_text = texts.get(&field.name);
                let value_text = texts.get(&text_of(field, value));
                row.fields.push(pb::Field { name: name_text, text: value_text, ..Default::default() });
            }
        }
        row.events.push(event);
    }

    // Parent order: the roots as created, each followed by its children in the order they were created.
    let mut children: HashMap<Key, Vec<Key>> = HashMap::new();
    let mut roots = Vec::new();
    for &key in rows.keys() {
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
        // Each run of blocked cycles within a stage starts a display segment of that stage.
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
