mod strings;
use crate::syntax::*;
use std::collections::{BTreeMap, BTreeSet};
pub use strings::whole_strings;
use strings::{Mode, decode_text, text_len};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Word,
    Number,
    String,
    StringStart,
    StringContent,
    StringEnd,
    HoleStart,
    HoleEnd,
    KeyEnd,
    Path,
    Lookup,
    Symbol,
    Comment,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
    pub span: Span,
}

pub fn lex(source: &str) -> Result<Vec<Token<'_>>> {
    Ok(generic_heads(scan(source).collect::<Result<_>>()?))
}

// A compact <T> in expression position is also a valid search path. Only
// split it into type tokens if the following parameter list ends in an arrow.
pub fn generic_heads(tokens: Vec<Token<'_>>) -> Vec<Token<'_>> {
    let mut heads = BTreeSet::new();
    let mut stack = Vec::new();
    let mut previous = None;
    let mut closed = None;
    for (i, t) in tokens
        .iter()
        .enumerate()
        .filter(|(_, t)| t.kind != Kind::Comment)
    {
        if t.text == "=>"
            && let Some(binder) = closed
        {
            heads.insert(binder);
        }
        closed = None;
        match t.text {
            "(" => stack.push(previous.filter(|&j: &usize| tokens[j].kind == Kind::Lookup)),
            ")" => closed = stack.pop().flatten(),
            _ => {}
        }
        previous = Some(i);
    }
    let mut result = Vec::with_capacity(tokens.len() + 2 * heads.len());
    for (i, t) in tokens.into_iter().enumerate() {
        let name = t.text.strip_prefix('<').and_then(|s| s.strip_suffix('>'));
        if heads.contains(&i)
            && let Some(name) = name
            && name
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-'".contains(&b))
        {
            let start = t.span.start;
            let end = t.span.end;
            result.extend([
                Token {
                    kind: Kind::Symbol,
                    text: "<",
                    span: start..start + 1,
                },
                Token {
                    kind: Kind::Word,
                    text: name,
                    span: start + 1..end - 1,
                },
                Token {
                    kind: Kind::Symbol,
                    text: ">",
                    span: end - 1..end,
                },
            ]);
        } else {
            result.push(t)
        }
    }
    result
}

// Failed tokens consume their span so editor clients can continue past a typo.
pub fn scan(source: &str) -> impl Iterator<Item = Result<Token<'_>>> {
    let mut after_name = false;
    let bytes = source.as_bytes();
    let mut pos = 0;
    let mut modes = Vec::new();
    std::iter::from_fn(move || {
        while pos < bytes.len() {
            let start = pos;
            let c = bytes[pos];
            let remaining = &source[pos..];
            pos += 1;
            let kind = if let Some(Mode::Text { indented }) = modes.last().copied() {
                let len = text_len(remaining, indented);
                if len > 0 {
                    pos = start + len;
                    Kind::StringContent
                } else if remaining.starts_with("${") {
                    pos += 1;
                    modes.push(Mode::Hole {
                        braces: 0,
                        string: true,
                    });
                    Kind::HoleStart
                } else if !indented && matches!(c, b'\n' | b'\r') {
                    modes.pop();
                    return Some(Err(Error::at(start..pos, "unescaped newline in string")));
                } else {
                    pos += usize::from(indented);
                    modes.pop();
                    Kind::StringEnd
                }
            } else if c == b'}' && matches!(modes.last(), Some(Mode::Hole { braces: 0, .. })) {
                if matches!(modes.pop(), Some(Mode::Hole { string: true, .. })) {
                    Kind::HoleEnd
                } else {
                    Kind::KeyEnd
                }
            } else if remaining.starts_with("${") {
                pos += 1;
                modes.push(Mode::Hole {
                    braces: 0,
                    string: false,
                });
                Kind::Symbol
            } else if remaining.starts_with("''") {
                pos += 1;
                modes.push(Mode::Text { indented: true });
                Kind::StringStart
            } else if c.is_ascii_whitespace() {
                continue;
            } else if let Some(comment) = remaining.strip_prefix("/*") {
                if let Some(end) = comment.find("*/") {
                    pos = start + 4 + end;
                } else {
                    pos = bytes.len();
                    return Some(Err(Error::at(start..pos, "unterminated block comment")));
                }
                Kind::Comment
            } else if c == b'#' {
                while pos < bytes.len() && bytes[pos] != b'\n' {
                    pos += 1
                }
                Kind::Comment
            } else if c == b'<'
                && !after_name
                && let Some(end) = remaining[1..]
                    .bytes()
                    .position(|b| !(b.is_ascii_alphanumeric() || b"._/-+".contains(&b)))
                && bytes.get(pos + end) == Some(&b'>')
            {
                let path = &source[pos..pos + end];
                pos += end + 1;
                if path.split('/').any(str::is_empty) {
                    return Some(Err(Error::at(start..pos, "empty search path component")));
                }
                Kind::Lookup
            } else if remaining.starts_with("./")
                || remaining.starts_with("../")
                || remaining.starts_with("pkg/")
            {
                while pos < bytes.len()
                    && (bytes[pos].is_ascii_alphanumeric() || b"._/-+".contains(&bytes[pos]))
                {
                    pos += 1
                }
                let path = &source[start..pos];
                if path.ends_with('/') || path.contains("//") {
                    return Some(Err(Error::at(start..pos, "expected a file path after '/'")));
                }
                Kind::Path
            } else if c.is_ascii_alphabetic() || c == b'_' {
                while pos < bytes.len()
                    && !bytes[pos..].starts_with(b"->")
                    && (bytes[pos].is_ascii_alphanumeric() || b"_-'".contains(&bytes[pos]))
                {
                    pos += 1
                }
                Kind::Word
            } else if c.is_ascii_digit()
                || (c == b'-' && bytes.get(pos).is_some_and(u8::is_ascii_digit))
            {
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1
                }
                if bytes.get(pos) == Some(&b'.')
                    && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit)
                {
                    pos += 2;
                    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                        pos += 1;
                    }
                }
                if matches!(bytes.get(pos), Some(b'e' | b'E')) {
                    pos += 1;
                    if matches!(bytes.get(pos), Some(b'+' | b'-')) {
                        pos += 1;
                    }
                    let digits = pos;
                    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                        pos += 1;
                    }
                    if digits == pos {
                        return Some(Err(Error::at(
                            start..pos,
                            "expected digits in float exponent",
                        )));
                    }
                }
                Kind::Number
            } else if c == b'"' {
                let end = pos + text_len(&source[pos..], false);
                if bytes.get(end) == Some(&b'"') {
                    pos = end + 1;
                    Kind::String
                } else if bytes.get(end) == Some(&b'$') {
                    modes.push(Mode::Text { indented: false });
                    Kind::StringStart
                } else {
                    pos = end;
                    return Some(Err(Error::at(start..end, "unterminated string")));
                }
            } else if remaining.starts_with("...") {
                pos += 2;
                Kind::Symbol
            } else if remaining.starts_with("..")
                || remaining.starts_with("=>")
                || remaining.starts_with("->")
                || remaining.starts_with("::")
                || remaining.starts_with("++")
                || remaining.starts_with("==")
                || remaining.starts_with("!=")
            {
                pos += 1;
                Kind::Symbol
            } else if b"{}()[]=.:,;<>+&|?@".contains(&c) {
                if let Some(Mode::Hole { braces, .. }) = modes.last_mut() {
                    match c {
                        b'{' => *braces += 1,
                        b'}' => *braces -= 1,
                        _ => {}
                    }
                }
                Kind::Symbol
            } else {
                pos = start + remaining.chars().next().unwrap().len_utf8();
                return Some(Err(Error::at(start..pos, "unexpected character")));
            };
            if kind != Kind::Comment {
                after_name = kind == Kind::Word && !KEYWORDS.contains(&&source[start..pos]);
            }
            return Some(Ok(Token {
                kind,
                text: &source[start..pos],
                span: start..pos,
            }));
        }
        None
    })
    .chain(std::iter::once(Ok(Token {
        kind: Kind::Eof,
        text: "",
        span: source.len()..source.len(),
    })))
}

pub const ATTR_ASSIGNMENT: &str = "expected ':' for an attribute value, found '='";
pub const KEYWORDS: &[&str] = &[
    "type", "let", "in", "if", "then", "else", "true", "false", "as", "import", "enum", "match",
];
pub(crate) fn is_identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || b"_'-".contains(&c))
        && !KEYWORDS.contains(&text)
}

pub const BUILTIN_TYPES: &[&str] = &[
    "bool", "int", "float", "str", "path", "any", "Bool", "Int", "Float", "String", "Path",
    "Package", "Json", "List", "Attrs", "Dyn", "Module",
];

fn decode(t: &Token) -> Result<String> {
    let raw = t
        .text
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| Error::at(t.span.clone(), "unterminated string"))?;
    decode_text(raw, t)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NameRole {
    Type,
    Namespace,
    Receiver,
    Method,
    Property,
    Parameter,
    Variable,
    Function,
    PatternDelimiter,
    OptionalDelimiter,
    CompactFieldGroup,
    MethodOperator,
    Variant,
    FieldSeparator,
    AdjacentSettingSeparator,
    StatementEnd,
    ModuleItemStart,
    IndexStart,
    FieldGroup,
    FamilyKeyword,
    FamilyEnd,
    Keyword,
}

impl NameRole {
    fn namespace_head(name: &str) -> Self {
        if name == "pkg" {
            Self::Keyword
        } else {
            Self::Namespace
        }
    }
}

pub fn parse(source: &str) -> Result<File> {
    parse_tokens(lex(source)?, &mut |_, _| {})
}

pub fn parse_at(source: &str, path: &std::path::Path) -> Result<File> {
    if path.parent().is_some_and(crate::stdlib::owns_directory) {
        parse_toolchain(source)
    } else {
        parse(source)
    }
}
pub fn parse_toolchain(source: &str) -> Result<File> {
    file_tokens(lex(source)?, &mut |_, _| {}, true)
}
pub fn parse_tokens(tokens: Vec<Token<'_>>, mark: &mut dyn FnMut(usize, NameRole)) -> Result<File> {
    file_tokens(tokens, mark, false)
}
pub(crate) fn file_tokens(
    tokens: Vec<Token<'_>>,
    mark: &mut dyn FnMut(usize, NameRole),
    toolchain: bool,
) -> Result<File> {
    let tokens: Vec<_> = tokens
        .into_iter()
        .filter(|t| t.kind != Kind::Comment)
        .collect();
    // Match potential parameter-list and attribute-pattern delimiters once.
    // Bodies and defaults can themselves contain arbitrarily nested lambdas.
    let mut opens = Vec::new();
    let mut closes = vec![None; tokens.len()];
    for (i, t) in tokens.iter().enumerate() {
        if !matches!(t.kind, Kind::Symbol | Kind::KeyEnd) {
            continue;
        }
        match t.text {
            "(" | "{" | "${" => opens.push(i),
            ")" | "}" => {
                if let Some(open) = opens.pop()
                    && matches!((tokens[open].text, t.text), ("(", ")") | ("{" | "${", "}"))
                {
                    closes[open] = Some(i);
                }
            }
            _ => {}
        }
    }
    let mut p = Parser {
        toolchain,
        tokens: &tokens,
        closes: &closes,
        i: 0,
        mark,
    };
    let mut config_modules = BTreeMap::new();
    let mut implementations = Vec::new();
    let mut aliases = BTreeMap::new();
    let mut interfaces = BTreeMap::new();
    let mut member_names = BTreeMap::new();
    let mut type_names = BTreeMap::new();
    let mut declaration_ends = Vec::new();
    let mut modules = BTreeMap::new();
    let mut imports = Vec::new();
    let mut public = BTreeSet::new();
    let mut public_paths = BTreeMap::new();
    let mut names = BTreeSet::new();
    loop {
        let published = p.cur().text == "pub"
            && p.tokens.get(p.i + 1).is_some_and(|t| {
                matches!(
                    t.text,
                    "namespace"
                        | "mod"
                        | "module"
                        | "type"
                        | "interface"
                        | "enum"
                        | "struct"
                        | "import"
                ) || t.text == "recursive"
                    && p.tokens
                        .get(p.i + 2)
                        .is_some_and(|t| matches!(t.text, "mod" | "namespace"))
            });
        if published {
            let token = p.bump();
            (p.mark)(token.span.start, NameRole::Keyword);
        }
        let recursive = p.cur().text == "recursive"
            && p.tokens
                .get(p.i + 1)
                .is_some_and(|t| matches!(t.text, "mod" | "namespace"));
        if recursive {
            p.expect_marked("recursive", NameRole::Keyword)?;
        }
        let next = p.tokens.get(p.i + 1);
        match p.cur().text {
            "namespace" | "mod" if recursive || next.is_some_and(|t| t.kind == Kind::Word) => {
                p.expect_marked(p.cur().text, NameRole::Keyword)?;
                let key = p.named_key(NameRole::Namespace)?;
                let declaration = FileModule {
                    public: published,
                    recursive,
                    span: key.span.clone(),
                };
                if modules.insert(key.name.clone(), declaration).is_some() {
                    return Err(Error::at(
                        key.span,
                        format!("duplicate module {}", key.name),
                    ));
                }
                p.expect(";")?;
            }
            "import" if next.is_some_and(|t| t.text == "type") => {
                let start = p.bump().span.start;
                p.expect("type")?;
                let brace = p.cur().span.start;
                p.expect("{")?;
                (p.mark)(brace, NameRole::PatternDelimiter);
                let mut selected = Vec::new();
                loop {
                    let key = p.named_key(NameRole::Type)?;
                    if BUILTIN_TYPES.contains(&key.name.as_str()) || !names.insert(key.name.clone())
                    {
                        return Err(Error::at(key.span, format!("duplicate type {}", key.name)));
                    }
                    if published {
                        public.insert(key.name.clone());
                        public_paths.insert(
                            key.name.clone(),
                            PublicPath {
                                segments: vec![key.name.clone()],
                                span: key.span.clone(),
                            },
                        );
                    }
                    selected.push(key);
                    if !p.take(",") || p.cur().text == "}" {
                        break;
                    }
                }
                p.expect("}")?;
                let token = p.cur().span.start;
                p.expect("from")?;
                (p.mark)(token, NameRole::Keyword);
                if !matches!(p.cur().text, "pkg" | "input") {
                    return Err(p.error("type imports require a pkg:: or input:: module path"));
                }
                let mut path = vec![p.name(NameRole::namespace_head(p.cur().text))?];
                while p.take("::") {
                    path.push(p.name(NameRole::Namespace)?);
                }
                if path[0] == "input" && path.len() < 2 {
                    return Err(p.error("expected input name"));
                }
                let end = p.cur().span.end;
                p.expect(";")?;
                imports.push(TypeImport {
                    names: selected,
                    path,
                    span: start..end,
                });
            }
            "impl" if next.is_some_and(|t| t.kind == Kind::Word || t.text == "<") => {
                let keyword = p.bump();
                (p.mark)(keyword.span.start, NameRole::Keyword);
                let generics = p.type_parameters()?;
                let first = p.named_key(NameRole::Type)?;
                let arguments = p.type_arguments(TypeContext::Annotation)?;
                let (contract, target) = if p.cur().text == "for" {
                    let token = p.bump();
                    (p.mark)(token.span.start, NameRole::Keyword);
                    (Some(first), p.named_key(NameRole::Type)?)
                } else {
                    (None, first)
                };
                p.open_fields(false)?;
                let mut methods = Vec::new();
                let mut associated = BTreeMap::new();
                while !p.take("}") {
                    if p.associated_type() {
                        let ty = p.named_key(NameRole::Type)?;
                        p.expect("=")?;
                        let value = p.annotation(TypeContext::Annotation)?;
                        if contract.is_none() || associated.insert(ty.name.clone(), value).is_some()
                        {
                            return Err(Error::at(
                                ty.span,
                                "expected a unique associated type in an interface impl",
                            ));
                        }
                        p.field_separator()?;
                        continue;
                    }
                    let key = p.key()?;
                    methods.push(p.method(key, false)?);
                    p.field_separator()?;
                }
                implementations.push(ImplBlock {
                    associated,
                    arguments,
                    generics,
                    target,
                    contract,
                    methods,
                });
            }
            "module" | "type" | "interface" | "enum" | "struct"
                if next.is_some_and(|t| t.kind == Kind::Word)
                    && !(p.cur().text == "module"
                        && next.is_some_and(|t| t.text == "to")
                        && p.tokens.get(p.i + 2).is_some_and(|t| t.kind == Kind::Word))
                    && !(p.cur().text == "module"
                        && next.is_some_and(|t| t.text == "params")
                        && p.tokens.get(p.i + 2).is_some_and(|t| t.text == "(")
                        && p.tokens.get(p.i + 3).is_some_and(|t| t.kind == Kind::Word)) =>
            {
                let keyword = p.bump();
                (p.mark)(keyword.span.start, NameRole::Keyword);
                let mut key = p.named_key(NameRole::Type)?;
                let start = key.span.start;
                let mut segments = Vec::new();
                while p.take("::") {
                    let role = if segments.is_empty() {
                        NameRole::namespace_head(&key.name)
                    } else {
                        NameRole::Namespace
                    };
                    (p.mark)(key.span.start, role);
                    segments.push(key.name);
                    key = p.named_key(NameRole::Type)?;
                }
                let name = key.name.clone();
                if !segments.is_empty() && !published {
                    return Err(Error::at(
                        start..key.span.end,
                        "qualified type declarations require pub",
                    ));
                }
                if (!toolchain && BUILTIN_TYPES.contains(&name.as_str()))
                    || !names.insert(name.clone())
                {
                    return Err(Error::at(key.span, format!("duplicate type {name}")));
                }
                if published {
                    public.insert(name.clone());
                    segments.push(name.clone());
                    public_paths.insert(
                        name.clone(),
                        PublicPath {
                            segments,
                            span: start..key.span.end,
                        },
                    );
                }
                type_names.insert(name.clone(), key.span.clone());
                if keyword.text == "module" {
                    let form = p.config_module(false)?;
                    config_modules.insert(
                        name,
                        Expr {
                            form,
                            span: keyword.span.start..p.tokens[p.i - 1].span.end,
                        },
                    );
                } else if keyword.text == "struct" {
                    p.open_fields(false)?;
                    let mut fields = BTreeMap::new();
                    while !p.take("}") {
                        let field = p.key()?;
                        member_names.insert((name.clone(), field.name.clone()), field.span.clone());
                        p.expect(":")?;
                        if field.name == "__methods"
                            || fields
                                .insert(field.name.clone(), p.annotation(TypeContext::Annotation)?)
                                .is_some()
                        {
                            return Err(Error::at(
                                field.span,
                                format!("reserved or duplicate field {}", field.name),
                            ));
                        }
                        p.field_separator()?;
                    }
                    aliases.insert(
                        name,
                        Annotation {
                            span: key.span,
                            form: TypeForm::Struct(fields),
                        },
                    );
                } else if keyword.text == "enum" {
                    aliases.insert(name, p.enum_declaration(key, &mut member_names)?);
                } else if keyword.text == "type" {
                    let generics = p.type_parameters()?;
                    p.expect("=")?;
                    let mut alias = p.annotation(TypeContext::Alias)?;
                    if !generics.is_empty() {
                        alias = Annotation {
                            span: key.span.clone(),
                            form: TypeForm::Template(key, generics, Box::new(alias)),
                        };
                    }
                    aliases.insert(name, alias);
                    p.expect(";")?;
                } else {
                    interfaces.insert(name, p.interface(key)?);
                }
            }
            _ => break,
        }
        declaration_ends.push(p.tokens[p.i - 1].span.end);
    }
    let type_only = !declaration_ends.is_empty() && p.cur().kind == Kind::Eof;
    let body = if type_only {
        Expr {
            span: p.cur().span.clone(),
            form: Form::Unit,
        }
    } else {
        p.expr()?
    };
    if p.cur().kind != Kind::Eof {
        return Err(p.error("expected end of file"));
    }
    Ok(File {
        config_modules,
        member_names,
        type_names,
        implementations,
        modules,
        imports,
        public,
        public_paths,
        type_only,
        aliases,
        interfaces,
        declaration_ends,
        body,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeContext {
    Alias,
    Annotation,
    Contract,
}

#[derive(Default)]
struct ModuleStatements {
    rows: Vec<RowParam>,
    routes: Vec<RowFamily>,
    families: Vec<Family>,
    contributions: Vec<(AttributeKey, Expr)>,
    imports: Vec<Expr>,
    namespace_imports: Vec<(Vec<String>, Span)>,
}

struct Parser<'a, 'm> {
    toolchain: bool,
    mark: &'m mut dyn FnMut(usize, NameRole),
    tokens: &'m [Token<'a>],
    i: usize,
    closes: &'m [Option<usize>],
}
impl<'a> Parser<'a, '_> {
    fn cur(&self) -> &Token<'a> {
        &self.tokens[self.i]
    }
    fn bump(&mut self) -> Token<'a> {
        let t = self.cur().clone();
        self.i += 1;
        t
    }
    fn take(&mut self, text: &str) -> bool {
        if self.cur().text == text {
            self.bump();
            true
        } else {
            false
        }
    }
    fn error(&self, msg: &str) -> Error {
        Error::at(self.cur().span.clone(), msg)
    }
    fn expect(&mut self, s: &str) -> Result<()> {
        if self.take(s) {
            Ok(())
        } else {
            Err(self.error(&format!("expected '{s}'")))
        }
    }
    fn name(&mut self, role: NameRole) -> Result<String> {
        if self.cur().kind != Kind::Word || KEYWORDS.contains(&self.cur().text) {
            return Err(self.error("expected an identifier"));
        }
        let t = self.bump();
        (self.mark)(t.span.start, role);
        Ok(t.text.to_owned())
    }
    fn key(&mut self) -> Result<AttributeKey> {
        let span = self.cur().span.clone();
        let key = match self.cur().kind {
            Kind::String => decode(&self.bump())?,
            Kind::StringStart => return Err(self.error("attribute names must be static strings")),
            Kind::Word => self.bump().text.into(),
            _ => return Err(self.error("expected an attribute name")),
        };
        (self.mark)(span.start, NameRole::Property);
        Ok(AttributeKey { name: key, span })
    }
    fn named_key(&mut self, role: NameRole) -> Result<AttributeKey> {
        let span = self.cur().span.clone();
        Ok(AttributeKey {
            name: self.name(role)?,
            span,
        })
    }
    fn associated_type(&mut self) -> bool {
        if self.cur().text == "type"
            && self
                .tokens
                .get(self.i + 1)
                .is_some_and(|t| t.kind == Kind::Word)
        {
            let start = self.bump().span.start;
            (self.mark)(start, NameRole::Keyword);
            true
        } else {
            false
        }
    }
    fn interface(&mut self, key: AttributeKey) -> Result<Interface> {
        let mut generics = self.type_parameters()?;
        let mut parents = Vec::new();
        if self.cur().text == "extends" {
            let token = self.bump();
            (self.mark)(token.span.start, NameRole::Keyword);
            loop {
                let parent = self.named_key(NameRole::Type)?;
                parents.push((parent, self.type_arguments(TypeContext::Annotation)?));
                if !self.take(",") {
                    break;
                }
            }
        }
        self.open_fields(false)?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        let mut names = BTreeSet::new();
        let mut members = BTreeMap::new();
        while !self.take("}") {
            if self.associated_type() {
                let ty = self.named_key(NameRole::Type)?;
                if generics.iter().any(|p| p.name == ty.name)
                    || members.insert(ty.name.clone(), ty.clone()).is_some()
                {
                    return Err(Error::at(ty.span, "duplicate associated type"));
                }
                self.field_separator()?;
                continue;
            }
            let member = self.key()?;
            let method = matches!(self.cur().text, "(" | "<");
            if member.name == "__methods" || !names.insert((method, member.name.clone())) {
                return Err(Error::at(
                    member.span,
                    format!("reserved or duplicate interface member {}", member.name),
                ));
            }
            if method {
                methods.push(self.method(member, true)?);
            } else {
                self.expect(":")?;
                fields.push((member, self.annotation(TypeContext::Annotation)?));
            }
            self.field_separator()?;
        }
        // Lower associated types to trailing template parameters in name order.
        let associated = members.keys().cloned().collect();
        generics.extend(
            members
                .into_values()
                .map(|key| TypeParameter { key, bound: None }),
        );
        Ok(Interface {
            associated,
            key,
            generics,
            parents,
            fields,
            methods,
        })
    }
    fn open_fields(&mut self, compact: bool) -> Result<()> {
        let start = self.cur().span.start;
        (self.mark)(
            start,
            if compact {
                NameRole::CompactFieldGroup
            } else {
                NameRole::FieldGroup
            },
        );
        self.expect("{")
    }
    fn field_separator(&mut self) -> Result<()> {
        if matches!(self.cur().text, ";" | ",") {
            let token = self.bump();
            (self.mark)(token.span.start, NameRole::FieldSeparator);
        } else if self.cur().text != "}" {
            return Err(self.error("expected ',' or '}'"));
        }
        Ok(())
    }
    fn enum_declaration(
        &mut self,
        key: AttributeKey,
        sites: &mut BTreeMap<(String, String), Span>,
    ) -> Result<Annotation> {
        self.open_fields(false)?;
        let mut variants = BTreeMap::new();
        while !self.take("}") {
            let variant = self.named_key(NameRole::Variant)?;
            sites.insert(
                (key.name.clone(), variant.name.clone()),
                variant.span.clone(),
            );
            let mut fields = BTreeMap::new();
            if self.cur().text == "{" {
                self.open_fields(true)?;
                while !self.take("}") {
                    let field = self.key()?;
                    if field.name == "__tag" || fields.contains_key(&field.name) {
                        return Err(Error::at(
                            field.span,
                            format!("reserved or duplicate enum field {}", field.name),
                        ));
                    }
                    self.expect(":")?;
                    fields.insert(field.name, self.annotation(TypeContext::Annotation)?);
                    self.field_separator()?;
                }
            }
            if variants.insert(variant.name.clone(), fields).is_some() {
                return Err(Error::at(
                    variant.span,
                    format!("duplicate variant {}", variant.name),
                ));
            }
            self.field_separator()?;
        }
        if variants.is_empty() {
            return Err(Error::at(key.span, "an enum requires at least one variant"));
        }
        Ok(Annotation {
            span: key.span.start..self.tokens[self.i - 1].span.end,
            form: TypeForm::Enum(EnumDecl {
                id: String::new(),
                name: key.name,
                variants,
            }),
        })
    }
    fn type_parameters(&mut self) -> Result<Vec<TypeParameter>> {
        let mut params = Vec::new();
        if self.take("<") {
            loop {
                let key = self.named_key(NameRole::Type)?;
                if BUILTIN_TYPES.contains(&key.name.as_str())
                    || params.iter().any(|p: &TypeParameter| p.name == key.name)
                {
                    return Err(Error::at(
                        key.span,
                        format!("reserved or duplicate type parameter {}", key.name),
                    ));
                }
                let bound = if self.take(":") {
                    Some(self.intersection(TypeContext::Contract)?)
                } else {
                    None
                };
                params.push(TypeParameter { key, bound });
                if !self.take(",") {
                    break;
                }
            }
            self.expect(">")?;
        }
        Ok(params)
    }
    fn type_arguments(&mut self, context: TypeContext) -> Result<Vec<Annotation>> {
        let mut args = Vec::new();
        if self.take("<") {
            loop {
                args.push(self.annotation(context)?);
                if !self.take(",") {
                    break;
                }
            }
            self.expect(">")?;
        }
        Ok(args)
    }
    fn method(&mut self, key: AttributeKey, declaration: bool) -> Result<Method> {
        (self.mark)(key.span.start, NameRole::Method);
        let generics = self.type_parameters()?;
        self.expect("(")?;
        let receiver = if self.cur().text == "self" {
            let span = self.bump().span;
            (self.mark)(span.start, NameRole::Receiver);
            Some(span)
        } else {
            None
        };
        let mut params = Vec::new();
        let mut names = BTreeSet::from([String::from("self")]);
        while ((receiver.is_none() && params.is_empty()) || self.take(","))
            && self.cur().text != ")"
        {
            let key = self.named_key(NameRole::Parameter)?;
            if !names.insert(key.name.clone()) {
                return Err(Error::at(
                    key.span,
                    format!("duplicate parameter {}", key.name),
                ));
            }
            let annotation = if self.take(":") {
                Some(self.annotation(TypeContext::Annotation)?)
            } else {
                None
            };
            params.push(Parameter { key, annotation });
        }
        self.expect(")")?;
        let result = if declaration || self.cur().text == ":" {
            self.expect(":")?;
            Some(self.annotation(TypeContext::Annotation)?)
        } else {
            None
        };
        let body = if !declaration || self.cur().text == "=" {
            self.expect("=")?;
            Some(self.expr()?)
        } else {
            None
        };
        Ok(Method {
            generics,
            key,
            receiver,
            params,
            result,
            body,
        })
    }
    fn annotation(&mut self, context: TypeContext) -> Result<Annotation> {
        let first = self.intersection(context)?;
        let lhs = if self.take("|") {
            let start = first.span.start;
            let mut parts = vec![first];
            loop {
                parts.push(self.intersection(context)?);
                if !self.take("|") {
                    break;
                }
            }
            Annotation {
                span: start..self.tokens[self.i - 1].span.end,
                form: TypeForm::Union(parts),
            }
        } else {
            first
        };
        if self.take("->") {
            let rhs = self.annotation(context)?;
            return Ok(Annotation {
                span: lhs.span.start..rhs.span.end,
                form: TypeForm::Function(Box::new(lhs), Box::new(rhs)),
            });
        }
        Ok(lhs)
    }
    fn intersection(&mut self, context: TypeContext) -> Result<Annotation> {
        let first = self.type_atom(context)?;
        if !self.take("&") {
            return Ok(first);
        }
        let start = first.span.start;
        let mut parts = vec![first];
        loop {
            parts.push(self.type_atom(context)?);
            if !self.take("&") {
                break;
            }
        }
        Ok(Annotation {
            span: start..self.tokens[self.i - 1].span.end,
            form: TypeForm::Intersection(parts),
        })
    }
    fn type_atom(&mut self, context: TypeContext) -> Result<Annotation> {
        let start = self.cur().span.start;
        if context == TypeContext::Alias && self.cur().text == "{" {
            return Err(self.error(
                "declare record fields in an interface. A type alias can refer to it by name",
            ));
        }
        let form = if self.take("(") {
            let inner = self.annotation(context)?;
            self.expect(")")?;
            inner.form
        } else if self.cur().text == "dyn" {
            let keyword = self.bump();
            (self.mark)(keyword.span.start, NameRole::Keyword);
            TypeForm::View(Box::new(self.type_atom(TypeContext::Contract)?))
        } else if self.take("{") {
            let mut fields = BTreeMap::new();
            while !self.take("}") {
                let span = self.cur().span.clone();
                let k = self.key()?.name;
                self.expect(":")?;
                if fields
                    .insert(k.clone(), self.annotation(context)?)
                    .is_some()
                {
                    return Err(Error::at(span, format!("duplicate field {k}")));
                }
                if !self.take(",") {
                    self.expect("}")?;
                    break;
                }
            }
            TypeForm::OpenRecord(fields)
        } else if self.toolchain && matches!(self.cur().text, "__list" | "__attrs") {
            let attrs = self.cur().text == "__attrs";
            self.name(NameRole::Type)?;
            self.expect("<")?;
            let t = self.annotation(context)?;
            self.expect(">")?;
            if attrs {
                TypeForm::Attrs(Box::new(t))
            } else {
                TypeForm::List(Box::new(t))
            }
        } else {
            let key = self.named_key(NameRole::Type)?;
            let args = self.type_arguments(if context == TypeContext::Contract {
                TypeContext::Annotation
            } else {
                context
            })?;
            let raw = if args.is_empty() {
                TypeForm::Name(key.name)
            } else {
                TypeForm::Apply(key, args)
            };
            if context == TypeContext::Contract {
                raw
            } else {
                TypeForm::Value(Box::new(Annotation {
                    span: start..self.tokens[self.i - 1].span.end,
                    form: raw,
                }))
            }
        };
        Ok(Annotation {
            span: start..self.tokens[self.i - 1].span.end,
            form,
        })
    }
    fn expr(&mut self) -> Result<Expr> {
        self.expression(true)
    }
    fn call_argument(&mut self) -> Result<Expr> {
        let mut first = self.i;
        let arg = self.expr()?;
        if matches!(arg.form, Form::Lambda(..) | Form::Generic(..)) {
            // Only peel groups enclosing the entire argument. The parameter
            // list and groups used to call or select from a lambda must stay.
            let mut last = self.i - 1;
            while self.tokens[first].text == "(" && self.closes[first] == Some(last) {
                (self.mark)(self.tokens[first].span.start, NameRole::OptionalDelimiter);
                (self.mark)(self.tokens[last].span.start, NameRole::OptionalDelimiter);
                first += 1;
                last -= 1;
            }
        }
        Ok(arg)
    }
    fn expression(&mut self, constructor: bool) -> Result<Expr> {
        self.binary(constructor, 0)
    }
    fn binary(&mut self, constructor: bool, min_precedence: u8) -> Result<Expr> {
        let mut left = self.postfix(constructor)?;
        let mut compared = false;
        loop {
            let (op, precedence) = match self.cur().text {
                "==" => (BinaryOp::Equal, 1),
                "!=" => (BinaryOp::NotEqual, 1),
                "+" => (BinaryOp::Add, 2),
                "++" => (BinaryOp::Append, 3),
                _ => break,
            };
            if precedence < min_precedence {
                break;
            }
            if precedence == 1 && compared {
                return Err(Error::at(
                    self.cur().span.clone(),
                    "parenthesize chained comparisons",
                ));
            }
            self.bump();
            let right = self.binary(constructor, precedence + u8::from(op != BinaryOp::Append))?;
            compared = precedence == 1;
            left = Expr {
                span: left.span.start..right.span.end,
                form: Form::Binary(op, Box::new(left), Box::new(right)),
            };
        }
        Ok(left)
    }
    fn postfix(&mut self, constructor: bool) -> Result<Expr> {
        let mut e = self.atom(constructor)?;
        loop {
            let start = e.span.start;
            let form = if self.take(".") {
                if self.take("${") {
                    let key = self.expr()?;
                    self.expect("}")?;
                    Form::ComputedSelect(Box::new(e), Box::new(key))
                } else {
                    Form::Select(Box::new(e), self.key()?)
                }
            } else if matches!(self.cur().text, ":" | "::") {
                let token = self.bump();
                (self.mark)(token.span.start, NameRole::MethodOperator);
                let key = self.key()?;
                (self.mark)(key.span.start, NameRole::Method);
                if constructor
                    && token.text == "::"
                    && self.cur().text == "{"
                    && let Form::Var(name) = e.form
                {
                    (self.mark)(start, NameRole::Type);
                    (self.mark)(key.span.start, NameRole::Variant);
                    self.bump();
                    let Form::Record(record) = self.record(None, true)? else {
                        unreachable!()
                    };
                    Form::Variant(AttributeKey { name, span: e.span }, key, record.fields)
                } else {
                    Form::Method(
                        Box::new(e),
                        key,
                        if token.text == "::" {
                            MethodAccess::Unbound
                        } else {
                            MethodAccess::Bound
                        },
                    )
                }
            } else if self.cur().text == "<" {
                let args = self.type_arguments(TypeContext::Annotation)?;
                if constructor && self.cur().text == "{" && matches!(e.form, Form::Var(_)) {
                    let Form::Var(name) = e.form else {
                        unreachable!()
                    };
                    (self.mark)(start, NameRole::Type);
                    self.bump();
                    let Form::Record(mut record) =
                        self.record(Some(AttributeKey { name, span: e.span }), false)?
                    else {
                        unreachable!()
                    };
                    record.arguments = args;
                    Form::Record(record)
                } else {
                    Form::Specialize(Box::new(e), args)
                }
            } else if self.take("(") {
                loop {
                    let arg = if self.cur().text == ")" {
                        Expr {
                            span: self.cur().span.clone(),
                            form: Form::Unit,
                        }
                    } else {
                        self.call_argument()?
                    };
                    e = Expr {
                        span: start..arg.span.end,
                        form: Form::Call(Box::new(e), Box::new(arg)),
                    };
                    if !self.take(",") || self.cur().text == ")" {
                        break;
                    }
                }
                self.expect(")")?;
                e.span.end = self.tokens[self.i - 1].span.end;
                continue;
            } else if self.take("as") {
                Form::Cast(Box::new(e), self.annotation(TypeContext::Annotation)?)
            } else {
                break;
            };
            e = Expr {
                span: start..self.tokens[self.i - 1].span.end,
                form,
            };
        }
        Ok(e)
    }
    fn list_items(&mut self) -> Result<Vec<Expr>> {
        let mut items = Vec::new();
        while !self.take("]") {
            items.push(self.expr()?);
            if !self.take(",") {
                self.expect("]")?;
                break;
            }
            if self.cur().text == "]" {
                (self.mark)(
                    self.tokens[self.i - 1].span.start,
                    NameRole::OptionalDelimiter,
                );
            }
        }
        Ok(items)
    }
    fn record(&mut self, constructor: Option<AttributeKey>, payload: bool) -> Result<Form> {
        self.record_body(constructor, payload, None)
    }
    fn record_body(
        &mut self,
        constructor: Option<AttributeKey>,
        payload: bool,
        mut statements: Option<&mut ModuleStatements>,
    ) -> Result<Form> {
        let open = self.tokens[self.i - 1].span.start;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        let mut method_names = BTreeSet::new();
        let mut keys = BTreeSet::<Vec<String>>::new();
        let first = self.i;
        let mut next_after_setting = None;
        while !self.take("}") {
            let member = self.i;
            let span = self.cur().span.clone();
            if statements.is_some() && self.i != first {
                (self.mark)(span.start, NameRole::ModuleItemStart);
            }
            if let Some(stmts) = statements.as_deref_mut()
                && self.cur().text == "param"
                && self.tokens.get(self.i + 1).is_some_and(|t| t.text == "(")
            {
                stmts.rows.push(self.row_param()?);
                continue;
            }
            if let Some(stmts) = statements.as_deref_mut()
                && self
                    .tokens
                    .get(self.i + 1)
                    .is_some_and(|t| t.kind == Kind::Word)
            {
                if self.cur().text == "family" {
                    let offset = if self
                        .tokens
                        .get(self.i + 2)
                        .is_some_and(|t| matches!(t.text, "in" | "within"))
                    {
                        4
                    } else {
                        2
                    };
                    if self
                        .tokens
                        .get(self.i + offset)
                        .is_some_and(|t| t.text == "requires")
                    {
                        stmts.routes.push(self.row_family()?);
                    } else {
                        stmts.families.push(self.family()?);
                    }
                    continue;
                }
                if matches!(self.cur().text, "to" | "contribute") {
                    self.expect_marked(self.cur().text, NameRole::Keyword)?;
                    let family = self.named_key(NameRole::Type)?;
                    let start = self.cur().span.start;
                    let form = self.config_module(true)?;
                    stmts.contributions.push((
                        family,
                        Expr {
                            form,
                            span: start..self.tokens[self.i - 1].span.end,
                        },
                    ));
                    (self.mark)(self.tokens[self.i - 1].span.start, NameRole::StatementEnd);
                    if self.take(",") {
                        (self.mark)(
                            self.tokens[self.i - 1].span.start,
                            NameRole::OptionalDelimiter,
                        );
                    }
                    continue;
                }
            }
            if let Some(statements) = statements.as_deref_mut()
                && (self.cur().text == "include"
                    && self
                        .tokens
                        .get(self.i + 1)
                        .is_some_and(|t| matches!(t.text, "[" | "from"))
                    || matches!(self.cur().text, "import" | "discover")
                        && self
                            .tokens
                            .get(self.i + 1)
                            .is_some_and(|t| t.text == "modules"))
            {
                if self.cur().text == "discover" {
                    return Err(self.error("use `import modules from` with a module namespace"));
                }
                if self.cur().text == "include" {
                    self.expect_marked("include", NameRole::Keyword)?;
                } else {
                    self.expect_marked("import", NameRole::Keyword)?;
                    self.expect_marked("modules", NameRole::Keyword)?;
                }
                if self.cur().text == "from" {
                    self.expect_marked("from", NameRole::Keyword)?;
                    let start = self.cur().span.start;
                    let mut path = vec![self.name(NameRole::namespace_head(self.cur().text))?];
                    while self.take("::") {
                        path.push(self.name(NameRole::Namespace)?);
                    }
                    if path == ["input"] {
                        return Err(self.error("expected an input name after input::"));
                    }
                    let span = start..self.tokens[self.i - 1].span.end;
                    statements.namespace_imports.push((path, span));
                } else {
                    self.expect("[")?;
                    statements.imports.extend(self.list_items()?);
                }
                self.expect(";")?;
                continue;
            }
            let mut key = vec![self.key()?];
            if matches!(self.cur().text, "(" | "<") && !payload {
                let name = key.pop().unwrap();
                if !method_names.insert(name.name.clone()) {
                    return Err(Error::at(
                        name.span,
                        format!("duplicate method {}", name.name),
                    ));
                }
                let method = self.method(name, false)?;
                if method.receiver.is_none() {
                    return Err(Error::at(
                        method.key.span,
                        "record methods require self. Declare associated methods in an impl",
                    ));
                }
                methods.push(method);
                self.field_separator()?;
                continue;
            }
            while self.take(".") {
                key.push(self.key()?);
            }
            let computed = if !payload && self.cur().text == "[" {
                self.expect_marked("[", NameRole::IndexStart)?;
                let expr = self.expr()?;
                self.expect("]")?;
                Some(expr)
            } else {
                None
            };
            if payload && (key.len() != 1 || key[0].name == "__tag") {
                return Err(Error::at(
                    span,
                    "enum payload requires a simple field other than __tag",
                ));
            }
            let names: Vec<_> = key.iter().map(|k| k.name.clone()).collect();
            // Sorted paths with a common prefix are adjacent.
            let after = keys
                .range(names.clone()..)
                .next()
                .is_some_and(|k| k.starts_with(&names));
            let before = keys
                .range(..names.clone())
                .next_back()
                .is_some_and(|k| names.starts_with(k));
            if before || after {
                return Err(Error::at(
                    span,
                    format!("conflicting attribute {}", names.join(".")),
                ));
            }
            keys.insert(names);
            let value = if self.take(":") {
                self.expr()?
            } else if self.cur().text == "=" {
                return Err(self.error(ATTR_ASSIGNMENT));
            } else {
                let name = &key[0].name;
                if key.len() != 1
                    || self.tokens[self.i - 1].kind != Kind::Word
                    || KEYWORDS.contains(&name.as_str())
                {
                    return Err(self.error("expected ':' after field name"));
                }
                Expr {
                    span: span.clone(),
                    form: Form::Var(name.clone()),
                }
            };
            let value = if let Some(index) = computed {
                Expr {
                    span: index.span.start..value.span.end,
                    form: Form::KeyedField(Box::new(index), Box::new(value)),
                }
            } else {
                value
            };
            self.field_separator()?;
            if statements.is_some()
                && !matches!(key.as_slice(), [k] if matches!(k.name.as_str(), "options" | "config" | "freeformType"))
            {
                if next_after_setting == Some(member) {
                    (self.mark)(
                        self.tokens[member - 1].span.start,
                        NameRole::AdjacentSettingSeparator,
                    );
                }
                next_after_setting = Some(self.i);
            }
            fields.push((key, value));
        }

        (self.mark)(
            open,
            if payload
                || (fields.len() == 1
                    && methods.is_empty()
                    && statements
                        .as_ref()
                        .is_none_or(|s| s.families.is_empty() && s.contributions.is_empty()))
            {
                NameRole::CompactFieldGroup
            } else {
                NameRole::FieldGroup
            },
        );
        Ok(Form::Record(Record {
            constructor,
            arguments: Vec::new(),
            fields,
            methods,
        }))
    }
    fn expect_marked(&mut self, token: &str, role: NameRole) -> Result<()> {
        let start = self.cur().span.start;
        self.expect(token)?;
        (self.mark)(start, role);
        Ok(())
    }

    fn requirements(&mut self, keyword_role: NameRole) -> Result<Vec<Parameter>> {
        self.expect_marked("requires", keyword_role)?;
        self.expect_marked("{", NameRole::PatternDelimiter)?;
        let mut names = BTreeSet::new();
        let mut params = Vec::new();
        while !self.take("}") {
            let key = self.param_key(&mut names)?;
            params.push(Parameter {
                key,
                annotation: self.param_annotation()?,
            });
            if !self.take(",") {
                self.expect("}")?;
                break;
            }
        }
        Ok(params)
    }

    fn clause(&mut self, keyword: &str) -> Result<Option<Expr>> {
        if self.cur().text != keyword {
            return Ok(None);
        }
        self.expect_marked(keyword, NameRole::FamilyKeyword)?;
        Ok(Some(self.expr()?))
    }

    fn row_param(&mut self) -> Result<RowParam> {
        self.expect_marked("param", NameRole::FamilyKeyword)?;
        self.expect("(")?;
        let key = self.named_key(NameRole::Parameter)?;
        self.expect(":")?;
        let ty = self.annotation(TypeContext::Annotation)?;
        self.expect(")")?;
        let requires = if self.cur().text == "requires" {
            self.requirements(NameRole::FamilyKeyword)?
        } else {
            Vec::new()
        };
        self.expect_marked("from", NameRole::FamilyKeyword)?;
        let source = self.expr()?;
        let entrypoint = self.clause("entrypoint")?;
        self.expect_marked(";", NameRole::FamilyEnd)?;
        Ok(RowParam {
            key,
            ty,
            requires,
            source,
            entrypoint,
        })
    }

    fn row_family(&mut self) -> Result<RowFamily> {
        let nested = self
            .tokens
            .get(self.i + 2)
            .is_some_and(|t| matches!(t.text, "in" | "within"));
        let requirements = self.i + if nested { 5 } else { 3 };
        let braced = self
            .closes
            .get(requirements)
            .copied()
            .flatten()
            .and_then(|end| self.tokens.get(end + 1))
            .is_some_and(|t| t.text == "{");
        let header_role = if braced {
            NameRole::Keyword
        } else {
            NameRole::FamilyKeyword
        };
        self.expect_marked("family", header_role)?;
        let name = self.named_key(NameRole::Type)?;
        let parent = if matches!(self.cur().text, "in" | "within") {
            self.expect_marked(self.cur().text, NameRole::FamilyKeyword)?;
            Some(self.named_key(NameRole::Type)?)
        } else {
            None
        };
        let requires = self.requirements(header_role)?;
        let header_end = self.tokens[self.i - 1].span.end;
        if self.cur().text == "{" {
            let mut path = None;
            let mut condition = None;
            let mut entrypoint = None;
            let mut evaluator = None;
            self.expect_marked("{", NameRole::FieldGroup)?;
            let mut seen = BTreeSet::new();
            while !self.take("}") {
                let field = self.key()?;
                if !seen.insert(field.name.clone()) {
                    return Err(Error::at(
                        field.span,
                        format!("duplicate family field {}", field.name),
                    ));
                }
                self.expect(":")?;
                match field.name.as_str() {
                    "path" => {
                        let mut destination = vec![self.key()?];
                        while self.take(".") {
                            destination.push(self.key()?);
                        }
                        self.expect_marked("[", NameRole::IndexStart)?;
                        let key = self.expr()?;
                        self.expect("]")?;
                        path = Some((destination, key));
                    }
                    "when" => condition = Some(self.expr()?),
                    "entrypoint" => entrypoint = Some(self.expr()?),
                    "evaluate" => evaluator = Some(self.expr()?),
                    _ => {
                        return Err(Error::at(
                            field.span,
                            format!("unknown family field {}", field.name),
                        ));
                    }
                }
                self.field_separator()?;
            }
            (self.mark)(self.tokens[self.i - 1].span.start, NameRole::StatementEnd);
            let (destination, key) =
                path.ok_or_else(|| Error::at(name.span.clone(), "family requires a path"))?;
            return Ok(RowFamily {
                header_end,
                name,
                parent,
                requires,
                condition,
                destination,
                key,
                entrypoint,
                evaluator,
            });
        }
        let condition = self.clause("when")?;
        self.expect_marked("at", NameRole::FamilyKeyword)?;
        let mut destination = vec![self.key()?];
        while self.take(".") {
            destination.push(self.key()?);
        }
        self.expect_marked("[", NameRole::IndexStart)?;
        let key = self.expr()?;
        self.expect("]")?;
        let entrypoint = self.clause("entrypoint")?;
        let evaluator = self.clause("using")?;
        self.expect_marked(";", NameRole::FamilyEnd)?;
        Ok(RowFamily {
            header_end: self.tokens[self.i - 1].span.start,
            name,
            parent,
            requires,
            condition,
            destination,
            key,
            entrypoint,
            evaluator,
        })
    }

    fn family(&mut self) -> Result<Family> {
        self.expect_marked("family", NameRole::FamilyKeyword)?;
        let name = self.named_key(NameRole::Type)?;
        let parent = if matches!(self.cur().text, "in" | "within") {
            self.expect_marked(self.cur().text, NameRole::FamilyKeyword)?;
            Some(self.named_key(NameRole::Type)?)
        } else {
            None
        };
        self.expect_marked("params", NameRole::FamilyKeyword)?;
        self.expect("(")?;
        let parameter = self.named_key(NameRole::Parameter)?;
        self.expect(":")?;
        let ty = self.annotation(TypeContext::Annotation)?;
        self.expect(")")?;
        self.expect_marked("for", NameRole::FamilyKeyword)?;
        self.expect("(")?;
        let key = self.named_key(NameRole::Parameter)?;
        self.expect(",")?;
        let value = self.named_key(NameRole::Parameter)?;
        if value.name != parameter.name || key.name == value.name {
            return Err(Error::at(
                value.span,
                "expected the declared family parameter after a distinct key",
            ));
        }
        self.expect(")")?;
        self.expect_marked("in", NameRole::FamilyKeyword)?;
        let source = self.expr()?;
        self.expect_marked("at", NameRole::FamilyKeyword)?;
        let mut destination = vec![self.key()?];
        while self.take(".") {
            destination.push(self.key()?);
        }
        let index_start = self.cur().span.start;
        (self.mark)(index_start, NameRole::IndexStart);
        self.expect("[")?;
        let index = self.named_key(NameRole::Parameter)?;
        if index.name != key.name {
            return Err(Error::at(
                index.span,
                "family destination must use its inventory key",
            ));
        }
        self.expect("]")?;
        let entrypoint = if self.cur().text == "entrypoint" {
            self.expect_marked("entrypoint", NameRole::FamilyKeyword)?;
            Some(self.expr()?)
        } else {
            None
        };
        let evaluator = if self.cur().text == "using" {
            self.expect_marked("using", NameRole::FamilyKeyword)?;
            Some(self.expr()?)
        } else {
            None
        };
        self.expect_marked(";", NameRole::FamilyEnd)?;
        Ok(Family {
            name,
            parent,
            parameter,
            index_binding: key,
            value_use: value.span,
            index_use: index.span,
            ty,
            source,
            destination,
            entrypoint,
            evaluator,
        })
    }

    fn config_module(&mut self, contribution: bool) -> Result<Form> {
        let header = self.cur().span.start;
        let mut names = BTreeSet::new();
        let (pattern, contract) = if self.take("(") {
            if self.cur().text != "{" {
                return Err(self.error("expected a module argument pattern"));
            }
            let LambdaParam::Pattern(p) = self.lambda_param(&mut names)? else {
                unreachable!()
            };
            let contract = if self.take(":") {
                Some(self.annotation(TypeContext::Contract)?)
            } else {
                None
            };
            self.expect(")")?;
            (p, contract)
        } else {
            (
                Pattern {
                    alias: None,
                    fields: Vec::new(),
                    open: true,
                },
                None,
            )
        };
        let mut params = Vec::new();
        if self.cur().text == "params" {
            if contribution {
                return Err(self.error("bind params on the enclosing module header and select it for the intended inventory rows"));
            }
            self.expect_marked("params", NameRole::Keyword)?;
            self.expect("(")?;
            loop {
                let key = self.param_key(&mut names)?;
                let annotation = self.param_annotation()?;
                if annotation.is_none() {
                    return Err(Error::at(
                        key.span,
                        "declare the type of this module's family parameter",
                    ));
                }
                params.push(Parameter { key, annotation });
                if !self.take(",") || self.cur().text == ")" {
                    break;
                }
            }
            self.expect(")")?;
        }
        let start = self.cur().span.start;
        let mut statements = ModuleStatements::default();
        let mut record = if !contribution && self.cur().text == "to" {
            self.expect_marked("to", NameRole::Keyword)?;
            let family = self.named_key(NameRole::Type)?;
            let start = self.cur().span.start;
            let form = self.config_module(true)?;
            statements.contributions.push((
                family,
                Expr {
                    form,
                    span: start..self.tokens[self.i - 1].span.end,
                },
            ));
            Record::default()
        } else {
            self.expect("{")?;
            let Form::Record(record) = self.record_body(None, false, Some(&mut statements))? else {
                unreachable!()
            };
            record
        };
        let span = start..self.tokens[self.i - 1].span.end;
        if !record.methods.is_empty() {
            return Err(Error::at(
                span,
                "a module body contains option definitions, not methods",
            ));
        }
        let freeform = record
            .fields
            .iter()
            .position(|(ks, _)| ks.len() == 1 && ks[0].name == "freeformType")
            .map(|i| record.fields.remove(i).1);
        let explicit = record
            .fields
            .iter()
            .any(|(ks, _)| matches!(ks[0].name.as_str(), "config" | "options"));
        let mut options = None;
        let mut config = None;
        if explicit {
            for (ks, expr) in std::mem::take(&mut record.fields) {
                if ks.len() != 1 || !matches!(ks[0].name.as_str(), "config" | "options") {
                    return Err(Error::at(
                        ks[0].span.clone(),
                        "put settings under config when a module uses explicit options or config",
                    ));
                }
                if ks[0].name == "config" {
                    config = Some(expr);
                } else {
                    options = Some(expr);
                }
            }
        }
        Ok(Form::Module(Box::new(ConfigModule {
            span: header..span.end,
            params,
            pattern,
            contract,
            rows: statements.rows,
            routes: statements.routes,
            families: statements.families,
            contributions: statements.contributions,
            imports: statements.imports,
            namespace_imports: statements.namespace_imports,
            freeform,
            options,
            config: config.unwrap_or(Expr {
                form: Form::Record(record),
                span,
            }),
        })))
    }
    fn lambda_param(&mut self, names: &mut BTreeSet<String>) -> Result<LambdaParam> {
        let mut alias = None;
        if self.cur().text != "{" {
            let key = self.param_key(names)?;
            if !self.take("@") {
                return Ok(LambdaParam::Name(Parameter {
                    key,
                    annotation: self.param_annotation()?,
                }));
            }
            alias = Some(key);
        }
        let offset = self.cur().span.start;
        (self.mark)(offset, NameRole::PatternDelimiter);
        self.expect("{")?;
        let mut fields = Vec::new();
        let mut open = false;
        while self.cur().text != "}" {
            if self.take("...") {
                open = true;
                self.take(",");
                break;
            }
            let key = self.param_key(names)?;
            if matches!(
                key.name.as_str(),
                "assert" | "with" | "rec" | "inherit" | "or"
            ) {
                return Err(Error::at(
                    key.span,
                    "reserved Nix identifier in argument pattern",
                ));
            }
            let annotation = self.param_annotation()?;
            let default = if self.take("?") {
                Some(self.expr()?)
            } else {
                None
            };
            fields.push((Parameter { key, annotation }, default));
            if !self.take(",") {
                break;
            }
        }
        let offset = self.cur().span.start;
        (self.mark)(offset, NameRole::PatternDelimiter);
        self.expect("}")?;
        if self.take("@") {
            if alias.is_some() {
                return Err(self.error("pattern already has an alias"));
            }
            alias = Some(self.param_key(names)?);
        }
        Ok(LambdaParam::Pattern(Pattern {
            fields,
            open,
            alias,
        }))
    }
    fn param_annotation(&mut self) -> Result<Option<Annotation>> {
        if self.take(":") {
            Ok(Some(self.annotation(TypeContext::Annotation)?))
        } else {
            Ok(None)
        }
    }
    fn param_key(&mut self, names: &mut BTreeSet<String>) -> Result<AttributeKey> {
        let key = self.named_key(NameRole::Parameter)?;
        if !names.insert(key.name.clone()) {
            return Err(Error::at(
                key.span,
                format!("duplicate parameter {}", key.name),
            ));
        }
        Ok(key)
    }
    fn lookup(&mut self) -> Expr {
        let token = self.bump();
        Expr {
            span: token.span,
            form: Form::Lookup(token.text[1..token.text.len() - 1].to_owned()),
        }
    }
    fn is_lambda_head(&self) -> bool {
        let next = |i: usize| self.tokens.get(i + 1).map(|t| t.text);
        match self.cur().text {
            "(" => self.closes[self.i].is_some_and(|end| next(end) == Some("=>")),
            "{" => self.closes[self.i].is_some_and(|end| matches!(next(end), Some("=>" | "@"))),
            _ if self.cur().kind == Kind::Word && !KEYWORDS.contains(&self.cur().text) => {
                match next(self.i) {
                    Some("=>" | "@") => true,
                    Some(":") => {
                        // A bound method and a typed parameter both start with
                        // name:name. Only an annotation ending at an arrow binds
                        // a parameter. Look ahead without emitting editor roles.
                        let mut probe = Parser {
                            toolchain: self.toolchain,
                            i: self.i + 2,
                            tokens: self.tokens,
                            closes: self.closes,
                            mark: &mut |_, _| {},
                        };
                        probe.annotation(TypeContext::Annotation).is_ok()
                            && probe.cur().text == "=>"
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
    fn lambda(&mut self, constructor: bool, generic: bool) -> Result<Form> {
        let open = self.i;
        let grouped = self.take("(");
        let mut params = Vec::new();
        let mut names = BTreeSet::new();
        loop {
            let start = self.cur().span.start;
            params.push((start, self.lambda_param(&mut names)?));
            if !grouped || !self.take(",") || self.cur().text == ")" {
                break;
            }
        }
        if grouped {
            let close = self.i;
            self.expect(")")?;
            if params.len() == 1 && !generic {
                (self.mark)(self.tokens[open].span.start, NameRole::OptionalDelimiter);
                (self.mark)(self.tokens[close].span.start, NameRole::OptionalDelimiter);
                if self.tokens[close - 1].text == "," {
                    (self.mark)(
                        self.tokens[close - 1].span.start,
                        NameRole::OptionalDelimiter,
                    );
                }
            }
        }
        self.expect("=>")?;
        let mut body = self.expression(constructor)?;
        for (start, param) in params.into_iter().rev() {
            body = Expr {
                span: start..body.span.end,
                form: Form::Lambda(param, Box::new(body)),
            };
        }
        Ok(body.form)
    }
    fn template(&mut self) -> Result<Form> {
        let indented = self.bump().text == "''";
        let mut parts = Vec::new();
        loop {
            match self.cur().kind {
                Kind::StringEnd => {
                    self.bump();
                    break;
                }
                Kind::StringContent => {
                    let t = self.bump();
                    if t.text.contains('\0') {
                        return Err(Error::at(t.span, "Nix strings cannot contain NUL"));
                    }
                    parts.push(StringPart::Text(if indented {
                        t.text.to_owned()
                    } else {
                        decode_text(t.text, &t)?
                    }));
                }
                Kind::HoleStart => {
                    self.bump();
                    parts.push(StringPart::Expression(self.expr()?));
                    if self.cur().kind != Kind::HoleEnd {
                        return Err(self.error("expected '}' after interpolation"));
                    }
                    self.bump();
                }
                _ => return Err(self.error("unterminated string")),
            }
        }
        Ok(Form::Template { indented, parts })
    }
    fn match_expression(&mut self) -> Result<Form> {
        let target = self.expression(false)?;
        self.open_fields(false)?;
        let mut arms = Vec::new();
        while !self.take("}") {
            let start = self.cur().span.start;
            let mut fields = Vec::new();
            let mut open = false;
            let variant = if self.take("_") {
                None
            } else {
                let ty = self.named_key(NameRole::Type)?;
                self.expect("::")?;
                let tag = self.named_key(NameRole::Variant)?;
                if self.cur().text == "{" {
                    self.open_fields(true)?;
                    let mut names = BTreeSet::new();
                    while !self.take("}") {
                        if self.take("..") {
                            open = true;
                            self.field_separator()?;
                            self.expect("}")?;
                            break;
                        }
                        fields.push(self.param_key(&mut names)?);
                        self.field_separator()?;
                    }
                }
                Some((ty, tag))
            };
            let span = start..self.cur().span.start;
            self.expect("=>")?;
            arms.push(MatchArm {
                variant,
                fields,
                open,
                span,
                body: self.expr()?,
            });
            self.field_separator()?;
        }
        Ok(Form::Match(Box::new(target), arms))
    }
    fn atom(&mut self, constructor: bool) -> Result<Expr> {
        let start = self.cur().span.start;
        let form = if self.cur().text == "<"
            && self.tokens.get(self.i + 2).is_some_and(|t| t.text == "as")
        {
            self.bump();
            let target = self.named_key(NameRole::Type)?;
            self.expect("as")?;
            let contract = self.named_key(NameRole::Type)?;
            self.expect(">")?;
            self.expect("::")?;
            let method = self.named_key(NameRole::Method)?;
            self.expect("(")?;
            let receiver = self.call_argument()?;
            let mut form = Form::Qualified(target, contract, method, Box::new(receiver));
            while self.take(",") && self.cur().text != ")" {
                let left = Expr {
                    span: start..self.cur().span.start,
                    form,
                };
                form = Form::Call(Box::new(left), Box::new(self.call_argument()?));
            }
            self.expect(")")?;
            form
        } else if self.cur().text == "<" {
            let params = self.type_parameters()?;
            let head = self.cur().span.start;
            if self.cur().text != "(" {
                return Err(self.error("expected generic function parameters"));
            }
            let form = self.lambda(constructor, true)?;
            Form::Generic(
                params,
                Box::new(Expr {
                    form,
                    span: head..self.tokens[self.i - 1].span.end,
                }),
            )
        } else if self.cur().text == "module"
            && (self
                .tokens
                .get(self.i + 1)
                .is_some_and(|t| matches!(t.text, "{" | "params" | "to"))
                || self.tokens.get(self.i + 1).is_some_and(|t| t.text == "(")
                    && self.closes[self.i + 1]
                        .and_then(|end| self.tokens.get(end + 1))
                        .is_some_and(|t| matches!(t.text, "{" | "params" | "to")))
        {
            let token = self.bump();
            (self.mark)(token.span.start, NameRole::Keyword);
            self.config_module(false)?
        } else if matches!(self.cur().text, "pkg" | "input")
            && self.tokens.get(self.i + 1).is_some_and(|t| t.text == "::")
        {
            let mut path = vec![self.name(NameRole::namespace_head(self.cur().text))?];
            while self.take("::") {
                let role = if self.tokens.get(self.i + 1).is_some_and(|t| t.text == "::") {
                    NameRole::Namespace
                } else {
                    NameRole::Type
                };
                path.push(self.name(role)?);
            }
            Form::ModuleRef(path)
        } else if self.is_lambda_head() {
            self.lambda(constructor, false)?
        } else if self.take("(") {
            let e = self.expr()?;
            self.expect(")")?;
            e.form
        } else if self.take("{") {
            self.record(None, false)?
        } else if self.take("match") {
            self.match_expression()?
        } else if self.take("[") {
            Form::List(self.list_items()?)
        } else if self.take("let") {
            let mut bindings = Vec::new();
            let mut names = BTreeSet::new();
            while !self.take("in") {
                let span = self.cur().span.clone();
                let name = self.name(NameRole::Variable)?;
                if !names.insert(name.clone()) {
                    return Err(Error::at(span, format!("duplicate let binding {name}")));
                }
                self.expect("=")?;
                let value = self.expr()?;
                if matches!(value.form, Form::Lambda(..)) {
                    (self.mark)(span.start, NameRole::Function);
                }
                bindings.push((AttributeKey { name, span }, value));
                self.expect(";")?;
            }
            Form::Let(bindings, Box::new(self.expression(constructor)?))
        } else if self.take("if") {
            let cond = self.expr()?;
            self.expect("then")?;
            let yes = self.expr()?;
            self.expect("else")?;
            Form::If(
                Box::new(cond),
                Box::new(yes),
                Box::new(self.expression(constructor)?),
            )
        } else if self.take("import") {
            match self.cur().kind {
                Kind::Path => Form::Import(self.bump().text.into()),
                Kind::Lookup => Form::ImportLookup(Box::new(self.lookup())),
                _ => return Err(self.error("expected a relative import path or <search/path>")),
            }
        } else if self.take("true") {
            Form::Bool(true)
        } else if self.take("false") {
            Form::Bool(false)
        } else {
            match self.cur().kind {
                Kind::Number => {
                    let t = self.bump();
                    if t.text.contains(['.', 'e', 'E']) {
                        let n: f64 = t
                            .text
                            .parse()
                            .map_err(|_| Error::at(t.span.clone(), "invalid float"))?;
                        if !n.is_finite() {
                            return Err(Error::at(t.span, "float out of range"));
                        }
                        Form::Float(n)
                    } else {
                        Form::Int(
                            t.text
                                .parse()
                                .map_err(|_| Error::at(t.span, "integer out of range"))?,
                        )
                    }
                }
                Kind::StringStart => self.template()?,
                Kind::String => Form::String(decode(&self.bump())?),
                Kind::Lookup => self.lookup().form,
                Kind::Path => Form::Path(self.bump().text.into()),
                Kind::Word
                    if constructor
                        && self.tokens.get(self.i + 1).is_some_and(|t| t.text == "{") =>
                {
                    let key = self.named_key(NameRole::Type)?;
                    self.expect("{")?;
                    self.record(Some(key), false)?
                }
                Kind::Word => Form::Var(self.name(NameRole::Variable)?),
                _ => return Err(self.error("expected an expression")),
            }
        };
        Ok(Expr {
            span: start..self.tokens[self.i - 1].span.end,
            form,
        })
    }
}
