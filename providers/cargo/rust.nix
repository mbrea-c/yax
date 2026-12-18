args@{ spec, ... }:
let
  pkgs = import ./pkgs.nix args;
  facts = import ./select.nix {
    inherit pkgs;
    channel = spec.version;
    inherit (spec) components targets;
  };
in pkgs.writeText "rust-selection.json" (builtins.toJSON { inherit facts; })
