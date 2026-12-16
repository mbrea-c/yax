//! Dependency discovery evaluates only the manifest projection. Do not ask the
//! type checker to resolve imports before we know which packages own them.
use crate::{check::quote, modules, parser, project::Buffers, syntax::*};
use serde::Deserialize;
use std::io::Write;
use std::process::Stdio;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Default, serde::Serialize, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub package: Info,
    #[serde(default)]
    pub inputs: BTreeMap<String, Dependency>,
    #[serde(default)]
    pub export: Export,
}
#[derive(Clone, Default, serde::Serialize, Deserialize)]
pub struct Info {
    pub name: Option<String>,
    pub version: Option<String>,
    #[serde(rename = "optionTypes")]
    pub option_types: Option<String>,
}
#[derive(Clone, Default, serde::Serialize, Deserialize)]
pub struct Export {
    #[serde(default)]
    pub flake: bool,
}
#[derive(Clone, Debug, Default, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    #[serde(rename = "__yaxInput", skip_serializing_if = "Option::is_none")]
    pub typed: Option<TypedInput>,
    #[serde(rename = "__yaxRelease", skip_serializing_if = "Option::is_none")]
    pub release: Option<Release>,
    pub kind: Option<String>,
    pub path: Option<String>,
    pub git: Option<String>,
    pub url: Option<String>,
    pub dir: Option<String>,
    pub rev: Option<String>,
    pub branch: Option<String>,
    pub version: Option<String>,
    pub follows: Option<String>,
    #[serde(default)]
    pub shared: bool,
    #[serde(default)]
    pub inputs: BTreeMap<String, Dependency>,
    pub trusted: Option<String>,
    #[serde(rename = "flake")]
    pub is_flake: Option<bool>,
}

#[derive(Clone, Debug, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypedInput {
    pub constructor: String,
    pub spec: serde_json::Value,
    #[serde(
        default,
        rename = "lockFiles",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub lock_files: BTreeMap<String, String>,
    #[serde(skip)]
    pub metadata: BTreeMap<String, String>,
}

// Project data before provider packages are available. Leave constructors
// outside input positions (including ordinary manifest helpers) alone.
fn project_inputs(expr: &mut Expr, depth: usize) -> Result<()> {
    match &mut expr.form {
        Form::Let(_, body) => project_inputs(body, depth)?,
        Form::If(_, yes, no) => {
            project_inputs(yes, depth)?;
            project_inputs(no, depth)?;
        }
        Form::Record(record) if depth < 2 => {
            for (keys, value) in &mut record.fields {
                if depth == 1 || keys[0].name == "inputs" {
                    project_inputs(value, depth + keys.len())?;
                }
            }
        }
        Form::Record(record) if depth == 2 && record.constructor.is_some() => {
            let key = record.constructor.take().unwrap();
            if !record.methods.is_empty() || !record.arguments.is_empty() {
                return Err(Error::at(
                    key.span,
                    "input constructors require plain data fields",
                ));
            }
            let field = |name: &str| AttributeKey {
                name: name.into(),
                span: key.span.clone(),
            };
            let literal = |s: &str| Expr {
                form: Form::String(s.into()),
                span: key.span.clone(),
            };
            match key.name.as_str() {
                "CratesIo" => {
                    let fields = std::mem::take(record);
                    record.fields.push((
                        vec![field("__yaxRelease")],
                        Expr {
                            span: expr.span.clone(),
                            form: Form::Record(fields),
                        },
                    ));
                }
                "Flake" | "Git" | "Yax" => {
                    let kind = match key.name.as_str() {
                        "Git" => "git",
                        "Flake" => "flake",
                        _ => "yax",
                    };
                    record.fields.push((vec![field("kind")], literal(kind)));
                }
                _ => {
                    // These two fields describe graph edges and files owned by
                    // the requesting package. They are not struct fields.
                    let mut data = std::mem::take(record);
                    for (mut path, value) in std::mem::take(&mut data.fields) {
                        match path[0].name.as_str() {
                            "inputs" => record.fields.push((path, value)),
                            "lockFiles" => {
                                path.insert(0, field("__yaxInput"));
                                record.fields.push((path, value));
                            }
                            _ => data.fields.push((path, value)),
                        }
                    }
                    let spec = Expr {
                        span: expr.span.clone(),
                        form: Form::Record(data),
                    };
                    record.fields.extend([
                        (
                            vec![field("__yaxInput"), field("constructor")],
                            literal(&key.name),
                        ),
                        (vec![field("__yaxInput"), field("spec")], spec),
                    ]);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn read(path: &Path, buffers: &Buffers) -> Result<Manifest> {
    let source = modules::source(buffers, path)?;
    let mut file = parser::parse(&source)?;
    project_inputs(&mut file.body, 0)?;
    let mut stack = BTreeSet::from([path.to_owned()]);
    let value = emit_file(&file, path, buffers, &mut stack, true);
    // Discard Nix string context on serialization and retain local paths as paths
    // in the checkout, rather than copying path-valued descriptors into the store.
    let expr = format!(
        "let m = {value}; paths = x: if builtins.isPath x then toString x else if builtins.isAttrs x then builtins.mapAttrs (_: paths) x else if builtins.isList x then map paths x else x; in if (m.package or {{}}) ? discover then throw \"package.discover has been replaced by pub recursive mod NAME;\" else paths {{ package=m.package or {{}}; inputs=m.inputs or {{}}; export=m.export or {{}}; }}"
    );
    let mut child = Command::new("nix-instantiate")
        .current_dir(path.parent().unwrap())
        .args(["--eval", "--strict", "--json", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::at(0..0, e.to_string()))?;
    let sent = child.stdin.take().unwrap().write_all(expr.as_bytes());
    let out = child
        .wait_with_output()
        .map_err(|e| Error::at(0..0, e.to_string()))?;
    if sent.is_err() && out.status.success() {
        return Err(Error::at(0..0, "could not send manifest to Nix"));
    }
    if !out.status.success() {
        return Err(Error::at(
            file.body.span,
            format!(
                "evaluating package metadata: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::at(0..0, format!("invalid package metadata: {e}")))
}

fn emit_file(
    file: &File,
    path: &Path,
    buffers: &Buffers,
    stack: &mut BTreeSet<PathBuf>,
    manifest: bool,
) -> String {
    let mut enums = BTreeSet::new();
    loop {
        let before = enums.len();
        for (name, declaration) in &file.aliases {
            if matches!(declaration.form, TypeForm::Enum(_))
                || declaration
                    .named_alias()
                    .is_some_and(|alias| enums.contains(alias))
            {
                enums.insert(name.clone());
            }
        }
        if enums.len() == before {
            break;
        }
    }
    let imports = file
        .imports
        .iter()
        .flat_map(|i| i.names.iter().map(|k| &k.name));
    let defaults = crate::check::interface_defaults(file, imports);
    let mut tables = BTreeMap::<String, BTreeMap<String, usize>>::new();
    let mut qualified = BTreeMap::new();
    for block in &file.implementations {
        let mut members = BTreeMap::new();
        if let Some(contract) = &block.contract
            && let Ok(all) = &defaults
            && let Some(table) = all.get(&contract.name)
        {
            for (key, origins) in table {
                if origins.len() == 1 {
                    members.insert(key.clone(), *origins.first().unwrap());
                }
            }
        }
        members.extend(
            block
                .methods
                .iter()
                .map(|m| (m.key.name.clone(), m.key.span.start)),
        );
        let table = tables.entry(block.target.name.clone()).or_default();
        for (name, origin) in members {
            if let Some(contract) = &block.contract {
                table.insert(format!("{}::{name}", contract.name), origin);
            }
            table.entry(name).or_insert(origin);
        }
    }
    for iface in file.interfaces.values() {
        for m in &iface.methods {
            qualified.insert(
                (iface.key.name.clone(), m.key.name.clone()),
                m.params.is_empty(),
            );
        }
    }
    let declarations = Declarations {
        enums,
        defaults,
        tables,
        qualified,
    };
    let body = emit(&file.body, path, buffers, stack, &declarations, manifest);
    let mut bindings = String::from("yax_null = null; yax_builtins = builtins; ");
    for name in file.config_modules.keys() {
        bindings.push_str(&format!(
            "yax_{name} = throw \"modules are unavailable during manifest discovery\"; "
        ));
    }
    for methods in file
        .interfaces
        .values()
        .map(|i| &i.methods)
        .chain(file.implementations.iter().map(|i| &i.methods))
    {
        for method in methods {
            if let Some(expr) = &method.body {
                let code = emit(expr, path, buffers, stack, &declarations, false);
                bindings.push_str(&format!(
                    "yaxManifestDefault{} = {}; ",
                    method.key.span.start,
                    method_code(method, code)
                ));
            }
        }
    }
    format!("(let {bindings}in {body})")
}

struct Declarations {
    tables: BTreeMap<String, BTreeMap<String, usize>>,
    qualified: BTreeMap<(String, String), bool>,
    enums: BTreeSet<String>,
    defaults: Result<crate::check::Defaults>,
}

impl Declarations {
    fn methods(&self, target: &str) -> String {
        let Some(table) = self.tables.get(target) else {
            return String::new();
        };
        let slots = table
            .iter()
            .map(|(name, origin)| format!("{}=yaxManifestDefault{origin};", quote(name)))
            .collect::<String>();
        format!("__methods={{ {slots} }}; ")
    }
    fn call(&self, interface: &str, key: &str, receiver: String) -> String {
        let slot = quote(&format!("{interface}::{key}"));
        let unit = if self.qualified.get(&(interface.into(), key.into())) == Some(&true) {
            " null"
        } else {
            ""
        };
        format!(
            "(let r={receiver}; f=r.__methods.{slot} or r.__methods.{}; in f r{unit})",
            quote(key)
        )
    }
}
fn method_code(method: &Method, mut body: String) -> String {
    if method.params.is_empty() {
        body = format!("_: {body}");
    }
    for p in method.params.iter().rev() {
        body = format!("yax_{}: {body}", p.key.name);
    }
    format!("yax_self: {body}")
}

fn emit(
    e: &Expr,
    path: &Path,
    buffers: &Buffers,
    stack: &mut BTreeSet<PathBuf>,
    declarations: &Declarations,
    manifest: bool,
) -> String {
    use Form::*;
    let mut sub = |v: &Expr| emit(v, path, buffers, stack, declarations, false);
    let fail = |why: &str| format!("(throw {})", quote(&format!("{}: {why}", path.display())));
    match &e.form {
        Unit => "null".into(),
        Float(n) => crate::check::nix_float(*n),
        Int(n) => format!("({n})"),
        Bool(b) => b.to_string(),
        String(s) => quote(s),
        Var(s) => format!("yax_{s}"),
        Path(p) | Import(p) => {
            let target = match modules::source_path(path, p, None, &e.span) {
                Ok(p) => p,
                Err(err) => return fail(&err.message),
            };
            let literal = format!("(/. + {})", quote(&target.to_string_lossy()));
            if matches!(&e.form, Path(_)) {
                return literal;
            }
            if target.extension().is_none_or(|ext| ext != "yax") {
                return format!("(import {literal})");
            }
            if !stack.insert(target.clone()) {
                return fail("cyclic manifest import");
            }
            let result = modules::source(buffers, &target)
                .and_then(|s| parser::parse(&s))
                .map(|f| emit_file(&f, &target, buffers, stack, false))
                .unwrap_or_else(|err| fail(&err.message));
            stack.remove(&target);
            result
        }
        Template { indented, parts } => {
            let delim = if *indented { "''" } else { "\"" };
            let mut s = delim.to_string();
            for p in parts {
                match p {
                    StringPart::Text(t) if *indented => s.push_str(t),
                    StringPart::Text(t) => {
                        let literal = quote(t);
                        s.push_str(&literal[1..literal.len() - 1]);
                    }
                    StringPart::Expression(x) => s.push_str(&format!("${{{}}}", sub(x))),
                }
            }
            s.push_str(delim);
            s
        }
        Variant(target, tag, fields) => {
            let mut nix = format!(
                "{{ __tag = {}; {}",
                quote(&tag.name),
                declarations.methods(&target.name)
            );
            for (key, value) in fields {
                nix.push_str(&format!("{} = {}; ", quote(&key[0].name), sub(value)));
            }
            nix.push('}');
            nix
        }
        Match(target, arms) => {
            let mut cases = Vec::new();
            let mut fallback = fail("no match arm for manifest enum value");
            for arm in arms {
                if let Some((_, tag)) = &arm.variant {
                    let condition = format!("yaxMatch.__tag == {}", quote(&tag.name));
                    let bindings = arm
                        .fields
                        .iter()
                        .map(|field| {
                            format!("yax_{} = yaxMatch.{}; ", field.name, quote(&field.name))
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    let body = sub(&arm.body);
                    let body = if bindings.is_empty() {
                        body
                    } else {
                        format!("(let {bindings}in {body})")
                    };
                    cases.push(format!("if {condition} then {body} else "));
                } else {
                    fallback = sub(&arm.body);
                    break;
                }
            }
            let target = sub(target);
            format!(
                "(let yaxMatch = {target}; in builtins.seq yaxMatch.__tag ({}{fallback}))",
                cases.join("")
            )
        }
        Record(r) => {
            let mut s = "{ ".to_owned();
            for (keys, v) in &r.fields {
                let key = keys
                    .iter()
                    .map(|k| quote(&k.name))
                    .collect::<Vec<_>>()
                    .join(".");
                if manifest && !matches!(keys[0].name.as_str(), "inputs" | "package" | "export") {
                    continue;
                }
                s.push_str(&format!("{key} = {}; ", sub(v)));
            }
            let mut methods = BTreeMap::new();
            if let Some(key) = &r.constructor {
                s.push_str(&declarations.methods(&key.name));
                match &declarations.defaults {
                    Ok(defaults) => {
                        if let Some(table) = defaults.get(&key.name) {
                            for (name, origins) in table {
                                let code = if origins.len() == 1 {
                                    format!("yaxManifestDefault{}", origins.first().unwrap())
                                } else {
                                    fail(&format!("missing or ambiguous method {name}"))
                                };
                                methods.insert(name.clone(), code);
                            }
                        }
                    }
                    Err(e) => return fail(&e.message),
                }
            }
            for method in &r.methods {
                methods.insert(
                    method.key.name.clone(),
                    method_code(method, sub(method.body.as_ref().unwrap())),
                );
            }
            if !methods.is_empty() {
                s.push_str("__methods = { ");
                for (name, code) in methods {
                    s.push_str(&format!("{} = {code}; ", quote(&name)));
                }
                s.push_str("}; ");
            }
            s.push('}');
            s
        }
        List(v) => format!(
            "[ {} ]",
            v.iter()
                .map(|x| format!("({})", sub(x)))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        Let(bindings, body) => {
            let vars = bindings
                .iter()
                .map(|(k, v)| format!("yax_{} = {}; ", k.name, sub(v)))
                .collect::<Vec<_>>()
                .join("");
            format!(
                "(let {vars} in {})",
                emit(body, path, buffers, stack, declarations, manifest)
            )
        }
        Lambda(LambdaParam::Name(p), body) => format!("(yax_{}: {})", p.key.name, sub(body)),
        Lambda(LambdaParam::Pattern(p), body) => {
            let mut vars = std::string::String::new();
            if let Some(a) = &p.alias {
                vars.push_str(&format!("yax_{}=args; ", a.name));
            }
            for (p, d) in &p.fields {
                let name = &p.key.name;
                let default = d
                    .as_ref()
                    .map(|v| format!(" or {}", sub(v)))
                    .unwrap_or_default();
                vars.push_str(&format!("yax_{name} = args.{}{default}; ", quote(name)));
            }
            let body = sub(body);
            if vars.is_empty() {
                format!("(args: {body})")
            } else {
                format!("(args: let {vars} in {body})")
            }
        }
        KeyedField(k, v) => format!("{{ ${{{}}} = {}; }}", sub(k), sub(v)),
        ComputedSelect(v, k) => format!("(builtins.getAttr ({}) ({}))", sub(k), sub(v)),
        Select(v, k) => format!("({}).{}", sub(v), quote(&k.name)),
        Method(v, k, MethodAccess::Unbound) if matches!(&v.form, Var(name) if declarations.enums.contains(name)) =>
        {
            let Var(name) = &v.form else { unreachable!() };
            format!(
                "{{ __tag = {}; {} }}",
                quote(&k.name),
                declarations.methods(name)
            )
        }
        Method(v, k, b) => {
            let v = sub(v);
            crate::check::collections::dynamic_method(&v, &k.name, *b)
        }
        Qualified(_, contract, key, receiver) => {
            declarations.call(&contract.name, &key.name, sub(receiver))
        }
        Call(f, x)
            if let Method(base, key, MethodAccess::Unbound) = &f.form
                && let Var(name) = &base.form
                && declarations
                    .qualified
                    .contains_key(&(name.clone(), key.name.clone())) =>
        {
            declarations.call(name, &key.name, sub(x))
        }
        Call(f, x) => format!("(({}) ({}))", sub(f), sub(x)),
        Generic(_, v) | Specialize(v, _) | Cast(v, _) => sub(v),
        If(c, a, b) => format!("(if {} then {} else {})", sub(c), sub(a), sub(b)),
        Binary(op, a, b) => format!("({} {} {})", sub(a), op.symbol(), sub(b)),
        Lookup(s) => format!("<{s}>"),
        Module(_) | ModuleRef(_) => {
            "(throw \"modules are unavailable during manifest discovery\")".into()
        }
        Native(_, code) => code.clone(),
        ImportLookup(x) => format!("(import {})", sub(x)),
    }
}
