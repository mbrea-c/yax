# Follow the recorded graph, including nested follows, without consulting a registry.
lock: localSources:
let
  nodes = lock.nodes;
  resolve = ref: if builtins.isString ref then ref else
    builtins.foldl' (node: key: resolve nodes.${node}.inputs.${key}) lock.root ref;
  values = builtins.mapAttrs (id: node:
    let
      inputs = builtins.mapAttrs (_: ref: values.${resolve ref}) (node.inputs or {});
      ref = builtins.removeAttrs node.locked [ "dir" ];
      src = builtins.fetchTree (ref // (if ref.type != "path" || builtins.substring 0 1 ref.path == "/" then {}
        else if builtins.hasAttr id localSources then { path = localSources.${id}; }
        else { path = (values.${resolve node.parent}).outPath + "/" + ref.path; }));
      outPath = if node.locked ? dir then src.outPath + "/" + node.locked.dir else src.outPath;
      flake = import (outPath + "/flake.nix");
      outputs = flake.outputs (inputs // { inherit self; });
      self = src // outputs // {
        _type = "flake";
        inherit inputs outPath outputs;
        sourceInfo = src;
      };
    in if id == lock.root then inputs else if node.flake or true then self else src
  ) nodes;
in if lock == null then {} else values.${lock.root}
