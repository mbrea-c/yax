# The universal lock covers the workspace. Only a missing lock needs a
# networked derivation. Replaying the saved text is entirely offline.
{ path, source, pkgs, spec, generated, allowGenerate, hash, ... }:
let
  inherit (pkgs) lib;
  dir = builtins.dirOf path;
  root = if dir == "." then source else source + "/${dir}";
  lockPath = if dir == "." then "uv.lock" else dir + "/uv.lock";
  upstream = builtins.pathExists (root + "/uv.lock");
  previous = generated.${lockPath} or null;
  configs = builtins.filter (p: builtins.elem (baseNameOf p) [ "pyproject.toml" "uv.toml" ])
    (lib.filesystem.listFilesRecursive root);
  key = builtins.hashString "sha256" (builtins.toJSON (map (p: [
    (lib.removePrefix (toString root) (toString p)) (builtins.hashFile "sha256" p)
  ]) configs));
  python = if spec.python == "" then pkgs.python3
           else pkgs."python${builtins.replaceStrings [ "." ] [ "" ] spec.python}";
  file =
    if upstream then root + "/uv.lock"
    else if previous != null && previous.key == key then builtins.toFile "uv.lock" previous.text
    else if !allowGenerate then throw "missing consumer uv.lock. Run yax lock"
    else pkgs.runCommand "workspace-uv.lock" {
      nativeBuildInputs = [ pkgs.uv pkgs.gitMinimal ];
      outputHashMode = "flat";
      outputHashAlgo = "sha256";
      outputHash = if hash == "" then lib.fakeHash else hash;
      SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
    } ''
      export HOME="$TMPDIR/home" UV_CACHE_DIR="$TMPDIR/cache"
      mkdir -p "$HOME"
      cp -R ${root} workspace
      chmod -R u+w workspace
      cd workspace
      uv lock --no-build --no-python-downloads --python ${python}/bin/python
      cp uv.lock "$out"
    '';
in pkgs.runCommand "uv-workspace.json" {
  key = if upstream then "" else key;
  generatedFile = if upstream then "" else lockPath;
} ''
  ${pkgs.python3}/bin/python ${./metadata.py} ${root} ${file} > "$out"
''
