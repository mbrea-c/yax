use crate::project::{SchemaProgress, SchemaReporter};
use std::collections::BTreeSet;
use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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

// The verb and separator occupy the first 13 columns of a Cargo-style line.
const DETAIL_WIDTH: usize = 80 - 13;
const INDENT: &str = "\n             ";

fn fitting_bytes(text: &str, width: usize) -> usize {
    let mut columns = 0;
    for (index, ch) in text.char_indices() {
        columns += ch.width().unwrap_or(0);
        if columns > width {
            return index;
        }
    }
    text.len()
}

fn append_detail(out: &mut String, mut detail: &str) {
    while !detail.is_empty() {
        let limit = fitting_bytes(detail, DETAIL_WIDTH);
        let end = if limit == detail.len() || detail[limit..].starts_with(' ') {
            limit
        } else {
            detail[..limit]
                .rfind(' ')
                .filter(|&at| at > 0)
                .unwrap_or(limit)
        };
        out.push_str(INDENT);
        out.push_str(&detail[..end]);
        detail = detail[end..].trim_start();
    }
}

fn schema_line(event: &SchemaProgress, verbose: bool) -> (&str, String) {
    let (verb, action) = event.action.split_once(' ').unwrap_or((event.action, ""));
    let mut heading = format!("{action} for {}", event.subject);
    if heading.width() > DETAIL_WIDTH {
        let subject = if let Some(path) = event.subject.strip_prefix("family ") {
            heading = format!("{action} for family");
            path
        } else {
            heading = format!("{action} for");
            &event.subject
        };
        append_detail(&mut heading, subject);
    }
    if verbose {
        if event.context != event.subject {
            append_detail(&mut heading, &event.context);
        }
        append_detail(&mut heading, &event.location);
        for group in &event.work {
            append_detail(&mut heading, group);
        }
    }
    (verb, heading)
}

pub fn schema_reporter() -> Option<SchemaReporter> {
    let status = STATUS.get()?;
    let seen = Mutex::new(BTreeSet::new());
    Some(Arc::new(move |event| {
        if status.verbose || seen.lock().unwrap().insert(event.context.clone()) {
            let (verb, detail) = schema_line(&event, status.verbose);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_progress_is_compact_and_verbose_details_fit() {
        let path = "設定".repeat(45);
        let mut event = SchemaProgress {
            action: "Inspecting option contracts",
            subject: "family Editor".into(),
            context: "family Editor".into(),
            location: "at editors.<Editor#2> (modules/nixvim/nixvim-config.yax)".into(),
            work: vec![
                format!("autoCmd, {path} (+247 more)"),
                "300 literal checks".into(),
            ],
        };
        let render = |event: &SchemaProgress, verbose| {
            let (verb, body) = schema_line(event, verbose);
            format!("{verb:>12} {body}")
        };
        assert_eq!(
            render(&event, false),
            "  Inspecting option contracts for family Editor"
        );
        let details = render(&event, true);
        assert!(details.contains(&event.location));
        assert!(details.contains("300 literal checks"));
        assert!(details.replace(INDENT, "").contains(&path));
        assert!(details.lines().all(|row| row.width() <= 80));
        let family = "yax-dotfiles::modules::nixvim::nixvim-config::NixvimConfig::Editor";
        event.subject = format!("family {family}");
        event.context = event.subject.clone();
        assert_eq!(
            render(&event, false),
            format!("  Inspecting option contracts for family{INDENT}{family}")
        );
        event.subject = path.clone();
        event.context = path.clone();
        let summary = render(&event, false);
        assert!(summary.replace(INDENT, "").contains(&path));
        assert!(summary.lines().all(|row| row.width() <= 80));
    }
}
