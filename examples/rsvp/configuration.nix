{ modulesPath, pkgs, ... }:
{
  imports = [
    (modulesPath + "/profiles/qemu-guest.nix")
    ./disk-config.nix
  ];

  networking.hostName = "rsvp";

  # AWS settings for the ec2 tool (reads config.ec2Host).
  ec2Host = {
    project = "rsvp";
    region = "us-east-2";
    instanceType = "t3.small";
    diskSizeGB = 20;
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

  # --- Postgres: the database is just part of the machine ------------------
  services.postgresql = {
    enable = true;
    ensureDatabases = [ "rsvp" ];
    ensureUsers = [
      { name = "rsvp"; ensureDBOwnership = true; }
    ];
    # Demo only: trust local connections so the API needs no password.
    authentication = ''
      local all all trust
      host  all all 127.0.0.1/32 trust
      host  all all ::1/128 trust
    '';
  };

  # --- The app: a tiny Python API, backed by Postgres ----------------------
  systemd.services.rsvp-api = {
    wantedBy = [ "multi-user.target" ];
    after = [ "postgresql.service" ];
    requires = [ "postgresql.service" ];
    serviceConfig = {
      ExecStart = "${pkgs.python3.withPackages (ps: [ ps.psycopg2 ])}/bin/python ${./api.py}";
      DynamicUser = true;
      Restart = "on-failure";
    };
  };

  # --- nginx serves the static site and proxies /api/ to the service -------
  # `./www` is a store path: these files ship as part of the NixOS config and
  # are swapped in on every `ec2 deploy`.
  services.nginx = {
    enable = true;
    virtualHosts."_" = {
      root = ./www;
      locations."/api/".proxyPass = "http://127.0.0.1:8000";
      locations."/api/".recommendedProxySettings = true;
      locations."/".tryFiles = "$uri $uri/ /index.html";
    };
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
