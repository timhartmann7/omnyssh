# Nix flake for the ValkyrieSSH Tauri GUI (issue #65 — closes the Nix gap where
# only the TUI was packaged). This is a standalone flake under packaging/ so the
# root flake.nix (TUI + checks via crane) stays untouched. Naive
# rustPlatform.buildRustPackage on purpose: no crane/fenix, and it cannot be
# test-built here (nix is not installed in the dev environment), so the cargo
# hash is a placeholder that the first real `nix build` must replace.
{
  description = "ValkyrieSSH — Tauri desktop GUI (Nix packaging, #65)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = import nixpkgs { inherit system; };

        # Keep in sync with the workspace Cargo.toml version / latest git tag.
        version = "2.6.2";

        # Source tree without VCS/build artifacts so the cargo hash stays stable.
        src = builtins.path {
          path = ../.;
          name = "valkyruessh-source";
          filter = path: type:
            let base = baseNameOf path;
            in !(base == ".git" || base == "target" || base == "node_modules" || base == "result");
        };

        # Tauri embeds the frontend from crates/valkyriessh-gui/ui/build at
        # compile time (frontendDist in tauri.conf.json), so build it first.
        gui = pkgs.rustPlatform.buildRustPackage {
          pname = "valkyriessh-gui";
          inherit version src;

          cargoBuildFlags = [ "-p" "valkyriessh-gui" "--bin" "ValkyrieSSH" ];
          doCheck = false; # e2e/tests need a display + network; run them via CI instead.

          # TODO: replace with the real hash reported by the first failed build.
          cargoHash = pkgs.lib.fakeSha256;

          nativeBuildInputs = [
            pkgs.pkg-config
            pkgs.nodejs_22
            pkgs.copyPathToStore
          ];

          buildInputs = [
            pkgs.webkitgtk4.1   # Tauri 2 on Linux (libwebkit2gtk-4.1 per tauri.conf.json)
            pkgs.gtk3
            pkgs.libsoup_3
            pkgs.glib
            pkgs.openssl
          ];

          preBuild = ''
            pushd crates/valkyriessh-gui/ui
            npm ci --no-audit --no-fund
            npm run build   # produces ui/build, embedded by tauri's generate_context!
            popd
          '';

          postInstall = ''
            # Tauri emits the binary under a different name in some bundler paths;
            # normalise to `valkyruessh`.
            if [ ! -f "$out/bin/valkyruessh" ] && [ -f "$out/bin/ValkyrieSSH" ]; then
              mv "$out/bin/ValkyrieSSH" "$out/bin/valkyruessh"
            fi
          '';

          meta = with pkgs.lib; {
            description = "ValkyrieSSH Desktop — SSH dashboard, terminal, SFTP and GPU telemetry";
            homepage = "https://github.com/mwbreur/ValkyrieSSH";
            license = licenses.asl20; # Apache-2.0 per workspace Cargo.toml
            mainProgram = "valkyruessh";
            platforms = platforms.linux;
          };
        };
      in
      {
        packages = {
          default = gui;
          valkyruessh-gui = gui;
        };

        apps.default = {
          type = "app";
          program = "${gui}/bin/valkyruessh";
        };
      });
}