//! Reads EventTrace traces. A trace is the stream that docs/formats.md describes, and the design's manifest names what
//! its numbers refer to; `Manifest::load` reads the one, and `Events` the other with it, record by record. `Waits`
//! pairs the records that begin and end each wait.

pub mod manifest;
pub mod objects;
pub mod text;
pub mod trace;
pub mod waits;

pub use manifest::Manifest;
pub use trace::{End, Event, Events, Record, Value};
pub use waits::{Wait, Waits};

/// What went wrong reading a manifest or a trace, as a message for the user.
#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    /// Writes the message alone.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// What reading a manifest or a trace gives: its value, or an `Error` naming what went wrong.
pub type Result<T> = std::result::Result<T, Error>;
