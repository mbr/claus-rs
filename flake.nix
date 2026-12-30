{
  inputs = {
    nixpkgs.url = "nixpkgs/nixos-26.11";
    fenix = {
      url = "fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils.url = "flake-utils";
  };

  outputs =
    {
      self,
      nixpkgs,
      fenix,
      flake-utils,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        stable = fenix.packages.${system}.stable;
        buildToolchain = stable.minimalToolchain;
        devToolchain = stable.withComponents [
          "cargo"
          "clippy"
          "rust-analyzer"
          "rust-src"
          "rustc"
          "rustfmt"
        ];
        platform = pkgs.makeRustPlatform {
          cargo = buildToolchain;
          rustc = buildToolchain;
        };
        cargoToml = pkgs.lib.importTOML ./Cargo.toml;
      in
      {
        packages.default = platform.buildRustPackage {
          pname = cargoToml.package.name;
          inherit (cargoToml.package) version;
          src = pkgs.lib.cleanSource ./.;
          cargoLock.lockFile = ./Cargo.lock;
          buildFeatures = [ "cli" ];

          # Avoid runtime references from embedded toolchain source paths.
          RUSTFLAGS = "--remap-path-prefix=${buildToolchain}=/rustc";
          buildInputs = [ pkgs.aws-lc ];
          nativeBuildInputs = [ pkgs.pkg-config ];
          nativeCheckInputs = [
            pkgs.nixfmt
            pkgs.prettier
            stable.clippy
            stable.rustfmt
          ];

          checkPhase = ''
            runHook preCheck
            # Rustls initializes the system verifier even for offline client tests.
            export SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt
            ./check.sh
            ./test.sh
            runHook postCheck
          '';

          postInstall = ''
            mkdir -p "$out/share"
            cp -r target/doc "$out/share/doc"
          '';

          meta = {
            inherit (cargoToml.package) description;
            mainProgram = "claus-pretty-print";
          };
        };

        devShells.default = pkgs.mkShell {
          inputsFrom = [ self.packages.${system}.default ];
          packages = [ devToolchain ];
        };
      }
    );
}
