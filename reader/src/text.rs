//! Events and field values as text, the same in every output, as docs/reader.md#text-output describes.

use std::fmt;
use std::io::{self, Write};

use crate::manifest::{FieldSchema, FieldType, Manifest};
use crate::trace::{Event, Value};

/// A field's value as text.
pub fn value<'m>(manifest: &'m Manifest, field: &'m FieldSchema, value: Value) -> impl fmt::Display + 'm {
    Text { manifest, field, value }
}

struct Text<'m> {
    manifest: &'m Manifest,
    field: &'m FieldSchema,
    value: Value,
}

impl fmt::Display for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let field = self.field;
        match (field.ty, self.value) {
            (FieldType::Enum, Value::Unsigned(v)) => {
                let enum_name = field.enum_name.as_deref().unwrap_or("");
                match self.manifest.variant(enum_name, v) {
                    Some(variant) => f.write_str(variant),
                    None => write!(f, "{enum_name}({v})"),
                }
            }
            (FieldType::Id, Value::Unsigned(v)) => write!(f, "{}#{v}", field.object.as_deref().unwrap_or("")),
            (FieldType::UInt, Value::Unsigned(v)) if field.width.unwrap_or(0) > 16 => {
                write!(f, "0x{v:0width$x}", width = (field.width.unwrap() as usize).div_ceil(4))
            }
            (_, value) => write!(f, "{value}"),
        }
    }
}

/// Writes an event as one line of the dump.
pub fn write_line(manifest: &Manifest, event: &Event, out: &mut impl Write) -> io::Result<()> {
    let schema = &manifest.events[event.event];
    write!(out, "eventtrace cycle={} event_id={} site_id={} {}", event.cycle, event.event_id, event.site_id, schema.name)?;
    if let (Some(object), Some(id)) = (&schema.subject, event.subject) {
        write!(out, " subject={object}#{id}")?;
    }
    for (field, v) in event.present_fields(manifest) {
        write!(out, " {}={}", field.name, value(manifest, field, v))?;
    }
    writeln!(out)
}

/// Writes the trace's last cycle, which a final empty chunk gives, as the dump's last line.
pub fn write_last(cycle: u64, out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "eventtrace cycle={cycle} last")
}

/// Writes the end of the wait that `begin` began, at cycle `cycle`, as one line of the dump.
pub fn write_end(manifest: &Manifest, cycle: u64, begin: &Event, out: &mut impl Write) -> io::Result<()> {
    let schema = &manifest.events[begin.event];
    write!(out, "eventtrace cycle={cycle} end begin_id={} {}", begin.event_id, schema.name)?;
    if let (Some(object), Some(id)) = (&schema.subject, begin.subject) {
        write!(out, " subject={object}#{id}")?;
    }
    writeln!(out)
}
