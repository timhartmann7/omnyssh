# Nix flake for the ValkyrieSSH Tauri GUI (issue #65 — closes the Nix gap where
# only the TUI was packaged). This is a standalone flake under packaging/ so the
# root flake.nix (TUI + checks via crane) stays untouched. Naive
# rustPlatform.buildRustPackage on purpose: no crane/fenix. Evaluation verified
# (`nix flake show`/check against nixos-unstable; webkitgtk_4_1 attr). Both
# hashes (cargoHash, npmDepsHash) were verified by a full green `nix build`,
# so vendor drift will be caught on updates.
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

        # UI source tree without node_modules/build output so the npm hash
        # stays stable; consumed by buildNpmPackage below.
        uiSrc = builtins.path {
          path = ../crates/valkyriessh-gui/ui;
          name = "gui-ui-src";
          filter = path: type:
            let base = baseNameOf path;
            in !(base == "node_modules" || base == "build");
        };

        # Build the frontend hermetically with nixpkgs' own npm machinery:
        # buildNpmPackage runs `npm ci --offline` against a fetchNpmDeps cache,
        # so no network is needed inside the sandbox. adapter-static emits to
        # ui/build (vite/sveltekit default), which is what tauri.conf.json's
        # frontendDist points at.
        guiUi = pkgs.buildNpmPackage {
          pname = "valkyriessh-gui-ui";
          inherit version;
          src = uiSrc;
          npmDepsHash = "sha256-K3wNgSB7TdbxRTg1t8zzN9RsoZOfatkOkT9IjU6HEpU=";
          npmBuildScript = "build";
          installPhase = ''
            runHook preInstall
            cp -r build "$out"
            runHook postInstall
          '';
        };

        # Tauri embeds the frontend from crates/valkyriessh-gui/ui/build at
        # compile time (frontendDist in tauri.conf.json), so build it first.
        gui = pkgs.rustPlatform.buildRustPackage {
          pname = "valkyriessh-gui";
          inherit version src;

          cargoBuildFlags = [ "-p" "valkyriessh-gui" "--bin" "ValkyrieSSH" ];
          doCheck = false; # e2e/tests need a display + network; run them via CI instead.

          # Captured from fetchCargoVendor against Cargo.lock (nixos-unstable pin).
          cargoHash = "sha256-W+DeS4/oh18krYm1mMAFJnwUZuy6xSVJLCYPSSsDYw0=";

          nativeBuildInputs = [
            pkgs.pkg-config
          ];

          buildInputs = [
            pkgs.webkitgtk_4_1  # Tauri 2 on Linux (libwebkit2gtk-4.1; the old webkitgtk4.1 attr is gone on nixos-unstable)
            pkgs.gtk3
            pkgs.libsoup_3
            pkgs.glib
            pkgs.openssl
          ];

          preBuild = ''
            # Copy the hermetically-built frontend into place so tauri's
            # generate_context! embeds it at compile time.
            mkdir -p crates/valkyriessh-gui/ui/build
            cp -r --no-preserve=mode ${guiUi}/. crates/valkyriessh-gui/ui/build/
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