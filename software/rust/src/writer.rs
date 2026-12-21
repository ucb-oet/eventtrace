//! The writer: opens a trace and its manifest, holds each cycle's events until it may append them, and writes them in
//! chunks, following the timing rules of `docs/software/producers.md`. Above its encoder, the level form of waits
//! turns a wait reported in every cycle it holds into the records that begin and end it. Also the handle that an
//! events trait's handle records through, and the writer a thread has enabled for `obj.et()`.

use std::any::TypeId;
use std::cell::{RefCell, RefMut};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use sha2::{Digest, Sha256};

use crate::decl::{Declaration, Lifecycle};
use crate::{Value, manifest};

/// The trace's magic, `UCBOET`.
const MAGIC: &[u8; 6] = b"UCBOET";
/// The trace format's version.
const VERSION: u16 = 4;
/// A record's code for a cycle marker.
const CYCLE_CODE: u64 = 0;
/// A record's code for the end of a wait.
const END_CODE: u64 = 1;
/// The code of site 0's events; codes 2 and 3 are reserved.
const FIRST_SITE_CODE: u64 = 4;
/// The last valid cycle, 2^64 − 2, so that the cycle after any event's, where its effects hold, is a cycle too.
const LAST_CYCLE: u64 = u64::MAX - 1;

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
        // Each site's event; a blocking site's event is numbered by its first site, so that the sites of one event in
        // several scopes report the same waits.
        let mut first_sites = HashMap::new();
        let mut sites = Vec::new();
        for r in &self.registered {
            for event in r.decl.events {
                let name = format!("{}.{}", r.decl.name, event.name);
                let first = *first_sites.entry(name.clone()).or_insert(sites.len() as u32);
                let held = r.decl.object.unwrap_or_default();
                sites.push(SiteInfo {
                    name,
                    object: r.decl.object.map(|_| r.decl.name),
                    blocking: event.blocks.then_some(first),
                    ends: matches!(event.lifecycle, Some(Lifecycle::Complete | Lifecycle::Abort)),
                    creates: event.lifecycle == Some(Lifecycle::Create),
                    assigns: event.fields.iter().map(|f| f.name).filter(|n| held.iter().any(|h| h.name == *n)).collect(),
                });
            }
        }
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
            sites,
            last_recorded: None,
            last_written: None,
            level: LevelWaits::default(),
            waits: HashMap::new(),
            waiting: HashMap::new(),
            written: 0,
            recorded: HashSet::new(),
            window_ended: false,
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
        check_cycle("advance", cycle);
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

/// Panics if `cycle`, given to `call`, is past the last valid cycle.
fn check_cycle(call: &str, cycle: u64) {
    if cycle > LAST_CYCLE {
        panic!("{call}: cycle {cycle} is past the last valid cycle, {LAST_CYCLE}");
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
        check_cycle(&inner.sites[site as usize].name, cycle);
        if cycle < inner.waterline {
            let name = &inner.sites[site as usize].name;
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
        Some(Record { inner, site, cycle, subject: None, assigns: false })
    }
}

/// One event being recorded: its encoding grows in the writer's scratch buffer, and only `finish` hands it to the
/// writer, so a panic part way leaves the trace as it was. It also keeps its subject's ID and whether it assigns one
/// of its subject's fields.
pub struct Record<'a> {
    inner: RefMut<'a, Inner>,
    site: u32,
    cycle: u64,
    subject: Option<u64>,
    assigns: bool,
}

/// The checks of each event against its declaration, which debug builds make and release builds skip.
impl Record<'_> {
    /// Encodes the subject's ID. In debug builds, panics if it does not fit `width` bits, the width of its object
    /// type's IDs.
    pub fn subject(&mut self, id: u64, width: u32) {
        if cfg!(debug_assertions) && width < 64 && id >> width != 0 {
            let event = &self.inner.sites[self.site as usize].name;
            panic!("{event}: the subject's ID {id} does not fit its {width} bits");
        }
        varint(&mut self.inner.scratch, id);
        self.subject = Some(id);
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
            let event = &self.inner.sites[self.site as usize].name;
            panic!("{event}: {name} does not fit its {width} bits");
        };
        varint(&mut self.inner.scratch, encoded);
        if !self.assigns && self.inner.sites[self.site as usize].assigns.contains(&name) {
            self.assigns = true;
        }
    }

    /// Hands the event to the writer, which an ordered writer first advances to its cycle.
    pub fn finish(mut self) {
        let (site, cycle, subject, assigns) = (self.site, self.cycle, self.subject, self.assigns);
        self.inner.commit(site, cycle, subject, assigns);
    }
}

/// What the writer knows of a site: its event's name, as `instruction.fetch`, for messages; its subject's object type,
/// if it has one; for a blocking site, its event, numbered by its first site; whether its event ends or creates its
/// subject; and the subject's fields its event assigns.
struct SiteInfo {
    name: String,
    object: Option<&'static str>,
    blocking: Option<u32>,
    ends: bool,
    creates: bool,
    assigns: Vec<&'static str>,
}

/// An object, as its type and ID.
type Subject = (&'static str, u64);

/// A wait: its event, numbered by its first site, then its subject's ID, absent mask, and values, as encoded.
type WaitKey = (u32, Vec<u8>);

/// The level form: a model reports a wait in every cycle it holds, and this works out where each begins and ends. It
/// takes complete cycles in increasing order. A wait's first report passes on as its begin, and its next reports are
/// left out while it holds, unless an event of a cycle after its begin assigned a field of its subject: then the report
/// is written as the wait's end and a new begin in the same cycle, so that no assignment is lost. A wait ends in the
/// first cycle without its report; its subject's end ends it with no end record.
#[derive(Default)]
struct LevelWaits {
    /// The open waits: each one's subject, the cycle of its begin, and the cycle of its last report.
    open: HashMap<WaitKey, (Subject, u64, u64)>,
    /// Each subject's open waits.
    waiting: HashMap<Subject, HashSet<WaitKey>>,
    /// Each subject with open waits, and the last cycle in which an event assigned one of its fields.
    assigned: HashMap<Subject, u64>,
}

impl LevelWaits {
    /// Removes the waits whose last report was before `cycle` − 1, and returns their ends, each (cycle, wait), in
    /// increasing order of cycle: each ends in the cycle after its last report, which had none.
    fn ends_before(&mut self, cycle: u64) -> Vec<(u64, WaitKey)> {
        let mut gone: Vec<(u64, WaitKey)> =
            self.open.iter().filter(|(_, w)| w.2 + 1 < cycle).map(|(key, w)| (w.2 + 1, key.clone())).collect();
        gone.sort();
        for (_, key) in &gone {
            self.forget(key);
        }
        gone
    }

    /// Takes the events of `cycle`, the next complete cycle, after `ends_before(cycle)`, in site order, each with its
    /// wait if its site blocks. Returns the waits that end in it, and keeps in `held` the events to write.
    fn complete(&mut self, cycle: u64, held: &mut Vec<Held>, sites: &[SiteInfo]) -> Vec<WaitKey> {
        let reported: HashSet<&WaitKey> = held.iter().filter_map(|h| h.wait.as_ref()).collect();
        let mut ends: Vec<WaitKey> = self.open.keys().filter(|key| !reported.contains(key)).cloned().collect();
        for key in &ends {
            self.forget(key);
        }
        held.retain(|h| {
            let (Some(key), Some(subject)) = (&h.wait, h.subject) else { return true };
            match self.open.get_mut(key) {
                None => {
                    self.open.insert(key.clone(), (subject, cycle, cycle));
                    self.waiting.entry(subject).or_default().insert(key.clone());
                    true
                }
                Some(wait) if wait.2 < cycle => {
                    wait.2 = cycle;
                    if self.assigned.get(&subject).is_some_and(|&at| at > wait.1) {
                        wait.1 = cycle;
                        ends.push(key.clone());
                        true
                    } else {
                        false
                    }
                }
                Some(_) => false,
            }
        });
        for h in held.iter() {
            if let Some(subject) = h.subject {
                if h.assigns && self.waiting.contains_key(&subject) {
                    self.assigned.insert(subject, cycle);
                }
                if sites[h.site as usize].ends {
                    for key in self.waiting.remove(&subject).unwrap_or_default() {
                        self.open.remove(&key);
                    }
                    self.assigned.remove(&subject);
                }
            }
        }
        ends
    }

    /// Removes the open wait `key`, and its subject's last assignment once the subject has no open waits.
    fn forget(&mut self, key: &WaitKey) {
        let (subject, _, _) = self.open.remove(key).expect("the wait is open");
        let waits = self.waiting.get_mut(&subject).expect("its subject waits");
        waits.remove(key);
        if waits.is_empty() {
            self.waiting.remove(&subject);
            self.assigned.remove(&subject);
        }
    }
}

/// A wait the encoder has begun: the number of the event that began it, and its subject.
struct OpenWait {
    begin: u64,
    subject: Subject,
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
    sites: Vec<SiteInfo>,
    /// The last cycle an event was recorded at, and the last cycle written, in any chunk.
    last_recorded: Option<u64>,
    last_written: Option<u64>,
    level: LevelWaits,
    /// The encoder's open waits, each subject's, and the number of events written.
    waits: HashMap<WaitKey, OpenWait>,
    waiting: HashMap<Subject, HashSet<WaitKey>>,
    written: u64,
    /// The objects created inside the recording window, until they end: the trace holds only their events.
    recorded: HashSet<Subject>,
    /// Whether the window's stop cycle is complete and written.
    window_ended: bool,
}

/// One cycle's events: their encodings back to back, and each one's place and what the level form needs of it.
#[derive(Default)]
struct CycleEvents {
    bytes: Vec<u8>,
    events: Vec<Held>,
}

/// One event a cycle holds: its site, the place of its encoding, its subject, the wait it reports if its site blocks,
/// and whether it assigns one of its subject's fields.
struct Held {
    site: u32,
    start: u32,
    len: u32,
    subject: Option<Subject>,
    wait: Option<WaitKey>,
    assigns: bool,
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
        check_cycle(call, cycle);
        if cycle < self.waterline {
            panic!("{call}({cycle}) is before cycle {}, which the writer may have written", self.waterline);
        }
    }

    /// Takes the scratch buffer's event, at `site` and `cycle`. An ordered writer holds one cycle, `latest`, and first
    /// advances to the event's cycle when it is a later one; an unordered writer holds its cycles in `pending`.
    fn commit(&mut self, site: u32, cycle: u64, subject: Option<u64>, assigns: bool) {
        let info = &self.sites[site as usize];
        let subject = info.object.zip(subject);
        // A blocking record's wait: its event, then its encoding after the site's code.
        let code = varint_len(u64::from(site) + FIRST_SITE_CODE);
        let wait = info.blocking.map(|event| (event, self.scratch[code..].to_vec()));
        self.last_recorded = Some(self.last_recorded.map_or(cycle, |last| last.max(cycle)));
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
        held.events.push(Held { site, start, len: self.scratch.len() as u32, subject, wait, assigns });
    }

    /// Appends the cycles held before `cycle`, in order, and the ends of the waits that no longer hold in them, and
    /// moves the waterline to it. Once the window's stop cycle is complete, writes its chunks and its last cycle.
    fn advance_to(&mut self, cycle: u64) {
        if self.latest.as_ref().is_some_and(|(c, _)| *c < cycle) {
            let (c, events) = self.latest.take().expect("checked");
            self.complete(c, events);
        }
        while let Some(entry) = self.pending.first_entry() {
            if *entry.key() >= cycle {
                break;
            }
            let (c, events) = entry.remove_entry();
            self.complete(c, events);
        }
        self.ends_before(cycle);
        if let Some(stop) = self.window_stop
            && stop < cycle
            && !self.window_ended
        {
            self.window_ended = true;
            self.write_last(stop);
        }
        self.waterline = self.waterline.max(cycle);
    }

    /// Appends the complete cycle `cycle`, after the ends of the cycles before it, with the ends the level form finds
    /// in it and the events it keeps, in site order and one site's in recording order.
    fn complete(&mut self, cycle: u64, mut held: CycleEvents) {
        self.ends_before(cycle);
        // In site order, so that the first site to report a wait in a cycle begins it.
        held.events.sort_by_key(|h| h.site);
        self.keep_recorded(cycle, &mut held.events);
        let ends = self.level.complete(cycle, &mut held.events, &self.sites);
        self.append(cycle, &ends, &mut held);
        held.bytes.clear();
        held.events.clear();
        self.spare.push(held);
    }

    /// Appends the ends that the level form finds before `cycle`, each in a cycle of its own ends.
    fn ends_before(&mut self, cycle: u64) {
        let ends = self.level.ends_before(cycle);
        let mut at = 0;
        while at < ends.len() {
            let c = ends[at].0;
            let keys: Vec<WaitKey> = ends[at..].iter().take_while(|(e, _)| *e == c).map(|(_, k)| k.clone()).collect();
            at += keys.len();
            self.append(c, &keys, &mut CycleEvents::default());
        }
    }

    /// Whether the recording window holds `cycle`: from its first cycle through its last, both included.
    fn in_window(&self, cycle: u64) -> bool {
        self.window_start.is_some_and(|start| start <= cycle) && self.window_stop.is_none_or(|stop| cycle <= stop)
    }

    /// Keeps the events of `cycle` that the trace holds: none outside the recording window, and inside it those
    /// without a subject and those of the objects created inside it. An object created before the window is left out
    /// of the trace, as is the subject of an event that no create event made.
    fn keep_recorded(&mut self, cycle: u64, events: &mut Vec<Held>) {
        if !self.in_window(cycle) {
            events.clear();
            self.recorded.clear();
            return;
        }
        for h in events.iter() {
            if let Some(subject) = h.subject
                && self.sites[h.site as usize].creates
            {
                self.recorded.insert(subject);
            }
        }
        events.retain(|h| h.subject.is_none_or(|subject| self.recorded.contains(&subject)));
        // An object ended in this cycle exists in it, so its other events of the cycle are kept whatever their order.
        for h in events.iter() {
            if let Some(subject) = h.subject
                && self.sites[h.site as usize].ends
            {
                self.recorded.remove(&subject);
            }
        }
    }

    /// Appends `cycle`, a later cycle than any appended, with the waits `ends` ends and its events in `held`, which
    /// `keep_recorded` chose, in site order and one site's in recording order: the encoder ends the waits, begins those
    /// of the events from blocking sites, and ends its subjects' waits after an event that ends them, and writes what
    /// the recording window holds. An end names its wait's begin by how many events back it is. The chunk is written
    /// once it reaches its size, and at once at the window's last cycle. A cycle that would make the chunk's payload
    /// pass 4 GiB, the most its header can give, ends the trace after the chunk of the cycles before it, as a write
    /// error does.
    fn append(&mut self, cycle: u64, ends: &[WaitKey], held: &mut CycleEvents) {
        let window = self.in_window(cycle);
        let mut begins = Vec::new();
        for key in ends {
            let Some(wait) = self.waits.remove(key) else { continue };
            if let Some(waits) = self.waiting.get_mut(&wait.subject) {
                waits.remove(key);
            }
            if window {
                begins.push(wait.begin);
            }
        }
        begins.sort_unstable();
        let mut payload = Vec::new();
        for begin in begins {
            varint(&mut payload, END_CODE);
            varint(&mut payload, self.written - begin);
        }
        // keep_recorded left events only in the window's cycles, so each is written.
        for h in &held.events {
            let bytes = &held.bytes[h.start as usize..(h.start + h.len) as usize];
            if let (Some(key), Some(subject)) = (&h.wait, h.subject) {
                self.waits.insert(key.clone(), OpenWait { begin: self.written, subject });
                self.waiting.entry(subject).or_default().insert(key.clone());
            }
            payload.extend_from_slice(bytes);
            self.written += 1;
        }
        for h in &held.events {
            if let Some(subject) = h.subject
                && self.sites[h.site as usize].ends
            {
                for key in self.waiting.remove(&subject).unwrap_or_default() {
                    self.waits.remove(&key);
                }
            }
        }
        if !window || payload.is_empty() {
            return;
        }
        let marker = self.chunk_cycle.map_or(0, |_| 1 + varint_len(cycle - self.chunk_last));
        if self.chunk.len() + marker + payload.len() > u32::MAX as usize {
            self.write_chunk();
            self.fail(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("cycle {cycle} would make a chunk's payload pass 4 GiB, the most a chunk holds"),
            ));
            return;
        }
        match self.chunk_cycle {
            None => self.chunk_cycle = Some(cycle),
            Some(_) => {
                varint(&mut self.chunk, CYCLE_CODE);
                varint(&mut self.chunk, cycle - self.chunk_last);
            }
        }
        self.chunk_last = cycle;
        self.last_written = Some(cycle);
        self.chunk.extend_from_slice(&payload);
        if self.window_stop.is_some_and(|stop| cycle >= stop) || self.chunk.len() >= self.chunk_bytes {
            self.write_chunk();
        }
    }

    /// Writes the trace's last cycle, `cycle`, as a final empty chunk, after the chunk being built, unless it is the
    /// last cycle written; nothing is written after it.
    fn write_last(&mut self, cycle: u64) {
        self.write_chunk();
        if self.last_written.is_some_and(|last| cycle <= last) {
            return;
        }
        if !self.failed
            && let Some(out) = self.out.as_mut()
        {
            let mut header = [0u8; 12];
            header[..8].copy_from_slice(&cycle.to_le_bytes());
            if let Err(e) = out.write_all(&header) {
                self.fail(e);
            }
        }
        self.last_written = Some(cycle);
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

    /// Appends every cycle held, writes the last chunk, and closes the trace. The trace's last cycle is the later of
    /// the last recorded and the one before the waterline; a wait still open there is left open, and the trace ends
    /// with that cycle, as a final empty chunk, when it is after the last cycle written. Returns the run's first write
    /// error.
    fn close(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        let last = match self.waterline {
            0 => self.last_recorded,
            w => Some(self.last_recorded.map_or(w - 1, |recorded| recorded.max(w - 1))),
        };
        if let Some(last) = last {
            // Cycles stop at LAST_CYCLE, so the cycle after the last one held is a cycle too.
            self.advance_to(last + 1);
            if self.in_window(last) && !self.window_ended {
                self.write_last(last);
            }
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
