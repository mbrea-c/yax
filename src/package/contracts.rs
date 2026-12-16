use super::*;
use crate::syntax::{Expr, File, Form, LambdaParam, StringPart};

// Collect the selected API of an input. Passing a record to an unknown function
// requires its complete shape. A chain of selections only requires its leaf.
type Paths = BTreeSet<Vec<String>>;
type Scope = BTreeMap<String, Vec<String>>;
fn selection(expr: &Expr, scope: &Scope) -> Option<Vec<String>> {
    match &expr.form {
        Form::Var(n) => scope.get(n).cloned(),
        Form::ModuleRef(p) if p.len() == 2 && p[0] == "input" => Some(vec![p[1].clone()]),
        Form::ComputedSelect(base, key) => {
            let Form::String(name) = &key.form else {
                return None;
            };
            let mut p = selection(base, scope)?;
            p.push(name.clone());
            Some(p)
        }
        Form::Select(base, k) => {
            let mut p = selection(base, scope)?;
            p.push(k.name.clone());
            Some(p)
        }
        _ => None,
    }
}
fn uses(expr: &Expr, scope: &Scope, paths: &mut Paths) {
    if let Some(path) = selection(expr, scope) {
        paths.insert(path);
        return;
    }
    match &expr.form {
        Form::Let(bindings, body) => {
            let mut local = scope.clone();
            for (n, _) in bindings {
                local.remove(&n.name);
            }
            for _ in 0..bindings.len() {
                let mut changed = false;
                for (n, v) in bindings {
                    if !local.contains_key(&n.name)
                        && let Some(p) = selection(v, &local)
                    {
                        local.insert(n.name.clone(), p);
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            for (_, v) in bindings {
                if selection(v, &local).is_none() {
                    uses(v, &local, paths)
                }
            }
            uses(body, &local, paths);
        }
        Form::Lambda(param, body) => {
            let mut local = scope.clone();
            match param {
                LambdaParam::Name(p) => {
                    local.remove(&p.key.name);
                }
                LambdaParam::Pattern(p) => {
                    if let Some(a) = &p.alias {
                        local.remove(&a.name);
                    }
                    for (f, _) in &p.fields {
                        local.remove(&f.key.name);
                    }
                    for (_, v) in &p.fields {
                        if let Some(v) = v {
                            uses(v, &local, paths)
                        }
                    }
                }
            }
            uses(body, &local, paths);
        }
        Form::Module(m) => {
            let mut local = scope.clone();
            for p in &m.params {
                local.remove(&p.key.name);
            }
            for (p, _) in &m.pattern.fields {
                local.remove(&p.key.name);
            }
            if let Some(alias) = &m.pattern.alias {
                local.remove(&alias.name);
            }
            for (expr, bindings) in m.scoped_expressions() {
                let mut inner = local.clone();
                for b in bindings {
                    inner.remove(&b.name);
                }
                uses(expr, &inner, paths);
            }
        }
        Form::Variant(_, _, fields) => {
            for (_, value) in fields {
                uses(value, scope, paths);
            }
        }
        Form::Match(target, arms) => {
            uses(target, scope, paths);
            for arm in arms {
                let mut local = scope.clone();
                for field in &arm.fields {
                    local.remove(&field.name);
                }
                uses(&arm.body, &local, paths);
            }
        }
        Form::Record(r) => {
            for (_, v) in &r.fields {
                uses(v, scope, paths)
            }
            for m in &r.methods {
                if let Some(body) = &m.body {
                    let mut local = scope.clone();
                    local.remove("self");
                    for p in &m.params {
                        local.remove(&p.key.name);
                    }
                    uses(body, &local, paths)
                }
            }
        }
        Form::Template { parts, .. } => {
            for x in parts {
                if let StringPart::Expression(v) = x {
                    uses(v, scope, paths)
                }
            }
        }
        Form::List(items) => {
            for v in items {
                uses(v, scope, paths)
            }
        }
        Form::Qualified(_, _, _, v)
        | Form::Generic(_, v)
        | Form::Specialize(v, _)
        | Form::Method(v, _, _)
        | Form::Select(v, _)
        | Form::Cast(v, _)
        | Form::ImportLookup(v) => uses(v, scope, paths),
        Form::KeyedField(a, b)
        | Form::ComputedSelect(a, b)
        | Form::Call(a, b)
        | Form::Binary(_, a, b) => {
            uses(a, scope, paths);
            uses(b, scope, paths);
        }
        Form::If(c, a, b) => {
            uses(c, scope, paths);
            uses(a, scope, paths);
            uses(b, scope, paths);
        }
        _ => {}
    }
}
fn demands(e: &Expr, alias: &str) -> Paths {
    match &e.form {
        Form::Let(_, body) => demands(body, alias),
        Form::Record(r) => {
            let mut out = Paths::new();
            for (keys, v) in &r.fields {
                if keys[0].name != "outputs" {
                    continue;
                }
                let Form::Lambda(param, body) = &v.form else {
                    return Paths::from([vec![]]);
                };
                let mut scope = Scope::new();
                match param {
                    LambdaParam::Name(p) => {
                        scope.insert(p.key.name.clone(), vec![]);
                    }
                    LambdaParam::Pattern(p) => {
                        if let Some(a) = &p.alias {
                            scope.insert(a.name.clone(), vec![]);
                        }
                        if p.fields.iter().any(|(p, _)| p.key.name == alias) {
                            scope.insert(alias.into(), vec![alias.into()]);
                        }
                    }
                }
                let mut all = Paths::new();
                uses(body, &scope, &mut all);
                for p in all {
                    if p.is_empty() {
                        out.insert(vec![]);
                    } else if p[0] == alias {
                        out.insert(p[1..].to_vec());
                    }
                }
            }
            out
        }
        _ => Paths::from([vec![]]),
    }
}
fn field(ty: &Type, path: &[String]) -> Option<Type> {
    let mut value = ty.clone();
    for key in path {
        value = match check::shape(&value).as_ref() {
            Type::Dyn => return Some(Type::Dyn),
            Type::Attrs(item) => *item.clone(),
            Type::Record(r) => r.get(key)?.clone(),
            _ => return None,
        }
    }
    Some(value)
}

pub(super) fn required(
    file: &File,
    alias: &str,
    original: &Api,
    replacement: &Api,
) -> Result<BTreeMap<String, Type>> {
    verify(demands(&file.body, alias), alias, original, replacement)
}

pub(super) fn lexical_required(
    file: &File,
    alias: &str,
    original: &Api,
    replacement: &Api,
) -> Result<BTreeMap<String, Type>> {
    let scope = if file.config_modules.contains_key(alias) {
        Scope::new()
    } else {
        Scope::from([(alias.to_owned(), vec![alias.to_owned()])])
    };
    let mut all = Paths::new();
    for e in std::iter::once(&file.body).chain(file.config_modules.values()) {
        uses(e, &scope, &mut all);
    }
    for m in file
        .implementations
        .iter()
        .flat_map(|b| &b.methods)
        .chain(file.interfaces.values().flat_map(|i| &i.methods))
    {
        if let Some(body) = &m.body {
            let mut scope = scope.clone();
            scope.remove("self");
            for p in &m.params {
                scope.remove(&p.key.name);
            }
            uses(body, &scope, &mut all);
        }
    }
    let paths = all
        .into_iter()
        .filter(|p| p.first().is_some_and(|n| n == alias))
        .map(|p| p[1..].to_vec())
        .collect();
    verify(paths, alias, original, replacement)
}
fn verify(
    paths: Paths,
    alias: &str,
    original: &Api,
    replacement: &Api,
) -> Result<BTreeMap<String, Type>> {
    let mut required = BTreeMap::new();
    for path in paths {
        let name = std::iter::once(alias)
            .chain(path.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(".");
        let want = field(&original.outputs, &path)
            .ok_or_else(|| format!("original input does not provide {name}"))?;
        let got = field(&replacement.outputs, &path)
            .ok_or_else(|| format!("replacement lacks required {name}: {want}"))?;
        if !check::satisfies(&want, &got) {
            return Err(format!(
                "incompatible replacement for {name}: requires {want}, found {got}"
            ));
        }
        required.insert(name, want);
    }
    Ok(required)
}
