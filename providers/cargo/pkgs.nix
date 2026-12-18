# Metadata-only consumers can omit nixpkgs. Use a pinned fallback in that case.
{ system, pkgs, ... }:
if pkgs != null then pkgs else import (builtins.fetchTree {
  type = "github";
  owner = "NixOS";
  repo = "nixpkgs";
  rev = "78cc855faf4382e44b781c23bf9f456b924ef0e2";
  narHash = "sha256-lyvlcjA/bJySrgwKiEoIYFNkDJM6aOck6/9gGRm9He4=";
}).outPath { inherit system; }
