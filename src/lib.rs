pub mod app;
pub mod aws;
pub mod cli;
pub mod config;
pub mod duration;
pub mod error;
pub mod flake;
pub mod tools;

use crate::error::{bail, Context, Result};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command as ProcCommand;
use std::time::{SystemTime, UNIX_EPOCH};

use cli::{Cli, Command};
use crate::aws::Ec2;
use crate::flake::Flake;
use crate::tools::{Runner, Tools};

/// Load `.ec2.nix` via `nix eval --json --file`. A missing file is fine.
fn load_file(path: &str) -> Result<config::FileConfig> {
    if !Path::new(path).exists() {
        return Ok(config::FileConfig::default());
    }
    let out = ProcCommand::new("nix")
        .args(["eval", "--json", "--file", path])
        .output()
        .with_context(|| format!("failed to run 'nix eval --file {path}'"))?;
    if !out.status.success() {
        bail!("could not evaluate {path}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let value: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    Ok(config::FileConfig::from_value(&value))
}

/// Default project name: the git root's directory name, else the cwd's.
fn project_default() -> String {
    if let Ok(out) = ProcCommand::new("git").args(["rev-parse", "--show-toplevel"]).output() {
        if out.status.success() {
            let top = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if let Some(name) = Path::new(&top).file_name() {
                return name.to_string_lossy().into_owned();
            }
        }
    }
    std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "ec2".to_string())
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn confirm_destructive(yes: bool, message: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    eprint!("{message}. Continue? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if answer.trim_start().starts_with(['y', 'Y']) {
        Ok(())
    } else {
        bail!("aborted")
    }
}

fn settings_json(s: &config::Settings) -> serde_json::Value {
    serde_json::json!({
        "project": s.project,
        "host": s.host,
        "name": s.name,
        "region": s.region,
        "arch": s.arch,
        "instanceType": s.instance_type,
        "diskSizeGB": s.disk_gb,
        "volumeType": s.volume_type,
        "targetUser": s.target_user,
        "keyName": s.key_name,
        "sshKey": s.ssh_key.as_ref().map(|p| p.display().to_string()),
        "remoteDir": s.remote_dir,
        "ttl": s.ttl,
        "enableEip": s.enable_eip,
        "allowCidr": s.allow_cidr,
        "tcpPorts": s.tcp_ports,
        "udpPorts": s.udp_ports,
    })
}

pub fn run(cli: Cli) -> Result<()> {
    let file = load_file(&cli.file)?;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let flake = flake::NixFlake::default();
    let home = tools::LocalTools.home_dir();
    let s = config::resolve(&cli.overrides(), &file, &env, &flake, &project_default(), &home)?;

    let ec2 = aws::AwsCli::new(s.region.clone());
    let runner = tools::ProcessRunner;
    let local = tools::LocalTools;
    let mut log = io::stderr();
    let now = now_epoch();

    // Commands that touch neither AWS nor SSH.
    match &cli.command {
        Command::Check => {
            flake.eval_toplevel(&s.host)?;
            eprintln!(">> OK: config evaluates cleanly.");
            return Ok(());
        }
        Command::Config => {
            println!("{}", serde_json::to_string_pretty(&settings_json(&s))?);
            return Ok(());
        }
        _ => {}
    }

    ec2.check_credentials()?;

    match &cli.command {
        Command::Up => {
            app::provision(&ec2, &local, &s, cli.recreate, now, &mut log)?;
            let host = app::resolve_host(&ec2, &s)?;
            confirm_destructive(
                cli.yes,
                &format!("About to WIPE the disk on {}@{host}", s.target_user),
            )?;
            app::install(&runner, &s, &host)?;
        }
        Command::Provision => {
            app::provision(&ec2, &local, &s, cli.recreate, now, &mut log)?;
        }
        Command::Install => {
            let host = app::resolve_host(&ec2, &s)?;
            confirm_destructive(
                cli.yes,
                &format!("About to WIPE the disk on {}@{host}", s.target_user),
            )?;
            app::install(&runner, &s, &host)?;
        }
        Command::Deploy => {
            let host = app::resolve_host(&ec2, &s)?;
            let cwd = std::env::current_dir()?;
            app::deploy(&runner, &s, &host, &cwd)?;
        }
        Command::Ssh => {
            let host = app::resolve_host(&ec2, &s)?;
            let mut args = app::key_args(&s);
            args.push(format!("root@{host}"));
            runner.run("ssh", &args)?;
        }
        Command::Host { ip } => {
            let id = ec2
                .find_instance_by_name(&s.name)?
                .context("no instance; run 'ec2 up' first")?;
            let inst = ec2.get_instance(&id)?;
            if *ip {
                println!("{}", inst.public_ip.unwrap_or_default());
            } else {
                println!("{}", inst.host().unwrap_or_default());
            }
        }
        Command::Status => {
            match ec2.find_instance_by_name(&s.name)? {
                None => eprintln!(">> No instance named '{}'.", s.name),
                Some(id) => {
                    let i = ec2.get_instance(&id)?;
                    println!(
                        "id:    {}\ntype:  {}\nstate: {}\nhost:  {}\nip:    {}\nttl:   {}",
                        i.id,
                        i.instance_type,
                        i.state,
                        i.public_dns.unwrap_or_default(),
                        i.public_ip.unwrap_or_default(),
                        i.ttl.unwrap_or_else(|| "none".to_string()),
                    );
                }
            }
        }
        Command::List => {
            for i in ec2.list_managed(config::MANAGED_BY, Some(&s.project))? {
                let host = i.host().unwrap_or("-").to_string();
                let ttl = i.ttl.clone().unwrap_or_else(|| "-".to_string());
                println!("{}\t{}\t{}\t{}", i.id, i.state, host, ttl);
            }
        }
        Command::Destroy { all } => {
            if let Some(id) = ec2.find_instance_by_name(&s.name)? {
                confirm_destructive(cli.yes, &format!("Terminate instance {id}"))?;
                app::destroy(&ec2, &s, *all, &mut log)?;
            } else {
                app::destroy(&ec2, &s, *all, &mut log)?;
            }
        }
        Command::Gc => {
            app::gc(&ec2, Some(&s.project), now, &mut log)?;
        }
        Command::Check | Command::Config => unreachable!("handled above"),
    }
    Ok(())
}
