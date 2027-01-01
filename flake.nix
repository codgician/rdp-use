{
  description = "rdp-use development environment and packages";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          let
            pkgs = nixpkgs.legacyPackages.${system};
            isLinux = pkgs.stdenv.hostPlatform.isLinux;
            # Without its servers, which the worker does not use: on macOS they do not compile with
            # the SDK of this nixpkgs.
            freerdp = if isLinux then pkgs.freerdp else pkgs.freerdp.override { buildServer = false; };
            linuxDesktopLibs = pkgs.lib.optionals isLinux (
              with pkgs;
              [
                webkitgtk_4_1
                gtk3
                libsoup_3
                glib-networking
                openssl
                systemd
                hidapi
                libusb1
              ]
            );
          in
          f {
            inherit
              pkgs
              system
              isLinux
              freerdp
              linuxDesktopLibs
              ;
          }
        );
    in
    {
      packages = forAllSystems (
        {
          pkgs,
          isLinux,
          freerdp,
          linuxDesktopLibs,
          ...
        }:
        let
          viewer = pkgs.buildNpmPackage {
            pname = "rdp-use-viewer";
            version = "0.1.0";
            src = pkgs.lib.fileset.toSource {
              root = ./apps/viewer;
              fileset = pkgs.lib.fileset.unions [
                ./apps/viewer/package.json
                ./apps/viewer/package-lock.json
                ./apps/viewer/design-tokens.json
                ./apps/viewer/index.html
                ./apps/viewer/tsconfig.json
                ./apps/viewer/vite.config.ts
                ./apps/viewer/scripts
                ./apps/viewer/public
                ./apps/viewer/src
              ];
            };
            nodejs = pkgs.nodejs_24;
            npmDepsHash = "sha256-v2xlGRWWZRXvPmiP1mJJSoAN2oFOVveR4+1ode44ETk=";
            installPhase = ''
              runHook preInstall
              mkdir -p "$out"
              cp -r dist/. "$out/"
              runHook postInstall
            '';
          };

          winPkgs = pkgs.pkgsCross.mingw-msvcrt-x86_64;
          companion-win64 = winPkgs.rustPlatform.buildRustPackage {
            pname = "rdp-use-companion";
            version = "0.1.0";
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./crates/protocol
                ./crates/companion
                ./companion/check-dlls.py
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            postPatch = ''
              # Build only the Windows companion + shared protocol crates from the workspace root.
              sed -i 's|members = \[.*\]|members = ["crates/protocol", "crates/companion"]|' Cargo.toml
            '';
            cargoBuildFlags = [
              "-p"
              "rdp-use-companion"
              "--bin"
              "rdp-use-companion"
            ];
            # Static MinGW runtime so the Windows PE imports only standard Windows system DLLs.
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS = "-C target-feature=+crt-static";
            nativeBuildInputs = [ pkgs.python3 ];
            doCheck = false;
            postInstall = ''
              python3 companion/check-dlls.py \
                --objdump "${winPkgs.stdenv.cc.bintools.targetPrefix}objdump" \
                "$out/bin/rdp-use-companion.exe"
            '';
          };

          companion-release-drive = pkgs.runCommand "rdp-use-companion-release-drive" {
            nativeBuildInputs = [ pkgs.coreutils pkgs.jq ];
          } ''
            mkdir -p "$out"
            cp "${companion-win64}/bin/rdp-use-companion.exe" "$out/rdp-use-companion.exe"
            cp "${./companion/install-companion.ps1}" "$out/install-companion.ps1"
            sha=$(sha256sum "$out/rdp-use-companion.exe" | awk '{print $1}')
            bytes=$(stat -c '%s' "$out/rdp-use-companion.exe")
            jq -n \
              --arg version "0.1.0" \
              --arg arch "x86_64" \
              --arg artifact "rdp-use-companion.exe" \
              --arg sha256 "$sha" \
              --argjson bytes "$bytes" \
              '{version: $version, arch: $arch, artifact: $artifact, sha256: $sha256, bytes: $bytes}' \
              > "$out/release-manifest.json"
            chmod 0444 "$out"/*
          '';

          rdp-use = pkgs.rustPlatform.buildRustPackage {
            pname = "rdp-use";
            version = "0.1.0";
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./crates
                ./tests/beacons
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = with pkgs; [
              cmake
              pkg-config
              clang
              makeWrapper
            ];
            buildInputs = [ freerdp ] ++ linuxDesktopLibs;
            postInstall = ''
              mkdir -p "$out/share/rdp-use/viewer" "$out/share/rdp-use/companion"
              cp -r "${viewer}/." "$out/share/rdp-use/viewer/"
              cp -r "${companion-release-drive}/." "$out/share/rdp-use/companion/"
              chmod -R a-w "$out/share/rdp-use/companion"

              wrapProgram "$out/bin/rdp-use" \
                --set-default RDP_USE_VIEWER_DIR "$out/share/rdp-use/viewer" \
                --set-default RDP_USE_WORKER_BIN "$out/bin/rdp-worker" \
                --set-default RDP_USE_DESKTOP_BIN "$out/bin/rdp-use-desktop" \
                --set-default RDP_USE_BOOTSTRAP_DRIVE_DIR "$out/share/rdp-use/companion"

              wrapProgram "$out/bin/rdp-use-desktop" \
                --prefix PATH : "$out/bin" ${
                  pkgs.lib.optionalString isLinux ''
                    \
                    --prefix GIO_EXTRA_MODULES : "${pkgs.glib-networking}/lib/gio/modules" \
                    --set-default WEBKIT_DISABLE_DMABUF_RENDERER 1
                  ''
                }
            '';
          };
        in
        {
          inherit
            viewer
            companion-win64
            companion-release-drive
            rdp-use
            ;
          default = rdp-use;
        }
      );

      checks = forAllSystems (
        {
          pkgs,
          system,
          isLinux,
          ...
        }:
        pkgs.lib.optionalAttrs isLinux {
          gnome-remote-login = pkgs.testers.runNixOSTest (
            import ./tests/nixos/gnome-remote-login.nix {
              inherit pkgs;
              inherit (self.packages.${system}) rdp-use;
            }
          );
        }
      );

      apps = forAllSystems (
        { system, ... }:
        {
          default = {
            type = "app";
            program = "${self.packages.${system}.default}/bin/rdp-use";
          };
          desktop = {
            type = "app";
            program = "${self.packages.${system}.default}/bin/rdp-use-desktop";
          };
        }
      );

      devShells = forAllSystems (
        {
          pkgs,
          isLinux,
          freerdp,
          linuxDesktopLibs,
          ...
        }:
        {
          default = pkgs.mkShell {
            nativeBuildInputs = with pkgs; [
              nodejs_24
              cargo
              rustc
              rustfmt
              clippy
              cmake
              pkg-config
              clang
              biome
              just
            ];
            buildInputs = [ freerdp ] ++ linuxDesktopLibs;
            shellHook = pkgs.lib.optionalString isLinux ''
              export GIO_EXTRA_MODULES="${pkgs.glib-networking}/lib/gio/modules''${GIO_EXTRA_MODULES:+:$GIO_EXTRA_MODULES}"
              export WEBKIT_DISABLE_DMABUF_RENDERER="''${WEBKIT_DISABLE_DMABUF_RENDERER:-1}"
            '';
          };
        }
      );
    };
}
