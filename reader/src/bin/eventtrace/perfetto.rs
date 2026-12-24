//! `eventtrace perfetto`: converts a trace into a Perfetto trace of resources, one track per value of an object field,
//! with a slice for each object while it holds that value. Open the output at https://ui.perfetto.dev.
//!
//! The view, as `view.rs` describes it, gives each object type to draw, the field whose values are its tracks, and
//! how to label its slices; each type's tracks form one group, in the view's order. Every field an object's create
//! event sets, but the track, becomes an argument of its slices. An object's events that neither create it nor assign
//! the track field, less those the view hides, are marked at their cycle on the subject's track, and so is a shown
//! event that sets the stage the object is already in. An Id field naming an object of a type drawn, in any event the
//! view does not hide, draws an arrow from a mark on that object's track, such as "stall of instruction#13" on its
//! blocker's, to the event's mark, or, for an event not marked, to the slice it or its wait begins.
//!
//! An object set to a value at cycle c holds it from cycle c+1, and leaves it at the cycle after the event that moves
//! or destroys it. An object created at cycle c starts in c, in the value the view gives its create event, else in
//! `created`, whose track comes first, until its first stage change takes effect; the value it enters continues the
//! slice when the two are the same, and the create event's arrows end at that slice. Time is one nanosecond per cycle,
//! so Perfetto's time axis reads in cycles. Objects that hold one value at the same time get lanes: a track gains a
//! sibling while they overlap.
//!
//! A wait is a slice nested in its object's slice, named after the event that began it, even a hidden one, with its
//! fields as arguments, from the wait's first cycle to its end. Slices on a track nest, so a wait is cut where its object's slice
//! changes, and where a wait that began before it ends; each piece continues it, and only the first ends its arrows.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;

use eventtrace_reader::manifest::{EventSchema, FieldSchema, FieldType, Lifecycle};
use eventtrace_reader::objects::{Cycles, Key, Objects};
use eventtrace_reader::text;
use eventtrace_reader::{Error, Event, Events, Manifest, Record, Result, Value};
use indexmap::IndexMap;
use prost::Message;

use crate::disasm::Disassembler;
use crate::{bundle, output};
use crate::view::{self, CREATED, Counter, View};

/// Perfetto's messages, generated from proto/perfetto.proto.
mod pb {
    include!(concat!(env!("OUT_DIR"), "/perfetto.protos.rs"));
}

use pb::track_event::Type;

const SEQUENCE: u32 = 1;

/// Writes Perfetto TracePackets: each track's descriptor before its first event, and slices and marks in time order.
struct Writer<W: Write> {
    out: W,
    next_uuid: u64,
}

impl<W: Write> Writer<W> {
    /// Writes `packet` on the trace's one packet sequence.
    fn packet(&mut self, mut packet: pb::TracePacket) -> Result<()> {
        packet.trusted_packet_sequence_id = Some(SEQUENCE);
        // A Perfetto trace is one Trace message, whose packets are a repeated field, so Trace messages of one packet
        // each concatenate into the trace.
        self.out.write_all(&pb::Trace { packet: vec![packet] }.encode_to_vec()).map_err(output::error)
    }

    /// Declares a track named `name`, under `parent` if given and ranked among its siblings by `rank`, and returns its
    /// UUID. With `explicit_children`, the track orders its children by their ranks.
    fn track(&mut self, name: String, parent: Option<u64>, rank: Option<i32>, explicit_children: bool) -> Result<u64> {
        let uuid = self.next_uuid;
        self.next_uuid += 1;
        let descriptor = pb::TrackDescriptor {
            uuid: Some(uuid),
            name: Some(name),
            parent_uuid: parent,
            child_ordering: explicit_children.then_some(pb::track_descriptor::ChildTracksOrdering::Explicit as i32),
            sibling_order_rank: rank,
            ..Default::default()
        };
        self.packet(pb::TracePacket { track_descriptor: Some(descriptor), ..Default::default() })?;
        Ok(uuid)
    }

    /// Declares a counter track named `name` under `parent`, and returns its UUID.
    fn counter_track(&mut self, name: String, parent: u64) -> Result<u64> {
        let uuid = self.next_uuid;
        self.next_uuid += 1;
        let descriptor = pb::TrackDescriptor {
            uuid: Some(uuid), name: Some(name), parent_uuid: Some(parent),
            counter: Some(pb::CounterDescriptor {}), ..Default::default()
        };
        self.packet(pb::TracePacket { track_descriptor: Some(descriptor), ..Default::default() })?;
        Ok(uuid)
    }

    /// Sets the counter track `track` to `value` at `cycle`; an unsigned value above i64's range goes as a double.
    fn counter(&mut self, cycle: u64, track: u64, value: Value) -> Result<()> {
        let mut event = pb::TrackEvent {
            r#type: Some(Type::Counter as i32), track_uuid: Some(track), ..Default::default()
        };
        match value {
            Value::Signed(v) => event.counter_value = Some(v),
            Value::Unsigned(v) if v <= i64::MAX as u64 => event.counter_value = Some(v as i64),
            Value::Unsigned(v) => event.double_counter_value = Some(v as f64),
        }
        self.packet(pb::TracePacket { timestamp: Some(cycle), track_event: Some(event), ..Default::default() })
    }

    /// Writes a track event of `kind` at `cycle` on `track`, with `args` as its annotations, beginning the arrows
    /// `flows` and ending the arrows `terminating`.
    #[allow(clippy::too_many_arguments)]
    fn event(
        &mut self,
        cycle: u64,
        kind: Type,
        track: u64,
        name: Option<String>,
        args: Vec<(String, String)>,
        flows: Vec<u64>,
        terminating: Vec<u64>,
    ) -> Result<()> {
        let event = pb::TrackEvent {
            debug_annotations: args
                .into_iter()
                .map(|(name, value)| pb::DebugAnnotation { name: Some(name), string_value: Some(value) })
                .collect(),
            r#type: Some(kind as i32),
            track_uuid: Some(track),
            name,
            flow_ids: flows,
            terminating_flow_ids: terminating,
            ..Default::default()
        };
        self.packet(pb::TracePacket { timestamp: Some(cycle), track_event: Some(event), ..Default::default() })
    }
}

/// The tracks of one field's values, each with as many lanes as objects that hold the value at once.
struct Resources {
    parent: u64,
    ranks: HashMap<Value, usize>,
    lanes: HashMap<Option<Value>, Vec<bool>>,
    uuids: HashMap<(Option<Value>, usize), u64>,
}

impl Resources {
    /// A free lane of `stage`'s track, adding one if every lane is taken: the lane and its track. A stage is a value
    /// of the tracks field, or `None` for the default start stage, `created`, whose track comes first; an enum's
    /// variants follow in their order, then other values as they appear.
    fn take<W: Write>(&mut self, writer: &mut Writer<W>, stage: Option<Value>, title: &str) -> Result<(usize, u64)> {
        let lanes = self.lanes.entry(stage).or_default();
        let lane = lanes.iter().position(|taken| !taken).unwrap_or(lanes.len());
        if lane == lanes.len() {
            lanes.push(false);
            let name = if lane == 0 { title.to_string() } else { format!("{title} {}", lane + 1) };
            let position = stage.map_or(0, |v| 1 + self.ranks.get(&v).copied().unwrap_or(self.ranks.len()));
            let uuid = writer.track(name, Some(self.parent), Some((position * 1024 + lane) as i32), false)?;
            self.uuids.insert((stage, lane), uuid);
        }
        self.lanes.get_mut(&stage).unwrap()[lane] = true;
        Ok((lane, self.uuids[&(stage, lane)]))
    }

    /// Frees `lane` of `stage`'s track for another object.
    fn release(&mut self, stage: Option<Value>, lane: usize) {
        self.lanes.get_mut(&stage).unwrap()[lane] = false;
    }
}

/// An object while it is in a stage: a value of the track field, or `None` for `created`.
struct Slice {
    stage: Option<Value>,
    lane: usize,
    track: u64,
}

/// An event's present fields, as (name, text).
fn fields(manifest: &Manifest, event: &Event) -> Vec<(String, String)> {
    event.present_fields(manifest).map(|(f, v)| (f.name.clone(), text::value(manifest, f, v).to_string())).collect()
}

/// The arguments of `eventtrace perfetto`: the view, the trace in a bundle or with its manifest, and the file to
/// write.
#[derive(clap::Args)]
pub struct Args {
    /// The design's view, a JSON file described in docs/reader.md
    view: PathBuf,
    /// A bundle, the folder of one run holding its design's manifest and its trace, or the manifest, then the trace,
    /// a file or a named pipe; then the Perfetto trace to write
    #[arg(required = true, num_args = 2..=3, value_name = "PATHS")]
    inputs: Vec<PathBuf>,
}

/// Converts the trace by the view, writing the Perfetto trace to the last of `args.inputs`.
pub fn run(args: Args) -> Result<()> {
    let (output, inputs) = args.inputs.split_last().expect("clap requires two or three paths");
    let (manifest, trace) = bundle::inputs(inputs)?;
    let manifest = Manifest::load(&manifest)?;
    let file = view::load(&args.view, &manifest)?;
    let events = Events::open(&manifest, &trace)?;
    convert(&file.views, &file.counters, &manifest, events, output::create(output)?)
}

/// What a view draws of its object type.
struct Drawn<'a> {
    view: &'a View,
    /// The field whose values are the type's stages, if the view names one.
    track_field: Option<&'a FieldSchema>,
    resources: Resources,
    dasm: Option<Disassembler>,
}

/// Begins `key`'s slice in `stage` at cycle `at`, labelled from its create event, ending the arrows `flows`.
#[allow(clippy::too_many_arguments)]
fn begin<'a, W: Write>(
    writer: &mut Writer<W>,
    manifest: &'a Manifest,
    d: &mut Drawn<'a>,
    objects: &Objects<'a>,
    slices: &mut IndexMap<Key<'a>, Slice>,
    key: Key<'a>,
    stage: Option<Value>,
    at: u64,
    flows: Vec<u64>,
) -> Result<()> {
    let (object, id) = (key.object_type, key.id);
    let title = match (stage, d.track_field) {
        (Some(value), Some(field)) => text::value(manifest, field, value).to_string(),
        _ => CREATED.to_string(),
    };
    let (lane, track) = d.resources.take(writer, stage, &title)?;
    slices.insert(key, Slice { stage, lane, track });
    // The fields its create event set, but the track, and the instruction they hold. The object is live, created in
    // the trace, since the reader refuses an event on any other.
    let create = objects.create_event(&key).expect("a slice begins for a live object");
    let tracks = d.view.tracks.as_deref();
    let mut created: Vec<(String, String)> =
        fields(manifest, create).into_iter().filter(|(name, _)| Some(name.as_str()) != tracks).collect();
    if let (Some(dis), Some(dasm)) = (&d.view.disassemble, d.dasm.as_mut()) {
        let bits = create.get(manifest, &dis.bits).and_then(Value::unsigned);
        let pc = create.get(manifest, &dis.pc).and_then(Value::unsigned);
        if let (Some(bits), Some(pc)) = (bits, pc) {
            created.push(("asm".to_string(), dasm.text(bits, pc)?.to_string()));
        }
    }
    // The text of a field the create event set, or of the instruction as "asm", by name.
    let known = |name: &str| created.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
    let named: Vec<String> = d.view.label.fields().iter().filter_map(|&name| known(name)).collect();
    let mut label = if named.is_empty() { format!("{object}#{id}") } else { named.join(" ") };
    if let Some(asm) = known("asm") {
        label = format!("{label}  {asm}");
    }
    let mut args = vec![("object".to_string(), format!("{object}#{id}"))];
    args.extend(created);
    writer.event(at, Type::SliceBegin, track, Some(label), args, vec![], flows)
}

/// A wait of a drawn object: its event's short name and fields, and the arrows its first slice ends.
struct WaitSlice {
    begin: u64,
    name: String,
    args: Vec<(String, String)>,
    flows: Vec<u64>,
}

/// Begins a slice for each of `waits` at `at` on `track`, nested in its object's slice in the order the waits began.
/// A wait's first slice ends its arrows.
fn draw<W: Write>(writer: &mut Writer<W>, track: u64, at: u64, waits: &mut [WaitSlice]) -> Result<()> {
    for w in waits {
        let flows = std::mem::take(&mut w.flows);
        writer.event(at, Type::SliceBegin, track, Some(w.name.clone()), w.args.clone(), vec![], flows)?;
    }
    Ok(())
}

/// Ends, at `at` on `track`, the slices of the last `count` waits drawn there.
fn undraw<W: Write>(writer: &mut Writer<W>, track: u64, at: u64, count: usize) -> Result<()> {
    for _ in 0..count {
        writer.event(at, Type::SliceEnd, track, None, vec![], vec![], vec![])?;
    }
    Ok(())
}

/// An object's stage changes, which take effect at the cycle `at` after the events that made them: the objects whose
/// slice ends, with the event that ended the object, if one did, and the objects that begin a slice, with its value and
/// the arrows it ends.
struct Changes<'a> {
    at: u64,
    ends: IndexMap<Key<'a>, Option<&'a str>>,
    begins: IndexMap<Key<'a>, (Value, Vec<u64>)>,
}

/// Converts `records` into a Perfetto trace on `out`, as the module describes, with a track under Counters for each
/// counter's scope and keys.
fn convert<W: Write>(
    views: &[View],
    counters: &[Counter],
    manifest: &Manifest,
    records: impl Iterator<Item = Result<Record>>,
    out: W,
) -> Result<()> {
    let mut writer = Writer { out, next_uuid: 1 };
    let mut drawn: IndexMap<&str, Drawn> = IndexMap::new();
    // The events marked as instants, and the Id fields of each event that draw arrows, with the type each names.
    let mut marked: HashSet<usize> = HashSet::new();
    let mut arrows: HashMap<usize, Vec<(&str, &str)>> = HashMap::new();
    for view in views {
        let object = view.object.as_str();
        // Whether an event's subject is the view's object type.
        let of_object = |e: &&EventSchema| e.subject.as_deref() == Some(object);
        let tracks = view.tracks.as_deref();
        let track_field = tracks.and_then(|tracks| view::tracks_field(manifest, object, tracks));
        for hidden in &view.hide {
            if !manifest.events.iter().filter(of_object).any(|e| e.short_name() == hidden) {
                return Err(Error(format!("the view hides {hidden}, which is not an event of {object}")));
            }
        }
        // The object's events that the view does not hide.
        let shown = manifest
            .events
            .iter()
            .enumerate()
            .filter(|(_, e)| of_object(e))
            .filter(|(_, e)| !view.hide.iter().any(|h| h == e.short_name()));
        for (i, e) in shown {
            if e.lifecycle != Some(Lifecycle::Create) && tracks.and_then(|tracks| e.assignment(tracks)).is_none() {
                marked.insert(i);
            }
            let ids = e.fields.iter().filter(|f| f.ty == FieldType::Id);
            let named = ids.filter_map(|f| {
                let to = views.iter().find(|v| Some(&v.object) == f.object.as_ref())?;
                Some((f.name.as_str(), to.object.as_str()))
            });
            arrows.insert(i, named.collect());
        }
        let ranks = match track_field.map(|f| (f.ty, &f.enum_name)) {
            Some((FieldType::Enum, Some(enum_name))) => manifest
                .enums
                .iter()
                .find(|e| &e.name == enum_name)
                .map(|e| e.values.values().enumerate().map(|(i, &v)| (Value::Unsigned(v), i)).collect())
                .unwrap_or_default(),
            _ => HashMap::new(),
        };
        let dasm = view.disassemble.as_ref().map(Disassembler::new).transpose()?;
        let title = tracks.map_or(object.to_string(), |tracks| format!("{object} {tracks}"));
        let parent = writer.track(title, None, None, true)?;
        let resources = Resources { parent, ranks, lanes: HashMap::new(), uuids: HashMap::new() };
        drawn.insert(object, Drawn { view, track_field, resources, dasm });
    }

    let counter_schemas: HashMap<usize, &Counter> = counters.iter().map(|c| (c.event, c)).collect();
    let mut counter_tracks = HashMap::new();
    let counter_parent = if counter_schemas.is_empty() { None } else {
        Some(writer.track("Counters".to_string(), None, None, true)?)
    };
    let mut objects = Objects::new(manifest);
    let mut slices: IndexMap<Key, Slice> = IndexMap::new();
    // Each drawn object's open waits, in the order they began, and each wait's object, by its begin's number.
    let mut waits: HashMap<Key, Vec<WaitSlice>> = HashMap::new();
    let mut waiter: HashMap<u64, Key> = HashMap::new();
    let mut pending: Option<Changes> = None;
    let mut next_flow = 1;
    let mut last = 0;

    for cycle in Cycles::new(records) {
        let cycle = cycle?;
        last = cycle.cycle;
        // The cycle before's stage changes take effect at its next cycle, after the waits that end there.
        if let Some(changes) = pending.take_if(|c| c.at < cycle.cycle) {
            apply(&mut writer, manifest, &mut drawn, &objects, &mut slices, &mut waits, &mut waiter, changes)?;
        }
        for end in &cycle.ends {
            let Some(key) = waiter.remove(&end.begin) else { continue };
            let list = waits.get_mut(&key).unwrap();
            let i = list.iter().position(|w| w.begin == end.begin).unwrap();
            // Slices on a track nest, so the waits that began after this one end and begin again around its end.
            match slices.get(&key) {
                Some(slice) => {
                    undraw(&mut writer, slice.track, end.cycle, list.len() - i)?;
                    list.remove(i);
                    draw(&mut writer, slice.track, end.cycle, &mut list[i..])?;
                }
                None => {
                    list.remove(i);
                }
            }
        }
        if let Some(changes) = pending.take() {
            apply(&mut writer, manifest, &mut drawn, &objects, &mut slices, &mut waits, &mut waiter, changes)?;
        }
        // Every event of a cycle sees the state before its clock edge; their changes start at the next cycle.
        let mut ends: IndexMap<Key, Option<&str>> = IndexMap::new();
        let mut creates: Vec<(Key, Option<Value>, Vec<u64>)> = Vec::new();
        let mut begins: IndexMap<Key, (Value, Vec<u64>)> = IndexMap::new();
        let mut waits_begun: Vec<(Key, WaitSlice)> = Vec::new();
        for e in &cycle.events {
            if let Some(counter) = counter_schemas.get(&e.event) {
                let name = &manifest.events[e.event].name;
                let keys = counter.keys.iter().map(|key| {
                    let field = manifest.events[e.event].fields.iter().find(|f| &f.name == key).unwrap();
                    e.get(manifest, key).map(|v| text::value(manifest, field, v).to_string())
                        .ok_or_else(|| Error(format!("counter {name} has an absent key {key}")))
                }).collect::<Result<Vec<_>>>()?;
                let scope = manifest.sites[e.site_id as usize].instance.as_deref().unwrap_or("");
                let key = (e.event, scope.to_string(), keys.clone());
                let track = match counter_tracks.get(&key) {
                    Some(&track) => track,
                    None => {
                        let suffix = if keys.is_empty() { name.clone() } else { keys.join(".") };
                        let track = writer.counter_track(format!("{scope} {suffix}"), counter_parent.unwrap())?;
                        counter_tracks.insert(key, track);
                        track
                    }
                };
                let value = e.get(manifest, &counter.value)
                    .ok_or_else(|| Error(format!("counter {name} has an absent value")))?;
                writer.counter(cycle.cycle, track, value)?;
            }
            let Some(key) = Key::subject(manifest, e) else { continue };
            let Some(d) = drawn.get(key.object_type) else { continue };
            let schema = &manifest.events[e.event];
            let destroys = schema.lifecycle.is_some_and(Lifecycle::ends);
            let assigned = d.view.tracks.as_deref().and_then(|tracks| schema.assignment(tracks));
            let value = if destroys { None } else { assigned.and_then(|f| e.get(manifest, &f.name)) };
            // A create event's object starts in the stage the view gives it, or `created`.
            let created = (schema.lifecycle == Some(Lifecycle::Create)).then(|| d.view.start(schema.short_name()));
            // Any event from a blocking site begins a wait, drawn as slices in the object's slices, even a hidden one.
            let waits_here = manifest.site_blocks(e.site_id);
            let drawable = slices.contains_key(&key) || created.is_some();
            // An event that assigns the stage the object is already in changes no slice, so it is marked instead.
            let unchanged = value.is_some() && slices.get(&key).is_some_and(|slice| slice.stage == value);
            let shown = arrows.contains_key(&e.event);
            // The event's arrows end at its mark, on the subject's track, or at the slice it or its wait begins.
            let marks = (marked.contains(&e.event) || (shown && unchanged)) && !waits_here;
            let mark = slices.get(&key).filter(|_| marks).map(|slice| slice.track);
            let mut flows = Vec::new();
            if mark.is_some() || value.is_some() || created.is_some() || (waits_here && drawable) {
                for &(id, object_type) in arrows.get(&e.event).into_iter().flatten() {
                    let Some(other) = e.get(manifest, id).and_then(Value::unsigned) else { continue };
                    if let Some(other) = slices.get(&Key { object_type, id: other }) {
                        let name = format!("{} of {}#{}", schema.short_name(), key.object_type, key.id);
                        writer.event(cycle.cycle, Type::Instant, other.track, Some(name), vec![], vec![next_flow], vec![])?;
                        flows.push(next_flow);
                        next_flow += 1;
                    }
                }
            }
            if let Some(track) = mark {
                let args = fields(manifest, e);
                let flows = std::mem::take(&mut flows);
                writer.event(cycle.cycle, Type::Instant, track, Some(schema.short_name().to_string()), args, vec![], flows)?;
            }
            if waits_here {
                let name = schema.short_name().to_string();
                let flows = std::mem::take(&mut flows);
                waits_begun.push((key, WaitSlice { begin: e.event_id, name, args: fields(manifest, e), flows }));
            }
            if destroys {
                ends.insert(key, Some(schema.short_name()));
            } else if let Some(stage) = created {
                // Its create cycle, whose slice the value it enters continues if the same.
                creates.push((key, stage, flows));
                if let Some(value) = value.filter(|&value| Some(value) != stage) {
                    ends.entry(key).or_insert(None);
                    begins.insert(key, (value, vec![]));
                }
            } else if let Some(value) = value.filter(|_| !unchanged) {
                ends.entry(key).or_insert(None);
                let entry = begins.entry(key).or_insert((value, vec![]));
                entry.0 = value;
                entry.1.extend(flows);
            }
        }
        // All updates take effect together. The last stage assignment determines
        // the next cycle's interval; an ending event takes precedence.
        for (key, how) in &ends {
            if how.is_some() { begins.shift_remove(key); }
        }
        objects.commit(&cycle);
        for (key, value, flows) in creates {
            let d = drawn.get_mut(key.object_type).unwrap();
            begin(&mut writer, manifest, d, &objects, &mut slices, key, value, cycle.cycle, flows)?;
        }
        for (key, wait) in waits_begun {
            waiter.insert(wait.begin, key);
            let list = waits.entry(key).or_default();
            list.push(wait);
            if let Some(slice) = slices.get(&key) {
                let n = list.len();
                draw(&mut writer, slice.track, cycle.cycle, &mut list[n - 1..])?;
            }
        }
        pending = Some(Changes { at: cycle.cycle + 1, ends, begins });
    }
    if let Some(changes) = pending.take() {
        apply(&mut writer, manifest, &mut drawn, &objects, &mut slices, &mut waits, &mut waiter, changes)?;
    }
    // Objects still live when the trace ends keep their last slice, and their waits, open to its end.
    for (key, slice) in &slices {
        undraw(&mut writer, slice.track, last + 1, waits.get(key).map_or(0, Vec::len))?;
        let args = vec![("end".to_string(), "live at the end of the trace".to_string())];
        writer.event(last + 1, Type::SliceEnd, slice.track, None, args, vec![], vec![])?;
    }
    writer.out.flush().map_err(output::error)
}

/// Applies one cycle's stage `changes`: ends the slices of the objects they move or end, with their waits' slices
/// first, then begins the objects' new slices, with their waits' slices inside. An ended object's waits end with it.
#[allow(clippy::too_many_arguments)]
fn apply<'a, W: Write>(
    writer: &mut Writer<W>,
    manifest: &'a Manifest,
    drawn: &mut IndexMap<&str, Drawn<'a>>,
    objects: &Objects<'a>,
    slices: &mut IndexMap<Key<'a>, Slice>,
    waits: &mut HashMap<Key<'a>, Vec<WaitSlice>>,
    waiter: &mut HashMap<u64, Key<'a>>,
    changes: Changes<'a>,
) -> Result<()> {
    let at = changes.at;
    for (key, how) in changes.ends {
        if let Some(slice) = slices.shift_remove(&key) {
            undraw(writer, slice.track, at, waits.get(&key).map_or(0, Vec::len))?;
            let args = how.map(|how| vec![("end".to_string(), how.to_string())]).unwrap_or_default();
            writer.event(at, Type::SliceEnd, slice.track, None, args, vec![], vec![])?;
            drawn.get_mut(key.object_type).unwrap().resources.release(slice.stage, slice.lane);
        }
        if how.is_some() {
            for wait in waits.remove(&key).unwrap_or_default() {
                waiter.remove(&wait.begin);
            }
        }
    }
    for (key, (value, flows)) in changes.begins {
        let d = drawn.get_mut(key.object_type).unwrap();
        begin(writer, manifest, d, objects, slices, key, Some(value), at, flows)?;
        if let Some(list) = waits.get_mut(&key) {
            draw(writer, slices[&key].track, at, list)?;
        }
    }
    Ok(())
}
