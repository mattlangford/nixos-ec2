# nixos-ec2

Provision and deploy NixOS flakes to AWS EC2 with one small Rust tool:

```sh
ec2 provision   # create the instance if missing, then install NixOS on it
ec2 deploy      # rsync the flake to the box and nixos-rebuild there
ec2 ssh         # log in
ec2 destroy     # terminate it
```

It works with any flake that exposes a `nixosConfigurations.<host>` that can boot
on EC2 (a [disko](https://github.com/nix-community/disko) layout and removable
EFI boot). The host's architecture, firewall ports and the `ec2Host` options are
read from the evaluated NixOS config, so the AWS resources always match it.

## Quick start (this repo)

```sh
aws configure     # one-time: AWS credentials
nix develop       # puts `ec2` (and cargo/rustc/clippy) on PATH
ec2 provision     # create + install NixOS (wipes the root disk)
ec2 deploy        # after editing configuration.nix
ec2 ssh
ec2 destroy -y    # tear it down
```

Without a dev shell: `nix run .#ec2 -- provision` (`nix run .` defaults to `ec2`).

## Using it from another flake

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    disko.url = "github:nix-community/disko";
    ec2.url = "github:mattlangford/nixos-ec2";
  };

  outputs = { nixpkgs, disko, ec2, ... }: {
    nixosConfigurations.rsvp = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        disko.nixosModules.disko
        ec2.nixosModules.ec2          # provides the `ec2Host` options
        ./configuration.nix
        ./hardware-configuration.nix
      ];
    };
    devShells.x86_64-linux.default = nixpkgs.legacyPackages.x86_64-linux.mkShell {
      packages = [ ec2.packages.x86_64-linux.ec2 ];
    };
  };
}
```

Then put the machine and its AWS settings together in `configuration.nix`:

```nix
{
  ec2Host = {
    project = "rsvp";
    region = "us-east-2";
    instanceType = "t3.small";
    diskSizeGB = 20;
  };

  services.postgresql.enable = true;
  services.postgresql.ensureDatabases = [ "rsvp" ];

  services.nginx.enable = true;
  services.nginx.virtualHosts."rsvp" = {
    locations."/".proxyPass = "http://127.0.0.1:8080";
  };

  networking.firewall.allowedTCPPorts = [ 80 443 ];
}
```

```sh
nix develop
ec2 provision   # installs the config; Postgres comes up on boot
ec2 host        # -> ec2-...compute.amazonaws.com
ec2 deploy      # push later edits
ec2 destroy -y
```

Or skip the input: `nix run github:mattlangford/nixos-ec2#ec2 -- provision`. `ec2`
evaluates the flake in the current directory, so one binary serves every project.
A flake that doesn't import the module uses built-in defaults.

Runnable examples: [`examples/minimal`](./examples/minimal),
[`examples/rsvp`](./examples/rsvp).

## Commands

| Command | What it does |
| --- | --- |
| `provision` | Create the instance if missing, then install NixOS (wipes disk). |
| `deploy` | rsync the working tree to `/root/<project>` and `nixos-rebuild switch`. |
| `check` | Evaluate the flake's system locally. |
| `ssh` / `host [--ip]` | SSH to root / print the public host. |
| `status` / `list` | Show one instance / all instances for this project. |
| `destroy` | Terminate; `--all` also deletes the security group and key pair. |
| `config` | Print the resolved settings as JSON. |

Flags: `--host-name`, `--address`, `--name`, `--project`, `--region`,
`--instance-type`, `--provisioning-instance-type`, `--recreate`, `--all`,
`--ip`, `-y`, `-v`. `-v` prints each external command (shell-quoted) before
running it.

## `ec2Host` options

Every option has a default; set only what you need.

| Option | Default | Meaning |
| --- | --- | --- |
| `project` | dir name | Isolation tag; scopes `list`/`destroy`. |
| `name` | `<project>-<host>` | EC2 `Name` tag. |
| `region` | `us-east-2` | AWS region. |
| `instanceType` | `t3.small` | Type the box ends up running as. |
| `provisioningInstanceType` | by arch | Type used during the install (a tiny box can't kexec the installer); auto-picks `t3.small`/`t4g.small`. |
| `diskSizeGB` | `30` | Root EBS volume (`gp3`). |
| `sshKey` / `keyName` | `null` / name | SSH key pair (generated + imported if absent). |
| `targetUser` | `ec2-user` | Pre-install login user. |
| `allowCidr` | `0.0.0.0/0` | CIDR allowed to reach the config's ports. |

The architecture comes from the flake (`nixpkgs.hostPlatform`), so pick a
matching family (`t4g`/`m6g` for `aarch64-linux`).

## Notes

- The instance has an **ephemeral** public IP (no Elastic IP), so stop/start —
  including the install's resize — changes the address. Use `ec2 host`; add an
  Elastic IP or DDNS (this repo uses `services.ddclient`) for a stable name.
- `deploy` syncs local `path:` flake inputs and overrides them on the remote;
  use a `github:` input in production.

## Development

See [`AGENTS.md`](./AGENTS.md).
