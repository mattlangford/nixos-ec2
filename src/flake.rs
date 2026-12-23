use crate::error::{bail, Context, Result};
use std::process::Command;

/// Everything `config::resolve` reads from the flake, gathered in a single
/// `nix eval` so we don't spawn one `nix` per attribute.
#[derive(Debug, Clone, Default)]
pub struct HostInfo {
    /// Evaluated `config.ec2Host` (`{}` if the module isn't imported).
    pub ec2: serde_json::Value,
    /// `config.nixpkgs.hostPlatform.system`, if it evaluates.
    pub system: Option<String>,
    pub tcp_ports: Vec<u16>,
    pub udp_ports: Vec<u16>,
}

/// Read-only queries against the flake in the current directory. Abstracted so
/// provisioning logic can be tested without shelling out to Nix.
pub trait Flake {
    fn config_names(&self) -> Result<Vec<String>>;
    /// One evaluation of everything [`resolve`](crate::config::resolve) needs
    /// for `host`: `ec2Host`, architecture and firewall ports.
    fn inspect(&self, host: &str) -> Result<HostInfo>;
    fn eval_toplevel(&self, host: &str) -> Result<()>;
}

pub struct NixFlake {
    /// Flake reference; "." means the flake in the current directory.
    pub flake_ref: String,
    pub verbose: bool,
}

impl NixFlake {
    pub fn new(verbose: bool) -> Self {
        Self {
            flake_ref: ".".to_string(),
            verbose,
        }
    }
}

impl Default for NixFlake {
    fn default() -> Self {
        Self::new(false)
    }
}

fn run_nix(verbose: bool, args: &[&str]) -> Result<std::process::Output> {
    crate::tools::log_command(
        verbose,
        "nix",
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    );
    Command::new("nix")
        .args(args)
        .output()
        .context("failed to run 'nix' (is it on PATH?)")
}

/// `nix eval --json <installable> [--apply <fn>]`.
fn nix_json(verbose: bool, installable: &str, apply: Option<&str>) -> Result<serde_json::Value> {
    let mut args = vec!["eval", "--json"];
    if let Some(f) = apply {
        args.push("--apply");
        args.push(f);
    }
    args.push(installable);
    let out = run_nix(verbose, &args)?;
    if !out.status.success() {
        bail!(
            "nix eval {installable} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn nix_raw(verbose: bool, ref_: &str, attr: &str) -> Result<String> {
    let installable = format!("{ref_}#{attr}");
    let out = run_nix(verbose, &["eval", "--raw", &installable])?;
    if !out.status.success() {
        bail!(
            "nix eval {installable} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn json_ports(v: &serde_json::Value) -> Result<Vec<u16>> {
    let mut out = Vec::new();
    if let Some(a) = v.as_array() {
        for x in a {
            let n = x
                .as_u64()
                .with_context(|| format!("firewall port {x} is not an integer"))?;
            let port = u16::try_from(n)
                .with_context(|| format!("firewall port {n} is not in 0..=65535"))?;
            out.push(port);
        }
    }
    Ok(out)
}

impl Flake for NixFlake {
    fn config_names(&self) -> Result<Vec<String>> {
        let out = run_nix(
            self.verbose,
            &[
                "eval",
                "--json",
                &format!("{}#nixosConfigurations", self.flake_ref),
                "--apply",
                "builtins.attrNames",
            ],
        )?;
        if !out.status.success() {
            bail!(
                "could not read nixosConfigurations from the flake: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default())
    }

    fn inspect(&self, host: &str) -> Result<HostInfo> {
        // `c.ec2Host or {}` keeps a flake that doesn't import nixosModules.ec2
        // working (defaults apply); a real eval error still propagates.
        let apply = concat!(
            "c: { ec2 = c.ec2Host or {}; ",
            "system = c.nixpkgs.hostPlatform.system or c.pkgs.stdenv.hostPlatform.system; ",
            "tcp = c.networking.firewall.allowedTCPPorts; ",
            "udp = c.networking.firewall.allowedUDPPorts; }"
        );
        let installable = format!("{}#nixosConfigurations.{host}.config", self.flake_ref);
        let v = nix_json(self.verbose, &installable, Some(apply))?;
        Ok(HostInfo {
            ec2: v
                .get("ec2")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({})),
            system: v.get("system").and_then(|x| x.as_str()).map(String::from),
            tcp_ports: json_ports(&v["tcp"])?,
            udp_ports: json_ports(&v["udp"])?,
        })
    }

    fn eval_toplevel(&self, host: &str) -> Result<()> {
        let drv = nix_raw(
            self.verbose,
            &self.flake_ref,
            &format!("nixosConfigurations.{host}.config.system.build.toplevel.drvPath"),
        )?;
        if drv.is_empty() {
            bail!("empty toplevel derivation path");
        }
        Ok(())
    }
}

#[cfg(test)]
#[derive(Default)]
pub struct FakeFlake {
    pub hosts: Vec<String>,
    pub system: Option<String>,
    pub tcp: Vec<u16>,
    pub udp: Vec<u16>,
    pub ec2: serde_json::Value,
}

#[cfg(test)]
impl Flake for FakeFlake {
    fn config_names(&self) -> Result<Vec<String>> {
        Ok(self.hosts.clone())
    }
    fn inspect(&self, _host: &str) -> Result<HostInfo> {
        Ok(HostInfo {
            ec2: self.ec2.clone(),
            system: self.system.clone(),
            tcp_ports: self.tcp.clone(),
            udp_ports: self.udp.clone(),
        })
    }
    fn eval_toplevel(&self, _host: &str) -> Result<()> {
        Ok(())
    }
}
