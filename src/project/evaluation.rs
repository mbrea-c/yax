use super::*;
use crate::check::{
    Types, accepts,
    config::{Facts, Node, OptionPath, Policy, Specialization, Write},
};
use crate::parser::parse;
use crate::syntax::Error;

mod cache;
mod families;
mod foreign;
mod inputs;
use families::FamilyInstance;
use inputs::scope_inputs;

type Arguments = Option<Types>;
type Member = (Node, Arguments);

#[derive(Clone, Default)]
struct Checked {
    facts: BTreeMap<Node, Vec<Facts>>,
    scopes: BTreeMap<Node, Vec<crate::check::config::Scope>>,
}

#[derive(Clone, Default)]
struct Instance {
    modules: Vec<Member>,
    writes: Vec<(Node, Write)>,
    children: BTreeMap<OptionPath, Instance>,
    families: Vec<FamilyInstance>,
    freeform: Option<Type>,
    reads: BTreeSet<OptionPath>,
    deferred_types: BTreeMap<OptionPath, foreign::Demand>,
    freeform_paths: BTreeSet<OptionPath>,
    typed_options: BTreeMap<OptionPath, Type>,
    schema: Option<foreign::Schema>,
    pkgs: Option<Type>,
    applied: BTreeSet<OptionPath>,
    foreign_types: BTreeSet<OptionPath>,
    namespaces: BTreeSet<OptionPath>,
    patterns: BTreeMap<OptionPath, String>,
    alternatives: BTreeMap<OptionPath, Vec<Type>>,
    write_types: BTreeMap<OptionPath, Type>,
    policy_ids: BTreeMap<OptionPath, String>,
    family: bool,
    params: Option<Types>,
    member_params: BTreeMap<Node, Types>,
    row: BTreeMap<OptionPath, String>,
    row_types: Types,
    evaluated_output: bool,
    templates: BTreeMap<(OptionPath, String), Instance>,
    projected: BTreeMap<Node, BTreeSet<String>>,
    overlaps: Vec<(OptionPath, Instance)>,
    foreign_destinations: BTreeSet<OptionPath>,
    policies: BTreeMap<OptionPath, Option<Policy>>,
    destinations: BTreeMap<OptionPath, crate::check::config::Destination>,
    open: bool,
    partial: bool,
}

fn dotted(prefix: &[String], path: &[String]) -> String {
    prefix
        .iter()
        .chain(path)
        .cloned()
        .collect::<Vec<_>>()
        .join(".")
}

impl Project<'_> {
    pub fn check_named(&mut self, entry: &Path, name: &str) -> Result<(), String> {
        let pieces = name.split("::").map(str::to_owned).collect::<Vec<_>>();
        let path = if pieces.len() == 1 {
            entry.to_owned()
        } else {
            let site = self
                .context
                .config_exports
                .get(&pieces)
                .ok_or_else(|| format!("unknown module {name}"))?;
            site.path(&self.context)
        };
        let text = crate::modules::source(self.buffers, &path).map_err(|e| e.message)?;
        let file = parse(&text).map_err(|e| e.message)?;
        let decl = file
            .config_modules
            .get(pieces.last().unwrap())
            .ok_or_else(|| format!("unknown module {name}"))?;
        self.load(&path, &path.with_extension("nix"))
            .map_err(|d| d.render())?;
        self.validate_module(
            &(path.clone(), decl.span.start),
            &path,
            &mut |_, _| {},
            false,
        )
        .map_err(|d| d.render())
    }

    fn diagnostic(&self, node: &Node, span: &Span, msg: String) -> Diagnostic {
        Diagnostic {
            path: node.0.clone(),
            error: Error::at(span.clone(), msg),
            source: crate::modules::source(self.buffers, &node.0).unwrap_or_default(),
        }
    }

    pub(super) fn validate_module(
        &mut self,
        root: &Node,
        report_path: &Path,
        report: &mut ReportType<'_>,
        partial: bool,
    ) -> Result<(), Diagnostic> {
        let schema = self.facts.get(root).and_then(|f| {
            Some(foreign::Schema::new(
                &root.0,
                scope_inputs(f.evaluator.as_deref()?, &self.module_contexts[&root.0]),
                f.evaluator_label.clone(),
            ))
        });
        let mut instance = Instance {
            // A module value can still be selected by a family. A concrete
            // evaluator call has no enclosing inventory row.
            params: schema.is_some().then(Types::new),
            schema,
            partial,
            ..Default::default()
        };
        instance.modules.push((root.clone(), None));
        self.collect_instances(vec![(Vec::new(), &mut instance)], &mut BTreeSet::new())?;
        self.check_instance(
            &mut instance,
            &[],
            report_path,
            report,
            &mut Checked::default(),
        )
    }

    // Nix instantiates option base modules directly, even at a family
    // destination. Only a Yax contribution or entrypoint binds a row.
    fn check_base_modules(&self, bases: &[Option<Node>]) -> Result<(), Diagnostic> {
        let mut pending: Vec<_> = bases.iter().flatten().collect();
        let mut visited = BTreeSet::new();
        while let Some(node) = pending.pop() {
            if !visited.insert(node) {
                continue;
            }
            let Some(facts) = self.facts.get(node) else {
                continue;
            };
            if let Some(name) = facts.params.first() {
                return Err(self.diagnostic(node, &(node.1..node.1), format!(
                    "base module requires family parameter {name}; request it in a family contribution or entrypoint")));
            }
            pending.extend(
                facts
                    .imports
                    .iter()
                    .filter_map(|(target, _)| target.as_ref()),
            );
        }
        Ok(())
    }

    fn collect_instances(
        &self,
        mut siblings: Vec<(OptionPath, &mut Instance)>,
        ancestors: &mut BTreeSet<Node>,
    ) -> Result<(), Diagnostic> {
        let mut members = Vec::with_capacity(siblings.len());
        for (prefix, instance) in &mut siblings {
            members.push(self.collect_members(instance, prefix, ancestors)?);
            self.bind_family_entrypoints(instance)?;
        }
        self.inspect_siblings(&mut siblings)?;
        for ((prefix, instance), included) in siblings.into_iter().zip(members) {
            self.collect_children(instance, &prefix, ancestors, included)?;
        }
        Ok(())
    }

    fn collect_members(
        &self,
        instance: &mut Instance,
        prefix: &[String],
        ancestors: &BTreeSet<Node>,
    ) -> Result<BTreeSet<Node>, Diagnostic> {
        let mut pending = std::mem::take(&mut instance.modules);
        let mut included = BTreeSet::new();
        let mut names = BTreeMap::new();
        while let Some((node, parent)) = pending.pop() {
            let Some(facts) = self.facts.get(&node) else {
                return Err(self.diagnostic(
                    &node,
                    &(node.1..node.1),
                    "missing native module signature".into(),
                ));
            };
            if ancestors.contains(&node) {
                return Err(self.diagnostic(
                    &node,
                    &(node.1..node.1),
                    format!("recursive submodule selection at {}", prefix.join(".")),
                ));
            }
            if let (Some(provided), Some(required)) = (&parent, &facts.contract)
                && let Some((name, ty)) = required.iter().find(|(k, t)| {
                    !provided
                        .get(*k)
                        .is_some_and(|v| crate::check::satisfies(t, v))
                })
            {
                return Err(self.diagnostic(
                    &node,
                    &(node.1..node.1),
                    format!(
                        "{} requires argument {name}: {ty} unavailable at this destination",
                        prefix.join(".")
                    ),
                ));
            }
            let args = facts.contract.clone().or(parent);
            if instance.modules.contains(&(node.clone(), args.clone())) {
                continue;
            }
            instance.modules.push((node.clone(), args.clone()));
            if included.insert(node.clone()) {
                if let Some(id) = &facts.identity
                    && let Some(other) = names.insert(id, node.0.clone())
                {
                    return Err(self.diagnostic(
                        &node,
                        &(node.1..node.1),
                        format!(
                            "duplicate module {} at {} and {}",
                            id.1,
                            other.display(),
                            node.0.display()
                        ),
                    ));
                }
                if let Some(ty) = &facts.freeform
                    && instance
                        .freeform
                        .replace(ty.clone())
                        .is_some_and(|prior| prior != *ty)
                {
                    return Err(self.diagnostic(
                        &node,
                        &facts.span,
                        format!("incompatible freeform types at {}", prefix.join(".")),
                    ));
                }
                for (path, (id, write)) in &facts.policy_writes {
                    if instance
                        .policy_ids
                        .insert(path.clone(), id.clone())
                        .is_some_and(|old| old != *id)
                        || instance
                            .write_types
                            .insert(path.clone(), write.clone())
                            .is_some_and(|old| old != *write)
                    {
                        return Err(self.diagnostic(
                            &node,
                            &facts.span,
                            format!("incompatible merge policies for {}", dotted(prefix, path)),
                        ));
                    }
                }
                for (path, ty) in &facts.typed_options {
                    if instance
                        .typed_options
                        .insert(path.clone(), ty.clone())
                        .is_some_and(|old| old != *ty)
                    {
                        return Err(self.diagnostic(
                            &node,
                            &(node.1..node.1),
                            format!("incompatible declarations for {}", dotted(prefix, path)),
                        ));
                    }
                }
                for (path, schema) in &facts.destinations {
                    self.check_base_modules(&schema.bases)?;
                    let dest = instance.destinations.entry(path.clone()).or_default();
                    if dest.args.is_some() && schema.args.is_some() && dest.args != schema.args {
                        return Err(self.diagnostic(
                            &node,
                            &(node.1..node.1),
                            format!(
                                "incompatible submodule arguments at {}",
                                dotted(prefix, path)
                            ),
                        ));
                    }
                    if schema.args.is_some() {
                        dest.args.clone_from(&schema.args);
                    }
                    dest.bases.extend(schema.bases.iter().cloned());
                }
                for (path, policy) in &facts.options {
                    let previous = instance.policies.entry(path.clone()).or_default();
                    if policy.is_some() && previous.is_some() && policy != previous {
                        return Err(self.diagnostic(
                            &node,
                            &(node.1..node.1),
                            format!("incompatible merge policies for {}", dotted(prefix, path)),
                        ));
                    }
                    if policy.is_some() {
                        *previous = *policy;
                    }
                    if path.is_empty() && policy.is_none() {
                        instance.open = true;
                    }
                }
                instance
                    .writes
                    .extend(facts.writes.iter().cloned().map(|w| (node.clone(), w)));
            }
            for (target, span) in &facts.imports {
                let Some(child) = target else {
                    instance.open = true;
                    continue;
                };
                if let Some(args) = &args
                    && let Some(requires) = self.facts.get(child).and_then(|f| f.contract.as_ref())
                {
                    for (name, ty) in requires {
                        if !args
                            .get(name)
                            .is_some_and(|v| crate::check::satisfies(ty, v))
                        {
                            let source = child.0.display();
                            let message = format!(
                                "module in {source} requires argument {name}: {ty} unavailable from the importing contract"
                            );
                            return Err(self.diagnostic(&node, span, message));
                        }
                    }
                }
                pending.push((child.clone(), args.clone()));
            }
        }
        for (_, write) in &instance.writes {
            if let [section, args, name, ..] = write.path.as_slice()
                && section == "_module"
                && args == "args"
            {
                for (node, _) in &instance.modules {
                    if let Some(span) = self.facts[node].import_args.get(name) {
                        return Err(self.diagnostic(
                            node,
                            span,
                            format!("_module.args.{name} is unavailable during import selection"),
                        ));
                    }
                }
            }
        }
        instance.reads.extend(
            instance
                .modules
                .iter()
                .flat_map(|(n, _)| self.facts[n].reads.iter().cloned()),
        );
        Ok(included)
    }

    fn collect_children(
        &self,
        instance: &mut Instance,
        prefix: &[String],
        ancestors: &mut BTreeSet<Node>,
        included: BTreeSet<Node>,
    ) -> Result<(), Diagnostic> {
        self.expand_families(instance, prefix)?;
        if let Some(ty) = &instance.freeform {
            let declared: BTreeSet<_> = instance
                .policies
                .keys()
                .filter_map(|p| p.first().cloned())
                .collect();
            let keys = instance
                .writes
                .iter()
                .map(|(_, w)| &w.path)
                .chain(&instance.reads);
            for key in keys
                .filter_map(|p| p.first())
                .filter(|k| !declared.contains(*k) && k.as_str() != "_module")
            {
                instance.typed_options.insert(vec![key.clone()], ty.clone());
            }
        }
        let deferred = instance.deferred_selections();
        // Resolve reads of deferred options in the writer's scope, before a dotted
        // definition crosses into a different instance with its own config.
        let mut writes = Vec::new();
        for (node, mut write) in std::mem::take(&mut instance.writes) {
            if let Some(targets) = write.config_read.take().and_then(|key| deferred.get(&key)) {
                writes.extend(targets.iter().map(|target| {
                    let mut selected = write.clone();
                    selected.module = Some(target.clone());
                    (node.clone(), selected)
                }));
            } else {
                writes.push((node, write));
            }
        }
        let mut local = Vec::new();
        for (node, write) in writes {
            let policy = (1..=write.path.len())
                .find_map(|i| instance.policies.get(&write.path[..i]).map(|p| (i, *p)));
            let boundary = match policy {
                Some((i, Some(Policy::Submodule))) => Some(i),
                Some((i, Some(Policy::AttrsOfSubmodules))) if write.path.len() > i => Some(i + 1),
                None if instance.open && write.module.is_some() => Some(write.path.len()),
                _ => None,
            };
            if let Some(i) = boundary {
                let child = instance
                    .children
                    .entry(write.path[..i].to_vec())
                    .or_insert_with(|| {
                        let mut child = Instance {
                            params: Some(Types::new()),
                            ..Default::default()
                        };
                        if let Some((len, _)) = policy
                            && instance.foreign_destinations.contains(&write.path[..len])
                        {
                            child.schema = instance
                                .schema
                                .as_ref()
                                .map(|s| s.child(&write.path[..len].to_vec()));
                        }
                        child
                    });
                let dest =
                    policy.and_then(|(len, _)| instance.destinations.get(&write.path[..len]));
                let args = dest.and_then(|d| d.args.clone());
                if let Some(schema) = dest {
                    for base in &schema.bases {
                        if let Some(base) = base {
                            child.modules.push((base.clone(), args.clone()));
                        } else {
                            child.open = true;
                        }
                    }
                }
                child.partial = instance.partial;
                if policy.is_none() {
                    child.open = true;
                }
                let mut write = write;
                write.path = write.path[i..].to_vec();
                if let Some(target) = &write.module
                    && write.path.is_empty()
                {
                    child.modules.push((target.clone(), args));
                } else {
                    child.writes.push((node, write));
                }
            } else {
                local.push((node, write));
            }
        }
        instance.writes = local;
        // A parent module can read a submodule without writing anything there.
        // Inspect the same child schema for those reads as for routed writes.
        for read in &instance.reads {
            let Some(n) =
                (1..read.len()).find(|n| instance.foreign_destinations.contains(&read[..*n]))
            else {
                continue;
            };
            let keyed = instance.policies[&read[..n]] == Some(Policy::AttrsOfSubmodules);
            let boundary = n + usize::from(keyed);
            if read.len() > boundary {
                let child = instance
                    .children
                    .entry(read[..boundary].to_vec())
                    .or_insert_with(|| Instance {
                        params: Some(Types::new()),
                        partial: instance.partial,
                        schema: instance
                            .schema
                            .as_ref()
                            .map(|s| s.child(&read[..n].to_vec())),
                        ..Default::default()
                    });
                child.reads.insert(read[boundary..].to_vec());
            }
        }
        // A literal key may or may not occur in a runtime inventory. Its own
        // definitions must work alone and when the family is instantiated there.
        for (key, child) in &instance.children {
            for (_, template) in instance
                .templates
                .iter()
                .filter(|((path, _), _)| path == &key[..key.len() - 1])
            {
                let mut combined = template.clone();
                combined.modules.extend(child.modules.iter().cloned());
                combined.writes.extend(child.writes.iter().cloned());
                instance.overlaps.push((key.clone(), combined));
            }
        }
        ancestors.extend(included.iter().cloned());
        let mut siblings = Vec::new();
        for (key, child) in instance
            .children
            .iter_mut()
            .chain(instance.overlaps.iter_mut().map(|(k, v)| (&*k, v)))
        {
            let dest: Vec<_> = prefix.iter().chain(key).cloned().collect();
            siblings.push((dest, child));
        }
        for ((path, name), child) in &mut instance.templates {
            let mut dest: Vec<_> = prefix.iter().chain(path).cloned().collect();
            dest.push(format!("<{name}>"));
            siblings.push((dest, child));
        }
        self.collect_instances(siblings, ancestors)?;
        for n in included {
            ancestors.remove(&n);
        }
        Ok(())
    }

    fn check_instance(
        &mut self,
        instance: &mut Instance,
        prefix: &[String],
        report_path: &Path,
        report: &mut ReportType<'_>,
        checked: &mut Checked,
    ) -> Result<(), Diagnostic> {
        let config = instance.readable();
        for (node, args) in &instance.modules {
            self.pending_modules.remove(node);
            if let Some(read) = self.facts[node].reads.iter().find(|p| {
                (1..=p.len()).any(|n| {
                    instance.alternatives.contains_key(&p[..n])
                        && !instance.freeform_paths.contains(&p[..n])
                })
            }) {
                return Err(self.diagnostic(
                    node,
                    &(node.1..node.1),
                    format!(
                        "cannot certify a read of {} with an unsupported Nix type alternative",
                        dotted(prefix, read)
                    ),
                ));
            }
            if instance.family {
                let facts = &self.facts[node];
                if let Some(p) = facts
                    .reads
                    .iter()
                    .find(|p| (1..=p.len()).any(|n| instance.applied.contains(&p[..n])))
                {
                    return Err(self.diagnostic(
                        node,
                        &(node.1..node.1),
                        format!(
                            "cannot certify the result of foreign apply for {}",
                            dotted(prefix, p)
                        ),
                    ));
                }
                if let Some((p, _)) = facts.options.iter().find(|(p, policy)| {
                    policy.is_none()
                        && !facts.typed_options.contains_key(*p)
                        && !instance.foreign_types.contains(*p)
                        && !instance.foreign_destinations.contains(*p)
                }) {
                    return Err(self.diagnostic(
                        node,
                        &(node.1..node.1),
                        format!("unknown option contract in family at {}", dotted(prefix, p)),
                    ));
                }
            }
            let facts = &self.facts[node];
            let outer = facts
                .parent
                .and_then(|start| checked.scopes.get(&(node.0.clone(), start)))
                .cloned()
                .unwrap_or_default();
            if outer.is_empty()
                && facts.families.is_empty()
                && facts.rows.is_empty()
                && (facts.params.is_empty()
                    || (instance.params.is_none() && !instance.member_params.contains_key(node)))
                && (facts.requested.is_empty()
                    || (!facts.requested.contains("config")
                        && args.is_none()
                        && !(facts.requested.contains("pkgs") && instance.pkgs.is_some())))
            {
                checked
                    .facts
                    .entry(node.clone())
                    .or_default()
                    .push(facts.clone());
                continue;
            }
            let spec = Specialization {
                row_types: instance.row_types.clone(),
                params: instance
                    .member_params
                    .get(node)
                    .cloned()
                    .or_else(|| instance.params.clone()),
                args: args.clone(),
                pkgs: instance.pkgs.clone(),
                config: Some(instance.config_for(&config, &self.facts[node], args.as_ref())),
            };
            let text = crate::modules::source(self.buffers, &node.0)
                .map_err(|e| self.diagnostic(node, &e.span, e.message.clone()))?;
            let mut file =
                parse(&text).map_err(|e| self.diagnostic(node, &e.span, e.message.clone()))?;
            if node.0.file_name().is_some_and(|n| n == "package.yax") {
                crate::check::retain_outputs(&mut file.body);
            }
            let context = self.module_contexts[&node.0].clone();
            let output = self.files[&node.0].output.clone();
            let scopes = if outer.is_empty() {
                vec![Default::default()]
            } else {
                outer
            };
            // Each specialization rechecks the entire file. Only publish types
            // for this module; sibling and nested modules have their own scopes.
            let module_span = facts.span.clone();
            let nested: Vec<_> = self
                .facts
                .range((node.0.clone(), module_span.start)..(node.0.clone(), module_span.end))
                .filter(|(_, f)| f.parent == Some(node.1))
                .map(|(_, f)| f.span.clone())
                .collect();
            for mut scope in scopes {
                scope.insert(node.1, spec.clone());
                let compiled = self
                    .analyze(
                        &file,
                        &node.0,
                        &output,
                        &text,
                        &mut |s, t| {
                            let contains = |span: &Span| span.start <= s.start && s.end <= span.end;
                            if report_path == node.0
                                && contains(&module_span)
                                && !nested.iter().any(contains)
                            {
                                report(s, t);
                            }
                        },
                        &context,
                        Some(&scope),
                    )
                    .map_err(|e| {
                        self.diagnostic(
                            node,
                            &e.span,
                            if prefix.is_empty() {
                                e.message.clone()
                            } else {
                                format!("{}: {}", prefix.join("."), e.message)
                            },
                        )
                    })?;
                if let Some(facts) = compiled.facts.get(&node.1) {
                    checked
                        .facts
                        .entry(node.clone())
                        .or_default()
                        .push(facts.clone());
                }
                checked.scopes.entry(node.clone()).or_default().push(scope);
            }
        }
        self.refine_foreign_writes(instance, prefix, checked)?;
        let mut grouped = BTreeMap::<_, Vec<_>>::new();
        for (node, write) in &instance.writes {
            let name = dotted(prefix, &write.path);
            if report_path == node.0
                && let Some(pattern) = instance.patterns.get(&write.path)
            {
                for span in std::iter::once(&write.span)
                    .chain(self.facts[node].key_spans.get(&write.origin))
                {
                    self.hover_patterns
                        .entry((node.0.clone(), span.start, span.end))
                        .or_default()
                        .insert(pattern.clone());
                }
            }
            if (instance.family || instance.schema.is_some() || !instance.templates.is_empty())
                && (write.path.is_empty()
                    || instance.policies.get(&write.path) == Some(&Some(Policy::AttrsOfSubmodules)))
                && write.ty == Type::Dyn
            {
                return Err(self.diagnostic(node,&write.span,format!("cannot certify dynamically selected module contributions at {name}; declare a keyed family")));
            }
            if let Some((len, ty)) = (1..=write.path.len())
                .find_map(|n| instance.typed_options.get(&write.path[..n]).map(|t| (n, t)))
            {
                let mut expected = instance
                    .write_types
                    .get(&write.path[..len])
                    .unwrap_or(ty)
                    .clone();
                for key in &write.path[len..] {
                    expected = write_field(&expected, key, &write.span).map_err(|e| {
                        self.diagnostic(node, &write.span, format!("{name}: {}", e.message))
                    })?;
                }
                let actuals = checked
                    .facts
                    .get(node)
                    .into_iter()
                    .flatten()
                    .flat_map(|f| &f.writes)
                    .filter(|w| w.origin == write.origin && w.span == write.span)
                    .map(|w| &w.ty)
                    .chain(std::iter::once(&write.ty));
                for actual in actuals {
                    if len < write.path.len()
                        && !instance.alternatives.contains_key(&write.path[..len])
                    {
                        grouped
                            .entry((node, &write.path[..len]))
                            .or_default()
                            .push((&write.path[len..], actual, &write.span));
                    }
                    if let Some(choices) = instance.alternatives.get(&write.path[..len]) {
                        let fits = choices.iter().any(|choice| {
                            let mut t = choice.clone();
                            for key in &write.path[len..] {
                                let Ok(next) = write_field(&t, key, &write.span) else {
                                    return false;
                                };
                                t = next;
                            }
                            accepts(&t, actual) || foreign::accepts_path_string(&t, actual)
                        });
                        if !fits {
                            return Err(self.diagnostic(
                                node,
                                &write.span,
                                format!(
                                    "option {name} accepts {}, found {actual}",
                                    choices
                                        .iter()
                                        .map(ToString::to_string)
                                        .collect::<Vec<_>>()
                                        .join(" or ")
                                ),
                            ));
                        }
                    } else if !accepts(&expected, actual)
                        && !(instance.foreign_types.contains(&write.path[..len])
                            && foreign::accepts_path_string(&expected, actual))
                    {
                        return Err(self.diagnostic(
                            node,
                            &write.span,
                            format!("option {name} expects {expected}, found {actual}"),
                        ));
                    }
                }
            } else if let Some(policy) = instance.policies.get(&write.path) {
                if let Some(policy) = policy {
                    let expected = policy.write_type();
                    for actual in checked
                        .facts
                        .get(node)
                        .into_iter()
                        .flatten()
                        .filter_map(|f| {
                            f.writes
                                .iter()
                                .find(|w| w.span == write.span && w.origin == write.origin)
                        })
                        .map(|w| &w.ty)
                        .chain(std::iter::once(&write.ty))
                    {
                        if (*policy == Policy::DeferredModule
                            && !crate::check::config::module_type(actual))
                            || (*policy == Policy::AttrsOfSubmodules
                                && !matches!(actual, Type::Dyn | Type::Record(_) | Type::Attrs(_)))
                            || !accepts(&expected, actual)
                            || (write.module.is_some() && *policy != Policy::DeferredModule)
                        {
                            return Err(self.diagnostic(
                                node,
                                &write.span,
                                format!("option {name} expects {expected}, found {actual}"),
                            ));
                        }
                    }
                } else {
                    self.unchecked
                        .insert(format!("unchecked option {name} (foreign declaration)"));
                }
            } else if (instance.namespaces.contains(&write.path)
                && matches!(&write.ty, Type::Record(fields) if fields.is_empty()))
                || write.path.starts_with(&["_module".into(), "args".into()])
            {
                continue;
            } else if write.path.is_empty() {
                if !matches!(write.ty, Type::Dyn | Type::Record(_) | Type::OpenRecord(_)) {
                    return Err(self.diagnostic(
                        node,
                        &write.span,
                        format!(
                            "module config requires an attribute set, found {}",
                            write.ty
                        ),
                    ));
                }
            } else if let Some((at, policy)) = (1..write.path.len()).find_map(|i| {
                instance
                    .policies
                    .get(&write.path[..i])
                    .and_then(|v| v.map(|p| (i, p)))
            }) {
                return Err(self.diagnostic(
                    node,
                    &write.span,
                    format!(
                        "cannot define {name} below {} ({policy:?})",
                        dotted(prefix, &write.path[..at])
                    ),
                ));
            } else if !instance.partial
                && !instance.open
                && !(1..write.path.len())
                    .any(|i| instance.policies.get(&write.path[..i]) == Some(&None))
            {
                return Err(self.diagnostic(
                    node,
                    &write.span,
                    format!("no option declaration for {name}"),
                ));
            } else if instance.open {
                self.unchecked
                    .insert(format!("unchecked option {name} (foreign module)"));
            }
        }
        for ((node, path), writes) in grouped {
            let ty = instance
                .write_types
                .get(path)
                .unwrap_or(&instance.typed_options[path]);
            if !consistent_writes(ty, &writes, instance.foreign_types.contains(path)) {
                return Err(self.diagnostic(
                    node,
                    writes[0].2,
                    format!(
                        "definitions of {} do not fit a single alternative of {ty}",
                        dotted(prefix, path)
                    ),
                ));
            }
        }
        for (key, child) in instance
            .children
            .iter_mut()
            .chain(instance.overlaps.iter_mut().map(|(k, v)| (&*k, v)))
        {
            let dest: Vec<_> = prefix.iter().chain(key).cloned().collect();
            self.check_instance(child, &dest, report_path, report, &mut checked.clone())?;
        }
        for ((path, name), child) in &mut instance.templates {
            let mut dest: Vec<_> = prefix.iter().chain(path).cloned().collect();
            dest.push(format!("<{name}>"));
            self.check_instance(child, &dest, report_path, report, &mut checked.clone())?;
        }
        Ok(())
    }
}

// Sibling writes in a single definition must agree on each union branch.
fn consistent_writes(ty: &Type, writes: &[(&[String], &Type, &Span)], foreign: bool) -> bool {
    if let Type::Union(parts) = ty {
        return parts.iter().any(|p| consistent_writes(p, writes, foreign));
    }
    let mut children = BTreeMap::<_, Vec<_>>::new();
    for &(path, value, span) in writes {
        if let Some((key, tail)) = path.split_first() {
            children.entry(key).or_default().push((tail, value, span));
        } else if !(accepts(ty, value) || foreign && foreign::accepts_path_string(ty, value)) {
            return false;
        }
    }
    children.into_iter().all(|(key, ws)| {
        write_field(ty, key, ws[0].2).is_ok_and(|field| consistent_writes(&field, &ws, foreign))
    })
}

// A dotted definition selects the record-shaped branches of an either option.
// A read, in contrast, must be valid on every branch (selected_field).
fn write_field(ty: &Type, key: &str, span: &Span) -> crate::syntax::Result<Type> {
    if let Type::Pattern { fields, .. } = ty {
        return fields
            .get(key)
            .cloned()
            .ok_or_else(|| Error::at(span.clone(), format!("unknown option field {key}")));
    }
    if ty == &Type::Json {
        return Ok(Type::Json);
    }
    if let Type::Union(parts) = ty {
        let fields: Vec<_> = parts
            .iter()
            .filter_map(|p| write_field(p, key, span).ok())
            .collect();
        if !fields.is_empty() {
            return Ok(Type::union(fields));
        }
    }
    crate::check::selected_field(ty, Some(key), span)
}

fn common_type(a: &Type, b: &Type) -> Option<Type> {
    if a == b {
        return Some(a.clone());
    }
    match (a, b) {
        (Type::Record(left), Type::Record(right)) => Some(Type::Record(
            left.iter()
                .filter_map(|(k, t)| Some((k.clone(), common_type(t, right.get(k)?)?)))
                .collect(),
        )),
        (Type::Attrs(left), Type::Attrs(right)) => {
            common_type(left, right).map(|t| Type::Attrs(Box::new(t)))
        }
        _ => None,
    }
}

impl Instance {
    fn deferred_selections(&self) -> BTreeMap<OptionPath, BTreeSet<Node>> {
        let mut selections = BTreeMap::<OptionPath, BTreeSet<Node>>::new();
        let mut users = BTreeMap::<&OptionPath, Vec<&OptionPath>>::new();
        let mut pending = Vec::new();
        for (_, write) in &self.writes {
            if self.policies.get(&write.path) != Some(&Some(Policy::DeferredModule)) {
                continue;
            }
            if let Some(module) = &write.module {
                pending.push((&write.path, module));
            }
            if let Some(source) = &write.config_read {
                users.entry(source).or_default().push(&write.path);
            }
        }
        while let Some((option, module)) = pending.pop() {
            if selections
                .entry(option.clone())
                .or_default()
                .insert(module.clone())
                && let Some(dependents) = users.get(option)
            {
                pending.extend(dependents.iter().map(|p| (*p, module)));
            }
        }
        selections
    }

    fn config_for(&self, config: &Type, facts: &Facts, args: Option<&Types>) -> Type {
        fn overlay(base: &mut Type, extra: &Type) {
            if let (Type::Record(fields), Type::Record(other)) = (&mut *base, extra) {
                for (key, value) in other {
                    overlay(fields.entry(key.clone()).or_insert(Type::Dyn), value);
                }
            } else {
                *base = extra.clone();
            }
        }
        let mut result = args
            .and_then(|a| a.get("config"))
            .map_or(Type::Dyn, |ty| crate::check::shape(ty).into_owned());
        overlay(&mut result, config);
        if self.open || self.partial {
            for read in &facts.reads {
                let mut tree = &mut result;
                for key in read {
                    let Type::Record(fields) = tree else { break };
                    tree = fields.entry(key.clone()).or_insert(Type::Dyn);
                }
            }
        }
        result
    }

    fn readable(&self) -> Type {
        fn insert(tree: &mut Type, path: &[String], value: Type) {
            let Some((head, tail)) = path.split_first() else {
                *tree = value;
                return;
            };
            if !matches!(tree, Type::Record(_)) {
                *tree = Type::Record(Types::new());
            }
            let Type::Record(fields) = tree else {
                unreachable!()
            };
            insert(fields.entry(head.clone()).or_insert(Type::Dyn), tail, value);
        }
        let mut result = Type::Record(Types::new());
        for (path, policy) in &self.policies {
            insert(
                &mut result,
                path,
                policy.map_or(Type::Dyn, Policy::read_type),
            );
        }
        for (path, ty) in &self.typed_options {
            insert(
                &mut result,
                path,
                if self.applied.contains(path) {
                    Type::Dyn
                } else {
                    ty.clone()
                },
            );
        }
        for (path, child) in &self.children {
            insert(&mut result, path, child.readable());
        }
        // A read through an arbitrary inventory key can use only fields
        // guaranteed in every possible entrypoint at that destination.
        let mut common = BTreeMap::<&OptionPath, Type>::new();
        for ((path, _), template) in &self.templates {
            if !template.evaluated_output {
                let next = template.readable();
                common
                    .entry(path)
                    .and_modify(|t| {
                        *t = common_type(t, &next).unwrap_or_else(|| Type::Record(Types::new()));
                    })
                    .or_insert(next);
            }
        }
        for (path, ty) in common {
            insert(&mut result, path, Type::Attrs(Box::new(ty)));
        }
        if let (Some(ty), Type::Record(fields)) = (&self.freeform, &result) {
            return Type::Observed(Box::new(Type::Attrs(Box::new(ty.clone()))), fields.clone());
        }
        result
    }
}
