{ pkgs, lock, ctx, systems }:
let
  inherit (pkgs) lib;
  inherit (systems.inputs) uv2nix pyproject-nix;
  dir = builtins.dirOf lock.manifest;
  root = if dir == "." then ctx.source else ctx.source + "/${dir}";
  workspace = uv2nix.lib.workspace.loadWorkspace {
    workspaceRoot = root;
    uvLock = builtins.fromTOML ctx.lockFiles.uv;
  };
  python = if lock.python == "" then pkgs.python3
           else pkgs."python${builtins.replaceStrings [ "." ] [ "" ] lock.python}";
  packages = (pkgs.callPackage pyproject-nix.build.packages { inherit python; }).overrideScope
    (lib.composeManyExtensions [
      systems.overlays.wheel
      (workspace.mkPyprojectOverlay { sourcePreference = "wheel"; })
    ]);
  env = packages.mkVirtualEnv "${lock.package}-env" {
    ${lock.package} = lock.extras ++ lock.groups;
  };
  wrapper = name: if builtins.match "[A-Za-z0-9_][A-Za-z0-9_.-]*" name == null
    then throw "invalid Python script name" else
    pkgs.writeShellScriptBin name ''exec "${env}/bin/${name}" "$@"'';
in {
  package = packages.${lock.package};
  inherit env;
  bin = lib.genAttrs lock.scripts wrapper;
}
