use crate::error::{bail, Context, Result};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Local side effects that provisioning needs, abstracted for testing.
pub trait Tools {
    fn key_exists(&self, path: &Path) -> bool;
    fn generate_ssh_key(&self, path: &Path, comment: &str) -> Result<()>;
    fn home_dir(&self) -> PathBuf;
}

/// `--verbose`: print every external command before it runs, shell-quoted so
/// the line can be copy-pasted and re-run by hand.
pub fn log_command(verbose: bool, program: &str, args: &[String]) {
    if verbose {
        eprintln!("$ {} {}", program, quote_args(args));
    }
}

/// Join arguments into a copy-pasteable shell command body.
pub fn quote_args(args: &[String]) -> String {
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    let safe = |b: u8| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'/' | b':' | b'=' | b'@' | b',' | b'+'
            )
    };
    if !arg.is_empty() && arg.bytes().all(safe) {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

pub struct LocalTools {
    pub verbose: bool,
}

impl LocalTools {
    pub fn new(verbose: bool) -> Self {
        Self { verbose }
    }
}

impl Tools for LocalTools {
    fn key_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn generate_ssh_key(&self, path: &Path, comment: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let args = vec![
            "-t".to_string(),
            "ed25519".to_string(),
            "-N".to_string(),
            String::new(),
            "-C".to_string(),
            comment.to_string(),
            "-f".to_string(),
            path.display().to_string(),
        ];
        log_command(self.verbose, "ssh-keygen", &args);
        let status = Command::new("ssh-keygen")
            .args(&args)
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

    /// Run the NixOS installer, hiding its low-signal output: the kexec
    /// download's progress meter and the kexec phase itself (`tar -v` names and
    /// the installer's hard-coded `set -eux` trace). The default just runs the
    /// program, so test doubles record through [`run`](Runner::run).
    fn run_install(&self, program: &str, args: &[String]) -> Result<()> {
        self.run(program, args)
    }
}

/// Noise from nixos-anywhere's kexec-tarball download. The target runs
/// `wget <url> -O- | tar -xv`, and both write to the same stream, so wget's
/// progress meter and tar's file list interleave at arbitrary bytes — e.g.
/// `       350K .......... .......... ....kexec/`. Filter both wget's setup
/// lines and its progress meter (with or without a byte counter).
pub fn is_progress_spam(line: &str) -> bool {
    let t = line.trim_start();
    // wget's setup / summary lines, which have no dots.
    const WGET_LINES: [&str; 7] = [
        "Resolving ",
        "Connecting to ",
        "HTTP request sent",
        "Location: ",
        "Length: ",
        "Saving to: ",
        "written to stdout [",
    ];
    if WGET_LINES.iter().any(|p| t.contains(p)) {
        return true;
    }
    // wget's first line: "--2026-12-23 04:25:00--  https://...".
    if t.starts_with("--") && t.contains("--  http") {
        return true;
    }
    // Progress meter: dot groups followed by a percentage, optionally after a
    // byte counter ("454400K .....  100% 156M=5.7s").
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    let byte_counter = digits > 0 && t[digits..].starts_with(['K', 'M', 'G']) && {
        let after = &t[digits + 1..]; // leading chars are ASCII digits + unit
        after.trim_start().starts_with('.') || t.contains('%')
    };
    byte_counter || (t.contains("...") && t.contains('%'))
}

/// `ssh-copy-id`'s chatter when nixos-anywhere installs its temporary key.
pub fn is_ssh_copy_id_spam(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("ssh-copy-id:")
        || t.starts_with("/usr/bin/ssh-copy-id:")
        || t.starts_with("(if you think this is a mistake")
}

/// nix's `nix copy` progress, e.g. `[123/1213 copied (4.4 MiB)]`. nix redraws it
/// with `\r`, so a captured line can hold several updates.
pub fn is_copy_spam(line: &str) -> bool {
    line.split('\r').any(|seg| {
        let s = seg.trim();
        s.starts_with('[') && s.contains("copied (")
    })
}

/// Anything low-signal enough to drop from the installer's output.
pub fn is_installer_spam(line: &str) -> bool {
    is_progress_spam(line) || is_ssh_copy_id_spam(line) || is_copy_spam(line)
}

/// nixos-anywhere prints one `### <step> ###` banner per phase (`step()` in its
/// script); we use them as stable phase markers.
fn is_step_banner(line: &str) -> bool {
    line.starts_with("### ") && line.ends_with(" ###")
}

/// Phases whose stdout is generated-script noise: nixos-images' kexec `run`
/// script and disko's scripts both ship `set -eux` (so they print a `+ …` trace),
/// and the kexec download also lists `tar -v` file names. Keep the banner, drop
/// the body.
fn is_noisy_phase(banner: &str) -> bool {
    banner.contains("Switching system into kexec")
        || banner.contains("Formatting hard drive with disko")
}

pub struct ProcessRunner {
    pub verbose: bool,
}

impl ProcessRunner {
    pub fn new(verbose: bool) -> Self {
        Self { verbose }
    }
}

impl Runner for ProcessRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<()> {
        log_command(self.verbose, program, args);
        let status = Command::new(program)
            .args(args)
            .status()
            .with_context(|| format!("failed to run '{program}' (is it on PATH?)"))?;
        if !status.success() {
            bail!("{program} exited with {status}");
        }
        Ok(())
    }

    fn run_install(&self, program: &str, args: &[String]) -> Result<()> {
        log_command(self.verbose, program, args);
        let mut child = Command::new(program)
            .args(args)
            // Both streams are filtered: the installer's low-signal noise lands
            // on stdout, but ssh-copy-id's chatter is on stderr. Real errors and
            // build logs still get through (they are not matched by the filter).
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to run '{program}' (is it on PATH?)"))?;
        let stdout = child
            .stdout
            .take()
            .context("child stdout was not captured")?;
        let stderr = child
            .stderr
            .take()
            .context("child stderr was not captured")?;

        // Drain stderr on its own thread so neither pipe can fill and deadlock.
        let stderr_filter = std::thread::spawn(move || -> Result<()> {
            let mut err = std::io::stderr().lock();
            for line in BufReader::new(stderr).lines() {
                let line = line?;
                if !is_installer_spam(&line) {
                    writeln!(err, "{line}")?;
                }
            }
            Ok(())
        });

        let mut out = std::io::stdout().lock();

        // Drop the progress meter, and for the noisy phases keep the step
        // banner but mute the body. The muted body is buffered and replayed if
        // the run fails, so a real error is never hidden.
        let mut mute_body = false;
        let mut muted: Vec<String> = Vec::new();
        for line in BufReader::new(stdout).lines() {
            let line = line?;
            if is_installer_spam(&line) {
                continue;
            }
            if is_step_banner(&line) {
                mute_body = is_noisy_phase(&line);
                writeln!(out, "{line}")?;
                continue;
            }
            if mute_body {
                muted.push(line);
            } else {
                writeln!(out, "{line}")?;
            }
        }

        let status = child
            .wait()
            .with_context(|| format!("waiting for '{program}'"))?;
        // Propagate a panic in the stderr thread rather than ignoring it.
        stderr_filter
            .join()
            .map_err(|_| crate::error::Error::msg("stderr filter thread panicked"))??;
        if !status.success() {
            for line in &muted {
                writeln!(out, "{line}")?;
            }
            bail!("{program} exited with {status}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_wget_progress_spam() {
        // Real lines from a kexec download, wget + tar interleaved.
        for line in [
            "  1234K .......... .......... .......... .......... ..........  16%  152M 7s",
            "                    350K .......... .......... .......... ....kexec/",
            "                                ...... ..........  0% 17.8M 13s",
            "                                                             454400K .....                                                 100%  156M=5.7s",
            "--2026-12-23 04:25:00--  https://github.com/nix-community/nixos-images/releases/",
            "Resolving release-assets.githubusercontent.com (release-assets.githubusercontent.com)... 1.2.3.4",
            "Connecting to release-assets.githubusercontent.com|185.199.108.133|:443... connected.",
            "HTTP request sent, awaiting response... 200 OK",
            "Length: 465311240 (444M) [application/octet-stream]",
            "Saving to: ‘STDOUT’",
            "2026-12-23 04:25:00 (78.3 MB/s) - written to stdout [465311240/465311240]",
        ] {
            assert!(is_progress_spam(line), "should drop: {line}");
        }
    }

    #[test]
    fn keeps_real_output() {
        for line in [
            "### Switching system into kexec ###",
            "copying path '/nix/store/abc' to 'ssh://target'",
            "kexec/initrd",
            "kexec/kexec",
            "+ init=/nix/store/r3jil08x7-nixos-system/init",
            // A leading byte count without a progress meter is not spam.
            "1234K downloaded successfully",
            "fetching 100% done",
            "",
        ] {
            assert!(!is_progress_spam(line), "should keep: {line}");
        }
    }

    #[test]
    fn drops_copy_progress() {
        for line in [
            "[1/1212/1213 copied (4.4 MiB)] copying 1213 paths is okay",
            "[0/1213 copied (0.0 MiB)]",
            "stuff\r[500/1213 copied (12.3 MiB)]",
        ] {
            assert!(is_installer_spam(line), "should drop: {line}");
        }
        // Per-path lines are not progress and stay.
        assert!(!is_installer_spam("copying path '/nix/store/x' to 'ssh://target'"));
    }

    #[test]
    fn drops_ssh_copy_id_chatter() {
        for line in [
            "/usr/bin/ssh-copy-id: INFO: Source of key(s) to be installed: \"/tmp/tmp.X/nixos-anywhere.pub\"",
            "/usr/bin/ssh-copy-id: INFO: attempting to log in with the new key(s), to filter out any that are already installed",
            "/usr/bin/ssh-copy-id: WARNING: All keys were skipped because they already exist on the remote system.",
            "                (if you think this is a mistake, you may want to use -f option)",
        ] {
            assert!(is_installer_spam(line), "should drop: {line}");
        }
    }

    #[test]
    fn detects_step_banner() {
        assert!(is_step_banner("### Switching system into kexec ###"));
        assert!(is_step_banner("### Installing NixOS ###"));
        assert!(!is_step_banner("### Missing trailing hashes"));
        assert!(!is_step_banner("+ kexec_extra_flags="));
        assert!(!is_step_banner(""));
    }

    #[test]
    fn flags_noisy_phases() {
        assert!(is_noisy_phase("### Switching system into kexec ###"));
        assert!(is_noisy_phase("### Formatting hard drive with disko ###"));
        assert!(!is_noisy_phase("### Installing NixOS ###"));
        assert!(!is_noisy_phase("### Rebooting ###"));
    }

    #[test]
    fn quotes_args_for_display() {
        assert_eq!(
            quote_args(&["-i".into(), "/home/a/.ssh/k".into()]),
            "-i /home/a/.ssh/k"
        );
        assert_eq!(quote_args(&["a b".into()]), "'a b'");
        assert_eq!(quote_args(&["it's".into()]), "'it'\\''s'");
        assert_eq!(quote_args(&[String::new()]), "''");
    }
}
