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
      # The crane build, shared by `packages` and `checks`.
      mkCrane =
        pkgs:
        let
          craneLib = (crane.mkLib pkgs).overrideToolchain (
            p: p.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml
          );
          # Cargo sources, plus the web UI's stylesheet, script, fonts, and
          # favicon, which the server embeds with include_str!/include_bytes!.
          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            name = "source";
            filter =
              path: type:
              craneLib.filterCargoSources path type
              || builtins.match ".*/crates/server/(src/web/[^/]+\\.(css|js)|assets/(fonts/[^/]+\\.woff2|favicon\\.svg))" path != null;
          };
          # The whole workspace builds and tests from this: crates embed and
          # read non-Rust files (test fixtures), and a server test checks the
          # tool catalog in docs/.
          checkSrc = pkgs.lib.cleanSourceWith {
            src = ./.;
            name = "source";
            filter =
              path: type:
              craneLib.filterCargoSources path type
              || pkgs.lib.hasPrefix (toString ./crates) path
              || builtins.elem path [
                (toString ./docs)
                (toString ./docs/src)
                (toString ./docs/src/content)
                (toString ./docs/src/content/docs)
                (toString ./docs/src/content/docs/reference)
                (toString ./docs/src/content/docs/reference/mcp-tools.md)
              ];
          };
          commonArgs = {
            inherit src;
            # Explicit, so neither derivation reads Cargo.lock from the dummy
            # source below (import-from-derivation).
            cargoVendorDir = craneLib.vendorCargoDeps { inherit src; };
            strictDeps = true;
            pname = "sklad";
            cargoExtraArgs = "-p sklad-cli";
            # git2's vendored OpenSSL is built from source by a perl script.
            nativeBuildInputs = [ pkgs.perl ];
            # `checks.test` runs the test suite; the image build doesn't repeat it.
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
          # The dummy crates use no dependency and crane strips the members'
          # inherited package fields, so cargo's manifest lints would flag
          # every dependency and field. The real build still checks them.
          pinnedCargoToml = craneLib.writeTOML "Cargo.toml" (
            pkgs.lib.recursiveUpdate (craneLib.cleanCargoToml { cargoToml = ./Cargo.toml; }) {
              workspace.package.version = "0.0.0";
              workspace.lints.cargo = {
                unused_dependencies = "allow";
                unused_workspace_dependencies = "allow";
                unused_workspace_package_fields = "allow";
              };
            }
          );
          depsArgs = commonArgs // {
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
              # crane drops each member's `[lints]`, so they inherit the
              # workspace's from this appended table.
              extraDummyScript = ''
                cp ${pinnedCargoToml} $out/Cargo.toml
                for f in $out/crates/*/Cargo.toml; do
                  chmod +w "$f"
                  printf '\n[lints]\nworkspace = true\n' >> "$f"
                done
              '';
            };
          };
          sklad-deps = craneLib.buildDepsOnly depsArgs;
          sklad = craneLib.buildPackage (commonArgs // { cargoArtifacts = sklad-deps; });
        in
        {
          inherit
            craneLib
            checkSrc
            commonArgs
            depsArgs
            sklad
            sklad-deps
            ;
        };
    in
    {
      packages = forAllSystems (
        { pkgs }:
        let
          inherit (mkCrane pkgs) sklad sklad-deps;
        in
        {
          inherit sklad sklad-deps;
          default = sklad;
        }
        // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          image = pkgs.dockerTools.streamLayeredImage {
            name = "sklad";
            tag = "nix";
            contents = [
              sklad
              pkgs.cacert
              # auto_push shells out to `git push` over SSH (the ssh binary
              # comes from GIT_SSH_COMMAND, so git itself needs no withSsh).
              pkgs.gitMinimal
              pkgs.openssh
              # Healthchecks run `wget --spider` against /healthz.
              pkgs.wget
              # The k3s initContainer runs a `/bin/sh -c` bootstrap script
              # (cp, chmod, touch, git clone, sklad init).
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
            # /usr/local/bin keeps stable paths that deploy manifests may call
            # directly. HOME must be writable so git/ssh don't fall back to `/`
            # on a read-only root.
            fakeRootCommands = ''
              mkdir -p usr/local/bin home/nonroot tmp
              ln -s ${sklad}/bin/sklad usr/local/bin/sklad
              chown 65532:65532 home/nonroot
              chmod 1777 tmp
            '';
            config = {
              Entrypoint = [
                "/usr/local/bin/sklad"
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
                "org.opencontainers.image.source" = "https://github.com/zebradil/sklad";
                "org.opencontainers.image.revision" = self.rev or "dirty";
              };
            };
          };
        }
      );

      # Dependency build published to the binary cache (znix.zebradil.dev) so
      # source-only changes reuse compiled third-party crates.
      legacyPackages = forAllSystems (
        { pkgs }:
        {
          public-cache = { inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) sklad-deps; };
        }
      );

      # CI (nix-ci's ci.yaml) builds `checks.<system>` as one set. Clippy and
      # tests use the dev profile, as `cargo test` does: the release profile's
      # thin LTO and single codegen unit make every test binary slow to link,
      # and it turns debug assertions off.
      checks = forAllSystems (
        { pkgs }:
        let
          inherit (pkgs.stdenv.hostPlatform) system;
          inherit (mkCrane pkgs) craneLib checkSrc commonArgs depsArgs;
          devArgs = {
            CARGO_PROFILE = "dev";
            # Debuginfo only slows down linking the integration-test binaries.
            CARGO_PROFILE_DEV_DEBUG = "0";
            cargoExtraArgs = "--locked --workspace";
            doCheck = true;
          };
          workspaceArgs =
            commonArgs
            // devArgs
            // {
              src = checkSrc;
              cargoArtifacts = craneLib.buildDepsOnly (depsArgs // devArgs);
              # Nothing builds on clippy's or the tests' target dir.
              doInstallCargoArtifacts = false;
            };
        in
        {
          build = self.packages.${system}.default;
          devShell = self.devShells.${system}.default;
          fmt = craneLib.cargoFmt { inherit (commonArgs) src pname; };
          clippy = craneLib.cargoClippy (
            workspaceArgs // { cargoClippyExtraArgs = "--all-targets -- -D warnings"; }
          );
          test = craneLib.cargoTest (
            workspaceArgs
            // {
              cargoTestExtraArgs = "--all-targets --no-fail-fast";
              # Storage, migrate and CLI tests drive real git repositories.
              nativeCheckInputs = [ pkgs.git ];
              # reqwest's client refuses to build without CA certificates, and
              # the Linux sandbox has none.
              SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
            }
          );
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
