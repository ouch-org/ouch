{ pkgs ? import <nixpkgs> { } }:

with pkgs;

let
  ouch = rustPlatform.buildRustPackage {
    pname = "ouch";
    inherit ((lib.importTOML ../Cargo.toml).package) version;
    src = ../.;
    cargoLock.lockFile = ../Cargo.lock;
  };
in

mkShell {
  packages = [
    bzip2
    gnutar
    gzip
    hyperfine
    lz4
    ouch
    p7zip
    unzip
    xz
    zip
    zstd
  ];
}
