{ modulesPath, ... }:
{
  imports = [
    (modulesPath + "/profiles/qemu-guest.nix")
    ./disk-config.nix
  ];

  networking.hostName = "rsvp";

  boot.loader.grub = {
    efiSupport = true;
    efiInstallAsRemovable = true;
  };

  services.openssh.enable = true;
  users.users.root.openssh.authorizedKeys.keys = [
    # >>> replace with your own public key (ssh-ed25519 AAAA... you@example.com)
    "ssh-ed25519 AAAA...REPLACE-ME you@example.com"
  ];

  # --- The database is just part of the machine ---------------------------
  # nixos-anywhere installs this config and Postgres creates the database and
  # role on first boot, so `ec2 up` brings the whole thing up at once.
  services.postgresql = {
    enable = true;
    ensureDatabases = [ "rsvp" ];
    ensureUsers = [
      { name = "rsvp"; ensureDBOwnership = true; }
    ];
  };

  # Put your app here as a NixOS service / systemd unit, e.g.:
  #   systemd.services.rsvp = {
  #     wantedBy = [ "multi-user.target" ];
  #     serviceConfig.EnvironmentFile = "/run/secrets/rsvp.env";
  #     script = "${pkgs.my-rsvp-app}/bin/rsvp";
  #   };

  services.nginx.enable = true;
  services.nginx.virtualHosts."_" = {
    locations."/".return = "200 'RSVP server is up';";
  };

  networking.firewall.allowedTCPPorts = [ 22 80 443 ];

  nix.settings.experimental-features = [ "nix-command" "flakes" ];
  system.stateVersion = "26.11";
}
