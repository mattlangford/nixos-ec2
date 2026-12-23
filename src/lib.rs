pub mod app;
pub mod aws;
pub mod cli;
pub mod config;
pub mod error;
pub mod flake;
pub mod tools;

use crate::error::{bail, Context, Result};
use std::io::{self, Write};

use crate::aws::Ec2;
use crate::flake::Flake;
use crate::tools::{Runner, Tools};
use cli::{Cli, Command};

/// Default project name: the directory the flake is evaluated from.
fn project_default() -> String {
    std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "ec2".to_string())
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
        "provisioningInstanceType": s.provisioning_instance_type,
        "diskSizeGB": s.disk_gb,
        "targetUser": s.target_user,
        "keyName": s.key_name,
        "sshKey": s.ssh_key.as_ref().map(|p| p.display().to_string()),
        "allowCidr": s.allow_cidr,
        "tcpPorts": s.tcp_ports,
        "udpPorts": s.udp_ports,
    })
}

pub fn run(cli: Cli) -> Result<()> {
    let flake = flake::NixFlake::default();
    let home = tools::LocalTools.home_dir();
    let s = config::resolve(&cli.overrides(), &flake, &project_default(), &home)?;

    let ec2 = aws::AwsCli::new(s.region.clone());
    let runner = tools::ProcessRunner;
    let local = tools::LocalTools;
    let mut log = io::stderr();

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
            let id = app::provision(&ec2, &local, &s, cli.recreate, &mut log)?;
            // Install on a box with enough RAM for kexec + the remote build,
            // then shrink to the runtime type. `--address` hosts are skipped:
            // the caller owns them.
            if s.address.is_none() {
                app::ensure_instance_type(&ec2, &id, &s.provisioning_instance_type, &mut log)?;
            }
            let host = app::resolve_host(&ec2, &s)?;
            confirm_destructive(
                cli.yes,
                &format!("About to WIPE the disk on {}@{host}", s.target_user),
            )?;
            app::install(&runner, &s, &host)?;
            if s.address.is_none() {
                app::ensure_instance_type(&ec2, &id, &s.instance_type, &mut log)?;
            }
        }
        Command::Provision => {
            // Deliberately leaves the box at the provisioning type, so a
            // following `install` does not have to resize up first.
            app::provision(&ec2, &local, &s, cli.recreate, &mut log)?;
        }
        Command::Install => {
            let id = if s.address.is_none() {
                Some(
                    ec2.find_instance_by_name(&s.name)?
                        .context("no instance; run 'ec2 up' first")?,
                )
            } else {
                None
            };
            if let Some(id) = &id {
                app::ensure_instance_type(&ec2, id, &s.provisioning_instance_type, &mut log)?;
            }
            let host = app::resolve_host(&ec2, &s)?;
            confirm_destructive(
                cli.yes,
                &format!("About to WIPE the disk on {}@{host}", s.target_user),
            )?;
            app::install(&runner, &s, &host)?;
            if let Some(id) = &id {
                app::ensure_instance_type(&ec2, id, &s.instance_type, &mut log)?;
            }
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
            runner.run(&app::ssh_program(), &args)?;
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
        Command::Status => match ec2.find_instance_by_name(&s.name)? {
            None => eprintln!(">> No instance named '{}'.", s.name),
            Some(id) => {
                let i = ec2.get_instance(&id)?;
                println!(
                    "id:    {}\ntype:  {}\nstate: {}\nhost:  {}\nip:    {}",
                    i.id,
                    i.instance_type,
                    i.state,
                    i.public_dns.unwrap_or_default(),
                    i.public_ip.unwrap_or_default(),
                );
            }
        },
        Command::List => {
            for i in ec2.list_managed(config::MANAGED_BY, Some(&s.project))? {
                println!("{}\t{}\t{}", i.id, i.state, i.host().unwrap_or("-"));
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
        Command::Check | Command::Config => unreachable!("handled above"),
    }
    Ok(())
}
