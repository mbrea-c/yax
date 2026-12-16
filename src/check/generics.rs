use super::*;

pub(super) fn parameter_ids(params: &[TypeParameter]) -> Vec<String> {
    params
        .iter()
        .map(|p| format!("{}#{}", p.name, p.span.start))
        .collect()
}

pub(super) fn bind(scope: &mut Types, ids: &[String]) {
    for id in ids {
        scope.insert(parameter_name(id).into(), Type::Param(id.clone()));
    }
}

pub(super) fn poly(params: &[String], body: Type) -> Type {
    if params.is_empty() {
        body
    } else {
        Type::Poly(params.to_vec(), Box::new(body))
    }
}

// Interface overrides and repeated declarations must agree even when the
// binders use different source names or originate at different offsets.
pub(super) fn equivalent(a: &Type, b: &Type) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Type::Poly(ps, x), Type::Poly(qs, y)) if ps.len() == qs.len() => {
            let vars = qs
                .iter()
                .cloned()
                .zip(ps.iter().cloned().map(Type::Param))
                .collect();
            equivalent(x, &substitute(y, &vars))
        }
        (Type::Function(a, b), Type::Function(c, d)) => equivalent(a, c) && equivalent(b, d),
        (Type::Applied(a, x), Type::Applied(b, y)) => {
            a == b && x.iter().zip(y).all(|(a, b)| equivalent(a, b))
        }
        (Type::Constraints(bs, a), Type::Constraints(cs, b)) => bs == cs && equivalent(a, b),
        (Type::Bound(p, b), Type::Bound(q, c)) => p == q && equivalent(b, c),
        (Type::View(_, a), Type::View(_, b)) | (Type::Contract(_, a), Type::Contract(_, b)) => {
            equivalent(a, b)
        }
        (Type::Attrs(a), Type::Attrs(b)) | (Type::List(a), Type::List(b)) => equivalent(a, b),
        (Type::Record(a) | Type::OpenRecord(a), Type::Record(b) | Type::OpenRecord(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, t)| b.get(k).is_some_and(|u| equivalent(t, u)))
        }
        _ => false,
    }
}

pub(super) fn unbound(receiver: Type, method: &Type) -> Type {
    if let Type::Poly(params, scheme) = method {
        let (_, body) = parts(method);
        poly(
            params,
            constrained(constraints(scheme), function(receiver, body.clone())),
        )
    } else {
        function(receiver, method.clone())
    }
}

pub(super) fn constrained(bounds: Types, body: Type) -> Type {
    if bounds.is_empty() {
        body
    } else {
        Type::Constraints(bounds, Box::new(body))
    }
}
pub(super) fn constraints(ty: &Type) -> Types {
    if let Type::Constraints(bounds, _) = ty {
        bounds.clone()
    } else {
        Types::new()
    }
}
pub(super) fn check_bounds(ty: &Type, vars: &Types, span: &Span) -> Result<()> {
    for (id, bound) in constraints(ty) {
        if let Some(actual) = vars.get(&id)
            && !accepts(&substitute(&bound, vars), actual)
        {
            return Err(Error::at(
                span.clone(),
                format!("{actual} does not satisfy {bound}"),
            ));
        }
    }
    Ok(())
}
pub(super) fn parts(ty: &Type) -> (&[String], &Type) {
    match ty {
        Type::Poly(ps, t) if let Type::Constraints(_, body) = t.as_ref() => (ps, body),
        Type::Poly(ps, t) => (ps, t),
        _ => (&[], ty),
    }
}

fn free(ty: &Type, names: &mut BTreeSet<String>) {
    match ty {
        Type::Param(p) | Type::Bound(p, _) => {
            names.insert(p.clone());
        }
        Type::Poly(ps, body) => {
            let mut inner = BTreeSet::new();
            free(body, &mut inner);
            for p in ps {
                inner.remove(p);
            }
            names.extend(inner);
        }
        Type::Function(a, b) => {
            free(a, names);
            free(b, names);
        }
        Type::Intersection(_, t)
        | Type::Constraints(_, t)
        | Type::View(_, t)
        | Type::Object(_, t)
        | Type::Contract(_, t)
        | Type::Attrs(t)
        | Type::List(t) => free(t, names),
        Type::Record(fs) | Type::OpenRecord(fs) | Type::Pattern { fields: fs, .. } => {
            for t in fs.values() {
                free(t, names)
            }
        }
        Type::Union(args) | Type::Applied(_, args) | Type::Recursive(_, args) => {
            for t in args {
                free(t, names)
            }
        }
        _ => {}
    }
}

pub(super) fn remaining(ps: &[String], ty: &Type) -> Vec<String> {
    let mut names = BTreeSet::new();
    free(ty, &mut names);
    ps.iter().filter(|p| names.contains(*p)).cloned().collect()
}

fn replace(ty: &Type, vars: &Types, template: Option<&Type>) -> Type {
    let sub = |t: &Type| replace(t, vars, template);
    let fields = |map: &Types| map.iter().map(|(k, t)| (k.clone(), sub(t))).collect();
    match ty {
        Type::Constraints(bounds, body) => {
            let bs = bounds
                .iter()
                .filter_map(|(id, b)| match vars.get(id) {
                    None => Some((id.clone(), sub(b))),
                    Some(Type::Param(new) | Type::Bound(new, _)) => Some((new.clone(), sub(b))),
                    _ => None,
                })
                .collect();
            constrained(bs, sub(body))
        }
        Type::Bound(p, bound) => match vars.get(p) {
            Some(Type::Param(id)) => Type::Bound(id.clone(), Box::new(sub(bound))),
            Some(ty) => ty.clone(),
            None => ty.clone(),
        },
        Type::Param(p) => vars.get(p).cloned().unwrap_or_else(|| ty.clone()),
        Type::Receiver => vars.get("Self").cloned().unwrap_or(Type::Receiver),
        Type::Poly(ps, body) => {
            let mut outer = vars.clone();
            for p in ps {
                outer.remove(p);
            }
            let mut incoming = BTreeSet::new();
            for value in outer.values() {
                free(value, &mut incoming);
            }
            let mut taken = incoming.clone();
            free(body, &mut taken);
            let mut fresh = ps.clone();
            for id in &mut fresh {
                if incoming.contains(id) {
                    let old = id.clone();
                    while taken.contains(id) {
                        id.push('#');
                    }
                    taken.insert(id.clone());
                    outer.insert(old, Type::Param(id.clone()));
                }
            }
            poly(&fresh, replace(body, &outer, template))
        }
        Type::Applied(schema, args) => {
            Type::Applied(schema.clone(), args.iter().map(sub).collect())
        }
        Type::Recursive(n, args) => {
            let args = args.iter().map(sub).collect();
            if let Some(s @ Type::Template(name, ..)) = template
                && name == n
            {
                Type::Applied(Box::new(s.clone()), args)
            } else {
                Type::Recursive(n.clone(), args)
            }
        }
        Type::Contract(id, t) => Type::Contract(id.clone(), Box::new(sub(t))),
        Type::Union(parts) => Type::union(parts.iter().map(sub)),
        Type::Intersection(parts, b) => {
            Type::Intersection(parts.iter().map(sub).collect(), Box::new(sub(b)))
        }
        Type::Object(id, t) => Type::Object(id.clone(), Box::new(sub(t))),
        Type::View(id, t) => Type::View(id.clone(), Box::new(sub(t))),
        Type::List(t) => Type::List(Box::new(sub(t))),
        Type::Attrs(t) => Type::Attrs(Box::new(sub(t))),
        Type::Record(fs) => Type::Record(fields(fs)),
        Type::OpenRecord(fs) => Type::OpenRecord(fields(fs)),
        Type::Pattern {
            fields: fs,
            optional,
            open,
        } => Type::Pattern {
            fields: fields(fs),
            optional: optional.clone(),
            open: *open,
        },
        Type::Function(a, b) => function(sub(a), sub(b)),
        _ => ty.clone(),
    }
}

pub(super) fn substitute(ty: &Type, vars: &Types) -> Type {
    replace(ty, vars, None)
}

pub(crate) fn shape(ty: &Type) -> std::borrow::Cow<'_, Type> {
    if let Type::Intersection(_, body)
    | Type::Constraints(_, body)
    | Type::Contract(_, body)
    | Type::Object(_, body)
    | Type::View(_, body)
    | Type::Bound(_, body) = ty
    {
        shape(body)
    } else if let Type::Named(n) = ty {
        std::borrow::Cow::Owned(Type::Record(n.fields()))
    } else if let Type::Enum(e) = ty {
        std::borrow::Cow::Owned(Type::Record(e.common_fields()))
    } else if let Type::Applied(schema, args) = ty
        && let Type::Template(_, ps, body) = schema.as_ref()
    {
        let vars = ps.iter().cloned().zip(args.iter().cloned()).collect();
        let expanded = replace(body, &vars, Some(schema));
        std::borrow::Cow::Owned(shape(&expanded).into_owned())
    } else if let Type::OpenRecord(fields) = ty {
        std::borrow::Cow::Owned(Type::Record(fields.clone()))
    } else {
        std::borrow::Cow::Borrowed(ty)
    }
}

pub(super) fn apply(template: &Type, args: Vec<Type>, span: &Span) -> Result<Type> {
    let Type::Template(_, ps, body) = template else {
        return Err(Error::at(
            span.clone(),
            format!("{template} is not a generic interface"),
        ));
    };
    arity(ps.len(), args.len(), span)?;
    check_bounds(
        body,
        &ps.iter().cloned().zip(args.iter().cloned()).collect(),
        span,
    )?;
    if matches!(body.as_ref(), Type::List(_) | Type::Attrs(_)) {
        return Ok(substitute(body, &ps.iter().cloned().zip(args).collect()));
    }
    Ok(Type::Applied(Box::new(template.clone()), args))
}

pub(super) fn arity(want: usize, got: usize, span: &Span) -> Result<()> {
    if want == got {
        Ok(())
    } else {
        Err(Error::at(
            span.clone(),
            format!("expected {want} type arguments, found {got}"),
        ))
    }
}

// Collect constraints only for the parameters of this application. Other parameters
// are rigid, including enclosing interface and function parameters.
pub(super) fn infer(
    want: &Type,
    got: &Type,
    params: &[String],
    vars: &mut Types,
    span: &Span,
) -> Result<()> {
    infer_inner(want, got, params, vars, span, &[])
}
pub(super) fn expanded_before(left: &Type, right: &Type, seen: &[(Type, Type)]) -> bool {
    seen.iter().any(|(a,b)|matches!((a,b),(Type::Applied(x,_),Type::Applied(y,_)) if x.as_ref()==left && y.as_ref()==right))
}

fn infer_inner(
    want: &Type,
    got: &Type,
    params: &[String],
    vars: &mut Types,
    span: &Span,
    seen: &[(Type, Type)],
) -> Result<()> {
    let mut nested = |a: &Type, b: &Type| infer_inner(a, b, params, vars, span, seen);
    match (want, got) {
        (Type::Union(parts), actual) => {
            // Concrete arms supply no evidence for T. Infer through a generic
            // arm only when the argument singles it out.
            let actuals = if let Type::Union(xs) = actual {
                xs.as_slice()
            } else {
                std::slice::from_ref(actual)
            };
            for actual in actuals {
                if parts.iter().any(|p| satisfies(p, actual)) {
                    continue;
                }
                let mut candidates = Vec::new();
                for p in parts {
                    let mut candidate = vars.clone();
                    if infer_inner(p, actual, params, &mut candidate, span, seen).is_ok()
                        && accepts(&substitute(p, &candidate), actual)
                    {
                        candidates.push(candidate);
                    }
                }
                if let [only] = candidates.as_slice() {
                    vars.clone_from(only);
                }
            }
        }
        (Type::Bound(p, bound), actual) if params.contains(p) => {
            if !accepts(bound, actual) {
                return Err(Error::at(
                    span.clone(),
                    format!("{} does not satisfy bound {bound}", actual),
                ));
            }
            nested(&Type::Param(p.clone()), actual)?;
        }
        (Type::Param(p), actual) if params.contains(p) => {
            if let Some(previous) = vars.get(p) {
                if *actual == Type::Dyn {
                    return Ok(());
                }
                if *previous != Type::Dyn && previous != actual {
                    return Err(Error::at(
                        span.clone(),
                        format!(
                            "expected {previous}, found {actual} for {}",
                            parameter_name(p)
                        ),
                    ));
                }
            }
            vars.insert(p.clone(), actual.clone());
        }
        (Type::Applied(a, x), Type::Applied(b, y)) if a == b => {
            for (lhs, rhs) in x.iter().zip(y) {
                nested(lhs, rhs)?;
            }
        }
        (Type::Applied(a, _), Type::Applied(b, _)) if expanded_before(a, b, seen) => {}
        (Type::Applied(..), _)
        | (Type::Record(_) | Type::OpenRecord(_) | Type::Pattern { .. }, Type::Applied(..)) => {
            let pair = (want.clone(), got.clone());
            if !seen.contains(&pair) {
                let mut seen = seen.to_vec();
                seen.push(pair);
                infer_inner(&shape(want), &shape(got), params, vars, span, &seen)?;
            }
        }
        (
            Type::Record(a) | Type::OpenRecord(a) | Type::Pattern { fields: a, .. },
            Type::Record(b) | Type::OpenRecord(b) | Type::Pattern { fields: b, .. },
        ) => {
            for (k, v) in a {
                if let Some(t) = b.get(k) {
                    nested(v, t)?;
                }
            }
        }
        (Type::Attrs(item), Type::Record(fields)) => {
            for v in fields.values() {
                nested(item, v)?;
            }
        }
        (Type::Attrs(a), Type::Attrs(b)) | (Type::List(a), Type::List(b)) => nested(a, b)?,
        (Type::Function(a, b), Type::Function(c, d)) => {
            nested(a, c)?;
            nested(b, d)?;
        }
        _ => {}
    }
    Ok(())
}
impl Checker<'_> {
    pub(super) fn call(
        &mut self,
        f: &Expr,
        x: &Expr,
        env: &Types,
        span: &Span,
    ) -> Result<(Type, String)> {
        let fun = self.expr(f, env)?;
        let (params, signature) = parts(&fun.ty);
        let domain = match signature {
            Type::Function(domain, _) => Some(domain.as_ref()),
            _ => None,
        };
        let mut arg = self.expr_expected(x, env, domain)?;
        if let Some(Type::Function(input, _)) = domain
            && matches!(arg.ty, Type::Overload(_))
            && !matches!(input.as_ref(), Type::Param(_) | Type::Bound(..))
        {
            let result = call_result(&arg.ty, input, &x.span, &x.span)?;
            arg.ty = function(*input.clone(), result);
        }
        if let Some(expected @ Type::Function(..)) = domain
            && let Type::Poly(ps, body) = &arg.ty
        {
            let unknown = params.iter().cloned().map(|p| (p, Type::Dyn)).collect();
            let expected = substitute(expected, &unknown);
            let mut subst = Types::new();
            let (_, signature) = parts(&arg.ty);
            infer(signature, &expected, ps, &mut subst, &x.span)?;
            check_bounds(body, &subst, &x.span)?;
            let code = self.specialized_code(&arg.nix, signature, &subst, &x.span)?;
            arg.ty = substitute(body, &subst);
            arg.nix = guard(&code, &arg.ty, &self.label(&x.span, "callback"));
        }
        let mut vars = Types::new();
        if let Some(domain) = domain
            && !params.is_empty()
        {
            infer(domain, &arg.ty, params, &mut vars, &x.span)?;
        }
        if let Type::Poly(_, scheme) = &fun.ty {
            check_bounds(scheme, &vars, span)?;
        }
        let instantiated = self.specialized_code(&fun.nix, signature, &vars, span)?;
        let signature = substitute(signature, &vars);
        if self.context.root.is_some()
            && let Type::Function(expected, _) = &fun.ty
            && let (
                Type::Record(required) | Type::OpenRecord(required),
                Type::Record(actual),
                Form::Record(record),
            ) = (&**expected, &arg.ty, &x.form)
        {
            for (keys, value) in &record.fields {
                let key = &keys[0].name;
                if keys.len() == 1
                    && let (Some(want), Some(got)) = (required.get(key), actual.get(key))
                    && !accepts(want, got)
                {
                    return Err(Error::at(
                        value.span.clone(),
                        format!("field {key}: expected {want}, found {got}"),
                    ));
                }
            }
        }
        let ty = call_result(&signature, &arg.ty, &f.span, &x.span)?;
        let unbound = params
            .iter()
            .filter(|p| !vars.contains_key(*p))
            .cloned()
            .collect::<Vec<_>>();
        let remaining = remaining(&unbound, &ty);
        if !remaining.is_empty() && !matches!(ty, Type::Function(..)) {
            return Err(Error::at(
                span.clone(),
                "cannot infer result type; supply explicit type arguments",
            ));
        }
        let ty = poly(&remaining, ty);
        let code = if params.is_empty() {
            fun.nix
        } else {
            guard(&instantiated, &signature, &self.label(span, "generic call"))
        };
        Ok((ty, format!("({code} {})", arg.nix)))
    }
}
