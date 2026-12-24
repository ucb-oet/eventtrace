//! The manifest, which the frontend writes at elaboration: each event with its subject, lifecycle, and fields, each
//! object type with its fields and their properties, each enum, and each site, marking those whose records begin
//! waits. A field naming the object one came from, aborted it, or blocks it has a role. `load` refuses a manifest that
//! breaks a rule of docs/formats.md.

use std::collections::HashMap;
use std::path::Path;

use indexmap::IndexMap;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{Error, Result};

/// The names every record already has, which no field of an event or an object type may take.
pub const RESERVED_FIELD_NAMES: [&str; 4] = ["cycle", "event_id", "site_id", "subject"];

/// Fails unless `names`, the names of a manifest's `what`, are sorted and each appears once.
fn sorted_and_unique<'a>(names: impl Iterator<Item = &'a str>, what: &str) -> std::result::Result<(), String> {
    let names: Vec<&str> = names.collect();
    match names.windows(2).find(|pair| pair[0] >= pair[1]) {
        Some(pair) if pair[0] == pair[1] => Err(format!("two {what} are named {}", pair[0])),
        Some(pair) => Err(format!("the {what} are not sorted by name: {} comes before {}", pair[0], pair[1])),
        None => Ok(()),
    }
}

/// Fails unless each of `names`, the field names of `what`, appears once.
fn unique<'a>(names: impl Iterator<Item = &'a str>, what: &str) -> std::result::Result<(), String> {
    let mut names: Vec<&str> = names.collect();
    names.sort_unstable();
    match names.windows(2).find(|pair| pair[0] == pair[1]) {
        Some(pair) => Err(format!("{what} has two fields named {}", pair[0])),
        None => Ok(()),
    }
}

/// A design's manifest as `load` reads it, with the hash and lookups that `load` derives from it.
#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub events: Vec<EventSchema>,
    pub objects: Vec<ObjectSchema>,
    pub enums: Vec<EnumSchema>,
    pub sites: Vec<Site>,
    /// SHA-256 of the manifest's bytes, in hex, which a trace's header must carry.
    #[serde(skip)]
    pub sha256: String,
    /// Each site's event, as an index into `events`, and whether its records begin waits, by site ID.
    #[serde(skip)]
    site_events: Vec<(usize, bool)>,
    /// Each enum's variant names by value.
    #[serde(skip)]
    variants: HashMap<String, HashMap<u64, String>>,
}

/// An event as the manifest declares it: its name, which an event with a subject prefixes with the subject's type, and
/// its fields in the order a trace gives their values.
#[derive(Debug, Deserialize)]
pub struct EventSchema {
    pub name: String,
    /// The object type of the event's subject, if it has one.
    pub subject: Option<String>,
    pub lifecycle: Option<Lifecycle>,
    pub fields: Vec<FieldSchema>,
}

impl EventSchema {
    /// The event's name without its object type, as `stall` for `instruction.stall`; an event without a subject keeps
    /// its whole name.
    pub fn short_name(&self) -> &str {
        let prefix = self.subject.as_deref().and_then(|subject| self.name.strip_prefix(subject));
        prefix.and_then(|rest| rest.strip_prefix('.')).unwrap_or(&self.name)
    }

    /// The event's field that assigns its subject's field `name`, if it has one.
    pub fn assignment(&self, name: &str) -> Option<&FieldSchema> {
        self.fields.iter().find(|f| f.assigns && f.name == name)
    }
}

/// What an event does to its subject's life; an event without one leaves it alive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lifecycle {
    Create,
    /// Ends the subject normally, having done its work.
    Complete,
    /// Ends the subject abnormally, before it finished its work.
    Abort,
}

impl Lifecycle {
    /// Whether the event ends its subject's life.
    pub fn ends(self) -> bool {
        matches!(self, Lifecycle::Complete | Lifecycle::Abort)
    }
}

/// What a field naming another object means, beyond its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// An object field: the object this one came from.
    Parent,
    /// The object that aborted the subject.
    AbortedBy,
    /// The object the subject is blocked by.
    BlockedBy,
}

/// A field of an event or of an object type: its name, its type and width, and what it refers to.
#[derive(Debug, Deserialize)]
pub struct FieldSchema {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: FieldType,
    /// Bits, for every type but Id.
    pub width: Option<u32>,
    /// An Enum field's enum.
    #[serde(rename = "enum")]
    pub enum_name: Option<String>,
    /// An Id field's object type.
    pub object: Option<String>,
    /// How often an object type's field may be assigned; an event's fields have none.
    pub property: Option<Property>,
    pub role: Option<Role>,
    /// Whether some site leaves an event's field Absent, so that the trace's absent mask has a bit for it.
    #[serde(default)]
    pub optional: bool,
    /// Whether an event's field assigns its subject's field of the same name; a record leaving it absent assigns
    /// nothing.
    #[serde(default)]
    pub assigns: bool,
}

/// How often an object type's field may be assigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Property {
    /// Set by the create event and never again.
    Const,
    SetOnce,
    Mutable,
}

/// An object type: its name and the fields its objects hold.
#[derive(Debug, Deserialize)]
pub struct ObjectSchema {
    pub name: String,
    /// In declaration order.
    pub fields: Vec<FieldSchema>,
}

impl ObjectSchema {
    /// The field naming the object this one came from, if the type has one.
    pub fn parent(&self) -> Option<&FieldSchema> {
        self.fields.iter().find(|f| f.role == Some(Role::Parent))
    }
}

/// A field's type; a Bool, UInt, Enum, or Id is unsigned in the trace, and an SInt signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum FieldType {
    Bool,
    UInt,
    SInt,
    Enum,
    Id,
}

/// An enum: its name and its variants.
#[derive(Debug, Deserialize)]
pub struct EnumSchema {
    pub name: String,
    /// Each variant's value, in declaration order.
    pub values: IndexMap<String, u64>,
}

/// A place in the design that emits one event, which a trace's events name by `site_id`.
#[derive(Debug, Deserialize)]
pub struct Site {
    pub site_id: u32,
    pub event_name: String,
    /// The instance path of the site's module, missing for a site with no single place in the design.
    pub instance: Option<String>,
    /// The site's source location, missing likewise.
    pub source: Option<String>,
    /// Whether the site's records begin waits: each finds its subject blocked until the wait ends.
    #[serde(default)]
    pub blocks: bool,
}

impl Manifest {
    /// Reads the manifest at `path`, hashing its bytes and indexing its sites and enums. Fails if the file cannot be
    /// read, is not a manifest, lists its sites other than numbered from 0 in ID order, has a site emitting an event it
    /// does not list, or breaks another rule that `check` checks.
    pub fn load(path: &Path) -> Result<Manifest> {
        let bytes = std::fs::read(path).map_err(|e| Error(format!("cannot read {}: {e}", path.display())))?;
        let mut manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|e| Error(format!("{} is not a manifest: {e}", path.display())))?;
        manifest.sha256 = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();

        let by_name: HashMap<&str, usize> = manifest.events.iter().enumerate().map(|(i, e)| (e.name.as_str(), i)).collect();
        let mut site_events = Vec::new();
        for (i, site) in manifest.sites.iter().enumerate() {
            if site.site_id as usize != i {
                return Err(Error(format!(
                    "{}: the site at position {i} has ID {}; sites are numbered from 0 and listed in ID order",
                    path.display(),
                    site.site_id
                )));
            }
            let event = *by_name.get(site.event_name.as_str()).ok_or_else(|| {
                Error(format!("{}: site {} emits {}, which it does not list", path.display(), site.site_id, site.event_name))
            })?;
            site_events.push((event, site.blocks));
        }
        manifest.site_events = site_events;
        manifest.check().map_err(|e| Error(format!("{}: {e}", path.display())))?;
        manifest.variants = manifest
            .enums
            .iter()
            .map(|e| (e.name.clone(), e.values.iter().map(|(name, &value)| (value, name.clone())).collect()))
            .collect();
        Ok(manifest)
    }

    /// Checks the rules docs/formats.md states for a manifest, beyond the sites' order and events, which `load` checks
    /// as it indexes them. Fails with the first rule broken.
    fn check(&self) -> std::result::Result<(), String> {
        sorted_and_unique(self.events.iter().map(|e| e.name.as_str()), "events")?;
        sorted_and_unique(self.objects.iter().map(|o| o.name.as_str()), "object types")?;
        let mut enums: Vec<&str> = self.enums.iter().map(|e| e.name.as_str()).collect();
        enums.sort_unstable();
        if let Some(pair) = enums.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(format!("two enums are named {}", pair[0]));
        }
        for o in &self.objects {
            let what = format!("object type {}", o.name);
            unique(o.fields.iter().map(|f| f.name.as_str()), &what)?;
            for f in &o.fields {
                self.check_field(f, &format!("{what}'s field {}", f.name))?;
                if f.role.is_some_and(|role| role != Role::Parent) {
                    return Err(format!("{what}'s field {} has a role other than parent", f.name));
                }
            }
            if o.fields.iter().filter(|f| f.role == Some(Role::Parent)).count() > 1 {
                return Err(format!("{what} has more than one parent field"));
            }
        }
        for (i, e) in self.events.iter().enumerate() {
            let what = format!("event {}", e.name);
            sorted_and_unique(e.fields.iter().map(|f| f.name.as_str()), &format!("{what}'s fields"))?;
            let object = match &e.subject {
                Some(subject) => {
                    Some(self.object(subject).ok_or_else(|| format!("{what} has the subject {subject}, which is not a listed object type"))?)
                }
                None if e.lifecycle.is_some() => return Err(format!("{what} has a lifecycle but no subject")),
                None => None,
            };
            if e.fields.iter().filter(|f| f.optional).count() > 64 {
                return Err(format!("{what} has more than 64 optional fields"));
            }
            for f in &e.fields {
                let field = format!("{what}'s field {}", f.name);
                self.check_field(f, &field)?;
                if f.assigns {
                    let Some(object) = object else { return Err(format!("{field} assigns, but the event has no subject")) };
                    let Some(held) = object.fields.iter().find(|h| h.name == f.name) else {
                        return Err(format!("{field} assigns, but {} has no field {}", object.name, f.name));
                    };
                    if (held.ty, held.width, &held.enum_name, &held.object) != (f.ty, f.width, &f.enum_name, &f.object) {
                        return Err(format!("{field} assigns {}'s field of that name, but has another type", object.name));
                    }
                }
            }
            let roles: Vec<&FieldSchema> = e.fields.iter().filter(|f| f.role.is_some()).collect();
            if roles.len() > 1 {
                return Err(format!("{what} has more than one field with a role"));
            }
            for f in roles {
                let blocking = self.sites.iter().any(|s| s.blocks && self.site_events[s.site_id as usize].0 == i);
                match f.role {
                    Some(Role::Parent) => return Err(format!("{what}'s field {} has the role parent, which only object fields have", f.name)),
                    Some(Role::BlockedBy) if !blocking => {
                        return Err(format!("{what}'s field {} has the role blocked_by, but no site of the event blocks", f.name));
                    }
                    Some(Role::AbortedBy) if e.lifecycle != Some(Lifecycle::Abort) => {
                        return Err(format!("{what}'s field {} has the role aborted_by, but the event does not abort", f.name));
                    }
                    _ => {}
                }
            }
            // A type's parent field is set by its create events and assigned by no other event.
            if let Some(parent) = object.and_then(ObjectSchema::parent) {
                let assigns = e.assignment(&parent.name).is_some();
                if e.lifecycle == Some(Lifecycle::Create) && !assigns {
                    return Err(format!("{what} creates its subject but does not assign its parent field {}", parent.name));
                }
                if e.lifecycle != Some(Lifecycle::Create) && assigns {
                    return Err(format!("{what} assigns the parent field {}, which only create events assign", parent.name));
                }
            }
        }
        for s in &self.sites {
            if s.blocks && self.events[self.site_events[s.site_id as usize].0].subject.is_none() {
                return Err(format!("site {} blocks, but its event {} has no subject", s.site_id, s.event_name));
            }
        }
        for n in &self.enums {
            let used = self.events.iter().flat_map(|e| &e.fields).chain(self.objects.iter().flat_map(|o| &o.fields));
            if !used.into_iter().any(|f| f.enum_name.as_ref() == Some(&n.name)) {
                return Err(format!("the enum {} is used by no field", n.name));
            }
        }
        Ok(())
    }

    /// Checks a field of an event or an object type, described as `what`: not a reserved name, and its type with what
    /// it needs: a width from 1 to 64 bits, but none for an `Id`, which names a listed object type, and a listed enum
    /// for an `Enum`. Only an `Id` field has a role.
    fn check_field(&self, f: &FieldSchema, what: &str) -> std::result::Result<(), String> {
        if RESERVED_FIELD_NAMES.contains(&f.name.as_str()) {
            return Err(format!("{what} has a name every record already has ({})", RESERVED_FIELD_NAMES.join(", ")));
        }
        match (f.ty, f.width) {
            (FieldType::Id, None) => {}
            (FieldType::Id, Some(_)) => return Err(format!("{what} is an Id, which has no width")),
            (_, Some(1..=64)) => {}
            (_, _) => return Err(format!("{what} needs a width from 1 to 64 bits")),
        }
        match (f.ty, &f.object, &f.enum_name) {
            (FieldType::Id, Some(object), None) if self.object(object).is_some() => {}
            (FieldType::Id, _, _) => return Err(format!("{what} is an Id, which names a listed object type and no enum")),
            (FieldType::Enum, None, Some(name)) if self.enums.iter().any(|n| &n.name == name) => {}
            (FieldType::Enum, _, _) => return Err(format!("{what} is an Enum, which names a listed enum and no object type")),
            (_, None, None) => {}
            (_, _, _) => return Err(format!("{what} names an object type or an enum, which only an Id or an Enum does")),
        }
        if f.role.is_some() && f.ty != FieldType::Id {
            return Err(format!("{what} has a role, which only an Id field has"));
        }
        Ok(())
    }

    /// The event a site emits, as an index into `events`.
    pub fn site_event(&self, site_id: u32) -> Option<usize> {
        Some(self.site_events.get(site_id as usize)?.0)
    }

    /// Whether a site's records begin waits, as its `blocks` says; false for a site the manifest does not list.
    pub fn site_blocks(&self, site_id: u32) -> bool {
        self.site_events.get(site_id as usize).is_some_and(|&(_, blocks)| blocks)
    }

    /// The name of an enum's variant with this value.
    pub fn variant(&self, enum_name: &str, value: u64) -> Option<&str> {
        self.variants.get(enum_name)?.get(&value).map(String::as_str)
    }

    /// An object type, by its name.
    pub fn object(&self, name: &str) -> Option<&ObjectSchema> {
        self.objects.iter().find(|o| o.name == name)
    }

    /// The position of an event's field, in the manifest's order.
    pub fn field_index(&self, event: usize, field: &str) -> Option<usize> {
        self.events[event].fields.iter().position(|f| f.name == field)
    }
}
