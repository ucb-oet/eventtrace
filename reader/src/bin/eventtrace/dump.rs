//! `eventtrace dump`: prints a trace as text to standard output, one line per event, as `text::write_line` writes it.

use std::io::{self, BufWriter, ErrorKind, Write};
use std::path::PathBuf;

use eventtrace_reader::{Events, Manifest, Result, text};

use crate::{bundle, output};

/// The arguments of `eventtrace dump`: the trace to print, in a bundle or with its manifest.
#[derive(clap::Args)]
pub struct Args {
    /// A bundle, the folder of one run holding its design's manifest and its trace; or the manifest, then the trace,
    /// a file or a named pipe
    #[arg(required = true, num_args = 1..=2, value_name = "PATHS")]
    inputs: Vec<PathBuf>,
}

/// Prints every event of the trace to standard output.
pub fn run(args: Args) -> Result<()> {
    let (manifest, trace) = bundle::inputs(&args.inputs)?;
    let manifest = Manifest::load(&manifest)?;
    let mut out = BufWriter::new(io::stdout().lock());
    for event in Events::open(&manifest, &trace)? {
        if let Err(e) = text::write_line(&manifest, &event?, &mut out) {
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
