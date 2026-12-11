use crate::project::SchemaReporter;
use std::collections::BTreeSet;
use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

struct Status {
    start: Instant,
    color: bool,
    verbose: bool,
}

// Only CLI commands that check or prepare sources install a status sink.
static STATUS: OnceLock<Status> = OnceLock::new();

pub fn start(verbose: bool) {
    let _ = STATUS.set(Status {
        start: Instant::now(),
        color: io::stderr().is_terminal()
            && std::env::var_os("NO_COLOR").is_none_or(|s| s.is_empty())
            && std::env::var_os("TERM").is_none_or(|s| s != "dumb"),
        verbose,
    });
}

pub fn line(verb: &str, message: impl Display) {
    if let Some(status) = STATUS.get() {
        let mut out = io::stderr().lock();
        if status.color {
            let _ = writeln!(out, "\x1b[1;32m{verb:>12}\x1b[0m {message}");
        } else {
            let _ = writeln!(out, "{verb:>12} {message}");
        }
    }
}

pub fn schema_reporter() -> Option<SchemaReporter> {
    let status = STATUS.get()?;
    let seen = Mutex::new(BTreeSet::new());
    Some(Arc::new(move |context, message| {
        if status.verbose || seen.lock().unwrap().insert(context.to_owned()) {
            let (verb, detail) = message.split_once(' ').unwrap_or(("Evaluating", &message));
            line(verb, detail);
        }
    }))
}

pub fn finished() {
    if let Some(status) = STATUS.get() {
        line(
            "Finished",
            format_args!("in {:.2}s", status.start.elapsed().as_secs_f64()),
        );
    }
}
