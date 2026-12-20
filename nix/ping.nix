{
  lib,
  stdenv,
  runCommand,
  # crane's library for this nixpkgs (`crane.mkLib pkgs`).
  craneLib,
}:
let
  cargoToml = lib.importTOML ../ping/Cargo.toml;
  inherit (cargoToml.package) version;
  # The package's own version, normalized out of everything the dependency build
  # sees, so a release bump keeps that derivation (and the caches holding it).
  normalized =
    file:
    builtins.toFile (baseNameOf file) (
      builtins.replaceStrings
        [ "name = \"monarch-ping\"\nversion = \"${version}\"" ]
        [ "name = \"monarch-ping\"\nversion = \"0.0.0\"" ]
        (builtins.readFile file)
    );
  depsLock = normalized ../ping/Cargo.lock;
  depsToml = normalized ../ping/Cargo.toml;
  src = lib.fileset.toSource {
    root = ../ping;
    fileset = lib.fileset.unions [
      ../ping/Cargo.toml
      ../ping/Cargo.lock
      ../ping/src
      ../ping/tests
    ];
  };
  common = {
    pname = "monarch-ping";
    inherit version src;
    strictDeps = true;
    cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = depsLock; };
    cargoExtraArgs = "--locked";
  };
  # Only the normalized manifests (eval-time files) and a stub main.
  depsSrc = runCommand "monarch-ping-deps-src" { } ''
    mkdir -p $out/src
    cp ${depsToml} $out/Cargo.toml
    cp ${depsLock} $out/Cargo.lock
    echo 'fn main() {}' > $out/src/main.rs
  '';
  # The dependencies, built once: source changes and version bumps reuse them.
  deps = craneLib.buildDepsOnly (
    builtins.removeAttrs common [ "src" ]
    // {
      pname = "monarch-ping-deps";
      version = "0";
      dummySrc = depsSrc;
    }
  );
in
craneLib.buildPackage (
  common
  // {
    cargoArtifacts = deps;

    # The unit and end-to-end tests run here, reusing the built dependencies.
    doCheck = true;

    meta = {
      description = "Wrap a job with Monarch check-in pings and report the host's platform";
      homepage = "https://github.com/pschmitt/monarch";
      license = lib.licenses.gpl3Plus;
      mainProgram = "monarch-ping";
      platforms = lib.platforms.unix;
    };
  }
)
