{ pkgs, lock, ctx, bin, features }:
let
  inherit (pkgs) lib;
  dir = builtins.dirOf lock.manifest;
  root = if dir == "." then ctx.source else ctx.source + "/${dir}";
  flags = [ "-p" lock.package "--bin" bin ]
    ++ (if features == [] then [] else [ "--features" (builtins.concatStringsSep "," features) ]);
in
pkgs.rustPlatform.buildRustPackage {
  pname = bin;
  version = lock.version;
  src = lib.cleanSourceWith {
    name = "source";
    src = root;
    filter = path: type:
      let base = baseNameOf path; in
      !(builtins.elem base [ "target" ".git" "yax.lock" "yax-packages" ])
      && !(lib.hasSuffix ".yax-methods.nix" base);
  };
  cargoLock.lockFile = root + "/Cargo.lock";
  cargoBuildFlags = flags;
  cargoTestFlags = flags;
  meta.mainProgram = bin;
}
