# The language-level Package contract mirrors nixpkgs' types.package.check.
v:
let
  attrs = builtins.isAttrs v;
  stringLike = builtins.isString v || builtins.isPath v || (attrs && (v ? outPath || v ? __toString));
  path = toString v;
in
(attrs && (v.type or null) == "derivation") ||
(stringLike && builtins.substring 0 1 path == "/" &&
  (builtins.dirOf path == builtins.storeDir || builtins.match "/[0-9a-z]{52}" path != null))
