//! The writer: opens a trace and its manifest, holds each cycle's events until it may append them, and writes them in
//! chunks, following the timing rules of `docs/software/producers.md`. Also the handle that an events trait's handle
//! records through, and the writer a thread has enabled for `obj.et()`.

use std::any::TypeId;
use std::cell::{RefCell, RefMut};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use sha2::{Digest, Sha256};

use crate::decl::Declaration;
use crate::{Value, manifest};

/// The trace's magic, `UCBOET`.
const MAGIC: &[u8; 6] = b"UCBOET";
/// The trace format's version.
const VERSION: u16 = 2;
/// A record's code for a cycle marker.
const CYCLE_CODE: u64 = 0;
/// The code of site 0's events; codes 1 to 3 are reserved.
const FIRST_SITE_CODE: u64 = 4;

/// The handle that `#[events]` makes of a trait, as it implements this, so that a writer can register it and hand it
/// out. Models do not implement it themselves.
pub trait Declared: 'static {
    /// The events trait's declaration.
    const DECLARATION: &'static Declaration;
    /// The handle recording through `handle`.
    fn bind(handle: Handle) -> Self;
}

/// Opens a trace: names its path, the design, and every events trait whose events the model records, under a scope.
pub struct Builder {
    path: PathBuf,
    design: String,
    registered: Vec<Registration>,
    ordered: bool,
    coalesce_blocking: bool,
    chunk_bytes: usize,
    windowed: bool,
}

/// One events trait registered under one scope: its events' sites start at `base`.
#[derive(Clone)]
pub(crate) struct Registration {
    pub(crate) type_id: TypeId,
    pub(crate) scope: String,
    pub(crate) decl: &'static Declaration,
    pub(crate) base: u32,
}

impl Builder {
    /// Registers `E`, an events trait's handle, under `scope`, a name for where in the model its events are recorded,
    /// such as `"core"`. Each of its events gets a site in that scope. One trait may be registered under several
    /// scopes.
    pub fn register<E: Declared>(mut self, scope: &str) -> Self {
        let base = self.registered.iter().map(|r| r.decl.events.len() as u32).sum();
        self.registered.push(Registration {
            type_id: TypeId::of::<E>(),
            scope: scope.to_owned(),
            decl: E::DECLARATION,
            base,
        });
        self
    }

    /// Makes the writer unordered: recording never advances it, and the model calls `Writer::advance`.
    pub fn unordered(mut self) -> Self {
        self.ordered = false;
        self
    }

    /// Makes the writer leave out a blocking event identical to one recorded in its own cycle or the cycle before, so
    /// that the model may record a wait in every cycle it holds.
    pub fn coalesce_blocking(mut self) -> Self {
        self.coalesce_blocking = true;
        self
    }

    /// Sets the size at which a chunk is written, 1 MiB by default.
    pub fn chunk_bytes(mut self, bytes: usize) -> Self {
        self.chunk_bytes = bytes.max(1);
        self
    }

    /// Starts the writer with its recording window closed: it writes nothing until the model calls
    /// `Writer::start_window`. Without it, the window is open from the first cycle.
    pub fn windowed(mut self) -> Self {
        self.windowed = true;
        self
    }

    /// Writes the manifest beside the trace, as `<design>.eventtrace.json`, creating the trace's folder if missing,
    /// and opens the trace, which is plain ETBF. Fails for a declaration the manifest cannot hold, for a design name
    /// that is no file name, for a trace path ending in `.gz` or `.zst`, and for an I/O error.
    pub fn open(self) -> Result<Writer, OpenError> {
        if self.design.is_empty() || self.design.contains('/') {
            return Err(OpenError::Declaration(format!(
                "design {:?} must name a file, without a /",
                self.design
            )));
        }
        if self.path.extension().is_some_and(|e| e == "gz" || e == "zst") {
            return Err(OpenError::Declaration(format!(
                "{}: the writer writes plain ETBF; compress the trace afterwards, or through a named pipe, instead",
                self.path.display()
            )));
        }
        let folder = self.path.parent().unwrap_or(Path::new("")).to_path_buf();
        let manifest_path = folder.join(format!("{}.eventtrace.json", self.design));
        let absolute = |p: &Path| std::path::absolute(p).map_err(OpenError::Io);
        if absolute(&manifest_path)? == absolute(&self.path)? {
            return Err(OpenError::Declaration(
                "the trace and the manifest paths must differ".into(),
            ));
        }
        let text = manifest::build(&self.registered).map_err(OpenError::Declaration)?;
        if !folder.as_os_str().is_empty() {
            std::fs::create_dir_all(&folder).map_err(OpenError::Io)?;
        }
        std::fs::write(&manifest_path, &text).map_err(OpenError::Io)?;
        let mut out = BufWriter::new(File::create(&self.path).map_err(OpenError::Io)?);
        out.write_all(MAGIC).map_err(OpenError::Io)?;
        out.write_all(&VERSION.to_le_bytes()).map_err(OpenError::Io)?;
        out.write_all(&Sha256::digest(text.as_bytes())).map_err(OpenError::Io)?;
        let site_names = self
            .registered
            .iter()
            .flat_map(|r| r.decl.events.iter().map(move |e| format!("{}.{}", r.decl.name, e.name)))
            .collect::<Vec<_>>();
        // Each blocking site's event, numbered by its first site, so that sites of one event in several scopes match.
        let mut first_sites = HashMap::new();
        let blocking_events = if self.coalesce_blocking {
            self.registered
                .iter()
                .flat_map(|r| r.decl.events.iter())
                .zip(&site_names)
                .enumerate()
                .map(|(site, (event, name))| {
                    let first = *first_sites.entry(name.as_str()).or_insert(site as u32);
                    event.blocks.then_some(first)
                })
                .collect()
        } else {
            Vec::new()
        };
        let inner = Inner {
            out: Some(out),
            error: None,
            failed: false,
            ordered: self.ordered,
            waterline: 0,
            latest: None,
            pending: BTreeMap::new(),
            spare: Vec::new(),
            chunk: Vec::new(),
            chunk_cycle: None,
            chunk_last: 0,
            chunk_bytes: self.chunk_bytes,
            window_start: if self.windowed { None } else { Some(0) },
            window_stop: None,
            closed: false,
            scratch: Vec::new(),
            registered: self.registered,
            site_names,
            blocking_events,
            blocking: HashSet::new(),
            blocking_seen: HashSet::new(),
            blocking_cycle: None,
        };
        Ok(Writer {
            shared: Rc::new(RefCell::new(inner)),
            manifest_path,
        })
    }
}

/// Why a writer did not open.
#[derive(Debug)]
pub enum OpenError {
    /// A declaration the manifest cannot hold, or a design name that is no file name: what is wrong.
    Declaration(String),
    /// Writing the manifest or creating the trace failed.
    Io(io::Error),
}

impl fmt::Display for OpenError {
    /// Writes what is wrong.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::Declaration(message) => write!(f, "cannot open the EventTrace writer: {message}"),
            OpenError::Io(e) => write!(f, "cannot open the EventTrace writer: {e}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// An open trace. Handles taken from it, and `obj.et()` while it is enabled, record into it. Dropping the last of
/// them without `close` closes the trace and ignores write errors.
pub struct Writer {
    shared: Rc<RefCell<Inner>>,
    manifest_path: PathBuf,
}

impl Writer {
    /// Starts opening a trace at `path`, for the design `design`, which names its manifest.
    pub fn builder(path: impl AsRef<Path>, design: &str) -> Builder {
        Builder {
            path: path.as_ref().to_path_buf(),
            design: design.to_owned(),
            registered: Vec::new(),
            ordered: true,
            coalesce_blocking: false,
            chunk_bytes: 1 << 20,
            windowed: false,
        }
    }

    /// A handle that records `E`'s events at its sites in `scope`. Panics if `E` was not registered under `scope`.
    pub fn events<E: Declared>(&self, scope: &str) -> E {
        let base = self.shared.borrow().base(TypeId::of::<E>(), Some(scope));
        let Some(base) = base else {
            panic!("{} was not registered under the scope {scope:?}", E::DECLARATION.name)
        };
        E::bind(Handle(Some((self.shared.clone(), base))))
    }

    /// Turns tracing on for this thread: `obj.et()` records through this writer until `disable`, `close`, or the
    /// writer is dropped. Panics if another writer is enabled on the thread.
    pub fn enable(&self) {
        ENABLED.with_borrow_mut(|enabled| {
            if let Some(other) = enabled.as_ref().and_then(Weak::upgrade)
                && !Rc::ptr_eq(&other, &self.shared)
            {
                panic!("another EventTrace writer is already enabled on this thread");
            }
            *enabled = Some(Rc::downgrade(&self.shared));
        });
    }

    /// Turns tracing off for this thread, if this writer is the one enabled.
    pub fn disable(&self) {
        disable(&self.shared);
    }

    /// Says that no event will be recorded before `cycle`, and appends the cycles before it (rule 2). Panics for a
    /// cycle before the last one given, or after `close`.
    pub fn advance(&self, cycle: u64) {
        let mut inner = self.shared.borrow_mut();
        inner.check_open();
        if cycle < inner.waterline {
            panic!("advance({cycle}) after advance({})", inner.waterline);
        }
        inner.advance_to(cycle);
    }

    /// Opens the recording window at `cycle`, the first cycle it writes. Only a writer opened `.windowed()` starts
    /// with its window closed, and the window opens once. Panics for a writer that is not windowed, a second start, a
    /// start after the window stopped, a cycle before the waterline, which may already be written, or after `close`.
    pub fn start_window(&self, cycle: u64) {
        let mut inner = self.shared.borrow_mut();
        inner.check_window_cycle("start_window", cycle);
        if inner.window_stop.is_some() {
            panic!("start_window(): the window has stopped, and never opens again");
        }
        if inner.window_start.is_some() {
            panic!("start_window(): the window is already open");
        }
        inner.window_start = Some(cycle);
    }

    /// Closes the recording window after `cycle`, the last cycle it writes; the window never opens again. Panics for a
    /// window that has not started or has stopped, a cycle before the window's start or before the waterline, which
    /// may already be written, or after `close`.
    pub fn stop_window(&self, cycle: u64) {
        let mut inner = self.shared.borrow_mut();
        inner.check_window_cycle("stop_window", cycle);
        if inner.window_stop.is_some() {
            panic!("stop_window(): the window has already stopped");
        }
        let Some(start) = inner.window_start else {
            panic!("stop_window(): the window has not started")
        };
        if cycle < start {
            panic!("stop_window({cycle}) is before the window's start, cycle {start}");
        }
        inner.window_stop = Some(cycle);
    }

    /// Writes the chunks of the cycles already appended (rule 6). Returns the run's first write error, if any.
    pub fn flush(&self) -> io::Result<()> {
        self.shared.borrow_mut().flush()
    }

    /// Appends every cycle held, writes the last chunk, and closes the trace (rule 7); also turns tracing off for this
    /// thread. Returns the run's first write error, if any. A second call does nothing.
    pub fn close(&self) -> io::Result<()> {
        disable(&self.shared);
        self.shared.borrow_mut().close()
    }

    /// Where the manifest was written.
    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }
}

/// Turns tracing off for this thread, if `shared` is the writer enabled.
fn disable(shared: &Rc<RefCell<Inner>>) {
    ENABLED.with_borrow_mut(|enabled| {
        if enabled.as_ref().is_some_and(|weak| weak.as_ptr() == Rc::as_ptr(shared)) {
            *enabled = None;
        }
    });
}

thread_local! {
    /// The writer `Writer::enable` turned on for this thread. Weak, so that it never keeps a writer open.
    static ENABLED: RefCell<Option<Weak<RefCell<Inner>>>> = const { RefCell::new(None) };
}

/// The handle `E` records through for `obj.et()`: the enabled writer's, at `E`'s sites in `scope`, or in its one scope
/// when `scope` is `None`. Records nothing when no writer is enabled on the thread. Panics if `E` is registered under
/// several scopes and none is given, or if the enabled writer did not register `E` (under `scope`).
pub fn enabled<E: Declared>(scope: Option<&str>) -> Handle {
    let Some(shared) = ENABLED.with_borrow(|enabled| enabled.as_ref().and_then(Weak::upgrade)) else {
        return Handle(None);
    };
    let base = shared.borrow().base(TypeId::of::<E>(), scope);
    let Some(base) = base else {
        panic!(
            "the enabled EventTrace writer did not register {} under {}",
            E::DECLARATION.name,
            scope.map_or("any scope".to_owned(), |s| format!("{s:?}"))
        )
    };
    Handle(Some((shared, base)))
}

/// Where an events trait's handle records: a writer and its first site, or nothing, for a handle that records nothing.
#[derive(Clone, Default)]
pub struct Handle(Option<(Rc<RefCell<Inner>>, u32)>);

impl Handle {
    /// Starts recording the trait's event `event`, by its index in the declaration, at `cycle`. Returns `None` for a
    /// handle that records nothing. Panics for a cycle before the waterline, or after `close`.
    pub fn record(&self, event: u32, cycle: u64) -> Option<Record<'_>> {
        let (shared, base) = self.0.as_ref()?;
        let site = base + event;
        let mut inner = shared.borrow_mut();
        inner.check_open();
        if cycle < inner.waterline {
            let name = &inner.site_names[site as usize];
            if inner.ordered {
                panic!(
                    "{name}: cycle {cycle} is before cycle {}, the last event's",
                    inner.waterline
                );
            }
            panic!(
                "{name}: cycle {cycle} is before cycle {}, which advance() was given",
                inner.waterline
            );
        }
        inner.scratch.clear();
        varint(&mut inner.scratch, u64::from(site) + FIRST_SITE_CODE);
        Some(Record { inner, site, cycle })
    }
}

/// One event being recorded: its encoding grows in the writer's scratch buffer, and only `finish` hands it to the
/// writer, so a panic part way leaves the trace as it was.
pub struct Record<'a> {
    inner: RefMut<'a, Inner>,
    site: u32,
    cycle: u64,
}

/// The checks of each event against its declaration, which debug builds make and release builds skip.
impl Record<'_> {
    /// Encodes the subject's ID. In debug builds, panics if it does not fit `width` bits, the width of its object
    /// type's IDs.
    pub fn subject(&mut self, id: u64, width: u32) {
        if cfg!(debug_assertions) && width < 64 && id >> width != 0 {
            let event = &self.inner.site_names[self.site as usize];
            panic!("{event}: the subject's ID {id} does not fit its {width} bits");
        }
        varint(&mut self.inner.scratch, id);
    }

    /// Encodes the mask of the event's absent optional fields: bit j for its j-th optional field.
    pub fn absent(&mut self, mask: u64) {
        varint(&mut self.inner.scratch, mask);
    }

    /// Encodes a field's value. In debug builds, panics if it does not fit `width` bits; release builds encode it
    /// whole, and a value too wide makes a trace the reader refuses.
    pub fn field<V: Value + ?Sized>(&mut self, value: &V, width: u32, name: &str) {
        let checked = if cfg!(debug_assertions) { width } else { 64 };
        let Some(encoded) = value.encode(checked) else {
            let event = &self.inner.site_names[self.site as usize];
            panic!("{event}: {name} does not fit its {width} bits");
        };
        varint(&mut self.inner.scratch, encoded);
    }

    /// Hands the event to the writer, which an ordered writer first advances to its cycle.
    pub fn finish(mut self) {
        let (site, cycle) = (self.site, self.cycle);
        self.inner.commit(site, cycle);
    }
}

/// The writer's state, shared by the `Writer` and every handle.
struct Inner {
    /// The trace; `None` once closed.
    out: Option<BufWriter<File>>,
    /// The run's first write error, until `flush` or `close` returns it.
    error: Option<io::Error>,
    /// Whether a write failed; nothing more is written after it.
    failed: bool,
    ordered: bool,
    /// No event may be recorded before this cycle.
    waterline: u64,
    /// An ordered writer's one held cycle, and its events.
    latest: Option<(u64, CycleEvents)>,
    /// An unordered writer's held cycles, by cycle.
    pending: BTreeMap<u64, CycleEvents>,
    /// Emptied cycle buffers, for reuse.
    spare: Vec<CycleEvents>,
    /// The chunk being built: complete cycles, after the first with a cycle marker.
    chunk: Vec<u8>,
    chunk_cycle: Option<u64>,
    chunk_last: u64,
    chunk_bytes: usize,
    /// The recording window's first cycle, once the model gives it; 0 for a writer that is not windowed.
    window_start: Option<u64>,
    /// The recording window's last cycle, once the model gives it.
    window_stop: Option<u64>,
    closed: bool,
    /// The event being recorded.
    scratch: Vec<u8>,
    registered: Vec<Registration>,
    /// Each site's event name, as `instruction.fetch`, for messages.
    site_names: Vec<String>,
    /// For a coalescing writer, each blocking site's event, numbered by its first site, and `None` for other sites;
    /// empty for a writer that does not coalesce.
    blocking_events: Vec<Option<u32>>,
    /// The keys of the blocking records of `blocking_cycle`, the last cycle appended: each one's event, and its
    /// encoding after the site's code.
    blocking: HashSet<(u32, Vec<u8>)>,
    /// The keys of the cycle being appended, kept to reuse its allocation.
    blocking_seen: HashSet<(u32, Vec<u8>)>,
    blocking_cycle: Option<u64>,
}

/// One cycle's events: their encodings back to back, and each one's site and place.
#[derive(Default)]
struct CycleEvents {
    bytes: Vec<u8>,
    events: Vec<(u32, u32, u32)>,
}

impl Inner {
    /// The first site of `type_id` in `scope`, or in its one scope when `scope` is `None`. Panics if it is
    /// registered under several scopes and none is given.
    fn base(&self, type_id: TypeId, scope: Option<&str>) -> Option<u32> {
        let mut found = self.registered.iter().filter(|r| r.type_id == type_id);
        match scope {
            Some(scope) => found.find(|r| r.scope == scope).map(|r| r.base),
            None => {
                let first = found.next()?;
                if found.next().is_some() {
                    panic!(
                        "{} is registered under several scopes; name one with et_in(scope)",
                        first.decl.name
                    );
                }
                Some(first.base)
            }
        }
    }

    /// Panics if the writer is closed.
    fn check_open(&self) {
        if self.closed {
            panic!("the EventTrace writer is closed");
        }
    }

    /// Panics if the writer is closed, or if `cycle`, given to `call`, is before the waterline, so that the writer
    /// may already have written it.
    fn check_window_cycle(&self, call: &str, cycle: u64) {
        self.check_open();
        if cycle < self.waterline {
            panic!("{call}({cycle}) is before cycle {}, which the writer may have written", self.waterline);
        }
    }

    /// Takes the scratch buffer's event, at `site` and `cycle`. An ordered writer holds one cycle, `latest`, and first
    /// advances to the event's cycle when it is a later one; an unordered writer holds its cycles in `pending`.
    fn commit(&mut self, site: u32, cycle: u64) {
        let held = if self.ordered {
            if self.latest.as_ref().is_none_or(|(c, _)| *c != cycle) {
                self.advance_to(cycle);
                let fresh = self.spare.pop().unwrap_or_default();
                self.latest = Some((cycle, fresh));
            }
            &mut self.latest.as_mut().expect("the event's cycle is held").1
        } else {
            let spare = &mut self.spare;
            self.pending
                .entry(cycle)
                .or_insert_with(|| spare.pop().unwrap_or_default())
        };
        let start = held.bytes.len() as u32;
        held.bytes.extend_from_slice(&self.scratch);
        held.events.push((site, start, self.scratch.len() as u32));
    }

    /// Appends the cycles held before `cycle`, in order, and moves the waterline to it.
    fn advance_to(&mut self, cycle: u64) {
        if self.latest.as_ref().is_some_and(|(c, _)| *c < cycle) {
            let (c, events) = self.latest.take().expect("checked");
            self.append(c, events);
        }
        while let Some(entry) = self.pending.first_entry() {
            if *entry.key() >= cycle {
                break;
            }
            let (c, events) = entry.remove_entry();
            self.append(c, events);
        }
        self.waterline = self.waterline.max(cycle);
    }

    /// Appends one cycle's events, in site order and one site's in recording order, to the chunk, if the recording
    /// window holds the cycle, and writes the chunk once it reaches its size. A coalescing writer first leaves out
    /// repeated blocking records, only within the window, so it starts afresh at the window's first cycle, and appends
    /// nothing for a cycle left with none. Once the window's last cycle is reached, its chunk is written at once. A
    /// cycle that would make the chunk's payload pass 4 GiB, the most its header can give, ends the trace after the
    /// chunk of the cycles before it, as a write error does.
    fn append(&mut self, cycle: u64, mut held: CycleEvents) {
        let holds = self.window_start.is_some_and(|start| start <= cycle)
            && self.window_stop.is_none_or(|stop| cycle <= stop);
        let last = self.window_stop.is_some_and(|stop| cycle >= stop);
        if !holds {
            held.bytes.clear();
            held.events.clear();
            self.spare.push(held);
            if last {
                self.write_chunk();
            }
            return;
        }
        // Recorded in site order already, the encodings are back to back in the trace's order.
        let in_order = held.events.is_sorted_by_key(|&(site, _, _)| site);
        if !in_order {
            held.events.sort_by_key(|&(site, _, _)| site);
        }
        let recorded = held.events.len();
        self.coalesce(cycle, &mut held);
        let marker = self.chunk_cycle.map_or(0, |_| 1 + varint_len(cycle - self.chunk_last));
        let bytes: usize = held.events.iter().map(|&(_, _, len)| len as usize).sum();
        if self.chunk.len() + marker + bytes > u32::MAX as usize {
            self.write_chunk();
            self.fail(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("cycle {cycle} would make a chunk's payload pass 4 GiB, the most a chunk holds"),
            ));
            held.events.clear();
        }
        if !held.events.is_empty() {
            match self.chunk_cycle {
                None => self.chunk_cycle = Some(cycle),
                Some(_) => {
                    varint(&mut self.chunk, CYCLE_CODE);
                    varint(&mut self.chunk, cycle - self.chunk_last);
                }
            }
            self.chunk_last = cycle;
            if in_order && held.events.len() == recorded {
                self.chunk.extend_from_slice(&held.bytes);
            } else {
                for &(_, start, len) in &held.events {
                    self.chunk
                        .extend_from_slice(&held.bytes[start as usize..(start + len) as usize]);
                }
            }
        }
        held.bytes.clear();
        held.events.clear();
        self.spare.push(held);
        if last || self.chunk.len() >= self.chunk_bytes {
            self.write_chunk();
        }
    }

    /// Removes `cycle`'s repeated blocking records from `held`, whose events are in site order. A blocking record is
    /// repeated when an identical one, the same event, subject, and values from any site, came earlier in this cycle or
    /// in the cycle before, whether that one was written or itself left out. Cycles are appended in increasing order,
    /// so the cycle before is the last one appended or, if that is an earlier one, had no events. Does nothing for a
    /// writer that does not coalesce.
    fn coalesce(&mut self, cycle: u64, held: &mut CycleEvents) {
        if self.blocking_events.is_empty() {
            return;
        }
        if self.blocking_cycle.and_then(|c| c.checked_add(1)) != Some(cycle) {
            self.blocking.clear();
        }
        self.blocking_seen.clear();
        let (events, bytes) = (&mut held.events, &held.bytes);
        events.retain(|&(site, start, len)| {
            let Some(event) = self.blocking_events[site as usize] else {
                return true;
            };
            let code = varint_len(u64::from(site) + FIRST_SITE_CODE);
            let key = (event, bytes[start as usize + code..(start + len) as usize].to_vec());
            let repeated = self.blocking.contains(&key) || self.blocking_seen.contains(&key);
            self.blocking_seen.insert(key);
            !repeated
        });
        std::mem::swap(&mut self.blocking, &mut self.blocking_seen);
        self.blocking_cycle = Some(cycle);
    }

    /// Writes the chunk, if it has events: its first cycle, its length, and its payload.
    fn write_chunk(&mut self) {
        let Some(cycle) = self.chunk_cycle.take() else {
            return;
        };
        if !self.failed
            && let Some(out) = self.out.as_mut()
        {
            let mut header = [0u8; 12];
            header[..8].copy_from_slice(&cycle.to_le_bytes());
            header[8..].copy_from_slice(&(self.chunk.len() as u32).to_le_bytes());
            if let Err(e) = out.write_all(&header).and_then(|()| out.write_all(&self.chunk)) {
                self.fail(e);
            }
        }
        self.chunk.clear();
    }

    /// Keeps the run's first write error, and stops writing: the file keeps what reached it, and what the buffer still
    /// holds is dropped rather than tried again.
    fn fail(&mut self, error: io::Error) {
        if !self.failed {
            self.failed = true;
            self.error = Some(error);
            if let Some(out) = self.out.take() {
                let _ = out.into_parts();
            }
        }
    }

    /// Writes the appended chunks to the file. Returns the run's first write error, if not yet returned.
    fn flush(&mut self) -> io::Result<()> {
        if !self.closed {
            self.write_chunk();
            if !self.failed
                && let Some(out) = self.out.as_mut()
                && let Err(e) = out.flush()
            {
                self.fail(e);
            }
        }
        self.error.take().map_or(Ok(()), Err)
    }

    /// Appends every cycle held, writes the last chunk, and closes the trace. Returns the run's first write error.
    fn close(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        self.advance_to(u64::MAX);
        // Events at cycle u64::MAX, the one cycle advance_to cannot pass.
        if let Some((cycle, events)) = self.latest.take().or_else(|| self.pending.pop_first()) {
            self.append(cycle, events);
        }
        self.write_chunk();
        self.closed = true;
        if let Some(mut out) = self.out.take()
            && !self.failed
            && let Err(e) = out.flush()
        {
            self.fail(e);
        }
        self.error.take().map_or(Ok(()), Err)
    }

    /// Ends the trace abnormally: writes the cycles already appended, all before the waterline, and drops the cycles
    /// held, ignoring write errors.
    fn abort(&mut self) {
        if self.closed {
            return;
        }
        self.latest = None;
        self.pending.clear();
        self.write_chunk();
        self.closed = true;
        if let Some(mut out) = self.out.take()
            && !self.failed
        {
            let _ = out.flush();
        }
    }
}

impl Drop for Inner {
    /// Closes the trace if the model did not, ignoring write errors; while a panic unwinds, ends it abnormally
    /// instead, keeping only the cycles complete before it.
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.abort();
        } else {
            let _ = self.close();
        }
    }
}

/// Appends `value` as a varint: seven bits per byte, lowest first, the top bit set on every byte but the last.
fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// The number of bytes `varint` writes for `value`.
fn varint_len(value: u64) -> usize {
    (64 - value.max(1).leading_zeros() as usize).div_ceil(7)
}
