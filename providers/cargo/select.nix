{ pkgs, channel, components ? [], targets ? [], profile ? "minimal" }:
let
  useDefault = channel == "" && components == [] && targets == [];
  lock = {
    inherit components targets profile;
    channel = if !useDefault && channel == "" then pkgs.rustc.version else channel;
    source = if useDefault then {} else {
      type = "github";
      owner = "oxalica";
      repo = "rust-overlay";
      rev = "67f1944c7c99d8dbb57fa3d83043bc0a92cbcc56";
      narHash = "sha256-VaXNWDU+9dXckN4BlZbrcYTTd9pIscLeiknbhHX4+lk=";
    };
    version = if useDefault then pkgs.rustc.version else (import ./toolchain.nix { inherit pkgs lock; }).version;
  };
in lock
