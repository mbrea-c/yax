# Inspect declared types only. In particular, never force an option's value.
{ options, requests }:
let
  get = path: tree: builtins.foldl' (node: key:
    if builtins.isAttrs node && !(node._type or "" == "option")
    then node.${key} or null else null) tree path;
  describe = t:
    let elem = t.nestedTypes.elemType or null;
        name = t.functor.name or t.name;
    in if builtins.elem t.name [ "attrsOf" "lazyAttrsOf" ] && elem != null then
      if elem.name == "submodule" then "keyedModule" else { Attrs = describe elem; }
    else if t.name == "listOf" && elem != null then { List = describe elem; }
    else if t.name == "submodule" then "submodule"
    else if builtins.elem name [ "str" "lines" "separatedString" "nonEmptyStr" ] then "String"
    else if name == "bool" then "Bool"
    else if name == "int" then "Int"
    else if name == "float" then "Float"
    else if name == "path" then "Path"
    else if builtins.elem name [ "anything" "raw" "unspecified" ] then "Dyn"
    else if name == "enum" && t.functor.payload ? values && builtins.all builtins.isString t.functor.payload.values then "String"
    else { opaque = name; };
  inputs = t:
    if (t.functor.name or t.name) == "either" then inputs t.nestedTypes.left ++ inputs t.nestedTypes.right
    else [ (describe t) ];
in map (path: let option = get path options; in
  if option == null || (option._type or "") != "option" then null else
    { inherit path; type = describe option.type; writes = inputs option.type; apply = option ? apply; }
) requests
