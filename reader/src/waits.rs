//! Waits as a trace's records give them, by the rules docs/formats.md states: a record from a blocking site begins a
//! wait, which holds from its cycle until its end record's cycle, the cycle after its subject's end, or past the
//! trace's last cycle, whichever comes first.

use std::collections::HashMap;

use indexmap::IndexMap;

use crate::manifest::Manifest;
use crate::objects::Key;
use crate::trace::{Event, Record};

/// One wait: the event that began it, and the cycles it held, from `from` up to but not including `to`.
#[derive(Debug, Clone)]
pub struct Wait {
    pub begin: Event,
    pub from: u64,
    pub to: u64,
    pub ended: Ended,
}

/// What ended a wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Its end record, at `to`.
    Record,
    /// Its subject's end, at `to` − 1.
    Subject,
    /// The end of the trace, whose last cycle is `to` − 1.
    Trace,
}

/// Pairs the records of a trace, taken in order, into waits. The trace's reader has already refused an end that names
/// no open wait.
pub struct Waits<'m> {
    manifest: &'m Manifest,
    /// The open waits' begins, by event number, in the order they began.
    open: IndexMap<u64, Event>,
    /// Each subject's open waits.
    waiting: HashMap<Key<'m>, Vec<u64>>,
    /// The cycle of the last record, and the subjects that its cycle's events end.
    cycle: Option<u64>,
    ending: Vec<Key<'m>>,
}

impl<'m> Waits<'m> {
    /// No waits yet; `manifest` says which sites begin waits and which events end their subjects.
    pub fn new(manifest: &'m Manifest) -> Self {
        Waits { manifest, open: IndexMap::new(), waiting: HashMap::new(), cycle: None, ending: Vec::new() }
    }

    /// Takes the trace's next record, and returns the waits that end before it: those its end record names, and those
    /// of the subjects that the cycle before ended.
    pub fn record(&mut self, record: &Record) -> Vec<Wait> {
        let mut ended = Vec::new();
        if self.cycle.is_some_and(|c| c != record.cycle()) {
            self.close_subjects(&mut ended);
        }
        self.cycle = Some(record.cycle());
        match record {
            Record::Event(event) => {
                let Some(key) = Key::subject(self.manifest, event) else { return ended };
                if self.manifest.site_blocks(event.site_id) {
                    self.open.insert(event.event_id, event.clone());
                    self.waiting.entry(key).or_default().push(event.event_id);
                }
                if self.manifest.events[event.event].lifecycle.is_some_and(|l| l.ends()) {
                    self.ending.push(key);
                }
            }
            Record::End(end) => {
                if let Some(begin) = self.open.shift_remove(&end.begin) {
                    if let Some(key) = Key::subject(self.manifest, &begin) {
                        self.waiting.entry(key).or_default().retain(|&b| b != end.begin);
                    }
                    ended.push(Wait { from: begin.cycle, to: end.cycle, ended: Ended::Record, begin });
                }
            }
            Record::LastCycle(_) => {}
        }
        ended
    }

    /// The waits still open, by their begins, in the order they began.
    pub fn open(&self) -> impl Iterator<Item = &Event> {
        self.open.values()
    }

    /// Ends the trace: the subjects its last cycle ended end their waits, and every other open wait holds through
    /// that cycle. Returns those waits.
    pub fn finish(mut self) -> Vec<Wait> {
        let mut ended = Vec::new();
        self.close_subjects(&mut ended);
        let to = self.cycle.map_or(0, |c| c + 1);
        ended.extend(self.open.drain(..).map(|(_, begin)| Wait { from: begin.cycle, to, ended: Ended::Trace, begin }));
        ended
    }

    /// Ends the waits of the subjects that the last record's cycle ended, after that cycle, onto `ended`.
    fn close_subjects(&mut self, ended: &mut Vec<Wait>) {
        let to = self.cycle.map_or(0, |c| c + 1);
        for key in self.ending.drain(..) {
            for begin in self.waiting.remove(&key).unwrap_or_default() {
                if let Some(begin) = self.open.shift_remove(&begin) {
                    ended.push(Wait { from: begin.cycle, to, ended: Ended::Subject, begin });
                }
            }
        }
    }
}

/// Every wait of a trace's records, in the order they ended, each subject's in the order they began.
pub fn all(manifest: &Manifest, records: &[Record]) -> Vec<Wait> {
    let mut waits = Waits::new(manifest);
    let mut all: Vec<Wait> = records.iter().flat_map(|r| waits.record(r)).collect();
    all.extend(waits.finish());
    all
}
