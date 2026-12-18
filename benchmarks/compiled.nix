# Same compiler and source as the provider's recursive and ordinary builds.
{ source }:
let
  pkgs = import (builtins.fetchTree
    (builtins.fromJSON (builtins.readFile ../flake.lock)).nodes.nixpkgs.locked).outPath {
    system = builtins.currentSystem;
  };
  crane = (import (builtins.fetchTree {
    type = "github";
    owner = "ipetkov";
    repo = "crane";
    rev = "d998cece3aa3e1b6bbb405f361af53b7e3682406";
    narHash = "sha256-u1XjFo2JhkMnUTMTEdR1GiI5LOnFJf24fobt1D9U9OQ=";
  }).outPath) { inherit pkgs; };
  args = {
    pname = "cache-test";
    version = "0.1.0";
    src = /. + source;
    cargoExtraArgs = "--locked -p cache-test --bin cache-test";
  };
in crane.buildPackage (args // { cargoArtifacts = crane.buildDepsOnly args; })
