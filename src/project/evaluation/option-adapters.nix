# Each type name carries the package instances that supplied a contract for it.
# A diamond shares one declaration. Independent declarations need a local choice.
root: packages:
let
  registries = builtins.mapAttrs (owner: package:
    builtins.zipAttrsWith (_: defs: builtins.foldl' (a: b: a // b) {} defs)
      (map (id: registries.${id}) package.inputs)
    // builtins.mapAttrs (_: adapter: { ${owner} = adapter; }) package.local
  ) packages;
in builtins.mapAttrs (name: definitions:
  let owners = builtins.attrNames definitions;
  in if builtins.length owners == 1 then definitions.${builtins.head owners}
     else throw ("conflicting option type adapters for " + name + " from " +
       builtins.concatStringsSep ", " owners + "; define it in package.optionTypes to select a contract")
) registries.${root}
