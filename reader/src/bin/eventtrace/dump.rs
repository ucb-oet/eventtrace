//! `eventtrace dump`: prints a trace as text to standard output, one line per event and per wait's end, and its last
//! cycle when a final empty chunk gives it, as `text::write_line`, `text::write_end`, and `text::write_last` write them.

use std::io::{self, BufWriter, ErrorKind, Write};
use std::path::PathBuf;

use eventtrace_reader::waits::Ended;
use eventtrace_reader::{Events, Manifest, Record, Result, Waits, text};

use crate::{bundle, output};

/// The arguments of `eventtrace dump`: the trace to print, in a bundle or with its manifest.
#[derive(clap::Args)]
pub struct Args {
    /// A bundle, the folder of one run holding its design's manifest and its trace; or the manifest, then the trace,
    /// a file or a named pipe
    #[arg(required = true, num_args = 1..=2, value_name = "PATHS")]
    inputs: Vec<PathBuf>,
}

/// Prints every event and every wait's end of the trace, then its last cycle if a final empty chunk gives it, to
/// standard output.
pub fn run(args: Args) -> Result<()> {
    let (manifest, trace) = bundle::inputs(&args.inputs)?;
    let manifest = Manifest::load(&manifest)?;
    let mut out = BufWriter::new(io::stdout().lock());
    let mut waits = Waits::new(&manifest);
    for record in Events::open(&manifest, &trace)? {
        let record = record?;
        let ended = waits.record(&record);
        let written = match &record {
            Record::Event(event) => text::write_line(&manifest, event, &mut out),
            Record::End(end) => {
                // The wait its end record ends, which its reader checked is open.
                let wait = ended.iter().find(|w| w.ended == Ended::Record).expect("an end record ends an open wait");
                text::write_end(&manifest, end.cycle, &wait.begin, &mut out)
            }
            Record::LastCycle(cycle) => text::write_last(*cycle, &mut out),
        };
        if let Err(e) = written {
            return write_error(e);
        }
    }
    out.flush().or_else(write_error)
}

/// A reader such as `head` that closes the output early ends the dump without an error.
fn write_error(e: io::Error) -> Result<()> {
    match e.kind() {
        ErrorKind::BrokenPipe => Ok(()),
        _ => Err(output::error(e)),
    }
}
