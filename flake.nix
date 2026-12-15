{
  description = "ValkyrieSSH — TUI SSH dashboard & server manager";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      crane,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs { inherit system; };
        craneLib = crane.mkLib pkgs;

        workspaceToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
        crateToml = builtins.fromTOML (builtins.readFile ./crates/valkyriessh/Cargo.toml);

        workspacePackage = workspaceToml.workspace.package;
        cratePackage = crateToml.package;
        pname = cratePackage.name;
        inherit (workspacePackage) version;
        src = craneLib.cleanCargoSource ./.;

        commonArgs = {
          inherit pname version src;

          strictDeps = true;
          nativeBuildInputs = [ pkgs.pkg-config ];
        };

        cargoArtifacts = craneLib.buildDepsOnly commonArgs;

        valkyriessh = craneLib.buildPackage (
          commonArgs
          // {
            inherit cargoArtifacts;

            cargoBuildExtraArgs = "--package ${pname}";
            doCheck = false;

            nativeBuildInputs = commonArgs.nativeBuildInputs ++ [ pkgs.installShellFiles ];

            postInstall = ''
              installManPage doc/valkyriessh.1
            '';

            meta = with pkgs.lib; {
              inherit (cratePackage) description;
              homepage = workspacePackage.repository;
              license = licenses.asl20;
              mainProgram = "valkyriessh";
            };
          }
        );
      in
      {
        checks = {
          inherit valkyriessh;
          valkyriessh-fmt = craneLib.cargoFmt { inherit pname version src; };
          valkyriessh-clippy = craneLib.cargoClippy (
            commonArgs
            // {
              inherit cargoArtifacts;
              cargoClippyExtraArgs = "--package valkyriessh-core --package valkyriessh --all-targets -- --deny warnings";
            }
          );
          valkyriessh-test = craneLib.cargoTest (
            commonArgs
            // {
              inherit cargoArtifacts;
              cargoExtraArgs = "--locked --package valkyriessh-core --package valkyriessh";
            }
          );
        };

        packages = {
          default = valkyriessh;
          inherit valkyriessh;
        };

        apps.default = {
          type = "app";
          program = "${valkyriessh}/bin/valkyriessh";
          inherit (valkyriessh) meta;
        };

        devShells.default = craneLib.devShell {
          checks = self.checks.${system};
          packages = [
            pkgs.rust-analyzer
          ];

          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      }
    );
}
