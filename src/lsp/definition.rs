use super::index::Index;
use super::*;
use crate::modules::{self, Context};
use crate::parser::{self, Kind, NameRole};
use crate::syntax::{Expr, File, Form, MethodAccess, Type};
use std::collections::BTreeSet;

type Site = (PathBuf, Span);

impl Documents {
    pub(super) fn file_location(&self, (path, site): Site) -> Option<Value> {
        let uri = self
            .versions
            .get(&path)
            .map(|(uri, _)| uri.clone())
            .or_else(|| Url::from_file_path(&path).ok().map(|u| u.to_string()))?;
        let target = if site == (0..0) {
            if !path.is_file() && !self.text.contains_key(&path) {
                return None;
            }
            range("", &site)
        } else {
            let source = modules::source(&self.text, &path).ok()?;
            source.get(site.clone())?;
            range(&source, &site)
        };
        Some(json!({"uri":uri,"range":target}))
    }

    fn type_site(
        &self,
        path: &Path,
        file: &File,
        name: &str,
        visited: &mut BTreeSet<PathBuf>,
    ) -> Option<Site> {
        if let Some(span) = file.type_names.get(name) {
            return Some((path.into(), span.clone()));
        }
        if crate::stdlib::prelude().contains_key(name) {
            let path = crate::stdlib::source_file("prelude.yax")?;
            let file = parser::parse_toolchain(crate::stdlib::PRELUDE).ok()?;
            return Some((path, file.type_names.get(name)?.clone()));
        }
        let import = file
            .imports
            .iter()
            .find(|i| i.names.iter().any(|k| k.name == name))?;
        if !visited.insert(path.to_owned()) {
            return None;
        }
        let project = self.project(path).ok()?;
        let target = if import.path[0] == "input" {
            let input = &import.path[1];
            let parts = &import.path[2..];
            if input == "std" && (parts == ["options"] || parts == ["inputs"]) {
                let path = crate::stdlib::source_file(&format!("{}.yax", parts[0]))?;
                let std =
                    parser::parse_toolchain(&modules::source(&self.text, &path).ok()?).ok()?;
                return Some((path, std.type_names.get(name)?.clone()));
            }
            project
                .context
                .inputs
                .get(input)?
                .modules
                .get(&parts.join("::"))?
                .get(name)?;
            let root = project.context.input_roots.get(input)?;
            let provider = self.project(&root.join("package.yax")).ok()?;
            let mut qualified = parts.to_vec();
            qualified.push(name.to_owned());
            provider.context.exports.get(&qualified)?.path.clone()
        } else {
            let (target, exported) = project
                .context
                .type_module(path, &import.path[1..], name, &self.text, &import.span)
                .ok()?;
            let other = parser::parse(&modules::source(&self.text, &target).ok()?).ok()?;
            if !project
                .context
                .visible_type(path, &target, name, &other, exported)
            {
                return None;
            }
            return self.type_site(&target, &other, name, visited);
        };
        let other = parser::parse(&modules::source(&self.text, &target).ok()?).ok()?;
        self.type_site(&target, &other, name, visited)
    }

    fn type_member(&self, path: &Path, file: &File, owner: &str, name: &str) -> Option<Site> {
        let (decl, _) = self.type_site(path, file, owner, &mut BTreeSet::new())?;
        let imported;
        let file = if decl == path {
            file
        } else {
            imported = parser::parse(&modules::source(&self.text, &decl).ok()?).ok()?;
            &imported
        };
        let site = if file
            .aliases
            .get(owner)
            .is_some_and(|a| matches!(a.form, crate::syntax::TypeForm::Enum(_)))
        {
            file.member_names.get(&(owner.into(), name.into()))?
        } else {
            &file
                .interfaces
                .get(owner)?
                .methods
                .iter()
                .find(|m| m.key.name == name)?
                .key
                .span
        };
        Some((decl, site.clone()))
    }

    fn input_member(
        &self,
        path: &Path,
        index: &Index,
        binding: &super::index::Binding,
        keys: &[&str],
        method: bool,
        seen: &mut BTreeSet<(PathBuf, usize, usize)>,
    ) -> Option<Site> {
        use crate::syntax::LambdaParam;
        if path.file_name()? != "package.yax" {
            return None;
        }
        let (param, _) = crate::check::output_lambda(&index.file.body)?;
        let (name, rest) = match param {
            LambdaParam::Name(p) if p.key.span == binding.site => {
                keys.split_first().map(|(n, rest)| (*n, rest))?
            }
            LambdaParam::Pattern(p) if p.alias.as_ref().is_some_and(|k| k.span == binding.site) => {
                keys.split_first().map(|(n, rest)| (*n, rest))?
            }
            LambdaParam::Pattern(p) if p.fields.iter().any(|(f, _)| f.key.span == binding.site) => {
                (binding.name, keys)
            }
            _ => return None,
        };
        self.package_member(path, name, rest, method, seen)
    }

    fn package_member(
        &self,
        path: &Path,
        name: &str,
        rest: &[&str],
        method: bool,
        seen: &mut BTreeSet<(PathBuf, usize, usize)>,
    ) -> Option<Site> {
        let ctx = self.project(path).ok()?.context;
        let target = ctx.input_roots.get(name)?.join("package.yax");
        if rest.is_empty() {
            return Some((target, 0..0));
        }
        let text = modules::source(&self.text, &target).ok()?;
        let file = parser::parse(&text).ok()?;
        let (_, body) = crate::check::output_lambda(&file.body)?;
        self.field_site(
            &target,
            &Index::new(&file, text.len()),
            body,
            rest,
            method,
            seen,
        )
    }

    // Follow only source-resolvable selections. A computed field or a call can
    // choose an arbitrary implementation at runtime.
    fn field_site(
        &self,
        path: &Path,
        index: &Index,
        expr: &Expr,
        keys: &[&str],
        method: bool,
        seen: &mut BTreeSet<(PathBuf, usize, usize)>,
    ) -> Option<Site> {
        if !seen.insert((path.to_owned(), expr.span.start, expr.span.end)) {
            return None;
        }
        match &expr.form {
            Form::Let(_, body) | Form::Cast(body, _) => {
                self.field_site(path, index, body, keys, method, seen)
            }
            Form::ModuleRef(p) if p.len() == 2 && p[0] == "input" => {
                self.package_member(path, &p[1], keys, method, seen)
            }
            Form::Var(n) => {
                let Some(binding) = index.binding(n, expr.span.start, false) else {
                    return self.package_member(path, n, keys, method, seen);
                };
                if let Some(v) = binding.value {
                    return self.field_site(path, index, v, keys, method, seen);
                }
                if keys.len() == 1 && !method {
                    for node in &index.nodes {
                        if let Form::Lambda(crate::syntax::LambdaParam::Pattern(p), _) = &node.form
                            && p.alias.as_ref().is_some_and(|k| k.span == binding.site)
                            && let Some((param, _)) =
                                p.fields.iter().find(|(p, _)| p.key.name == keys[0])
                        {
                            return Some((path.into(), param.key.span.clone()));
                        }
                    }
                }
                self.input_member(path, index, binding, keys, method, seen)
            }
            Form::Select(base, k) => {
                let mut full = vec![k.name.as_str()];
                full.extend_from_slice(keys);
                self.field_site(path, index, base, &full, method, seen)
            }
            Form::Record(r) => {
                if method && keys.len() == 1 {
                    return r
                        .methods
                        .iter()
                        .find(|m| m.key.name == keys[0])
                        .map(|m| (path.into(), m.key.span.clone()));
                }
                for (k, v) in &r.fields {
                    let shared = k.len().min(keys.len());
                    if !k.iter().zip(keys).take(shared).all(|(a, b)| a.name == *b) {
                        continue;
                    }
                    if shared == keys.len() {
                        return Some((path.into(), k[shared - 1].span.clone()));
                    }
                    return self.field_site(path, index, v, &keys[shared..], method, seen);
                }
                None
            }
            Form::Import(p) => {
                let target =
                    modules::source_path(path, p, modules::package_root(path), &expr.span).ok()?;
                if target.extension()?.to_str()? != "yax" {
                    return None;
                }
                let source = modules::source(&self.text, &target).ok()?;
                let file = parser::parse(&source).ok()?;
                let index = Index::new(&file, source.len());
                self.field_site(&target, &index, &file.body, keys, method, seen)
            }
            _ => None,
        }
    }

    fn declared_member(
        &self,
        ctx: &Context,
        ty: &Type,
        name: &str,
        method: bool,
        qualifier: Option<&str>,
    ) -> Option<Site> {
        let (owner, source, type_name) = if let Type::Named(n) = ty {
            let provider = if method {
                let (slot, _) = n.choose(qualifier, name).ok()?;
                n.providers.get(slot).unwrap_or(&n.source)
            } else {
                &n.source
            };
            (&n.owner, provider, &n.name)
        } else {
            let info = ty.contract_info()?;
            (&info.owner, &info.source, &info.name)
        };
        let path = if owner == crate::stdlib::OWNER {
            crate::stdlib::source_file(source.to_str()?)?
        } else if owner.is_empty() && ctx.root.is_none() {
            source.clone()
        } else {
            if source
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                return None;
            }
            ctx.package_roots.get(owner)?.join(source)
        };
        let file = parser::parse(&modules::source(&self.text, &path).ok()?).ok()?;
        if method {
            let mut matches = file
                .implementations
                .iter()
                .filter(|b| {
                    &b.target.name == type_name
                        && qualifier.is_none_or(|q| {
                            b.contract
                                .as_ref()
                                .is_some_and(|c| q.rsplit("::").next() == Some(&c.name))
                        })
                })
                .flat_map(|b| &b.methods)
                .filter(|m| m.key.name == name);
            if let Some(m) = matches.next()
                && matches.next().is_none()
            {
                return Some((path, m.key.span.clone()));
            }
        }
        if let Some(i) = file.interfaces.get(type_name) {
            let key = if method {
                &i.methods.iter().find(|m| m.key.name == name)?.key
            } else {
                &i.fields.iter().find(|(k, _)| k.name == name)?.0
            };
            return Some((path, key.span.clone()));
        }
        if method {
            return None;
        }
        Some((
            path,
            file.member_names
                .get(&(type_name.clone(), name.into()))?
                .clone(),
        ))
    }

    pub(super) fn definition(&self, path: &Path, p: &Value) -> Option<Value> {
        let source = self.text.get(path)?;
        let offset = byte_offset(source, p)?;
        let tokens = parser::lex(source).ok()?;
        let token = tokens.iter().find(|t| t.span.contains(&offset))?;
        if token.kind == Kind::Path {
            let target =
                modules::source_path(path, token.text, modules::package_root(path), &token.span)
                    .ok()?;
            return self.file_location((target, 0..0));
        }
        let (file, roles) = marked(source).ok()?;
        let index = Index::new(&file, source.len());
        if let Some(declaration) = file.modules.get(token.text)
            && declaration.span == token.span
        {
            let dir = if path.file_name()? == "package.yax" {
                path.parent()?.to_owned()
            } else {
                path.with_extension("")
            };
            let file = dir.join(token.text).with_extension("yax");
            if let Some(location) = self.file_location((file, 0..0)) {
                return Some(location);
            }
            if declaration.recursive {
                let project = self.project(path).ok()?;
                let mut prefix = project.context.mounts.get(path)?.clone();
                prefix.push(token.text.to_owned());
                let mut locations: Vec<_> = project
                    .context
                    .mounts
                    .iter()
                    .filter(|(_, name)| name.starts_with(&prefix))
                    .filter_map(|(path, _)| self.file_location((path.clone(), 0..0)))
                    .collect();
                return if locations.len() == 1 {
                    locations.pop()
                } else {
                    Some(json!(locations))
                };
            }
        }
        if let Some((base, key, access)) = index.member_at(offset) {
            let mut site = self.field_site(
                path,
                &index,
                base,
                &[&key.name],
                access.is_some(),
                &mut BTreeSet::new(),
            );
            if site.is_none()
                && access == Some(MethodAccess::Unbound)
                && let Form::Var(name) = &base.form
            {
                site = self.type_member(path, &file, name, &key.name);
            }
            if site.is_none() {
                let mut project = self.project(path).ok()?;
                let ty = project.expression_type(path, &base.span)?;
                site =
                    self.declared_member(&project.context, &ty, &key.name, access.is_some(), None);
                if site.is_none()
                    && access.is_some()
                    && crate::check::collections::method_names(&ty).any(|n| n == key.name)
                {
                    let path = crate::stdlib::source_file("collections.yax")?;
                    let std =
                        parser::parse_toolchain(&modules::source(&self.text, &path).ok()?).ok()?;
                    let m = std
                        .implementations
                        .iter()
                        .flat_map(|b| &b.methods)
                        .find(|m| m.key.name == key.name)?;
                    site = Some((path, m.key.span.clone()));
                }
            }
            return self.file_location(site?);
        }
        for e in &index.nodes {
            match &e.form {
                Form::ModuleRef(qualified) if e.span.contains(&offset) => {
                    let ctx = self.project(path).ok()?.context;
                    if qualified.len() == 2 && qualified[0] == "input" {
                        return self.file_location((
                            ctx.input_roots.get(&qualified[1])?.join("package.yax"),
                            0..0,
                        ));
                    }
                    let path = ctx.config_exports.get(qualified)?.path(&ctx);
                    let syntax = parser::parse(&modules::source(&self.text, &path).ok()?).ok()?;
                    let span = syntax.type_names.get(qualified.last()?)?.clone();
                    return self.file_location((path, span));
                }
                Form::Variant(ty, key, _) if key.span.contains(&offset) => {
                    return self.file_location(self.type_member(path, &file, &ty.name, &key.name)?);
                }
                Form::Match(_, arms) => {
                    for arm in arms {
                        if let Some((ty, tag)) = &arm.variant
                            && tag.span.contains(&offset)
                        {
                            return self.file_location(
                                self.type_member(path, &file, &ty.name, &tag.name)?,
                            );
                        }
                    }
                }
                Form::Qualified(_, contract, key, base) if key.span.contains(&offset) => {
                    let mut project = self.project(path).ok()?;
                    let ty = project.expression_type(path, &base.span)?;
                    let (decl_path, _) =
                        self.type_site(path, &file, &contract.name, &mut BTreeSet::new())?;
                    let id = project.context.enum_id(&decl_path, &contract.name);
                    return self.file_location(self.declared_member(
                        &project.context,
                        &ty,
                        &key.name,
                        true,
                        Some(&id),
                    )?);
                }
                _ => {}
            }
        }
        if let Some(b) = index
            .bindings
            .iter()
            .find(|b| !b.is_type && b.site == token.span)
        {
            return self.file_location((path.into(), b.site.clone()));
        }
        let role = roles.get(&token.span.start);
        let site = if role == Some(&NameRole::Type) {
            index
                .binding(token.text, offset, true)
                .filter(|b| b.kind == super::index::TYPE_PARAMETER)
                .map(|b| (path.into(), b.site.clone()))
                .or_else(|| self.type_site(path, &file, token.text, &mut BTreeSet::new()))
        } else if matches!(
            role,
            Some(NameRole::Variable | NameRole::Parameter | NameRole::Function)
        ) || index
            .nodes
            .iter()
            .any(|e| matches!(&e.form,Form::Var(n) if n == token.text && e.span.contains(&offset)))
        {
            index
                .binding(token.text, offset, false)
                .map(|b| (path.into(), b.site.clone()))
                .or_else(|| {
                    file.type_names
                        .get(token.text)
                        .map(|s| (path.into(), s.clone()))
                })
                .or_else(|| self.package_member(path, token.text, &[], false, &mut BTreeSet::new()))
        } else {
            None
        };
        self.file_location(site?)
    }
}
