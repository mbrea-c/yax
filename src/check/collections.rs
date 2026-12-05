use super::*;

fn list(item: Type) -> Type {
    Type::List(Box::new(item))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Receiver {
    Any,
    Additive,
    List,
    Attrs,
    String,
    PathLike,
    Stringable,
    Json,
}

impl Receiver {
    fn accepts(self, ty: &Type) -> bool {
        match self {
            Self::Any => true,
            Self::Additive => addition_cases(ty).is_some(),
            Self::List => matches!(ty, Type::List(_)),
            Self::Attrs => matches!(ty, Type::Record(_) | Type::Attrs(_)),
            Self::String => *ty == Type::String,
            Self::PathLike => matches!(ty, Type::String | Type::Path),
            Self::Stringable => {
                matches!(
                    ty,
                    Type::Unit | Type::Int | Type::Float | Type::Bool | Type::List(_)
                ) || interpolatable(ty)
            }
            Self::Json => matches!(
                ty,
                Type::Json
                    | Type::Unit
                    | Type::Bool
                    | Type::Int
                    | Type::Float
                    | Type::String
                    | Type::Path
                    | Type::List(_)
                    | Type::Record(_)
                    | Type::Attrs(_)
            ),
        }
    }

    fn nix_test(self) -> &'static str {
        match self {
            Self::Any => "true",
            Self::Additive => {
                "(builtins.isInt obj || builtins.isFloat obj || builtins.isString obj || builtins.isPath obj)"
            }
            Self::List => "builtins.isList obj",
            Self::Attrs => "builtins.isAttrs obj",
            Self::String => "builtins.isString obj",
            Self::PathLike => "(builtins.isString obj || builtins.isPath obj)",
            Self::Stringable => {
                "(!builtins.isFunction obj && (!builtins.isAttrs obj || obj ? outPath || obj ? __toString))"
            }
            Self::Json => "(!builtins.isFunction obj)",
        }
    }
}

struct Builtin {
    name: &'static str,
    receiver: Receiver,
    implementation: &'static str,
}

const fn method(name: &'static str, receiver: Receiver, implementation: &'static str) -> Builtin {
    Builtin {
        name,
        receiver,
        implementation,
    }
}

const METHODS: &[Builtin] = &[
    method("add", Receiver::Additive, "a: b: a + b"),
    method("append", Receiver::List, "a: b: a ++ b"),
    method("equal", Receiver::Any, "a: b: a == b"),
    method("different", Receiver::Any, "a: b: a != b"),
    method("map", Receiver::List, "xs: f: builtins.map f xs"),
    method("filter", Receiver::List, "xs: f: builtins.filter f xs"),
    method("any", Receiver::List, "xs: f: builtins.any f xs"),
    method("all", Receiver::List, "xs: f: builtins.all f xs"),
    method("length", Receiver::List, "xs: _: builtins.length xs"),
    method(
        "fold",
        Receiver::List,
        "xs: initial: step: builtins.foldl' step initial xs",
    ),
    method("toAttrs", Receiver::List, "xs: _: builtins.listToAttrs xs"),
    method(
        "keys",
        Receiver::Attrs,
        "attrs: _: builtins.attrNames attrs",
    ),
    method(
        "values",
        Receiver::Attrs,
        "attrs: _: builtins.attrValues attrs",
    ),
    method(
        "mapAttrs",
        Receiver::Attrs,
        "attrs: f: builtins.mapAttrs f attrs",
    ),
    method(
        "readFile",
        Receiver::PathLike,
        "path: _: builtins.readFile path",
    ),
    method(
        "readDir",
        Receiver::PathLike,
        "path: _: builtins.readDir path",
    ),
    method(
        "baseNameOf",
        Receiver::PathLike,
        "path: _: builtins.baseNameOf path",
    ),
    method(
        "replaceStrings",
        Receiver::String,
        "s: from: to: builtins.replaceStrings from to s",
    ),
    method("fromJSON", Receiver::String, "s: _: builtins.fromJSON s"),
    method(
        "toString",
        Receiver::Stringable,
        "x: _: builtins.toString x",
    ),
    method("toJSON", Receiver::Json, "x: _: builtins.toJSON x"),
];

fn builtin(name: &str) -> Option<&'static Builtin> {
    METHODS.iter().find(|m| m.name == name)
}

pub(crate) fn method_names(ty: &Type) -> impl Iterator<Item = &'static str> + '_ {
    METHODS
        .iter()
        .filter(move |m| {
            m.receiver.accepts(ty)
                && (m.name != "toAttrs" || matches!(ty, Type::List(t) if accepts(&entry_type(), t)))
        })
        .map(|m| m.name)
}

fn entry_type() -> Type {
    Type::Record(BTreeMap::from([
        ("name".into(), Type::String),
        ("value".into(), Type::Dyn),
    ]))
}

// Manifest discovery and code checked as Dyn must dispatch identically.
pub(crate) fn dynamic_method(receiver: &str, name: &str, access: MethodAccess) -> String {
    let attr = quote(name);
    let method = if let Some(b) = builtin(name) {
        format!(
            "if builtins.isAttrs obj && obj ? __methods.{attr} then obj.__methods.{attr} else if {} then ({}) else throw {}",
            b.receiver.nix_test(),
            b.implementation,
            quote(&format!("unknown method {name}"))
        )
    } else {
        format!("obj.__methods.{attr}")
    };
    let applied = if access == MethodAccess::Bound {
        "method obj"
    } else {
        "method"
    };
    format!("(let obj = {receiver}; method = {method}; in {applied})")
}

pub(super) fn select(
    receiver: &Type,
    exact_keys: bool,
    code: &str,
    key: &AttributeKey,
    access: MethodAccess,
) -> Result<Option<(Type, String)>> {
    let name = key.name.as_str();
    let Some(b) = builtin(name) else {
        return Ok(None);
    };
    let result = Type::Param("U#builtin".into());
    if *receiver == Type::Dyn {
        return Ok(Some((Type::Dyn, dynamic_method(code, name, access))));
    }
    if !b.receiver.accepts(receiver) {
        return Ok(None);
    }
    if let Type::Record(fields) = receiver
        && (matches!(fields.get("__methods"), Some(Type::Dyn))
            || matches!(fields.get("__methods"),Some(Type::Record(ms)) if ms.contains_key(name)))
    {
        return Ok(None);
    }
    let bound = match (b.receiver, receiver) {
        (Receiver::Any, _) => function(Type::Dyn, Type::Bool),
        (Receiver::Additive, ty) => Type::Overload(addition_cases(ty).unwrap().into()),
        (Receiver::List, Type::List(t)) => {
            let predicate = function(*t.clone(), Type::Bool);
            match name {
                "append" => function(receiver.clone(), receiver.clone()),
                "map" => function(function(*t.clone(), result.clone()), list(result)),
                "filter" => function(predicate, receiver.clone()),
                "any" | "all" => function(predicate, Type::Bool),
                "fold" => function(
                    result.clone(),
                    function(
                        function(result.clone(), function(*t.clone(), result.clone())),
                        result,
                    ),
                ),
                "toAttrs" => {
                    if !accepts(&entry_type(), t) {
                        return Err(Error::at(
                            key.span.clone(),
                            format!(
                                "toAttrs expects entries with name: String and value, found {t}"
                            ),
                        ));
                    }
                    let value = selected_field(t, Some("value"), &key.span)?;
                    function(Type::Unit, Type::Attrs(Box::new(value)))
                }
                "length" => function(Type::Unit, Type::Int),
                _ => unreachable!(),
            }
        }
        (Receiver::Attrs, Type::Attrs(item)) => match name {
            "keys" => function(Type::Unit, list(Type::String)),
            "values" => function(Type::Unit, list(*item.clone())),
            "mapAttrs" => function(
                function(Type::String, function(*item.clone(), result.clone())),
                Type::Attrs(Box::new(result.clone())),
            ),
            _ => unreachable!(),
        },
        (Receiver::Attrs, Type::Record(fields)) => {
            let value = fields
                .values()
                .next()
                .filter(|t| {
                    exact_keys && access == MethodAccess::Bound && fields.values().all(|v| v == *t)
                })
                .cloned()
                .unwrap_or(Type::Dyn);
            match name {
                "keys" => function(Type::Unit, list(Type::String)),
                "values" => function(Type::Unit, list(value)),
                "mapAttrs" => function(function(Type::String, function(value, result.clone())), {
                    let mapped = fields.keys().map(|k| (k.clone(), result.clone())).collect();
                    if exact_keys && access == MethodAccess::Bound {
                        Type::Record(mapped)
                    } else {
                        Type::OpenRecord(mapped)
                    }
                }),
                _ => unreachable!(),
            }
        }
        (Receiver::String, _) if name == "replaceStrings" => function(
            list(Type::String),
            function(list(Type::String), Type::String),
        ),
        (Receiver::String, _) => function(Type::Unit, Type::Dyn),
        (Receiver::PathLike, _) if name == "readDir" => {
            function(Type::Unit, Type::Attrs(Box::new(Type::String)))
        }
        (Receiver::PathLike | Receiver::Stringable | Receiver::Json, _) => {
            function(Type::Unit, Type::String)
        }
        _ => unreachable!(),
    };
    let (sig, nix) = if access == MethodAccess::Bound {
        (bound, format!("(({}) {code})", b.implementation))
    } else {
        (
            function(receiver.clone(), bound),
            format!("({})", b.implementation),
        )
    };
    let sig = if matches!(name, "map" | "fold" | "mapAttrs") {
        generics::poly(&["U#builtin".into()], sig)
    } else {
        sig
    };
    // An open structural view can hide extra values and explicit methods.
    // Dispatch against the actual attrset and enforce the advertised contract.
    let nix = if matches!(receiver, Type::Record(_) | Type::Attrs(_)) {
        guard(&dynamic_method(code, name, access), &sig, name)
    } else if matches!(name, "append" | "add") {
        guard(&nix, &sig, name)
    } else {
        nix
    };
    Ok(Some((sig, nix)))
}
