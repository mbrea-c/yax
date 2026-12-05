# Ask only about the declarations, literals and package attributes used in source.
{ options, requests, literals ? [], packagePaths ? [], arguments ? [], declared ? [], adapters ? {}, optionRoot }:
let
  root = optionRoot options declared;
  get = path: builtins.foldl' (node: key:
    if builtins.isAttrs node && !(node._type or "" == "option")
    then optionRoot node [] key else null) (root (builtins.head path)) (builtins.tail path);
  nameOf = t: t.functor.name or t.name;
  coerces = t: t ? nestedTypes.coercedType && t ? nestedTypes.finalType;
  branches = writes: t: if writes && coerces t then branches writes t.nestedTypes.coercedType ++ branches writes t.nestedTypes.finalType
    else if nameOf t == "either"
    then branches writes t.nestedTypes.left ++ branches writes t.nestedTypes.right else [ t ];
  # Recursive Nix types have no serializable identity. Unfold containers
  # along the shapes used by the program. Keep simple unobserved types
  # precise, and defer a repeated container until more of it is needed.
  describe = writes: demand: seen: branching: t:
    let elem = t.nestedTypes.elemType or null;
        name = nameOf t;
        same = describe writes demand seen branching;
        child = kind:
          let step = [ kind elem.name ];
              recursiveShape = builtins.elem (nameOf elem) [ "attrsWith" "attrsOf" "lazyAttrsOf" "listOf" "either" "nullOr" "unique" ];
              # Linear container chains are cheap to inspect in full. Bound
              # unobserved unary cycles too (e.g. t = attrsOf t).
              bound = branching || builtins.length seen >= 32;
          in if bound && recursiveShape && !(builtins.hasAttr kind demand) && builtins.elem step seen then "Uninspected"
             else describe writes (demand.${kind} or {}) ([step] ++ seen) branching elem;
    in if builtins.elem t.name [ "attrsOf" "lazyAttrsOf" ] && elem != null then
      if elem.name == "submodule" && seen == [] && !branching && !(demand.data or false) then "keyedModule" else { Attrs = child "attrs"; }
    else if t.name == "listOf" && elem != null then { List = child "list"; }
    else if name == "unique" && elem != null then same elem
    else if name == "nullOr" && elem != null then { Union = [ "Unit" (describe writes demand seen true elem) ]; }
    else if name == "attrs" then { Attrs = "Dyn"; }
    else if !writes && coerces t then same t.nestedTypes.finalType
    else if name == "either" || coerces t then {
      Union = builtins.foldl' (xs: x: if builtins.elem x xs then xs else xs ++ [ x ]) [] (map (describe writes demand seen true) (branches writes t));
    }
    else if t.name == "submodule" && (seen != [] || branching) then
      let fields = demand.fields or {};
          tree = t.getSubOptions [];
          record = options: wanted: builtins.listToAttrs (builtins.concatMap (k:
            let o = optionRoot options [] k; d = wanted.${k};
            in if o == null then [] else [{name = k; value =
              if (o._type or "") == "option" then describe writes d seen branching o.type
              else { moduleFields = record o (d.fields or {}); };}]) (builtins.attrNames wanted));
      in { moduleFields = record tree fields; }
    else if t.name == "submodule" then "submodule"
    else if builtins.elem name [ "str" "lines" "separatedString" "nonEmptyStr" "singleLineStr" "strMatching" ] then "String"
    else if name == "bool" then "Bool"
    else if name == "int" then "Int"
    else if name == "float" then "Float"
    else if name == "path" then "Path"
    else if name == "package" then "Package"
    else if name == "functionTo" then { Function = [ "Dyn" (same t.nestedTypes.elemType) ]; }
    else if builtins.elem name [ "anything" "raw" "unspecified" ] then "Dyn"
    else if name == "enum" && t.functor.payload ? values then
      let kind = v: if builtins.isAttrs v then { Record = builtins.mapAttrs (_: kind) v; }
            else if builtins.isList v then { List = { Union = map kind v; }; }
            else { string = "String"; bool = "Bool"; int = "Int"; float = "Float"; null = "Unit"; }.${builtins.typeOf v} or {opaque="enum";};
          kinds = builtins.foldl' (xs: v: let x = kind v; in if builtins.elem x xs then xs else xs ++ [x]) [] t.functor.payload.values;
      in if builtins.length kinds == 1 then builtins.head kinds else { Union = kinds; }
    else if builtins.hasAttr name adapters then same (adapters.${name} t)
    else { opaque = name; };
  # Check the exact upstream predicate for string literals, including members
  # of lists and dictionaries. Ordinary type mismatches are diagnosed by Yax.
  valid = t: tail: v:
    if builtins.hasAttr (nameOf t) adapters then valid (adapters.${nameOf t} t) tail v
    else if nameOf t == "unique" || (nameOf t == "nullOr" && v != null) then valid t.nestedTypes.elemType tail v
    else if (nameOf t == "either" || coerces t) then builtins.any (b:
      (tail != [] || b.check v) && valid b tail v) (branches true t)
    else if tail != [] then
      if (t.name == "listOf" && builtins.isInt (builtins.head tail))
        || (builtins.elem t.name [ "attrsOf" "lazyAttrsOf" ] && builtins.isString (builtins.head tail))
      then valid t.nestedTypes.elemType (builtins.tail tail) v
      else builtins.elem t.name [ "submodule" "attrs" "anything" "raw" "unspecified" ]
    else if nameOf t == "package" && builtins.isString v then t.check v
    else if builtins.elem (nameOf t) [ "strMatching" "singleLineStr" "enum" ] && builtins.isString v then t.check v
    else true;
  validate = tree: path: literal:
    if tree == null then true else if (tree._type or "") == "option" then valid tree.type (path ++ literal.steps) literal.value
    else if path == [] then true
    else validate (optionRoot tree [] (builtins.head path)) (builtins.tail path) literal;
  inspectPackage = path:
    let lookup = builtins.foldl' (node: key:
          if node.found && builtins.isAttrs node.value && builtins.hasAttr key node.value
          then { found = true; value = node.value.${key}; } else { found = false; }
        ) { found = true; value = packageScope.pkgs; } path;
        v = lookup.value;
        kind = builtins.typeOf v;
        types = { int = "Int"; float = "Float"; bool = "Bool"; string = "String"; path = "Path";
          set = { Attrs = "Dyn"; }; list = { List = "Dyn"; }; lambda = { Function = [ "Dyn" "Dyn" ]; }; null = "Unit"; };
    in { inherit path; type = if !lookup.found then null else if packageScope.isPackage v then "Package" else if builtins.isAttrs v && v ? __functor then {Function=["Dyn" "Dyn"];} else types.${kind}; };
  packageScope = options.__yaxPackageScope.default;
in {
  paths = map (request: let inherit (request) path demand; option = get path; reflect = describe false demand [] false; input = describe true demand [] false; in
    if option == null then null else if (option._type or "") != "option" then {inherit path; namespace = true;} else
      { inherit path; freeform = option.freeform or false;
        type = reflect option.type; writeType = input option.type; writes = map input (branches true option.type); apply = option ? apply;
        pattern = if nameOf option.type == "strMatching" then option.type.functor.payload.pattern or null else null; }
  ) requests;
  invalid = builtins.filter (i: let l = builtins.elemAt literals i; in l.path != [] && !(validate (root (builtins.head l.path)) (builtins.tail l.path) l.literal))
    (builtins.genList (i: i) (builtins.length literals));
  packages = map inspectPackage packagePaths;
  args = builtins.filter (name:
    builtins.hasAttr name (options._module.specialArgs.value or {}) ||
    builtins.hasAttr name (options._module.args.value or {})) arguments;
}
