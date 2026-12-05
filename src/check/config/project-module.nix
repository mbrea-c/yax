# View a selected import graph in the current family evaluation. The original
# module key deduplicates settings shared with ordinary imports. Each projection
# also has a key so diamonds and repeated ancestor requests traverse it once.
families:
let
  project = family: local: native:
    args@{ config, ... }:
    let
      supplied = builtins.mapAttrs
        (name: _: args.${name} or config._module.args.${name})
        (builtins.functionArgs native);
      spec = native (args // supplied // { "yax/families" = families; });
      settings = { inherit (spec) options config; imports = spec.foreign; }
        // (if spec ? key then { inherit (spec) key; } else {});
    in {
      imports = map (project family local) spec.native
        ++ (spec.slots.${family} or [])
        ++ (if local then [ settings ] else []);
    } // (if spec ? key then {
      key = spec.key + (if local then ":entry:" else ":ancestor:") + family;
    } else {});
in project
