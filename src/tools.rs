use crate::error::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Local side effects that provisioning needs, abstracted for testing.
pub trait Tools {
    fn key_exists(&self, path: &Path) -> bool;
    fn generate_ssh_key(&self, path: &Path, comment: &str) -> Result<()>;
    fn home_dir(&self) -> PathBuf;
}

pub struct LocalTools;

impl Tools for LocalTools {
    fn key_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn generate_ssh_key(&self, path: &Path, comment: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let status = Command::new("ssh-keygen")
            .args(["-t", "ed25519", "-N", "", "-C", comment, "-f"])
            .arg(path)
            .status()
            .context("failed to run 'ssh-keygen' (is it on PATH?)")?;
        if !status.success() {
            bail!("ssh-keygen exited with {status}");
        }
        Ok(())
    }

    fn home_dir(&self) -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

/// Runs external programs for install/deploy/ssh.
pub trait Runner {
    fn run(&self, program: &str, args: &[String]) -> Result<()>;
}

pub struct ProcessRunner;

impl Runner for ProcessRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<()> {
        let status = Command::new(program)
            .args(args)
            .status()
            .with_context(|| format!("failed to run '{program}' (is it on PATH?)"))?;
        if !status.success() {
            bail!("{program} exited with {status}");
        }
        Ok(())
    }
}
