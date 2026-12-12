use super::index::Index;
use super::*;
use crate::check::config::Node;
use crate::modules::{self, Context};
use crate::parser::{self, Kind, Token};
use crate::syntax::{ConfigModule, Expr, File, Form};
use std::collections::BTreeSet;

#[derive(Default)]
struct Occurrence {
    end: usize,
    targets: BTreeSet<Node>,
}

#[derive(Default)]
pub(super) struct Navigation {
    // Offsets always refer to the same snapshot as the parser's spans.
    files: BTreeMap<PathBuf, BTreeMap<usize, Occurrence>>,
    signatures: BTreeMap<Node, String>,
}

#[derive(Default)]
struct Pending {
    external: BTreeSet<Node>,
    files: BTreeSet<PathBuf>,
    // Contribution name -> requested parameters in its own header.
    contributions: BTreeMap<Node, Vec<(String, Node)>>,
    // Family declaration -> parameters available in this composition.
    parameters: BTreeMap<Node, BTreeMap<String, Node>>,
}

fn node(path: &Path, span: &Span) -> Node {
    (path.into(), span.start)
}

impl Navigation {
    fn occurrence(&mut self, path: &Path, span: &Span) -> &mut Occurrence {
        let occurrence = self
            .files
            .entry(path.into())
            .or_default()
            .entry(span.start)
            .or_default();
        occurrence.end = span.end;
        occurrence
    }

    fn link(&mut self, path: &Path, span: &Span, target: Node) {
        self.occurrence(path, span).targets.insert(target);
    }

    fn declare(&mut self, path: &Path, span: &Span, signature: String) {
        let target = node(path, span);
        self.signatures.insert(target.clone(), signature);
        self.link(path, span, target);
    }

    fn module(&mut self, path: &Path, text: &str, m: &ConfigModule, pending: &mut Pending) {
        let rows: BTreeMap<_, _> = m.rows.iter().map(|r| (&r.key.name, &r.key)).collect();
        let families: BTreeMap<_, _> = m
            .routes
            .iter()
            .map(|r| (&r.name.name, &r.name))
            .chain(m.families.iter().map(|f| (&f.name.name, &f.name)))
            .collect();
        for row in &m.rows {
            self.declare(
                path,
                &row.key.span,
                format!("param({}: {})", row.key.name, &text[row.ty.span.clone()]),
            );
        }
        for req in m
            .rows
            .iter()
            .flat_map(|r| &r.requires)
            .chain(m.routes.iter().flat_map(|f| &f.requires))
        {
            if let Some(target) = rows.get(&req.key.name) {
                self.link(path, &req.key.span, node(path, &target.span));
            } else {
                pending.external.insert(node(path, &req.key.span));
                self.occurrence(path, &req.key.span);
            }
        }
        for parent in m
            .routes
            .iter()
            .filter_map(|f| f.parent.as_ref())
            .chain(m.families.iter().filter_map(|f| f.parent.as_ref()))
        {
            if let Some(target) = families.get(&parent.name) {
                self.link(path, &parent.span, node(path, &target.span));
            } else {
                pending.external.insert(node(path, &parent.span));
                self.occurrence(path, &parent.span);
            }
        }
        for f in &m.routes {
            self.declare(
                path,
                &f.name.span,
                format!(
                    "family {}",
                    text[f.name.span.start..f.header_end].trim_end()
                ),
            );
            // Contributions can explicitly request another row from the same
            // inventory (e.g. a per-user account at the host destination).
            pending.parameters.insert(
                node(path, &f.name.span),
                rows.iter()
                    .map(|(n, r)| ((*n).clone(), node(path, &r.span)))
                    .collect(),
            );
        }
        for f in &m.families {
            self.declare(
                path,
                &f.name.span,
                format!("family {}]", &text[f.name.span.start..f.index_use.end]),
            );
            self.declare(path, &f.parameter.span, text[f.ty.span.clone()].to_owned());
            self.declare(path, &f.index_binding.span, "String".to_owned());
            self.link(path, &f.value_use, node(path, &f.parameter.span));
            self.link(path, &f.index_use, node(path, &f.index_binding.span));
            let mut params = BTreeMap::new();
            let mut current = Some(f);
            let mut seen = BTreeSet::new();
            while let Some(parent) = current {
                if !seen.insert(&parent.name.name) {
                    break;
                }
                params
                    .entry(parent.parameter.name.clone())
                    .or_insert_with(|| node(path, &parent.parameter.span));
                current = parent
                    .parent
                    .as_ref()
                    .and_then(|key| m.families.iter().find(|p| p.name.name == key.name));
            }
            pending.parameters.insert(node(path, &f.name.span), params);
        }
        for (k, body) in &m.contributions {
            if let Some(target) = families.get(&k.name) {
                self.link(path, &k.span, node(path, &target.span));
            }
            // Remember the token even for an independently authored contribution.
            self.occurrence(path, &k.span);
            if let Form::Module(inner) = &body.form {
                pending.contributions.insert(
                    node(path, &k.span),
                    inner
                        .params
                        .iter()
                        .map(|p| (p.key.name.clone(), node(path, &p.key.span)))
                        .collect(),
                );
            }
        }
    }

    fn index_file(
        &mut self,
        path: &Path,
        source: &str,
        file: &File,
        ctx: Option<&Context>,
        pending: &mut Pending,
    ) {
        let index = Index::new(file, source.len());
        let Ok(tokens) = parser::lex(source) else {
            return;
        };
        for (name, expr) in &file.config_modules {
            let span = &file.type_names[name];
            let after = tokens.partition_point(|t| t.span.start < span.end);
            let mut depth = 0;
            let body = tokens[after..].iter().find(|t| {
                match t.text {
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    "{" if depth == 0 => return true,
                    _ => (),
                };
                false
            });
            if let Some(body) = body {
                self.declare(
                    path,
                    span,
                    source[expr.span.start..body.span.start]
                        .trim_end()
                        .to_owned(),
                );
            }
        }
        for b in index.bindings.iter().filter(|b| !b.is_type) {
            self.link(path, &b.site, node(path, &b.site));
        }
        for e in &index.nodes {
            match &e.form {
                Form::Module(m) => {
                    self.module(path, source, m, pending);
                    for (prefix, span) in &m.namespace_imports {
                        let Some(ctx) = ctx else {
                            let key = node(path, span);
                            pending.external.insert(key.clone());
                            self.link(path, span, key);
                            continue;
                        };
                        if let Ok(sites) = ctx.modules_in(path, prefix, span) {
                            for (_, site) in sites {
                                let target = site.path(ctx);
                                pending.files.insert(target.clone());
                                self.link(path, span, (target, site.start));
                            }
                        }
                    }
                }
                Form::Var(name) => {
                    if let Some(binding) = index.binding(name, e.span.start, false)
                        && let Some(span) = if source.get(e.span.clone()) == Some(name.as_str()) {
                            Some(e.span.clone())
                        } else {
                            name_span(&tokens, e, name)
                        }
                    {
                        self.link(path, &span, node(path, &binding.site));
                    }
                }
                Form::ModuleRef(qualified) => {
                    if let Some(name) = qualified.last()
                        && let Some(span) = name_span(&tokens, e, name)
                    {
                        let Some(ctx) = ctx else {
                            pending.external.insert(node(path, &span));
                            self.link(path, &span, node(path, &span));
                            continue;
                        };
                        let Some(site) = ctx.config_exports.get(qualified) else {
                            continue;
                        };
                        let target = site.path(ctx);
                        pending.files.insert(target.clone());
                        // ModuleSite identifies the start of the 'module' expression.
                        // Resolve it to the final name token after indexing the provider.
                        self.link(path, &span, (target, site.start));
                    }
                }
                Form::Import(name) if ctx.is_some() && name.ends_with(".yax") => {
                    if let Ok(target) =
                        modules::source_path(path, name, modules::package_root(path), &e.span)
                    {
                        pending.files.insert(target);
                    }
                }
                _ => (),
            }
        }
    }

    fn build(docs: &Documents, path: &Path) -> Self {
        let project = docs
            .project(path)
            .unwrap_or_else(|_| Project::new(&docs.text));
        let mut queue = project.context.files.clone();
        let owner = modules::package_root(path);
        queue.extend(
            docs.text
                .keys()
                .filter(|p| modules::package_root(p) == owner)
                .cloned(),
        );
        queue.insert(path.into());
        let mut files = BTreeSet::new();
        let mut aliases = BTreeMap::<Node, BTreeSet<Node>>::new();
        let mut pending = Pending {
            files: queue,
            ..Pending::default()
        };
        let mut nav = Self::default();
        while let Some(file_path) = pending.files.pop_first() {
            if !files.insert(file_path.clone()) {
                continue;
            }
            let Ok(source) = modules::source(&docs.text, &file_path) else {
                continue;
            };
            let Ok(file) = parser::parse(&source) else {
                continue;
            };
            for (name, e) in &file.config_modules {
                aliases
                    .entry(node(&file_path, &e.span))
                    .or_default()
                    .insert(node(&file_path, &file.type_names[name]));
            }
            let provider = modules::package_root(&file_path)
                .filter(|p| Some(*p) != owner)
                .and_then(|p| project.context.provider_for(p));
            let ctx = provider.as_deref().unwrap_or(&project.context);
            nav.index_file(&file_path, &source, &file, Some(ctx), &mut pending);
        }
        if !pending.external.is_empty()
            || (!pending.contributions.is_empty() && !pending.parameters.is_empty())
        {
            for ((path, offset), targets) in project.family_links(&files) {
                if let Some(o) = nav.files.get_mut(&path).and_then(|f| f.get_mut(&offset)) {
                    o.targets.extend(targets);
                }
            }
        }
        for (site, params) in pending.contributions {
            let declarations = &nav.files[&site.0][&site.1].targets;
            for (name, local) in params {
                for decl in declarations {
                    if let Some(target) = pending.parameters.get(decl).and_then(|p| p.get(&name)) {
                        aliases
                            .entry(local.clone())
                            .or_default()
                            .insert(target.clone());
                    }
                }
            }
        }
        for occurrences in nav.files.values_mut() {
            for occurrence in occurrences.values_mut() {
                if occurrence.targets.iter().any(|t| aliases.contains_key(t)) {
                    occurrence.targets = std::mem::take(&mut occurrence.targets)
                        .into_iter()
                        .flat_map(|t| {
                            aliases
                                .get(&t)
                                .cloned()
                                .unwrap_or_else(|| BTreeSet::from([t]))
                        })
                        .collect();
                }
            }
        }
        nav
    }

    fn at(&self, path: &Path, offset: usize) -> Option<(Span, &BTreeSet<Node>)> {
        let (&start, o) = self.files.get(path)?.range(..=offset).next_back()?;
        (offset < o.end && !o.targets.is_empty()).then_some((start..o.end, &o.targets))
    }

    pub(super) fn signature(&self, path: &Path, offset: usize) -> Option<(Span, String)> {
        let (span, targets) = self.at(path, offset)?;
        let signatures: BTreeSet<_> = targets
            .iter()
            .filter_map(|t| self.signatures.get(t).cloned())
            .collect();
        (!signatures.is_empty()).then(|| {
            (
                span,
                signatures.into_iter().collect::<Vec<_>>().join("\n\n"),
            )
        })
    }
}

fn name_span(tokens: &[Token], expr: &Expr, name: &str) -> Option<Span> {
    let start = tokens.partition_point(|t| t.span.start < expr.span.start);
    tokens[start..]
        .iter()
        .take_while(|t| t.span.end <= expr.span.end)
        .filter(|t| t.kind == Kind::Word && t.text == name)
        .last()
        .map(|t| t.span.clone())
}

impl Documents {
    pub(super) fn navigation(&mut self, path: &Path, offset: usize, all_uses: bool) -> &Navigation {
        // Most cursor positions refer to a local binding, field or expression.
        // Only symbols that can cross files need a package-wide composition.
        let (local, external) = self.locals.entry(path.to_owned()).or_insert_with(|| {
            let mut nav = Navigation::default();
            let mut pending = Pending::default();
            if let Some(source) = self.text.get(path)
                && let Ok(file) = parser::parse(source)
            {
                nav.index_file(path, source, &file, None, &mut pending);
            }
            for (site, params) in pending.contributions {
                pending.external.insert(site);
                pending
                    .external
                    .extend(params.into_iter().map(|(_, site)| site));
            }
            (nav, pending.external)
        });
        let external_use = local
            .files
            .get(path)
            .and_then(|f| f.range(..=offset).next_back())
            .is_some_and(|(&start, o)| {
                offset < o.end
                    && (external.contains(&(path.into(), start))
                        || !external.is_disjoint(&o.targets)
                        || all_uses && o.targets.iter().any(|t| local.signatures.contains_key(t)))
            });
        if !external_use {
            return &self.locals[path].0;
        }

        let key = modules::package_root(path)
            .or(path.parent())
            .unwrap_or(path)
            .to_owned();
        if !self.navigation.contains_key(&key) {
            let _work = self
                .progress
                .as_ref()
                .map(|p| p.operation("Indexing Yax modules", path));
            let nav = Navigation::build(self, path);
            self.navigation.insert(key.clone(), nav);
        }
        &self.navigation[&key]
    }

    pub(super) fn symbol_locations(
        &mut self,
        path: &Path,
        method: &str,
        p: &Value,
    ) -> Option<Value> {
        let source = self.text.get(path)?;
        let offset = byte_offset(source, &p["position"])?;
        let nav = self.navigation(path, offset, method != "textDocument/definition");
        let (_, targets) = nav.at(path, offset)?;
        let mut sites = Vec::new();
        match method {
            "textDocument/definition" => {
                for (path, start) in targets {
                    let occurrence = nav.files.get(path)?.get(start)?;
                    sites.push((path.clone(), *start..occurrence.end));
                }
            }
            "textDocument/documentHighlight" => {
                let highlights: Vec<_> = nav.files[path]
                    .iter()
                    .filter(|(_, o)| !targets.is_disjoint(&o.targets))
                    .map(|(&start, o)| {
                        (
                            start..o.end,
                            if o.targets.contains(&(path.to_owned(), start)) {
                                3
                            } else {
                                2
                            },
                        )
                    })
                    .collect();
                let source = self.text.get(path)?;
                return Some(json!(
                    highlights
                        .into_iter()
                        .map(|(site, kind)| json!({"range":range(source,&site),"kind":kind}))
                        .collect::<Vec<_>>()
                ));
            }
            _ => {
                let include = p["context"]["includeDeclaration"].as_bool() == Some(true);
                for (file, occurrences) in &nav.files {
                    for (&start, o) in occurrences {
                        if !targets.is_disjoint(&o.targets)
                            && (include || !targets.contains(&(file.clone(), start)))
                        {
                            sites.push((file.clone(), start..o.end));
                        }
                    }
                }
            }
        }
        let mut locations: Vec<_> = sites
            .into_iter()
            .filter_map(|s| self.file_location(s))
            .collect();
        if method == "textDocument/definition" && locations.len() == 1 {
            locations.pop()
        } else {
            Some(json!(locations))
        }
    }
}
