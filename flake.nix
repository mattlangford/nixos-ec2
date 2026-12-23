{
  description = "NixOS on EC2: reusable Rust provision + deploy tooling, plus my box";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    disko = {
      url = "github:nix-community/disko";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, disko, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      # A single self-contained CLI you can `nix run` from any flake project.
      # It reads .ec2.nix from $PWD and inspects the flake there, so it operates
      # on whatever project you run it in.
      mkEc2 = pkgs: pkgs.rustPlatform.buildRustPackage {
        pname = "ec2";
        version = "0.1.0";
        src = pkgs.lib.fileset.toSource {
          root = ./.;
          fileset = pkgs.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./tests ];
        };
        cargoLock.lockFile = ./Cargo.lock;
        nativeBuildInputs = [ pkgs.makeWrapper ];
        postFixup = ''
          wrapProgram $out/bin/ec2 --prefix PATH : ${
            pkgs.lib.makeBinPath (with pkgs; [
              awscli2 openssh rsync coreutils findutils gnused gawk gnugrep git
            ])
          }
        '';
        meta = {
          description = "Provision and deploy NixOS flakes to AWS EC2";
          mainProgram = "ec2";
        };
      };
    in
    {
      nixosConfigurations.web = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux"; # use aarch64-linux for Graviton (t4g/m6g/...)
        modules = [
          disko.nixosModules.disko
          ./configuration.nix
          ./hardware-configuration.nix
        ];
      };

      packages = forAllSystems (pkgs: {
        default = mkEc2 pkgs;
        ec2 = mkEc2 pkgs;
      });

      apps = forAllSystems (pkgs: {
        default = { type = "app"; program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.ec2}/bin/ec2"; };
        ec2 = { type = "app"; program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.ec2}/bin/ec2"; };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            clippy
            rustfmt
            self.packages.${pkgs.stdenv.hostPlatform.system}.ec2
          ];
        };
      });
    };
}
