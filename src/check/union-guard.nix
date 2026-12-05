value: branches: message:
let
  candidates = builtins.filter (branch: branch.shallow value) branches;
  choose = xs:
    if xs == [] then throw message else
    let first = builtins.head xs; in
    if first.matches value then first.check value else choose (builtins.tail xs);
in
if builtins.length candidates == 1 then (builtins.head candidates).check value
else choose candidates
