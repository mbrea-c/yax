use crate::parser::{self, Kind, NameRole, Token};
use crate::syntax::{Expr, Form, LambdaParam, Method, MethodAccess, StringPart, TypeForm};
use std::collections::BTreeMap;

pub const LEGEND: &[&str] = &[
    "keyword",
    "type",
    "parameter",
    "variable",
    "function",
    "property",
    "string",
    "number",
    "comment",
    "operator",
    "enumMember",
    "namespace",
    "method",
    "selfKeyword",
];

type Roles = BTreeMap<usize, NameRole>;

// Name resolution only needs the local syntax tree. Imports and type errors don't
// prevent an editor from highlighting the current buffer.
fn resolve<'a>(expr: &'a Expr, env: &BTreeMap<&'a str, NameRole>, roles: &mut Roles, callee: bool) {
    match &expr.form {
        Form::Module(m) => {
            let mut local = env.clone();
            for p in m
                .params
                .iter()
                .chain(m.pattern.fields.iter().map(|(p, _)| p))
            {
                local.insert(&p.key.name, NameRole::Parameter);
            }
            if let Some(a) = &m.pattern.alias {
                local.insert(&a.name, NameRole::Parameter);
            }
            for (e, params) in m.scoped_expressions() {
                let mut scope = local.clone();
                scope.extend(
                    params
                        .into_iter()
                        .map(|p| (p.name.as_str(), NameRole::Parameter)),
                );
                resolve(e, &scope, roles, false);
            }
        }
        Form::ModuleRef(_) | Form::Native(..) => {}
        Form::Var(name) => {
            if let Some((_, role)) = roles.range_mut(expr.span.clone()).next() {
                *role = if env.get(name.as_str()) == Some(&NameRole::Receiver) {
                    NameRole::Receiver
                } else if callee {
                    NameRole::Function
                } else {
                    env.get(name.as_str())
                        .copied()
                        .unwrap_or(if name == "null" {
                            NameRole::Keyword
                        } else {
                            NameRole::Variable
                        })
                };
            }
        }
        Form::Let(bindings, body) => {
            let mut local = env.clone();
            for (name, value) in bindings {
                let role = if matches!(value.form, Form::Lambda(..) | Form::Generic(..)) {
                    NameRole::Function
                } else {
                    NameRole::Variable
                };
                local.insert(&name.name, role);
            }
            for (_, value) in bindings {
                resolve(value, &local, roles, false);
            }
            resolve(body, &local, roles, false);
        }
        Form::Lambda(param, body) => {
            let mut local = env.clone();
            match param {
                LambdaParam::Name(p) => {
                    local.insert(&p.key.name, NameRole::Parameter);
                }
                LambdaParam::Pattern(p) => {
                    if let Some(alias) = &p.alias {
                        local.insert(&alias.name, NameRole::Parameter);
                    }
                    for (param, _) in &p.fields {
                        local.insert(&param.key.name, NameRole::Parameter);
                    }
                    for (_, default) in &p.fields {
                        if let Some(value) = default {
                            resolve(value, &local, roles, false);
                        }
                    }
                }
            }
            resolve(body, &local, roles, false);
        }
        Form::Call(f, arg) => {
            resolve(f, env, roles, true);
            if let Form::Method(base, key, MethodAccess::Unbound) = &f.form
                && let Form::Var(name) = &base.form
                && env.get(name.as_str()) == Some(&NameRole::Type)
            {
                roles.insert(base.span.start, NameRole::Type);
                roles.insert(key.span.start, NameRole::Method);
            }
            resolve(arg, env, roles, false);
        }
        Form::Select(base, key) => {
            resolve(base, env, roles, false);
            if callee {
                roles.insert(key.span.start, NameRole::Function);
            }
        }
        Form::Template { parts, .. } => {
            for part in parts {
                if let StringPart::Expression(e) = part {
                    resolve(e, env, roles, false);
                }
            }
        }
        Form::List(items) => {
            for item in items {
                resolve(item, env, roles, false);
            }
        }
        Form::Method(base, key, access) => {
            resolve(base, env, roles, false);
            if *access == MethodAccess::Unbound
                && matches!(&base.form, Form::Var(name) if env.get(name.as_str()) == Some(&NameRole::Type))
            {
                roles.insert(key.span.start, NameRole::Variant);
            }
        }
        Form::Variant(_, _, fields) => {
            for (_, value) in fields {
                resolve(value, env, roles, false);
            }
        }
        Form::Match(target, arms) => {
            resolve(target, env, roles, false);
            for arm in arms {
                let mut local = env.clone();
                for field in &arm.fields {
                    local.insert(&field.name, NameRole::Parameter);
                }
                resolve(&arm.body, &local, roles, false);
            }
        }
        Form::Record(record) => {
            for method in &record.methods {
                resolve_method(method, env, roles);
            }
            for (_, value) in &record.fields {
                resolve(value, env, roles, false);
            }
        }
        Form::If(c, a, b) => {
            for value in [c, a, b] {
                resolve(value, env, roles, false);
            }
        }
        Form::Binary(_, a, b) | Form::KeyedField(a, b) | Form::ComputedSelect(a, b) => {
            resolve(a, env, roles, false);
            resolve(b, env, roles, false);
        }
        Form::Qualified(_, _, _, value)
        | Form::Generic(_, value)
        | Form::Specialize(value, _)
        | Form::ImportLookup(value)
        | Form::Cast(value, _) => resolve(value, env, roles, false),
        Form::Unit
        | Form::Int(_)
        | Form::Float(_)
        | Form::String(_)
        | Form::Bool(_)
        | Form::Path(_)
        | Form::Lookup(_)
        | Form::Import(_) => {}
    }
}

fn resolve_method<'a>(method: &'a Method, env: &BTreeMap<&'a str, NameRole>, roles: &mut Roles) {
    if let Some(body) = &method.body {
        let mut local = env.clone();
        local.insert("self", NameRole::Receiver);
        for param in &method.params {
            local.insert(&param.key.name, NameRole::Parameter);
        }
        resolve(body, &local, roles, false);
    }
}

fn category(t: &Token, role: Option<&NameRole>, prev: &str) -> Option<&'static str> {
    if let Some(role) = role {
        return Some(match role {
            NameRole::Receiver => "selfKeyword",
            NameRole::Method => "method",
            NameRole::Namespace => "namespace",
            NameRole::Parameter => "parameter",
            NameRole::Property => "property",
            NameRole::Variable => "variable",
            NameRole::Function => "function",
            NameRole::PatternDelimiter
            | NameRole::FamilyEnd
            | NameRole::StatementEnd
            | NameRole::ModuleItemStart
            | NameRole::IndexStart
            | NameRole::OptionalDelimiter
            | NameRole::CompactFieldGroup
            | NameRole::FieldSeparator
            | NameRole::AdjacentSettingSeparator
            | NameRole::FieldGroup => return None,
            NameRole::MethodOperator => "operator",
            NameRole::FamilyKeyword | NameRole::Keyword => "keyword",
            NameRole::Type => "type",
            NameRole::Variant => "enumMember",
        });
    }
    Some(match t.kind {
        Kind::Word | Kind::String if prev == "." => "property",
        Kind::Word if parser::KEYWORDS.contains(&t.text) => "keyword",
        Kind::Word
            if parser::BUILTIN_TYPES.contains(&t.text) || matches!(prev, ":" | "type" | "as") =>
        {
            "type"
        }
        Kind::Word => "variable",
        Kind::String
        | Kind::StringStart
        | Kind::StringEnd
        | Kind::StringContent
        | Kind::Path
        | Kind::Lookup => "string",
        Kind::HoleStart | Kind::HoleEnd | Kind::KeyEnd => "operator",
        Kind::Number => "number",
        Kind::Comment => "comment",
        Kind::Symbol
            if matches!(
                t.text,
                "${" | "="
                    | "=>"
                    | "->"
                    | "+"
                    | "++"
                    | "=="
                    | "!="
                    | "&"
                    | "|"
                    | "::"
                    | "@"
                    | "?"
                    | "..."
                    | ".."
            ) =>
        {
            "operator"
        }
        _ => return None,
    })
}

pub fn full(source: &str, augments_syntax: bool, self_keyword: bool) -> Vec<usize> {
    let tokens: Vec<_> = parser::scan(source)
        .map(|item| {
            item.unwrap_or_else(|err| {
                let text = &source[err.span.clone()];
                let kind = if text.starts_with('"') {
                    Kind::String
                } else if text.starts_with("./") || text.starts_with("../") {
                    Kind::Path
                } else {
                    Kind::Symbol
                };
                Token {
                    kind,
                    text,
                    span: err.span,
                }
            })
        })
        .collect();
    let tokens = parser::generic_heads(tokens);
    let mut roles = Roles::new();
    let file = parser::parse_tokens(tokens.clone(), &mut |start, role| {
        roles.insert(start, role);
    });
    if let Ok(file) = file {
        let mut env = BTreeMap::new();
        // An imported type may be an enum. A value binding shadows its editor
        // role here, while the checker reports any ambiguous constructor use.
        env.extend(file.imports.iter().flat_map(|import| {
            import
                .names
                .iter()
                .map(|name| (name.name.as_str(), NameRole::Type))
        }));
        loop {
            let before = env.len();
            for (name, ty) in &file.aliases {
                if matches!(ty.form, TypeForm::Enum(_))
                    || ty
                        .named_alias()
                        .is_some_and(|alias| env.contains_key(alias))
                {
                    env.insert(name.as_str(), NameRole::Type);
                }
            }
            if env.len() == before {
                break;
            }
        }
        env.extend(
            file.interfaces
                .keys()
                .map(|name| (name.as_str(), NameRole::Type)),
        );
        env.extend(
            file.config_modules
                .keys()
                .map(|name| (name.as_str(), NameRole::Type)),
        );
        for block in &file.implementations {
            for method in &block.methods {
                resolve_method(method, &env, &mut roles);
            }
        }
        for interface in file.interfaces.values() {
            for method in &interface.methods {
                resolve_method(method, &env, &mut roles);
            }
        }
        for value in file.config_modules.values() {
            resolve(value, &env, &mut roles, false);
        }
        resolve(&file.body, &env, &mut roles, false);
    }

    let mut data = Vec::new();
    let (mut prev_line, mut prev_start) = (0, 0);
    let mut prev = "";
    let (mut line, mut column, mut end) = (0, 0, 0);
    for t in &tokens {
        let ty = category(t, roles.get(&t.span.start), prev)
            .filter(|name| {
                !(augments_syntax
                    && *name == "string"
                    && matches!(t.kind, Kind::String | Kind::StringContent))
            })
            .map(|name| {
                if name == "selfKeyword" && !self_keyword {
                    "keyword"
                } else {
                    name
                }
            })
            .and_then(|name| LEGEND.iter().position(|&s| s == name));
        // Report each line separately in UTF-16, including multiline literals.
        for (segment, kind) in [(&source[end..t.span.start], None), (t.text, ty)] {
            for raw in segment.split_inclusive('\n') {
                let length = raw.trim_end_matches(['\r', '\n']).encode_utf16().count();
                if let Some(ty) = kind
                    && length > 0
                {
                    let delta = if line == prev_line {
                        column - prev_start
                    } else {
                        column
                    };
                    data.extend([line - prev_line, delta, length, ty, 0]);
                    (prev_line, prev_start) = (line, column);
                }
                if raw.ends_with('\n') {
                    line += 1;
                    column = 0;
                } else {
                    column += length;
                }
            }
        }
        end = t.span.end;
        if t.kind != Kind::Comment {
            prev = t.text;
        }
    }
    data
}
