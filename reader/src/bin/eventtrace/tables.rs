//! `eventtrace tables`: writes a trace as the Parquet tables that docs/reader.md#tables describes. Which tables there
//! are, and their columns, follow from the manifest and the view alone.
//!
//! Tables about objects are in the order of the objects' IDs, which is the order of their create events. An object's
//! events and waits are held until it and every older object of its type have ended, and its rows are then written.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use eventtrace_reader::manifest::{EventSchema, FieldSchema, FieldType, Lifecycle, ObjectSchema};
use eventtrace_reader::{Error, Event, Events, Manifest, Record, Result, Value, Wait, Waits, text};
use parquet::data_type::ByteArray;

use crate::bundle;
use crate::disasm::Disassembler;
use crate::parquet_file::{Cell, Column, Kind, ParquetFile};
use crate::view::{self, View};

/// The columns of every object table, besides the type's own fields, whose names no field may take.
const OBJECT_COLUMNS: [&str; 6] = ["id", "created_cycle", "ended_cycle", "ended_by", "aborted", "disassembly"];

#[derive(clap::Args)]
pub struct Args {
    /// The design's view, a JSON file described in docs/reader.md
    view: PathBuf,
    /// A bundle, the folder of one run holding its design's manifest and its trace, or the manifest, then the trace,
    /// a file or a named pipe; then the folder to create for the tables
    #[arg(required = true, num_args = 2..=3, value_name = "PATHS")]
    inputs: Vec<PathBuf>,
}

/// Writes the trace's tables into the last of `args.inputs`, a folder that must not exist yet, so that no table of
/// another run is left among them. On an error, removes the folder: it holds either every table, whole, or none.
pub fn run(args: Args) -> Result<()> {
    let (folder, inputs) = args.inputs.split_last().expect("clap requires two or three paths");
    let (manifest, trace) = bundle::inputs(inputs)?;
    let manifest = Manifest::load(&manifest)?;
    let views = view::load(&args.view, &manifest)?.views;
    check_names(&manifest)?;
    let records = Events::open(&manifest, &trace)?;
    std::fs::create_dir(folder).map_err(|e| Error(format!("cannot create the folder {}: {e}", folder.display())))?;
    let written = convert(&views, &manifest, records, folder);
    if written.is_err() {
        let _ = std::fs::remove_dir_all(folder);
    }
    written
}

/// Fails if an object type has a field with the name of a column that every object table has.
fn check_names(manifest: &Manifest) -> Result<()> {
    for object in &manifest.objects {
        if let Some(field) = object.fields.iter().find(|f| OBJECT_COLUMNS.contains(&f.name.as_str())) {
            return Err(Error(format!(
                "{} has a field named {}, which is a column of every object table; rename the field",
                object.name, field.name
            )));
        }
    }
    Ok(())
}

fn convert(
    views: &[View],
    manifest: &Manifest,
    records: impl Iterator<Item = Result<Record>>,
    folder: &Path,
) -> Result<()> {
    write_sites(manifest, folder)?;
    let mut events =
        (0..manifest.events.len()).map(|e| EventTable::create(manifest, e, folder)).collect::<Result<Vec<_>>>()?;
    let mut types = Vec::new();
    for object in &manifest.objects {
        let view = views.iter().find(|v| v.object == object.name);
        types.push(ObjectType::create(manifest, object, view, folder)?);
    }
    // Each event's subject's type, as an index into `types`.
    let type_of: Vec<Option<usize>> = manifest
        .events
        .iter()
        .map(|e| manifest.objects.iter().position(|o| Some(&o.name) == e.subject.as_ref()))
        .collect();
    let subject = |event: &Event| type_of[event.event].zip(event.subject);

    let mut waits = Waits::new(manifest);
    let mut last = None;
    for record in records {
        let record = record?;
        // The waits that end include those of the subjects that the cycle before ended, whose rows may then be written.
        for wait in waits.record(&record) {
            let (object_type, id) = subject(&wait.begin).expect("only an event with a subject begins a wait");
            types[object_type].held(id).waits.push(wait);
        }
        if last.replace(record.cycle()) != Some(record.cycle()) {
            for object_type in &mut types {
                object_type.write_ended(&mut events)?;
            }
        }
        if let Record::Event(event) = record {
            match subject(&event) {
                Some((object_type, id)) => types[object_type].add(id, event),
                None => events[event.event].write(&event)?,
            }
        }
    }
    for wait in waits.finish() {
        let (object_type, id) = subject(&wait.begin).expect("only an event with a subject begins a wait");
        types[object_type].held(id).waits.push(wait);
    }
    let trace_end = last.map_or(0, |last| last + 1);
    let mut wait_table = ParquetFile::create(
        &path(folder, "waits"),
        vec![
            Column::new("object", Kind::Text),
            Column::new("id", Kind::Rising),
            Column::new("event", Kind::Text),
            Column::new("event_id", Kind::Rising),
            Column::new("from_cycle", Kind::Rising),
            Column::new("to_cycle", Kind::Rising),
        ],
    )?;
    for object_type in types {
        object_type.finish(&mut events, &mut wait_table, trace_end)?;
    }
    wait_table.finish()?;
    events.into_iter().try_for_each(|table| table.file.finish())
}

/// The file of the table `name`.
fn path(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}.parquet"))
}

/// Writes `sites`: the manifest's sites, in ID order.
fn write_sites(manifest: &Manifest, folder: &Path) -> Result<()> {
    let mut table = ParquetFile::create(
        &path(folder, "sites"),
        vec![
            Column::new("site_id", Kind::Unsigned),
            Column::new("event", Kind::Text),
            Column::nullable("instance", Kind::Text),
            Column::nullable("source", Kind::Text),
            Column::new("blocks", Kind::Bool),
        ],
    )?;
    let optional = |text: &Option<String>| text.as_deref().map_or(Cell::Empty, |t| Cell::Text(t.into()));
    for site in &manifest.sites {
        table.row([
            Cell::Unsigned(site.site_id.into()),
            Cell::Text(site.event_name.as_str().into()),
            optional(&site.instance),
            optional(&site.source),
            Cell::Bool(site.blocks),
        ])?;
    }
    table.finish()
}

/// Turns one field's values into cells: an enum's into its text, kept so that each is made once, any other's as it is.
struct Cells<'m> {
    manifest: &'m Manifest,
    field: &'m FieldSchema,
    texts: HashMap<Value, ByteArray>,
}

impl<'m> Cells<'m> {
    fn new(manifest: &'m Manifest, field: &'m FieldSchema) -> Self {
        Cells { manifest, field, texts: HashMap::new() }
    }

    /// What a column of the field's values holds.
    fn kind(&self) -> Kind {
        match self.field.ty {
            FieldType::Bool => Kind::Bool,
            FieldType::UInt => Kind::Unsigned,
            FieldType::SInt => Kind::Signed,
            FieldType::Enum => Kind::Text,
            // Objects are mostly named soon after they are created.
            FieldType::Id => Kind::Rising,
        }
    }

    fn cell(&mut self, value: Option<Value>) -> Cell {
        match (self.field.ty, value) {
            (_, None) => Cell::Empty,
            (FieldType::Enum, Some(value)) => {
                let text = || text::value(self.manifest, self.field, value).to_string().into_bytes().into();
                Cell::Text(self.texts.entry(value).or_insert_with(text).clone())
            }
            (FieldType::Bool, Some(Value::Unsigned(v))) => Cell::Bool(v != 0),
            (_, Some(Value::Unsigned(v))) => Cell::Unsigned(v),
            (_, Some(Value::Signed(v))) => Cell::Signed(v),
        }
    }
}

/// `event.<name>`: one event's records.
struct EventTable<'m> {
    file: ParquetFile,
    fields: Vec<Cells<'m>>,
}

impl<'m> EventTable<'m> {
    /// The empty table of the manifest's event number `event`.
    fn create(manifest: &'m Manifest, event: usize, folder: &Path) -> Result<Self> {
        let schema = &manifest.events[event];
        let fields: Vec<Cells> = schema.fields.iter().map(|f| Cells::new(manifest, f)).collect();
        let mut columns = vec![
            Column::new("event_id", Kind::Rising),
            Column::new("cycle", Kind::Rising),
            Column::new("site_id", Kind::Unsigned),
        ];
        if schema.subject.is_some() {
            columns.push(Column::new("subject", Kind::Rising));
        }
        columns.extend(fields.iter().map(|cells| Column {
            name: cells.field.name.clone(),
            kind: cells.kind(),
            nullable: cells.field.optional,
        }));
        let file = ParquetFile::create(&path(folder, &format!("event.{}", schema.name)), columns)?;
        Ok(EventTable { file, fields })
    }

    fn write(&mut self, event: &Event) -> Result<()> {
        let record = [Cell::Unsigned(event.event_id), Cell::Unsigned(event.cycle), Cell::Unsigned(event.site_id.into())];
        let fields = self.fields.iter_mut().zip(&event.values).map(|(cells, &value)| cells.cell(value));
        self.file.row(record.into_iter().chain(event.subject.map(Cell::Unsigned)).chain(fields))
    }
}

/// An object whose rows are not written yet.
struct Held {
    id: u64,
    /// Its events, from its create event.
    events: Vec<Event>,
    waits: Vec<Wait>,
    /// Whether one of its events ended it.
    ended: bool,
}

/// One field of an object type.
struct Field<'m> {
    cells: Cells<'m>,
    /// By event number, where the event's values hold its assignment of the field, if it assigns it.
    assigned: Vec<Option<usize>>,
}

impl<'m> Field<'m> {
    fn new(manifest: &'m Manifest, object: &str, field: &'m FieldSchema) -> Self {
        let assigned = manifest
            .events
            .iter()
            .map(|e| e.fields.iter().position(|f| e.subject.as_deref() == Some(object) && f.assigns && f.name == field.name))
            .collect();
        Field { cells: Cells::new(manifest, field), assigned }
    }

    /// The value that `event`, one of the object's events, assigns the field, if it does.
    fn assignment(&self, event: &Event) -> Option<Value> {
        event.values[self.assigned[event.event]?]
    }
}

/// `history.<type>.<field>`: the values one field held.
struct History<'m> {
    file: ParquetFile,
    field: Field<'m>,
    /// By event number, the value that the view says the field already holds in the cycle of a create event.
    created_in: Vec<Option<Value>>,
}

impl History<'_> {
    /// Writes the values that the object with these events held, up to `end`, the first cycle after its life. Assigning
    /// the value a field already holds starts no new row.
    fn write(&mut self, id: u64, events: &[Event], end: u64) -> Result<()> {
        let mut held: Option<(Value, u64)> = None;
        let mut rows = Vec::new();
        for event in events {
            if let Some(value) = self.created_in[event.event] {
                held = Some((value, event.cycle));
            }
            if let Some(value) = self.field.assignment(event)
                && held.is_none_or(|(before, _)| before != value)
                && let Some((before, from)) = held.replace((value, event.cycle + 1))
            {
                rows.push((before, from, event.cycle + 1));
            }
        }
        rows.extend(held.map(|(value, from)| (value, from, end)));
        // A value assigned in the object's last cycle would hold only after its life.
        for (value, from, to) in rows.into_iter().filter(|&(_, from, to)| from < to) {
            let value = self.field.cells.cell(Some(value));
            self.file.row([Cell::Unsigned(id), value, Cell::Unsigned(from), Cell::Unsigned(to)])?;
        }
        Ok(())
    }
}

/// An object type's tables, and its objects whose rows are not written yet.
struct ObjectType<'m> {
    manifest: &'m Manifest,
    name: &'m str,
    file: ParquetFile,
    /// The fields that only create events assign, which are columns of the object table.
    fields: Vec<Field<'m>>,
    histories: Vec<History<'m>>,
    /// The view's disassembler, and the names of the fields holding the instruction's bits and PC.
    disassembler: Option<(Disassembler, &'m str, &'m str)>,
    /// Each event's name, as `ended_by` gives it.
    event_names: Vec<ByteArray>,
    /// In ID order.
    held: VecDeque<Held>,
    /// The rows for `waits`, whose table has every type's in turn: event number, event ID, subject, and cycles.
    waits: Vec<(usize, u64, u64, u64, u64)>,
}

impl<'m> ObjectType<'m> {
    /// The empty tables of `object`, drawn by `view` if the view file has one for it.
    fn create(
        manifest: &'m Manifest,
        object: &'m ObjectSchema,
        view: Option<&'m View>,
        folder: &Path,
    ) -> Result<Self> {
        let own_events = || manifest.events.iter().filter(|e| e.subject.as_deref() == Some(object.name.as_str()));
        let creates = || own_events().filter(|e| e.lifecycle == Some(Lifecycle::Create));
        let tracks = view.and_then(|v| v.tracks.as_deref());
        let disassembler = view
            .and_then(|v| v.disassemble.as_ref())
            .map(|d| Ok((Disassembler::new(d)?, d.bits.as_str(), d.pc.as_str())))
            .transpose()?;

        let mut columns = vec![
            Column::new("id", Kind::Rising),
            Column::new("created_cycle", Kind::Rising),
            Column::nullable("ended_cycle", Kind::Rising),
            Column::nullable("ended_by", Kind::Text),
            Column::nullable("aborted", Kind::Bool),
        ];
        let (mut fields, mut histories) = (Vec::new(), Vec::new());
        for schema in &object.fields {
            let changes = own_events()
                .any(|e| e.lifecycle != Some(Lifecycle::Create) && e.assignment(&schema.name).is_some());
            let is_track = tracks == Some(schema.name.as_str());
            if changes || is_track {
                let field = Field::new(manifest, &object.name, schema);
                let columns = vec![
                    Column::new("id", Kind::Rising),
                    Column::new("value", field.cells.kind()),
                    Column::new("from_cycle", Kind::Rising),
                    Column::new("to_cycle", Kind::Rising),
                ];
                let file = ParquetFile::create(
                    &path(folder, &format!("history.{}.{}", object.name, schema.name)),
                    columns,
                )?;
                let start = |e: &EventSchema| {
                    let own = is_track && e.subject.as_deref() == Some(object.name.as_str());
                    view.filter(|_| own).and_then(|v| v.start(e.short_name()))
                };
                histories.push(History { file, field, created_in: manifest.events.iter().map(start).collect() });
            }
            if !changes {
                let field = Field::new(manifest, &object.name, schema);
                let always = creates().all(|e| e.assignment(&schema.name).is_some_and(|f| !f.optional));
                columns.push(Column { name: schema.name.clone(), kind: field.cells.kind(), nullable: !always });
                fields.push(field);
            }
        }
        if disassembler.is_some() {
            columns.push(Column::nullable("disassembly", Kind::Text));
        }
        Ok(ObjectType {
            manifest,
            name: &object.name,
            file: ParquetFile::create(&path(folder, &format!("object.{}", object.name)), columns)?,
            fields,
            histories,
            disassembler,
            event_names: manifest.events.iter().map(|e| e.name.as_str().into()).collect(),
            held: VecDeque::new(),
            waits: Vec::new(),
        })
    }

    /// The held object `id`, which the trace's reader has checked is live.
    fn held(&mut self, id: u64) -> &mut Held {
        let at = self.held.binary_search_by_key(&id, |held| held.id).expect("an event's subject is live");
        &mut self.held[at]
    }

    /// Holds an event of the object `id`, a new one if the event creates it.
    fn add(&mut self, id: u64, event: Event) {
        let lifecycle = self.manifest.events[event.event].lifecycle;
        if lifecycle == Some(Lifecycle::Create) {
            // IDs rise in the order of the create events, so the held objects stay in ID order.
            self.held.push_back(Held { id, events: vec![event], waits: Vec::new(), ended: false });
            return;
        }
        let held = self.held(id);
        held.events.push(event);
        held.ended |= lifecycle.is_some_and(Lifecycle::ends);
    }

    /// Writes the objects that have ended, up to the first that has not.
    fn write_ended(&mut self, events: &mut [EventTable]) -> Result<()> {
        while self.held.front().is_some_and(|held| held.ended) {
            let held = self.held.pop_front().expect("the queue has a front");
            self.write(held, events, None)?;
        }
        Ok(())
    }

    /// Writes every object still held, those not ended living up to `trace_end`, the first cycle after the trace, and
    /// the type's rows of `waits`.
    fn finish(mut self, events: &mut [EventTable], waits: &mut ParquetFile, trace_end: u64) -> Result<()> {
        for held in std::mem::take(&mut self.held) {
            self.write(held, events, Some(trace_end))?;
        }
        let name = ByteArray::from(self.name);
        for (event, event_id, id, from, to) in self.waits {
            waits.row([
                Cell::Text(name.clone()),
                Cell::Unsigned(id),
                Cell::Text(self.event_names[event].clone()),
                Cell::Unsigned(event_id),
                Cell::Unsigned(from),
                Cell::Unsigned(to),
            ])?;
        }
        self.histories.into_iter().try_for_each(|history| history.file.finish())?;
        self.file.finish()
    }

    /// Writes an object's rows. One that no event ended needs `trace_end`.
    fn write(&mut self, mut held: Held, events: &mut [EventTable], trace_end: Option<u64>) -> Result<()> {
        let lifecycle = |e: &Event| self.manifest.events[e.event].lifecycle;
        let ending = held.events.iter().find(|e| lifecycle(e).is_some_and(Lifecycle::ends));
        let end = ending.map(|e| e.cycle + 1).or(trace_end).expect("an object that has not ended waits for the trace's end");
        let create = &held.events[0];

        let disassembly = match &mut self.disassembler {
            None => None,
            Some((disassembler, bits, pc)) => {
                let last = |field: &str| held.events.iter().rev().find_map(|e| e.get(self.manifest, field)?.unsigned());
                Some(match (last(bits), last(pc)) {
                    (Some(bits), Some(pc)) => Cell::Text(disassembler.text(bits, pc)?.into()),
                    _ => Cell::Empty,
                })
            }
        };
        let life = [
            Cell::Unsigned(held.id),
            Cell::Unsigned(create.cycle),
            ending.map_or(Cell::Empty, |e| Cell::Unsigned(e.cycle)),
            ending.map_or(Cell::Empty, |e| Cell::Text(self.event_names[e.event].clone())),
            ending.map_or(Cell::Empty, |e| Cell::Bool(lifecycle(e) == Some(Lifecycle::Abort))),
        ];
        let fields = self.fields.iter_mut().map(|field| {
            let value = field.assignment(create);
            field.cells.cell(value)
        });
        self.file.row(life.into_iter().chain(fields).chain(disassembly))?;

        for history in &mut self.histories {
            history.write(held.id, &held.events, end)?;
        }
        for event in &held.events {
            events[event.event].write(event)?;
        }
        held.waits.sort_unstable_by_key(|wait| wait.begin.event_id);
        self.waits.extend(held.waits.iter().map(|w| (w.begin.event, w.begin.event_id, held.id, w.from, w.to)));
        Ok(())
    }
}
