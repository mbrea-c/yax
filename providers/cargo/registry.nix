# Cargo registry protocol. Yax fetches the requested files and verifies
# the flat checksum before accepting the extracted tree.
spec:
let
  inherit (builtins) elemAt filter fromJSON head isString length listToAttrs
    match replaceStrings split stringLength substring;
  name = spec.crate;
  letters = s: filter isString (split "" s);
  lower = replaceStrings (letters "ABCDEFGHIJKLMNOPQRSTUVWXYZ") (letters "abcdefghijklmnopqrstuvwxyz");
  prefix = s: let n = stringLength s; in
    if n <= 2 then toString n
    else if n == 3 then "3/" + substring 0 1 s
    else substring 0 2 s + "/" + substring 2 2 s;
  index = if spec.registry == "" then "sparse+https://index.crates.io/" else spec.registry;
  sparse = match "sparse\\+(.+)" index;
  markers = [ "{crate}" "{version}" "{prefix}" "{lowerprefix}" "{sha256-checksum}" ];
  download = dl: p:
    let
      url = replaceStrings markers [ name p.vers (prefix name) (prefix (lower name)) p.cksum ] dl;
    in if url == dl then "${dl}/${name}/${p.vers}/download" else url;
in
if match "[A-Za-z0-9_-]{1,64}" name == null then throw "invalid registry package name"
else {
  index = {
    protocol = if sparse == null then "git" else "http";
    url = if sparse == null then index else head sparse;
    files = { config = "config.json"; versions = prefix (lower name) + "/" + lower name; };
  };
  releases = files:
    let
      config = fromJSON files.config;
      rows = map fromJSON (filter (s: isString s && s != "") (split "\n" files.versions));
      usable = p: lower p.name == lower name && !(p.yanked or false) && (p.v or 1) <= 2;
    in listToAttrs (map (p: {
      name = p.vers;
      value = { url = download config.dl p; sha256 = p.cksum; };
    }) (filter usable rows));
}
