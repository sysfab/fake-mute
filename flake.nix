{
    inputs = {
        nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
        rust-overlay = {
            url = "github:oxalica/rust-overlay";
            inputs.nixpkgs.follows = "nixpkgs";
        };
    };

    outputs = { self, nixpkgs, rust-overlay }:
        let
            systems = [
                "x86_64-linux"
                "aarch64-linux"
                "x86_64-darwin"
                "aarch64-darwin"
            ];
            forAllSystems = f:
                nixpkgs.lib.genAttrs systems (system:
                    f (import nixpkgs {
                        inherit system;
                        overlays = [ (import rust-overlay) ];
                    })
                );
        in
        {
            devShells = forAllSystems (pkgs:
                let
                    rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
                in
                {
                    default = pkgs.mkShell {
                        packages = [
                            rustToolchain
                            pkgs.binaryen
                            pkgs.pkg-config
                        ];

                        WASM_OPT = "${pkgs.binaryen}/bin/wasm-opt";

                        shellHook = ''
                            export PATH="$HOME/.cargo/bin:$PATH"
                        '';
                    };
                }
            );
        };
}
