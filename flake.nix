{
  description = "Discord bot for the Freminal project";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    precommit = {
      url = "github:FredSystems/pre-commit-checks";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      precommit,
      ...
    }:
    let
      inherit (nixpkgs) lib;
      systems = precommit.lib.supportedSystems;

      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ precommit.overlays.rust ];
        };

      # The Rust toolchain from rust-toolchain.toml, for the dev shell and lint
      # hooks.
      rustToolchainFor = system: (pkgsFor system).rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

      # The same channel with the minimal profile, for the package build. The
      # full toolchain carries rust-src, and panic locations in std then embed
      # its store path in the binary, which makes the whole toolchain a runtime
      # dependency of the package.
      buildToolchainFor =
        system:
        (pkgsFor system).rust-bin.fromRustupToolchain {
          inherit ((lib.importTOML ./rust-toolchain.toml).toolchain) channel;
          profile = "minimal";
        };
    in
    {
      overlays.default = final: _prev: {
        freminal-bot = self.packages.${final.stdenv.hostPlatform.system}.freminal-bot;
      };

      nixosModules.default = import ./nix/nixos-module.nix { inherit self; };

      packages = lib.genAttrs systems (
        system:
        let
          pkgs = pkgsFor system;
          buildToolchain = buildToolchainFor system;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = buildToolchain;
            rustc = buildToolchain;
          };
        in
        rec {
          default = freminal-bot;
          freminal-bot = rustPlatform.buildRustPackage {
            pname = "freminal-bot";
            version = (lib.importTOML ./Cargo.toml).package.version;
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./clippy.toml
                ./layout.toml
                ./src
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            # libsqlite3-sys links the system SQLite when the build sets
            # LIBSQLITE3_SYS_USE_PKG_CONFIG, as the Nix build does, even with
            # rusqlite's `bundled` feature on. Give it nixpkgs' SQLite.
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.sqlite ];
            # Fails the build if the binary ever references the compiler again.
            disallowedReferences = [ buildToolchain ];
            meta = {
              description = "Discord bot for the Freminal project: GitHub forum sync, release feeds and contributor roles";
              homepage = "https://github.com/fredsystems/freminal-bot";
              license = lib.licenses.mit;
              mainProgram = "freminal-bot";
            };
          };
        }
      );

      checks = lib.genAttrs systems (system: {
        pre-commit = precommit.lib.mkCheck {
          inherit system;
          src = ./.;
          check_rust = true;
          rustToolchain = rustToolchainFor system;
        };
      });

      devShells = lib.genAttrs systems (
        system:
        let
          pkgs = pkgsFor system;
          chk = self.checks.${system}.pre-commit;
        in
        {
          default = pkgs.mkShell {
            packages = [
              (rustToolchainFor system)
              pkgs.cargo-machete
              pkgs.sqlite
            ]
            ++ chk.enabledPackages;
            inherit (chk) shellHook;
          };
        }
      );
    };
}
