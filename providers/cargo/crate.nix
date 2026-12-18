# Evaluated by the restricted recursive Nix client inside the Cargo build.
# No nixpkgs evaluation, network access, Cargo invocation or generated Nix code.
{ request }:
let
  unit = builtins.fromJSON (builtins.readFile request);
  snapshot = name: path: builtins.path { inherit name; path = /. + path; };
in builtins.derivation {
  name = "yax-rustc-" + unit.name;
  inherit (unit) system;
  builder = unit.python;
  args = [ "-I" unit.script "--compile" ];
  # JSON strings lose Nix context. Restore it explicitly, including the
  # entire graph of --extern inputs that rustc may look up through -L.
  references = map builtins.storePath unit.references;
  source = snapshot "crate-source" unit.manifest;
  generated = if unit.generated == null then "" else snapshot "crate-generated" unit.generated;
  passAsFile = [ "invocation" ];
  invocation = builtins.toJSON unit;
}
