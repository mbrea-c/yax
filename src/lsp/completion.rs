use super::index::*;
use super::*;
use crate::parser::{self, Kind, NameRole};
use crate::syntax::{Form, MethodAccess, Type, TypeForm};

// Complete against a parseable buffer even while the member name or its surrounding
// delimiters are unfinished. All edits returned to the editor use the original text.
fn parse_probe(text: &mut String) -> Option<Marked> {
    // Recover only at EOF. Each suffix completes one unfinished grammar construct.
    // A limit keeps a broken buffer from tying up the server.
    for _ in 0..16 {
        match marked(text) {
            Ok(parsed) => return Some(parsed),
            Err(e) if e.span.start == text.len() => {
                let suffix = match e.message.as_str() {
                    "expected ';'" => ";",
                    "expected ',' or '}'" | "expected '}'" | "expected an attribute name" => "}",
                    "expected ')'" => ")",
                    "expected ']'" => "]",
                    "expected '>'" => ">",
                    "expected an identifier" => " in null",
                    "expected 'else'" => " else null",
                    "expected an expression" => " null",
                    _ => return None,
                };
                text.push_str(suffix);
            }
            Err(_) => return None,
        }
    }
    None
}

fn suggestions(ty: &Type, method: Option<MethodAccess>) -> BTreeMap<String, (u8, String)> {
    let mut items = BTreeMap::new();
    let shape = crate::check::shape(ty);
    let fields = match shape.as_ref() {
        Type::Record(fields) | Type::Pattern { fields, .. } => Some(fields),
        _ => None,
    };
    if method.is_some() {
        if method == Some(MethodAccess::Unbound) && !ty.allows_unbound() {
            return items;
        }
        for name in crate::check::collections::method_names(&shape) {
            items.insert(name.into(), (METHOD, "builtin method".into()));
        }
        if let Some(Type::Record(methods)) = fields.and_then(|f| f.get("__methods")) {
            for (name, sig) in methods.iter().filter(|(name, _)| !name.contains("::")) {
                items.insert(name.clone(), (METHOD, sig.to_string()));
            }
        }
    } else if let Some(fields) = fields {
        for (name, field) in fields {
            items.insert(name.clone(), (FIELD, field.to_string()));
        }
    }
    items
}

impl Documents {
    fn import_paths(
        &self,
        path: &Path,
        text: &str,
        token: &Span,
        offset: usize,
    ) -> Option<Vec<Value>> {
        let prefix = &text[token.start..offset];
        if !["./", "../", "pkg/"].iter().any(|s| prefix.starts_with(s)) {
            return None;
        }
        let (dir, part) = prefix.rsplit_once('/')?;
        let root = crate::modules::package_root(path);
        let dir = crate::modules::source_path(path, &format!("{dir}/."), root, token).ok()?;
        let mut entries = BTreeMap::new();
        if let Ok(list) = std::fs::read_dir(&dir) {
            for entry in list.flatten() {
                let path = entry.path();
                let is_dir = path.is_dir();
                if is_dir
                    || matches!(
                        path.extension().and_then(|x| x.to_str()),
                        Some("yax" | "nix")
                    )
                {
                    entries.insert(entry.file_name(), is_dir);
                }
            }
        }
        for file in self
            .text
            .keys()
            .filter(|p| p.parent() == Some(dir.as_path()))
        {
            if let Some(name) = file.file_name() {
                entries.insert(name.to_owned(), false);
            }
        }
        let end = offset + text[offset..token.end].split('/').next()?.len();
        let replace = range(text, &(offset - part.len()..end));
        let mut result = Vec::new();
        for (name, folder) in entries {
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with(part)
                || name.starts_with('.') && !part.starts_with('.')
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
            {
                continue;
            }
            let new_text = if folder && !text[end..].starts_with('/') {
                format!("{name}/")
            } else {
                name.into()
            };
            result.push(json!({"label":name,"kind":if folder {19} else {17},"textEdit":{"range":replace,"newText":new_text}}));
        }
        Some(result)
    }

    pub(super) fn complete(&self, path: &Path, p: &Value) -> Option<Vec<Value>> {
        let source = self.text.get(path)?;
        let offset = byte_offset(source, p)?;
        let mut word = offset..offset;
        let mut after_import = false;
        for token in parser::scan(source) {
            let (span, path_token) = match &token {
                Ok(t) => (&t.span, t.kind == Kind::Path),
                Err(e) => (&e.span, true),
            };
            if after_import
                && path_token
                && span.start <= offset
                && offset <= span.end
                && let Some(items) = self.import_paths(path, source, span, offset)
            {
                return Some(items);
            }
            let Ok(t) = token else { break };
            if t.kind != Kind::Comment {
                after_import = t.kind == Kind::Word && t.text == "import";
            }
            if t.span.start > offset {
                break;
            }
            if t.kind == Kind::Word && t.span.start <= offset && offset <= t.span.end {
                word = t.span;
                break;
            }
            if t.span.contains(&offset)
                && matches!(
                    t.kind,
                    Kind::String | Kind::StringContent | Kind::Comment | Kind::Path | Kind::Lookup
                )
                || (offset == t.span.end && t.kind == Kind::Comment && !t.text.ends_with("*/"))
            {
                return Some(Vec::new());
            }
        }
        let prefix = &source[word.start..offset];
        let mut probe = source.clone();
        probe.replace_range(word.clone(), "yaxEditorCursor");
        let (file, roles) = parse_probe(&mut probe).or_else(|| {
            probe.truncate(word.start + "yaxEditorCursor".len());
            parse_probe(&mut probe)
        })?;
        let index = Index::new(&file, probe.len());
        let at = word.start;
        let mut items = BTreeMap::new();
        let member = index.member_at(at);
        let namespace = index.nodes.iter().find_map(|e| {
            let Form::Module(m) = &e.form else {
                return None;
            };
            let (parts, _) = m
                .namespace_imports
                .iter()
                .find(|(_, span)| span.contains(&at))?;
            let i = parts.iter().position(|n| n == "yaxEditorCursor")?;
            Some(&parts[..i])
        });
        if let Some(parts) = namespace {
            let owner = crate::modules::package_root(path)?;
            let cached = self.contexts.borrow();
            let recovered;
            let ctx = if let Some(ctx) = cached.get(owner) {
                ctx
            } else {
                let mut buffers = self.text.clone();
                buffers.insert(path.to_owned(), probe.clone());
                recovered = Project::in_workspace(&buffers, path, self.root.as_deref())
                    .ok()?
                    .context;
                &recovered
            };
            let mut suggest = |name: &str| {
                items.insert(name.to_owned(), (9, "module namespace".into()));
            };
            if parts.is_empty() {
                suggest("pkg");
                if !ctx.input_roots.is_empty() {
                    suggest("input");
                }
            }
            if let Some(parent) = ctx.qualify_namespace(path, parts) {
                for path in ctx
                    .namespaces
                    .range(parent.clone()..)
                    .take_while(|p| p.starts_with(&parent))
                {
                    if let Some(child) = path.get(parent.len()) {
                        suggest(child);
                    }
                }
            }
        } else if let Some((base, _, access)) = member {
            if access == Some(MethodAccess::Unbound)
                && let Form::Var(name) = &base.form
                && let Some(TypeForm::Enum(e)) = file.aliases.get(name).map(|a| &a.form)
            {
                for name in e.variants.keys() {
                    items.insert(name.clone(), (VARIANT, e.name.clone()));
                }
            }
            let mut buffers = self.text.clone();
            buffers.insert(path.to_owned(), probe);
            if let Ok(mut project) = Project::in_workspace(&buffers, path, self.root.as_deref())
                && let Some(ty) = project.expression_type(path, &base.span)
            {
                items.extend(suggestions(&ty, access));
            }
        } else {
            let is_type = roles.get(&at) == Some(&NameRole::Type);
            for b in index.visible(at, is_type).values() {
                items.insert(b.name.to_owned(), (b.kind, String::new()));
            }
            if !is_type {
                if let Some(owner) = crate::modules::package_root(path)
                    && let Some(ctx) = self.contexts.borrow().get(owner)
                {
                    for (name, api) in &ctx.inputs {
                        items
                            .entry(name.clone())
                            .or_insert((9, api.outputs.to_string()));
                    }
                }
                items.entry("evalModulesWith".into()).or_insert((
                    FUNCTION,
                    "Check and evaluate a module list with a locked evaluator".into(),
                ));
                for name in
                    file.interfaces
                        .keys()
                        .chain(file.aliases.iter().filter_map(|(name, a)| {
                            matches!(a.form, TypeForm::Struct(_) | TypeForm::Enum(_))
                                .then_some(name)
                        }))
                {
                    items
                        .entry(name.clone())
                        .or_insert((INTERFACE, "constructor".into()));
                }
            }
            let words: &[&str] = if is_type {
                parser::BUILTIN_TYPES
            } else {
                &[
                    "let",
                    "if",
                    "match",
                    "import",
                    "include",
                    "namespace",
                    "to",
                    "true",
                    "false",
                    "null",
                ]
            };
            for name in words {
                items
                    .entry((*name).into())
                    .or_insert((if is_type { INTERFACE } else { KEYWORD }, String::new()));
            }
        }
        let replace = range(source, &word);
        let mut result = Vec::new();
        for (name, (kind, detail)) in items {
            if !name.starts_with(prefix) {
                continue;
            }
            let bare = parser::lex(&name).is_ok_and(|ts| ts.len() == 2 && ts[0].kind == Kind::Word);
            let insert = if member.is_some() && !bare {
                crate::check::quote(&name)
            } else {
                name.clone()
            };
            result.push(json!({"label":name,"kind":kind,"detail":detail,"textEdit":{"range":replace,"newText":insert}}));
        }
        Some(result)
    }
}
