use super::*;

// An argument can omit only defaulted fields. Closed patterns also reject extras.
pub(super) fn accepts_fields(
    fields: &Types,
    optional: &BTreeSet<String>,
    open: bool,
    actual: &Types,
    defaults: &BTreeSet<String>,
    extra: bool,
    fits: impl Fn(&Type, &Type) -> bool,
) -> bool {
    (open || (!extra && actual.keys().all(|k| fields.contains_key(k))))
        && fields.iter().all(|(k, ty)| {
            (optional.contains(k) || (actual.contains_key(k) && !defaults.contains(k)))
                && actual.get(k).is_none_or(|a| fits(ty, a))
        })
}

impl Checker<'_> {
    pub(super) fn pattern_lambda(
        &mut self,
        pattern: &Pattern,
        body: &Expr,
        env: &Types,
        expected: Option<&Type>,
    ) -> Result<(Type, String)> {
        let mut fields = Types::new();
        let mut optional = BTreeSet::new();
        let mut local = env.clone();
        let mut formals = Vec::new();
        let inputs =
            (self.input_body.as_ref() == Some(&body.span)).then(|| self.context.input_types());
        let domain = match expected {
            Some(Type::Function(arg, _)) => Some(generics::shape(arg)),
            _ => None,
        };
        let contextual = match domain.as_deref() {
            Some(Type::Record(fs) | Type::Pattern { fields: fs, .. }) => Some(fs),
            _ => None,
        };
        for (param, default) in &pattern.fields {
            let name = &param.key.name;
            let ty = match &param.annotation {
                Some(a) => self.annotation(a)?,
                None => inputs
                    .as_ref()
                    .and_then(|i| i.get(name))
                    .or_else(|| contextual.and_then(|fs| fs.get(name)))
                    .cloned()
                    .unwrap_or(Type::Dyn),
            };
            (self.report_type)(&param.key.span, &ty);
            local.insert(name.clone(), ty.clone());
            fields.insert(name.clone(), ty);
            if default.is_some() {
                optional.insert(name.clone());
                formals.push(format!("{name} ? null"));
            } else {
                formals.push(name.clone());
            }
        }
        if pattern.open {
            formals.push("...".into());
        }

        let fresh = |base: &str| {
            let mut name = base.to_owned();
            while fields.contains_key(&name) {
                name.push('\'');
            }
            name
        };
        let whole = fresh("yaxArgs");
        let mut bindings = String::new();
        if let Some(alias) = &pattern.alias {
            // The whole argument contains only what the caller supplied.
            let ty = if let Some(inputs) = &inputs {
                let mut supplied = inputs.clone();
                for (name, ty) in &fields {
                    if supplied.contains_key(name) {
                        supplied.insert(name.clone(), ty.clone());
                    }
                }
                Type::Record(supplied)
            } else if pattern.open || !optional.is_empty() {
                Type::Dyn
            } else {
                Type::Record(fields.clone())
            };
            (self.report_type)(&alias.span, &ty);
            local.insert(alias.name.clone(), ty);
            // Reuse the parameter checks in the alias, but keep omitted defaults absent.
            let mut checked_fields = String::new();
            for (parameter, _) in &pattern.fields {
                let name = &parameter.key.name;
                if (parameter.annotation.is_some() || contextual.is_some())
                    && !matches!(fields[name], Type::Dyn | Type::Receiver)
                {
                    checked_fields.push_str(&format!("{} = yax_{name}; ", quote(name)));
                }
            }
            let supplied = if checked_fields.is_empty() {
                whole.clone()
            } else {
                format!("{whole} // (builtins.intersectAttrs {whole} {{ {checked_fields}}})")
            };
            bindings.push_str(&format!("yax_{} = {supplied}; ", alias.name));
        }
        for (param, default) in &pattern.fields {
            let key = &param.key;
            let mut access = format!("{whole}.{}", quote(&key.name));
            if let Some(default) = default {
                let value = self.expr(default, &local)?;
                expect(&fields[&key.name], &value, &default.span)?;
                access = format!("({access} or {})", value.nix);
            }
            let checked = if inputs.is_some() && param.annotation.is_none() {
                access
            } else {
                guard(
                    &access,
                    &fields[&key.name],
                    &self.label(&key.span, &key.name),
                )
            };
            bindings.push_str(&format!("yax_{} = {checked}; ", key.name));
        }
        let result = self.expr_expected(
            body,
            &local,
            match expected {
                Some(Type::Function(_, r)) => Some(r.as_ref()),
                _ => None,
            },
        )?;
        let inner = if bindings.is_empty() {
            result.nix
        } else {
            format!("let {bindings}in {}", result.nix)
        };
        // Keep source-level Nix formals out of the scope of all compiled Yax code,
        // including references to outer variables, builtins and sibling defaults.
        let head = format!("{whole}@{{ {} }}", formals.join(", "));
        let captures = fields.keys().any(|name| {
            matches!(
                name.as_str(),
                "builtins" | "throw" | "null" | "yaxPackageInputs" | "yaxOwnedImport"
            ) || name
                .strip_prefix("yax_")
                .is_some_and(|outer| env.contains_key(outer))
                || name.starts_with("yaxDefault")
                || (self.local_defaults
                    && !self.defaults.is_empty()
                    && matches!(name.as_str(), "__findFile" | "__nixPath"))
        });
        let nix = if !captures {
            format!("({head}: {inner})")
        } else if self.outputs_body.as_ref() == Some(&body.span) {
            // Flake readers require the outputs value itself to be a literal
            // lambda. An imported body also keeps its builtins in lexical scope.
            let path = nix_path(self.out_dir, &self.output.with_extension("yax-outputs.nix"));
            self.outputs_helper = Some(format!("{whole}: {inner}"));
            format!("({head}: (import {path}) {whole})")
        } else {
            let helper = fresh("yaxBody");
            format!("(let {helper} = {whole}: {inner}; in {head}: {helper} {whole})")
        };
        let domain = Type::Pattern {
            fields,
            optional,
            open: pattern.open,
        };
        Ok((Type::Function(Box::new(domain), Box::new(result.ty)), nix))
    }

    pub(super) fn lookup(&self, name: &str, env: &Types, span: &Span) -> Result<(Type, String)> {
        let resolver = env.get("__findFile");
        let path = env.get("__nixPath");
        if resolver.is_none() && path.is_none() {
            return Ok((Type::Path, format!("<{name}>")));
        }
        let ty = if let Some(fun) = resolver {
            let next = call_result(fun, path.unwrap_or(&Type::Dyn), span, span)?;
            call_result(&next, &Type::String, span, span)?
        } else {
            Type::Path
        };
        let find = if resolver.is_some() {
            "yax___findFile"
        } else {
            "__findFile"
        };
        let path = if path.is_some() {
            "yax___nixPath"
        } else {
            "__nixPath"
        };
        Ok((ty, format!("({find} {path} {})", quote(name))))
    }
}
