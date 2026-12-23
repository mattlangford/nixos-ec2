# AGENTS.md

Guidance for coding agents and maintainers working on this repo. Operator-facing
usage lives in [`README.md`](./README.md).

## What this is

- A small Rust CLI, `ec2` (`src/`), that provisions + deploys NixOS flakes to
  AWS EC2 via `nixos-anywhere`.
- A Nix flake (`flake.nix`) that packages `ec2` and also builds the author's
  personal server (`configuration.nix`, `disk-config.nix`, …).

The tool is meant to be reusable from other flakes; the NixOS config is
personal and is not part of the reusable surface.

## Build & test

```sh
cargo test          # 35 unit tests + 3 CLI smoke tests
cargo clippy
nix build .#ec2     # builds the wrapped binary and runs `cargo test` in checkPhase
nix develop         # cargo, rustc, clippy, rustfmt, ec2
```

- `nix build .#ec2` is the authoritative check: it compiles the binary and runs
  the whole test suite in `checkPhase`.
- The flake's source is a `lib.fileset` over `Cargo.toml`, `Cargo.lock`, `src/`
  and `tests/`. **Nix only sees git-tracked files**, so `git add` new files
  before `nix build` or the build fails with `file not found for module`.
- `Cargo.lock` must stay committed; the flake builds from it.

## Examples

`examples/minimal` and `examples/rsvp` are standalone flakes showing the
expected project shape (a `nixosConfigurations.<host>` + a `.ec2.nix`). Each has
its own `flake.lock`. Validate them after changes with:

```sh
nix eval --json ./examples/rsvp#nixosConfigurations.rsvp.config.networking.firewall.allowedTCPPorts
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
- `serde`'s derive — `.ec2.nix` is parsed by hand in
  `config::FileConfig::from_value`.
- `tempfile` — was unused.

Prefer `std`. If a new dependency is unavoidable, say why in the PR/commit.

## Architecture

| Module | Responsibility |
| --- | --- |
| `src/config.rs` | `.ec2.nix` parsing, precedence, port/arch/tag derivation (pure, unit-tested). |
| `src/duration.rs` | TTL parsing (`8h`, `2d`, …). |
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

Add a test for new behaviour. The provisioning tests cover the things that are
easy to get wrong:

- reuse an existing instance vs create one;
- `--recreate` terminating first;
- generating + importing a missing SSH key;
- TTL `DestroyAfter`/`Ttl` tags;
- `destroy --all` releasing the EIP and deleting the SG/key pair;
- `gc` terminating only expired instances;
- exact `nixos-anywhere` / rsync / ssh argument construction;
- config precedence (CLI > env > `.ec2.nix` > defaults) and port/arch derivation.

CLI parsing is tested in `src/cli.rs`; `tests/cli_smoke.rs` exercises the real
binary (`--help`, `--version`, unknown command).

## Gotchas

- `AwsCli` relies on AWS emitting JSON and parses it with `serde_json`; don't
  switch to text output/parsing.
- TCP port 22 is always opened, even if the flake doesn't list it.
- Instances are matched and reused by their `Name` tag; project scoping for
  `list`/`destroy`/`gc` is the `Project` tag.
- The real `AwsCli` network layer has no automated tests (needs AWS). Its
  command construction mirrors the previously-working bash version.
- `README.md` is operator-facing; put internals and dev notes here.

## Prior art / related tools

The pattern (flake + disko + nixos-anywhere) is standard. Mature neighbours:

| Concern | Tool |
| --- | --- |
| Remote install | [nixos-anywhere](https://github.com/nix-community/nixos-anywhere), [nixos-infect](https://github.com/elitak/nixos-infect) |
| Partitioning | [disko](https://github.com/nix-community/disko) |
| Prebuilt AMIs | [nixos-generators](https://github.com/nix-community/nixos-generators), NixOS AMIs |
| Push/fleet deploy | [deploy-rs](https://github.com/serokell/deploy-rs), [colmena](https://github.com/zhaofengli/colmena), [morph](https://github.com/DBCDK/morph), [krops](https://github.com/krebs/krops) |
| Infra-as-code (AWS) | [terraform-nixos](https://github.com/nix-community/terraform-nixos), [terranix](https://github.com/terranix/terranix), [NixOps4](https://github.com/NixOS/nixops) |
| Server defaults | [srvos](https://github.com/serokell/nixos-srvos) |

## Before publishing config changes

Scrub the personal bits in `configuration.nix` before making it public: root
`authorizedKeys`, domains, the ACME email, and Namecheap settings.
