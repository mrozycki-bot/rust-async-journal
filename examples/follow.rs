//! Follows a journal and prints each new entry as a line of text.
//!
//! ```text
//! cargo run --example follow -- [--directory DIR] [--unit UNIT]...
//!                               [--priority-at-most 0-7] [--from-start]
//! ```
//!
//! Without `--directory` it follows the live system journal, which needs access to it
//! (root, or membership in the `systemd-journal` group; see the crate documentation).
//! With `--directory` it follows a directory of journal files, including files that are
//! added to it later. Each `--unit` adds a unit to the filter; `--priority-at-most` keeps
//! only entries that are at least as severe. By default reading starts "now"; with
//! `--from-start` it starts with the first entry.
//!
//! The stream never ends on its own: stop the program with Ctrl-C.

use std::error::Error;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use async_journal::{FieldName, Filter, Journal, Namespace, Priority, SeekTo};
use futures::StreamExt;

const USAGE: &str = "usage: follow [--directory DIR] [--unit UNIT]... \
                     [--priority-at-most 0-7] [--from-start]";

/// What the command line asked for.
#[derive(Default)]
struct Options {
    directory: Option<PathBuf>,
    units: Vec<String>,
    priority: Option<Priority>,
    from_start: bool,
}

fn parse_priority(text: &str) -> Result<Priority, Box<dyn Error>> {
    Ok(match text {
        "0" => Priority::Emerg,
        "1" => Priority::Alert,
        "2" => Priority::Crit,
        "3" => Priority::Err,
        "4" => Priority::Warning,
        "5" => Priority::Notice,
        "6" => Priority::Info,
        "7" => Priority::Debug,
        _ => return Err(format!("not a priority from 0 to 7: {text}\n{USAGE}").into()),
    })
}

fn parse_options(mut args: impl Iterator<Item = String>) -> Result<Options, Box<dyn Error>> {
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        let mut value = |what: &str| {
            args.next()
                .ok_or_else(|| format!("{arg} needs {what}\n{USAGE}"))
        };
        match arg.as_str() {
            "--directory" => options.directory = Some(PathBuf::from(value("a directory")?)),
            "--unit" => options.units.push(value("a unit name")?),
            "--priority-at-most" => options.priority = Some(parse_priority(&value("a number")?)?),
            "--from-start" => options.from_start = true,
            _ => return Err(format!("unknown argument: {arg}\n{USAGE}").into()),
        }
    }
    Ok(options)
}

/// One entry, copied out of the journal: the stream's closure builds it, because nothing
/// borrowed from libsystemd may leave the closure.
struct Line {
    realtime_usec: u64,
    priority: String,
    unit: String,
    message: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let options = parse_options(std::env::args().skip(1))?;

    let mut journal = match &options.directory {
        Some(directory) => Journal::open_directory(directory)?,
        None => Journal::open_system(Namespace::Default)?,
    };

    // Several `--unit` options are ORed; the priority limit is ANDed with them.
    let mut filter = Filter::new();
    for unit in &options.units {
        filter = filter.unit(unit.as_str());
    }
    if let Some(priority) = options.priority {
        filter = filter.priority_at_most(priority);
    }
    journal.add_filter(filter)?;
    journal.seek(if options.from_start {
        SeekTo::Head
    } else {
        SeekTo::Tail
    })?;

    let mut lines = journal.follow(|entry| {
        let text = |value: Option<async_journal::FieldRef<'_>>| {
            value
                .map(|v| String::from_utf8_lossy(v.value()).into_owned())
                .unwrap_or_default()
        };
        let realtime_usec = entry.realtime_usec()?;
        let priority = text(entry.field(FieldName::PRIORITY)?);
        let unit = text(entry.field(FieldName::SYSTEMD_UNIT)?);
        // A long value may have been cut short by libsystemd (see the crate documentation).
        // `may_be_truncated` says so; if it is true, read the field again, whole.
        let cut = entry
            .field(FieldName::MESSAGE)?
            .is_some_and(|message| message.may_be_truncated());
        let message = if cut {
            text(entry.field_whole(FieldName::MESSAGE)?)
        } else {
            text(entry.field(FieldName::MESSAGE)?)
        };
        Ok(Line {
            realtime_usec,
            priority,
            unit,
            message,
        })
    });

    while let Some(item) = lines.next().await {
        match item {
            // `writeln!` and not `println!`: with `println!`, a closed pipe (`follow | head`)
            // would panic.
            Ok(line) => writeln!(
                std::io::stdout(),
                "{} [{}] {}: {}",
                line.realtime_usec,
                line.priority,
                line.unit,
                line.message
            )?,
            // The stream goes on after an error as long as the read position moves.
            Err(error) => eprintln!("error: {error}"),
        }
    }
    // Only a read error that repeats at the same position ends a `follow()` stream.
    Err("the journal stream ended after repeated errors".into())
}
