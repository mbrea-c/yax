# Enable only on the selected variant. The other variants have no Nix CLI,
# Python or recursive builder dependency.
{ pkgs, attrs }:
let
  inherit (pkgs) lib;
  wrapper = pkgs.writeShellScript "yax-rustc" ''
    exec ${pkgs.python3}/bin/python3 -I ${./compiler.py} \
      ${pkgs.nix}/bin/nix ${./crate.nix} ${pkgs.stdenv.buildPlatform.system} "$@"
  '';
  env = attrs.env or {};
  conflict = name: builtins.hasAttr name env || builtins.hasAttr name attrs;
in
if !pkgs.stdenv.buildPlatform.isLinux then
  throw "withCrateCache needs a Linux builder with recursive-nix"
else if builtins.any conflict [ "RUSTC_WRAPPER" "RUSTC_WORKSPACE_WRAPPER" ] then
  throw "withCrateCache cannot compose another Rust compiler wrapper"
else attrs // {
  requiredSystemFeatures = lib.unique ((attrs.requiredSystemFeatures or []) ++ [ "recursive-nix" ]);
  env = env // { RUSTC_WRAPPER = wrapper; CARGO_INCREMENTAL = "0"; };
}
