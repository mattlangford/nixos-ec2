# Examples

Two flakes that show the expected shape of an `ec2` project:

- [`minimal/`](./minimal) — the smallest useful NixOS box (nginx + SSH).
- [`rsvp/`](./rsvp) — an RSVP site with Postgres, a tiny Python API and static
  `www/` assets.

Each one is:

1. a `flake.nix` exposing `nixosConfigurations.<host>` (with
   [disko](https://github.com/nix-community/disko) for partitioning) that
   imports `nixosModules.ec2`, and
2. AWS settings in `configuration.nix`:

   ```nix
   ec2Host = {
     project = "rsvp";
     region = "us-east-2";
     instanceType = "t3.small";
   };
   ```

`ec2` reads the architecture and firewall ports from the evaluated NixOS config
(the same config that builds the machine), and the AWS settings from
`config.ec2Host`.

The examples reference this repo with a `path:../..` input; a real project would
use `github:<you>/nixos-ec2`.

## A note on tiny instances

`minimal/` sets `instanceType = "t3.micro"`, which is too small to load the
NixOS installer's initrd on its own. `ec2` provisions at `t3.small` (2 GiB) for
the install and then resizes the running box down to `t3.micro`, so the example
installs fine and still runs cheap. Override the install size with
`ec2Host.provisioningInstanceType` or `--provisioning-instance-type` if needed.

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
nix run ../..#ec2 -- provision          # create EC2 + install NixOS (wipes the disk)
nix run ../..#ec2 -- host        # print the public hostname
nix run ../..#ec2 -- destroy -y  # tear it down
```

Or, in a real project, reference the tool by URL instead of a local path:

```sh
nix run github:mattlangford/nixos-ec2#ec2 -- provision
```

and import the module / add it to the devShell (see the main
[README](../README.md#using-it-from-another-flake-project)).

## Before you use one

Replace the placeholder SSH key in `configuration.nix` (`users.users.root.…`)
with your own public key — that is what lets you log in after the install.
