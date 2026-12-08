//! Reads a directory of backup journal files and prints each entry as a line of text.
//!
//! ```text
//! cargo run --example entries -- DIR [--unit UNIT]... [--priority-at-most 0-7]
//!                                    [--since-usec MICROSECONDS] [--all-fields]
//! ```
//!
//! `DIR` holds journal files (`*.journal`), for example a copy of
//! `/var/log/journal/<machine-id>`. Each `--unit` adds a unit to the filter;
//! `--priority-at-most` keeps only entries that are at least as severe; `--since-usec`
//! starts at the first entry at or after that time (microseconds since the Unix epoch);
//! `--all-fields` also prints every field of every entry.
//!
//! `entries()` ends at the end of the data and needs no async runtime, so this example
//! drives the stream with `futures::executor::block_on` instead of starting Tokio.

use std::error::Error;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use async_journal::{FieldName, Filter, Journal, Priority, SeekTo};
use futures::StreamExt;

const USAGE: &str = "usage: entries DIR [--unit UNIT]... [--priority-at-most 0-7] \
                     [--since-usec MICROSECONDS] [--all-fields]";

/// What the command line asked for.
struct Options {
    directory: PathBuf,
    units: Vec<String>,
    priority: Option<Priority>,
    since_usec: Option<u64>,
    all_fields: bool,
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
    let mut directory = None;
    let mut options = Options {
        directory: PathBuf::new(),
        units: Vec::new(),
        priority: None,
        since_usec: None,
        all_fields: false,
    };
    while let Some(arg) = args.next() {
        let mut value = |what: &str| {
            args.next()
                .ok_or_else(|| format!("{arg} needs {what}\n{USAGE}"))
        };
        match arg.as_str() {
            "--unit" => options.units.push(value("a unit name")?),
            "--priority-at-most" => options.priority = Some(parse_priority(&value("a number")?)?),
            "--since-usec" => {
                let text = value("a number")?;
                let usec = text
                    .parse()
                    .map_err(|_| format!("not a number of microseconds: {text}\n{USAGE}"))?;
                options.since_usec = Some(usec);
            }
            "--all-fields" => options.all_fields = true,
            _ if !arg.starts_with("--") && directory.is_none() => {
                directory = Some(PathBuf::from(arg));
            }
            _ => return Err(format!("unknown argument: {arg}\n{USAGE}").into()),
        }
    }
    options.directory = directory.ok_or(USAGE)?;
    Ok(options)
}

/// One entry, copied out of the journal: the stream's closure builds it, because nothing
/// borrowed from libsystemd may leave the closure.
struct Line {
    realtime_usec: u64,
    priority: String,
    unit: String,
    message: String,
    /// Every field as `NAME=value`, when `--all-fields` was given.
    fields: Vec<String>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let options = parse_options(std::env::args().skip(1))?;

    let mut journal = Journal::open_directory(&options.directory)?;
    let mut filter = Filter::new();
    for unit in &options.units {
        filter = filter.unit(unit.as_str());
    }
    if let Some(priority) = options.priority {
        filter = filter.priority_at_most(priority);
    }
    journal.add_filter(filter)?;
    if let Some(usec) = options.since_usec {
        journal.seek(SeekTo::Realtime(usec))?;
    }

    let all_fields = options.all_fields;
    let lines = journal.entries(|entry| {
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
        let mut fields = Vec::new();
        if all_fields {
            // The names and values are valid only inside this callback: copy what is needed.
            entry.for_each_field(|name, value| {
                fields.push(format!(
                    "{}={}",
                    String::from_utf8_lossy(name.as_bytes()),
                    String::from_utf8_lossy(value.value())
                ));
            })?;
        }
        Ok(Line {
            realtime_usec,
            priority,
            unit,
            message,
            fields,
        })
    });

    // `writeln!` and not `println!`: with `println!`, a closed pipe (`entries DIR | head`)
    // would panic.
    let failed = futures::executor::block_on(async {
        let mut lines = lines;
        let mut out = std::io::stdout().lock();
        let mut failed = false;
        while let Some(item) = lines.next().await {
            match item {
                Ok(line) => {
                    writeln!(
                        out,
                        "{} [{}] {}: {}",
                        line.realtime_usec, line.priority, line.unit, line.message
                    )?;
                    for field in &line.fields {
                        writeln!(out, "    {field}")?;
                    }
                }
                // The stream goes on after an error as long as the read position moves.
                Err(error) => {
                    failed = true;
                    eprintln!("error: {error}");
                }
            }
        }
        Ok::<_, std::io::Error>(failed)
    })?;
    if failed {
        return Err("some entries could not be read".into());
    }
    Ok(())
}
