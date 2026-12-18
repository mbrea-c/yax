{
  description = "A typed configuration language and language server for Nix";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      forSystems = lib.genAttrs [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ];
      manifest = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package;
    in {
      packages = forSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          package = pkgs.rustPlatform.buildRustPackage {
            pname = manifest.name;
            inherit (manifest) version;
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./tests ./examples ./providers ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            postInstall = ''
              mkdir -p "$out/share/yax/std"
              cp src/stdlib/*.yax "$out/share/yax/std/"
            '';
            nativeCheckInputs = [ pkgs.nix pkgs.git ];
            # Run the integration suite with "nix develop -c cargo test".
            # A nested, empty test store cannot fetch or build its own toolchains.
            checkFlags = [ "--skip=nix_builds::" ];
            preCheck = ''
              export NIX_REMOTE="local?root=$TMPDIR/test-store"
              export NIX_CONFIG="experimental-features = nix-command flakes
            flake-registry ="
              export XDG_CACHE_HOME="$TMPDIR/cache"
              nix-store --init
            '';
            meta.mainProgram = "yax";
          };
        in {
          default = package;
          yax = package;
          tree-sitter-yax = pkgs.tree-sitter.buildGrammar {
            language = "yax";
            inherit (manifest) version;
            src = ./tree-sitter-yax;
            generate = true;
            doCheck = true;
            checkPhase = ''
              runHook preCheck
              export XDG_CACHE_HOME="$TMPDIR/cache"
              tree-sitter test
              runHook postCheck
            '';
          };
        });

      checks = forSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          packages = self.packages.${system};
          grammarPlugin = pkgs.neovimUtils.grammarToPlugin packages.tree-sitter-yax;
        in {
          inherit (packages) yax tree-sitter-yax;
          lsp-performance = let
            source = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [ ./benchmarks/lsp.py ./tests/fixtures/row-parameters.yax ];
            };
          in pkgs.runCommand "check-yax-lsp-performance" { nativeBuildInputs = [ pkgs.nix ]; } ''
            export HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR/cache" NIX_REMOTE="local?root=$TMPDIR/test-store"
            nix-store --init
            ${pkgs.python3}/bin/python3 ${source}/benchmarks/lsp.py ${packages.yax}/bin/yax
            touch "$out"
          '';
          fleet-module = pkgs.runCommand "check-yax-fleet-module" {
            nativeBuildInputs = [ packages.yax pkgs.nix pkgs.git ];
          } ''
            export HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR/cache"
            export NIX_REMOTE="local?root=$TMPDIR/test-store"
            nix-store --init
            yax export ${./examples/fleet} -o "$TMPDIR/service"
            nix --extra-experimental-features 'nix-command flakes' eval --offline --impure --expr '
              let
                pkgs = import ${nixpkgs} { system = "${system}"; };
                fleet = builtins.getFlake ("path:" + builtins.getEnv "TMPDIR" + "/service");
              in import ${./tests/fleet-module.nix} { inherit pkgs; service = fleet.nixosModules.service; }
            ' > "$out"
          '';
          distributed-modules = pkgs.runCommand "check-yax-distributed-modules" {
            nativeBuildInputs = [ packages.yax pkgs.nix pkgs.git ];
          } ''
            export HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR/cache"
            export NIX_REMOTE="local?root=$TMPDIR/test-store"
            nix-store --init
            yax export ${./examples/modules} -o "$TMPDIR/example"
            cp ${./tests/fixtures/module-policies.yax} "$TMPDIR/policies.yax"
            yax compile "$TMPDIR/policies.yax"
            cp ${./tests/fixtures/families.yax} "$TMPDIR/families.yax"
            yax compile "$TMPDIR/families.yax"
            cp ${./tests/fixtures/freeform.yax} "$TMPDIR/freeform.yax"
            yax compile "$TMPDIR/freeform.yax"
            cp ${./tests/fixtures/family-args.yax} "$TMPDIR/family-args.yax"
            yax compile "$TMPDIR/family-args.yax"
            cp ${./tests/fixtures/routed-arguments.yax} "$TMPDIR/routed-arguments.yax"
            yax compile "$TMPDIR/routed-arguments.yax"
            cp ${./tests/fixtures/entrypoints.yax} "$TMPDIR/entrypoints.yax"
            yax compile "$TMPDIR/entrypoints.yax"
            cp ${./tests/fixtures/row-parameters.yax} "$TMPDIR/rows.yax"
            yax compile "$TMPDIR/rows.yax"
            cp ${./tests/fixtures/split-families.yax} "$TMPDIR/split.yax"
            yax compile "$TMPDIR/split.yax"
            nix --extra-experimental-features 'nix-command flakes' eval --offline --impure --expr '
              let
                lib = import ${nixpkgs}/lib;
                example = builtins.getFlake ("path:" + builtins.getEnv "TMPDIR" + "/example");
                evaluated = lib.evalModules { modules = [ example.nixosModules.default ]; };
                policies = lib.evalModules { modules = [ (import (builtins.getEnv "TMPDIR" + "/policies.nix")) ]; };
                fleet = inventory: (lib.evalModules { modules = [
                  (import (builtins.getEnv "TMPDIR" + "/families.nix"))
                  { inherit inventory; }
                ]; }).config.systems;
                freeform = (lib.evalModules {
                  specialArgs.pkgs = import ${nixpkgs} { system = "${system}"; };
                  modules = [ (import (builtins.getEnv "TMPDIR" + "/freeform.nix")) ];
                }).config;
                routedArgs = (lib.evalModules {
                  specialArgs.profilePrefix = "user:";
                  modules = [ (import (builtins.getEnv "TMPDIR" + "/routed-arguments.nix")) ];
                }).config.homes;
                separateArgs = (lib.evalModules { modules = [ (import (builtins.getEnv "TMPDIR" + "/family-args.nix")) ]; }).config.homes;
                selected = (lib.evalModules { modules = [
                  (import (builtins.getEnv "TMPDIR" + "/entrypoints.nix"))
                  { systems.nixframe.homes.manuel = { config, lib, ... }: {
                    options.familyParamsLeaked = lib.mkOption { type = lib.types.bool; };
                    config.familyParamsLeaked = config._module.args ? host || config._module.args ? user;
                  }; }
                ]; }).config.systems;
                duplicate = (lib.evalModules { modules = [
                  (import (builtins.getEnv "TMPDIR" + "/rows.nix"))
                  { inventory = [ { name = "desktop"; users = []; } ]; }
                ]; }).config.systems;
                split = (lib.evalModules { modules = [ (import (builtins.getEnv "TMPDIR" + "/split.nix")) ]; }).config.systems;
                rows = (lib.evalModules { modules = [ (import (builtins.getEnv "TMPDIR" + "/rows.nix")) ]; }).config.systems;
                users = { manuel.userName = "manuel"; guest.userName = "guest"; };
                hosts = fleet {
                  nixframe = { label = "laptop"; inherit users; };
                  minikit = { label = "desktop"; users.manuel.userName = "manuel"; };
                };
              in assert !(builtins.tryEval (builtins.attrNames duplicate)).success;
              assert split.desktop.homes.alice.label == "alice@desktop";
              assert split.desktop.homes.bob.label == "bob@desktop";
              assert builtins.attrNames split.server.homes == [ "bob" ];
              assert split.server.homes.bob.label == "bob@server";
              assert builtins.attrNames rows.desktop.accounts == [ "alice" "bob" ];
              assert rows.desktop.accounts.alice.enabled && rows.desktop.accounts.bob.enabled;
              assert rows.desktop.homes.alice.login == "alice" && rows.desktop.homes.bob.login == "bob";
              assert rows.desktop.devices == [ "rtl-sdr" ];
              assert lib.sort builtins.lessThan rows.desktop.logins == [ "alice" "bob" ];
              assert rows.server.accounts.alice.enabled && rows.server.accounts.service.enabled;
              assert rows.server.homes == {} && rows.server.devices == [];
              assert lib.sort builtins.lessThan rows.server.logins == [ "alice" "service" ];
              assert selected.nixframe.devices == [ "rtl-sdr" ];
              assert selected.nixframe.systemLabel == "laptop";
              assert selected.nixframe.homes.manuel.radioUser == "manuel";
              assert !selected.nixframe.homes.manuel.familyParamsLeaked;
              assert freeform.settings.theme.palette == [ "grey" null { bold = true; } [ 2 ] ];
              assert freeform.theme.contrast == 1.25 && freeform.enable;
              assert routedArgs.alice.message == "user:alice!";
              assert separateArgs.alice == { native = "module arg"; row = 42; };
              assert selected.nixframe.homes.other.radioUser == "other";
              assert selected.nixframe.homes.guest == { login = "guest"; tools = [ "git" ]; };
              assert !(selected.minikit ? devices);
              assert fleet {} == {};
              assert hosts.nixframe.homes.manuel.result == "laptop/manuel";
              assert hosts.nixframe.homes.guest.result == "laptop/guest";
              assert hosts.minikit.homes.manuel.result == "desktop/manuel";
              assert !(hosts.minikit.homes ? guest);
              assert evaluated.config.homes == {
                alice = { banner = "Welcome, Alice"; greeting = "Welcome, Alice"; };
                bob.banner = "Welcome, Bob";
              };
              assert evaluated.config.tools == [ "ripgrep" ];
              assert policies.config.homes.alice.greeting == "Alice";
              assert policies.config.rendered == "hello\nworld";
              true
            ' > "$out"
          '';
          home-manager-policy = pkgs.runCommand "check-yax-home-manager-policy" {
            nativeBuildInputs = [ packages.yax pkgs.nix pkgs.git ];
          } ''
            export HOME="$TMPDIR" XDG_CACHE_HOME="$TMPDIR/cache" NIX_REMOTE="local?root=$TMPDIR/test-store"
            nix-store --init
            cp -r ${./examples}/. "$TMPDIR/examples"
            chmod -R u+w "$TMPDIR/examples"
            yax export "$TMPDIR/examples/policy-consumer" -o "$TMPDIR/export"
            nix-instantiate --eval --strict --expr '
              let
                pkgs = import ${nixpkgs} { system = "${system}"; };
                inherit (pkgs) lib;
                consumer = (import (builtins.getEnv "TMPDIR" + "/export/flake.nix")).outputs { self = {}; };
                home = import ${pkgs.home-manager.src}/modules {
                  inherit pkgs;
                  configuration = {
                    imports = [
                      consumer.homeManagerModules.default
                      { editor.notes = lib.mkAfter "two"; }
                      { editor.notes = lib.mkBefore "one"; }
                      { editor.notes = lib.mkDefault "overridden"; }
                      { editor.notes = lib.mkIf false "disabled"; }
                    ];
                    home = { username = "test"; homeDirectory = "/home/test"; stateVersion = "24.05"; };
                  };
                };
              in assert consumer.plain == "one\n\ntwo";
                 assert home.config.editor.notes == consumer.plain;
                 true
            ' > "$out"
          '';
          neovim-yax = pkgs.runCommand "check-neovim-yax" { } ''
            export HOME="$TMPDIR"
            ${pkgs.neovim-unwrapped}/bin/nvim --headless -u NONE \
              -l ${./tree-sitter-yax/test/neovim.lua} ${grammarPlugin} ${./examples} ${./tests/fixtures/editor-highlights.yax}
            touch "$out"
          '';
        });

      devShells = forSystems (system:
        let pkgs = nixpkgs.legacyPackages.${system}; in {
          default = pkgs.mkShell {
            packages = with pkgs; [ cargo rustc rustfmt clippy nix python3 nodejs tree-sitter ];
          };
        });
    };
}
