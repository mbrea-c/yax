use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;

pub type Span = Range<usize>;

#[derive(Clone, Debug)]
pub struct Error {
    pub span: Span,
    pub message: String,
}

impl Error {
    pub fn at(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
        }
    }
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Type {
    Module,
    ModuleValue {
        owner: String,
        source: std::path::PathBuf,
        start: usize,
        name: Option<String>,
    },
    Param(String),
    Constraints(BTreeMap<String, Type>, Box<Type>),
    Intersection(Vec<Type>, Box<Type>),
    Bound(String, Box<Type>),
    Contract(Box<ContractInfo>, Box<Type>),
    Object(String, Box<Type>),
    View(String, Box<Type>),
    Named(Box<NamedType>),
    Poly(Vec<String>, Box<Type>),
    Template(String, Vec<String>, Box<Type>),
    Applied(Box<Type>, Vec<Type>),
    Recursive(String, Vec<Type>),
    Receiver,
    Unit,
    Int,
    Float,
    Bool,
    String,
    Path,
    Package,
    Json,
    // A foreign value with types known for the fields used by this evaluation.
    Observed(Box<Type>, BTreeMap<String, Type>),
    Union(Vec<Type>),
    Dyn,
    List(Box<Type>),
    Attrs(Box<Type>),
    Record(BTreeMap<String, Type>),
    OpenRecord(BTreeMap<String, Type>),
    Pattern {
        fields: BTreeMap<String, Type>,
        optional: std::collections::BTreeSet<String>,
        open: bool,
    },
    Function(Box<Type>, Box<Type>),
    // Builtin overloads have disjoint primitive argument types.
    Overload(Vec<(Type, Type)>),
    Enum(EnumType),
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContractInfo {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub source: std::path::PathBuf,
    pub defaults: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NamedType {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub source: std::path::PathBuf,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, std::path::PathBuf>,
    pub data: Type,
    pub methods: BTreeMap<String, Type>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EnumType {
    pub id: String,
    pub name: String,
    pub variants: BTreeMap<String, BTreeMap<String, Type>>,
}

pub fn parameter_name(id: &str) -> &str {
    id.split_once('#').map_or(id, |(name, _)| name)
}

fn display_application(f: &mut fmt::Formatter, name: &str, args: &[Type]) -> fmt::Result {
    write!(
        f,
        "{name}<{}>",
        args.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn display_parameters(ids: &[String], body: &Type) -> String {
    ids.iter()
        .map(|id| {
            let name = parameter_name(id);
            if let Type::Constraints(bounds, _) = body
                && let Some(bound) = bounds.get(id)
            {
                if let Type::View(contract, _) = bound {
                    format!("{name}: {contract}")
                } else {
                    format!("{name}: {bound}")
                }
            } else {
                name.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

impl Type {
    pub(crate) fn union(parts: impl IntoIterator<Item = Type>) -> Self {
        let mut members = Vec::new();
        for part in parts {
            let alternatives = match part {
                Type::Union(xs) => xs,
                t => vec![t],
            };
            for t in alternatives {
                if !members.contains(&t) {
                    members.push(t);
                }
            }
        }
        if members.len() == 1 {
            members.pop().unwrap()
        } else {
            Self::Union(members)
        }
    }
    pub fn allows_unbound(&self) -> bool {
        !matches!(
            self,
            Self::Dyn
                | Self::View(..)
                | Self::Union(_)
                | Self::Intersection(..)
                | Self::Contract(..)
                | Self::OpenRecord(..)
                | Self::Attrs(_)
                | Self::Bound(..)
        )
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dyn => f.write_str("any"),
            Self::Int => f.write_str("int"),
            Self::Float => f.write_str("float"),
            Self::String => f.write_str("str"),
            Self::Bool => f.write_str("bool"),
            Self::Path => f.write_str("path"),
            Self::Module => f.write_str("Module"),
            Self::ModuleValue { name, .. } => f.write_str(name.as_deref().unwrap_or("module")),
            Self::Contract(_, shape) => write!(f, "{shape}"),
            Self::Named(n) => f.write_str(&n.name),
            Self::Object(_, shape) => write!(f, "{shape}"),
            Self::Bound(p, _) => f.write_str(parameter_name(p)),
            Self::View(name, _) => write!(f, "dyn {name}"),
            Self::Enum(ty) => f.write_str(&ty.name),
            Self::Observed(base, _) => write!(f, "{base}"),
            Self::Union(parts) => f.write_str(
                &parts
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" | "),
            ),
            Self::Intersection(parts, _) => f.write_str(
                &parts
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" & "),
            ),
            Self::Constraints(_, body) => write!(f, "{body}"),
            Self::Param(p) => f.write_str(parameter_name(p)),
            Self::Poly(ps, body) => write!(f, "<{}>{body}", display_parameters(ps, body)),
            Self::Template(name, ps, body) => write!(f, "{name}<{}>", display_parameters(ps, body)),
            Self::Applied(template, args) => {
                let Self::Template(name, ..) = template.as_ref() else {
                    return Err(fmt::Error);
                };
                display_application(f, name, args)
            }
            Self::Recursive(name, args) => display_application(f, name, args),
            Self::Receiver => f.write_str("Self"),
            Self::List(t) => write!(f, "List<{t}>"),
            Self::Attrs(t) => write!(f, "Attrs<{t}>"),
            Self::Overload(cases) => f.write_str(
                &cases
                    .iter()
                    .map(|(a, b)| format!("({a} -> {b})"))
                    .collect::<Vec<_>>()
                    .join(" & "),
            ),
            Self::Function(a, b) => write!(f, "({a}) -> {b}"),
            Self::Pattern {
                fields,
                optional,
                open,
            } => {
                let mut items: Vec<_> = fields
                    .iter()
                    .map(|(name, ty)| {
                        let suffix = if optional.contains(name) { "?" } else { "" };
                        format!("{name}{suffix}: {ty}")
                    })
                    .collect();
                if *open {
                    items.push("...".into());
                }
                write!(f, "{{ {} }}", items.join(", "))
            }
            Self::Record(fields) | Self::OpenRecord(fields) => {
                let fields: Vec<_> = fields.iter().map(|(k, v)| format!("{k}: {v}")).collect();
                write!(f, "{{ {} }}", fields.join(", "))
            }
            other => write!(f, "{other:?}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Annotation {
    pub span: Span,
    pub form: TypeForm,
}
impl Annotation {
    pub fn named_alias(&self) -> Option<&str> {
        match &self.form {
            TypeForm::Name(name) => Some(name),
            TypeForm::Value(inner) => inner.named_alias(),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NominalDecl {
    pub id: String,
    pub owner: String,
    pub source: std::path::PathBuf,
    pub name: String,
    pub data: Annotation,
    pub blocks: Vec<ImplBlock>,
    pub extensions: BTreeMap<String, (Type, std::path::PathBuf)>,
}

#[derive(Clone, Debug)]
pub enum TypeForm {
    Resolved(Type),
    Poly(Vec<TypeParameter>, Box<Annotation>),
    Template(AttributeKey, Vec<TypeParameter>, Box<Annotation>),
    Apply(AttributeKey, Vec<Annotation>),
    Receiver,
    Name(String),
    Enum(EnumDecl),
    Struct(BTreeMap<String, Annotation>),
    Nominal(Box<NominalDecl>),
    View(Box<Annotation>),
    Contract(Box<ContractInfo>, Box<Annotation>),
    Value(Box<Annotation>),
    Unit,
    Function(Box<Annotation>, Box<Annotation>),
    Union(Vec<Annotation>),
    Intersection(Vec<Annotation>),
    Merge(Vec<Annotation>),
    List(Box<Annotation>),
    Attrs(Box<Annotation>),
    Record(BTreeMap<String, Annotation>),
    OpenRecord(BTreeMap<String, Annotation>),
}
#[derive(Clone, Debug)]
pub struct TypeParameter {
    pub key: AttributeKey,
    pub bound: Option<Annotation>,
}
impl std::ops::Deref for TypeParameter {
    type Target = AttributeKey;
    fn deref(&self) -> &AttributeKey {
        &self.key
    }
}

#[derive(Clone, Debug)]
pub struct Parameter {
    pub key: AttributeKey,
    pub annotation: Option<Annotation>,
}

#[derive(Clone, Debug)]
pub struct Pattern {
    pub alias: Option<AttributeKey>,
    pub fields: Vec<(Parameter, Option<Expr>)>,
    pub open: bool,
}

#[derive(Clone, Debug)]
pub enum LambdaParam {
    Name(Parameter),
    Pattern(Pattern),
}

#[derive(Clone, Debug)]
pub struct Method {
    pub generics: Vec<TypeParameter>,
    pub key: AttributeKey,
    pub receiver: Option<Span>,
    pub params: Vec<Parameter>,
    pub result: Option<Annotation>,
    pub body: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct Interface {
    pub associated: Vec<String>,
    pub key: AttributeKey,
    pub generics: Vec<TypeParameter>,
    pub parents: Vec<(AttributeKey, Vec<Annotation>)>,
    pub fields: Vec<(AttributeKey, Annotation)>,
    pub methods: Vec<Method>,
}

#[derive(Clone, Debug, Default)]
pub struct Record {
    pub constructor: Option<AttributeKey>,
    pub arguments: Vec<Annotation>,
    pub fields: Fields,
    pub methods: Vec<Method>,
}

#[derive(Clone, Debug)]
pub struct EnumDecl {
    pub id: String,
    pub name: String,
    pub variants: BTreeMap<String, BTreeMap<String, Annotation>>,
}

#[derive(Clone, Debug)]
pub struct PublicPath {
    pub segments: Vec<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ImplBlock {
    pub associated: BTreeMap<String, Annotation>,
    pub target: AttributeKey,
    pub contract: Option<AttributeKey>,
    pub arguments: Vec<Annotation>,
    pub generics: Vec<TypeParameter>,
    pub methods: Vec<Method>,
}
impl ImplBlock {
    pub fn contract_annotation(&self) -> Option<Annotation> {
        self.contract.as_ref().map(|key| Annotation {
            span: key.span.clone(),
            form: if !self.associated.is_empty() {
                let mut args = self.arguments.clone();
                args.extend(self.associated.values().cloned());
                TypeForm::Apply(key.clone(), args)
            } else if self.arguments.is_empty() {
                TypeForm::Name(key.name.clone())
            } else {
                TypeForm::Apply(key.clone(), self.arguments.clone())
            },
        })
    }
}

#[derive(Debug)]
pub struct FileModule {
    pub public: bool,
    pub recursive: bool,
    pub span: Span,
}

#[derive(Debug)]
pub struct File {
    pub config_modules: BTreeMap<String, Expr>,
    pub implementations: Vec<ImplBlock>,
    pub modules: BTreeMap<String, FileModule>,
    pub public: std::collections::BTreeSet<String>,
    pub public_paths: BTreeMap<String, PublicPath>,
    pub imports: Vec<TypeImport>,
    pub type_only: bool,
    pub interfaces: BTreeMap<String, Interface>,
    pub member_names: BTreeMap<(String, String), Span>,
    pub type_names: BTreeMap<String, Span>,
    pub declaration_ends: Vec<usize>,
    pub aliases: BTreeMap<String, Annotation>,
    pub body: Expr,
}
#[derive(Debug)]
pub struct TypeImport {
    pub names: Vec<AttributeKey>,
    pub path: Vec<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub span: Span,
    pub form: Form,
}
#[derive(Clone, Debug)]
pub struct AttributeKey {
    pub name: String,
    pub span: Span,
}

pub type Fields = Vec<(Vec<AttributeKey>, Expr)>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodAccess {
    Bound,
    Unbound,
}

#[derive(Clone, Debug)]
pub enum StringPart {
    Text(String),
    Expression(Expr),
}

#[derive(Clone, Debug)]
pub struct MatchArm {
    pub variant: Option<(AttributeKey, AttributeKey)>,
    pub fields: Vec<AttributeKey>,
    pub open: bool,
    pub span: Span,
    pub body: Expr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Append,
    Equal,
    NotEqual,
}

impl BinaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Append => "++",
            Self::Equal => "==",
            Self::NotEqual => "!=",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Form {
    Module(Box<ConfigModule>),
    ModuleRef(Vec<String>),
    Native(Type, String),
    Qualified(AttributeKey, AttributeKey, AttributeKey, Box<Expr>),
    Generic(Vec<TypeParameter>, Box<Expr>),
    Specialize(Box<Expr>, Vec<Annotation>),
    Unit,
    Int(i64),
    Float(f64),
    Bool(bool),
    String(String),
    Template {
        indented: bool,
        parts: Vec<StringPart>,
    },
    Path(String),
    Var(String),
    List(Vec<Expr>),
    Record(Record),
    Variant(AttributeKey, AttributeKey, Fields),
    Match(Box<Expr>, Vec<MatchArm>),
    Method(Box<Expr>, AttributeKey, MethodAccess),
    Let(Vec<(AttributeKey, Expr)>, Box<Expr>),
    Lambda(LambdaParam, Box<Expr>),
    Lookup(String),
    ImportLookup(Box<Expr>),
    Call(Box<Expr>, Box<Expr>),
    Select(Box<Expr>, AttributeKey),
    ComputedSelect(Box<Expr>, Box<Expr>),
    KeyedField(Box<Expr>, Box<Expr>),
    Cast(Box<Expr>, Annotation),
    Import(String),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug)]
pub struct RowParam {
    pub key: AttributeKey,
    pub ty: Annotation,
    pub requires: Vec<Parameter>,
    pub source: Expr,
    pub entrypoint: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct RowFamily {
    pub header_end: usize,
    pub name: AttributeKey,
    pub parent: Option<AttributeKey>,
    pub requires: Vec<Parameter>,
    pub condition: Option<Expr>,
    pub destination: Vec<AttributeKey>,
    pub key: Expr,
    pub entrypoint: Option<Expr>,
    pub evaluator: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct Family {
    pub name: AttributeKey,
    pub parent: Option<AttributeKey>,
    pub parameter: AttributeKey,
    pub index_binding: AttributeKey,
    pub value_use: Span,
    pub index_use: Span,
    pub ty: Annotation,
    pub source: Expr,
    pub destination: Vec<AttributeKey>,
    pub entrypoint: Option<Expr>,
    pub evaluator: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct ConfigModule {
    pub span: Span,
    pub params: Vec<Parameter>,
    pub rows: Vec<RowParam>,
    pub routes: Vec<RowFamily>,
    pub families: Vec<Family>,
    pub contributions: Vec<(AttributeKey, Expr)>,
    pub pattern: Pattern,
    pub contract: Option<Annotation>,
    pub imports: Vec<Expr>,
    pub namespace_imports: Vec<(Vec<String>, Span)>,
    pub freeform: Option<Expr>,
    pub options: Option<Expr>,
    pub config: Expr,
}

impl ConfigModule {
    pub fn scoped_expressions(&self) -> impl Iterator<Item = (&Expr, Vec<&AttributeKey>)> {
        let families = self.families.iter().flat_map(|f| {
            let mut inherited = Vec::new();
            let mut parent = f.parent.as_ref();
            while let Some(outer) =
                parent.and_then(|key| self.families.iter().find(|p| p.name.name == key.name))
            {
                if inherited.len() == self.families.len() {
                    break;
                }
                inherited.push(&outer.parameter);
                parent = outer.parent.as_ref();
            }
            let source = (&f.source, inherited.clone());
            let evaluator = f.evaluator.as_ref().map(|expr| (expr, inherited.clone()));
            let entrypoint = f.entrypoint.as_ref().map(|expr| {
                inherited.push(&f.parameter);
                (expr, inherited)
            });
            std::iter::once(source).chain(evaluator).chain(entrypoint)
        });
        self.imports
            .iter()
            .chain(self.contributions.iter().map(|(_, body)| body))
            .chain(self.freeform.iter())
            .chain(self.options.iter())
            .chain(std::iter::once(&self.config))
            .chain(
                self.pattern
                    .fields
                    .iter()
                    .filter_map(|(_, default)| default.as_ref()),
            )
            .map(|expr| (expr, Vec::new()))
            .chain(families)
            .chain(self.rows.iter().flat_map(move |r| {
                std::iter::once((&r.source, false))
                    .chain(r.entrypoint.iter().map(|e| (e, true)))
                    .map(move |(e, own)| {
                        let mut scope = self.row_scope(&r.requires);
                        if own {
                            scope.push(&r.key);
                        }
                        (e, scope)
                    })
            }))
            .chain(self.routes.iter().flat_map(move |r| {
                r.condition
                    .iter()
                    .chain([&r.key])
                    .chain(&r.entrypoint)
                    .chain(&r.evaluator)
                    .map(move |e| {
                        let scope = self
                            .route_chain(r)
                            .unwrap_or_default()
                            .into_iter()
                            .flat_map(|f| self.row_scope(&f.requires))
                            .collect();
                        (e, scope)
                    })
            }))
    }

    pub fn route_chain<'a>(&'a self, route: &'a RowFamily) -> Result<Vec<&'a RowFamily>> {
        let mut chain = vec![route];
        while let Some(parent) = chain.last().and_then(|r| r.parent.as_ref()) {
            // An included module can declare the rest of this chain.
            // The composition checks missing parents and cross-module cycles.
            let Some(next) = self.routes.iter().find(|r| r.name.name == parent.name) else {
                break;
            };
            if chain.iter().any(|r| r.name.name == next.name.name) {
                return Err(Error::at(parent.span.clone(), "cyclic family nesting"));
            }
            chain.push(next);
        }
        chain.reverse();
        Ok(chain)
    }

    fn row_scope(&self, requires: &[Parameter]) -> Vec<&AttributeKey> {
        let mut result = Vec::new();
        let mut pending: Vec<_> = requires.iter().map(|p| p.key.name.as_str()).collect();
        while let Some(name) = pending.pop() {
            if let Some(row) = self.rows.iter().find(|r| r.key.name == name)
                && !result.iter().any(|k: &&AttributeKey| k.name == name)
            {
                result.push(&row.key);
                pending.extend(row.requires.iter().map(|p| p.key.name.as_str()));
            }
        }
        result
    }
}
