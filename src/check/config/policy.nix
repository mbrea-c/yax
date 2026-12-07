{ lib, name, policy, check, merge, apply, metadata }:
let
  optionType = lib.types.mkOptionType {
    inherit name check;
    merge = path: surviving: apply (merge path (map (definition: definition.value) surviving));
    functor = {
      inherit name;
      type = optionType;
      payload = null;
      binOp = _: _: null;
      yaxPolicy = policy;
    };
    typeMerge = other:
      if name == other.name && other ? yaxPolicy && policy == other.yaxPolicy
      then optionType
      else null;
  };
in lib.mkOption (metadata // { type = optionType; })
