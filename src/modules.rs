use crate::check::{Types, declared_types};
use crate::parser::parse_at;
use crate::project::{Buffers, absolute};
use crate::syntax::{Error, File, Result, Span, Type};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Api {
    pub version: u32,
    pub modules: BTreeMap<String, Types>,
    pub outputs: Type,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub requires: BTreeMap<String, Type>,
}

impl Api {
    pub fn scope_serialized_enums(&mut self, input: &str) {
        fn scope(ty: &mut Type, input: &str) {
            match ty {
                Type::ModuleValue { .. } => *ty = Type::Dyn,
                Type::Named(n) => {
                    n.id = format!("nix:{input}:{}", n.id);
                    n.owner = format!("nix:{input}:{}", n.owner);
                    scope(&mut n.data, input);
                    for method in n.methods.values_mut() {
                        scope(method, input);
                    }
                }
                Type::Object(id, shape) => {
                    *id = format!("nix:{input}:{id}");
                    scope(shape, input);
                }
                Type::Contract(info, shape) => {
                    info.id = format!("nix:{input}:{}", info.id);
                    info.owner = format!("nix:{input}:{}", info.owner);
                    scope(shape, input);
                }
                Type::Union(parts) => {
                    for p in parts {
                        scope(p, input);
                    }
                }
                Type::Intersection(parts, shape) => {
                    for part in parts {
                        scope(part, input);
                    }
                    scope(shape, input);
                }
                Type::Constraints(bounds, shape) => {
                    for b in bounds.values_mut() {
                        scope(b, input);
                    }
                    scope(shape, input);
                }
                Type::View(_, shape) | Type::Bound(_, shape) => scope(shape, input),
                Type::Enum(ty) => {
                    ty.id = format!("nix:{input}:{}", ty.id);
                    for field in ty
                        .variants
                        .values_mut()
                        .flat_map(|fields| fields.values_mut())
                    {
                        scope(field, input);
                    }
                }
                Type::Function(a, r) => {
                    scope(a, input);
                    scope(r, input);
                }
                Type::Attrs(item)
                | Type::List(item)
                | Type::Template(_, _, item)
                | Type::Poly(_, item) => scope(item, input),
                Type::Applied(schema, args) => {
                    scope(schema, input);
                    for arg in args {
                        scope(arg, input)
                    }
                }
                Type::Recursive(_, args) => {
                    for arg in args {
                        scope(arg, input)
                    }
                }
                Type::Record(fields) | Type::OpenRecord(fields) | Type::Pattern { fields, .. } => {
                    for field in fields.values_mut() {
                        scope(field, input);
                    }
                }
                _ => {}
            }
        }

        scope(&mut self.outputs, input);
        for ty in self
            .modules
            .values_mut()
            .flat_map(|types| types.values_mut())
            .chain(self.requires.values_mut())
        {
            scope(ty, input);
        }
    }
}

#[derive(Clone, Default)]
pub struct Context {
    pub(crate) toolchain: bool,
    pub nix_lock: std::sync::Arc<serde_json::Value>,
    pub nix_inputs: BTreeMap<String, String>,
    pub nix_local_sources: std::sync::Arc<BTreeMap<String, PathBuf>>,
    pub root: Option<PathBuf>,
    pub(crate) package_name: Option<String>,
    pub providers: BTreeMap<String, std::sync::Arc<Context>>,
    pub inputs: BTreeMap<String, Api>,
    pub originals: BTreeMap<String, Api>,
    pub instance: String,
    pub extensions: BTreeMap<String, BTreeMap<String, (Type, PathBuf)>>,
    pub input_roots: BTreeMap<String, PathBuf>,
    pub package_roots: BTreeMap<String, PathBuf>,
    pub(crate) mounts: BTreeMap<PathBuf, Vec<String>>,
    pub option_types: Option<PathBuf>,
    pub files: BTreeSet<PathBuf>,
    pub exports: BTreeMap<Vec<String>, ExportSite>,
    pub config_exports: BTreeMap<Vec<String>, ModuleSite>,
    pub public_modules: BTreeSet<String>,
    pub(crate) namespaces: BTreeSet<Vec<String>>,
}

#[derive(Clone)]
pub struct ModuleSite {
    pub owner: String,
    pub source: PathBuf,
    pub start: usize,
}
impl ModuleSite {
    pub fn path(&self, ctx: &Context) -> PathBuf {
        ctx.package_roots[&self.owner].join(&self.source)
    }
}
#[derive(Clone)]
pub struct ExportSite {
    pub path: PathBuf,
    pub span: Span,
}

fn directory_files(root: &Path, target: &Path, buffers: &Buffers) -> Result<BTreeSet<PathBuf>> {
    if !target.is_dir() || !target.starts_with(root) {
        return Err(Error::at(
            0..0,
            format!(
                "{} must be a directory inside the package",
                target.display()
            ),
        ));
    }
    if package_root(&target.join("_")).is_some_and(|owner| owner != root) {
        return Err(Error::at(
            0..0,
            format!("{} belongs to another package", target.display()),
        ));
    }
    let included = |path: &Path| {
        path.extension().is_some_and(|ext| ext == "yax")
            && path.file_name().is_some_and(|n| {
                !n.as_encoded_bytes().starts_with(b"_")
                    && !n.as_encoded_bytes().starts_with(b".")
                    && n != "package.yax"
            })
    };
    let io = |p: &Path, e: std::io::Error| Error::at(0..0, format!("{}: {e}", p.display()));
    let mut files = BTreeSet::new();
    let mut pending = vec![target.to_owned()];
    while let Some(dir) = pending.pop() {
        if dir != root
            && (dir.join("package.yax").is_file() || buffers.contains_key(&dir.join("package.yax")))
        {
            continue;
        }
        for entry in std::fs::read_dir(&dir).map_err(|e| io(&dir, e))? {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| io(&path, e))?;
            if kind.is_dir() && !entry.file_name().as_encoded_bytes().starts_with(b".") {
                pending.push(path);
            } else if kind.is_file() && included(&path) {
                files.insert(path);
            }
        }
        files.extend(
            buffers
                .keys()
                .filter(|p| p.parent() == Some(&dir) && included(p))
                .cloned(),
        );
    }
    Ok(files)
}

pub fn package_root(path: &Path) -> Option<&Path> {
    path.parent()?
        .ancestors()
        .find(|p| p.join("package.yax").is_file())
}

pub(crate) fn value_imports(source: &str) -> impl Iterator<Item = crate::parser::Token<'_>> {
    use crate::parser::{Kind, scan};
    let mut after_import = false;
    scan(source)
        .filter_map(Result::ok)
        .filter(|t| t.kind != Kind::Comment)
        .filter_map(move |token| {
            let is_path = after_import && token.kind == Kind::Path && token.text.ends_with(".yax");
            after_import = token.text == "import";
            is_path.then_some(token)
        })
}

pub fn source_path(file: &Path, name: &str, root: Option<&Path>, span: &Span) -> Result<PathBuf> {
    if let Some(tail) = name.strip_prefix("pkg/") {
        let root = package_root(file)
            .or(root)
            .ok_or_else(|| Error::at(span.clone(), "pkg/ requires an owning package.yax"))?;
        let path = absolute(&root.join(tail));
        if !path.starts_with(root) {
            return Err(Error::at(span.clone(), "pkg/ path escapes its package"));
        }
        Ok(path)
    } else {
        let path = absolute(&file.parent().unwrap().join(name));
        if root.is_some_and(|r| !path.starts_with(r)) {
            return Err(Error::at(
                span.clone(),
                format!("{name} escapes its package. Declare an input for external sources"),
            ));
        }
        Ok(path)
    }
}

pub fn source(buffers: &Buffers, path: &Path) -> Result<String> {
    buffers.get(path).cloned().map(Ok).unwrap_or_else(|| {
        std::fs::read_to_string(path)
            .map_err(|e| Error::at(0..0, format!("{}: {e}", path.display())))
    })
}

fn parse_module(buffers: &Buffers, path: &Path, site: &Span) -> Result<File> {
    let text = source(buffers, path).map_err(|e| Error::at(site.clone(), e.message))?;
    parse_at(&text, path).map_err(|err| {
        let (line, col) = crate::project::position(&text, err.span.start);
        Error::at(
            site.clone(),
            format!(
                "{}:{}:{}: {}",
                path.display(),
                line + 1,
                col + 1,
                err.message
            ),
        )
    })
}

fn child(root: &Path, module: &[String]) -> PathBuf {
    if module.is_empty() {
        root.join("package.yax")
    } else {
        root.join(module.iter().collect::<PathBuf>())
            .with_extension("yax")
    }
}

impl Context {
    pub fn provider_for(&self, root: &Path) -> Option<std::sync::Arc<Self>> {
        self.providers
            .values()
            .find(|p| p.root.as_deref() == Some(root))
            .cloned()
            .or_else(|| self.providers.values().find_map(|p| p.provider_for(root)))
    }

    pub fn index(&mut self, buffers: &Buffers) -> Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        if crate::stdlib::owns_directory(root) {
            self.toolchain = true;
            self.instance = crate::stdlib::OWNER.into();
        }
        let mut namespaces = BTreeSet::new();
        let mounts = self.module_files(buffers, &mut namespaces)?;
        self.public_modules = mounts
            .values()
            .filter(|(_, public)| *public)
            .map(|(name, _)| name.join("::"))
            .collect();
        self.mounts = mounts
            .iter()
            .map(|(p, (name, _))| (p.clone(), name.clone()))
            .collect();
        self.files = mounts.keys().cloned().collect();
        self.namespaces.retain(|name| name[0] == "input");
        self.namespaces.extend(namespaces);
        self.exports.clear();
        self.config_exports.retain(|name, _| name[0] == "input");
        self.extensions.clear();
        let location = |site: &ExportSite| {
            let (line, col) = source(buffers, &site.path)
                .ok()
                .filter(|text| text.is_char_boundary(site.span.start))
                .map(|text| crate::project::position(&text, site.span.start))
                .unwrap_or_default();
            format!("{}:{}:{}", site.path.display(), line + 1, col + 1)
        };
        for path in &self.files {
            let file = parse_module(buffers, path, &(0..0))?;
            let (mount, public) = &mounts[path];
            if !public {
                continue;
            }
            let qualified = |name: &[String]| {
                std::iter::once("pkg".to_owned())
                    .chain(name.iter().cloned())
                    .collect::<Vec<_>>()
            };
            for depth in 0..=mount.len() {
                self.namespaces.insert(qualified(&mount[..depth]));
            }
            for entry in file.public_paths.values() {
                let segments = if entry.segments.len() > 1 && entry.segments[0] == "pkg" {
                    entry.segments[1..].to_vec()
                } else {
                    mount.iter().chain(&entry.segments).cloned().collect()
                };
                let site = ExportSite {
                    path: path.clone(),
                    span: entry.span.clone(),
                };
                if let Some(other) = self.exports.get(&segments) {
                    return Err(Error::at(
                        0..0,
                        format!(
                            "duplicate public type pkg::{} at {} and {}",
                            segments.join("::"),
                            location(other),
                            location(&site)
                        ),
                    ));
                }
                for depth in 1..segments.len() {
                    self.namespaces.insert(qualified(&segments[..depth]));
                }
                if let Some(decl) = file.config_modules.get(segments.last().unwrap()) {
                    let qualified = qualified(&segments);
                    self.config_exports.insert(
                        qualified,
                        ModuleSite {
                            owner: self.instance.clone(),
                            source: path.strip_prefix(root).unwrap().into(),
                            start: decl.span.start,
                        },
                    );
                }
                self.exports.insert(segments, site);
            }
        }
        // Value imports also belong to the package graph. Register their impls
        // before checking any consumer, independent of traversal or import order.
        let mut reachable = self.files.clone();
        let mut pending: Vec<_> = reachable.iter().cloned().collect();
        while let Some(path) = pending.pop() {
            let source = source(buffers, &path)?;
            for next in value_imports(&source) {
                let Ok(target) = source_path(&path, next.text, Some(root), &next.span) else {
                    continue;
                };
                if (target.is_file() || buffers.contains_key(&target))
                    && package_root(&target) == Some(root)
                    && reachable.insert(target.clone())
                {
                    pending.push(target);
                }
            }
        }
        let mut extensions = BTreeMap::<String, BTreeMap<String, (Type, PathBuf)>>::new();
        for path in &reachable {
            if self.toolchain && path.ends_with("collections.yax") {
                continue;
            }
            if !self.files.contains(path) && !source(buffers, path)?.contains("impl") {
                continue;
            }
            let file = parse_module(buffers, path, &(0..0))?;
            if !file
                .implementations
                .iter()
                .any(|b| !file.aliases.contains_key(&b.target.name))
            {
                continue;
            }
            let imports = self.imported(&file, path, buffers, &mut BTreeSet::new())?;
            for block in crate::check::external_impls(&file, path, self, imports)? {
                let target = extensions.entry(block.target).or_default();
                for (slot, ty, span) in block.methods {
                    if target
                        .insert(slot.clone(), (ty, path.strip_prefix(root).unwrap().into()))
                        .is_some()
                    {
                        return Err(Error::at(
                            span,
                            format!("duplicate implementation of {slot} in {}", path.display()),
                        ));
                    }
                }
            }
        }
        self.extensions = extensions;
        Ok(())
    }

    pub fn enum_id(&self, path: &Path, name: &str) -> String {
        if self.toolchain {
            return format!(
                "{}:{}::{name}",
                crate::stdlib::OWNER,
                path.file_name().unwrap().to_string_lossy()
            );
        }
        if let Some((api, _)) = self
            .exports
            .iter()
            .find(|(api, site)| api.last().is_some_and(|last| last == name) && site.path == path)
        {
            format!("{}:pkg::{}", self.instance, api.join("::"))
        } else {
            let local = self
                .root
                .as_deref()
                .and_then(|root| path.strip_prefix(root).ok())
                .unwrap_or(path);
            format!("{}:{}::{name}", self.instance, local.display())
        }
    }

    /// Only Yax imports inherit the owning package graph. A plain Nix file
    /// continues to be evaluated in its ordinary lexical environment.
    pub(crate) fn import_yax(&self, path: &str) -> String {
        if self.root.is_some() {
            format!("((with {{ yaxOwnedImport = import; }}; yaxOwnedImport) {path})")
        } else {
            format!("(import {path})")
        }
    }

    pub fn input_types(&self) -> Types {
        let mut types: Types = self
            .inputs
            .iter()
            .map(|(name, api)| (name.clone(), api.outputs.clone()))
            .collect();
        types.insert("self".into(), Type::Dyn);
        types
    }

    pub(crate) fn type_module(
        &self,
        path: &Path,
        module: &[String],
        name: &str,
        buffers: &Buffers,
        span: &Span,
    ) -> Result<(PathBuf, bool)> {
        let fail = |message| Error::at(span.clone(), message);
        let root = package_root(path)
            .or(self.root.as_deref())
            .ok_or_else(|| fail("pkg:: requires package.yax".into()))?;
        let mut qualified = module.to_vec();
        qualified.push(name.to_owned());
        if let Some(site) = self.exports.get(&qualified) {
            return Ok((site.path.clone(), true));
        }
        if self.public_modules.contains(&module.join("::"))
            && let Some((target, _)) = self
                .mounts
                .iter()
                .find(|(_, name)| name.as_slice() == module)
        {
            return Ok((target.clone(), false));
        }
        let mounted = self.mounts.contains_key(&child(root, module));
        let mut target = root.join("package.yax");
        for (i, part) in module.iter().enumerate() {
            // A recursive declaration can introduce a namespace without a file.
            let declaration = if target.is_file() || buffers.contains_key(&target) {
                parse_module(buffers, &target, span)?.modules.remove(part)
            } else {
                None
            };
            if let Some(declaration) = declaration {
                if !declaration.public
                    && i != 0
                    && path != target
                    && !path.starts_with(target.with_extension(""))
                {
                    return Err(fail(format!("private module {part}")));
                }
            } else if !mounted {
                return Err(fail(format!("undeclared module {part}")));
            }
            target = child(root, &module[..=i]);
        }
        Ok((target, false))
    }

    pub(crate) fn visible_type(
        &self,
        from: &Path,
        target: &Path,
        name: &str,
        provider: &File,
        exported: bool,
    ) -> bool {
        let export = provider.public_paths.get(name);
        exported
            || (export.is_none_or(|entry| entry.segments.len() == 1)
                && (from.starts_with(target.with_extension(""))
                    || package_root(from)
                        .or(self.root.as_deref())
                        .is_some_and(|r| target == r.join("package.yax"))
                    || export.is_some()))
    }

    pub fn imported(
        &self,
        file: &File,
        path: &Path,
        buffers: &Buffers,
        active: &mut BTreeSet<PathBuf>,
    ) -> Result<Types> {
        let mut imported = Types::new();
        let mut providers = BTreeMap::new();
        for item in &file.imports {
            let fail = |m: String| Error::at(item.span.clone(), m);
            for name in &item.names {
                let ty = if item.path.starts_with(&["input".into(), "std".into()]) {
                    crate::stdlib::public_type(&item.path[2..], &name.name)?
                } else if item.path[0] == "input" {
                    let api = self
                        .inputs
                        .get(&item.path[1])
                        .ok_or_else(|| fail(format!("no typed input {}", item.path[1])))?;
                    api.modules
                        .get(&item.path[2..].join("::"))
                        .ok_or_else(|| {
                            fail(format!("unknown public module {}", item.path.join("::")))
                        })?
                        .get(&name.name)
                        .cloned()
                } else {
                    let (target, exported) =
                        self.type_module(path, &item.path[1..], &name.name, buffers, &item.span)?;
                    if !providers.contains_key(&target) {
                        if target == path || !active.insert(target.clone()) {
                            return Err(fail(format!(
                                "cyclic type import through {}",
                                target.display()
                            )));
                        }
                        let provider = parse_module(buffers, &target, &item.span)?;
                        let imported = self
                            .imported(&provider, &target, buffers, active)
                            .map_err(|e| fail(format!("{}: {}", target.display(), e.message)))?;
                        let types = declared_types(&provider, &target, self, imported)
                            .map_err(|e| fail(format!("{}: {}", target.display(), e.message)))?;
                        active.remove(&target);
                        providers.insert(target.clone(), (provider, types));
                    }
                    let (provider, types) = &providers[&target];
                    self.visible_type(path, &target, &name.name, provider, exported)
                        .then(|| types.get(&name.name).cloned())
                        .flatten()
                };
                let ty = ty.ok_or_else(|| {
                    Error::at(
                        name.span.clone(),
                        format!(
                            "{} does not export type {}",
                            item.path.join("::"),
                            name.name
                        ),
                    )
                })?;
                imported.insert(name.name.clone(), ty);
            }
        }
        Ok(imported)
    }

    pub(crate) fn qualify_namespace(&self, from: &Path, prefix: &[String]) -> Option<Vec<String>> {
        if prefix
            .first()
            .is_some_and(|n| matches!(n.as_str(), "pkg" | "input"))
        {
            Some(prefix.to_vec())
        } else {
            Some(
                std::iter::once("pkg".to_owned())
                    .chain(self.mounts.get(from)?.iter().chain(prefix).cloned())
                    .collect(),
            )
        }
    }

    /// Select strict descendants by whole name segments, in canonical name order.
    pub(crate) fn modules_in(
        &self,
        from: &Path,
        prefix: &[String],
        span: &Span,
    ) -> Result<Vec<(&Vec<String>, &ModuleSite)>> {
        let path = self.qualify_namespace(from, prefix).ok_or_else(|| Error::at(span.clone(),
            "a relative module namespace requires a mounted file; use pkg:: for a package namespace"))?;
        if !self.namespaces.contains(&path) {
            return Err(Error::at(
                span.clone(),
                format!("unknown module namespace {}", path.join("::")),
            ));
        }
        let matches = self
            .config_exports
            .range(path.clone()..)
            .take_while(|(name, _)| name.starts_with(&path))
            .filter(|(name, _)| name.len() > path.len())
            .collect();
        Ok(matches)
    }

    fn module_files(
        &self,
        buffers: &Buffers,
        namespaces: &mut BTreeSet<Vec<String>>,
    ) -> Result<BTreeMap<PathBuf, (Vec<String>, bool)>> {
        let root = self.root.as_deref().unwrap();
        let mut todo = vec![(root.join("package.yax"), Vec::<String>::new(), true)];
        let mut files = BTreeMap::new();
        let mut owners = BTreeMap::new();
        while let Some((path, names, public)) = todo.pop() {
            let path = absolute(&path);
            if !path.starts_with(root) {
                return Err(Error::at(
                    0..0,
                    format!("external module {}", path.display()),
                ));
            }
            if let Some((prior, visible)) = files.get(&path) {
                if prior == &names && *visible == public {
                    continue;
                }
                return Err(Error::at(
                    0..0,
                    format!("conflicting module mounts for {}", path.display()),
                ));
            }
            if let Some(other) = owners.insert(names.clone(), path.clone()) {
                return Err(Error::at(
                    0..0,
                    format!(
                        "duplicate module {} at {} and {}",
                        names.join("::"),
                        other.display(),
                        path.display()
                    ),
                ));
            }
            let file = parse_module(buffers, &path, &(0..0))?;
            let child_dir = if names.is_empty() {
                root.to_owned()
            } else {
                path.with_extension("")
            };
            for (name, declaration) in &file.modules {
                let mut mount = names.clone();
                mount.push(name.clone());
                let visible = public && declaration.public;
                let dir = child_dir.join(name);
                let source = dir.with_extension("yax");
                let has_source = source.is_file() || buffers.contains_key(&source);
                if has_source || !declaration.recursive {
                    todo.push((source, mount.clone(), visible));
                }
                if !declaration.recursive {
                    continue;
                }
                if !dir.is_dir() {
                    if has_source {
                        continue;
                    }
                    return Err(Error::at(
                        declaration.span.clone(),
                        format!(
                            "{}: recursive module {name} requires {name}.yax or a {name}/ directory",
                            path.display()
                        ),
                    ));
                }
                if visible {
                    namespaces.insert(
                        std::iter::once("pkg".to_owned())
                            .chain(mount.iter().cloned())
                            .collect(),
                    );
                }
                let dir = absolute(&dir);
                let entries = directory_files(root, &dir, buffers).map_err(|e| {
                    Error::at(
                        declaration.span.clone(),
                        format!("{}: {}", path.display(), e.message),
                    )
                })?;
                for entry in entries {
                    let relative = entry.strip_prefix(&dir).unwrap().with_extension("");
                    let mut child = mount.clone();
                    for part in relative.iter() {
                        let raw = part
                            .to_str()
                            .filter(|s| crate::parser::is_identifier(s))
                            .ok_or_else(|| {
                                Error::at(
                                    declaration.span.clone(),
                                    format!("{} contains an invalid module name", entry.display()),
                                )
                            })?;
                        child.push(raw.to_owned());
                    }
                    todo.push((entry, child, visible));
                }
            }
            files.insert(path, (names, public));
        }
        Ok(files)
    }
}
