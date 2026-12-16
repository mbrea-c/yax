use crate::syntax::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub struct Value {
    pub ty: Type,
    pub nix: String,
}
impl Value {
    pub fn new(ty: Type, nix: String) -> Self {
        Self { ty, nix }
    }
}

pub(crate) fn nix_float(n: f64) -> String {
    // The Nix lexer rejects subnormal literals, although its evaluator and
    // JSON decoder can represent them. Keep ordinary literals readable.
    let repr = format!("{n:?}");
    if n.is_subnormal() {
        return format!("(builtins.fromJSON {})", quote(&repr));
    }
    if let Some((mantissa, exponent)) = repr.split_once('e')
        && !mantissa.contains('.')
    {
        return format!("({mantissa}.0e{exponent})");
    }
    format!("({repr})")
}

fn render_template<E>(
    indented: bool,
    parts: &[StringPart],
    mut expression: impl FnMut(&Expr) -> std::result::Result<String, E>,
) -> std::result::Result<String, E> {
    let delim = if indented { "''" } else { "\"" };
    let mut code = delim.to_owned();
    for part in parts {
        match part {
            StringPart::Text(t) if indented => code.push_str(t),
            // A trailing dollar must not swallow the next interpolation.
            StringPart::Text(t) => code.push_str(&escaped_string(t).replace('$', "\\$")),
            StringPart::Expression(x) => {
                code.push_str("${");
                code.push_str(&expression(x)?);
                code.push('}');
            }
        }
    }
    code.push_str(delim);
    Ok(code)
}

fn escaped_string(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
        .replace('"', "\\\"")
}

pub fn quote(s: &str) -> String {
    let escaped = escaped_string(s).replace("${", "\\${");
    format!("\"{escaped}\"")
}

// Nix paths are relative to the emitted file, including when -o relocates it.
pub fn relative(from: &Path, to: &Path) -> String {
    let a: Vec<_> = from.components().collect();
    let b: Vec<_> = to.components().collect();
    let shared = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut path = PathBuf::from(".");
    for _ in shared..a.len() {
        path.push("..")
    }
    for c in &b[shared..] {
        path.push(c.as_os_str())
    }
    path.to_string_lossy().into_owned()
}
pub fn nix_path(dir: &Path, target: &Path) -> String {
    let path = relative(dir, target);
    if path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"./_+-".contains(&b))
        && path != "."
    {
        path
    } else {
        format!("(./. + {})", quote(&format!("/{}", path)))
    }
}
type Aliases = BTreeMap<String, Annotation>;
pub(crate) type Types = BTreeMap<String, Type>;
mod generics;
pub(crate) use generics::shape;
pub(crate) mod collections;
pub(crate) mod config;
mod interfaces;
mod nominal;
mod patterns;
mod tagged;
pub(crate) use interfaces::Defaults;
use interfaces::{function, interface_annotation, merge_shapes};
pub(crate) use nominal::external_impls;

fn resolve(
    a: &Annotation,
    aliases: &Aliases,
    cache: &mut Types,
    visiting: &mut BTreeSet<String>,
) -> Result<Type> {
    resolve_scoped(a, aliases, cache, visiting, &Types::new(), None)
}
fn resolve_scoped(
    a: &Annotation,
    aliases: &Aliases,
    cache: &mut Types,
    visiting: &mut BTreeSet<String>,
    scope: &Types,
    enclosing: Option<(&str, usize)>,
) -> Result<Type> {
    let recurse = |a: &Annotation, cache: &mut Types, visiting: &mut BTreeSet<String>| {
        resolve_scoped(a, aliases, cache, visiting, scope, enclosing)
    };
    Ok(match &a.form {
        TypeForm::Receiver => Type::Receiver,
        TypeForm::Unit => Type::Unit,
        TypeForm::Function(a, b) => Type::Function(
            Box::new(recurse(a, cache, visiting)?),
            Box::new(recurse(b, cache, visiting)?),
        ),
        TypeForm::Union(parts) => Type::union(
            parts
                .iter()
                .map(|p| recurse(p, cache, visiting))
                .collect::<Result<Vec<_>>>()?,
        ),
        TypeForm::Intersection(parts) | TypeForm::Merge(parts) => {
            let contract = matches!(a.form, TypeForm::Intersection(_));
            let mut members = Vec::new();
            let mut duplicates = BTreeSet::new();
            let mut operation_names = BTreeSet::new();
            let mut fields = Types::new();
            for part in parts {
                let part_type = recurse(part, cache, visiting)?;
                let Type::Record(mut next) = generics::shape(&part_type).into_owned() else {
                    return Err(Error::at(
                        part.span.clone(),
                        "an intersection requires record types",
                    ));
                };
                if contract {
                    if let Some(Type::Record(methods)) = next.get_mut("__methods") {
                        methods.retain(|k, _| {
                            if operation_names.insert(k.clone()) {
                                true
                            } else {
                                duplicates.insert(k.clone());
                                false
                            }
                        });
                    }
                    members.push(part_type);
                }
                merge_shapes(&mut fields, next, &part.span)?;
            }
            if contract {
                if let Some(Type::Record(methods)) = fields.get_mut("__methods") {
                    methods.retain(|k, _| !duplicates.contains(k));
                }
                Type::Intersection(members, Box::new(Type::OpenRecord(fields)))
            } else {
                Type::OpenRecord(fields)
            }
        }
        TypeForm::Resolved(t) => t.clone(),
        TypeForm::Attrs(t) => Type::Attrs(Box::new(recurse(t, cache, visiting)?)),
        TypeForm::List(t) => Type::List(Box::new(recurse(t, cache, visiting)?)),
        TypeForm::Record(fields) | TypeForm::OpenRecord(fields) => {
            let fields = fields
                .iter()
                .map(|(k, v)| Ok((k.clone(), recurse(v, cache, visiting)?)))
                .collect::<Result<_>>()?;
            if matches!(a.form, TypeForm::OpenRecord(_)) {
                Type::OpenRecord(fields)
            } else {
                Type::Record(fields)
            }
        }
        TypeForm::Value(inner) => {
            let ty = recurse(inner, cache, visiting)?;
            if matches!(
                ty,
                Type::Contract(..) | Type::Applied(..) | Type::Recursive(..)
            ) && (ty.contract_id().is_some() || matches!(ty, Type::Recursive(..)))
            {
                let name = match &inner.form {
                    TypeForm::Name(n) => n.as_str(),
                    TypeForm::Apply(k, _) => k.name.as_str(),
                    _ => "interface",
                };
                return Err(Error::at(
                    a.span.clone(),
                    format!("use dyn {name} when an interface is a value type"),
                ));
            }
            ty
        }
        TypeForm::Contract(id, inner) => {
            let mut local = scope.clone();
            local.insert("Self".into(), Type::Receiver);
            Type::Contract(
                id.clone(),
                Box::new(resolve_scoped(
                    inner, aliases, cache, visiting, &local, enclosing,
                )?),
            )
        }
        TypeForm::View(inner) => {
            let contract = recurse(inner, cache, visiting)?;
            let name = match &inner.form {
                TypeForm::Name(n) => n.clone(),
                TypeForm::Apply(..) => contract.to_string(),
                _ => return Err(Error::at(a.span.clone(), "dyn requires an interface")),
            };
            if contract.contract_id().is_none() && !matches!(contract, Type::Recursive(..)) {
                return Err(Error::at(a.span.clone(), "dyn requires an interface"));
            }
            Type::View(name, Box::new(contract))
        }
        TypeForm::Struct(fields) => Type::Record(
            fields
                .iter()
                .map(|(k, v)| Ok((k.clone(), recurse(v, cache, visiting)?)))
                .collect::<Result<_>>()?,
        ),
        TypeForm::Nominal(declaration) => {
            let NominalDecl {
                id,
                name,
                owner,
                source,
                data,
                blocks,
                extensions,
            } = declaration.as_ref();
            let data = recurse(data, cache, visiting)?;
            if let Type::Enum(ty) = &data
                && let Some((variant, _)) = ty
                    .variants
                    .iter()
                    .find(|(_, fs)| fs.contains_key("__methods"))
            {
                return Err(Error::at(
                    a.span.clone(),
                    format!(
                        "{}::{variant} declares __methods, which conflicts with its method table",
                        ty.name
                    ),
                ));
            }
            let mut method_scope = scope.clone();
            method_scope.insert(name.clone(), Type::Receiver);
            method_scope.insert("Self".into(), Type::Receiver);
            let mut methods = Types::new();
            let mut inherited = Vec::new();
            for block in blocks {
                let mut required = Types::new();
                if let Some(key) = &block.contract {
                    let contract = resolve_scoped(
                        &block.contract_annotation().unwrap(),
                        aliases,
                        cache,
                        visiting,
                        &method_scope,
                        enclosing,
                    )?;
                    if contract.contract_id().is_none() {
                        return Err(Error::at(key.span.clone(), "impl requires an interface"));
                    }
                    required = nominal::requirements(&contract);
                }
                for method in &block.methods {
                    let sig = if let Some(sig) = required.remove(&method.key.name) {
                        sig
                    } else {
                        resolve_scoped(
                            &interfaces::method_annotation(method),
                            aliases,
                            cache,
                            visiting,
                            &method_scope,
                            enclosing,
                        )?
                    };
                    let qualifier = block
                        .contract
                        .as_ref()
                        .and_then(|k| cache.get(&k.name))
                        .and_then(Type::contract_id);
                    let slot = nominal::slot(qualifier, &method.key.name);
                    if methods.insert(slot, sig).is_some() {
                        return Err(Error::at(
                            method.key.span.clone(),
                            format!("duplicate implementation of {}", method.key.name),
                        ));
                    }
                }
                if let Some(info) = block
                    .contract
                    .as_ref()
                    .and_then(|c| cache.get(&c.name))
                    .and_then(Type::contract_info)
                {
                    inherited.extend(
                        required
                            .into_iter()
                            .filter(|(name, _)| info.defaults.contains(name))
                            .map(|(k, v)| (info.id.clone(), k, v)),
                    );
                }
            }
            let mut providers = BTreeMap::new();
            for (slot, (ty, path)) in extensions {
                if methods.insert(slot.clone(), ty.clone()).is_some() {
                    return Err(Error::at(
                        a.span.clone(),
                        format!("duplicate implementation of {slot}"),
                    ));
                }
                providers.insert(slot.clone(), path.clone());
            }
            for (contract, key, ty) in inherited {
                if !methods.contains_key(&nominal::slot(None, &key)) {
                    methods
                        .entry(nominal::slot(Some(&contract), &key))
                        .or_insert(ty);
                }
            }
            Type::Named(Box::new(NamedType {
                id: id.clone(),
                name: name.clone(),
                owner: owner.clone(),
                source: source.clone(),
                providers,
                data,
                methods,
            }))
        }
        TypeForm::Enum(decl) => Type::Enum(EnumType {
            id: decl.id.clone(),
            name: decl.name.clone(),
            variants: decl
                .variants
                .iter()
                .map(|(tag, fields)| {
                    let types = fields
                        .iter()
                        .map(|(name, field)| Ok((name.clone(), recurse(field, cache, visiting)?)))
                        .collect::<Result<_>>()?;
                    Ok((tag.clone(), types))
                })
                .collect::<Result<_>>()?,
        }),
        TypeForm::Name(n) if n == "Module" => Type::Module,
        TypeForm::Name(n) => {
            if let Some(t) = scope.get(n) {
                return Ok(t.clone());
            }
            let ty = resolve_name(n, &a.span, aliases, cache, visiting)?;
            if matches!(ty, Type::Template(..)) {
                return Err(Error::at(
                    a.span.clone(),
                    format!("missing type arguments for {n}"),
                ));
            }
            ty
        }
        TypeForm::Apply(key, args) => {
            let args = args
                .iter()
                .map(|t| recurse(t, cache, visiting))
                .collect::<Result<Vec<_>>>()?;
            if let Some((name, count)) = enclosing
                && name == key.name
            {
                generics::arity(count, args.len(), &a.span)?;
                Type::Recursive(name.into(), args)
            } else {
                let schema = resolve_name(&key.name, &key.span, aliases, cache, visiting)?;
                generics::apply(&schema, args, &a.span)?
            }
        }
        TypeForm::Template(key, ps, body) => {
            let ids = generics::parameter_ids(ps);
            let (local, bounds) = bound_scope(ps, aliases, cache, visiting, scope)?;
            let body = resolve_scoped(
                body,
                aliases,
                cache,
                visiting,
                &local,
                Some((&key.name, ps.len())),
            )?;
            Type::Template(
                key.name.clone(),
                ids,
                Box::new(generics::constrained(bounds, body)),
            )
        }
        TypeForm::Poly(ps, body) => {
            let ids = generics::parameter_ids(ps);
            let (local, bounds) = bound_scope(ps, aliases, cache, visiting, scope)?;
            generics::poly(
                &ids,
                generics::constrained(
                    bounds,
                    resolve_scoped(body, aliases, cache, visiting, &local, enclosing)?,
                ),
            )
        }
    })
}

fn bound_scope(
    params: &[TypeParameter],
    aliases: &Aliases,
    cache: &mut Types,
    visiting: &mut BTreeSet<String>,
    scope: &Types,
) -> Result<(Types, Types)> {
    let mut local = scope.clone();
    let mut bounds = Types::new();
    let ids = generics::parameter_ids(params);
    generics::bind(&mut local, &ids);
    for (p, id) in params.iter().zip(ids) {
        if let Some(a) = &p.bound {
            let annotation = if matches!(a.form, TypeForm::Intersection(_)) {
                a.clone()
            } else {
                Annotation {
                    span: a.span.clone(),
                    form: TypeForm::View(Box::new(a.clone())),
                }
            };
            let bound = resolve_scoped(&annotation, aliases, cache, visiting, &local, None)?;
            bounds.insert(id.clone(), bound.clone());
            local.insert(p.name.clone(), Type::Bound(id, Box::new(bound)));
        }
    }
    Ok((local, bounds))
}
fn resolve_name(
    name: &str,
    span: &Span,
    aliases: &Aliases,
    cache: &mut Types,
    visiting: &mut BTreeSet<String>,
) -> Result<Type> {
    match name {
        "int" | "Int" => Ok(Type::Int),
        "float" | "Float" => Ok(Type::Float),
        "bool" | "Bool" => Ok(Type::Bool),
        "str" | "String" => Ok(Type::String),
        "Package" => Ok(Type::Package),
        "Json" => Ok(Type::Json),
        "path" | "Path" => Ok(Type::Path),
        "any" | "Dyn" => Ok(Type::Dyn),
        _ => {
            if let Some(t) = cache.get(name) {
                return Ok(t.clone());
            }
            let def = aliases
                .get(name)
                .ok_or_else(|| Error::at(span.clone(), format!("unknown type {name}")))?;
            if !visiting.insert(name.into()) {
                return Err(Error::at(
                    span.clone(),
                    format!("cyclic type alias or enum {name}"),
                ));
            }
            let ty = resolve(def, aliases, cache, visiting)?;
            visiting.remove(name);
            cache.insert(name.into(), ty.clone());
            Ok(ty)
        }
    }
}

pub(crate) fn accepts(expected: &Type, actual: &Type) -> bool {
    compatible(expected, actual, true)
}

fn compatible(expected: &Type, actual: &Type, check_receivers: bool) -> bool {
    compare(expected, actual, check_receivers, false)
}
pub fn satisfies(expected: &Type, actual: &Type) -> bool {
    compare(expected, actual, true, true)
}
fn compare(expected: &Type, actual: &Type, check_receivers: bool, strict: bool) -> bool {
    compare_inner(expected, actual, check_receivers, strict, &[])
}
fn compare_inner(
    expected: &Type,
    actual: &Type,
    check_receivers: bool,
    strict: bool,
    seen: &[(Type, Type)],
) -> bool {
    if expected == actual {
        return true;
    }
    let fits = |e: &Type, a: &Type| compare_inner(e, a, check_receivers, strict, seen);
    match (expected, actual) {
        (Type::Attrs(item), Type::Observed(base, fields)) => {
            fits(expected, base) && fields.values().all(|v| fits(item, v))
        }
        (Type::Record(required), Type::Observed(base, fields))
            if matches!(base.as_ref(), Type::Attrs(_)) =>
        {
            required
                .iter()
                .all(|(key, ty)| fields.get(key).is_some_and(|actual| fits(ty, actual)))
        }
        (_, Type::Observed(base, _)) => fits(expected, base),
        (Type::Observed(base, _), _) => fits(base, actual),
        (_, Type::Union(parts)) => parts.iter().all(|p| fits(expected, p)),
        (Type::Union(parts), _) => parts.iter().any(|p| fits(p, actual)),
        (Type::Module, Type::ModuleValue { .. }) => true,
        (Type::Object(id, a), Type::Object(other, b)) => id == other && a == b,
        (Type::Named(n), Type::Named(m)) => n.id == m.id,
        (Type::Object(..) | Type::Named(_), _) => false,
        (Type::Intersection(parts, _), _) => parts.iter().all(|p| fits(p, actual)),
        (_, Type::Intersection(parts, body)) => {
            parts.iter().any(|p| fits(expected, p)) || fits(expected, body)
        }
        (Type::Constraints(bs, a), Type::Constraints(cs, b)) => bs == cs && fits(a, b),
        (Type::Contract(info, body), Type::Named(n)) => {
            fits(body, &Type::Record(n.contract_fields(&info.id)))
        }
        (Type::Contract(_, body), _) => fits(body, actual),
        (_, Type::Contract(_, body)) => fits(expected, body),
        (Type::View(_, body), Type::Named(_)) => fits(body, actual),
        (Type::View(_, shape), _) => fits(shape, actual),
        (_, Type::Object(_, data) | Type::View(_, data) | Type::Bound(_, data)) => {
            fits(expected, data)
        }
        (_, Type::Named(n)) => fits(expected, &Type::Record(n.fields())),
        (Type::Record(_), Type::Enum(e)) => fits(expected, &Type::Record(e.common_fields())),
        (
            Type::Json,
            Type::Unit | Type::Bool | Type::Int | Type::Float | Type::String | Type::Path,
        ) => true,
        (Type::Json, Type::List(t) | Type::Attrs(t)) => fits(expected, t),
        (Type::Json, Type::Record(fields)) => fields.values().all(|t| fits(expected, t)),
        (Type::Attrs(a), Type::Attrs(b)) => fits(a, b),
        (Type::Attrs(t), Type::Record(fields)) => fields.values().all(|v| fits(t, v)),
        (Type::Attrs(t), Type::OpenRecord(_)) => **t == Type::Dyn,
        (Type::OpenRecord(fields) | Type::Record(fields), Type::Attrs(_)) => fields.is_empty(),
        (Type::OpenRecord(_), _) | (_, Type::OpenRecord(_)) => {
            fits(&shape(expected), &shape(actual))
        }
        (Type::Dyn | Type::Receiver, _) | (_, Type::Receiver) => true,
        (_, Type::Dyn) => !strict,
        (
            Type::Pattern {
                fields,
                optional,
                open,
            },
            Type::Record(actual),
        ) => patterns::accepts_fields(
            fields,
            optional,
            *open,
            actual,
            &BTreeSet::new(),
            false,
            fits,
        ),
        (
            Type::Pattern {
                fields,
                optional,
                open,
            },
            Type::Pattern {
                fields: actual,
                optional: defaults,
                open: extra,
            },
        ) => patterns::accepts_fields(fields, optional, *open, actual, defaults, *extra, fits),
        (
            Type::Record(required),
            Type::Pattern {
                fields, optional, ..
            },
        ) => required
            .iter()
            .all(|(k, t)| !optional.contains(k) && fields.get(k).is_some_and(|v| fits(t, v))),
        (Type::Record(required), Type::Record(fields)) => required.iter().all(|(name, ty)| {
            let Some(field) = fields.get(name) else {
                return false;
            };
            if !fits(ty, field) {
                return false;
            }
            if check_receivers
                && name == "__methods"
                && let (Type::Record(expected_methods), Type::Record(methods)) = (ty, field)
            {
                // A foreign method must accept its own containing record as self.
                // Its self-relative method slots were already compared above.
                return expected_methods.keys().all(|k| match methods.get(k) {
                    Some(Type::Function(receiver, _)) if **receiver == Type::Unit => {
                        matches!(&expected_methods[k], Type::Function(r, _) if **r == Type::Unit)
                    }
                    Some(Type::Function(receiver, _)) => {
                        !matches!(&expected_methods[k], Type::Function(r, _) if **r == Type::Unit)
                            && compare_inner(receiver, actual, false, strict, seen)
                    }
                    _ => true,
                });
            }
            true
        }),
        (Type::Template(_, ps, _), Type::Template(_, qs, _)) if ps.len() == qs.len() => {
            let args: Vec<_> = ps.iter().cloned().map(Type::Param).collect();
            let Type::Template(_, _, left) = expected else {
                unreachable!()
            };
            let Type::Template(_, _, right) = actual else {
                unreachable!()
            };
            let vars = qs.iter().cloned().zip(args).collect();
            fits(left, &generics::substitute(right, &vars))
        }
        (Type::Recursive(_, xs), Type::Recursive(_, ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| generics::equivalent(x, y))
        }
        (Type::Applied(a, xs), Type::Applied(b, ys)) if generics::expanded_before(a, b, seen) => {
            // A type-changing recursive edge can grow its arguments forever.
            // Compare the templates parametrically at this edge instead.
            xs.len() == ys.len()
                && xs.iter().zip(ys).all(|(x, y)| generics::equivalent(x, y))
                && fits(a, b)
        }
        (Type::Applied(..), _) | (_, Type::Applied(..)) => {
            let pair = (expected.clone(), actual.clone());
            if seen.contains(&pair) {
                return true;
            }
            let mut seen = seen.to_vec();
            seen.push(pair);
            compare_inner(
                &generics::shape(expected),
                &generics::shape(actual),
                check_receivers,
                strict,
                &seen,
            )
        }
        (Type::Poly(a, x), Type::Poly(b, y)) if a.len() == b.len() => {
            let vars = b
                .iter()
                .cloned()
                .zip(a.iter().cloned().map(Type::Param))
                .collect();
            fits(x, &generics::substitute(y, &vars))
        }
        (Type::List(a), Type::List(b)) => fits(a, b),
        (Type::Function(a, r), Type::Overload(cases)) => {
            cases.iter().any(|(b, s)| fits(b, a) && fits(r, s))
        }
        (Type::Function(a, r), Type::Function(b, s)) => fits(b, a) && fits(r, s),
        _ => actual == expected,
    }
}

fn interpolatable(ty: &Type) -> bool {
    interpolation_type(ty, &[])
}
fn interpolation_type(ty: &Type, seen: &[&Type]) -> bool {
    match ty {
        Type::Applied(schema, _) if !seen.contains(&schema.as_ref()) => {
            let mut active = seen.to_vec();
            active.push(schema);
            interpolation_type(&generics::shape(ty), &active)
        }
        Type::Observed(base, _) => interpolation_type(base, seen),
        Type::String | Type::Path | Type::Package | Type::Dyn => true,
        Type::Union(parts) => parts.iter().all(|p| interpolation_type(p, seen)),
        Type::Record(fields) | Type::OpenRecord(fields) => match fields.get("__toString") {
            Some(Type::Function(_, ret)) => interpolation_type(ret, seen),
            Some(Type::Dyn) => true,
            Some(_) => false,
            None => fields
                .get("outPath")
                .is_some_and(|t| interpolation_type(t, seen)),
        },
        _ => false,
    }
}

pub(crate) fn selected_field(base: &Type, name: Option<&str>, span: &Span) -> Result<Type> {
    if let Type::Observed(base, fields) = base {
        if let Some(t) = name.and_then(|key| fields.get(key)) {
            return Ok(t.clone());
        }
        let fallback = selected_field(base, name, span)?;
        if name.is_none() && fallback != Type::Dyn && matches!(base.as_ref(), Type::Attrs(_)) {
            return Ok(Type::union(
                std::iter::once(fallback).chain(fields.values().cloned()),
            ));
        }
        return Ok(fallback);
    }
    let data = match base {
        Type::Named(n) => &n.data,
        other => other,
    };
    match generics::shape(data).as_ref() {
        Type::Union(parts) => Ok(Type::union(
            parts
                .iter()
                .map(|p| selected_field(p, name, span))
                .collect::<Result<Vec<_>>>()?,
        )),
        Type::Dyn => Ok(Type::Dyn),
        Type::Attrs(item) => Ok(*item.clone()),
        Type::Record(fields) => match name {
            Some(k) => fields
                .get(k)
                .cloned()
                .ok_or_else(|| Error::at(span.clone(), format!("unknown field {k}"))),
            None => Ok(Type::Dyn),
        },
        t => Err(Error::at(
            span.clone(),
            format!("cannot select {} on {t}", name.unwrap_or("an attribute")),
        )),
    }
}

fn expect(ty: &Type, v: &Value, span: &Span) -> Result<()> {
    if accepts(ty, &v.ty) {
        Ok(())
    } else {
        Err(Error::at(
            span.clone(),
            format!("expected {ty}, found {}", v.ty),
        ))
    }
}

fn call_result(fun: &Type, arg: &Type, fun_span: &Span, arg_span: &Span) -> Result<Type> {
    match fun {
        Type::Union(parts) => Ok(Type::union(
            parts
                .iter()
                .map(|p| call_result(p, arg, fun_span, arg_span))
                .collect::<Result<Vec<_>>>()?,
        )),
        Type::Overload(cases) => overload_result(cases, arg).ok_or_else(|| {
            Error::at(
                arg_span.clone(),
                format!("no overload of {fun} accepts {arg}"),
            )
        }),
        Type::Function(t, r) if accepts(t, arg) => Ok(r.as_ref().clone()),
        Type::Function(t, _)
            if let Type::Object(expected, _) = t.as_ref()
                && let Type::Object(actual, _) = arg
                && actual != expected =>
        {
            Err(Error::at(
                arg_span.clone(),
                format!(
                    "expected the concrete receiver from {expected}, found a different literal at {actual}"
                ),
            ))
        }
        Type::Function(t, _) => Err(Error::at(
            arg_span.clone(),
            format!("expected {t}, found {arg}"),
        )),
        Type::Dyn => Ok(Type::Dyn),
        t => Err(Error::at(fun_span.clone(), format!("cannot call {t}"))),
    }
}

fn addition_cases(left: &Type) -> Option<[(Type, Type); 2]> {
    use Type::{Float, Int, Path, String as Str};
    match left {
        Int => Some([(Int, Int), (Float, Float)]),
        Float => Some([(Int, Float), (Float, Float)]),
        Str | Path => Some([(Str, left.clone()), (Path, left.clone())]),
        _ => None,
    }
}

fn overload_result(cases: &[(Type, Type)], arg: &Type) -> Option<Type> {
    if let Type::Union(parts) = arg {
        return Some(Type::union(
            parts
                .iter()
                .map(|p| overload_result(cases, p))
                .collect::<Option<Vec<_>>>()?,
        ));
    }
    let mut results = cases
        .iter()
        .filter(|(t, _)| accepts(t, arg))
        .map(|(_, r)| r);
    let first = results.next()?;
    Some(if results.all(|r| r == first) {
        first.clone()
    } else {
        Type::Dyn
    })
}

fn addition_type(left: &Type, right: &Type, span: &Span) -> Result<Type> {
    use Type::{Dyn, Float, Int, Union};
    match (left, right) {
        (Type::Observed(base, _), t) => addition_type(base, t, span),
        (t, Type::Observed(base, _)) => addition_type(t, base, span),
        (Union(parts), _) => Ok(Type::union(
            parts
                .iter()
                .map(|p| addition_type(p, right, span))
                .collect::<Result<Vec<_>>>()?,
        )),
        (_, Union(parts)) => Ok(Type::union(
            parts
                .iter()
                .map(|p| addition_type(left, p, span))
                .collect::<Result<Vec<_>>>()?,
        )),
        (Dyn, Float) => Ok(Float),
        (Dyn, t) if *t == Dyn || addition_cases(t).is_some() => Ok(Dyn),
        _ => addition_cases(left)
            .and_then(|cases| overload_result(&cases, right))
            .ok_or_else(|| {
                let message = if matches!(left, Int | Float) || matches!(right, Int | Float) {
                    format!("expected int or float for numeric addition, found {left} + {right}")
                } else {
                    format!("cannot add {left} + {right}")
                };
                Error::at(span.clone(), message)
            }),
    }
}

fn addition(left: Value, right: Value, span: &Span, label: &str) -> Result<(Type, String)> {
    use Type::{Dyn, Float, Int};
    let ty = addition_type(&left.ty, &right.ty, span)?;
    let operand = |v: &Value, other: &Type| {
        if v.ty == Dyn && matches!(other, Int | Float) {
            let msg = quote(&format!("{label}: expected int or float"));
            format!(
                "((v: if builtins.isInt v || builtins.isFloat v then v else throw {msg}) {})",
                v.nix
            )
        } else {
            v.nix.clone()
        }
    };
    Ok((
        ty,
        format!(
            "({} + {})",
            operand(&left, &right.ty),
            operand(&right, &left.ty)
        ),
    ))
}

fn join(a: &Type, b: &Type, span: &Span) -> Result<Type> {
    if a == b {
        Ok(a.clone())
    } else if matches!(a, Type::Module | Type::ModuleValue { .. })
        && matches!(b, Type::Module | Type::ModuleValue { .. })
    {
        Ok(Type::Module)
    } else if *a == Type::Dyn || *b == Type::Dyn {
        Ok(Type::Dyn)
    } else if matches!(a, Type::Union(_)) && accepts(a, b) {
        Ok(a.clone())
    } else if matches!(b, Type::Union(_)) && accepts(b, a) {
        Ok(b.clone())
    } else if matches!(a, Type::Applied(..) | Type::OpenRecord(_)) && accepts(a, b) {
        Ok(a.clone())
    } else if matches!(b, Type::Applied(..) | Type::OpenRecord(_)) && accepts(b, a) {
        Ok(b.clone())
    } else if let (Type::List(x), Type::List(y)) = (a, b) {
        Ok(Type::List(Box::new(join(x, y, span)?)))
    } else {
        Err(Error::at(
            span.clone(),
            format!("incompatible types {a} and {b}"),
        ))
    }
}

fn guard(value: &str, ty: &Type, label: &str) -> String {
    guard_in(value, ty, label, &BTreeMap::new(), None, 0)
}

// Test only fields and elements specified by the alternative. Forcing an
// entire derivation or record here would also force unrelated lazy values.
fn union_predicate(ty: &Type, deep: bool, guard: &impl Fn(&Type) -> String) -> String {
    let sub = |t| union_predicate(t, deep, guard);
    match ty {
        Type::Dyn | Type::Receiver => "v: true".into(),
        Type::Int => "builtins.isInt".into(),
        Type::Float => "builtins.isFloat".into(),
        Type::Bool => "builtins.isBool".into(),
        Type::String => "builtins.isString".into(),
        Type::Path => "builtins.isPath".into(),
        Type::Unit => "builtins.isNull".into(),
        Type::Function(..) | Type::Overload(_) => "builtins.isFunction".into(),
        Type::List(_) if !deep => "builtins.isList".into(),
        Type::Attrs(_) if !deep => "builtins.isAttrs".into(),
        Type::Json if deep => format!(
            "v: (builtins.tryEval (builtins.deepSeq ({}) true)).success",
            guard(ty)
        ),
        Type::Json => "v: !builtins.isFunction v && builtins.typeOf v != \"external\"".into(),
        Type::Package => include_str!("check/package.nix").trim().to_owned(),
        Type::Union(parts) => format!(
            "v: {}",
            parts
                .iter()
                .map(|p| format!("({}) v", sub(p)))
                .collect::<Vec<_>>()
                .join(" || ")
        ),
        Type::List(t) => format!("v: builtins.isList v && builtins.all ({}) v", sub(t)),
        Type::Attrs(t) => format!(
            "v: builtins.isAttrs v && builtins.all ({}) (builtins.attrValues v)",
            sub(t)
        ),
        Type::Record(fields) | Type::OpenRecord(fields) => {
            let mut test = "v: builtins.isAttrs v".to_owned();
            for (k, t) in fields {
                let key = quote(k);
                test.push_str(&format!(" && v ? {key}"));
                if deep {
                    test.push_str(&format!(" && ({}) v.{key}", sub(t)));
                }
            }
            test
        }
        Type::Enum(e) => format!(
            "v: builtins.isAttrs v && builtins.elem (v.__tag or null) [ {} ]",
            e.variants
                .keys()
                .map(|k| quote(k))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        Type::Contract(_, t) | Type::View(_, t) | Type::Object(_, t) | Type::Intersection(_, t) => {
            sub(t)
        }
        Type::Named(n) => sub(&n.data),
        _ => format!("v: (builtins.tryEval ({})).success", guard(ty)),
    }
}

fn guard_in(
    value: &str,
    ty: &Type,
    label: &str,
    vars: &BTreeMap<String, String>,
    recursive: Option<&str>,
    depth: usize,
) -> String {
    let nested = |v: &str, t: &Type, l: &str| guard_in(v, t, l, vars, recursive, depth);
    let (test, body) = match ty {
        Type::Bound(id, shape) => {
            return vars.get(id).map_or_else(
                || nested(value, shape, label),
                |g| format!("({g} ({value}))"),
            );
        }
        Type::Intersection(_, shape)
        | Type::Constraints(_, shape)
        | Type::Contract(_, shape)
        | Type::Object(_, shape)
        | Type::View(_, shape) => return nested(value, shape, label),
        Type::Observed(base, _) => return nested(value, base, label),
        Type::Named(n) => return nested(value, &n.data, label),
        Type::Applied(template, args) => {
            let Type::Template(_, params, body) = template.as_ref() else {
                unreachable!()
            };
            let check = format!("yaxCheck{depth}");
            let names = (0..params.len())
                .map(|i| format!("yaxGuard{depth}_{i}"))
                .collect::<Vec<_>>();
            let local = params.iter().cloned().zip(names.iter().cloned()).collect();
            let body = guard_in("item", body, label, &local, Some(&check), depth + 1);
            let args = args
                .iter()
                .map(|t| format!("(arg: {})", nested("arg", t, label)))
                .collect::<Vec<_>>()
                .join(" ");
            return format!(
                "(let {check} = {}: item: {body}; in {check} {args} ({value}))",
                names.join(": ")
            );
        }
        Type::Recursive(_, args) => {
            let check = recursive.expect("recursive type within its interface template");
            let args = args
                .iter()
                .map(|t| format!("(arg: {})", nested("arg", t, label)))
                .collect::<Vec<_>>()
                .join(" ");
            return format!("({check} {args} ({value}))");
        }
        Type::Poly(_, body) => return nested(value, body, label),
        Type::Param(p) => {
            return vars
                .get(p)
                .map_or_else(|| value.into(), |g| format!("({g} ({value}))"));
        }
        Type::Template(..) => unreachable!("a template requires type arguments"),
        Type::Dyn | Type::Receiver => return value.into(),
        Type::Unit => ("isNull", "v".into()),
        Type::Int => ("isInt", "v".into()),
        Type::Float => ("isFloat", "v".into()),
        Type::Bool => ("isBool", "v".into()),
        Type::String => ("isString", "v".into()),
        Type::Module | Type::ModuleValue { .. } => {
            let message = quote(&format!("{label}: expected Module"));
            return format!(
                "((v: if builtins.isFunction v || (builtins.isAttrs v && v._type or null == \"yax-family-module\" && builtins.isFunction (v.__yaxBind or null)) then v else throw {message}) ({value}))"
            );
        }
        Type::Json => {
            let message = quote(&format!("{label}: expected Json"));
            return format!(
                "(let check = v: if builtins.isList v then builtins.map check v else if builtins.isAttrs v then builtins.mapAttrs (_: check) v else if builtins.elem (builtins.typeOf v) [ \"null\" \"bool\" \"int\" \"float\" \"string\" \"path\" ] then v else throw {message}; in check ({value}))"
            );
        }
        Type::Package => {
            let message = quote(&format!("{label}: expected Package"));
            return format!(
                "((v: if ({}) v then v else throw {message}) ({value}))",
                include_str!("check/package.nix").trim()
            );
        }
        Type::Union(parts) => {
            let branches = parts
                .iter()
                .map(|part| {
                    let test = |deep| union_predicate(part, deep, &|t| nested("v", t, label));
                    let checked = nested("v", part, label);
                    format!(
                        "{{ shallow = {}; matches = {}; check = v: {checked}; }}",
                        test(false),
                        test(true)
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let message = quote(&format!("{label}: expected {ty}"));
            return format!(
                "(({}) ({value}) [ {branches} ] {message})",
                include_str!("check/union-guard.nix")
            );
        }
        Type::Path => ("isPath", "v".into()),
        Type::Attrs(item) => (
            "isAttrs",
            format!(
                "builtins.mapAttrs (_: item: {}) v",
                nested("item", item, &format!("{label}.*"))
            ),
        ),
        Type::List(item) => (
            "isList",
            format!(
                "builtins.map (item: {}) v",
                nested("item", item, &format!("{label}[]"))
            ),
        ),
        Type::Pattern {
            fields, optional, ..
        } => {
            // The native function enforces the argument shape. Guard only supplied
            // optional fields so its defaults still observe their absence.
            let mut out = "v".to_owned();
            for (key, ty) in fields {
                let name = quote(key);
                let checked = nested(&format!("v.{name}"), ty, &format!("{label}.{key}"));
                let update = format!("{{ {name} = {checked}; }}");
                if optional.contains(key) {
                    out.push_str(&format!(" // (if v ? {name} then {update} else {{}})"));
                } else {
                    out.push_str(&format!(" // {update}"));
                }
            }
            ("isAttrs", out)
        }
        Type::Record(fields) | Type::OpenRecord(fields) => {
            let mut out = String::from("v // { ");
            for (k, t) in fields {
                let field = format!("{label}.{k}");
                let missing = quote(&format!("{field}: missing required field"));
                let access = format!("(v.{} or (throw {missing}))", quote(k));
                out.push_str(&format!("{} = {}; ", quote(k), nested(&access, t, &field)));
            }
            out.push('}');
            ("isAttrs", out)
        }
        Type::Enum(ty) => {
            let mut cases = String::new();
            for (tag, fields) in &ty.variants {
                let variant = nested(
                    "v",
                    &Type::Record(fields.clone()),
                    &format!("{label}.{tag}"),
                );
                cases.push_str(&format!("if tag == {} then {variant} else ", quote(tag)));
            }
            let message = quote(&format!("{label}: invalid __tag for {}", ty.name));
            (
                "isAttrs",
                format!("let tag = v.__tag or null; in {cases}throw {message}"),
            )
        }
        Type::Overload(cases) => {
            let mut dispatch = format!(
                "throw {}",
                quote(&format!("{label}: expected an argument to {ty}"))
            );
            for (domain, result) in cases.iter().rev() {
                let predicate = match domain {
                    Type::Int => "isInt",
                    Type::Float => "isFloat",
                    Type::String => "isString",
                    Type::Path => "isPath",
                    _ => unreachable!("builtin overload domains are primitive"),
                };
                let checked = nested("(v arg)", result, label);
                dispatch = format!("if builtins.{predicate} arg then {checked} else {dispatch}");
            }
            ("isFunction", format!("(arg: {dispatch})"))
        }
        Type::Function(arg, result) => {
            let argument = nested("arg", arg, &format!("{label} argument"));
            let body = nested(
                &format!("(v {argument})"),
                result,
                &format!("{label} result"),
            );
            let wrapper = if let Type::Pattern {
                fields,
                optional,
                open,
            } = arg.as_ref()
            {
                // Specialization must preserve the Nix formals inspected by callPackage.
                let mut names: Vec<_> = fields
                    .keys()
                    .map(|k| {
                        if optional.contains(k) {
                            format!("{k} ? null")
                        } else {
                            k.clone()
                        }
                    })
                    .collect();
                if *open {
                    names.push("...".into());
                }
                let fresh = |prefix: &str| {
                    let mut name = prefix.to_string();
                    while fields.contains_key(&name) {
                        name.push('\'');
                    }
                    name
                };
                let checked = fresh("yaxCheckedCall");
                let args = fresh("yaxSuppliedArgs");
                format!(
                    "(let {checked} = arg: {body}; in {args}@{{ {} }}: {checked} {args})",
                    names.join(", ")
                )
            } else {
                format!("(arg: {body})")
            };
            ("isFunction", wrapper)
        }
    };
    let message = quote(&format!("{label}: expected {ty}"));
    format!("((v: if builtins.{test} v then {body} else throw {message}) {value})")
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Access<'a> {
    Value,
    Field(Vec<&'a str>, usize, usize),
    Method(&'a str),
}

// Let ordering needs the names; structural receiver inference also needs the
// members read from each name. Both must observe exactly the same scopes.
fn free_variables<'a>(expr: &'a Expr, names: &mut BTreeSet<(&'a str, Access<'a>)>) {
    use Form::*;
    match &expr.form {
        Module(m) => {
            let mut inner = BTreeSet::new();
            for (expr, params) in m.scoped_expressions() {
                let mut reads = BTreeSet::new();
                free_variables(expr, &mut reads);
                inner.extend(
                    reads
                        .into_iter()
                        .filter(|(name, _)| !params.iter().any(|p| p.name == *name)),
                );
            }
            inner.retain(|(name, _)| {
                !m.params.iter().any(|p| p.key.name == *name)
                    && !m.pattern.fields.iter().any(|(p, _)| p.key.name == *name)
                    && !m.pattern.alias.as_ref().is_some_and(|a| a.name == *name)
            });
            names.extend(inner);
        }
        Native(..) | ModuleRef(_) => {}
        Var(n) => {
            names.insert((n, Access::Value));
        }
        Lookup(_) => {
            names.insert(("__findFile", Access::Value));
            names.insert(("__nixPath", Access::Value));
        }
        Generic(_, value) | Specialize(value, _) | ImportLookup(value) => {
            free_variables(value, names)
        }
        Lambda(param, body) => {
            let mut inner = BTreeSet::new();
            free_variables(body, &mut inner);
            match param {
                LambdaParam::Name(p) => inner.retain(|(name, _)| *name != p.key.name),
                LambdaParam::Pattern(pattern) => {
                    for (_, default) in &pattern.fields {
                        if let Some(value) = default {
                            free_variables(value, &mut inner);
                        }
                    }
                    for (p, _) in &pattern.fields {
                        inner.retain(|(name, _)| *name != p.key.name);
                    }
                    if let Some(alias) = &pattern.alias {
                        inner.retain(|(name, _)| *name != alias.name);
                    }
                }
            }
            names.extend(inner);
        }
        Let(bindings, body) => {
            let mut inner = BTreeSet::new();
            for (_, value) in bindings {
                free_variables(value, &mut inner);
            }
            free_variables(body, &mut inner);
            // Follow simple aliases across let bindings so the module checker
            // can request config.services.foo.enable when cfg = config.services.foo.
            for (root, access) in &inner {
                let Access::Field(keys, start, end) = access else {
                    continue;
                };
                let mut path = keys.clone();
                let mut root = *root;
                let mut seen = BTreeSet::new();
                while let Some((_, expr)) = bindings.iter().find(|(k, _)| k.name == root) {
                    if !seen.insert(root) {
                        break;
                    }
                    let mut base = expr;
                    let mut prefix = Vec::new();
                    while let Select(parent, key) = &base.form {
                        prefix.push(key.name.as_str());
                        base = parent;
                    }
                    let Var(name) = &base.form else { break };
                    prefix.reverse();
                    prefix.append(&mut path);
                    path = prefix;
                    root = name;
                }
                if !seen.is_empty() && !bindings.iter().any(|(k, _)| k.name == root) {
                    names.insert((root, Access::Field(path, *start, *end)));
                }
            }
            for (name, _) in bindings {
                inner.retain(|(v, _)| *v != name.name);
            }
            names.extend(inner);
        }
        KeyedField(a, b) | ComputedSelect(a, b) | Call(a, b) | Binary(_, a, b) => {
            free_variables(a, names);
            free_variables(b, names);
        }
        Template { parts, .. } => {
            for part in parts {
                if let StringPart::Expression(e) = part {
                    free_variables(e, names);
                }
            }
        }
        List(items) => {
            for v in items {
                free_variables(v, names)
            }
        }
        Variant(_, _, fields) => {
            for (_, value) in fields {
                free_variables(value, names);
            }
        }
        Match(target, arms) => {
            free_variables(target, names);
            for arm in arms {
                let mut local = BTreeSet::new();
                free_variables(&arm.body, &mut local);
                local.retain(|(name, _)| !arm.fields.iter().any(|field| field.name == *name));
                names.extend(local);
            }
        }
        Record(record) => {
            for (_, v) in &record.fields {
                free_variables(v, names);
            }
            for method in &record.methods {
                let mut local = BTreeSet::new();
                free_variables(method.body.as_ref().unwrap(), &mut local);
                local.retain(|(v, _)| *v != "self");
                for param in &method.params {
                    local.retain(|(v, _)| *v != param.key.name);
                }
                names.extend(local);
            }
        }
        If(c, a, b) => {
            for v in [c, a, b] {
                free_variables(v, names)
            }
        }
        Select(base, key) => {
            let mut path = vec![key.name.as_str()];
            let mut root = base.as_ref();
            while let Select(next, key) = &root.form {
                path.push(&key.name);
                root = next;
            }
            if let Var(name) = &root.form {
                path.reverse();
                names.insert((name, Access::Field(path, expr.span.start, expr.span.end)));
            } else {
                free_variables(root, names);
            }
        }
        Method(x, key, _) if matches!(x.form, Var(_)) => {
            let Var(name) = &x.form else { unreachable!() };
            names.insert((name, Access::Method(&key.name)));
        }
        Qualified(_, _, _, x) | Cast(x, _) | Method(x, _, _) => free_variables(x, names),
        Unit | Int(_) | Float(_) | Bool(_) | String(_) | Path(_) | Import(_) => {}
    }
}

fn binding_order(bindings: &[(AttributeKey, Expr)]) -> Result<Vec<usize>> {
    let indices: BTreeMap<_, _> = bindings
        .iter()
        .enumerate()
        .map(|(i, (n, _))| (n.name.as_str(), i))
        .collect();
    let mut dependents = vec![Vec::new(); bindings.len()];
    let mut pending = Vec::new();
    let mut ready = std::collections::VecDeque::new();
    for (i, (_, expr)) in bindings.iter().enumerate() {
        let mut names = BTreeSet::new();
        free_variables(expr, &mut names);
        let mut count = 0;
        let dependencies: BTreeSet<_> = names
            .into_iter()
            .filter_map(|(n, _)| indices.get(n))
            .collect();
        for dep in dependencies {
            dependents[*dep].push(i);
            count += 1;
        }
        pending.push(count);
        if count == 0 {
            ready.push_back(i);
        }
    }
    let mut order = Vec::new();
    while let Some(i) = ready.pop_front() {
        order.push(i);
        for &j in &dependents[i] {
            pending[j] -= 1;
            if pending[j] == 0 {
                ready.push_back(j);
            }
        }
    }
    if let Some(i) = pending.iter().position(|count| *count > 0) {
        let (name, expr) = &bindings[i];
        return Err(Error::at(
            expr.span.clone(),
            format!("type of {} depends on a recursive let binding", name.name),
        ));
    }
    Ok(order)
}

pub(crate) fn interface_defaults<'a>(
    file: &File,
    imports: impl Iterator<Item = &'a String>,
) -> Result<Defaults> {
    let mut defaults: Defaults = imports
        .map(|name| (name.clone(), Default::default()))
        .collect();
    defaults.entry("Module".into()).or_default();
    let mut supersedes = BTreeMap::new();
    for name in file.interfaces.keys() {
        interfaces::inherit_defaults(
            name,
            &file.interfaces,
            &mut defaults,
            &mut BTreeSet::new(),
            &mut supersedes,
        )?;
    }
    Ok(defaults)
}

fn contract_info(
    c: &crate::modules::Context,
    path: &Path,
    name: &str,
    defaults: &Defaults,
) -> ContractInfo {
    ContractInfo {
        associated: Vec::new(),
        id: c.enum_id(path, name),
        name: name.into(),
        owner: c.instance.clone(),
        source: c
            .root
            .as_ref()
            .and_then(|r| path.strip_prefix(r).ok())
            .unwrap_or(path)
            .into(),
        defaults: defaults
            .get(name)
            .into_iter()
            .flatten()
            .filter(|(_, origins)| origins.len() == 1)
            .map(|(k, _)| k.clone())
            .collect(),
    }
}
fn definitions(file: &File, path: &Path, context: &crate::modules::Context) -> Aliases {
    let mut definitions = file.aliases.clone();
    if !(context.toolchain && path.ends_with("prelude.yax")) {
        definitions.extend(crate::stdlib::prelude().iter().map(|(name, ty)| {
            (
                name.clone(),
                Annotation {
                    span: 0..0,
                    form: TypeForm::Resolved(ty.clone()),
                },
            )
        }));
    }
    for (name, decl) in &file.config_modules {
        let ty = config::module_value_type(context, path, decl.span.start, Some(name));
        definitions.insert(
            name.clone(),
            Annotation {
                span: decl.span.clone(),
                form: TypeForm::Resolved(ty),
            },
        );
    }
    for (name, annotation) in &mut definitions {
        let id = context.enum_id(path, name);
        if let TypeForm::Enum(decl) = &mut annotation.form {
            decl.id = id.clone();
        }
        let blocks: Vec<_> = file
            .implementations
            .iter()
            .filter(|i| i.target.name == *name)
            .cloned()
            .collect();
        let extensions = context.extensions.get(&id).cloned().unwrap_or_default();
        if matches!(annotation.form, TypeForm::Struct(_))
            || ((!blocks.is_empty() || context.extensions.contains_key(&id))
                && matches!(annotation.form, TypeForm::Enum(_)))
        {
            annotation.form = TypeForm::Nominal(Box::new(NominalDecl {
                id,
                owner: context.instance.clone(),
                source: context
                    .root
                    .as_ref()
                    .and_then(|r| path.strip_prefix(r).ok())
                    .unwrap_or(path)
                    .to_owned(),
                name: name.clone(),
                data: annotation.clone(),
                blocks,
                extensions,
            }));
        }
    }
    definitions
}

pub fn declared_types(
    file: &File,
    path: &Path,
    context: &crate::modules::Context,
    mut imported: Types,
) -> Result<Types> {
    let mut definitions = definitions(file, path, context);
    let defaults = interface_defaults(file, imported.keys())?;
    for (name, interface) in &file.interfaces {
        definitions.insert(
            name.clone(),
            interface_annotation(interface, contract_info(context, path, name, &defaults)),
        );
    }
    for (name, def) in &definitions {
        let ty = resolve(def, &definitions, &mut imported, &mut BTreeSet::new())?;
        imported.insert(name.clone(), ty);
    }
    Ok(imported)
}

// Only the outputs expression runs in the published package. Metadata has
// already been evaluated by the resolver, with Nix's demand semantics.
pub fn retain_outputs(expr: &mut Expr) {
    match &mut expr.form {
        Form::Let(bindings, body) => {
            retain_outputs(body);
            let keep = {
                let mut names = BTreeSet::new();
                free_variables(body, &mut names);
                loop {
                    let size = names.len();
                    for (k, v) in bindings.iter() {
                        if names.iter().any(|(n, _)| *n == k.name) {
                            free_variables(v, &mut names);
                        }
                    }
                    if size == names.len() {
                        break;
                    }
                }
                names
                    .into_iter()
                    .map(|(n, _)| n.to_owned())
                    .collect::<BTreeSet<_>>()
            };
            bindings.retain(|(k, _)| keep.contains(&k.name));
            if bindings.is_empty() {
                *expr = *body.clone();
            }
        }
        Form::Record(r) => r.fields.retain(|(keys, _)| keys[0].name == "outputs"),
        Form::If(_, yes, no) => {
            retain_outputs(yes);
            retain_outputs(no);
        }
        _ => {}
    }
}

pub(crate) fn output_lambda(e: &Expr) -> Option<(&LambdaParam, &Expr)> {
    match &e.form {
        Form::Let(_, body) => output_lambda(body),
        Form::Record(record) => record.fields.iter().find_map(|(keys, value)| {
            if keys.len() == 1
                && keys[0].name == "outputs"
                && let Form::Lambda(param, body) = &value.form
            {
                Some((param, body.as_ref()))
            } else {
                None
            }
        }),
        _ => None,
    }
}

pub type Importer<'a> = dyn FnMut(&str, &Span) -> Result<Value> + 'a;
pub type ReportType<'a> = dyn FnMut(&Span, &Type) + 'a;
pub struct SourceFile<'a> {
    pub module_outputs: &'a BTreeMap<PathBuf, PathBuf>,
    pub specialization: Option<&'a config::Scope>,
    pub syntax: &'a File,
    pub text: &'a str,
    pub path: &'a Path,
}
pub struct Compiled {
    pub std_methods: BTreeMap<String, (Type, String)>,
    pub(crate) selection: config::selection::Selection,
    pub facts: BTreeMap<usize, config::Facts>,
    pub roots: BTreeSet<config::Node>,
    pub value: Value,
    pub outputs: Option<String>,
    pub methods: Option<String>,
    pub modules: Option<String>,
    pub module_sources: BTreeSet<PathBuf>,
    pub method_sources: BTreeSet<PathBuf>,
}
pub struct Checker<'a> {
    std_methods: BTreeMap<String, (Type, String)>,
    module_stack: Vec<usize>,
    schema_params: BTreeSet<String>,
    config_reads: Vec<BTreeSet<config::OptionPath>>,
    facts: BTreeMap<usize, config::Facts>,
    module_types: BTreeMap<(usize, usize), Type>,
    module_roots: BTreeSet<config::Node>,
    specialization: Option<&'a config::Scope>,
    module_outputs: &'a BTreeMap<PathBuf, PathBuf>,
    module_sources: BTreeSet<PathBuf>,
    method_sources: BTreeSet<PathBuf>,
    pub file: &'a File,
    pub source: &'a str,
    pub path: &'a Path,
    pub out_dir: &'a Path,
    pub import: &'a mut Importer<'a>,
    definitions: Aliases,
    aliases: Types,
    type_scope: Types,
    defaults: Defaults,
    compiled_defaults: BTreeMap<usize, (String, BTreeSet<usize>)>,
    referenced_defaults: BTreeSet<usize>,
    local_defaults: bool,
    report_type: &'a mut ReportType<'a>,
    outputs_body: Option<Span>,
    outputs_helper: Option<String>,
    output: &'a Path,
    context: &'a crate::modules::Context,
    input_body: Option<Span>,
}

impl<'a> Checker<'a> {
    pub fn run(
        source_file: SourceFile<'a>,
        output: &'a Path,
        report_type: &'a mut ReportType<'a>,
        import: &'a mut Importer<'a>,
        context: &'a crate::modules::Context,
        imported: Types,
    ) -> Result<Compiled> {
        let SourceFile {
            module_outputs,
            specialization,
            syntax: file,
            text: source,
            path,
        } = source_file;
        let is_flake = path.file_name().is_some_and(|name| name == "flake.yax");
        let outputs_body = if is_flake && let Form::Record(record) = &file.body.form {
            record.fields.iter().find_map(|(keys, expr)| {
                if keys.len() == 1
                    && keys[0].name == "outputs"
                    && let Form::Lambda(LambdaParam::Pattern(_), body) = &expr.form
                {
                    Some(body.span.clone())
                } else {
                    None
                }
            })
        } else {
            None
        };
        let mut definitions = definitions(file, path, context);
        let imported_interfaces = imported
            .iter()
            .filter(|(_, t)| {
                matches!(
                    t,
                    Type::Contract(..) | Type::Record(_) | Type::OpenRecord(_) | Type::Template(..)
                )
            })
            .map(|(n, _)| n);
        let defaults = interface_defaults(file, imported_interfaces)?;
        for (name, interface) in &file.interfaces {
            definitions.insert(
                name.clone(),
                interface_annotation(interface, contract_info(context, path, name, &defaults)),
            );
        }
        let mut c = Self {
            std_methods: BTreeMap::new(),
            module_stack: Vec::new(),
            schema_params: BTreeSet::new(),
            config_reads: Vec::new(),
            module_outputs,
            module_types: BTreeMap::new(),
            facts: BTreeMap::new(),
            module_roots: BTreeSet::new(),
            specialization,
            module_sources: BTreeSet::new(),
            method_sources: BTreeSet::new(),
            file,
            source,
            path,
            out_dir: output.parent().unwrap(),
            output,
            outputs_body,
            outputs_helper: None,
            import,
            report_type,
            definitions,
            aliases: imported,
            type_scope: Types::new(),
            context,
            input_body: if path.file_name().is_some_and(|n| n == "package.yax") {
                output_lambda(&file.body).map(|(_, body)| body.span.clone())
            } else {
                None
            },
            defaults,
            compiled_defaults: BTreeMap::new(),
            referenced_defaults: BTreeSet::new(),
            local_defaults: false,
        };
        for (name, def) in &c.definitions {
            let ty = resolve(def, &c.definitions, &mut c.aliases, &mut BTreeSet::new())?;
            c.aliases.insert(name.clone(), ty);
        }
        for (name, annotation) in &file.aliases {
            (c.report_type)(&annotation.span, &c.aliases[name]);
        }
        c.check_defaults()?;
        let methods = c.compile_impls()?;
        // Nix requires flake.nix to remain a literal attribute set.
        c.local_defaults = is_flake;
        let mut entries = String::new();
        for (name, declaration) in &file.config_modules {
            let Form::Module(module) = &declaration.form else {
                unreachable!()
            };
            let (_, code) = c.config_module(module, &Types::new(), Some(name))?;
            entries.push_str(&format!("{} = {code}; ", quote(name)));
        }
        let modules = (!entries.is_empty())
            .then(|| c.with_defaults(format!("{{ {entries}}}"), &c.referenced_defaults));
        let mut value = c.expr(&file.body, &Types::new())?;
        c.evaluation_roots(&value.ty);
        value.nix = c.with_defaults(value.nix, &c.referenced_defaults);
        let selection = c.selection(&file.body);
        Ok(Compiled {
            std_methods: c.std_methods,
            selection,
            value,
            facts: c.facts,
            roots: c.module_roots,
            modules,
            module_sources: c.module_sources,
            outputs: c.outputs_helper,
            methods,
            method_sources: c.method_sources,
        })
    }
    fn annotation(&mut self, a: &Annotation) -> Result<Type> {
        resolve_scoped(
            a,
            &self.definitions,
            &mut self.aliases,
            &mut BTreeSet::new(),
            &self.type_scope,
            None,
        )
    }
    fn package_input(&self, name: &str, span: &Span) -> Result<(Type, String)> {
        if name == "std" {
            return Ok((Type::Record(Types::new()), "{}".into()));
        }
        let ty = if name == "self" && self.context.root.is_some() {
            Type::Dyn
        } else {
            self.context
                .inputs
                .get(name)
                .ok_or_else(|| Error::at(span.clone(), format!("unknown package input {name}")))?
                .outputs
                .clone()
        };
        let owner = quote(&self.context.instance);
        let alias = quote(name);
        Ok((
            ty,
            format!("(with {{ yaxPackageInputs = {{}}; }}; yaxPackageInputs.{owner}.{alias})"),
        ))
    }
    fn label(&self, span: &Span, name: &str) -> String {
        let line = self.source[..span.start]
            .bytes()
            .filter(|c| *c == b'\n')
            .count()
            + 1;
        format!(
            "{}:{line}: {name}",
            self.path.file_name().unwrap().to_string_lossy()
        )
    }
    fn record_fields(
        &mut self,
        fields: &Fields,
        env: &Types,
        expected: Option<&Type>,
    ) -> Result<(Types, String)> {
        let mut types = BTreeMap::new();
        let mut out = String::new();
        for (keys, expr) in fields {
            let mut want = expected.cloned();
            for key in keys {
                want = want.and_then(|ty| match shape(&ty).as_ref() {
                    Type::Record(fs) => fs.get(&key.name).cloned(),
                    Type::Json => Some(Type::Json),
                    Type::Attrs(item) => Some(*item.clone()),
                    _ => None,
                });
            }
            let v = self.expr_expected(expr, env, want.as_ref())?;
            if let Some(want) = want
                && !accepts(&want, &v.ty)
                && !matches!(want, Type::Param(_) | Type::Bound(..))
            {
                return Err(Error::at(
                    expr.span.clone(),
                    format!(
                        "field {}: expected {want}, found {}",
                        keys.last().unwrap().name,
                        v.ty
                    ),
                ));
            }
            let mut branch = &mut types;
            for k in &keys[..keys.len() - 1] {
                let t = branch
                    .entry(k.name.clone())
                    .or_insert_with(|| Type::Record(BTreeMap::new()));
                let Type::Record(b) = t else {
                    unreachable!("parser rejected overlapping fields")
                };
                branch = b;
            }
            branch.insert(keys.last().unwrap().name.clone(), v.ty);
            let attr = keys
                .iter()
                .map(|k| quote(&k.name))
                .collect::<Vec<_>>()
                .join(".");
            out.push_str(&format!("{attr} = {}; ", v.nix));
        }

        // Every occurrence of a dotted prefix denotes the completed subrecord.
        for (keys, _) in fields {
            let mut branch = &types;
            for key in keys {
                let current = &branch[&key.name];
                (self.report_type)(&key.span, current);
                if let Type::Record(fields) = current {
                    branch = fields;
                }
            }
        }
        Ok((types, out))
    }
    fn let_bindings(
        &mut self,
        bindings: &[(AttributeKey, Expr)],
        env: &Types,
    ) -> Result<(Types, String)> {
        let mut local = env.clone();
        let mut out = std::string::String::from("(let ");
        for i in binding_order(bindings)? {
            let (key, value) = &bindings[i];
            let name = &key.name;
            let v = self.expr(value, &local)?;
            out.push_str(&format!("yax_{name} = {}; ", v.nix));
            local.insert(name.clone(), v.ty);
        }
        Ok((local, out))
    }
    fn expr(&mut self, e: &Expr, env: &Types) -> Result<Value> {
        self.expr_expected(e, env, None)
    }
    fn expr_expected(&mut self, e: &Expr, env: &Types, expected: Option<&Type>) -> Result<Value> {
        use Form::*;
        let (ty, nix) = match &e.form {
            Generic(params, inner) => {
                let ids = generics::parameter_ids(params);
                let outer = self.type_scope.clone();
                let (local, bounds) = bound_scope(
                    params,
                    &self.definitions,
                    &mut self.aliases,
                    &mut BTreeSet::new(),
                    &outer,
                )?;
                self.type_scope = local;
                let value = self.expr(inner, env)?;
                self.type_scope = outer;
                (
                    generics::poly(&ids, generics::constrained(bounds, value.ty)),
                    value.nix,
                )
            }
            Specialize(inner, args) => {
                let v = self.expr(inner, env)?;
                let Type::Poly(params, body) = &v.ty else {
                    return Err(Error::at(inner.span.clone(), "expected a generic function"));
                };
                generics::arity(params.len(), args.len(), &e.span)?;
                let vars = params
                    .iter()
                    .cloned()
                    .zip(
                        args.iter()
                            .map(|a| self.annotation(a))
                            .collect::<Result<Vec<_>>>()?,
                    )
                    .collect();
                generics::check_bounds(body, &vars, &e.span)?;
                let ty = generics::substitute(body, &vars);
                let code = self.specialized_code(&v.nix, body, &vars, &e.span)?;
                let nix = guard(&code, &ty, &self.label(&inner.span, "type application"));
                (ty, nix)
            }
            Unit => (Type::Unit, "null".into()),
            Int(n) => (
                Type::Int,
                if *n == i64::MIN {
                    "(-9223372036854775807 - 1)".into()
                } else {
                    format!("({n})")
                },
            ),
            Float(n) => (Type::Float, nix_float(*n)),
            Bool(b) => (Type::Bool, b.to_string()),
            String(s) => (Type::String, quote(s)),
            Template { indented, parts } => {
                let code = render_template(*indented, parts, |x| {
                    let v = self.expr(x, env)?;
                    if !interpolatable(&v.ty) {
                        return Err(Error::at(
                            x.span.clone(),
                            format!("cannot interpolate {} into a string", v.ty),
                        ));
                    }
                    Ok(v.nix)
                })?;
                (Type::String, code)
            }
            Path(p) => (
                Type::Path,
                nix_path(
                    self.out_dir,
                    &crate::modules::source_path(
                        self.path,
                        p,
                        self.context.root.as_deref(),
                        &e.span,
                    )?,
                ),
            ),
            Native(ty, code) => (ty.clone(), code.clone()),
            Module(m) => self.config_module(m, env, None)?,
            ModuleRef(path) if path.len() == 2 && path[0] == "input" => {
                self.package_input(&path[1], &e.span)?
            }
            ModuleRef(path) => self.module_ref(path, &e.span)?,
            Var(n) if !env.contains_key(n) && self.file.config_modules.contains_key(n) => {
                self.module_ref(std::slice::from_ref(n), &e.span)?
            }
            Var(n) if !env.contains_key(n) && self.context.inputs.contains_key(n) => {
                self.package_input(n, &e.span)?
            }
            Var(n) if n == "builtins" && !env.contains_key(n) => (Type::Dyn, "builtins".into()),
            Var(n) if n == "std" && !env.contains_key(n) => {
                (Type::Record(Types::new()), "{}".into())
            }
            Var(n) if n == "null" && !env.contains_key(n) => (Type::Unit, "null".into()),
            Var(n) => (
                env.get(n)
                    .ok_or_else(|| Error::at(e.span.clone(), format!("unknown variable {n}")))?
                    .clone(),
                format!("yax_{n}"),
            ),
            Import(p) => {
                let v = (self.import)(p, &e.span)?;
                (v.ty, v.nix)
            }
            List(items) => {
                let mut ty = None;
                let mut nix = Vec::new();
                for item in items {
                    let item_type = match expected {
                        Some(Type::List(t)) => Some(t.as_ref()),
                        Some(Type::Json) => Some(&Type::Json),
                        _ => None,
                    };
                    let v = self.expr_expected(item, env, item_type)?;
                    ty = Some(match ty {
                        _ if matches!(item_type, Some(Type::Union(_) | Type::Json)) => {
                            let want = item_type.unwrap();
                            expect(want, &v, &item.span)?;
                            want.clone()
                        }
                        None => v.ty,
                        Some(t) => match join(&t, &v.ty, &item.span) {
                            Ok(common) => common,
                            Err(_) if !self.module_stack.is_empty() => Type::union([t, v.ty]),
                            Err(e) => return Err(e),
                        },
                    });
                    nix.push(format!("({})", v.nix));
                }
                (
                    Type::List(Box::new(ty.unwrap_or(Type::Dyn))),
                    format!("[ {} ]", nix.join(" ")),
                )
            }
            Record(record) => self.record(record, env, &e.span, expected)?,
            Variant(name, variant, fields) => self.variant(name, variant, fields, env)?,
            Qualified(target, contract, key, receiver) => {
                self.qualified(Some(target), contract, key, receiver, env)?
            }
            Method(base, key, MethodAccess::Unbound)
                if let Var(name) = &base.form
                    && !env.contains_key(name)
                    && let Some(Type::Named(n)) = self.aliases.get(name).cloned()
                    && (n.data.enum_data().is_none() || n.has_method(&key.name)) =>
            {
                self.associated_method(&n, key)?
            }
            Method(base, key, MethodAccess::Unbound)
                if let Var(name) = &base.form
                    && self
                        .aliases
                        .get(name)
                        .is_some_and(|t| t.enum_data().is_some()) =>
            {
                self.variant(
                    &AttributeKey {
                        name: name.clone(),
                        span: base.span.clone(),
                    },
                    key,
                    &Vec::new(),
                    env,
                )?
            }
            Method(base, key, MethodAccess::Unbound)
                if let Var(name) = &base.form
                    && !env.contains_key(name)
                    && self
                        .aliases
                        .get(name)
                        .is_some_and(|t| t.contract_id().is_some()) =>
            {
                return Err(Error::at(
                    key.span.clone(),
                    "an interface-qualified method requires a call with a receiver",
                ));
            }
            Method(base, key, unbound) => self.select_method(base, key, *unbound, env)?,
            Match(target, arms) => self.match_enum(target, arms, &e.span, env, expected)?,
            Let(bindings, body) => {
                let (local, out) = self.let_bindings(bindings, env)?;
                let v = self.expr_expected(body, &local, expected)?;
                (v.ty, format!("{out}in {})", v.nix))
            }
            Lambda(LambdaParam::Pattern(pattern), body) => {
                self.pattern_lambda(pattern, body, env, expected)?
            }
            Lookup(name) => self.lookup(name, env, &e.span)?,
            ImportLookup(path) => {
                let value = self.expr(path, env)?;
                (Type::Dyn, format!("(import {})", value.nix))
            }
            Lambda(LambdaParam::Name(p), body) => {
                let n = &p.key.name;
                let contextual = self.input_body.as_ref() == Some(&body.span);
                let arg = match &p.annotation {
                    Some(a) => self.annotation(a)?,
                    None if contextual => Type::Record(self.context.input_types()),
                    None => match expected {
                        Some(Type::Function(domain, _)) => *domain.clone(),
                        _ => Type::Dyn,
                    },
                };
                (self.report_type)(&p.key.span, &arg);
                let mut local = env.clone();
                local.insert(n.clone(), arg.clone());
                let result_context = match expected {
                    Some(Type::Function(_, r)) => Some(r.as_ref()),
                    _ => None,
                };
                let v = self.expr_expected(body, &local, result_context)?;
                let checked = if contextual && p.annotation.is_none() {
                    "raw".into()
                } else {
                    guard("raw", &arg, &self.label(&e.span, n))
                };
                (
                    Type::Function(Box::new(arg), Box::new(v.ty)),
                    format!("(raw: let yax_{n} = {checked}; in {})", v.nix),
                )
            }
            Call(f, x)
                if let Method(base, key, MethodAccess::Unbound) = &f.form
                    && let Var(name) = &base.form
                    && !env.contains_key(name)
                    && self
                        .aliases
                        .get(name)
                        .is_some_and(|t| t.contract_id().is_some()) =>
            {
                self.qualified(
                    None,
                    &AttributeKey {
                        name: name.clone(),
                        span: base.span.clone(),
                    },
                    key,
                    x,
                    env,
                )?
            }
            Call(f, x) => self.evaluator_call(f, x, env, &e.span)?,
            KeyedField(key, expr) => {
                let index = self.expr(key, env)?;
                expect(&Type::String, &index, &key.span)?;
                let value = self.expr(expr, env)?;
                (
                    Type::Attrs(Box::new(value.ty)),
                    format!("{{ ${{{}}} = {}; }}", index.nix, value.nix),
                )
            }
            ComputedSelect(base, key) => {
                let base = self.expr(base, env)?;
                let value = self.expr(key, env)?;
                expect(&Type::String, &value, &key.span)?;
                let known = match &key.form {
                    Form::String(k) => Some(k.as_str()),
                    _ => None,
                };
                let ty = selected_field(&base.ty, known, &e.span)?;
                (
                    ty,
                    format!("(builtins.getAttr ({}) ({}))", value.nix, base.nix),
                )
            }
            Select(base, key) => {
                if let Some(reads) = self.config_reads.last_mut() {
                    let mut path = vec![key.name.clone()];
                    let mut root = base.as_ref();
                    while let Select(base, key) = &root.form {
                        path.push(key.name.clone());
                        root = base;
                    }
                    if matches!(&root.form, Var(n) if n == "config") {
                        path.reverse();
                        reads.insert(path);
                    }
                }
                let k = &key.name;
                let v = self.expr(base, env)?;
                let ty = selected_field(&v.ty, Some(k), &e.span)?;
                (self.report_type)(&key.span, &ty);
                (ty, format!("({}).{}", v.nix, quote(k)))
            }
            Cast(x, a) => {
                let ty = self.annotation(a)?;
                let v = self.expr_expected(x, env, Some(&ty))?;
                let narrows = matches!(&v.ty, Type::Union(parts) if parts.iter().any(|p| accepts(p, &ty)))
                    || v.ty == Type::Json && accepts(&Type::Json, &ty)
                    || v.ty == Type::Package && matches!(ty, Type::Record(_) | Type::OpenRecord(_));
                let store_path = ty == Type::Package && matches!(v.ty, Type::Path | Type::String);
                if !(narrows || store_path || matches!(ty, Type::Named(_)) && v.ty == Type::Dyn) {
                    expect(&ty, &v, &x.span)?;
                }
                let code = guard(&v.nix, &ty, &self.label(&e.span, "cast"));
                (ty, code)
            }
            If(c, a, b) => {
                let cond = self.expr(c, env)?;
                expect(&Type::Bool, &cond, &c.span)?;
                let yes = self.expr_expected(a, env, expected)?;
                let no = self.expr_expected(b, env, expected)?;
                (
                    if let Some(t @ (Type::Union(_) | Type::Json)) = expected {
                        expect(t, &yes, &a.span)?;
                        expect(t, &no, &b.span)?;
                        t.clone()
                    } else {
                        join(&yes.ty, &no.ty, &b.span)?
                    },
                    format!("(if {} then {} else {})", cond.nix, yes.nix, no.nix),
                )
            }
            Binary(op, left, right) => {
                let operand_type =
                    expected.filter(|t| *op == BinaryOp::Append && matches!(t, Type::List(_)));
                let lhs = self.expr_expected(left, env, operand_type)?;
                let rhs = self.expr_expected(right, env, operand_type)?;
                let code = format!("({} {} {})", lhs.nix, op.symbol(), rhs.nix);
                match op {
                    BinaryOp::Equal | BinaryOp::NotEqual => (Type::Bool, code),
                    BinaryOp::Add => addition(lhs, rhs, &e.span, &self.label(&e.span, "addition"))?,
                    BinaryOp::Append => {
                        let item = |ty: &Type, expr: &Expr| match ty {
                            Type::List(_) if matches!(&expr.form, Form::List(xs) if xs.is_empty()) => {
                                Ok(None)
                            }
                            Type::List(t) => Ok(Some(*t.clone())),
                            Type::Dyn => Ok(Some(Type::Dyn)),
                            t => Err(Error::at(
                                expr.span.clone(),
                                format!("expected a list for ++, found {t}"),
                            )),
                        };
                        let elem = match (item(&lhs.ty, left)?, item(&rhs.ty, right)?) {
                            (Some(a), Some(b)) => join(&a, &b, &e.span)?,
                            (a, b) => a.or(b).unwrap_or(Type::Dyn),
                        };
                        (Type::List(Box::new(elem)), code)
                    }
                }
            }
        };
        let value = self.adapt(Value::new(ty, nix), expected, &e.span)?;
        if !self.config_reads.is_empty() || matches!(value.ty, Type::ModuleValue { .. }) {
            self.module_types
                .insert((e.span.start, e.span.end), value.ty.clone());
        }
        (self.report_type)(&e.span, &value.ty);
        Ok(value)
    }
}
