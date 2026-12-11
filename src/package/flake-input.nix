outPath: inputs: rev: outputs:
let
  sourceInfo = { inherit outPath; } // (if rev == null then {} else {
    inherit rev;
    shortRev = builtins.substring 0 7 rev;
  });
in sourceInfo // outputs // {
  _type = "flake";
  inherit inputs outPath outputs sourceInfo;
}
