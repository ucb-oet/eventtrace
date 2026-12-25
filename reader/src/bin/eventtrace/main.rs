//! The `eventtrace` command: tools that read EventTrace traces, each given a bundle, a run's folder holding its
//! design's manifest and its trace, or the manifest and the trace. Each subcommand is a module with its arguments,
//! `Args`, and its entry point, `run`.

mod bundle;
mod disasm;
mod dump;
mod output;
mod parquet_file;
mod perfetto;
mod tables;
mod view;
mod waterfall;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// The command line: one subcommand and its arguments.
#[derive(Parser)]
#[command(name = "eventtrace", about = "Reads EventTrace traces")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// The subcommands, each with its module's arguments.
#[derive(Subcommand)]
enum Command {
    /// Prints a trace as text, one line per event, with absent fields left out.
    #[command(override_usage = "eventtrace dump <BUNDLE>\n       eventtrace dump <MANIFEST> <TRACE>")]
    Dump(dump::Args),
    /// Converts a trace into a Perfetto trace of resources, for https://ui.perfetto.dev: one track per value of an
    /// object field, with a slice for each object while it holds that value.
    #[command(override_usage = "eventtrace perfetto <VIEW> <BUNDLE> <OUTPUT>\n       \
                                eventtrace perfetto <VIEW> <MANIFEST> <TRACE> <OUTPUT>")]
    Perfetto(perfetto::Args),
    /// Converts a trace into a waterfall file for the illilouette viewer: one row per object, with its stages,
    /// label, how it ended, and its events, all already derived.
    #[command(override_usage = "eventtrace waterfall <VIEW> <BUNDLE> <OUTPUT>\n       \
                                eventtrace waterfall <VIEW> <MANIFEST> <TRACE> <OUTPUT>")]
    Waterfall(waterfall::Args),
    /// Writes a trace as Parquet tables to query, into a new folder: one per object type, per field that changes, and
    /// per event name, and the waits and the sites.
    #[command(override_usage = "eventtrace tables <VIEW> <BUNDLE> <FOLDER>\n       \
                                eventtrace tables <VIEW> <MANIFEST> <TRACE> <FOLDER>")]
    Tables(tables::Args),
}

/// Runs the subcommand; on an error, prints it to standard error and exits with failure.
fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Dump(args) => dump::run(args),
        Command::Perfetto(args) => perfetto::run(args),
        Command::Waterfall(args) => waterfall::run(args),
        Command::Tables(args) => tables::run(args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("eventtrace: {e}");
            ExitCode::FAILURE
        }
    }
}
