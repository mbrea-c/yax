use crate::syntax::*;
use std::collections::BTreeMap;

#[derive(Clone)]
pub(super) struct Binding<'a> {
    pub name: &'a str,
    pub site: Span,
    pub scope: Span,
    pub value: Option<&'a Expr>,
    pub kind: u8,
    pub is_type: bool,
}

pub(super) const METHOD: u8 = 2;
pub(super) const FUNCTION: u8 = 3;
pub(super) const FIELD: u8 = 5;
pub(super) const VARIABLE: u8 = 6;
pub(super) const INTERFACE: u8 = 8;
pub(super) const KEYWORD: u8 = 14;
pub(super) const VARIANT: u8 = 20;
pub(super) const TYPE_PARAMETER: u8 = 25;

pub(super) struct Index<'a> {
    pub file: &'a File,
    pub nodes: Vec<&'a Expr>,
    pub bindings: Vec<Binding<'a>>,
}

impl<'a> Index<'a> {
    pub fn new(file: &'a File, len: usize) -> Self {
        let mut index = Self {
            file,
            nodes: Vec::new(),
            bindings: Vec::new(),
        };
        let global = 0..len + 1;
        for (name, site) in &file.type_names {
            if let Some(value) = file.config_modules.get(name) {
                index.bind(name, site, &global, Some(value), VARIABLE, false);
            }
            index.bind(name, site, &global, None, INTERFACE, true);
        }
        for import in &file.imports {
            for key in &import.names {
                index.bind(&key.name, &key.span, &global, None, INTERFACE, true);
            }
        }
        for iface in file.interfaces.values() {
            let end = file
                .declaration_ends
                .iter()
                .find(|end| **end > iface.key.span.start)
                .copied()
                .unwrap_or(len);
            index.type_params(&iface.generics, &(iface.key.span.start..end));
            for method in &iface.methods {
                index.method(method, None);
            }
        }
        for block in &file.implementations {
            if let Some(first) = block.generics.first() {
                let end = file
                    .declaration_ends
                    .iter()
                    .copied()
                    .find(|end| *end > first.span.start)
                    .unwrap_or(len);
                index.type_params(&block.generics, &(first.span.start..end));
            }
            for method in &block.methods {
                index.method(method, None);
            }
        }
        for value in file.config_modules.values() {
            index.visit(value);
        }
        index.visit(&file.body);
        index
    }

    fn bind(
        &mut self,
        name: &'a str,
        site: &Span,
        scope: &Span,
        value: Option<&'a Expr>,
        kind: u8,
        is_type: bool,
    ) {
        self.bindings.push(Binding {
            name,
            site: site.clone(),
            scope: scope.clone(),
            value,
            kind,
            is_type,
        });
    }

    pub fn binding(&self, name: &str, offset: usize, is_type: bool) -> Option<&Binding<'a>> {
        self.bindings
            .iter()
            .rev()
            .find(|b| b.name == name && b.is_type == is_type && b.scope.contains(&offset))
    }

    pub fn visible(&self, offset: usize, is_type: bool) -> BTreeMap<&'a str, &Binding<'a>> {
        self.bindings
            .iter()
            .filter(|b| b.is_type == is_type && b.scope.contains(&offset))
            .map(|b| (b.name, b))
            .collect()
    }

    fn type_params(&mut self, params: &'a [TypeParameter], scope: &Span) {
        for p in params {
            self.bind(&p.name, &p.span, scope, None, TYPE_PARAMETER, true);
        }
    }

    fn method(&mut self, m: &'a Method, record: Option<&'a Expr>) {
        let end = m
            .body
            .as_ref()
            .map(|e| e.span.end)
            .or_else(|| m.result.as_ref().map(|a| a.span.end))
            .unwrap_or(m.key.span.end);
        let scope = m.key.span.start..end;
        self.type_params(&m.generics, &scope);
        if let Some(body) = &m.body {
            if let Some(span) = &m.receiver {
                self.bind("self", span, &body.span, record, VARIABLE, false);
            }
            for p in &m.params {
                self.param(&p.key, &body.span);
            }
            self.visit(body);
        }
    }

    fn param(&mut self, key: &'a AttributeKey, scope: &Span) {
        self.bind(&key.name, &key.span, scope, None, VARIABLE, false);
    }

    fn visit(&mut self, e: &'a Expr) {
        use Form::*;
        self.nodes.push(e);
        match &e.form {
            Module(m) => {
                for p in m
                    .params
                    .iter()
                    .chain(m.pattern.fields.iter().map(|(p, _)| p))
                {
                    self.param(&p.key, &e.span);
                }
                if let Some(a) = &m.pattern.alias {
                    self.param(a, &e.span);
                }
                for (expr, params) in m.scoped_expressions() {
                    for param in params {
                        self.param(param, &expr.span);
                    }
                    self.visit(expr);
                }
            }
            Native(..) | ModuleRef(_) => {}
            Let(bindings, body) => {
                for (key, value) in bindings {
                    let kind = if matches!(value.form, Lambda(..) | Generic(..)) {
                        FUNCTION
                    } else {
                        VARIABLE
                    };
                    self.bind(&key.name, &key.span, &e.span, Some(value), kind, false);
                }
                for (_, value) in bindings {
                    self.visit(value);
                }
                self.visit(body);
            }
            Lambda(param, body) => {
                match param {
                    LambdaParam::Name(p) => self.param(&p.key, &body.span),
                    LambdaParam::Pattern(p) => {
                        if let Some(alias) = &p.alias {
                            self.param(alias, &e.span);
                        }
                        for (p, _) in &p.fields {
                            self.param(&p.key, &e.span);
                        }
                        for (_, default) in &p.fields {
                            if let Some(x) = default {
                                self.visit(x);
                            }
                        }
                    }
                }
                self.visit(body);
            }
            Generic(params, body) => {
                self.type_params(params, &e.span);
                self.visit(body);
            }
            Record(r) => {
                for (_, value) in &r.fields {
                    self.visit(value);
                }
                for m in &r.methods {
                    self.method(m, Some(e));
                }
            }
            Variant(_, _, fields) => {
                for (_, value) in fields {
                    self.visit(value);
                }
            }
            Match(value, arms) => {
                self.visit(value);
                for arm in arms {
                    for key in &arm.fields {
                        self.param(key, &arm.body.span);
                    }
                    self.visit(&arm.body);
                }
            }
            Template { parts, .. } => {
                for part in parts {
                    if let StringPart::Expression(x) = part {
                        self.visit(x);
                    }
                }
            }
            List(xs) => {
                for x in xs {
                    self.visit(x);
                }
            }
            If(test, a, b) => {
                self.visit(test);
                self.visit(a);
                self.visit(b);
            }
            Binary(_, a, b) | Call(a, b) | KeyedField(a, b) | ComputedSelect(a, b) => {
                self.visit(a);
                self.visit(b);
            }
            Method(x, ..)
            | Select(x, _)
            | Specialize(x, _)
            | Cast(x, _)
            | ImportLookup(x)
            | Qualified(_, _, _, x) => self.visit(x),
            Unit | Int(_) | Float(_) | Bool(_) | String(_) | Path(_) | Var(_) | Import(_)
            | Lookup(_) => {}
        }
    }

    pub fn member_at(
        &self,
        pos: usize,
    ) -> Option<(&'a Expr, &'a AttributeKey, Option<MethodAccess>)> {
        self.nodes.iter().rev().find_map(|e| match &e.form {
            Form::Select(base, key) if key.span.contains(&pos) => Some((base.as_ref(), key, None)),
            Form::Method(base, key, access) if key.span.contains(&pos) => {
                Some((base.as_ref(), key, Some(*access)))
            }
            _ => None,
        })
    }
}
