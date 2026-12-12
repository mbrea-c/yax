use super::*;

// The part of a value that can determine a module graph. Ordinary settings and
// conditions stay lazy. An unknown leaf matters only if selection reaches it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Selection {
    #[default]
    Unknown,
    Literal(String),
    Target(Node),
    Import(PathBuf),
    Variable(String),
    Field(Box<Self>, String),
    Record(BTreeMap<String, Self>),
    List(Vec<Self>),
    Choices(Vec<Self>),
}

impl Selection {
    pub(crate) fn choices(values: impl IntoIterator<Item = Self>) -> Self {
        let mut choices = Vec::new();
        for value in values {
            match value {
                Self::Choices(more) => choices.extend(more),
                value => choices.push(value),
            }
        }
        choices.dedup();
        if choices.len() == 1 {
            choices.pop().unwrap()
        } else {
            Self::Choices(choices)
        }
    }

    pub(crate) fn at(path: &[String], value: Self) -> Self {
        path.iter()
            .rev()
            .fold(value, |v, k| Self::Record(BTreeMap::from([(k.clone(), v)])))
    }

    pub(super) fn field(self, key: &str) -> Self {
        match self {
            Self::Record(mut fields) => fields.remove(key).unwrap_or(Self::Choices(Vec::new())),
            Self::Choices(xs) => Self::choices(xs.into_iter().map(|x| x.field(key))),
            Self::Import(_) | Self::Variable(_) | Self::Field(..) => {
                Self::Field(Box::new(self), key.into())
            }
            _ => Self::Unknown,
        }
    }

    // Keep a literal row intact: its entrypoint and child inventory belong
    // together. Choices outside a list represent possible source lists.
    pub(crate) fn list_rows(self) -> Vec<Self> {
        match self {
            Self::List(xs) => xs,
            Self::Choices(xs) => xs.into_iter().flat_map(Self::list_rows).collect(),
            _ => vec![Self::Unknown],
        }
    }

    pub(crate) fn items(self) -> Self {
        match self {
            Self::List(items) => Self::choices(items),
            Self::Record(fields) => Self::choices(fields.into_values()),
            Self::Choices(xs) => Self::choices(xs.into_iter().map(Self::items)),
            _ => Self::Unknown,
        }
    }

    pub(super) fn in_scope(&self, env: &BTreeMap<String, Self>) -> Self {
        self.substitute(env, None)
    }

    pub(crate) fn bind(
        &self,
        env: &BTreeMap<String, Self>,
        imports: &BTreeMap<PathBuf, Self>,
    ) -> Self {
        self.substitute(env, Some(imports))
    }

    fn substitute(
        &self,
        env: &BTreeMap<String, Self>,
        imports: Option<&BTreeMap<PathBuf, Self>>,
    ) -> Self {
        match self {
            Self::Import(path) => imports.map_or_else(
                || self.clone(),
                |files| files.get(path).cloned().unwrap_or_default(),
            ),
            Self::Variable(name) => env.get(name).cloned().unwrap_or_default(),
            Self::Field(base, key) => base.substitute(env, imports).field(key),
            Self::Record(fields) => Self::Record(
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), v.substitute(env, imports)))
                    .collect(),
            ),
            Self::List(xs) => Self::List(xs.iter().map(|x| x.substitute(env, imports)).collect()),
            Self::Choices(xs) => Self::choices(xs.iter().map(|x| x.substitute(env, imports))),
            value => value.clone(),
        }
    }

    // Only a unique, statically known scalar may enter the schema evaluation.
    // In particular, an unknown branch cannot be dropped in favor of a literal.
    pub(crate) fn literal(&self, path: &[String]) -> Option<String> {
        let value = path.iter().fold(self.clone(), |v, key| v.field(key));
        match value {
            Self::Literal(nix) => Some(nix),
            _ => None,
        }
    }

    pub(crate) fn targets(&self, out: &mut BTreeSet<Node>) -> bool {
        match self {
            Self::Target(n) => {
                out.insert(n.clone());
                true
            }
            Self::Choices(xs) => xs.iter().all(|x| x.targets(out)),
            _ => false,
        }
    }
}

impl Checker<'_> {
    pub(in crate::check) fn selection(&mut self, expr: &Expr) -> Selection {
        self.selection_in(expr, &BTreeMap::new())
    }

    pub(super) fn selection_in(
        &mut self,
        expr: &Expr,
        env: &BTreeMap<String, Selection>,
    ) -> Selection {
        use Selection as S;
        let ty = self
            .module_types
            .get(&(expr.span.start, expr.span.end))
            .cloned();
        if let Some(node) = ty.as_ref().and_then(|ty| self.module_node(ty)) {
            return S::Target(node);
        }
        match &expr.form {
            Form::String(s) => S::Literal(quote(s)),
            Form::Bool(b) => S::Literal(b.to_string()),
            Form::Int(i) => S::Literal(format!("({i})")),
            Form::Float(f) => S::Literal(nix_float(*f)),
            Form::Import(p) if p.ends_with(".yax") => {
                source_path(self.path, p, self.context.root.as_deref(), &expr.span)
                    .map(S::Import)
                    .unwrap_or_default()
            }
            Form::Var(n) => env
                .get(n)
                .cloned()
                .unwrap_or_else(|| S::Variable(n.clone())),
            Form::Select(base, key) => self.selection_in(base, env).field(&key.name),
            Form::ComputedSelect(base, key) => match &key.form {
                Form::String(key) => self.selection_in(base, env).field(key),
                _ => S::Unknown,
            },
            Form::If(_, yes, no) => {
                S::choices([self.selection_in(yes, env), self.selection_in(no, env)])
            }
            Form::Match(_, arms) => S::choices(arms.iter().map(|arm| {
                let mut local = env.clone();
                local.extend(arm.fields.iter().map(|k| (k.name.clone(), S::Unknown)));
                self.selection_in(&arm.body, &local)
            })),
            Form::Let(bindings, body) => {
                let mut local = env.clone();
                let Ok(order) = binding_order(bindings) else {
                    return S::Unknown;
                };
                for i in order {
                    let (k, value) = &bindings[i];
                    let v = self.selection_in(value, &local);
                    local.insert(k.name.clone(), v);
                }
                self.selection_in(body, &local)
            }
            Form::List(xs) => S::List(xs.iter().map(|x| self.selection_in(x, env)).collect()),
            Form::Binary(BinaryOp::Append, left, right) => {
                S::choices([self.selection_in(left, env), self.selection_in(right, env)])
            }
            Form::Cast(value, _) => self.selection_in(value, env),
            Form::Record(r) => S::choices(r.fields.iter().map(|(path, value)| {
                path.iter()
                    .rev()
                    .fold(self.selection_in(value, env), |v, k| {
                        S::Record(BTreeMap::from([(k.name.clone(), v)]))
                    })
            })),
            _ => S::Unknown,
        }
    }
}
