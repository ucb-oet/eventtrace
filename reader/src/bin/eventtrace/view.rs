//! A design's view: a small JSON file giving how to draw its objects and plot its counters, beyond what the manifest
//! says. Which end of an object is normal, which field names its parent, and which events find it blocked come from
//! the manifest. A view file is one view, as in
//!
//!   {"tracks": "stage", "label": "pc", "hide": ["retire"],
//!    "disassemble": {"bits": "bits", "pc": "pc", "isa": "rv32i"}}
//!
//! or a list of views, one per object type to draw, in the order the viewer offers the types, and counters, as in
//!
//!   [{"object": "instruction", "tracks": "stage", "label": "pc"},
//!    {"object": "fetch", "tracks": "stage", "label": "pc"},
//!    {"counter": "Registers.write", "value": "value", "keys": ["index"]}]
//!
//! A counter is an event without a subject, whose field `value` Perfetto plots on a track for each value of its `keys`
//! fields, within the scope of the site that records it. The waterfall does not draw counters. A file may also be one
//! counter, or a list of counters only, for a design without objects.
//!
//! - object: the object type to draw. A single view may leave it out when the manifest has only one type.
//! - tracks: the object's field whose value is its stage, or in Perfetto its track, which the event fields the
//!   manifest marks `assigns` change. An enum field's stages follow its variants' order.
//! - label, optional: the field, or list of fields, labelling each object; by default, in Perfetto, its ID.
//! - hide, optional: in Perfetto, events of the object neither marked nor drawing arrows.
//! - disassemble, optional: the fields holding an instruction and its PC, and either `isa`, a RISC-V core's ISA string,
//!   of which only XLEN and the C extension change decoding, or `command`, a program and its arguments that
//!   disassemble another instruction set, as described in docs/reader.md. Each object's label is followed by the
//!   instruction, a RISC-V one with a PC-relative target made absolute, as in "0x80000000  j 0x80000050".
//! - created_in, optional: for create events of the object, the stage it is in during the cycle the event fires, a
//!   variant of the tracks field's enum, as in {"decode": "Decode"}. A stage set at cycle c holds from c+1, so without
//!   it an object's create cycle is drawn in no stage.
//! - focus, optional: true for the object type in focus when a waterfall file opens, drawn in full, such as
//!   instruction. At most one view may set it; without one, the first type is in focus.

use std::collections::HashMap;
use std::path::Path;

use eventtrace_reader::manifest::{FieldType, Lifecycle};
use eventtrace_reader::{Error, Manifest, Result};
use serde::Deserialize;

/// How to draw one object type.
pub struct View {
    pub object: String,
    pub tracks: String,
    pub label: Labels,
    pub hide: Vec<String>,
    pub disassemble: Option<Disassemble>,
    /// By create event's short name, the variant of the tracks field's enum its object is in during that event's cycle.
    pub created_in: HashMap<String, String>,
    /// Whether the type is in focus when a waterfall file opens.
    pub focus: bool,
}

/// One view as the file writes it, with its object type optional.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    object: Option<String>,
    tracks: String,
    #[serde(default)]
    label: Labels,
    #[serde(default)]
    hide: Vec<String>,
    disassemble: Option<Disassemble>,
    #[serde(default)]
    created_in: HashMap<String, String>,
    #[serde(default)]
    focus: bool,
}

/// One label field or several.
#[derive(Deserialize, Default)]
#[serde(untagged)]
pub enum Labels {
    #[default]
    None,
    One(String),
    Many(Vec<String>),
}

impl Labels {
    /// The label's fields, in order; none for no label.
    pub fn fields(&self) -> Vec<&str> {
        match self {
            Labels::None => vec![],
            Labels::One(field) => vec![field],
            Labels::Many(fields) => fields.iter().map(String::as_str).collect(),
        }
    }
}

/// The `disassemble` entry: the fields holding an instruction's bits and its PC, and what decodes them: a RISC-V
/// core's ISA string, or a command. A view gives one of the two.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disassemble {
    pub bits: String,
    pub pc: String,
    pub isa: Option<String>,
    pub command: Option<Vec<String>>,
}

/// A counter as the view file writes it: its event, the field holding its value, and its key fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenCounter {
    counter: String,
    value: String,
    #[serde(default)]
    keys: Vec<String>,
}

/// A counter to plot: its event, as an index into the manifest's events, which has no subject; the field holding its
/// value; and its key fields, whose values, with the scope of the site that records it, pick its track.
pub struct Counter {
    pub event: usize,
    pub value: String,
    pub keys: Vec<String>,
}

/// A view file's contents: the views, each with its object type, and the counters, each in the file's order.
pub struct ViewFile {
    pub views: Vec<View>,
    pub counters: Vec<Counter>,
}

/// Loads a view file: one view or one counter, or a list of views and counters.
pub fn load(path: &Path, manifest: &Manifest) -> Result<ViewFile> {
    let bytes = std::fs::read(path).map_err(|e| Error(format!("cannot read {}: {e}", path.display())))?;
    // The error for a file that is not JSON, or not views.
    let not_a_view = |e: serde_json::Error| Error(format!("{} is not a view: {e}", path.display()));
    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(not_a_view)?;
    let is_counter = |entry: &serde_json::Value| entry.get("counter").is_some();
    let (mut views, mut written_counters) = (Vec::new(), Vec::new());
    if let serde_json::Value::Array(entries) = json {
        if entries.is_empty() {
            return Err(Error(format!("{} lists no views or counters", path.display())));
        }
        for entry in entries {
            if is_counter(&entry) {
                written_counters.push(serde_json::from_value(entry).map_err(not_a_view)?);
                continue;
            }
            let w: Written = serde_json::from_value(entry).map_err(not_a_view)?;
            let object = w.object.clone().ok_or_else(|| {
                Error(format!("{}: each view in a list names its `object`", path.display()))
            })?;
            if views.iter().any(|v: &View| v.object == object) {
                return Err(Error(format!("{}: two views draw {object}", path.display())));
            }
            views.push(w.into_view(object));
        }
    } else if is_counter(&json) {
        written_counters.push(serde_json::from_value(json).map_err(not_a_view)?);
    } else {
        let written: Written = serde_json::from_value(json).map_err(not_a_view)?;
        let object = match &written.object {
            Some(object) => object.clone(),
            None => only_type(manifest)?.to_string(),
        };
        views.push(written.into_view(object));
    }
    for view in &views {
        check(view, manifest)?;
    }
    let focused: Vec<&str> = views.iter().filter(|v| v.focus).map(|v| v.object.as_str()).collect();
    if focused.len() > 1 {
        return Err(Error(format!("{}: only one view may be in focus, not {}", path.display(), focused.join(", "))));
    }
    let mut counters: Vec<Counter> = Vec::new();
    for w in written_counters {
        let counter = check_counter(w, manifest)?;
        if counters.iter().any(|c| c.event == counter.event) {
            return Err(Error(format!("{}: two counters plot {}", path.display(), manifest.events[counter.event].name)));
        }
        counters.push(counter);
    }
    Ok(ViewFile { views, counters })
}

/// A counter's event must be in the manifest and have no subject, and its value and keys must be fields of it.
fn check_counter(w: WrittenCounter, manifest: &Manifest) -> Result<Counter> {
    let event = manifest
        .events
        .iter()
        .position(|e| e.name == w.counter)
        .ok_or_else(|| Error(format!("the counter {} is not an event of the manifest", w.counter)))?;
    let schema = &manifest.events[event];
    if schema.subject.is_some() {
        return Err(Error(format!("the counter {} has a subject; a counter's event has none", w.counter)));
    }
    for field in std::iter::once(&w.value).chain(&w.keys) {
        if !schema.fields.iter().any(|f| &f.name == field) {
            return Err(Error(format!("the counter {} has no field {field}", w.counter)));
        }
    }
    Ok(Counter { event, value: w.value, keys: w.keys })
}

impl Written {
    /// The view, drawing `object`: the type the file names, or the manifest's only one.
    fn into_view(self, object: String) -> View {
        View {
            object,
            tracks: self.tracks,
            label: self.label,
            hide: self.hide,
            disassemble: self.disassemble,
            created_in: self.created_in,
            focus: self.focus,
        }
    }
}

/// The manifest's object type, if it has only one.
fn only_type(manifest: &Manifest) -> Result<&str> {
    let mut types: Vec<&str> = manifest.events.iter().filter_map(|e| e.subject.as_deref()).collect();
    types.sort();
    types.dedup();
    match types.as_slice() {
        [only] => Ok(only),
        types => Err(Error(format!("the manifest has object types {types:?}, so the view must name one as `object`"))),
    }
}

/// A view's object type must have events; each event it gives a create stage must be a create event of the type, and
/// the stage a variant of its tracks field's enum.
fn check(view: &View, manifest: &Manifest) -> Result<()> {
    let object = view.object.as_str();
    if !manifest.events.iter().any(|e| e.subject.as_deref() == Some(object)) {
        return Err(Error(format!("the view draws {object}, which no event of the manifest has as its subject")));
    }
    for (event, stage) in &view.created_in {
        let schema = manifest.events.iter().find(|e| e.subject.as_deref() == Some(object) && e.short_name() == event);
        if schema.is_none_or(|e| e.lifecycle != Some(Lifecycle::Create)) {
            return Err(Error(format!("the view gives {event} a create stage, but it is not a create event of {object}")));
        }
        if created_stage(view, manifest, stage).is_none() {
            return Err(Error(format!(
                "the view creates {object} in {stage}, which is not a variant of the enum of its field {}",
                view.tracks
            )));
        }
    }
    Ok(())
}

/// The value of `stage`, a variant of the enum of the view's tracks field.
pub fn created_stage(view: &View, manifest: &Manifest, stage: &str) -> Option<u64> {
    let field = manifest
        .events
        .iter()
        .filter(|e| e.subject.as_deref() == Some(view.object.as_str()))
        .find_map(|e| e.assignment(&view.tracks))?;
    let enum_name = field.enum_name.as_ref().filter(|_| field.ty == FieldType::Enum)?;
    manifest.enums.iter().find(|e| &e.name == enum_name)?.values.get(stage).copied()
}

impl View {
    /// The value of the stage the subject of `event`, a create event, is in during its cycle, if the view gives one.
    pub fn created_in(&self, manifest: &Manifest, event: &str) -> Option<u64> {
        created_stage(self, manifest, self.created_in.get(event)?)
    }
}
