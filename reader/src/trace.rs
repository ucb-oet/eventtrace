//! Reading a trace, as docs/formats.md describes it: its header's checks, then each event with its fields decoded,
//! chunk by chunk. The stream is read as it arrives, so a trace may come through a pipe.

use std::fs::File;
use std::io::{BufReader, Cursor, ErrorKind, Read};
use std::path::Path;

use flate2::read::MultiGzDecoder;

use crate::manifest::{FieldSchema, FieldType, Manifest};
use crate::{Error, Result};

/// The version of the trace format that this reader knows.
pub const FORMAT_VERSION: u16 = 2;

/// The bytes a trace starts with.
const MAGIC: &[u8; 6] = b"UCBOET";

/// The header's length: the magic, the version, and the manifest's SHA-256.
const HEADER_BYTES: usize = 40;

/// A record's code for a cycle marker.
const CYCLE_CODE: u64 = 0;

/// The code of site 0's events; the codes between the marker's and this one are reserved.
const FIRST_SITE_CODE: u64 = 4;

/// One event of a trace, with its fields decoded.
#[derive(Debug, Clone)]
pub struct Event {
    pub cycle: u64,
    /// Events count from 0 through the trace.
    pub event_id: u64,
    pub site_id: u32,
    /// The event's schema, as an index into the manifest's events.
    pub event: usize,
    /// The ID of the event's subject, whose type the schema gives, if the schema gives it one.
    pub subject: Option<u64>,
    /// Each field's value in the schema's order, or None where the site left it Absent.
    pub values: Vec<Option<Value>>,
}

/// A field's value: a Bool, UInt, Enum, or Id is unsigned, and an SInt signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Value {
    Unsigned(u64),
    Signed(i64),
}

impl Value {
    /// The value of an unsigned field, or None for a signed one.
    pub fn unsigned(self) -> Option<u64> {
        match self {
            Value::Unsigned(v) => Some(v),
            Value::Signed(_) => None,
        }
    }
}

impl std::fmt::Display for Value {
    /// Writes the value as a decimal number.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Unsigned(v) => write!(f, "{v}"),
            Value::Signed(v) => write!(f, "{v}"),
        }
    }
}

impl Event {
    /// The value of a field, by name, if the event has the field and it is present.
    pub fn get(&self, manifest: &Manifest, field: &str) -> Option<Value> {
        self.values[manifest.field_index(self.event, field)?]
    }

    /// The fields the event has present, in the manifest's order, each with its schema.
    pub fn present_fields<'m>(&self, manifest: &'m Manifest) -> impl Iterator<Item = (&'m FieldSchema, Value)> {
        manifest.events[self.event].fields.iter().zip(&self.values).filter_map(|(f, v)| v.map(|v| (f, v)))
    }
}

/// The events of a trace, in order.
pub struct Events<'m, R> {
    manifest: &'m Manifest,
    name: String,
    input: BufReader<R>,
    /// The payload of the chunk being decoded, and the position of its next record.
    chunk: Vec<u8>,
    pos: usize,
    /// The cycle of the chunk's first events, and of the events being decoded.
    chunk_cycle: u64,
    cycle: u64,
    /// The last cycle of the chunks before, which the next chunk must follow.
    last_cycle: Option<u64>,
    /// Whether the chunk is shorter than its header says, because the trace ends inside it.
    cut: bool,
    /// Whether the events are over, after the end of the trace or an error.
    done: bool,
    next_id: u64,
}

impl<'m> Events<'m, Box<dyn Read>> {
    /// The events of the trace at `path`, which may be a file or a named pipe, and may be compressed with gzip or
    /// zstd as a whole.
    pub fn open(manifest: &'m Manifest, path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| Error(format!("cannot open {}: {e}", path.display())))?;
        let mut input = BufReader::new(file);
        // A pipe may deliver the first bytes one at a time.
        let mut magic = [0u8; 4];
        let mut size = 0;
        while size < magic.len() {
            let n = input.read(&mut magic[size..]).map_err(|e| Error(format!("cannot read {}: {e}", path.display())))?;
            if n == 0 {
                break;
            }
            size += n;
        }
        let input = Cursor::new(magic[..size].to_vec()).chain(input);
        let input: Box<dyn Read> = if size >= 2 && magic[..2] == [0x1f, 0x8b] {
            Box::new(MultiGzDecoder::new(input))
        } else if size == 4 && magic == [0x28, 0xb5, 0x2f, 0xfd] {
            let decoder = ruzstd::decoding::StreamingDecoder::new(input)
                .map_err(|e| Error(format!("cannot read {} as zstd: {e}", path.display())))?;
            Box::new(decoder)
        } else {
            Box::new(input)
        };
        Events::new(manifest, input, path.display().to_string())
    }
}

impl<'m, R: Read> Events<'m, R> {
    /// The events of the trace that `input` delivers; `name` names it in messages. Reads the header first, checking
    /// that the trace has this reader's format version and was written by the manifest's design.
    pub fn new(manifest: &'m Manifest, input: R, name: String) -> Result<Self> {
        let mut events = Events {
            manifest,
            name,
            input: BufReader::new(input),
            chunk: Vec::new(),
            pos: 0,
            chunk_cycle: 0,
            cycle: 0,
            last_cycle: None,
            cut: false,
            done: false,
            next_id: 0,
        };
        let mut header = [0u8; HEADER_BYTES];
        events.input.read_exact(&mut header).map_err(|e| events.read_error(e, "its header"))?;
        if &header[..6] != MAGIC {
            return Err(Error(format!("{} is not a trace: it does not start with UCBOET", events.name)));
        }
        let version = u16::from_le_bytes([header[6], header[7]]);
        if version != FORMAT_VERSION {
            return Err(Error(format!(
                "{} has format version {version}; this reader knows {FORMAT_VERSION}",
                events.name
            )));
        }
        let sha256: String = header[8..].iter().map(|b| format!("{b:02x}")).collect();
        if sha256 != manifest.sha256 {
            return Err(Error(format!("{} was written by a design with another manifest", events.name)));
        }
        Ok(events)
    }

    /// The error for a failed read: the trace ending inside `what`, or the read itself failing.
    fn read_error(&self, e: std::io::Error, what: &str) -> Error {
        if e.kind() == ErrorKind::UnexpectedEof {
            Error(format!("{} ends inside {what}", self.name))
        } else {
            Error(format!("cannot read {}: {e}", self.name))
        }
    }

    /// Reads the next chunk into `chunk`, or returns false at the end of the trace. A chunk the trace ends inside is
    /// kept as far as it goes, and marked cut.
    fn read_chunk(&mut self) -> Result<bool> {
        let mut header = [0u8; 12];
        let mut size = 0;
        while size < header.len() {
            let n = self.input.read(&mut header[size..]).map_err(|e| self.read_error(e, "a chunk's header"))?;
            if n == 0 {
                break;
            }
            size += n;
        }
        if size == 0 {
            return Ok(false);
        }
        if size < header.len() {
            return Err(Error(format!("{} is cut off: it ends inside a chunk's header", self.name)));
        }
        let first = u64::from_le_bytes(header[..8].try_into().unwrap());
        let length = u32::from_le_bytes(header[8..].try_into().unwrap()) as u64;
        if self.last_cycle.is_some_and(|last| first <= last) {
            return Err(Error(format!(
                "{}: a chunk starts at cycle {first}, which is not after cycle {}",
                self.name,
                self.last_cycle.unwrap()
            )));
        }
        self.chunk.clear();
        (&mut self.input).take(length).read_to_end(&mut self.chunk).map_err(|e| self.read_error(e, "a chunk"))?;
        self.cut = (self.chunk.len() as u64) < length;
        self.pos = 0;
        self.chunk_cycle = first;
        self.cycle = first;
        if self.chunk.is_empty() {
            return Err(if self.cut {
                Error(format!("{} is cut off in the chunk at cycle {first}", self.name))
            } else {
                Error(format!("{}: the chunk at cycle {first} holds no events", self.name))
            });
        }
        if self.chunk[0] as u64 == CYCLE_CODE {
            return Err(Error(format!("{}: the chunk at cycle {first} starts with a cycle marker", self.name)));
        }
        Ok(true)
    }

    /// The next varint of the chunk, or an error naming `what` if the chunk ends inside it.
    fn varint(&mut self, what: &str) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let Some(&byte) = self.chunk.get(self.pos) else {
                return Err(if self.cut {
                    Error(format!("{} is cut off in the chunk at cycle {}", self.name, self.chunk_cycle))
                } else {
                    Error(format!("{}: the chunk at cycle {} ends inside {what}", self.name, self.chunk_cycle))
                });
            };
            self.pos += 1;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(Error(format!("{}: {what} at cycle {} is longer than 64 bits", self.name, self.cycle)))
    }

    /// Decodes the event of site `site_id`, after its code, by its site's schema, and numbers it. Fails for a site the
    /// manifest does not list, or for values that do not fit their fields.
    fn decode(&mut self, site_id: u32) -> Result<Event> {
        let manifest = self.manifest;
        let event = manifest.site_event(site_id).ok_or_else(|| {
            Error(format!("{}: cycle {} has an event from site {site_id}, which the manifest does not list", self.name, self.cycle))
        })?;
        let schema = &manifest.events[event];
        let subject = match schema.subject {
            Some(_) => Some(self.varint("an event's subject")?),
            None => None,
        };
        let optional = schema.fields.iter().filter(|f| f.optional).count();
        let absent = if optional > 0 { self.varint("an event's absent mask")? } else { 0 };
        if optional < 64 && absent >> optional != 0 {
            return Err(Error(format!(
                "{}: an event of {} at cycle {} marks absent more than its {optional} optional fields",
                self.name, schema.name, self.cycle
            )));
        }
        let mut values = Vec::with_capacity(schema.fields.len());
        let mut j = 0;
        for field in &schema.fields {
            if field.optional {
                j += 1;
                if absent >> (j - 1) & 1 == 1 {
                    values.push(None);
                    continue;
                }
            }
            let v = self.varint("an event's value")?;
            values.push(Some(self.value(field, v, &schema.name)?));
        }
        let event_id = self.next_id;
        self.next_id += 1;
        Ok(Event { cycle: self.cycle, event_id, site_id, event, subject, values })
    }

    /// The value of `field` that the trace encodes as `v`, checking that it fits the field's width. An SInt is
    /// ZigZag-encoded.
    fn value(&self, field: &FieldSchema, v: u64, event: &str) -> Result<Value> {
        let width = field.width.unwrap_or(64).min(64);
        let value = if field.ty == FieldType::SInt {
            let s = (v >> 1) as i64 ^ -((v & 1) as i64);
            let fits = width == 64 || (-(1i64 << (width - 1))..(1i64 << (width - 1))).contains(&s);
            fits.then_some(Value::Signed(s))
        } else {
            (width == 64 || v >> width == 0).then_some(Value::Unsigned(v))
        };
        value.ok_or_else(|| {
            Error(format!(
                "{}: field {} of an event of {event} at cycle {} does not fit its {width} bits",
                self.name, field.name, self.cycle
            ))
        })
    }

    /// The next event, reading chunks and following cycle markers as needed; None at the end of the trace.
    fn advance(&mut self) -> Result<Option<Event>> {
        loop {
            if self.pos >= self.chunk.len() {
                if self.cut {
                    return Err(Error(format!("{} is cut off in the chunk at cycle {}", self.name, self.chunk_cycle)));
                }
                if !self.chunk.is_empty() {
                    self.last_cycle = Some(self.cycle);
                }
                if !self.read_chunk()? {
                    return Ok(None);
                }
            }
            let code = self.varint("a record's code")?;
            if code == CYCLE_CODE {
                let delta = self.varint("a cycle marker")?;
                if delta == 0 {
                    return Err(Error(format!("{}: a cycle marker after cycle {} does not advance", self.name, self.cycle)));
                }
                self.cycle = self.cycle.checked_add(delta).ok_or_else(|| {
                    Error(format!("{}: a cycle marker after cycle {} passes the last cycle", self.name, self.cycle))
                })?;
                continue;
            }
            if code < FIRST_SITE_CODE {
                return Err(Error(format!("{}: cycle {} has a record with the reserved code {code}", self.name, self.cycle)));
            }
            let site = u32::try_from(code - FIRST_SITE_CODE).map_err(|_| {
                Error(format!("{}: cycle {} has an event from site {}, beyond any site", self.name, self.cycle, code - FIRST_SITE_CODE))
            })?;
            return self.decode(site).map(Some);
        }
    }
}

impl<R: Read> Iterator for Events<'_, R> {
    type Item = Result<Event>;

    /// The next event, or an error, after which there are none; None at the end of the trace.
    fn next(&mut self) -> Option<Result<Event>> {
        if self.done {
            return None;
        }
        let next = self.advance();
        if !matches!(next, Ok(Some(_))) {
            self.done = true;
        }
        next.transpose()
    }
}
