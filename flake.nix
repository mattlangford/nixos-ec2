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
      # It reads config.ec2Host and inspects the flake there, so it operates
      # on whatever project you run it in.
      mkEc2 = pkgs:
        let
          # On macOS use the system ssh: it understands Apple-only options in
          # ~/.ssh/config such as `UseKeychain`, which upstream OpenSSH rejects.
          # Linux has no system ssh, so bundle the pinned one there.
          runtimeDeps = (with pkgs; [
            awscli2 rsync coreutils findutils gnused gawk gnugrep git
          ]) ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.openssh ];
        in
        pkgs.rustPlatform.buildRustPackage {
          pname = "ec2";
          version = "0.1.0";
          src = pkgs.lib.fileset.toSource {
            root = ./.;
            fileset = pkgs.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./tests ];
          };
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = [ pkgs.makeWrapper ];
          postFixup = ''
            wrapProgram $out/bin/ec2 --prefix PATH : ${pkgs.lib.makeBinPath runtimeDeps}
          '';
          meta = {
            description = "Provision and deploy NixOS flakes to AWS EC2";
            mainProgram = "ec2";
          };
        };
    in
    {
      nixosModules.ec2 = ./module.nix;

      nixosConfigurations.web = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux"; # use aarch64-linux for Graviton (t4g/m6g/...)
        modules = [
          disko.nixosModules.disko
          ./module.nix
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
