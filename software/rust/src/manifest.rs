//! The manifest a writer writes, built from its registered declarations, in the format of `docs/formats.md`: every
//! declared event and object type, the enums they use, one site per event of each registration, and the counters.
//! `serde_json`'s `preserve_order` keeps each enum's values in declaration order, which the viewers order its tracks
//! by.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value, json};

use crate::decl::{FieldDecl, Lifecycle, Role, Ty};
use crate::writer::Registration;

/// The manifest's text, ending in a newline. Fails, naming the problem, for an events trait registered twice under
/// one scope, for two declarations of one object type, event, or enum name that disagree, and for an `Id` field naming
/// an object type that no registered events trait declares.
pub(crate) fn build(registered: &[Registration]) -> Result<String, String> {
    let mut events: BTreeMap<String, Value> = BTreeMap::new();
    let mut objects: BTreeMap<&str, Value> = BTreeMap::new();
    let mut enums: BTreeMap<&str, Value> = BTreeMap::new();
    let mut sites = Vec::new();
    let mut counters = Vec::new();
    let mut referenced: Vec<(&str, String)> = Vec::new();
    let mut seen = HashSet::new();

    for r in registered {
        let decl = r.decl;
        if !seen.insert((r.type_id, r.scope.as_str())) {
            return Err(format!(
                "{} is registered twice under the scope {:?}",
                decl.name, r.scope
            ));
        }
        if let Some(fields) = decl.object {
            let entry = json!({"name": decl.name, "fields": fields.iter().map(|f| field(f, false)).collect::<Vec<_>>()});
            agree(&mut objects, decl.name, entry, "object type")?;
            collect(fields, &mut enums, &mut referenced, decl.name)?;
        }
        for (i, e) in decl.events.iter().enumerate() {
            let name = format!("{}.{}", decl.name, e.name);
            let mut entry = Map::new();
            entry.insert("name".into(), json!(name));
            // A field named after one of the subject's fields assigns it.
            let held = decl.object.unwrap_or_default();
            let fields = e.fields.iter().map(|f| field(f, held.iter().any(|h| h.name == f.name))).collect();
            entry.insert("fields".into(), Value::Array(fields));
            if decl.object.is_some() {
                entry.insert("subject".into(), json!(decl.name));
            }
            if let Some(lifecycle) = e.lifecycle {
                let lifecycle = match lifecycle {
                    Lifecycle::Create => "create",
                    Lifecycle::Complete => "complete",
                    Lifecycle::Abort => "abort",
                };
                entry.insert("lifecycle".into(), json!(lifecycle));
            }
            collect(e.fields, &mut enums, &mut referenced, &name)?;
            if let Some((value, keys)) = e.counter
                && !events.contains_key(&name)
            {
                counters.push(json!({"event": name, "value": value, "keys": keys}));
            }
            agree(&mut events, name.clone(), Value::Object(entry), "event")?;
            let mut site = Map::new();
            site.insert("site_id".into(), json!(r.base + i as u32));
            site.insert("event_name".into(), json!(name));
            site.insert("instance".into(), json!(r.scope));
            site.insert("source".into(), json!(e.source));
            if e.blocks {
                site.insert("blocks".into(), json!(true));
            }
            sites.push(Value::Object(site));
        }
    }
    for (object, by) in referenced {
        if !objects.contains_key(object) {
            return Err(format!(
                "{by} names the object type {object}, which no registered events trait declares"
            ));
        }
    }

    let mut manifest = Map::new();
    manifest.insert("events".into(), Value::Array(events.into_values().collect()));
    manifest.insert("objects".into(), Value::Array(objects.into_values().collect()));
    manifest.insert("enums".into(), Value::Array(enums.into_values().collect()));
    manifest.insert("sites".into(), Value::Array(sites));
    if !counters.is_empty() {
        manifest.insert("counters".into(), Value::Array(counters));
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(manifest)).expect("a manifest is JSON");
    text.push('\n');
    Ok(text)
}

/// Adds `entry` under `name`, or fails if a different one is already there.
fn agree<K: Ord + std::fmt::Display>(
    map: &mut BTreeMap<K, Value>,
    name: K,
    entry: Value,
    what: &str,
) -> Result<(), String> {
    if let Some(existing) = map.get(&name) {
        if *existing != entry {
            return Err(format!("two declarations of the {what} {name} disagree"));
        }
        return Ok(());
    }
    map.insert(name, entry);
    Ok(())
}

/// Adds the enums that `fields` use, and notes the object types their `Id`s name, by `owner`.
fn collect<'a>(
    fields: &'a [FieldDecl],
    enums: &mut BTreeMap<&'a str, Value>,
    referenced: &mut Vec<(&'a str, String)>,
    owner: &str,
) -> Result<(), String> {
    for f in fields {
        match f.ty {
            Ty::Enum(e) => {
                let values: Map<String, Value> = e.variants.iter().map(|&(n, v)| (n.to_owned(), json!(v))).collect();
                agree(enums, e.name, json!({"name": e.name, "values": values}), "enum")?;
            }
            Ty::Id(object) => referenced.push((object, format!("{owner}'s field {}", f.name))),
            _ => {}
        }
    }
    Ok(())
}

/// A field's manifest entry: its name, its type and width, its role, whether it is optional, and, for an event's field,
/// whether it `assigns` its subject's field of the same name. It has no property, as a software producer's manifest
/// has none.
fn field(f: &FieldDecl, assigns: bool) -> Value {
    let mut entry = Map::new();
    entry.insert("name".into(), json!(f.name));
    match f.ty {
        Ty::Bool => {
            entry.insert("type".into(), json!("Bool"));
            entry.insert("width".into(), json!(1));
        }
        Ty::UInt(w) => {
            entry.insert("type".into(), json!("UInt"));
            entry.insert("width".into(), json!(w));
        }
        Ty::SInt(w) => {
            entry.insert("type".into(), json!("SInt"));
            entry.insert("width".into(), json!(w));
        }
        Ty::Enum(e) => {
            entry.insert("type".into(), json!("Enum"));
            entry.insert("enum".into(), json!(e.name));
            entry.insert("width".into(), json!(e.width));
        }
        Ty::Id(object) => {
            entry.insert("type".into(), json!("Id"));
            entry.insert("object".into(), json!(object));
        }
    }
    if let Some(role) = f.role {
        let role = match role {
            Role::Parent => "parent",
            Role::BlockedBy => "blocked_by",
            Role::AbortedBy => "aborted_by",
        };
        entry.insert("role".into(), json!(role));
    }
    if f.optional {
        entry.insert("optional".into(), json!(true));
    }
    if assigns {
        entry.insert("assigns".into(), json!(true));
    }
    Value::Object(entry)
}
