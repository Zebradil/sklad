{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      crane,
      ...
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-darwin"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f {
            pkgs = import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            };
          }
        );
    in
    {
      packages = forAllSystems (
        { pkgs }:
        let
          craneLib = (crane.mkLib pkgs).overrideToolchain (
            p: p.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml
          );
          # Cargo sources, plus the web UI's stylesheet, script, and fonts,
          # which the server embeds with include_str!/include_bytes!.
          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            name = "source";
            filter =
              path: type:
              craneLib.filterCargoSources path type
              || builtins.match ".*/crates/server/(src/web/[^/]+\\.(css|js)|assets/fonts/[^/]+\\.woff2)" path != null;
          };
          commonArgs = {
            inherit src;
            # Explicit, so neither derivation reads Cargo.lock from the dummy
            # source below (import-from-derivation).
            cargoVendorDir = craneLib.vendorCargoDeps { inherit src; };
            strictDeps = true;
            pname = "kb";
            cargoExtraArgs = "-p kbmcp-cli";
            # git2's vendored OpenSSL is built from source by a perl script.
            nativeBuildInputs = [ pkgs.perl ];
            # `ci.yml` runs the test suite; the image build doesn't repeat it.
            doCheck = false;
          };
          # Dependencies build in their own derivation, so a source-only change
          # reuses them from the store (or the binary cache) instead of
          # recompiling.
          #
          # Every release bumps the workspace version in Cargo.toml and in the
          # workspace crates' Cargo.lock entries, which would change this
          # derivation's hash and miss the cache. So it builds from manifests
          # with that version pinned to 0.0.0, rewritten at evaluation time so
          # nothing else about the bump reaches the derivation.
          version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;
          # Workspace crates are the lock entries without a `source`.
          lockEntry = v: p: "name = \"${p.name}\"\nversion = \"${v}\"";
          members =
            builtins.filter (p: !(p ? source))
              (builtins.fromTOML (builtins.readFile ./Cargo.lock)).package;
          pinnedCargoLock = pkgs.writeText "Cargo.lock" (
            builtins.replaceStrings (map (lockEntry version) members) (map (lockEntry "0.0.0") members) (
              builtins.readFile ./Cargo.lock
            )
          );
          pinnedCargoToml = craneLib.writeTOML "Cargo.toml" (
            pkgs.lib.recursiveUpdate (craneLib.cleanCargoToml { cargoToml = ./Cargo.toml; }) {
              workspace.package.version = "0.0.0";
            }
          );
          kbmcp-server-deps = craneLib.buildDepsOnly (
            commonArgs
            // {
              version = "0.0.0";
              dummySrc = craneLib.mkDummySrc {
                src = pkgs.lib.cleanSourceWith {
                  inherit src;
                  filter =
                    path: _:
                    !builtins.elem path [
                      (toString ./Cargo.toml)
                      (toString ./Cargo.lock)
                    ];
                };
                cargoLock = pinnedCargoLock;
                extraDummyScript = "cp ${pinnedCargoToml} $out/Cargo.toml";
              };
            }
          );
          kbmcp-server = craneLib.buildPackage (commonArgs // { cargoArtifacts = kbmcp-server-deps; });
        in
        {
          inherit kbmcp-server kbmcp-server-deps;
          default = kbmcp-server;
        }
        // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          image = pkgs.dockerTools.streamLayeredImage {
            name = "know-mcp";
            tag = "nix";
            contents = [
              kbmcp-server
              pkgs.cacert
              # auto_push shells out to `git push` over SSH (the ssh binary
              # comes from GIT_SSH_COMMAND, so git itself needs no withSsh).
              pkgs.gitMinimal
              pkgs.openssh
              # Healthchecks run `wget --spider` against /healthz.
              pkgs.wget
              # The k3s initContainer runs a `/bin/sh -c` bootstrap script
              # (cp, chmod, touch, git clone, kb init).
              pkgs.bash
              pkgs.coreutils
              (pkgs.dockerTools.fakeNss.override {
                extraPasswdLines = [ "nonroot:x:65532:65532:nonroot:/home/nonroot:/bin/false" ];
                extraGroupLines = [ "nonroot:x:65532:" ];
              })
              # The KB lives on a mounted volume whose dir is typically
              # root-owned, while the process runs as nonroot. git and libgit2
              # refuse such "dubious ownership" repos; allowlist all paths.
              (pkgs.writeTextDir "etc/gitconfig" ''
                [safe]
                	directory = *
              '')
            ];
            # /usr/local/bin keeps the paths of the Debian-based image, which
            # deploy manifests may call by absolute path. HOME must be writable
            # so git/ssh don't fall back to `/` on a read-only root.
            # shortcut: the retired binary names link to `kb`, so manifests
            # that call them by absolute path keep working: `kb-mcp <cmd>` is
            # `kb <cmd>` (clap ignores argv[0]), and `kb` started as
            # `kbmcp-server` runs `serve`. Drop them once the deploy manifests
            # call `kb`.
            fakeRootCommands = ''
              mkdir -p usr/local/bin home/nonroot tmp
              ln -s ${kbmcp-server}/bin/kb usr/local/bin/kb
              ln -s ${kbmcp-server}/bin/kb usr/local/bin/kb-mcp
              ln -s ${kbmcp-server}/bin/kb usr/local/bin/kbmcp-server
              chown 65532:65532 home/nonroot
              chmod 1777 tmp
            '';
            config = {
              Entrypoint = [
                "/usr/local/bin/kb"
                "serve"
              ];
              User = "65532:65532";
              Env = [
                "PATH=/usr/local/bin:/bin"
                "HOME=/home/nonroot"
                "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
              ];
              ExposedPorts."8080/tcp" = { };
              Labels = {
                "org.opencontainers.image.source" = "https://github.com/zebradil/know-mcp";
                "org.opencontainers.image.revision" = self.rev or "dirty";
              };
            };
          };
        }
      );

      # What CI publishes to the public binary cache (znix.zebradil.dev). This
      # repository is private, so it holds only the dependency build: compiled
      # third-party crates and their public sources, never workspace code.
      legacyPackages = forAllSystems (
        { pkgs }:
        {
          public-cache = { inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) kbmcp-server-deps; };
        }
      );

      devShells = forAllSystems (
        { pkgs }:
        {
          default = pkgs.mkShell {
            nativeBuildInputs = [
              (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)
              pkgs.pkg-config
              pkgs.cargo-deny
            ];
            buildInputs = [ pkgs.openssl ];
          };
        }
      );
    };
}
