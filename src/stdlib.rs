//! Embedded standard library and source locations for editor navigation.
use crate::check::{Checker, Compiled, SourceFile, Types, declared_types};
use crate::modules::Context;
use crate::parser::parse_toolchain;
use crate::syntax::{Error, Result, Type};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

pub const OWNER: &str = "@yax-toolchain";
pub const POLICY: &str = "@yax-toolchain:options.yax::OptionPolicy";
pub const VALUE: &str = "@yax-toolchain:options.yax::Value";
pub const OPT: &str = "@yax-toolchain:options.yax::Opt";
pub const INPUT_KIND: &str = "@yax-toolchain:inputs.yax::InputKind";
const INPUTS: &str = include_str!("stdlib/inputs.yax");
const OPTIONS: &str = include_str!("stdlib/options.yax");
pub const PRELUDE: &str = include_str!("stdlib/prelude.yax");
const COLLECTIONS: &str = include_str!("stdlib/collections.yax");

struct Library {
    types: Types,
    methods: Option<String>,
    bodies: BTreeMap<String, (Type, String)>,
}
fn load(source: &str, name: &str) -> Result<Library> {
    let file = parse_toolchain(source)?;
    let root = Path::new("/yax-toolchain/std");
    let path = root.join(name);
    let context = Context {
        root: Some(root.into()),
        instance: OWNER.into(),
        toolchain: true,
        ..Context::default()
    };
    let types = declared_types(&file, &path, &context, Types::new())?;
    let Compiled {
        methods,
        std_methods: bodies,
        ..
    } = Checker::run(
        SourceFile {
            module_outputs: &BTreeMap::new(),
            specialization: None,
            syntax: &file,
            text: source,
            path: &path,
        },
        &path.with_extension("nix"),
        &mut |_, _| {},
        &mut |_, span| {
            Err(Error::at(
                span.clone(),
                "unexpected standard library file import",
            ))
        },
        &context,
        Types::new(),
    )?;
    Ok(Library {
        types: types
            .into_iter()
            .filter(|(name, _)| file.public.contains(name))
            .collect(),
        methods,
        bodies,
    })
}
fn options() -> Result<&'static Library> {
    static CACHE: OnceLock<Result<Library>> = OnceLock::new();
    CACHE
        .get_or_init(|| load(OPTIONS, "options.yax"))
        .as_ref()
        .map_err(Clone::clone)
}
fn inputs() -> Result<&'static Library> {
    static CACHE: OnceLock<Result<Library>> = OnceLock::new();
    CACHE
        .get_or_init(|| load(INPUTS, "inputs.yax"))
        .as_ref()
        .map_err(Clone::clone)
}

pub fn methods(path: &Path) -> Result<&'static str> {
    if path.ends_with("inputs.yax") {
        Ok(inputs()?.methods.as_deref().unwrap_or("{}"))
    } else {
        option_methods()
    }
}

pub fn public_type(namespace: &[String], name: &str) -> Result<Option<Type>> {
    match namespace {
        [n] if n == "inputs" => Ok(inputs()?.types.get(name).cloned()),
        [n] if n == "options" => Ok(options()?.types.get(name).cloned()),
        [n] if n == "prelude" => Ok(prelude().get(name).cloned()),
        _ => Ok(None),
    }
}
pub fn option_methods() -> Result<&'static str> {
    Ok(options()?.methods.as_deref().unwrap_or("{}"))
}
pub fn option_method(name: &str, slot: &str, span: &crate::syntax::Span) -> Result<String> {
    options()?
        .bodies
        .get(&format!("{name}::{slot}"))
        .map(|(_, body)| body.clone())
        .ok_or_else(|| {
            Error::at(
                span.clone(),
                format!("unknown standard library method {name}::{slot}"),
            )
        })
}
pub fn collection_methods() -> Result<&'static BTreeMap<String, (Type, String)>> {
    static CACHE: OnceLock<Result<Library>> = OnceLock::new();
    Ok(&CACHE
        .get_or_init(|| load(COLLECTIONS, "collections.yax"))
        .as_ref()
        .map_err(Clone::clone)?
        .bodies)
}

pub fn prelude() -> &'static Types {
    static PRELUDE_TYPES: OnceLock<Types> = OnceLock::new();
    PRELUDE_TYPES.get_or_init(|| {
        load(PRELUDE, "prelude.yax")
            .expect("valid toolchain prelude")
            .types
    })
}

pub fn owns_directory(path: &Path) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let installed = exe
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("share/yax/std"));
    if let Some(installed) = installed
        && installed.is_dir()
    {
        return installed == path;
    }
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
    path == checkout.join("src/stdlib") && exe.starts_with(checkout.join("target"))
}

/// Locate the source matching this binary, including in an installed Nix package.
pub fn source_file(name: &str) -> Option<std::path::PathBuf> {
    let source = match name {
        "collections.yax" => COLLECTIONS,
        "inputs.yax" => INPUTS,
        "options.yax" => OPTIONS,
        "prelude.yax" => PRELUDE,
        _ => return None,
    };
    let installed = std::env::current_exe()
        .ok()?
        .parent()?
        .parent()?
        .join("share/yax/std");
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/stdlib");
    for dir in [installed, checkout] {
        let file = dir.join(name);
        if std::fs::read_to_string(&file).ok().as_deref() == Some(source) {
            return Some(file);
        }
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))?;
    let dir = cache
        .join("yax/std")
        .join(blake3::hash(source.as_bytes()).to_hex().as_str());
    std::fs::create_dir_all(&dir).ok()?;
    let file = dir.join(name);
    if std::fs::read_to_string(&file).ok().as_deref() != Some(source) {
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, source).ok()?;
        std::fs::rename(tmp, &file).ok()?;
    }
    Some(file)
}
