# NixOS options consumed by the `ec2` tool. Import this module in your flake and
# the tool reads `config.ec2Host`.
#
#   modules = [ inputs.ec2.nixosModules.ec2 ./configuration.nix ];
#   # then in configuration.nix:
#   ec2Host.instanceType = "t3.small";
{ lib, ... }:
{
  options.ec2Host = {
    project = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Isolation tag; scopes `ec2 list` / `destroy`.";
    };

    name = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "EC2 Name tag. Defaults to <project>-<host>.";
    };

    region = lib.mkOption {
      type = lib.types.str;
      default = "us-east-2";
      description = "AWS region to provision in.";
    };

    instanceType = lib.mkOption {
      type = lib.types.str;
      default = "t3.small";
      description = "EC2 instance type.";
    };

    provisioningInstanceType = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Instance type used while installing (kexec + remote build). `null` picks
        a type with enough RAM for the flake's architecture (t3.medium /
        t4g.medium). The instance is resized to `instanceType` once the install
        finishes. Raise it if the remote build runs out of memory.
      '';
    };

    buildOn = lib.mkOption {
      type = lib.types.enum [ "local" "remote" "auto" ];
      default = "remote";
      description = ''
        Where nixos-anywhere builds the system: `remote` builds on the target
        installer, `local` builds on this machine and copies the closure (use it
        if the installer runs out of memory), `auto` lets nixos-anywhere decide.
      '';
    };

    diskSizeGB = lib.mkOption {
      type = lib.types.ints.positive;
      default = 30;
      description = "Root EBS volume size, in GiB.";
    };

    sshKey = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Path to the private SSH key. Defaults to ~/.ssh/<keyName>. A leading
        `~/` is expanded to $HOME.
      '';
    };

    keyName = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "AWS key pair name. Defaults to the instance name.";
    };

    targetUser = lib.mkOption {
      type = lib.types.str;
      default = "ec2-user";
      description = "Login user nixos-anywhere connects as before the install.";
    };

    allowCidr = lib.mkOption {
      type = lib.types.str;
      default = "0.0.0.0/0";
      description = "CIDR allowed to reach the TCP/UDP ports this config opens.";
    };
  };
}
