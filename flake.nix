{
  # mentat: a Datomic-like store, embedded on SQLite (moving to Turso).
  #   nix build .#mentat-cli        # CLI on the Turso store (crates/sqlite/cli)
  #   nix develop                   # dev shell: rust + rusqlite build deps
  description = "mentat - Datomic-like store, embedded on SQLite";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, flake-utils, rust-overlay }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        overlays = [ (import rust-overlay) ];
        pkgs = import nixpkgs {
          inherit system overlays;
        };

        # Rust toolchain, pinned to match rust-toolchain.toml. Bump both
        # together. The published library crates keep their own rust-version
        # in Cargo.toml.
        rustToolchain = pkgs.rust-bin.stable."1.96.0".default.override {
          extensions = [ "rust-src" "rust-analyzer" "clippy" "rustfmt" ];
        };

        pkgConfigPath = pkgs.lib.makeSearchPathOutput "dev" "lib/pkgconfig" [
          pkgs.openssl
          pkgs.zlib
        ];

        # Cargo package version, read from [workspace.package] in Cargo.toml
        # (single source of truth; never a hardcoded literal that can drift).
        cargoVersion =
          (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

        # Rust binaries built with cargo from the workspace. Impure fetch (no
        # vendored cargoHash yet).
        mkCargoBin = { pname, cargoPkg }:
          pkgs.stdenv.mkDerivation {
            inherit pname;
            version = cargoVersion;
            src = ./.;
            nativeBuildInputs = with pkgs; [ rustToolchain pkg-config ];
            buildInputs = with pkgs; [ openssl openssl.dev zlib ];
            PKG_CONFIG_PATH = pkgConfigPath;
            __noChroot = true;
            buildPhase = ''
              runHook preBuild
              export CARGO_HOME=$(mktemp -d)
              cargo build --release --locked -p ${cargoPkg}
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              mkdir -p $out/bin
              # cargo bin name may differ from the crate name; copy any release
              # binary that matches the expected bin target.
              for b in ${pname} ${cargoPkg}; do
                if [ -x "target/release/$b" ]; then cp "target/release/$b" $out/bin/; fi
              done
              test -n "$(ls -A $out/bin 2>/dev/null)" || (echo "ERROR: no binary produced for ${pname}" >&2; exit 1)
              runHook postInstall
            '';
            meta = with pkgs.lib; {
              description = "${pname} (mentat)";
              homepage = "https://codeberg.org/gregburd/mentat";
              license = licenses.asl20;
              platforms = platforms.linux;
            };
          };

      in
      {
        # Development shell: rust + rusqlite build deps.
        devShells.default = pkgs.mkShell {
          buildInputs = with pkgs; [
            rustToolchain
            pkg-config
            git
            openssl
            openssl.dev
            zlib
            zlib.dev
            sqlite
          ];
          PKG_CONFIG_PATH = pkgConfigPath;
          shellHook = ''
            export CARGO_HOME="$PWD/.cargo"
            mkdir -p "$CARGO_HOME"
            echo "mentat dev shell"
            echo "Rust:  $(rustc --version)"
            echo "Build the CLI:  cargo build -p mentat_cli"
            echo "Test:           cargo test"
          '';
        };

        # Alias for the previous name of the default shell.
        devShells.sqlite = self.devShells.${system}.default;

        packages = {
          default = self.packages.${system}.mentat-cli;

          # The CLI on the Turso store (crates/sqlite/cli, crate `mentat_cli`).
          mentat-cli = mkCargoBin { pname = "mentat-cli"; cargoPkg = "mentat_cli"; };
        };

        checks = {
          mentat-cli = self.packages.${system}.mentat-cli;
        };
      }
    );
}
