use super::*;

mod families;
mod policies;
pub(super) use policies::policy_signature;
mod rows;
pub(crate) mod selection;
use crate::modules::source_path;
use selection::Selection;

pub(crate) type Node = (PathBuf, usize);
pub(crate) type OptionPath = Vec<String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Policy {
    Lines,
    String,
    Bool,
    Int,
    Strings,
    JoinedLines,
    Submodule,
    AttrsOfSubmodules,
    DeferredModule,
}
impl Policy {
    fn parse(e: &Expr) -> Option<(Self, &Record)> {
        let Form::Call(f, arg) = &e.form else {
            return None;
        };
        let Form::Method(base, name, MethodAccess::Unbound) = &f.form else {
            return None;
        };
        if !matches!(&base.form, Form::Var(n) if n == "Opt") || name.name != "new" {
            return None;
        }
        let Form::Record(r) = &arg.form else {
            return None;
        };
        Some((
            match r.constructor.as_ref()?.name.as_str() {
                "Lines" => Self::Lines,
                "Str" => Self::String,
                "Bool" => Self::Bool,
                "Int" => Self::Int,
                "Strings" => Self::Strings,
                "JoinedLines" => Self::JoinedLines,
                "Submodule" => Self::Submodule,
                "AttrsOfSubmodules" => Self::AttrsOfSubmodules,
                "DeferredModule" => Self::DeferredModule,
                _ => return None,
            },
            r,
        ))
    }
    pub(crate) fn write_type(self) -> Type {
        match self {
            Self::Lines | Self::String => Type::String,
            Self::Bool => Type::Bool,
            Self::Int => Type::Int,
            Self::Strings | Self::JoinedLines => Type::List(Box::new(Type::String)),
            Self::Submodule | Self::AttrsOfSubmodules | Self::DeferredModule => Type::Dyn,
        }
    }
    pub(crate) fn read_type(self) -> Type {
        if self == Self::JoinedLines {
            Type::String
        } else {
            self.write_type()
        }
    }
    fn nix(self, lib: &str, modules: &[String], special: &str) -> String {
        let submodule = || {
            format!(
                "submoduleWith {{ modules = [ {} ]; specialArgs = {special}; shorthandOnlyDefinesConfig = false; }}",
                modules.join(" ")
            )
        };
        let ty = match self {
            Self::Lines => "lines".into(),
            Self::String => "str".into(),
            Self::Bool => "bool".into(),
            Self::Int => "int".into(),
            Self::Strings | Self::JoinedLines => format!("listOf {lib}.types.str"),
            Self::Submodule => submodule(),
            Self::AttrsOfSubmodules => format!("attrsOf ({lib}.types.{})", submodule()),
            Self::DeferredModule => "deferredModule".into(),
        };
        let apply = if self == Self::JoinedLines {
            "apply = builtins.concatStringsSep \"\\n\";"
        } else {
            ""
        };
        format!("({lib}.mkOption {{ type = {lib}.types.{ty}; {apply} }})")
    }
}

// A list can contain both literal and computed elements. Only send the
// literals to the schema evaluator, with their position inside the option.
#[derive(Clone, serde::Serialize)]
pub(crate) struct StringLiteral {
    pub steps: Vec<serde_json::Value>,
    pub value: String,
    #[serde(skip)]
    pub span: Span,
}
fn string_literals(expr: &Expr, steps: &mut Vec<serde_json::Value>, out: &mut Vec<StringLiteral>) {
    match &expr.form {
        Form::String(s) => out.push(StringLiteral {
            steps: steps.clone(),
            value: s.clone(),
            span: expr.span.clone(),
        }),
        Form::List(xs) => {
            for (i, x) in xs.iter().enumerate() {
                steps.push(i.into());
                string_literals(x, steps, out);
                steps.pop();
            }
        }
        Form::Record(r) if r.constructor.is_none() && r.methods.is_empty() => {
            for (keys, x) in &r.fields {
                let len = steps.len();
                steps.extend(keys.iter().map(|k| k.name.clone().into()));
                string_literals(x, steps, out);
                steps.truncate(len);
            }
        }
        _ => {}
    }
}
#[derive(Clone)]
pub(crate) struct Write {
    pub selection: Selection,
    pub origin: OptionPath,
    pub path: OptionPath,
    pub span: Span,
    pub ty: Type,
    pub module: Option<Node>,
    pub config_read: Option<OptionPath>,
    pub literals: Vec<StringLiteral>,
}
#[derive(Clone, Default)]
pub(crate) struct Destination {
    pub args: Option<Types>,
    pub bases: Vec<Option<Node>>,
}

#[derive(Clone, Default)]
pub(crate) struct Facts {
    pub freeform: Option<Type>,
    pub span: Span,
    pub defaults: Vec<(OptionPath, Selection)>,
    pub families: BTreeMap<String, FamilyFacts>,
    pub rows: BTreeMap<String, RowFacts>,
    pub selectors: Vec<RowSelector>,
    pub family_owner: String,
    pub contributions: Vec<(AttributeKey, Node)>,
    pub contribution_captures: BTreeMap<Node, BTreeSet<String>>,
    pub typed_options: BTreeMap<OptionPath, Type>,
    pub policy_writes: BTreeMap<OptionPath, (String, Type)>,
    pub foreign: Vec<(Span, Option<String>)>,
    pub static_config: Vec<(OptionPath, families::SchemaExpr)>,
    pub schema_options: BTreeMap<OptionPath, String>,
    pub evaluator: Option<String>,
    pub evaluator_label: String,
    pub parent: Option<usize>,
    pub destinations: BTreeMap<OptionPath, Destination>,
    pub identity: Option<(PathBuf, String)>,
    pub composes: bool,
    pub requested: BTreeSet<String>,
    pub params: BTreeSet<String>,
    pub key_spans: BTreeMap<OptionPath, Span>,
    pub package_paths: BTreeMap<OptionPath, Span>,
    pub contract: Option<Types>,
    pub import_args: BTreeMap<String, Span>,
    pub imports: Vec<(Option<Node>, Span)>,
    pub options: BTreeMap<OptionPath, Option<Policy>>,
    pub writes: Vec<Write>,
    pub reads: BTreeSet<OptionPath>,
}
#[derive(Clone)]
pub(crate) struct RowFacts {
    pub ty: Type,
    pub span: Span,
    pub requires: Vec<AttributeKey>,
    pub source: Selection,
}

#[derive(Clone)]
pub(crate) struct RowSelector {
    pub family: Option<String>,
    pub bindings: Vec<(String, Selection)>,
    pub params: Types,
    pub selector: Selection,
    pub span: Span,
    pub local: bool,
    pub many: bool,
    pub neutral: bool,
    pub optional: bool,
}
#[derive(Clone)]
pub(crate) struct FamilyFacts {
    pub requires: Vec<AttributeKey>,
    pub row_selectors: Vec<RowSelector>,
    pub inventory: Option<(String, Selection)>,
    pub row_types: BTreeMap<String, Types>,
    pub bindings: Vec<(String, Selection)>,
    pub guarded: bool,
    pub entrypoint: Option<(Selection, Span)>,
    pub parent: Option<AttributeKey>,
    pub path: OptionPath,
    pub params: Types,
    pub span: Span,
    pub evaluator: Option<families::SchemaExpr>,
}

#[derive(Clone, Default)]
pub(crate) struct Specialization {
    pub row_types: Types,
    pub params: Option<Types>,
    pub args: Option<Types>,
    pub config: Option<Type>,
    pub pkgs: Option<Type>,
}

pub(super) fn module_value_type(
    ctx: &crate::modules::Context,
    path: &Path,
    start: usize,
    name: Option<&str>,
) -> Type {
    let source = ctx
        .root
        .as_ref()
        .and_then(|root| path.strip_prefix(root).ok())
        .unwrap_or(path)
        .into();
    Type::ModuleValue {
        owner: ctx.instance.clone(),
        source,
        start,
        name: name.map(str::to_owned),
    }
}

pub(crate) fn module_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Dyn
            | Type::Module
            | Type::Path
            | Type::Record(_)
            | Type::Function(..)
            | Type::ModuleValue { .. }
    )
}

fn argument_fields(ty: &Type, span: &Span) -> Result<Types> {
    if ty.contract_id().is_some()
        && let Type::Record(args) = shape(ty).into_owned()
        && args.contains_key("config")
    {
        return Ok(args);
    }
    Err(Error::at(
        span.clone(),
        "module argument contracts must be interfaces providing config through Module<C>",
    ))
}

pub(crate) type Scope = BTreeMap<usize, Specialization>;

impl Checker<'_> {
    fn reference(&mut self, target: &Path, name: &str) -> String {
        let dest = self
            .module_outputs
            .get(target)
            .map_or(target, PathBuf::as_path);
        if target != self.path {
            self.module_sources.insert(target.to_owned());
        }
        format!(
            "{}.{}",
            self.context.import_yax(&nix_path(
                self.out_dir,
                &dest.with_extension("yax-modules.nix")
            )),
            quote(name)
        )
    }
    pub(super) fn module_ref(&mut self, path: &[String], span: &Span) -> Result<(Type, String)> {
        let name = path.last().unwrap();
        let (provider, ty) = if path.len() == 1 {
            let start = self.file.config_modules[name].span.start;
            (
                self.path.to_owned(),
                module_value_type(self.context, self.path, start, Some(name)),
            )
        } else {
            let site = self.context.config_exports.get(path).ok_or_else(|| {
                Error::at(span.clone(), format!("unknown module {}", path.join("::")))
            })?;
            (
                site.path(self.context),
                Type::ModuleValue {
                    owner: site.owner.clone(),
                    source: site.source.clone(),
                    start: site.start,
                    name: Some(name.clone()),
                },
            )
        };
        Ok((ty, self.reference(&provider, name)))
    }
    fn module_node(&mut self, ty: &Type) -> Option<Node> {
        let Type::ModuleValue {
            owner,
            source,
            start,
            ..
        } = ty
        else {
            return None;
        };
        let path = if source.is_absolute() {
            source.clone()
        } else {
            self.context
                .package_roots
                .get(owner)
                .or(self.context.root.as_ref())?
                .join(source)
        };
        if path != self.path {
            self.module_sources.insert(path.clone());
        }
        Some((path, *start))
    }
    pub(super) fn evaluation_roots(&mut self, ty: &Type) {
        match ty {
            Type::ModuleValue { .. } => {
                if let Some(n) = self.module_node(ty) {
                    self.module_roots.insert(n);
                }
            }
            Type::Record(fields) => {
                for t in fields.values() {
                    self.evaluation_roots(t);
                }
            }
            Type::Function(_, out) if self.path.file_name().is_some_and(|p| p == "package.yax") => {
                self.evaluation_roots(out)
            }
            _ => {}
        }
    }
    fn family_owner(&self, name: Option<&str>, start: usize) -> String {
        let ctx = self.context;
        let source = ctx
            .root
            .as_deref()
            .and_then(|root| self.path.strip_prefix(root).ok())
            .unwrap_or(self.path);
        let local = match name {
            Some(name) => {
                let declared = self
                    .file
                    .public_paths
                    .get(name)
                    .map(|p| p.segments.as_slice());
                if let Some([root, rest @ ..]) = declared
                    && root == "pkg"
                {
                    rest.join("::")
                } else if let Some(mount) = ctx.mounts.get(self.path) {
                    let local = declared.map_or_else(|| name.to_owned(), |path| path.join("::"));
                    mount
                        .iter()
                        .map(String::as_str)
                        .chain([local.as_str()])
                        .collect::<Vec<_>>()
                        .join("::")
                } else {
                    format!("{}::{name}", source.display())
                }
            }
            None => {
                let (line, column) = crate::project::position(self.source, start);
                format!("{}:{}:{}", source.display(), line + 1, column + 1)
            }
        };
        if !ctx.instance.is_empty() {
            format!("input::{}::{local}", ctx.instance.replace('/', "::"))
        } else if let Some(package) = ctx
            .package_name
            .as_deref()
            .or_else(|| ctx.root.as_deref()?.file_name()?.to_str())
        {
            format!("{package}::{local}")
        } else {
            local
        }
    }

    pub(super) fn config_module(
        &mut self,
        m: &ConfigModule,
        env: &Types,
        name: Option<&str>,
    ) -> Result<(Type, String)> {
        let start = name.map_or(m.config.span.start, |name| {
            self.file.config_modules[name].span.start
        });
        self.config_reads.push(Default::default());
        let parent = self.module_stack.last().copied();
        self.module_stack.push(start);
        let mut facts = Facts {
            span: m.span.clone(),
            parent,
            composes: m.freeform.is_some()
                || m.options.is_some()
                || !m.imports.is_empty()
                || !m.namespace_imports.is_empty(),
            params: m.params.iter().map(|p| p.key.name.clone()).collect(),
            requested: m
                .pattern
                .fields
                .iter()
                .map(|(p, _)| p.key.name.clone())
                .collect(),
            ..Default::default()
        };
        let outer_params = self.schema_params.clone();
        self.schema_params.extend(facts.params.iter().cloned());
        self.schema_params.retain(|k| {
            !facts.requested.contains(k) && !m.pattern.alias.as_ref().is_some_and(|a| a.name == *k)
        });
        if let Some(a) = &m.contract {
            let ty = self.annotation(a)?;
            facts.contract = Some(argument_fields(&ty, &a.span)?);
        }
        let specialization = self.specialization.and_then(|scope| scope.get(&start));
        let args = facts
            .contract
            .as_ref()
            .or_else(|| specialization.and_then(|s| s.args.as_ref()));
        let mut param_env = env.clone();
        let mut param_bindings = String::new();
        for p in &m.params {
            let key = &p.key;
            let supplied = specialization
                .and_then(|s| s.params.as_ref())
                .map(|row| {
                    row.get(&key.name).ok_or_else(|| {
                        Error::at(
                            key.span.clone(),
                            format!(
                                "family parameter {} is unavailable at this destination",
                                key.name
                            ),
                        )
                    })
                })
                .transpose()?;
            let ty = match &p.annotation {
                Some(a) => self.annotation(a)?,
                None => supplied.cloned().unwrap_or(Type::Dyn),
            };
            if let Some(actual) = supplied
                && !satisfies(&ty, actual)
            {
                return Err(Error::at(
                    key.span.clone(),
                    format!("family parameter {} expects {ty}, found {actual}", key.name),
                ));
            }
            (self.report_type)(&key.span, &ty);
            let value = guard(
                &format!("yaxParams.{}", quote(&key.name)),
                &ty,
                &self.label(&key.span, &key.name),
            );
            param_bindings.push_str(&format!("yax_{} = {value}; ", key.name));
            param_env.insert(key.name.clone(), ty);
        }
        let mut local = param_env.clone();
        let mut pattern = m.pattern.clone();
        for (param, _) in &mut pattern.fields {
            let key = &param.key;
            let promised = match args {
                None => None,
                Some(fields) => Some(fields.get(&key.name).ok_or_else(|| {
                    let names = fields.keys().cloned().collect::<Vec<_>>().join(", ");
                    Error::at(key.span.clone(),format!("module argument {} is absent from its argument contract (available: {names})",key.name))
                })?),
            };
            let mut ty = if let Some(a) = &param.annotation {
                self.annotation(a)?
            } else {
                promised.cloned().unwrap_or(Type::Dyn)
            };
            if promised.is_some_and(|t| !satisfies(&ty, t)) {
                return Err(Error::at(
                    key.span.clone(),
                    format!("incompatible argument {}", key.name),
                ));
            }
            if key.name == "config"
                && let Some(config) = specialization.and_then(|s| s.config.as_ref())
            {
                ty = config.clone();
            }
            if key.name == "pkgs"
                && ty == Type::Dyn
                && let Some(pkgs) = specialization.and_then(|s| s.pkgs.as_ref())
            {
                ty = pkgs.clone();
            }
            local.insert(key.name.clone(), ty.clone());
            param.annotation = Some(Annotation {
                span: key.span.clone(),
                form: TypeForm::Resolved(ty),
            });
        }
        if let Some(a) = &pattern.alias {
            local.insert(a.name.clone(), Type::Dyn);
        }
        let mut imports = Vec::new();
        for expr in &m.imports {
            let mut free = BTreeSet::new();
            // A module literal is already selected. Its body is evaluated later.
            if !matches!(expr.form, Form::Module(_) | Form::Lambda(..)) {
                free_variables(expr, &mut free);
            }
            for (name, access) in free {
                if pattern.fields.iter().any(|(p, _)| p.key.name == name) {
                    facts.import_args.insert(name.to_owned(), expr.span.clone());
                } else if pattern.alias.as_ref().is_some_and(|a| a.name == name)
                    && let Access::Field(key, ..) = access
                {
                    facts
                        .import_args
                        .insert(key[0].to_owned(), expr.span.clone());
                }
            }
            if facts.import_args.contains_key("config") {
                return Err(Error::at(
                    expr.span.clone(),
                    "config is unavailable during module import selection",
                ));
            }
            let value = self.expr(expr, &local)?;
            let target = self.module_node(&value.ty);
            if !module_type(&value.ty) {
                return Err(Error::at(
                    expr.span.clone(),
                    format!("expected a module import, found {}", value.ty),
                ));
            }
            if target.is_none() {
                facts
                    .foreign
                    .push((expr.span.clone(), self.schema_expression(expr, &local)));
            }
            imports.push(format!(
                "{{ native = {}; value = {}; }}",
                target.is_some(),
                value.nix
            ));
            facts.imports.push((target, expr.span.clone()));
        }
        for (namespace, span) in &m.namespace_imports {
            for (qualified, site) in self.context.modules_in(self.path, namespace, span)? {
                let path = site.path(self.context);
                facts
                    .imports
                    .push((Some((path.clone(), site.start)), span.clone()));
                let value = self.reference(&path, qualified.last().unwrap());
                imports.push(format!("{{ native = true; value = {value}; }}"));
            }
        }
        let mut whole = "yaxArgs".to_owned();
        while pattern.fields.iter().any(|(p, _)| p.key.name == whole) {
            whole.push('\'');
        }
        let mut freeform = String::new();
        if let Some(expr) = &m.freeform {
            let raw = self.expr(expr, &local)?;
            let ty = families::nix_option_type(expr, &facts.requested, true);
            facts.freeform = Some(match ty {
                Some(Type::Attrs(item)) => *item,
                Some(Type::Json) => Type::Json,
                Some(Type::Dyn) => Type::Dyn,
                _ => {
                    return Err(Error::at(
                        expr.span.clone(),
                        "freeformType requires an attribute-set option type, such as lib.types.attrsOf(lib.types.str)",
                    ));
                }
            });
            freeform = format!("freeformType = {}; ", raw.nix);
        }
        let mut options = match &m.options {
            Some(expr) => self.module_options(
                expr,
                &local,
                &mut facts,
                &[],
                &format!("{whole}.lib"),
                &mut Vec::new(),
            )?,
            None => "{}".into(),
        };
        // Lower config once with ordinary lexical scope. The module system owns merge and evaluation.
        let config = self.expr(&m.config, &local)?;
        let mut uses = BTreeSet::new();
        free_variables(&m.config, &mut uses);
        for (name, access) in uses {
            if let Access::Field(path, start, end) = access {
                let path: Vec<_> = path.into_iter().map(str::to_owned).collect();
                if name == "pkgs" && facts.requested.contains("pkgs") {
                    facts.package_paths.entry(path).or_insert(start..end);
                } else if name == "config" && facts.requested.contains("config") {
                    self.config_reads.last_mut().unwrap().insert(path);
                }
            }
        }
        self.module_writes(&m.config, &[], &mut facts, &BTreeMap::new())?;
        families::schema_config(
            &m.config,
            self.path,
            &mut Vec::new(),
            &mut facts.static_config,
            &self.schema_params,
            families::SchemaInputs::new(self.context, &local),
        );
        let mut config = config.nix;
        let mut slots = String::new();
        let mut adapter = String::new();
        if !m.families.is_empty()
            || !m.routes.is_empty()
            || !m.rows.is_empty()
            || !m.contributions.is_empty()
        {
            adapter = format!(
                "yaxProject = ({}); ",
                include_str!("config/project-module.nix")
            );
            (options, config, slots) =
                self.compile_families(m, &local, &mut facts, &whole, options, config)?;
            if !facts.families.is_empty() {
                facts.family_owner = self.family_owner(name, m.span.start);
            }
        }
        let key = name.map_or_else(String::new, |n| {
            let root = self
                .context
                .root
                .as_deref()
                .unwrap_or_else(|| self.path.parent().unwrap());
            let id = if let Some(path) = self.file.public_paths.get(n)
                && path.segments.first().is_some_and(|s| s == "pkg")
            {
                format!("{}:{}", self.context.instance, path.segments.join("::"))
            } else if self.context.root.is_some() {
                self.context.enum_id(self.path, n)
            } else {
                format!("{}::{n}", self.path.file_name().unwrap().to_string_lossy())
            };
            facts.identity = Some((root.into(), id.clone()));
            format!(
                "key = (builtins.toString {} + {}); ",
                nix_path(self.out_dir, root),
                quote(&format!(":yax:{id}"))
            )
        });
        // The projection adapter asks a native module for its import edges and
        // family contributions. Normal Nix callers retain the original formals.
        let imports = imports.join(" ");
        let ordinary = "definition // { imports = builtins.map (edge: edge.value) edges; }";
        let closed_check = if pattern.open {
            String::new()
        } else {
            let names = pattern
                .fields
                .iter()
                .map(|(p, _)| quote(&p.key.name))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "if builtins.removeAttrs {whole} [ {names} ] != {{}} then throw \"unexpected module argument\" else "
            )
        };
        pattern.open = true;
        let body = Expr {
            span: m.config.span.clone(),
            form: Form::Native(
                Type::Dyn,
                format!(
                    "let {adapter}definition = {{ {key}{freeform}options = {options}; config = {config}; }}; yaxSlots = {{ {slots} }}; edges = [ {imports} ]; in if {whole} ? \"yax/families\" then definition // {{ inherit edges; slots = yaxSlots; }} else {closed_check}{ordinary}"
                ),
            ),
        };
        self.schema_params = outer_params;
        self.module_stack.pop();
        let reads = self.config_reads.pop().unwrap();
        if !facts.params.contains("config") {
            facts.reads = reads;
        }
        self.facts.insert(start, facts);
        let (_, mut nix) = self.pattern_lambda(&pattern, &body, &param_env, None)?;
        if !param_bindings.is_empty() {
            let names = m
                .params
                .iter()
                .map(|p| quote(&p.key.name))
                .collect::<Vec<_>>()
                .join(" ");
            nix = format!(
                "{{ _type = \"yax-family-module\"; __yaxParamNames = [ {names} ]; __yaxBind = yaxParams: let {param_bindings}in {nix}; }}"
            );
        }
        Ok((module_value_type(self.context, self.path, start, name), nix))
    }
    fn module_options<'a>(
        &mut self,
        expr: &'a Expr,
        env: &Types,
        facts: &mut Facts,
        prefix: &[String],
        lib: &str,
        scopes: &mut Vec<&'a [(AttributeKey, Expr)]>,
    ) -> Result<String> {
        if let Form::Let(bindings, body) = &expr.form {
            let (local, head) = self.let_bindings(bindings, env)?;
            scopes.push(bindings);
            let declaration = self.module_options(body, &local, facts, prefix, lib, scopes)?;
            scopes.pop();
            return Ok(format!("{head}in {declaration})"));
        }
        if let Some((ty, nix)) = self.value_option(expr, lib)? {
            facts.typed_options.insert(prefix.to_vec(), ty);
            facts.options.insert(prefix.to_vec(), None);
            return Ok(nix);
        }
        if let Some((policy, record)) = Policy::parse(expr) {
            if prefix.is_empty() {
                return Err(Error::at(
                    expr.span.clone(),
                    "an option declaration needs a name",
                ));
            }
            let mut dest = Destination::default();
            let mut bases = Vec::new();
            let mut special = "{}".to_owned();
            let nested = matches!(policy, Policy::Submodule | Policy::AttrsOfSubmodules);
            if !record.methods.is_empty()
                || record.arguments.len() > usize::from(nested)
                || (!nested && !record.fields.is_empty())
            {
                return Err(Error::at(
                    expr.span.clone(),
                    format!("unexpected parameters for {policy:?}"),
                ));
            }
            if let Some(a) = record.arguments.first() {
                let raw = match &a.form {
                    TypeForm::Value(a) => a.as_ref(),
                    _ => a,
                };
                let ty = self.annotation(raw)?;
                dest.args = Some(argument_fields(&ty, &a.span)?);
            }
            for (keys, value) in &record.fields {
                match keys.as_slice() {
                    [k] if k.name == "modules" => {
                        let Form::List(items) = &value.form else {
                            return Err(Error::at(
                                value.span.clone(),
                                "expected a list of base modules",
                            ));
                        };
                        for e in items {
                            let v = self.expr(e, env)?;
                            if !module_type(&v.ty) {
                                return Err(Error::at(
                                    e.span.clone(),
                                    format!("expected a base module, found {}", v.ty),
                                ));
                            }
                            dest.bases.push(self.module_node(&v.ty));
                            bases.push(format!("({})", v.nix));
                        }
                    }
                    [k] if k.name == "specialArgs" => {
                        let v = self.expr(value, env)?;
                        if !matches!(
                            shape(&v.ty).as_ref(),
                            Type::Record(_) | Type::Attrs(_) | Type::Dyn
                        ) {
                            return Err(Error::at(
                                value.span.clone(),
                                "specialArgs must be an attribute set",
                            ));
                        }
                        if let (Some(args), Type::Record(fields)) =
                            (&dest.args, shape(&v.ty).as_ref())
                        {
                            for (name, actual) in fields {
                                if let Some(ty) = args.get(name)
                                    && !accepts(ty, actual)
                                {
                                    return Err(Error::at(
                                        value.span.clone(),
                                        format!("specialArgs.{name} expects {ty}, found {actual}"),
                                    ));
                                }
                            }
                        }
                        special = v.nix;
                    }
                    _ => {
                        return Err(Error::at(
                            keys[0].span.clone(),
                            "expected modules or specialArgs",
                        ));
                    }
                }
            }
            if nested {
                facts.destinations.insert(prefix.to_vec(), dest);
            }
            facts.options.insert(prefix.to_vec(), Some(policy));
            return Ok(policy.nix(lib, &bases, &special));
        }
        if let Form::Record(record) = &expr.form
            && record.constructor.is_none()
            && record.methods.is_empty()
        {
            let mut fields = String::new();
            for (keys, value) in &record.fields {
                let mut path = prefix.to_vec();
                path.extend(keys.iter().map(|k| k.name.clone()));
                let value = self.module_options(value, env, facts, &path, lib, scopes)?;
                let key = keys
                    .iter()
                    .map(|k| quote(&k.name))
                    .collect::<Vec<_>>()
                    .join(".");
                fields.push_str(&format!("{key} = {value}; "));
            }
            return Ok(format!("{{ {fields}}}"));
        }
        let value = self.expr(expr, env)?;
        if let Some(option) = self.policy_option(&value, lib, &expr.span, facts, prefix)? {
            return Ok(option);
        }
        if !matches!(value.ty, Type::Dyn | Type::Record(_) | Type::OpenRecord(_)) {
            return Err(Error::at(
                expr.span.clone(),
                format!("expected an option declaration, found {}", value.ty),
            ));
        }
        let scoped = families::option_expression(expr, scopes);
        let expr = scoped.as_ref();
        if facts.requested.contains("lib")
            && let Some(ty) = families::declared_type(expr, &facts.requested)
        {
            facts.typed_options.insert(prefix.to_vec(), ty);
        } else if let Some(value) = families::schema_expr_in(
            expr,
            self.path,
            &facts.requested,
            families::SchemaInputs::new(self.context, env),
        ) {
            let mut free = BTreeSet::new();
            free_variables(expr, &mut free);
            let args: BTreeSet<_> = free
                .into_iter()
                .map(|(name, _)| name)
                .filter(|name| facts.requested.contains(*name))
                .collect();
            let formals = args.iter().map(|k| format!("{k}, ")).collect::<String>();
            let bindings = args
                .iter()
                .map(|k| format!("schema_{k} = {k}; "))
                .collect::<String>();
            let rhs = if bindings.is_empty() {
                value
            } else {
                format!("(let {bindings}in {value})")
            };
            let key = prefix
                .iter()
                .map(|k| quote(k))
                .collect::<Vec<_>>()
                .join(".");
            facts.schema_options.insert(
                prefix.to_vec(),
                format!("({{ {formals}... }}: {{ options.{key} = {rhs}; }})"),
            );
        }
        // A foreign option declaration may supply a default or transform the
        // merged value. Do not infer a module target from writes alone.
        let default = match &expr.form {
            Form::Call(fun, arg) if matches!(&fun.form, Form::Select(base, k) if k.name == "mkOption" && matches!(&base.form, Form::Var(n) if n == "lib") && facts.requested.contains("lib")) => {
                match &arg.form {
                    Form::Record(r) if !r.fields.iter().any(|(p, _)| p[0].name == "apply") => r
                        .fields
                        .iter()
                        .find(|(p, _)| p[0].name == "default")
                        .map(|(_, v)| self.selection(v)),
                    _ => Some(Selection::Unknown),
                }
            }
            _ => Some(Selection::Unknown),
        };
        if let Some(v) = default {
            facts.defaults.push((prefix.to_vec(), v));
        }
        facts.options.insert(prefix.to_vec(), None);
        Ok(value.nix)
    }
    fn module_writes(
        &mut self,
        expr: &Expr,
        path: &[String],
        facts: &mut Facts,
        bindings: &BTreeMap<String, Selection>,
    ) -> Result<()> {
        if let Form::KeyedField(key, value) = &expr.form {
            let mut nested = path.to_vec();
            nested.push(match &key.form {
                Form::String(s) => s.clone(),
                _ => "<computed key>".into(),
            });
            return self.module_writes(value, &nested, facts, bindings);
        }
        if let Form::Record(record) = &expr.form
            && record.constructor.is_none()
            && record.methods.is_empty()
            && (!record.fields.is_empty() || path.is_empty())
        {
            for (keys, value) in &record.fields {
                let mut next = path.to_vec();
                next.extend(keys.iter().map(|k| k.name.clone()));
                facts
                    .key_spans
                    .insert(next.clone(), keys.last().unwrap().span.clone());
                self.module_writes(value, &next, facts, bindings)?;
            }
            return Ok(());
        }
        if let Form::Call(f, value) = &expr.form {
            let (op, cond) = if let Form::Call(op, cond) = &f.form {
                (op.as_ref(), Some(cond))
            } else {
                (f.as_ref(), None)
            };
            if let Form::Select(base, key) = &f.form
                && key.name == "mkMerge"
                && facts.requested.contains("lib")
                && !bindings.contains_key("lib")
                && matches!(&base.form, Form::Var(n) if n == "lib")
                && let Form::List(parts) = &value.form
            {
                for part in parts {
                    self.module_writes(part, path, facts, bindings)?;
                }
                return Ok(());
            }
            if let Form::Select(base, key) = &op.form
                && facts.requested.contains("lib")
                && !bindings.contains_key("lib")
                && matches!(&base.form,Form::Var(n) if n == "lib")
                && matches!(
                    (key.name.as_str(), cond),
                    ("mkIf", Some(_)) | ("mkBefore" | "mkAfter" | "mkDefault" | "mkForce", None)
                )
            {
                if let Some(cond) = cond
                    && let Some(ty) = self.module_types.get(&(cond.span.start, cond.span.end))
                    && !accepts(&Type::Bool, ty)
                {
                    return Err(Error::at(
                        cond.span.clone(),
                        format!("expected bool, found {ty}"),
                    ));
                }
                return self.module_writes(value, path, facts, bindings);
            }
        }
        if let Form::Let(defs, body) = &expr.form {
            let mut local = bindings.clone();
            for i in binding_order(defs)? {
                let (key, value) = &defs[i];
                let selection = self.selection_in(value, &local);
                local.insert(key.name.clone(), selection);
            }
            return self.module_writes(body, path, facts, &local);
        }
        let ty = self
            .module_types
            .get(&(expr.span.start, expr.span.end))
            .cloned()
            .unwrap_or(Type::Dyn);
        let mut base = expr;
        let mut keys = Vec::new();
        while let Form::Select(next, key) = &base.form {
            keys.push(key.name.clone());
            base = next;
        }
        keys.reverse();
        let config_read = (matches!(&base.form,Form::Var(n) if n=="config")
            && facts.requested.contains("config"))
        .then_some(keys);
        let mut leaves = vec![(
            path.to_vec(),
            ty,
            config_read,
            self.selection_in(expr, bindings),
        )];
        while let Some((path, ty, read, selection)) = leaves.pop() {
            if let Type::Record(fields) = &ty
                && !fields.is_empty()
            {
                for (key, value) in fields {
                    let mut child = path.clone();
                    child.push(key.clone());
                    let child_read = read.as_ref().map(|p| {
                        let mut p = p.clone();
                        p.push(key.clone());
                        p
                    });
                    leaves.push((
                        child,
                        value.clone(),
                        child_read,
                        selection.clone().field(key),
                    ));
                }
                continue;
            }
            let module = self.module_node(&ty);
            let mut literals = Vec::new();
            string_literals(expr, &mut Vec::new(), &mut literals);
            facts.writes.push(Write {
                selection,
                origin: path.clone(),
                path,
                span: expr.span.clone(),
                ty,
                module,
                config_read: read,
                literals,
            });
        }
        Ok(())
    }
}
