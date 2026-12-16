mod check;
mod format;
mod lsp;
mod manifest;
mod modules;
mod package;
mod parser;
mod prepare;
mod project;
mod semantic;
mod status;
mod stdlib;
mod syntax;

use clap::{CommandFactory, Parser, Subcommand};
use project::{Buffers, HEADER, Project, absolute};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{fs, io};

/// Typed configuration that compiles to Nix
#[derive(Parser)]
#[command(name = "yax", version)]
struct Cli {
    /// Suppress Yax progress messages
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,
    /// Show every Nix option query with its location and details
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Check the local import graph and print the inferred type
    Check {
        #[arg(default_value = ".", value_name = "FILE.yax")]
        file: PathBuf,
        /// Check a named module as the root of an evaluation
        #[arg(long, value_name = "NAME")]
        module: Option<String>,
    },
    /// Compile the local import graph to Nix
    Compile {
        #[arg(default_value = ".", value_name = "FILE.yax")]
        file: PathBuf,
        /// Set the output path for the entry point
        #[arg(short = 'o', value_name = "FILE.nix")]
        output: Option<PathBuf>,
        /// Verify that generated files are current
        #[arg(long)]
        check: bool,
    },
    /// Build an output from a source-only package
    Build {
        #[arg(default_value = "")]
        output: String,
        #[arg(long = "package", default_value = ".")]
        directory: PathBuf,
        #[arg(last = true)]
        nix_args: Vec<String>,
    },
    /// Inspect a package's resolved inputs, or one input by name or path
    Info {
        /// An input path such as tools or tools/src
        #[arg(value_name = "INPUT")]
        input: Option<String>,
        #[arg(
            long = "package",
            alias = "flake",
            default_value = ".",
            value_name = "DIR"
        )]
        directory: PathBuf,
        /// Print structured package or input metadata
        #[arg(long)]
        json: bool,
    },
    /// List package outputs and their inferred types
    Show {
        #[arg(value_name = "DIR", conflicts_with = "package")]
        directory: Option<PathBuf>,
        #[arg(long, value_name = "DIR")]
        package: Option<PathBuf>,
        /// Print a tree with type names at the leaves
        #[arg(long)]
        json: bool,
    },
    /// Resolve dependencies and write yax.lock, preserving existing pins
    Lock {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Publish a portable flake for a plain Nix consumer
    Export {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(short = 'o', long = "out")]
        output: PathBuf,
        #[arg(long)]
        check: bool,
    },
    /// Prepare a source-only flake outside the checkout and print its Nix reference
    FlakeRef {
        #[arg(default_value = ".", value_name = "DIR")]
        directory: PathBuf,
    },
    /// Refresh all or selected input pins and report what changed
    Update {
        #[arg(long = "flake", default_value = ".", value_name = "DIR")]
        directory: PathBuf,
        #[arg(value_name = "INPUT")]
        inputs: Vec<String>,
    },
    /// Format source files in place, or pass - to format stdin to stdout
    Fmt {
        #[arg(default_value = ".", value_name = "FILE.yax")]
        files: Vec<PathBuf>,
        /// Check whether the files are formatted
        #[arg(long)]
        check: bool,
        #[command(flatten)]
        layout: Layout,
    },
    /// Start the language server over stdio
    Lsp {
        #[command(flatten)]
        layout: Layout,
    },
}

#[derive(clap::Args)]
struct Layout {
    /// Maximum display columns per formatted line
    #[arg(long, default_value = "120")]
    max_width: NonZeroUsize,
}

type CliResult<T> = Result<T, String>;

fn replace(path: &Path, text: &str) -> io::Result<()> {
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let result = (|| {
        f.write_all(text.as_bytes())?;
        if let Ok(meta) = fs::metadata(path) {
            f.set_permissions(meta.permissions())?
        }
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn entry(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.join(if path.join("package.yax").exists() {
            "package.yax"
        } else {
            "flake.yax"
        })
    } else {
        path.to_owned()
    }
}
fn input(path: &Path) -> CliResult<PathBuf> {
    if path.extension().is_none_or(|s| s != "yax") {
        return Err(format!(
            "expected an .yax source file, got {}",
            path.display()
        ));
    }
    Ok(absolute(path))
}

fn fmt_files(files: &[PathBuf], check: bool, width: usize) -> CliResult<()> {
    let stdin = Path::new("-");
    if files.iter().any(|path| path == stdin) && (check || files.len() != 1) {
        return Err("use fmt - on its own".into());
    }
    let mut stale = Vec::new();
    for file in files {
        let name = file.display();
        let mut source = String::new();
        if file == stdin {
            io::stdin()
                .read_to_string(&mut source)
                .map_err(|e| e.to_string())?;
        } else {
            source = fs::read_to_string(input(file)?).map_err(|e| format!("{name}: {e}"))?
        }
        let path = (file != stdin).then(|| absolute(file));
        let formatted = format::format(&source, width, path.as_deref()).map_err(|e| {
            let (line, col) = project::position(&source, e.span.start);
            format!("{name}:{}:{}: {}", line + 1, col + 1, e.message)
        })?;
        if file == stdin {
            print!("{formatted}")
        } else if source != formatted {
            if check {
                stale.push(name.to_string())
            } else {
                replace(&input(file)?, &formatted).map_err(|e| format!("{name}: {e}"))?
            }
        }
    }
    if stale.is_empty() {
        Ok(())
    } else {
        Err(format!("needs formatting: {}", stale.join(", ")))
    }
}

fn check_file(file: &Path, module: Option<&str>) -> CliResult<()> {
    let path = input(file)?;
    let package = path.file_name().is_some_and(|n| n == "package.yax");
    if let Some(name) = module {
        status::line("Checking", format_args!("{name} ({})", file.display()));
    } else {
        status::line(
            if package { "Resolving" } else { "Checking" },
            file.display(),
        );
    }
    let buffers = Buffers::new();
    if let Some(name) = module {
        let mut project = Project::for_file(&buffers, &path).map_err(|d| d.render())?;
        project.check_named(&path, name)?;
        for note in &project.unchecked {
            eprintln!("{note}");
        }
        println!("{name}");
        return Ok(());
    }
    if package {
        let mut unchecked = BTreeSet::new();
        let ty = package::check(path.parent().unwrap(), &buffers, &mut unchecked)?;
        for note in unchecked {
            eprintln!("{note}");
        }
        println!("{ty}");
        return Ok(());
    }
    let mut project = Project::for_file(&buffers, &path).map_err(|d| d.render())?;
    let ty = project
        .load(&path, &path.with_extension("nix"))
        .map_err(|d| d.render())?;
    for note in &project.unchecked {
        eprintln!("{note}");
    }
    println!("{ty}");
    Ok(())
}

fn compile(file: &Path, dest: Option<&Path>, verify: bool) -> CliResult<()> {
    let path = input(file)?;
    if path.file_name().is_some_and(|n| n == "package.yax") && dest.is_none() {
        let root = path.parent().unwrap();
        return package::publish(root, root, verify, false);
    }
    status::line("Compiling", file.display());
    let output = dest.map_or_else(|| path.with_extension("nix"), absolute);
    if output.extension().is_none_or(|s| s != "nix") {
        return Err("output must have a .nix extension".into());
    }
    let buffers = Buffers::new();
    let mut project = Project::for_file(&buffers, &path).map_err(|d| d.render())?;
    project.load(&path, &output).map_err(|d| d.render())?;
    write_artifacts(&project, verify)
}

fn write_artifacts(project: &Project<'_>, verify: bool) -> CliResult<()> {
    let mut targets = BTreeSet::new();
    let mut changed = Vec::new();
    for f in project.files.values().chain(&project.helpers) {
        if f.type_only {
            continue;
        }
        if !targets.insert(&f.output) {
            return Err(format!("conflicting output {}", f.output.display()));
        }
        match fs::read_to_string(&f.output) {
            Ok(old) if old == f.code => continue,
            Ok(old) if !old.starts_with(HEADER) => {
                return Err(format!(
                    "{} is hand-written; choose a different output",
                    f.output.display()
                ));
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", f.output.display()));
            }
            _ => changed.push(f),
        }
    }
    if verify && !changed.is_empty() {
        return Err(format!(
            "stale or missing generated files: {}",
            changed
                .iter()
                .map(|f| f.output.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for f in changed {
        replace(&f.output, &f.code).map_err(|e| format!("{}: {e}", f.output.display()))?;
    }
    Ok(())
}

fn run() -> CliResult<()> {
    let cli = Cli::parse();
    let inspecting = matches!(
        &cli.command,
        Some(Command::Info { .. } | Command::Show { .. })
    );
    if !cli.quiet
        && (!inspecting || cli.verbose)
        && !matches!(
            &cli.command,
            None | Some(Command::Fmt { .. } | Command::Lsp { .. })
        )
    {
        status::start(cli.verbose);
    }
    let result = dispatch(cli.command);
    if result.is_ok() {
        status::finished();
    }
    result
}

fn dispatch(command: Option<Command>) -> CliResult<()> {
    match command {
        Some(Command::Build {
            directory,
            output,
            nix_args,
        }) => {
            let reference = if directory.join("package.yax").is_file() {
                package::reference(&directory)?
            } else {
                prepare::flake_ref(&directory).map_err(|e| e.to_string())?
            };
            let installable = if output.is_empty() {
                reference
            } else {
                format!("{reference}#{}", output.trim_start_matches('#'))
            };
            status::line(
                "Building",
                if output.is_empty() {
                    "default"
                } else {
                    &output
                },
            );
            let status = std::process::Command::new("nix")
                .args([
                    "--extra-experimental-features",
                    "nix-command flakes",
                    "build",
                    &installable,
                ])
                .args(nix_args)
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("nix build exited with {status}"))
            }
        }
        Some(Command::Info {
            directory,
            input,
            json,
        }) => {
            println!("{}", package::info(&directory, input.as_deref(), json)?);
            Ok(())
        }
        Some(Command::Show {
            directory,
            package,
            json,
        }) => {
            let root = directory.or(package).unwrap_or_else(|| ".".into());
            println!("{}", package::show(&root, json)?);
            Ok(())
        }
        Some(Command::Lock { directory }) => package::update(&directory, &[]),
        Some(Command::Export {
            directory,
            output,
            check,
        }) => package::publish(&directory, &output, check, true),
        Some(Command::FlakeRef { directory }) if directory.join("package.yax").exists() => {
            println!("{}", package::reference(&directory)?);
            Ok(())
        }
        Some(Command::FlakeRef { directory }) => {
            println!(
                "{}",
                prepare::flake_ref(&directory).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        Some(Command::Update {
            directory,
            mut inputs,
        }) if directory.join("package.yax").exists() => {
            if inputs.is_empty() {
                inputs.push("*".into());
            }
            package::update(&directory, &inputs)
        }
        Some(Command::Update { directory, inputs }) => {
            prepare::update(&directory, &inputs).map_err(|e| e.to_string())
        }
        Some(Command::Check { file, module }) => check_file(&entry(&file), module.as_deref()),
        Some(Command::Compile {
            file,
            output,
            check,
        }) => compile(&entry(&file), output.as_deref(), check),
        Some(Command::Fmt {
            files,
            check,
            layout,
        }) => fmt_files(
            &files.iter().map(|f| entry(f)).collect::<Vec<_>>(),
            check,
            layout.max_width.get(),
        ),
        Some(Command::Lsp { layout }) => {
            lsp::run(layout.max_width.get()).map_err(|e| e.to_string())
        }
        None => Cli::command().print_help().map_err(|e| e.to_string()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
