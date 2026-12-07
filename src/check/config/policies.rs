use super::*;

/// Recover the concrete arguments of the standard interface from its qualified
/// apply slot. An unrelated method with the same name has a different slot.
pub(crate) fn policy_signature(ty: &Type) -> Option<(String, Type, Type)> {
    if let Type::Applied(schema, args) = ty
        && schema.contract_id() == Some(crate::stdlib::VALUE)
        && let [value] = args.as_slice()
    {
        return Some((crate::stdlib::VALUE.into(), value.clone(), value.clone()));
    }
    let slot = nominal::slot(Some(crate::stdlib::POLICY), "apply");
    let (id, signature) = match ty {
        Type::Named(n) => (n.id.clone(), n.methods.get(&slot)?.clone()),
        ty if ty.contract_id() == Some(crate::stdlib::POLICY) => {
            (ty.to_string(), nominal::requirements(ty).remove("apply")?)
        }
        _ => return None,
    };
    let Type::Function(_, bound) = signature else {
        return None;
    };
    let Type::Function(write, read) = *bound else {
        return None;
    };
    Some((id, *write, *read))
}

impl Checker<'_> {
    pub(super) fn policy_option(
        &mut self,
        value: &Value,
        lib: &str,
        span: &Span,
        facts: &mut Facts,
        path: &[String],
    ) -> Result<Option<String>> {
        let (policy, code, metadata) = if let Type::Named(n) = &value.ty
            && n.id == crate::stdlib::OPT
            && let Type::Record(fields) = &n.data
        {
            (
                &fields["policy"],
                "declaration.policy",
                "(builtins.removeAttrs declaration [ \"policy\" ])",
            )
        } else {
            (&value.ty, "declaration", "{}")
        };
        let Some((id, write, read)) = policy_signature(policy) else {
            return Ok(None);
        };
        if path.is_empty() {
            return Err(Error::at(
                span.clone(),
                "an option declaration needs a name",
            ));
        }
        facts.options.insert(path.to_vec(), None);
        facts.typed_options.insert(path.to_vec(), read);
        facts
            .policy_writes
            .insert(path.to_vec(), (id.clone(), write.clone()));
        let decl = &value.nix;
        if id == crate::stdlib::VALUE {
            let nix_type = families::option_type(&write, lib).ok_or_else(|| {
                Error::at(span.clone(), format!("unsupported Nix option type {write}"))
            })?;
            return Ok(Some(format!(
                "(let declaration = {decl}; in {lib}.mkOption ({metadata} // {{ type = {nix_type}; }}))"
            )));
        }
        let method = |this: &mut Self, name: &str| -> Result<String> {
            let key = AttributeKey {
                name: name.into(),
                span: span.clone(),
            };
            if let Type::Named(n) = policy {
                Ok(this
                    .named_method(
                        n,
                        &Value::new(policy.clone(), "policy".into()),
                        Some(crate::stdlib::POLICY),
                        &key,
                        MethodAccess::Bound,
                    )?
                    .1)
            } else {
                Ok(format!("(policy.__methods.{} policy)", quote(name)))
            }
        };
        let check = method(self, "check")?;
        let merge = method(self, "merge")?;
        let apply = method(self, "apply")?;
        let name = quote(&id);
        let backend = include_str!("policy.nix");
        Ok(Some(format!(
            "(let declaration = {decl}; policy = {code}; in ({backend}) {{ lib = {lib}; name = {name}; inherit policy; check = {check}; merge = {merge}; apply = {apply}; metadata = {metadata}; }})"
        )))
    }
}
