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
//! fields, within the scope of the site that records it; neither may be an optional field. The waterfall does not draw
//! counters. A file may also be one counter, or a list of counters only, for a design without objects.
//!
//! - object: the object type to draw. A single view may leave it out when the manifest has only one type.
//! - tracks, optional: the object's field whose value is its stage, or in Perfetto its track, which the event fields
//!   the manifest marks `assigns` change. An enum field's stages follow its variants' order, then the values seen that
//!   no variant has. Without it, each object stays in the stage it starts in all its life.
//! - label, optional: the field, or list of fields, labelling each object; by default, in Perfetto, its ID.
//! - hide, optional: in Perfetto, events of the object neither marked nor drawing arrows. Their waits are still drawn.
//! - disassemble, optional: the fields holding an instruction and its PC, and either `isa`, a RISC-V core's ISA string,
//!   of which only XLEN and the C extension change decoding, or `command`, a program and its arguments that
//!   disassemble another instruction set, as described in docs/reader.md. Each object's label is followed by the
//!   instruction, a RISC-V one with a PC-relative target made absolute, as in "0x80000000  j 0x80000050".
//! - created_in, optional: for create events of the object, the stage it starts in, from the event's cycle until its
//!   first stage change takes effect: a variant name for an enum tracks field, as in {"decode": "Decode"}, or a number
//!   for another; it needs `tracks`. An object whose create event it does not name starts in the stage `created`.
//! - focus, optional: true for the object type in focus when a waterfall file opens, drawn in full, such as
//!   instruction. At most one view may set it; without one, the first type is in focus.

use std::collections::HashMap;
use std::path::Path;

use eventtrace_reader::manifest::{FieldSchema, FieldType, Lifecycle};
use eventtrace_reader::{Error, Manifest, Result, Value};
use serde::Deserialize;

/// The name of the stage an object starts in when the view gives its create event none in `created_in`.
pub const CREATED: &str = "created";

/// How to draw one object type.
pub struct View {
    pub object: String,
    /// The field whose value is the object's stage, if the view gives one.
    pub tracks: Option<String>,
    pub label: Labels,
    pub hide: Vec<String>,
    pub disassemble: Option<Disassemble>,
    /// By create event's short name, the value of the tracks field its object is in during that event's cycle.
    pub created_in: HashMap<String, Value>,
    /// Whether the type is in focus when a waterfall file opens.
    pub focus: bool,
}

/// One view as the file writes it, with its object type optional.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    object: Option<String>,
    tracks: Option<String>,
    #[serde(default)]
    label: Labels,
    #[serde(default)]
    hide: Vec<String>,
    disassemble: Option<Disassemble>,
    /// By create event's short name, a variant name for an enum tracks field or a number for another.
    #[serde(default)]
    created_in: HashMap<String, serde_json::Value>,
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
            views.push(w.into_view(object, manifest)?);
        }
    } else if is_counter(&json) {
        written_counters.push(serde_json::from_value(json).map_err(not_a_view)?);
    } else {
        let written: Written = serde_json::from_value(json).map_err(not_a_view)?;
        let object = match &written.object {
            Some(object) => object.clone(),
            None => only_type(manifest)?.to_string(),
        };
        views.push(written.into_view(object, manifest)?);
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

/// A counter's event must be in the manifest and have no subject, and its value and keys must be fields of it that
/// every record carries, so that no record lacks its value or its track.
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
        match schema.fields.iter().find(|f| &f.name == field) {
            None => return Err(Error(format!("the counter {} has no field {field}", w.counter))),
            Some(f) if f.optional => {
                return Err(Error(format!(
                    "the counter {}'s field {field} is optional, so a record may lack it; a counter's value and keys \
                     must be in every record",
                    w.counter
                )));
            }
            Some(_) => {}
        }
    }
    Ok(Counter { event, value: w.value, keys: w.keys })
}

impl Written {
    /// The view, drawing `object`: the type the file names, or the manifest's only one. Fails for an object type with
    /// no events, a tracks field that no event of the type assigns, or a create stage that is not a create event's,
    /// or not a value of the tracks field.
    fn into_view(self, object: String, manifest: &Manifest) -> Result<View> {
        if !manifest.events.iter().any(|e| e.subject.as_deref() == Some(object.as_str())) {
            return Err(Error(format!("the view draws {object}, which no event of the manifest has as its subject")));
        }
        let field = match &self.tracks {
            Some(tracks) => Some(tracks_field(manifest, &object, tracks).ok_or_else(|| {
                Error(format!("the view's tracks field is {tracks}, but no event of {object} assigns a field of that name"))
            })?),
            None => None,
        };
        let mut created_in = HashMap::new();
        for (event, stage) in self.created_in {
            let schema = manifest.events.iter().find(|e| e.subject.as_deref() == Some(object.as_str()) && e.short_name() == event);
            if schema.is_none_or(|e| e.lifecycle != Some(Lifecycle::Create)) {
                return Err(Error(format!("the view gives {event} a create stage, but it is not a create event of {object}")));
            }
            let Some(field) = field else {
                return Err(Error(format!("the view gives {event} a create stage, but names no tracks field for {object}")));
            };
            let value = stage_value(manifest, field, &stage).ok_or_else(|| {
                Error(format!(
                    "the view creates {object} in {stage}, which is not a value of its field {}: a variant name for an \
                     enum, else a number of the field's type",
                    field.name
                ))
            })?;
            created_in.insert(event, value);
        }
        Ok(View {
            object,
            tracks: self.tracks,
            label: self.label,
            hide: self.hide,
            disassemble: self.disassemble,
            created_in,
            focus: self.focus,
        })
    }
}

/// The field named `tracks` that some event of `object` assigns, which gives the object's stage.
pub fn tracks_field<'m>(manifest: &'m Manifest, object: &str, tracks: &str) -> Option<&'m FieldSchema> {
    manifest.events.iter().filter(|e| e.subject.as_deref() == Some(object)).find_map(|e| e.assignment(tracks))
}

/// The value of `field` that `stage` names in a view: a variant's name for an enum field, else a number that fits it.
fn stage_value(manifest: &Manifest, field: &FieldSchema, stage: &serde_json::Value) -> Option<Value> {
    let width = field.width.unwrap_or(64);
    match (field.ty, stage) {
        (FieldType::Enum, serde_json::Value::String(name)) => {
            let enum_name = field.enum_name.as_ref()?;
            Some(Value::Unsigned(*manifest.enums.iter().find(|e| &e.name == enum_name)?.values.get(name)?))
        }
        (FieldType::SInt, serde_json::Value::Number(n)) => {
            let v = n.as_i64()?;
            (width == 64 || (-(1i64 << (width - 1))..(1i64 << (width - 1))).contains(&v)).then_some(Value::Signed(v))
        }
        (FieldType::Bool | FieldType::UInt, serde_json::Value::Number(n)) => {
            let v = n.as_u64()?;
            (width == 64 || v >> width == 0).then_some(Value::Unsigned(v))
        }
        _ => None,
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

impl View {
    /// The stage an object starts in at its create event `event`: the value the view gives it, or `None` for the
    /// default stage, `created`.
    pub fn start(&self, event: &str) -> Option<Value> {
        self.created_in.get(event).copied()
    }

    /// Whether some create event of the view's type starts its object in the default stage, `created`.
    pub fn uses_created(&self, manifest: &Manifest) -> bool {
        manifest.events.iter().any(|e| {
            e.subject.as_deref() == Some(self.object.as_str())
                && e.lifecycle == Some(Lifecycle::Create)
                && !self.created_in.contains_key(e.short_name())
        })
    }
}
