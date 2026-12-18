{ lock, ctx }:
let
  dir = builtins.dirOf lock.manifest;
  root = if dir == "." then ctx.source else ctx.source + "/${dir}";
  nativeLock = root + "/Cargo.lock";
  generated = !(builtins.pathExists nativeLock);
  lockFile = if generated then builtins.toFile "Cargo.lock" ctx.lockFiles.cargo else nativeLock;
  forSystem = overrides: system: pkgs:
    let
      inherit (pkgs) lib;
      toolchain = if ctx.deps ? toolchain then ctx.deps.toolchain.bySystem.${system}
                  else import ./toolchain.nix { inherit pkgs; lock = lock.toolchain; };
      platform = if lock.toolchain.channel == "" then pkgs.rustPlatform
                 else toolchain.rustPlatform or (pkgs.makeRustPlatform {
                   cargo = toolchain;
                   rustc = toolchain // {
                     version = lock.toolchain.version;
                     targetPlatforms = toolchain.targetPlatforms or pkgs.rustc.targetPlatforms;
                     badTargetPlatforms = toolchain.badTargetPlatforms or [];
                   };
                 });
      build = bin: features:
        let
          flags = [ "-p" lock.package "--bin" bin ]
            ++ (if features == [] then [] else [ "--features" (builtins.concatStringsSep "," features) ]);
          options = overrides pkgs;
          extra = builtins.removeAttrs options [ "yaxCrateCache" ];
          configure = attrs: if options.yaxCrateCache or false
            then import ./cache.nix { inherit pkgs attrs; } else attrs;
          invalid = builtins.filter (k: builtins.hasAttr k extra) [
            "src" "cargoLock" "cargoDeps" "cargoHash" "cargo" "rustc" "cargoBuildFlags"
          ];
        in if invalid != [] then throw "withOverrides cannot change locked inputs: ${builtins.concatStringsSep ", " invalid}"
           else platform.buildRustPackage (configure ({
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
             cargoLock = { inherit lockFile; };
             cargoBuildFlags = flags;
             cargoTestFlags = flags;
             meta.mainProgram = bin;
           } // extra // (if generated then {
             postPatch = "cp ${lockFile} Cargo.lock\n" + (extra.postPatch or "");
           } else {})));
    in { inherit toolchain; bin = builtins.mapAttrs build lock.bins; };
  make = overrides: {
    bySystem = builtins.mapAttrs (forSystem overrides) ctx.pkgsBySystem;
    configure = f: make (pkgs: overrides pkgs // f pkgs);
  };
in make (_: {})
