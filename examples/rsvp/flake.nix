{
  description = "Temporary RSVP site (Postgres + nginx) provisioned with ec2";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    disko = {
      url = "github:nix-community/disko";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # In a real project: github:mattlangford/nixos-ec2 (the examples use the local checkout).
    ec2.url = "path:../..";
  };

  outputs = { nixpkgs, disko, ec2, ... }: {
    nixosConfigurations.rsvp = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        disko.nixosModules.disko
        ec2.nixosModules.ec2
        ./configuration.nix
        ./hardware-configuration.nix
      ];
    };
  };
}
