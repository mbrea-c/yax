use crate::parser::{Kind, NameRole, Token, file_tokens, lex, whole_strings};
use crate::syntax::Result;
use std::collections::BTreeSet;
use unicode_width::UnicodeWidthStr;

pub fn format(source: &str, max_width: usize, path: Option<&std::path::Path>) -> Result<String> {
    let mut tokens = lex(source)?;
    let mut optional_delimiters = BTreeSet::new();
    let mut compact_fields = BTreeSet::new();
    let mut family_tokens = BTreeSet::new();
    let mut statement_ends = BTreeSet::new();
    let mut module_item_starts = BTreeSet::new();
    let mut indices = BTreeSet::new();
    let mut patterns = BTreeSet::new();
    let mut fields = BTreeSet::new();
    let mut field_separators = BTreeSet::new();
    let mut adjacent_settings = BTreeSet::new();
    let mut selectors = BTreeSet::new();
    let mut names = BTreeSet::new();
    let toolchain = path
        .and_then(std::path::Path::parent)
        .is_some_and(crate::stdlib::owns_directory);
    let file = file_tokens(
        tokens.clone(),
        &mut |offset, role| {
            if role == NameRole::StatementEnd {
                statement_ends.insert(offset);
            }
            if role == NameRole::ModuleItemStart {
                module_item_starts.insert(offset);
            }
            if role == NameRole::IndexStart {
                indices.insert(offset);
            }
            if matches!(role, NameRole::FamilyKeyword | NameRole::FamilyEnd) {
                family_tokens.insert(offset);
            }
            if role == NameRole::OptionalDelimiter {
                optional_delimiters.insert(offset);
            } else if role == NameRole::CompactFieldGroup {
                compact_fields.insert(offset);
                fields.insert(offset);
            } else if role == NameRole::FieldGroup {
                fields.insert(offset);
            } else if role == NameRole::AdjacentSettingSeparator {
                adjacent_settings.insert(offset);
            } else if role == NameRole::FieldSeparator {
                field_separators.insert(offset);
            } else if role == NameRole::PatternDelimiter {
                patterns.insert(offset);
            } else if role == NameRole::MethodOperator {
                selectors.insert(offset);
            } else if matches!(
                role,
                NameRole::Property | NameRole::Function | NameRole::Method
            ) {
                names.insert(offset);
            }
        },
        toolchain,
    )?;
    tokens = whole_strings(source, tokens);
    let mut normalized = Vec::with_capacity(tokens.len());
    let mut item_ends: BTreeSet<_> = file.declaration_ends.into_iter().collect();
    let mut next_starts_item = false;
    let mut next = "";
    for mut token in tokens.into_iter().rev() {
        let offset = token.span.start;
        if optional_delimiters.contains(&offset)
            || (field_separators.contains(&offset) && next == "}")
        {
            continue;
        }
        if field_separators.contains(&offset) {
            token.text = ",";
        }
        if token.kind != Kind::Comment {
            // Mark the last printed token of the previous member so an inline
            // comment stays with it and a leading comment follows the blank line.
            if next_starts_item && !adjacent_settings.contains(&offset) {
                item_ends.insert(token.span.end);
            }
            next_starts_item = module_item_starts.contains(&offset);
            next = token.text;
        }
        normalized.push(token);
    }
    normalized.reverse();
    let tokens = normalized;
    let mut previous: Option<&Token> = None;
    let mut literal_newlines = BTreeSet::new();
    let mut out = String::new();
    let mut indent = 0usize;
    let mut newline = false;
    let mut between_items = false;
    let mut end = 0;
    let sizes = group_widths(&tokens, &patterns, &compact_fields, &selectors, &names);
    let mut groups = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        if t.kind == Kind::Eof {
            break;
        }
        let s = t.text;
        let inline_comment = t.kind == Kind::Comment
            && !out.is_empty()
            && !source[end..t.span.start].contains('\n')
            && out.rsplit('\n').next().unwrap_or("").width() + 1 + s.trim_end().width()
                <= max_width;
        if between_items && !inline_comment {
            out.push('\n');
            between_items = false;
        }
        if t.kind == Kind::Comment {
            if inline_comment {
                out.push(' ')
            } else {
                start_line(&mut out, indent)
            }
            literal_newlines.extend(s.trim_end().match_indices('\n').map(|(i, _)| out.len() + i));
            out.push_str(s.trim_end());
            newline = true;
            end = t.span.end;
            continue;
        }
        let next = tokens[i + 1..]
            .iter()
            .find(|t| t.kind != Kind::Comment)
            .map(|t| t.text)
            .unwrap_or("");
        let prev = previous.map_or("", |p| p.text);
        let is_keyword = !names.contains(&t.span.start)
            && !previous.is_some_and(|p| selectors.contains(&p.span.start))
            && prev != "."
            && !matches!(next, "=" | "." | ":");
        let closes_group = matches!(s, "}" | ")" | "]" | ">")
            && groups.last().is_some_and(|&(vertical, _, _)| vertical);
        let family_token = family_tokens.contains(&t.span.start);
        if family_token
            && matches!(
                s,
                "params" | "for" | "requires" | "from" | "when" | "at" | "entrypoint" | "using"
            )
        {
            newline = true;
        }
        let closes = closes_group || (s == "in" && is_keyword && !family_token);
        if closes {
            indent = indent.saturating_sub(1)
        }
        let empty_braces = prev == "{"
            && s == "}"
            && i.checked_sub(1)
                .is_some_and(|j| tokens[j].kind != Kind::Comment);
        if !empty_braces && (newline || closes) {
            start_line(&mut out, indent)
        } else if !out.is_empty()
            && !empty_braces
            && !indices.contains(&t.span.start)
            && previous.is_some_and(|p| space_between(p, t, &selectors))
        {
            out.push(' ')
        }
        let vertical = sizes[i].is_some_and(|flat| {
            let column = out.rsplit('\n').next().unwrap_or("").width();
            flat.saturating_add(column) > max_width
        });
        if t.kind == Kind::String {
            literal_newlines.extend(s.match_indices('\n').map(|(i, _)| out.len() + i));
        }
        out.push_str(s);
        newline = false;
        match s {
            "(" | "[" | "<" | "{" | "${" => {
                groups.push((
                    vertical,
                    fields.contains(&t.span.start),
                    indices.contains(&t.span.start),
                ));
                if vertical {
                    indent += 1;
                    newline = true;
                }
            }
            "}" | ")" | "]" | ">" => {
                groups.pop();
            }
            "let" if is_keyword => {
                indent += 1;
                newline = true
            }
            "family" | "param" if family_token => indent += 1,
            ";" => {
                if family_token {
                    indent -= 1;
                }
                newline = true;
            }
            "," if groups.last().is_some_and(|&(vertical, _, _)| vertical) => newline = true,
            _ => {}
        }
        // The next closing bracket belongs to the current list, even when
        // this token just closed a nested group. Emit the comma before comments.
        if statement_ends.contains(&t.span.start) {
            newline = true;
        } else if (next == "]"
            && s != "["
            && groups
                .last()
                .is_some_and(|&(vertical, _, index)| vertical && !index))
            || (next == "}"
                && !matches!(s, "{" | ";")
                && groups.last() == Some(&(true, true, false)))
        {
            out.push(',');
        }
        if item_ends.contains(&t.span.end) {
            newline = true;
            between_items = true;
        }
        previous = Some(t);
        end = t.span.end;
    }
    out.push('\n');
    wrap(&out, max_width, &literal_newlines)
}

// Measure groups from the inside out. A forced break in a record or a comment
// also rules out printing any enclosing group on one line.
fn group_widths(
    tokens: &[Token<'_>],
    patterns: &BTreeSet<usize>,
    compact_fields: &BTreeSet<usize>,
    selectors: &BTreeSet<usize>,
    names: &BTreeSet<usize>,
) -> Vec<Option<usize>> {
    let mut sizes = vec![None; tokens.len()];
    let mut stack = Vec::new();
    let mut width = 0usize;
    let mut hard_breaks = 0usize;
    let mut prev = "";
    for (i, t) in tokens.iter().enumerate() {
        width += usize::from(i > 0 && space_between(&tokens[i - 1], t, selectors));
        let start = width;
        width += t.text.width();
        match t.text {
            "(" | "[" | "{" | "<" | "${" => stack.push((i, start, hard_breaks, false)),
            "," => {
                if let Some((_, _, _, comma)) = stack.last_mut() {
                    *comma = true;
                }
            }
            ")" | "]" | "}" | ">" => {
                if let Some((open, start, breaks, comma)) = stack.pop()
                    && ((t.text == "]" && prev != "[")
                        || (comma && matches!(t.text, ")" | ">"))
                        || t.text == "}")
                {
                    sizes[open] = Some(if breaks == hard_breaks {
                        // A separator stays with the group. Before a closing list
                        // bracket, the printed suffix is either that bracket or a comma.
                        let suffix = tokens
                            .get(i + 1)
                            .is_some_and(|t| matches!(t.text, ";" | "," | "]"));
                        width - start + usize::from(suffix)
                    } else {
                        usize::MAX
                    });
                }
            }
            _ => {}
        }
        if t.kind == Kind::Comment
            || t.text.contains('\n')
            || t.text == ";"
            || (t.text == "let" && !names.contains(&t.span.start))
            || (prev == "{"
                && t.text != "}"
                && !patterns.contains(&tokens[i - 1].span.start)
                && !compact_fields.contains(&tokens[i - 1].span.start))
        {
            hard_breaks += 1;
        }
        prev = t.text;
    }
    sizes
}

// The first pass fixes syntax, comment placement, and hard breaks (records and
// let bindings). Reflow each resulting line at token boundaries. Continuation
// indentation carries into any block opened on the last segment of a line.
fn wrap(source: &str, max_width: usize, literal_newlines: &BTreeSet<usize>) -> Result<String> {
    let mut out = String::new();
    let mut levels = vec![0usize];
    let mut start = 0;
    for (end, _) in source
        .match_indices('\n')
        .filter(|(i, _)| !literal_newlines.contains(i))
    {
        let line = &source[start..end];
        start = end + 1;
        let code = line.trim_start_matches(' ');
        if code.is_empty() {
            out.push('\n');
            continue;
        }
        let level = (line.len() - code.len()) / 2;
        let closing = code.starts_with('}') || code == "in" || code.starts_with("in ");
        let base = if closing && levels.len() > level + 1 {
            levels[level + 1].saturating_sub(2)
        } else {
            levels[level]
        };
        levels.truncate(level + 1);
        let last_indent = if code.contains('\n') || base.saturating_add(code.width()) <= max_width {
            out.extend(std::iter::repeat_n(' ', base));
            out.push_str(code);
            out.push('\n');
            base
        } else {
            wrap_line(&mut out, code, base, max_width)?
        };
        levels.push(last_indent + 2);
    }
    Ok(out)
}

// Inline lists and attribute sets stay together when a prefix
// or suffix later forces the surrounding expression to wrap.
fn wrap_tokens(code: &str, width: usize) -> Result<Vec<Token<'_>>> {
    let mut units: Vec<Token<'_>> = Vec::new();
    let mut opens = Vec::new();
    for t in whole_strings(code, lex(code)?) {
        if t.kind == Kind::Eof {
            break;
        }
        match t.text {
            "[" | "{" | "${" if width >= 2 => opens.push(units.len()),
            "]" | "}" => {
                if let Some(open) = opens.pop() {
                    units.truncate(open + 1);
                    let group = &mut units[open];
                    group.span.end = t.span.end;
                    group.text = &code[group.span.clone()];
                    continue;
                }
            }
            _ => {}
        }
        units.push(t);
    }
    Ok(units)
}

fn wrap_line(out: &mut String, code: &str, base: usize, width: usize) -> Result<usize> {
    let tokens = wrap_tokens(code, width)?;
    let mut depths = Vec::with_capacity(tokens.len());
    let mut columns = Vec::with_capacity(tokens.len());
    let mut column = 0;
    let mut previous_end = 0;
    let mut depth = 0usize;
    for t in &tokens {
        column += code[previous_end..t.span.start].width();
        let end = column + t.text.width();
        columns.push(column..end);
        column = end;
        previous_end = t.span.end;
        if matches!(t.text, ")" | "]" | ">") {
            depth = depth.saturating_sub(1);
        }
        depths.push(depth);
        if matches!(t.text, "(" | "[" | "<") {
            depth += 1;
        }
    }

    let mut start = 0;
    let mut block_indent = base;
    while start < tokens.len() {
        let first = &tokens[start];
        let extra = if start == 0 || first.kind == Kind::Comment {
            0
        } else {
            2 * depths[start].max(1)
        };
        // Reserve room for the first token even at very narrow widths.
        let comma_follows = tokens.get(start + 1).is_some_and(|t| t.text == ",");
        let first_width = first.text.width() + usize::from(comma_follows);
        let indent = (base + extra).min(width.saturating_sub(first_width));
        let available = width - indent;
        let limit = columns[start].start.saturating_add(available);
        let fit = columns
            .partition_point(|span| span.end <= limit)
            .max(start + 1);
        // Keep a comma with its item when they can fit together on a fresh line.
        let fit = if fit > start + 1 && tokens.get(fit).is_some_and(|t| t.text == ",") {
            fit - 1
        } else {
            fit
        };
        let end = if fit == tokens.len() {
            fit
        } else {
            (start + 1..=fit)
                .min_by_key(|&i| {
                    (
                        break_rank(tokens[i - 1].text, &tokens[i]),
                        depths[i],
                        std::cmp::Reverse(i),
                    )
                })
                .unwrap()
        };
        out.extend(std::iter::repeat_n(' ', indent));
        out.push_str(&code[first.span.start..tokens[end - 1].span.end]);
        out.push('\n');
        if first.kind != Kind::Comment {
            block_indent = indent;
        }
        start = end;
    }
    Ok(block_indent)
}

// Prefer complete lambda heads, arguments and operands. Any two tokens may
// be separated by whitespace when even these logical pieces exceed the limit.
fn break_rank(prev: &str, next: &crate::parser::Token<'_>) -> u8 {
    match (prev, next.text) {
        _ if next.kind == Kind::Comment => 0,
        ("=>", _) | (")", "in") => 1,
        (",", _) => 2,
        ("(" | "[", _) => 3,
        ("=" | ":", _) => 4,
        (_, "then" | "else" | "+" | "++" | "==" | "!=" | "as") => 5,
        (_, "." | ":" | "::") => 6,
        (_, ";" | "," | ")" | "]" | ">" | "=>" | "(") => 9,
        _ => 8,
    }
}

fn start_line(out: &mut String, indent: usize) {
    if !out.is_empty() {
        out.push('\n')
    }
    for _ in 0..indent {
        out.push_str("  ")
    }
}
fn space_between(prev: &Token, cur: &Token, selectors: &BTreeSet<usize>) -> bool {
    cur.kind != Kind::KeyEnd
        && !selectors.contains(&prev.span.start)
        && !selectors.contains(&cur.span.start)
        && (needs_space(prev.text, cur.text) || (prev.kind == Kind::Path && cur.text == "."))
}
fn needs_space(prev: &str, cur: &str) -> bool {
    if cur == "<" && matches!(prev, "=" | ":" | "=>" | "in" | "then" | "else" | "," | "?") {
        return true;
    }
    if (prev == "{" && cur == "}")
        || matches!(
            cur,
            "@" | "." | "::" | "," | ";" | ":" | ")" | "]" | ">" | "<"
        )
        || matches!(prev, "@" | "." | "::" | "(" | "[" | "<" | "${")
    {
        return false;
    }
    if cur == "(" {
        return matches!(
            prev,
            "=" | ":"
                | "=>"
                | "in"
                | "let"
                | "then"
                | "else"
                | "if"
                | "match"
                | "for"
                | ","
                | "+"
                | "++"
                | "=="
                | "!="
                | "?"
        );
    }
    true
}
