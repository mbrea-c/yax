# sourceParams belongs to the selected module. A contribution lifted from a
# child into its parent receives targetParams from that parent's inventory row.
families: sourceParams: targetParams: family: local:
let
  project = value: args@{ config, ... }:
    let
      native = if builtins.isAttrs value && value._type or null == "yax-family-module"
        then value.__yaxBind sourceParams else value;
      supplied = builtins.mapAttrs
        (name: _: args.${name} or config._module.args.${name})
        (builtins.functionArgs native);
      spec = native (args // supplied // { "yax/families" = families; });
      settings = { inherit (spec) options config; imports = map (e: e.value) (builtins.filter (e: !e.native) spec.edges); }
        // builtins.intersectAttrs { key = null; freeformType = null; } spec;
    in if family == null then settings // {
      imports = map (e: if e.native then project e.value else e.value) spec.edges;
    }
    else {
      imports = map (e: project e.value) (builtins.filter (e: e.native) spec.edges)
        ++ map (slot: slot targetParams) (spec.slots.${family} or [])
        ++ (if local then [ settings ] else []);
    } // (if spec ? key then {
      key = spec.key + (if local then ":entry:" else ":ancestor:") + family;
    } else {});
in project
