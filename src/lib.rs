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
    let verbose = cli.verbose;
    let flake = flake::NixFlake::new(verbose);
    let home = tools::LocalTools::new(verbose).home_dir();
    let s = config::resolve(&cli.overrides(), &flake, &project_default(), &home)?;

    let ec2 = aws::AwsCli::new(s.region.clone(), verbose);
    let runner = tools::ProcessRunner::new(verbose);
    let local = tools::LocalTools::new(verbose);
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
            if s.address.is_some() {
                bail!(
                    "'up --address' would still create/recreate EC2 resources; \
                     use 'install --address' to install onto an existing host"
                );
            }
            // Confirm before any mutation: `up` always wipes the disk, and may
            // terminate/recreate the instance first.
            let what = if cli.recreate {
                "terminate any existing instance, create a new one, and WIPE its disk"
            } else {
                "create the instance if missing and WIPE its disk"
            };
            confirm_destructive(cli.yes, &format!("About to {what} for '{}'", s.name))?;
            let id = app::provision(&ec2, &local, &s, cli.recreate, &mut log)?;
            // Install on a box with enough RAM for kexec + the remote build,
            // then shrink to the runtime type.
            app::ensure_instance_type(&ec2, &id, &s.provisioning_instance_type, &mut log)?;
            let host = app::resolve_host(&ec2, &s)?;
            // Best effort: quiet the pre-install wget's progress meter.
            let _ = app::quiet_target_wget(&runner, &s, &host);
            app::install(&runner, &s, &host)?;
            app::ensure_instance_type(&ec2, &id, &s.instance_type, &mut log)?;
        }
        Command::Provision => {
            // Deliberately leaves the box at the provisioning type, so a
            // following `install` does not have to resize up first.
            app::provision(&ec2, &local, &s, cli.recreate, &mut log)?;
        }
        Command::Install => {
            // Confirm before resizing (which stops/starts the box) or wiping.
            let host = app::resolve_host(&ec2, &s)?;
            confirm_destructive(
                cli.yes,
                &format!("About to WIPE the disk on {}@{host}", s.target_user),
            )?;
            let id = if s.address.is_none() {
                Some(
                    ec2.find_instance_by_name(&s.name)?
                        .map(|i| i.id)
                        .context("no instance; run 'ec2 up' first")?,
                )
            } else {
                None
            };
            if let Some(id) = &id {
                app::ensure_instance_type(&ec2, id, &s.provisioning_instance_type, &mut log)?;
            }
            // Best effort: quiet the pre-install wget's progress meter.
            let _ = app::quiet_target_wget(&runner, &s, &host);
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
            let inst = ec2
                .find_instance_by_name(&s.name)?
                .context("no instance; run 'ec2 up' first")?;
            if *ip {
                println!("{}", inst.public_ip.unwrap_or_default());
            } else {
                println!("{}", inst.host().unwrap_or_default());
            }
        }
        Command::Status => match ec2.find_instance_by_name(&s.name)? {
            None => eprintln!(">> No instance named '{}'.", s.name),
            Some(i) => {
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
            let found = ec2.find_instance_by_name(&s.name)?;
            if let Some(inst) = &found {
                confirm_destructive(cli.yes, &format!("Terminate instance {}", inst.id))?;
            }
            app::destroy(&ec2, found.as_ref(), &s, *all, &mut log)?;
        }
        Command::Check | Command::Config => unreachable!("handled above"),
    }
    Ok(())
}
