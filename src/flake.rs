use crate::error::{bail, Context, Result};
use std::process::Command;

/// Read-only queries against the flake in the current directory. Abstracted so
/// provisioning logic can be tested without shelling out to Nix.
pub trait Flake {
    fn config_names(&self) -> Result<Vec<String>>;
    fn host_system(&self, host: &str) -> Result<Option<String>>;
    fn tcp_ports(&self, host: &str) -> Result<Vec<u16>>;
    fn udp_ports(&self, host: &str) -> Result<Vec<u16>>;
    /// The evaluated `config.ec2Host` attrset (empty if the module is not imported).
    fn ec2_options(&self, host: &str) -> Result<serde_json::Value>;
    fn eval_toplevel(&self, host: &str) -> Result<()>;
}

pub struct NixFlake {
    /// Flake reference; "." means the flake in the current directory.
    pub flake_ref: String,
}

impl Default for NixFlake {
    fn default() -> Self {
        Self {
            flake_ref: ".".to_string(),
        }
    }
}

fn run_nix(args: &[&str]) -> Result<std::process::Output> {
    Command::new("nix")
        .args(args)
        .output()
        .context("failed to run 'nix' (is it on PATH?)")
}

fn nix_json(ref_: &str, attr: &str) -> Result<serde_json::Value> {
    let installable = format!("{ref_}#{attr}");
    let out = run_nix(&["eval", "--json", &installable])?;
    if !out.status.success() {
        bail!(
            "nix eval {installable} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn nix_raw(ref_: &str, attr: &str) -> Result<String> {
    let installable = format!("{ref_}#{attr}");
    let out = run_nix(&["eval", "--raw", &installable])?;
    if !out.status.success() {
        bail!(
            "nix eval {installable} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn json_ports(v: &serde_json::Value) -> Vec<u16> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_u64())
                .map(|n| n as u16)
                .collect()
        })
        .unwrap_or_default()
}

impl Flake for NixFlake {
    fn config_names(&self) -> Result<Vec<String>> {
        let out = run_nix(&[
            "eval",
            "--json",
            &format!("{}#nixosConfigurations", self.flake_ref),
            "--apply",
            "builtins.attrNames",
        ])?;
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

    fn ec2_options(&self, host: &str) -> Result<serde_json::Value> {
        let installable = format!(
            "{}#nixosConfigurations.{host}.config.ec2Host",
            self.flake_ref
        );
        let out = run_nix(&["eval", "--json", &installable])?;
        if out.status.success() {
            return Ok(serde_json::from_slice(&out.stdout).context("parsing config.ec2Host")?);
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        // Distinguish "the project didn't import nixosModules.ec2" (fine, use
        // defaults) from a real evaluation error (must surface).
        if stderr.contains("attribute 'ec2Host' missing") {
            return Ok(serde_json::json!({}));
        }
        bail!("could not evaluate {installable}: {}", stderr.trim())
    }

    fn host_system(&self, host: &str) -> Result<Option<String>> {
        let first = format!("nixosConfigurations.{host}.config.nixpkgs.hostPlatform.system");
        if let Ok(s) = nix_raw(&self.flake_ref, &first) {
            if !s.is_empty() {
                return Ok(Some(s));
            }
        }
        let second = format!("nixosConfigurations.{host}.pkgs.stdenv.hostPlatform.system");
        if let Ok(s) = nix_raw(&self.flake_ref, &second) {
            if !s.is_empty() {
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    fn tcp_ports(&self, host: &str) -> Result<Vec<u16>> {
        let v = nix_json(
            &self.flake_ref,
            &format!("nixosConfigurations.{host}.config.networking.firewall.allowedTCPPorts"),
        )?;
        Ok(json_ports(&v))
    }

    fn udp_ports(&self, host: &str) -> Result<Vec<u16>> {
        let v = nix_json(
            &self.flake_ref,
            &format!("nixosConfigurations.{host}.config.networking.firewall.allowedUDPPorts"),
        )?;
        Ok(json_ports(&v))
    }

    fn eval_toplevel(&self, host: &str) -> Result<()> {
        let drv = nix_raw(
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
    fn host_system(&self, _host: &str) -> Result<Option<String>> {
        Ok(self.system.clone())
    }
    fn tcp_ports(&self, _host: &str) -> Result<Vec<u16>> {
        Ok(self.tcp.clone())
    }
    fn udp_ports(&self, _host: &str) -> Result<Vec<u16>> {
        Ok(self.udp.clone())
    }
    fn ec2_options(&self, _host: &str) -> Result<serde_json::Value> {
        Ok(self.ec2.clone())
    }
    fn eval_toplevel(&self, _host: &str) -> Result<()> {
        Ok(())
    }
}
