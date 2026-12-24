//! Reading a trace, as docs/formats.md describes it: its header's checks, then each record, chunk by chunk: each event
//! with its fields decoded and its subject checked against the objects' lives, each wait's end naming the event that
//! began it, and the trace's last cycle when a final empty chunk gives it. The stream is read as it arrives, so a
//! trace may come through a pipe.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, ErrorKind, Read};
use std::path::Path;

use flate2::read::MultiGzDecoder;

use crate::manifest::{EventSchema, FieldSchema, FieldType, Lifecycle, Manifest};
use crate::{Error, Result};

/// The version of the trace format that this reader knows.
pub const FORMAT_VERSION: u16 = 4;

/// The last valid cycle, 2^64 − 2, so that the cycle after any event's, where its effects hold, is a cycle too.
pub const LAST_CYCLE: u64 = u64::MAX - 1;

/// The bytes a trace starts with.
const MAGIC: &[u8; 6] = b"UCBOET";

/// The header's length: the magic, the version, and the manifest's SHA-256.
const HEADER_BYTES: usize = 40;

/// A record's code for a cycle marker.
const CYCLE_CODE: u64 = 0;

/// A record's code for the end of a wait.
const END_CODE: u64 = 1;

/// The code of site 0's events; the codes between the end's and this one are reserved.
const FIRST_SITE_CODE: u64 = 4;

/// One record of a trace, as `Events` gives it.
#[derive(Debug, Clone)]
pub enum Record {
    /// An event.
    Event(Event),
    /// The end of a wait, which an event from a blocking site began.
    End(End),
    /// The trace's last cycle, which a final empty chunk gives when it is after the cycle of the last record.
    LastCycle(u64),
}

impl Record {
    /// The record's cycle.
    pub fn cycle(&self) -> u64 {
        match self {
            Record::Event(e) => e.cycle,
            Record::End(end) => end.cycle,
            Record::LastCycle(cycle) => *cycle,
        }
    }
}

/// The end of a wait: from its cycle on, the wait no longer holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct End {
    pub cycle: u64,
    /// The event that began the wait, by its number in the trace.
    pub begin: u64,
}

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

/// The records of a trace, in order.
pub struct Events<'m, R> {
    manifest: &'m Manifest,
    name: String,
    input: BufReader<R>,
    /// The payload of the chunk being decoded, and the position of its next record.
    chunk: Vec<u8>,
    pos: usize,
    /// The cycle of the chunk's first records, and of the records being decoded.
    chunk_cycle: u64,
    cycle: u64,
    /// The last cycle of the chunks before, which the next chunk must follow.
    last_cycle: Option<u64>,
    /// Whether the chunk is shorter than its header says, because the trace ends inside it.
    cut: bool,
    /// Whether the records are over, after the end of the trace or an error.
    done: bool,
    next_id: u64,
    /// Whether the cycle being decoded has had an event, after which no end may come in it.
    cycle_has_event: bool,
    /// The waits still open, by the number of the event that began each, with that event's subject; and the open
    /// waits of each subject, which its end closes.
    open: HashMap<u64, (&'m str, u64)>,
    waiting: HashMap<(&'m str, u64), HashSet<u64>>,
    /// The subjects that an event of the cycle being decoded ends, whose lives and waits end with the cycle.
    ending: Vec<(&'m str, u64)>,
    /// The live objects, each with the cycle of its create event, and each object type's latest ID created.
    live: HashMap<(&'m str, u64), u64>,
    latest: HashMap<&'m str, u64>,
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
            cycle_has_event: false,
            open: HashMap::new(),
            waiting: HashMap::new(),
            ending: Vec::new(),
            live: HashMap::new(),
            latest: HashMap::new(),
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

    /// Reads the next chunk into `chunk`, or says that the trace ended, after its last chunk or at a final empty one.
    /// A chunk the trace ends inside is kept as far as it goes, and marked cut.
    fn read_chunk(&mut self) -> Result<Chunk> {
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
            return Ok(Chunk::Finished);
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
        if first > LAST_CYCLE {
            return Err(Error(format!(
                "{}: a chunk starts at cycle {first}, past the last valid cycle, {LAST_CYCLE}",
                self.name
            )));
        }
        self.chunk.clear();
        (&mut self.input).take(length).read_to_end(&mut self.chunk).map_err(|e| self.read_error(e, "a chunk"))?;
        self.cut = (self.chunk.len() as u64) < length;
        self.pos = 0;
        self.chunk_cycle = first;
        self.cycle = first;
        self.next_cycle();
        if length == 0 {
            let more = match self.input.fill_buf() {
                Ok(rest) => !rest.is_empty(),
                Err(e) => return Err(self.read_error(e, "a chunk")),
            };
            if more {
                return Err(Error(format!("{}: the empty chunk at cycle {first} is not the last", self.name)));
            }
            return Ok(Chunk::Last(first));
        }
        if self.chunk.is_empty() {
            return Err(Error(format!("{} is cut off in the chunk at cycle {first}", self.name)));
        }
        if self.chunk[0] as u64 == CYCLE_CODE {
            return Err(Error(format!("{}: the chunk at cycle {first} starts with a cycle marker", self.name)));
        }
        Ok(Chunk::Records)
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
            // The 10th byte holds only bit 63, so any higher bit in it, or a byte after it, passes 64 bits.
            if shift == 63 && byte > 1 {
                break;
            }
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
        if let (Some(object), Some(id)) = (schema.subject.as_deref(), subject) {
            self.check_life(schema, object, id)?;
        }
        let event_id = self.next_id;
        self.next_id += 1;
        self.cycle_has_event = true;
        if let (Some(object), Some(id)) = (schema.subject.as_deref(), subject) {
            // A blocking site's record begins a wait, and an ending event ends its subject's waits after this cycle.
            if manifest.site_blocks(site_id) {
                self.open.insert(event_id, (object, id));
                self.waiting.entry((object, id)).or_default().insert(event_id);
            }
            if schema.lifecycle.is_some_and(|l| l.ends()) {
                self.ending.push((object, id));
            }
        }
        Ok(Event { cycle: self.cycle, event_id, site_id, event, subject, values })
    }

    /// Checks an event of `schema` at the cycle being decoded against its subject, `object`#`id`, as docs/formats.md's
    /// objects' lives require: a create's ID is above every earlier one of its type, and any other event's subject is
    /// live, created in an earlier cycle and not ended before this one. Records a create's subject as live.
    fn check_life(&mut self, schema: &EventSchema, object: &'m str, id: u64) -> Result<()> {
        if schema.lifecycle == Some(Lifecycle::Create) {
            if let Some(&latest) = self.latest.get(object)
                && id <= latest
            {
                return Err(Error(format!(
                    "{}: {} at cycle {} creates {object}#{id}, which is not above {object}#{latest}, the latest {object} \
                     created",
                    self.name, schema.name, self.cycle
                )));
            }
            self.latest.insert(object, id);
            self.live.insert((object, id), self.cycle);
            return Ok(());
        }
        match self.live.get(&(object, id)) {
            Some(&created) if created < self.cycle => Ok(()),
            Some(_) => Err(Error(format!(
                "{}: {} at cycle {} names {object}#{id}, created in that cycle, which exists only from the next",
                self.name, schema.name, self.cycle
            ))),
            None => Err(Error(format!(
                "{}: {} at cycle {} names {object}#{id}, which is not live: the trace never created it, or it ended \
                 before that cycle",
                self.name, schema.name, self.cycle
            ))),
        }
    }

    /// Starts decoding a later cycle: the lives and waits of the subjects that the cycle before ended are over.
    fn next_cycle(&mut self) {
        self.cycle_has_event = false;
        for subject in self.ending.drain(..) {
            self.live.remove(&subject);
            for begin in self.waiting.remove(&subject).unwrap_or_default() {
                self.open.remove(&begin);
            }
        }
    }

    /// Decodes an end record, after its code: the distance back to the event that began its wait. Fails unless that
    /// event began a wait still open, or when an event of its cycle came before it.
    fn end(&mut self) -> Result<End> {
        let distance = self.varint("an end's distance")?;
        if self.cycle_has_event {
            return Err(Error(format!("{}: an end at cycle {} comes after an event of its cycle", self.name, self.cycle)));
        }
        if distance == 0 || distance > self.next_id {
            return Err(Error(format!(
                "{}: an end at cycle {} goes back {distance} events, but {} came before it",
                self.name, self.cycle, self.next_id
            )));
        }
        let begin = self.next_id - distance;
        let Some(subject) = self.open.remove(&begin) else {
            return Err(Error(format!(
                "{}: an end at cycle {} names event {begin}, which began no wait still open",
                self.name, self.cycle
            )));
        };
        if let Some(waits) = self.waiting.get_mut(&subject) {
            waits.remove(&begin);
            if waits.is_empty() {
                self.waiting.remove(&subject);
            }
        }
        Ok(End { cycle: self.cycle, begin })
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

    /// The next record, reading chunks and following cycle markers as needed; None at the end of the trace.
    fn advance(&mut self) -> Result<Option<Record>> {
        loop {
            if self.pos >= self.chunk.len() {
                if self.cut {
                    return Err(Error(format!("{} is cut off in the chunk at cycle {}", self.name, self.chunk_cycle)));
                }
                if !self.chunk.is_empty() {
                    self.last_cycle = Some(self.cycle);
                }
                match self.read_chunk()? {
                    Chunk::Records => {}
                    Chunk::Last(cycle) => {
                        self.chunk.clear();
                        self.done = true;
                        return Ok(Some(Record::LastCycle(cycle)));
                    }
                    Chunk::Finished => return Ok(None),
                }
            }
            let code = self.varint("a record's code")?;
            if code == CYCLE_CODE {
                let delta = self.varint("a cycle marker")?;
                if delta == 0 {
                    return Err(Error(format!("{}: a cycle marker after cycle {} does not advance", self.name, self.cycle)));
                }
                self.cycle = self.cycle.checked_add(delta).filter(|&c| c <= LAST_CYCLE).ok_or_else(|| {
                    Error(format!(
                        "{}: a cycle marker after cycle {} passes the last valid cycle, {LAST_CYCLE}",
                        self.name, self.cycle
                    ))
                })?;
                self.next_cycle();
                continue;
            }
            if code == END_CODE {
                return self.end().map(|end| Some(Record::End(end)));
            }
            if code < FIRST_SITE_CODE {
                return Err(Error(format!("{}: cycle {} has a record with the reserved code {code}", self.name, self.cycle)));
            }
            let site = u32::try_from(code - FIRST_SITE_CODE).map_err(|_| {
                Error(format!("{}: cycle {} has an event from site {}, beyond any site", self.name, self.cycle, code - FIRST_SITE_CODE))
            })?;
            return self.decode(site).map(|event| Some(Record::Event(event)));
        }
    }
}

/// What reading a chunk's header found: a chunk of records, the final empty chunk with the trace's last cycle, or the
/// end of the trace.
enum Chunk {
    Records,
    Last(u64),
    Finished,
}

impl<R: Read> Iterator for Events<'_, R> {
    type Item = Result<Record>;

    /// The next record, or an error, after which there are none; None at the end of the trace.
    fn next(&mut self) -> Option<Result<Record>> {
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
