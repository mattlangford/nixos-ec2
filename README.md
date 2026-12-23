# nixos-ec2

Provision and deploy NixOS flakes to AWS EC2 with one small Rust tool:

```sh
ec2 up        # create the instance if missing, then install NixOS on it
ec2 deploy    # rsync the flake to the box and nixos-rebuild there
ec2 ssh       # log in
ec2 destroy   # terminate it
```

The `ec2` binary works with any flake that exposes a
`nixosConfigurations.<host>` **that can boot on EC2** — i.e. a disk layout from
[disko](https://github.com/nix-community/disko) and a bootloader that installs
removable (`boot.loader.grub.efiInstallAsRemovable = true`). It reads the
machine's architecture, firewall ports and AWS settings straight from the
evaluated NixOS config (`nixpkgs.hostPlatform`,
`networking.firewall.allowed{TCP,UDP}Ports`, and the `ec2Host` options from
[`module.nix`](./module.nix)) — so the AWS resources always match what the
config declares. The base image is Amazon Linux 2023, so the pre-install login
user is `ec2-user`.

Import the module and set the options you care about; that is the whole config:

```nix
# configuration.nix
{
  ec2Host = {
    project = "rsvp";
    region = "us-east-2";
    instanceType = "t3.small";
  };
}
```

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

Add the tool as an input and import its module:

```nix
# flake.nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    disko = { url = "github:nix-community/disko"; inputs.nixpkgs.follows = "nixpkgs"; };
    ec2.url = "github:mattlangford/nixos-ec2";
  };

  outputs = { nixpkgs, disko, ec2, ... }: {
    nixosConfigurations.rsvp = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        disko.nixosModules.disko
        ec2.nixosModules.ec2          # <- provides the `ec2Host` options
        ./configuration.nix
        ./hardware-configuration.nix
      ];
    };
  };
}
```

```nix
# configuration.nix — the database and the AWS settings live together
{
  ec2Host = {
    project = "rsvp";
    region = "us-east-2";
    instanceType = "t3.small";
    diskSizeGB = 20;
  };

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

Because the tool is already an input, put it in the devShell too:

```nix
{
  devShells.x86_64-linux.default =
    nixpkgs.legacyPackages.x86_64-linux.mkShell {
      packages = [ ec2.packages.x86_64-linux.ec2 ];
    };
}
```

```sh
nix develop
ec2 up        # nixos-anywhere installs the config; Postgres comes up on boot
ec2 host      # -> ec2-...compute.amazonaws.com
ec2 deploy    # push config edits later
ec2 destroy -y
```

Or skip the flake input and run it straight from GitHub:

```sh
nix run github:mattlangford/nixos-ec2#ec2 -- up
```

`ec2` evaluates the flake in the **current directory**, so the same binary
serves every project. A flake that doesn't import the module still works, using
the built-in defaults (override per run with `--instance-type`, `--region`, …).

Runnable starting points live in [`examples/`](./examples): [`minimal/`](./examples/minimal)
(nginx + SSH) and [`rsvp/`](./examples/rsvp) (Postgres + static assets).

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
| `destroy` | Terminate; `--all` also deletes the security group and key pair. |
| `config` | Print the fully-resolved settings as JSON. |

Common flags: `--host-name`, `--address`, `--name`, `--project`, `--region`,
`--instance-type`, `--provisioning-instance-type`, `--recreate`, `--all`,
`--ip`, `-y`, `-v`/`--verbose`.

`--verbose` (`-v`) prints every external command before it runs — `aws`, `nix`,
`nixos-anywhere`, `ssh`, `rsync`, `ssh-keygen` — shell-quoted so you can copy
and re-run it. Handy for seeing exactly what `ec2 ssh`/`up`/`deploy` do.

## `ec2Host` options

Defined in [`module.nix`](./module.nix). Every option has a default, so set only
what you need.

| Option | Default | Meaning |
| --- | --- | --- |
| `project` | git dir name | Isolation tag; scopes `list`/`destroy`. |
| `name` | `<project>-<host>` | EC2 `Name` tag. |
| `region` | `us-east-2` | AWS region. |
| `instanceType` | `t3.small` | EC2 instance type the box ends up running as. |
| `provisioningInstanceType` | `null` | Type used for the install, before resizing to `instanceType`. `null` picks by arch (`t3.small` / `t4g.small`). |
| `diskSizeGB` | `30` | Root EBS volume size (`gp3`). |
| `sshKey` / `keyName` | `null` / name | SSH key pair (generated + imported if absent). |
| `targetUser` | `ec2-user` | Login user nixos-anywhere uses before the install. |
| `allowCidr` | `0.0.0.0/0` | CIDR allowed to reach SSH / HTTP / HTTPS / WireGuard. |

CLI flags (`--instance-type`, `--region`, `--name`, `--project`,
`--host-name`) override the flake for a single run.

The architecture comes from the flake (`nixpkgs.hostPlatform`), so pick a
matching family (`t4g`/`m6g` for `aarch64-linux`). Other fixed choices: `gp3`
disks, the account's default VPC, and the Amazon Linux 2023 AMI for the flake's
architecture.

## How it works

1. `ec2` evaluates the target flake — `config.ec2Host`, the host architecture
   and the firewall ports, all gathered in a single `nix eval` — to learn the
   host and its AWS settings. Nothing is hard-coded per project.
2. `provision` creates the key pair, a security group with exactly those ports
   (plus 22), and the instance — reusing any instance tagged `Name=<name>`. It
   launches at `provisioningInstanceType` (2 GiB by default) so the NixOS
   installer's ~430 MiB initrd fits in RAM; this is what lets a `t3.micro`
   runtime box install at all.
3. `up` runs `nixos-anywhere` over SSH to kexec into the NixOS installer and
   lay down `disko` + your config. Services (including any database) start on
   first boot.
4. `up`/`install` then **resize** the box to `instanceType` (stop → modify type
   → start). `provision` alone stops after step 2, leaving the box sized for a
   later `install`.
5. `deploy` rsyncs the tree to the box and runs `nixos-rebuild switch` there, so
   build artefacts come from `cache.nixos.org` instead of your laptop. Local
   `path:` flake inputs (e.g. a dev checkout of this tool) are unresolvable on
   the box, so `deploy` syncs each one and passes it as `--override-input`. Use a
   `github:` input in production.

## Addresses

The instance gets an **ephemeral** public IPv4 — no Elastic IP — so stopping and
starting it changes the address. Don't hard-code it; `ec2 host` always prints
the current one, and `ec2 ssh`/`deploy` look it up. For a stable hostname,
allocate an Elastic IP and associate it in the console, or point a DNS record at
the box with dynamic DNS (this repo's own config uses `services.ddclient`).

Note that the provisioning resize itself is a stop/start (two cycles per `up`:
up to the provisioning type, then down to `instanceType`), so the address
definitely changes during a first install. `ec2 host` re-resolves, DDNS clients
re-point, and ACME retries — an Elastic IP avoids the churn entirely.

## Troubleshooting

**`Kexec failed` / `kexec --load`.** The instance was too small to load the
NixOS installer's ~430 MiB initrd into RAM. The default
`provisioningInstanceType` (`t3.small`/`t4g.small`, 2 GiB) avoids this; if you
hard-set a smaller one, raise it (e.g. `t3.medium`) or remove the option to go
back to auto.

**ssh on macOS.** The tool bundles the pinned OpenSSH only on Linux; on macOS it
uses the system `ssh`, so Apple-only `~/.ssh/config` options such as
`UseKeychain` work. If your `ssh` is something else and rejects your config, set
`EC2_SSH=/usr/bin/ssh`, or add `IgnoreUnknown UseKeychain` to the top of
`~/.ssh/config`.

## Development

See [`AGENTS.md`](./AGENTS.md) for build/test commands, architecture,
dependency policy and contribution notes.
