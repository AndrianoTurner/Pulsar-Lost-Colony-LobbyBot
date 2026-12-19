{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, crane }:
    let
      inherit (nixpkgs) lib;
      eachSystem = f: lib.genAttrs [ "x86_64-linux" "aarch64-linux" ]
        (system: f nixpkgs.legacyPackages.${system});
    in {
      packages = eachSystem (pkgs: let
        craneLib = crane.mkLib pkgs;
        crateInfo = craneLib.crateNameFromCargoToml { cargoToml = ./Cargo.toml; };
      in {
        default = craneLib.buildPackage {
          inherit (crateInfo) pname version;
          src = craneLib.cleanCargoSource ./.;
          strictDeps = true;
          cargoBuildProfile = "release";
          meta.mainProgram = "pulsar-lobby-bot";
        };
      } // lib.optionalAttrs (pkgs.stdenv.hostPlatform.isLinux && pkgs.stdenv.hostPlatform.isx86_64) {
        static = let
          staticPkgs = pkgs.pkgsStatic;
          staticCrane = crane.mkLib staticPkgs;
          staticCrateInfo = staticCrane.crateNameFromCargoToml { cargoToml = ./Cargo.toml; };
        in staticCrane.buildPackage {
          inherit (staticCrateInfo) pname version;
          src = staticCrane.cleanCargoSource ./.;
          strictDeps = true;
          cargoBuildProfile = "release";
          meta.mainProgram = "pulsar-lobby-bot";
        };
      });

      devShells = eachSystem (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [ rustc cargo rustfmt clippy rust-analyzer ];
        };
      });

      nixosModules.default = import ./nix/module.nix self;
    };
}
