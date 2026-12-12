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

      # The one Rust toolchain, from rust-toolchain.toml: package build, dev
      # shell and lint hooks.
      rustToolchainFor = system: (pkgsFor system).rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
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
          rustToolchain = rustToolchainFor system;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rustToolchain;
            rustc = rustToolchain;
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
                ./src
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            # libsqlite3-sys links the system SQLite when the build sets
            # LIBSQLITE3_SYS_USE_PKG_CONFIG, as the Nix build does, even with
            # rusqlite's `bundled` feature on. Give it nixpkgs' SQLite.
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.sqlite ];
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
