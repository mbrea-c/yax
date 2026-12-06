use super::*;
use crate::parser::{self, Kind};
use crate::syntax::{Fields, Form};

fn requested(params: &Value, kind: &str) -> bool {
    params["context"]["only"].as_array().is_none_or(|only| {
        only.iter().filter_map(Value::as_str).any(|parent| {
            kind == parent
                || kind
                    .strip_prefix(parent)
                    .is_some_and(|tail| tail.starts_with('.'))
        })
    })
}

impl Documents {
    pub(super) fn actions(&self, path: &Path, uri: &str, params: &Value) -> Vec<Value> {
        let Some(source) = self.text.get(path) else {
            return vec![];
        };
        let Some(start) = byte_offset(source, &params["range"]["start"]) else {
            return vec![];
        };
        let Some(end) = byte_offset(source, &params["range"]["end"]) else {
            return vec![];
        };
        let mut actions = Vec::new();
        let mut offer = |title: &str,
                         kind: &str,
                         site: Span,
                         affected: Span,
                         replacement: String| {
            if start > end || start > site.end || end < site.start || !requested(params, kind) {
                return;
            }
            if kind == "refactor.rewrite" {
                let mut revised = source.clone();
                revised.replace_range(affected.clone(), &replacement);
                if parser::parse(&revised).is_err() {
                    return;
                }
            }
            let edit = json!({"range":range(source,&affected),"newText":replacement});
            let changes = if self.versioned_edits {
                json!({"documentChanges":[{"textDocument":{"uri":uri,"version":self.versions[path].1},"edits":[edit]}]})
            } else {
                json!({"changes":{(uri):[edit]}})
            };
            actions.push(json!({"title":title,"kind":kind,"edit":changes}));
        };
        let file = match parser::parse(source) {
            Ok(file) => file,
            Err(error) => {
                if error.message == parser::ATTR_ASSIGNMENT
                    && source.get(error.span.clone()) == Some("=")
                {
                    offer(
                        "Use ':' for the attribute value",
                        "quickfix",
                        error.span.clone(),
                        error.span,
                        ":".into(),
                    );
                }
                return actions;
            }
        };
        if !requested(params, "refactor.rewrite") {
            return actions;
        }
        let index = index::Index::new(&file, source.len());
        for e in index.nodes {
            let fields: &Fields = match &e.form {
                Form::Record(r) => &r.fields,
                Form::Variant(_, _, fields) => fields,
                _ => continue,
            };
            for (field, (keys, value)) in fields.iter().enumerate() {
                let first = &keys[0];
                let last = keys.last().unwrap();
                let site = first.span.start..value.span.end;
                if start > site.end || end < site.start {
                    continue;
                }
                let key = &source[first.span.start..last.span.end];
                if keys.len() == 1
                    && matches!(&value.form, Form::Var(n) if n == &first.name)
                    && key == first.name
                {
                    if first.span == value.span {
                        offer(
                            "Expand record shorthand",
                            "refactor.rewrite",
                            site.clone(),
                            site.clone(),
                            format!("{key}: {key}"),
                        );
                    } else if !has_comment(&source[first.span.end..value.span.end]) {
                        offer(
                            "Use record shorthand",
                            "refactor.rewrite",
                            site.clone(),
                            site.clone(),
                            key.to_owned(),
                        );
                    }
                }
                // Enum payloads require simple fields.
                if !matches!(e.form, Form::Record(_)) {
                    continue;
                }
                if let Some((affected, replacement)) = expand_dotted(source, fields, field) {
                    offer(
                        "Expand dotted attribute",
                        "refactor.rewrite",
                        site.clone(),
                        affected,
                        replacement,
                    );
                }
                if let Form::Record(inner) = &value.form
                    && inner.constructor.is_none()
                    && inner.methods.is_empty()
                    && let [(nested, member)] = inner.fields.as_slice()
                    && !has_comment(&source[last.span.end..nested[0].span.start])
                    && !has_comment(&source[member.span.end..value.span.end])
                {
                    let nested_key = &source[nested[0].span.start..nested.last().unwrap().span.end];
                    let pair = if nested[0].span == member.span {
                        format!("{nested_key}: {nested_key}")
                    } else {
                        source[nested[0].span.start..member.span.end].to_owned()
                    };
                    offer(
                        "Flatten nested attribute",
                        "refactor.rewrite",
                        site.clone(),
                        site,
                        format!("{key}.{pair}"),
                    );
                }
            }
        }
        actions
    }
}

// Nest the entire prefix. Moving a sibling across an unrelated field is safe
// for record definitions, but keep comments and module statements in place.
fn expand_dotted(source: &str, fields: &Fields, field: usize) -> Option<(Span, String)> {
    let keys = &fields[field].0;
    if keys.len() < 2 {
        return None;
    }
    let depth = keys.len() - 1;
    let shared = |other: &[crate::syntax::AttributeKey]| {
        other.len() > depth
            && other
                .iter()
                .zip(keys)
                .take(depth)
                .all(|(a, b)| a.name == b.name)
    };
    let first = fields.iter().position(|(ks, _)| shared(ks))?;
    let last = fields.iter().rposition(|(ks, _)| shared(ks))?;
    let start = fields[first].0[0].span.start;
    let end = fields[last].1.span.end;
    let mut siblings = String::new();
    let mut rest = String::new();
    // Add one indentation level to field starts. Values can contain multiline
    // string literals, so preserve their original bytes.
    let line_prefix = source[..start].rsplit('\n').next()?;
    let indent =
        (line_prefix.trim().is_empty() && first != last && source[start..end].contains('\n'))
            .then_some(line_prefix);
    let newline = if source[start..end].contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut previous_end = start;
    let interleaved = fields[first..=last].iter().any(|(ks, _)| !shared(ks));
    for (ks, v) in &fields[first..=last] {
        let gap = &source[previous_end..ks[0].span.start];
        if !parser::scan(gap).all(|t| {
            t.is_ok_and(|t| {
                matches!(t.text, "," | ";")
                    || t.kind == Kind::Eof
                    || !interleaved && t.kind == Kind::Comment
            })
        }) {
            return None;
        }
        if shared(ks) {
            if has_comment(&source[ks[0].span.start..ks[depth].span.start]) {
                return None;
            }
            if let Some(indent) = indent {
                if previous_end == start {
                    siblings.push_str(newline);
                    siblings.push_str(indent);
                    siblings.push_str("  ");
                }
                siblings.push_str(&gap.replace('\n', "\n  "));
            } else {
                siblings.push_str(gap);
            }
            siblings.push_str(&source[ks[depth].span.start..v.span.end]);
        } else {
            rest.push_str(gap);
            rest.push_str(&source[ks[0].span.start..v.span.end]);
        }
        previous_end = v.span.end;
    }
    let prefix = &source[start..fields[first].0[depth - 1].span.end];
    let replacement = if let Some(indent) = indent {
        format!("{prefix}: {{{siblings}{newline}{indent}}}{rest}")
    } else {
        format!("{prefix}: {{ {siblings} }}{rest}")
    };
    Some((start..end, replacement))
}

fn has_comment(text: &str) -> bool {
    parser::scan(text).any(|t| t.is_err() || t.is_ok_and(|t| t.kind == Kind::Comment))
}
