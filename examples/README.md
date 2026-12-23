# Examples

Two self-contained flakes that show what `ec2` expects from a project:

- [`minimal/`](./minimal) — the smallest useful NixOS box (nginx + SSH).
- [`rsvp/`](./rsvp) — a temporary RSVP site with Postgres and a 1-day TTL.

Each one is just:

1. a `flake.nix` exposing `nixosConfigurations.<host>` (with
   [disko](https://github.com/nix-community/disko) for partitioning), and
2. a `.ec2.nix` with the AWS-specific bits.

`ec2` reads the architecture and firewall ports from the flake and the rest from
`.ec2.nix`, so nothing here is tool-specific.

## Try one (no AWS account needed)

From an example directory, run the tool from this repo:

```sh
cd examples/minimal
nix run ../..#ec2 -- config     # show what ec2 resolved from the flake
nix run ../..#ec2 -- check      # evaluate the system configuration
```

`config` prints the resolved settings as JSON — note how `tcpPorts` comes from
`networking.firewall.allowedTCPPorts` in `configuration.nix` (plus 22).

## Actually provision one

```sh
aws configure                    # credentials
cd examples/rsvp
nix run ../..#ec2 -- up          # create EC2 + install NixOS (wipes the disk)
nix run ../..#ec2 -- host        # print the public hostname
nix run ../..#ec2 -- destroy -y  # tear it down
```

Or, in a real project, reference the tool by URL instead of a local path:

```sh
nix run github:mattlangford/nixos-ec2#ec2 -- up
```

and add it as a flake input if you want `ec2` in the devShell (see the main
[README](../README.md#using-it-from-another-flake-project)).

## Before you use one

Replace the placeholder SSH key in `configuration.nix` (`users.users.root.…`)
with your own public key — that is what lets you log in after the install.
