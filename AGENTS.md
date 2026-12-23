# AGENTS.md

Guidance for coding agents and maintainers working on this repo. Operator-facing
usage lives in [`README.md`](./README.md).

## What this is

- A small Rust CLI, `ec2` (`src/`), that provisions + deploys NixOS flakes to
  AWS EC2 via `nixos-anywhere`.
- [`module.nix`](./module.nix): the `ec2Host` NixOS options. Projects import it
  via `nixosModules.ec2`, and the tool reads `config.ec2Host` with `nix eval`.
- A Nix flake (`flake.nix`) that packages `ec2` and exposes the module.
- [`examples/`](./examples): standalone flakes showing the expected project
  shape.

## Build & test

```sh
cargo test
cargo clippy
nix build .#ec2     # builds the wrapped binary and runs `cargo test` in checkPhase
nix develop         # cargo, rustc, clippy, rustfmt, ec2
```

- `Cargo.toml` optimizes the `dev` profile (`opt-level = 3`, no debug info), so
  no unoptimized artefacts are ever produced.
- `nix build .#ec2` is the authoritative check: it compiles the binary and runs
  the whole test suite in `checkPhase`.
- The flake's source is a `lib.fileset` over `Cargo.toml`, `Cargo.lock`, `src/`
  and `tests/`. **Nix only sees git-tracked files**, so `git add` new files
  before `nix build` or the build fails with `file not found for module`.
- `Cargo.lock` must stay committed; the flake builds from it.

## Examples

`examples/minimal` and `examples/rsvp` are standalone flakes showing the
expected project shape (a `nixosConfigurations.<host>` that imports
`nixosModules.ec2` and sets `ec2Host`). They use a `path:../..` input for the
tool and each has its own `flake.lock`. Validate them after changes with:

```sh
nix eval --json ./examples/rsvp#nixosConfigurations.rsvp.config.ec2Host
(cd examples/rsvp && nix run ../..#ec2 -- config)
```

They contain placeholder SSH keys on purpose — never put real keys there.

## Dependency policy

Keep the dependency tree small. Direct dependencies are just:

- `clap` (derive + env) — CLI parsing.
- `serde_json` — parsing `nix eval` and `aws … --output json`.

Do **not** reintroduce:

- `anyhow` — use `src/error.rs` (`Error`, `Result`, `Context`, `bail!`,
  `anyhow!`).
- `serde`'s derive — the `config.ec2Host` JSON from `nix eval` is parsed by
  hand in `config::Ec2Options::from_value`.
- `tempfile`.

Prefer `std`. If a new dependency is unavoidable, say why in the PR/commit.

## Architecture

| Module | Responsibility |
| --- | --- |
| `module.nix` | `ec2Host` NixOS options; the reusable config surface. |
| `src/config.rs` | `ec2Host` parsing, precedence, port/arch/tag derivation (pure, unit-tested). |
| `src/cli.rs` | clap-based argument parsing. |
| `src/error.rs` | `Error`/`Result`/`Context` + `bail!`/`anyhow!` macros. |
| `src/aws.rs` | `Ec2` trait + real `AwsCli` (shells out to `aws … --output json`). |
| `src/flake.rs` | `Flake` trait + `nix eval` implementation. |
| `src/tools.rs` | `Tools` (ssh-keygen, home dir) and `Runner` (external programs). |
| `src/app.rs` | Orchestration over the traits; tested with in-memory mocks. |
| `src/lib.rs` | CLI dispatch / `run()`. |
| `src/main.rs` | Thin binary entry point. |

Design rule: **keep the logic pure and push side effects behind the traits**
(`Ec2`, `Flake`, `Runner`, `Tools`). `app.rs` takes `&dyn` implementations, so
tests inject `MockEc2`, `MockTools`, `RecRunner` and `FakeFlake` and assert on
recorded calls instead of touching AWS or Nix.

## Testing expectations

Add a test for new behavior. The provisioning tests cover the things that are
easy to get wrong:

- reuse an existing instance vs create one;
- `--recreate` terminating first;
- launching at the provisioning type, then `ensure_instance_type` resizing
  (stop → modify → start) or starting a stopped box;
- generating + importing a missing SSH key;
- `destroy --all` deleting the SG and key pair;
- exact `nixos-anywhere` / rsync / ssh argument construction;
- config precedence (CLI > `ec2Host` > defaults) and port/arch derivation.

CLI parsing is tested in `src/cli.rs`; `tests/cli_smoke.rs` exercises the real
binary (`--help`, `--version`, unknown command).

## Gotchas

- `AwsCli::authorize_ingress` tolerates only `InvalidPermission.Duplicate`;
  other errors (permissions, malformed CIDR) propagate. `run_instance_args` and
  `authorize_ingress_args` are pure and unit-tested — keep the argv building
  there so it can't regress untested.
- The flake bundles OpenSSH only on Linux; on Darwin it uses the system `ssh`
  so Apple-only `~/.ssh/config` options (`UseKeychain`) work. Don't add
  `openssh` back unconditionally to the wrapper PATH. `EC2_SSH` overrides the
  client ssh binary.
- `AwsCli` shells out to `aws … --output json` and parses it with `serde_json`;
  don't switch to text output/parsing.
- The NixOS option namespace is `ec2Host`, **not** `ec2`: NixOS reserves `ec2`
  for `amazon-options.nix` (`ec2.hvm`/`efi`/`zfs`), which is in the default
  module list. Don't rename it without checking.
- A flake that doesn't import `nixosModules.ec2` still works: `inspect` uses
  `c.ec2Host or {}` so `resolve` falls back to defaults.
- `deploy` evaluates the flake on the target, so `flake.lock` `path:` inputs
  would be unresolvable there. `app::local_flake_inputs` reads `flake.lock`,
  rsyncs each local input to `<remoteDir>/.ec2-inputs/<name>` and adds
  `--override-input <name> path:…` to the remote rebuild. The tree sync excludes
  `.ec2-inputs` so its `--delete` doesn't wipe it. Keep all of that in sync.
- `deploy` rsyncs the whole working tree, including `hardware-configuration.nix`
  (which `ec2 provision` regenerated locally for the real disk). Don't run `deploy` from
  a fresh clone before the first install — you'd push the stub.
- TCP port 22 is always opened, even if the flake doesn't list it.
- A tiny `instanceType` (e.g. `t3.micro`) cannot load the ~430 MiB NixOS
  installer initrd, so the box is launched at `provisioningInstanceType`
  (auto `t3.small`/`t4g.small`, 2 GiB) and resized to `instanceType` after the
  install. The provisioning type **must share the runtime type's
  architecture** — `modify-instance-attribute` cannot cross `t3` ↔ `t4g`; auto
  guarantees a match, a hand-set mismatch fails at AWS.
- `provision` runs the whole flow: ensure the instance, resize to
  `provisioningInstanceType`, install, then resize to `instanceType`. Keep the
  resize logic in
  `app::ensure_instance_type` (mock-tested) and the AWS argv in the pure
  `aws::modify_instance_type_args`; the resize is a stop/start, so it changes
  the ephemeral IP (fine for DDNS/ACME, gone with an Elastic IP). `deploy` also
  calls `app::reconcile_instance_type` first, so a changed `instanceType`
  applies without reinstalling. It also calls `app::reconcile_security_group`,
  which diffs the group's ingress (`aws::parse_ingress` + `aws::reconcile_rules`)
  against `tcp_ports`/`udp_ports` + `allowCidr` and opens/closes the difference.
  Only the tool-named group is touched, and only single-port tcp/udp IPv4 rules
  (ranges, IPv6 and references are left alone).
- The installer builds the system itself (`--build-on remote`, the default), so a
  small provisioning instance can be OOM-killed mid-build — it dies with a bare
  `SIGKILL` (ssh exit 247) and no clear message. `provisioningInstanceType`
  defaults to `t3.medium`/`t4g.medium` (4 GB) for headroom; raise it, or set
  `ec2Host.buildOn = "local"` (or `--build-on local`) to build on this machine
  and copy the closure instead. `ec2Host.buildOn = "auto"` passes through to
  nixos-anywhere. Changing the type and re-running `provision` resizes the
  existing instance in place; `--recreate` is only for a fresh instance/disk.
- nixos-anywhere's kexec download is noisy: on the target it runs `wget <url>
  -O- | tar -xv`, and the two streams interleave. `app::quiet_target_wget`
  (best-effort, before `app::install`) appends `verbose = off` +
  `showprogress = off` to the target's `~/.wgetrc`; as a fallback,
  `Runner::run_install` pipes **both** streams. On stdout it drops
  `tools::is_installer_spam` (wget progress + `ssh-copy-id` chatter + `nix
  copy` progress) and mutes
  the bodies of the phases named by `tools::is_noisy_phase` (keeping the banner,
  replaying muted lines if the run fails). On stderr (drained on a thread) it
  drops only `is_installer_spam` lines, so build logs and errors still show.
  `install_args` also passes
  `--ssh-option LogLevel=ERROR` and `--option require-sigs false`
  (nixos-anywhere already copies with `--no-check-sigs`). The default `Runner`
  just runs the program so test doubles record normally.
- `--verbose` (`-v`) prints each external command via
  `tools::log_command`/`tools::quote_args`, to stderr (never stdout — `host` and
  `config` print data there). It is threaded as a `verbose` field into
  `ProcessRunner`, `LocalTools`, `AwsCli` and `NixFlake`, not a global, so it
  stays testable. Keep commands copy-pasteable.
- Instances are matched and reused by their `Name` tag; project scoping for
  `list`/`destroy` is the `Project` tag.
- `app::key_args` falls back to `settings.key_path` when it exists, so the key
  `provision` just generated is used for the install in the same run. Keep that
  fallback; without it the first `ec2 provision` runs nixos-anywhere with no `-i`.
- `flake::Flake::inspect` gathers `ec2Host`, `hostPlatform.system` and both
  firewall port lists in a *single* `nix eval --apply`; `config_names` is the
  only other eval. Keep it to those two. `c.ec2Host or {}` is what keeps a flake
  without the module working; a real eval error still propagates, so don't widen
  it to a blanket catch.
- `Ec2::find_instance_by_name` returns the full `Instance` (its
  `describe-instances` already has the DNS/state/type), so `resolve_host`,
  `host`, `status`, and `destroy` need only one AWS round-trip.
  `get_instance` is only for `ensure_instance_type`, which needs fresh state
  after a resize.
- The live `AwsCli` network layer has no automated tests (needs AWS); its argv
  is covered by the pure builders above.
- `README.md` is operator-facing; put internals and dev notes here.

## Prior art / related tools

The pattern (flake + disko + nixos-anywhere) is standard. Mature neighbors:

| Concern | Tool |
| --- | --- |
| Remote install | [nixos-anywhere](https://github.com/nix-community/nixos-anywhere), [nixos-infect](https://github.com/elitak/nixos-infect) |
| Partitioning | [disko](https://github.com/nix-community/disko) |
| Prebuilt AMIs | [nixos-generators](https://github.com/nix-community/nixos-generators), NixOS AMIs |
| Push/fleet deploy | [deploy-rs](https://github.com/serokell/deploy-rs), [colmena](https://github.com/zhaofengli/colmena), [morph](https://github.com/DBCDK/morph), [krops](https://github.com/krebs/krops) |
| Infra-as-code (AWS) | [terraform-nixos](https://github.com/nix-community/terraform-nixos), [terranix](https://github.com/terranix/terranix), [NixOps4](https://github.com/NixOS/nixops) |
| Server defaults | [srvos](https://github.com/serokell/nixos-srvos) |
