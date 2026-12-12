# Instantiate dependencies in topological order, reusing the enclosing row.
local@{
  lib,
  registry,
  ownerArgs,
  ...
}:
let
  # Root paths are lexical. Consult the composed registry only inside a
  # destination's value, so enumerating config never forces config itself.
  declarations = ownerArgs.config.__yaxRoutes;
  combine = key: builtins.foldl' (a: d: a // d.${key}) { } declarations;
  parameters = combine "parameters";
  families = combine "families";
  names = builtins.attrNames families;
  closure = keys: lib.unique (builtins.concatMap (n: closure parameters.${n}.parents ++ [ n ]) keys);
  requirements = f: (if f.parent == null then [ ] else requirements families.${f.parent}) ++ f.requires;
  selectors = builtins.concatMap (d: map (s: s // {
    inherit (d) ownerArgs;
    requires = if s.family == null then s.requires else requirements families.${s.family};
  }) d.selectors) declarations;
  expand =
    row: required:
    builtins.foldl' (
      rows: name:
      builtins.concatMap (
        r:
        if builtins.hasAttr name r.values then
          [ r ]
        else
          let
            parameter = parameters.${name};
            values = parameter.source r.values;
          in
          builtins.genList (i: {
            values = r.values // {
              ${name} = builtins.elemAt values i;
            };
            indices = r.indices // {
              ${name} = (map (p: r.indices.${p}) parameter.parents) ++ [ i ];
            };
          }) (builtins.length values)
      ) rows
    ) [ row ] (closure required);

  # Each traversal visits an import graph for a particular selection. Keep its
  # edges per row, but key actual settings only by the parameters they consume.
  project =
    row: target: local: lexicalArgs: origin: value:
    args@{ config, ... }:
    let
      bound = builtins.isAttrs value && value._type or null == "yax-family-module";
      native = if bound then value.__yaxBind row.values else value;
      scope = if lexicalArgs == null then args else lexicalArgs;
      supplied = builtins.mapAttrs (n: _: scope.${n} or scope.config._module.args.${n}) (
        builtins.functionArgs native
      );
      spec = native (scope // supplied // { "yax/families" = names; });
      id = spec.key or origin;
      keys = if bound then value.__yaxParamNames else [ ];
      consumed = builtins.listToAttrs (
        map (n: {
          name = n;
          value = row.indices.${n};
        }) keys
      );
      settings = {
        inherit (spec) options config;
        imports = map (e: e.value) (builtins.filter (e: !e.native) spec.edges);
        key = id + ":settings:" + builtins.toJSON consumed;
      }
      // builtins.intersectAttrs { freeformType = null; } spec;
      imported = builtins.genList (
        i:
        let
          edge = builtins.elemAt spec.edges i;
        in
        if edge.native then
          [ (project row target local lexicalArgs (id + ":import:" + toString i + builtins.toJSON consumed) edge.value) ]
        else
          [ ]
      ) (builtins.length spec.edges);
      slots = builtins.concatMap (
        name:
        if !(builtins.hasAttr name families) then
          throw ("unknown Yax family " + name)
        else if
          builtins.all (n: builtins.hasAttr n row.values) (requirements families.${name})
          && !(families.${name}.when row.values)
        then
          [ ]
        else
          map (
            s:
            let
              captured = map (n: row.indices.${n}) s.captures;
            in
            project row target (name == target) null (id + s.id + builtins.toJSON captured) s.value
          ) spec.slots.${name}
      ) (builtins.attrNames spec.slots);
    in
    {
      key =
        id
        + ":project:"
        + target
        + ":"
        + builtins.toJSON [
          local
          row.indices
        ];
      imports = builtins.concatLists imported ++ slots ++ lib.optional local settings;
    };

  route =
    inherited: name: f:
    let
      children = builtins.filter (n: families.${n}.parent == name) names;
      entries = map (
        row:
        let
          key = f.key row.values;
          selected = builtins.concatMap (
            s:
            builtins.concatMap (
              r:
              if s.when r.values then
                [
                  (project r name (s.family == name) (if s.family == null then s.ownerArgs else null) (s.id + builtins.toJSON (map (n: r.indices.${n}) s.requires)) (
                    s.entry r.values
                  ))
                ]
              else
                [ ]
            ) (expand row s.requires)
          ) selectors;
          body = { ... }: {
            imports =
              builtins.concatMap (
                s:
                let
                  needed = if builtins.isAttrs s.value then s.value.__yaxParamNames or [ ] else [ ];
                in
                map (r: project r name true null s.origin s.value) (expand row needed)
              ) registry.${name}
              ++ selected;
            config = lib.mkMerge (map (n: route row n families.${n}) children);
          };
        in
        {
          name = key;
          value = f.evaluate row.values { modules = [ body ]; };
        }
      ) (builtins.filter (r: f.when r.values) (expand inherited f.requires));
      groups = builtins.groupBy (e: e.name) entries;
      duplicates = builtins.attrNames (lib.filterAttrs (_: group: builtins.length group > 1) groups);
      values =
        if duplicates == [ ] then
          builtins.listToAttrs entries
        else
          throw (
            "duplicate Yax family destination "
            + lib.concatStringsSep "." (f.path ++ [ (builtins.head duplicates) ])
          );
    in
    lib.setAttrByPath f.path values;
in
lib.mkMerge (
  [ { __yaxRoutes = [ local ]; } ]
  ++ lib.mapAttrsToList (route {
    indices = { };
    values = { };
  }) (lib.filterAttrs (_: f: f.parent == null) local.families)
)
