# nixos-ec2

Provision and deploy NixOS flakes to AWS EC2 with one small Rust tool:

```sh
ec2 up        # create the instance if missing, then install NixOS on it
ec2 deploy    # rsync the flake to the box and nixos-rebuild there
ec2 ssh       # log in
ec2 destroy   # terminate it
```

The `ec2` binary works in **any** flake that exposes a
`nixosConfigurations.<host>`. It reads the host's architecture and
security-group ports straight from the flake
(`nixpkgs.hostPlatform`, `networking.firewall.allowed{TCP,UDP}Ports`), so the
AWS resources always match what the NixOS config actually needs. A tiny
`.ec2.nix` file supplies the AWS-specific bits (region, instance type, TTL…).

Everything a VM is — users, nginx, Postgres, your app — is already declared in
the NixOS config, so "it all comes up right" is just a matter of installing the
config. That is what `ec2 up` does, via
[nixos-anywhere](https://github.com/nix-community/nixos-anywhere) +
[disko](https://github.com/nix-community/disko).

---

## Quick start (this repo)

```sh
aws configure        # one-time: AWS credentials

nix develop          # puts `ec2` (and cargo/rustc/clippy) on PATH
ec2 up               # launch EC2 + install NixOS (wipes the root disk)
ec2 deploy           # after editing configuration.nix
ec2 ssh
ec2 destroy -y       # tear it down
```

`ec2` is a flake package/app, so you can also run it without entering a shell:

```sh
nix run .#ec2 -- up
nix run .            # the default app is ec2
```

## Using it from another flake project

Say you have a flake for a temporary RSVP site with a Postgres database. The
flake already declares the machine:

```nix
# flake.nix
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
  inputs.disko.url = "github:nix-community/disko";
  inputs.disko.inputs.nixpkgs.follows = "nixpkgs";
  outputs = { nixpkgs, disko, ... }: {
    nixosConfigurations.rsvp = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        disko.nixosModules.disko
        ./configuration.nix
        ./disk-config.nix
        ./hardware-configuration.nix
      ];
    };
  };
}
```

```nix
# configuration.nix (excerpt): the database is just part of the machine
{
  services.postgresql.enable = true;
  services.postgresql.ensureDatabases = [ "rsvp" ];
  services.postgresql.ensureUsers = [ { name = "rsvp"; ensureDBOwnership = true; } ];

  services.nginx.enable = true;
  services.nginx.virtualHosts."rsvp" = {
    locations."/".proxyPass = "http://127.0.0.1:8080";
  };

  networking.firewall.allowedTCPPorts = [ 80 443 ];
  # your app as a NixOS service / systemd unit ...
}
```

Add one file and point `ec2` at the flake:

```nix
# .ec2.nix
{
  project = "rsvp";
  host = "rsvp";          # nixosConfigurations.rsvp
  region = "us-east-2";
  instanceType = "t3.small";
  diskSizeGB = 20;
  ttl = "1d";             # auto-destroy after a day (see `ec2 gc`)
}
```

Then either run it straight from this repo:

```sh
nix run github:mattlangford/nixos-ec2#ec2 -- up      # create + install
nix run github:mattlangford/nixos-ec2#ec2 -- host    # -> ec2-...compute.amazonaws.com
```

or add it as an input so `ec2` is in the project's devShell:

```nix
{
  inputs.ec2.url = "github:mattlangford/nixos-ec2";
  outputs = { self, nixpkgs, ec2, ... }: {
    devShells.x86_64-linux.default = nixpkgs.legacyPackages.x86_64-linux.mkShell {
      packages = [ ec2.packages.x86_64-linux.ec2 ];
    };
  };
}
```

```sh
nix develop
ec2 up        # nixos-anywhere installs the config; Postgres comes up on boot
ec2 deploy    # push config edits later
ec2 destroy -y
```

`ec2` reads `.ec2.nix` and the flake in the **current directory**, so the same
binary serves every project.

Runnable starting points live in [`examples/`](./examples): [`minimal/`](./examples/minimal)
(nginx + SSH) and [`rsvp/`](./examples/rsvp) (Postgres, 1-day TTL).

### Temporary instances

Set a `--ttl` (or `ttl` in `.ec2.nix`) and `ec2 up` tags the instance with a
`DestroyAfter` timestamp:

```sh
ec2 up --ttl 8h        # gone after 8 hours
ec2 gc                 # terminate everything for this project past its TTL
```

Run `ec2 gc` from cron/CI to sweep expired boxes across all projects.
`ec2 list` shows what this project currently has running.

## Commands

| Command | What it does |
| --- | --- |
| `up` | Provision if missing, then `nixos-anywhere` install (wipes disk). |
| `provision` | Create the instance if missing; no install. |
| `install` | Run `nixos-anywhere` against the existing instance. |
| `deploy` | rsync the working tree to `/root/<project>` and `nixos-rebuild switch`. |
| `check` | Evaluate the flake's system locally. |
| `ssh` | SSH to root on the box. |
| `host` / `host --ip` | Print the public DNS name / IP. |
| `status` / `list` | Show one instance / all instances for this project. |
| `destroy` | Terminate; `--all` also deletes the SG, key pair and Elastic IP. |
| `gc` | Terminate managed instances whose TTL has expired. |
| `config` | Print the fully-resolved settings as JSON. |

Common flags: `--host-name`, `--address`, `--name`, `--project`, `--region`,
`--ttl`, `--recreate`, `--all`, `--ip`, `--file`, `-y`.

## `.ec2.nix` reference

A plain Nix attrset; every key is optional.

| Key | Default | Meaning |
| --- | --- | --- |
| `project` | git dir name | Prefix/isolation tag; scopes `list`/`destroy`/`gc`. |
| `host` | auto if the flake has one config | `nixosConfigurations.<host>`. |
| `name` | `<project>-<host>` | EC2 `Name` tag. |
| `region` | `us-east-2` | AWS region. |
| `instanceType` | `t3.small` | EC2 type (`ARCH` comes from the flake). |
| `diskSizeGB` / `volumeType` | `30` / `gp3` | Root EBS volume. |
| `targetUser` | `ec2-user` | Login user on the fresh instance. |
| `sshKey` / `keyName` | `~/.ssh/<keyName>` / `name` | SSH key pair (generated + imported if absent). |
| `vpcId` / `subnetId` | default VPC | Network to launch into. |
| `allowCidr` | `0.0.0.0/0` | Ingress CIDR. |
| `enableEip` | `false` | Allocate a stable Elastic IP. |
| `portsTcp` / `portsUdp` | `[]` | Extra ports beyond the flake's firewall. |
| `ttl` | – | Auto-destroy after e.g. `30m`, `8h`, `2d`. |
| `hardwareConfig` | `./hardware-configuration.nix` | `nixos-anywhere --generate-hardware-config` target (empty to skip). |
| `nixosAnywhereRev` | pinned rev | nixos-anywhere revision to run. |
| `remoteDir` | `/root/<project>` | Where the tree is synced on the box. |
| `amiId` / `amiSsmParam` | Amazon Linux 2023 (by arch) | Override the base AMI. |
| `extraTags` | – | `Key=Value,Key2=Value2`. |
| `securityGroupName` | `<name>-sg` | Security group name. |

`EC2_*` environment variables override the file (e.g. `EC2_REGION`,
`EC2_INSTANCE_TYPE`), and CLI flags win over both.

## How it works

1. `ec2` evaluates the target flake (`.ec2.nix` + `nix eval`) to learn the host,
   architecture and firewall ports. Nothing is hard-coded per project.
2. `provision` creates the key pair, a security group with exactly those ports
   (plus 22), and the instance — reusing any instance tagged `Name=<name>`.
3. `up` runs `nixos-anywhere` over SSH to kexec into the NixOS installer and
   lay down `disko` + your config. Services (including any database) start on
   first boot.
4. `deploy` rsyncs the tree to the box and runs `nixos-rebuild switch` there, so
   build artefacts come from `cache.nixos.org` instead of your laptop.

## Development

See [`AGENTS.md`](./AGENTS.md) for build/test commands, architecture,
dependency policy and contribution notes.

