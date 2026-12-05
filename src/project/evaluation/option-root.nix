# Nix matches declared option namespaces before considering freeform keys.
options: declared: key:
let
  nameOf = t: t.functor.name or t.name;
  anything = { name = "anything"; check = _: true; };
  # Select one field of the type that merges the entire freeform attribute set.
  element = t:
    if builtins.elem t.name [ "attrsOf" "lazyAttrsOf" ] then t.nestedTypes.elemType
    else if builtins.elem (nameOf t) [ "attrs" "anything" "raw" ] then anything
    else if builtins.elem (nameOf t) [ "unique" "nullOr" ] then element t.nestedTypes.elemType
    else if nameOf t == "either" then
      let left = element t.nestedTypes.left; right = element t.nestedTypes.right;
      in if left == null then right else if right == null then left else {
        name = "either"; nestedTypes = { inherit left right; };
        check = v: left.check v || right.check v;
      }
    else if builtins.elem (nameOf t) [ "bool" "int" "float" "str" "path" "listOf" "enum" "package" ] then null
    else anything;
  free = options._module.freeformType.value or null;
  item = element free;
  known = options.${key};
in if builtins.hasAttr key options then
  if free != null && item != null && builtins.isAttrs known && (known._type or "") != "option"
  then known // { _module = (known._module or {}) // { freeformType.value = item; }; }
  else known
else if free == null || builtins.elem key declared then null
else if item == null then throw "cannot inspect the element type of freeform option type ${free.name}"
else { _type = "option"; freeform = true; type = item; }
