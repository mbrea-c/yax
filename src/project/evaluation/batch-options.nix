# The parent module evaluation and each distinct submodule projection are lazy
# shared values. Each member sees its own option tree, requests and literals.
inspect: projections: { members, literals }:
let
  indexed = builtins.genList (i: { index = i; value = builtins.elemAt literals i; }) (builtins.length literals);
  groups = builtins.groupBy (entry: toString entry.value.member) indexed;
  results = builtins.genList (i:
    let
      member = builtins.elemAt members i;
      local = groups.${toString i} or [];
      result = inspect ((builtins.removeAttrs member ["projection"]) // {
        options = builtins.elemAt projections member.projection;
        literals = map (entry: entry.value) local;
      });
    in result // { invalid = map (n: (builtins.elemAt local n).index) result.invalid; }
  ) (builtins.length members);
in {
  paths = map (r: r.paths) results;
  packages = map (r: r.packages) results;
  args = map (r: r.args) results;
  invalid = builtins.concatMap (r: r.invalid) results;
}
