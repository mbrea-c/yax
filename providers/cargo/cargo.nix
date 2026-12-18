# Run Cargo outside the source directory. A checkout's .cargo/config.toml
# must not be able to choose tools or override the selected compiler here.
args@{ spec, system, deps, source, path, generated, allowGenerate, hash, ... }:
let
  pkgs = import ./pkgs.nix args;
  inherit (pkgs) lib;
  dir = builtins.dirOf path;
  prefix = if dir == "." then "" else dir + "/";
  root = if dir == "." then source else source + "/${dir}";
  lockPath = prefix + "Cargo.lock";
  upstream = builtins.pathExists (root + "/Cargo.lock");
  fromFile = file:
    let text = builtins.readFile file;
    in if lib.hasPrefix "[" (lib.trim text) then (builtins.fromTOML text).toolchain
       else { channel = lib.trim text; };
  config =
    if spec.toolchainVersion != "" then { channel = spec.toolchainVersion; }
    else if builtins.pathExists (root + "/rust-toolchain.toml") then fromFile (root + "/rust-toolchain.toml")
    else if builtins.pathExists (root + "/rust-toolchain") then fromFile (root + "/rust-toolchain")
    else { channel = ""; };
  followed = deps.toolchain or null;
  lock =
    if followed == null then import ./select.nix (config // { inherit pkgs; })
    else if spec.toolchainVersion != "" && spec.toolchainVersion != followed.version then
      throw "requested Rust ${spec.toolchainVersion}, followed toolchain supplies ${followed.version}"
    else {
      inherit (followed) version;
      source = {}; channel = "follow"; profile = ""; targets = []; components = [];
    };
  tools = if followed == null then import ./toolchain.nix { inherit pkgs lock; }
          else followed.bySystem.${system};
  src = lib.cleanSourceWith {
    name = "workspace";
    src = root;
    filter = path: type: !(builtins.elem (baseNameOf path) [
      ".git" "target" "yax.lock" "yax-packages" ".cargo"
    ]);
  };
  environment = ''
    export HOME="$TMPDIR/home" CARGO_HOME="$TMPDIR/cargo" CARGO_TARGET_DIR="$TMPDIR/target"
    mkdir -p "$HOME"
    cp -R ${src} workspace
    chmod -R u+w workspace
  '';
  # Only the initial lock/update may go online. The fixed output is the lock
  # itself, and never any project executables or build-script products.
  # A dependency change in any member invalidates the shared generated lock.
  manifests = builtins.filter (p: baseNameOf p == "Cargo.toml")
    (lib.filesystem.listFilesRecursive root);
  generationKey = builtins.hashString "sha256" (builtins.toJSON (map (p: [
    (lib.removePrefix (toString root) (toString p)) (builtins.hashFile "sha256" p)
  ]) manifests));
  previous = generated.${lockPath} or null;
  consumer =
    if previous != null && previous.key == generationKey then builtins.toFile "Cargo.lock" previous.text
    else if !allowGenerate then throw "missing consumer Cargo.lock. Run yax lock"
    else pkgs.runCommand "workspace-Cargo.lock" {
      nativeBuildInputs = [ tools pkgs.gitMinimal ];
      outputHashMode = "flat";
      outputHashAlgo = "sha256";
      outputHash = if hash == "" then lib.fakeHash else hash;
      SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
    } ''
      ${environment}
      cargo generate-lockfile --manifest-path workspace/Cargo.toml
      cp workspace/Cargo.lock "$out"
    '';
in pkgs.runCommand "cargo-metadata.json" {
  nativeBuildInputs = [ tools pkgs.python3 ];
  selection = builtins.toJSON lock;
  key = if upstream then "" else generationKey;
  generatedFile = if upstream then "" else lockPath;
} ''
  ${environment}
  ${lib.optionalString (!upstream) "cp ${consumer} workspace/Cargo.lock"}
  cargo metadata --offline --locked --no-deps --format-version 1 --manifest-path workspace/Cargo.toml > metadata.json
  python ${./metadata.py} > "$out"
''