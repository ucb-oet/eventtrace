//! The manifest, which the frontend writes at elaboration: each event with its subject, lifecycle, and fields, each
//! object type with its fields and their properties, each enum, and each site, marking those whose records begin
//! waits. A field naming the object one came from, aborted it, or blocks it has a role. A manifest older than object
//! types lists none.

use std::collections::HashMap;
use std::path::Path;

use indexmap::IndexMap;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{Error, Result};

/// The names every record already has, which no field of an event or an object type may take.
pub const RESERVED_FIELD_NAMES: [&str; 4] = ["cycle", "event_id", "site_id", "subject"];

/// A design's manifest as `load` reads it, with the hash and lookups that `load` derives from it.
#[derive(Debug, Deserialize)]
pub struct Manifest {
    pub events: Vec<EventSchema>,
    #[serde(default)]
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
    /// The event's name without its object type, as `stall` for `instruction.stall`.
    pub fn short_name(&self) -> &str {
        self.name.split_once('.').map_or(&self.name, |(_, short)| short)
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
    /// does not list, or has a field with a reserved name.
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
        let fields = manifest.events.iter().map(|e| (&e.name, &e.fields)).chain(manifest.objects.iter().map(|o| (&o.name, &o.fields)));
        for (owner, fields) in fields {
            if let Some(f) = fields.iter().find(|f| RESERVED_FIELD_NAMES.contains(&f.name.as_str())) {
                return Err(Error(format!(
                    "{}: {owner} has a field named {}, a name every record already has ({})",
                    path.display(),
                    f.name,
                    RESERVED_FIELD_NAMES.join(", ")
                )));
            }
        }
        manifest.variants = manifest
            .enums
            .iter()
            .map(|e| (e.name.clone(), e.values.iter().map(|(name, &value)| (value, name.clone())).collect()))
            .collect();
        Ok(manifest)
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

    /// An object type, if the manifest lists object types.
    pub fn object(&self, name: &str) -> Option<&ObjectSchema> {
        self.objects.iter().find(|o| o.name == name)
    }

    /// The position of an event's field, in the manifest's order.
    pub fn field_index(&self, event: usize, field: &str) -> Option<usize> {
        self.events[event].fields.iter().position(|f| f.name == field)
    }
}
