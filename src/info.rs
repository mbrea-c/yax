//! The text and JSON views share a single inspection result. Layout is based
//! on visible column widths before adding terminal styling.
use crate::{CliResult, package::inspect, status};
use clap::{Args, ColorChoice, Subcommand};
use serde_json::{Value, json};
use std::fmt::Write;
use std::path::PathBuf;
use unicode_width::UnicodeWidthStr;

#[derive(Args)]
pub struct Info {
    #[command(subcommand)]
    view: View,
    /// Inspect the package in DIR (default: current directory)
    #[arg(long, alias = "flake", value_name = "DIR", global = true)]
    package: Option<PathBuf>,
    /// Print machine-readable JSON
    #[arg(long, global = true)]
    json: bool,
    /// Colorize human-readable output
    #[arg(long, value_enum, default_value = "auto", global = true)]
    color: ColorChoice,
}

#[derive(Subcommand)]
enum View {
    /// Show the dependency tree, or inspect one input by path
    Inputs {
        /// An input name or slash-separated path such as tools/src
        #[arg(value_name = "INPUT")]
        input: Option<String>,
    },
    /// List exported names and their inferred types
    Outputs {
        #[arg(value_name = "DIR", conflicts_with = "package")]
        directory: Option<PathBuf>,
    },
}

impl Info {
    pub fn run(self) -> CliResult<()> {
        let style = Style(
            self.color == ColorChoice::Always
                || (self.color == ColorChoice::Auto && status::use_color(std::io::stdout())),
        );
        let (directory, input, inputs) = match self.view {
            View::Inputs { input } => (self.package, input, true),
            View::Outputs { directory } => (directory.or(self.package), None, false),
        };
        let directory = directory.unwrap_or_else(|| ".".into());
        let root = if inputs {
            inspect::inputs(&directory)?
        } else {
            inspect::outputs(&directory)?
        };
        let mut selected;
        let report = if let Some(path) = input {
            let (target, node) = inspect::lookup(&root, &path)?;
            selected = node.clone();
            selected["input"] = json!(path);
            if target != path {
                selected["follows"] = json!(target);
            }
            &selected
        } else {
            &root
        };
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(report).map_err(|e| e.to_string())?
            );
            return Ok(());
        }
        let mut out = String::new();
        if inputs {
            style.describe(&mut out, report);
            if let Some(fields) = report.get("inputs") {
                out.push('\n');
                style.tree(&mut out, fields, Some(&root));
            }
        } else {
            style.tree(&mut out, report, None);
        }
        print!("{out}");
        Ok(())
    }
}

const BOLD: &str = "1";
const DIM: &str = "2";
const CYAN: &str = "1;36";
const GREEN: &str = "1;32";
const GOLD: &str = "33";
const MAGENTA: &str = "1;35";

fn kind_color(kind: &str) -> &'static str {
    match kind {
        "Yax" => GREEN,
        "Flake" => CYAN,
        "Git" => "1;33",
        "CratesIo" => "1;34",
        _ => MAGENTA,
    }
}

struct Style(bool);

impl Style {
    fn paint(&self, code: &str, text: &str) -> String {
        if self.0 && !code.is_empty() && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn tree(&self, out: &mut String, fields: &Value, root: Option<&Value>) {
        let mut rows = Vec::new();
        collect(fields, root, "", &mut rows);
        let title = if root.is_some() { "Inputs" } else { "Outputs" };
        if rows.is_empty() {
            writeln!(out, "{}  (none)", self.paint(BOLD, title)).unwrap();
            return;
        }
        let (mut names, mut kinds, mut pins) = (title.width(), 4, 3);
        for row in &rows {
            names = names.max(row.guide.width() + row.name.width());
            kinds = kinds.max(row.kind.width());
            pins = pins.max(row.pin.width());
        }
        let header = if root.is_some() {
            format!(
                "{title:<names$}  {:<kinds$}  {:<pins$}  Source / targets",
                "Kind", "Pin"
            )
        } else {
            format!("{title:<names$}  Type")
        };
        writeln!(out, "{}", self.paint("1;4", &header)).unwrap();
        for row in rows {
            let gap = names - row.guide.width() - row.name.width() + 2;
            write!(
                out,
                "{}{}",
                self.paint(DIM, &row.guide),
                self.paint(BOLD, row.name)
            )
            .unwrap();
            if root.is_some() {
                out.push_str(&" ".repeat(gap));
                out.push_str(&self.paint(kind_color(row.kind), row.kind));
                out.push_str(&" ".repeat(kinds - row.kind.width() + 2));
                out.push_str(&self.paint(GOLD, &row.pin));
                out.push_str(&" ".repeat(pins - row.pin.width() + 2));
                if let Some(to) = row.value["follows"].as_str() {
                    write!(
                        out,
                        "{} {}",
                        self.paint(DIM, "follows"),
                        self.paint(CYAN, to)
                    )
                    .unwrap();
                } else {
                    if row.source.is_empty() {
                        if let Some(ty) = row.value["outputType"].as_str() {
                            write!(out, "→ {}", self.paint(CYAN, ty)).unwrap();
                        } else {
                            out.push('—');
                        }
                    } else {
                        out.push_str(&row.source);
                    }
                    if let Some(bins) = row.value["locked"]["bins"].as_object() {
                        for bin in bins.keys() {
                            write!(out, "  {}", self.paint(GREEN, &format!("bin.{bin}"))).unwrap();
                        }
                    }
                }
            } else if let Some(ty) = row.value.as_str() {
                write!(out, "{:gap$}{}", "", self.paint(CYAN, ty)).unwrap();
            }
            out.push('\n');
        }
    }

    fn describe(&self, out: &mut String, node: &Value) {
        let mut field = |label: &str, value: &str, color: &str| {
            let pad = 13usize.saturating_sub(label.width()) + 1;
            writeln!(
                out,
                "{}{:pad$}{}",
                self.paint(DIM, label),
                "",
                self.paint(color, value)
            )
            .unwrap();
        };
        for (key, label, color) in [
            ("input", "Input", BOLD),
            ("follows", "Follows", CYAN),
            (
                "kind",
                "Kind",
                kind_color(node["kind"].as_str().unwrap_or("")),
            ),
            ("outputType", "Output type", CYAN),
            ("name", "Name", BOLD),
            ("version", "Version", GOLD),
            ("path", "Path", ""),
            ("provider", "Provider", ""),
            ("source", "Source", ""),
            ("scope", "Scope", ""),
            ("entry", "Entry", BOLD),
        ] {
            if let Some(value) = node[key].as_str() {
                let value = if key == "source" {
                    origin(node).unwrap_or(value)
                } else {
                    value
                };
                field(label, value, color);
            }
        }
        if let Some(hash) = node["origin"]["sha256"].as_str() {
            field("SHA-256", hash, "");
        }
        if let Some(rev) = node["origin"]["pin"]["rev"].as_str() {
            field("Revision", rev, GOLD);
        }
        if let Some(request) = node["request"].as_object() {
            for (key, value) in request {
                if value != "" && value != &node["locked"][key] && value != &node["scope"] {
                    field("Requested", &format!("{key} = {value}"), "");
                }
            }
        }
        if let Some(locked) = node.get("locked") {
            if let Some(fields) = locked.as_object() {
                for (key, value) in fields {
                    if value.is_null()
                        || value == &node[key]
                        || (matches!(key.as_str(), "url" | "path" | "origin")
                            && value == &node["source"])
                        || (key == "package" && value == &node["entry"])
                        || (key == "manifest" && value == &node["scope"])
                    {
                        continue;
                    }
                    if key == "toolchain"
                        && let Some(v) = value["version"].as_str()
                    {
                        field("Toolchain", v, CYAN);
                        continue;
                    }
                    if key == "bins"
                        && let Some(bins) = value.as_object()
                    {
                        for (name, features) in bins {
                            let mut target = format!("bin.{name}");
                            if features.as_array().is_some_and(|xs| !xs.is_empty()) {
                                write!(target, "  features {features}").unwrap();
                            }
                            field("Target", &target, GREEN);
                        }
                        continue;
                    }
                    let (label, color) = match key.as_str() {
                        "rev" => ("Revision", GOLD),
                        "version" => ("Version", GOLD),
                        "narHash" | "nar_hash" => ("NAR hash", ""),
                        "lastModified" => ("Modified (s)", ""),
                        "owner" => ("Owner", ""),
                        "repo" => ("Repository", ""),
                        "type" => ("Source type", CYAN),
                        "dir" => ("Directory", ""),
                        "branch" => ("Branch", ""),
                        "range" => ("Range", ""),
                        "requested_rev" => ("Requested", ""),
                        _ => (key.as_str(), ""),
                    };
                    if let Some(s) = value.as_str() {
                        field(label, s, color);
                    } else {
                        field(label, &value.to_string(), color);
                    }
                }
            } else if locked.is_null() && node["kind"] == "Yax" {
                field("Status", "unlocked local path", GOLD);
            } else {
                field("Locked", &locked.to_string(), GOLD);
            }
        }
        if let Some(files) = node["lockFiles"].as_object() {
            for file in files.values() {
                if let Some(path) = file["path"].as_str()
                    && node["scope"] != path
                {
                    if node["generated"]
                        .as_array()
                        .is_some_and(|files| files.contains(&file["path"]))
                    {
                        field("Generated", &format!("{path} (in yax.lock)"), CYAN);
                    } else {
                        field("File", path, "");
                    }
                }
            }
        }
    }
}

struct Row<'a> {
    guide: String,
    name: &'a str,
    value: &'a Value,
    kind: &'a str,
    pin: String,
    source: String,
}

fn collect<'a>(fields: &'a Value, root: Option<&'a Value>, prefix: &str, rows: &mut Vec<Row<'a>>) {
    let Some(fields) = fields.as_object() else {
        return;
    };
    for (index, (name, value)) in fields.iter().enumerate() {
        let last = index + 1 == fields.len();
        let branch = if last { "└─ " } else { "├─ " };
        let mut row = Row {
            guide: format!("{prefix}{branch}"),
            name,
            value,
            kind: "",
            pin: String::new(),
            source: String::new(),
        };
        let children = if let Some(root) = root {
            // Follow aliases only for the kind column. Keep the original
            // reference visible and don't expand the same subtree twice.
            let target = value["follows"]
                .as_str()
                .and_then(|path| inspect::lookup(root, path).ok())
                .map_or(value, |(_, selected)| selected);
            row.kind = target["kind"].as_str().unwrap_or("—");
            let locked = &value["locked"];
            row.pin =
                if let Some(version) = value["version"].as_str().or(locked["version"].as_str()) {
                    version.to_owned()
                } else if let Some(rev) = locked["rev"].as_str() {
                    rev.chars().take(10).collect()
                } else {
                    "—".into()
                };
            row.source = source(name, value);
            &value["inputs"]
        } else {
            value
        };
        rows.push(row);
        if children.is_object() {
            let next = format!("{prefix}{}", if last { "   " } else { "│  " });
            collect(children, root, &next, rows);
        }
    }
}

fn origin(node: &Value) -> Option<&str> {
    node["origin"]["url"]
        .as_str()
        .or_else(|| node["origin"]["pin"]["origin"].as_str())
}

fn source(name: &str, node: &Value) -> String {
    let locked = &node["locked"];
    let mut source = if let Some(url) = origin(node) {
        url.to_owned()
    } else if let Some(src) = node["source"].as_str() {
        if let Some(manifest) = locked["manifest"].as_str() {
            format!("{src}/{manifest}")
        } else if let Some(rev) = locked["rev"].as_str() {
            src.strip_suffix(rev)
                .unwrap_or(src)
                .trim_end_matches('/')
                .to_owned()
        } else {
            src.to_owned()
        }
    } else if let (Some(owner), Some(repo)) = (locked["owner"].as_str(), locked["repo"].as_str()) {
        format!("{owner}/{repo}")
    } else {
        locked["url"]
            .as_str()
            .or(locked["path"].as_str())
            .or(locked["repo"].as_str())
            .or(node["request"]["repo"].as_str())
            .unwrap_or("")
            .to_owned()
    };
    if let Some(entry) = node["entry"].as_str().or(node["name"].as_str())
        && entry != name
    {
        if !source.is_empty() {
            source.push_str("  ");
        }
        source.push_str(entry);
    }
    source
}
