{
  description = "Shosai (書斎) - OKF-compatible Obsidian Vault CLI";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f {
            inherit system;
            pkgs = import nixpkgs {
              inherit system;
              overlays = [ (import rust-overlay) ];
            };
          }
        );
    in
    {
      devShells = forAllSystems (
        { pkgs, system }:
        let
          isLinux = pkgs.stdenv.hostPlatform.isLinux;
          isX86_64Linux = system == "x86_64-linux";
          isAarch64Linux = system == "aarch64-linux";
          rustToolchain = (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml).override {
            targets =
              pkgs.lib.optionals isX86_64Linux [ "x86_64-unknown-linux-musl" ]
              ++ pkgs.lib.optionals isAarch64Linux [ "aarch64-unknown-linux-musl" ];
          };
        in
        {
          default = pkgs.mkShell (
            {
              packages = [
                rustToolchain
                pkgs.just
                pkgs.cargo-binstall
                pkgs.cargo-deny
                pkgs.cargo-nextest
                pkgs.jq
                pkgs.ripgrep
                pkgs.git
              ]
              ++ pkgs.lib.optionals isLinux [
                pkgs.clang
                pkgs.mold
              ];

              RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";
            }
            // pkgs.lib.optionalAttrs isX86_64Linux {
              CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER = "clang";
              CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=mold";
            }
            // pkgs.lib.optionalAttrs isAarch64Linux {
              CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER = "clang";
              CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=mold";
            }
          );
        }
      );
    };
}
