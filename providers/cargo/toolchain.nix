args@{ lock, ... }:
let pkgs = if args.pkgs != null then args.pkgs else import ./pkgs.nix args;
in
if lock.channel == "" then pkgs.symlinkJoin {
  name = "rust-toolchain-${lock.version}";
  paths = [ pkgs.rustc pkgs.cargo ];
  passthru = {
    inherit (pkgs.rustc) version targetPlatforms badTargetPlatforms;
    inherit (pkgs) rustPlatform;
  };
} else
let
  overlay = import (builtins.fetchTree lock.source).outPath;
  rust = (pkgs.extend overlay).rust-bin;
  build = rust.fromRustupToolchain {
    inherit (lock) channel profile components targets;
  };
in build
