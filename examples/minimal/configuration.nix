{ modulesPath, ... }:
{
  imports = [
    (modulesPath + "/profiles/qemu-guest.nix")
    ./disk-config.nix
  ];

  networking.hostName = "minimal";

  # AWS settings for the ec2 tool (reads config.ec2Host).
  ec2Host = {
    project = "minimal";
    region = "us-east-2";
    instanceType = "t3.micro";
  };

  boot.loader.grub = {
    efiSupport = true;
    efiInstallAsRemovable = true;
  };

  services.openssh.enable = true;
  users.users.root.openssh.authorizedKeys.keys = [
    # >>> replace with your own public key (ssh-ed25519 AAAA... you@example.com)
    "ssh-ed25519 AAAA...REPLACE-ME you@example.com"
  ];

  services.nginx.enable = true;
  services.nginx.virtualHosts."_" = {
    locations."/".return = "200 'hello from NixOS on EC2';";
  };

  # Let's Encrypt: retry a failed renewal sooner (the default is 15min). On a
  # fresh instance the first run often fails before DNS/DDNS has propagated, so
  # a short retry gets the cert issued sooner. Don't go below ~5min or you'll
  # hit the 5-failed-validations-per-hour limit.
  security.acme.defaults.renewIntervalFailed = "5min";

  networking.firewall.allowedTCPPorts = [ 22 80 443 ];

  # Install terminfo for every terminal (kitty, alacritty, foot, …) so ssh
  # works from whatever the client is using.
  environment.enableAllTerminfo = true;

  nix.settings.experimental-features = [ "nix-command" "flakes" ];
  system.stateVersion = "26.11";
}
