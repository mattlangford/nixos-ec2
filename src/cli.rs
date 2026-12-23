use clap::{Parser, Subcommand};

use crate::config::Overrides;

/// Provision and deploy NixOS flakes to AWS EC2.
#[derive(Parser, Debug)]
#[command(name = "ec2", version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// nixosConfigurations.<NAME> to operate on.
    #[arg(long, global = true, value_name = "NAME")]
    pub host_name: Option<String>,

    /// Use HOST for ssh/install/deploy instead of looking it up in AWS.
    #[arg(long, global = true, value_name = "HOST")]
    pub address: Option<String>,

    /// EC2 Name tag for the instance.
    #[arg(long, global = true, value_name = "TAG")]
    pub name: Option<String>,

    /// Project tag, used to scope list/destroy/gc.
    #[arg(long, global = true, value_name = "NAME")]
    pub project: Option<String>,

    /// AWS region.
    #[arg(long, global = true, value_name = "REGION")]
    pub region: Option<String>,

    /// Auto-destroy after e.g. 30m, 8h, 2d (sets a DestroyAfter tag).
    #[arg(long, global = true, value_name = "DURATION")]
    pub ttl: Option<String>,

    /// Terminate any existing instance before creating a new one.
    #[arg(long, global = true)]
    pub recreate: bool,

    /// Project config to read (a plain Nix attrset).
    #[arg(long, global = true, env = "EC2_FILE", default_value = ".ec2.nix", value_name = "PATH")]
    pub file: String,

    /// Do not prompt before destructive steps.
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum Command {
    /// Create the instance if missing, then install NixOS (wipes the disk).
    Up,
    /// Create the instance if missing; do not install.
    Provision,
    /// Run nixos-anywhere against the instance (wipes the disk).
    Install,
    /// rsync the working tree to the box and nixos-rebuild switch.
    Deploy,
    /// Evaluate the flake's system locally.
    Check,
    /// Open a shell on the instance as root.
    Ssh,
    /// Print the instance's public host.
    Host {
        /// Print the IP address instead of the DNS name.
        #[arg(long)]
        ip: bool,
    },
    /// Show the instance's state, type, host and TTL.
    Status,
    /// List managed instances for this project.
    List,
    /// Terminate the instance.
    Destroy {
        /// Also delete the security group, key pair and Elastic IP.
        #[arg(long)]
        all: bool,
    },
    /// Terminate managed instances whose TTL has expired.
    Gc,
    /// Print the resolved configuration as JSON.
    Config,
}

impl Cli {
    pub fn overrides(&self) -> Overrides {
        Overrides {
            host_name: self.host_name.clone(),
            address: self.address.clone(),
            name: self.name.clone(),
            project: self.project.clone(),
            region: self.region.clone(),
            ttl: self.ttl.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args.iter().copied()).unwrap()
    }

    #[test]
    fn parses_global_flags_before_and_after_subcommand() {
        let a = parse(&["ec2", "--ttl", "8h", "up"]);
        assert_eq!(a.command, Command::Up);
        assert_eq!(a.ttl.as_deref(), Some("8h"));

        let b = parse(&["ec2", "up", "--ttl=8h"]);
        assert_eq!(b.ttl.as_deref(), Some("8h"));
    }

    #[test]
    fn parses_destroy_flags() {
        let c = parse(&["ec2", "destroy", "--all", "-y"]);
        assert_eq!(c.command, Command::Destroy { all: true });
        assert!(c.yes);
    }

    #[test]
    fn parses_host_ip() {
        let c = parse(&["ec2", "host", "--ip"]);
        assert_eq!(c.command, Command::Host { ip: true });
    }

    #[test]
    fn rejects_unknown_command() {
        assert!(Cli::try_parse_from(["ec2", "frobnicate"]).is_err());
    }

    #[test]
    fn rejects_flag_for_wrong_command() {
        assert!(Cli::try_parse_from(["ec2", "up", "--all"]).is_err());
    }

    #[test]
    fn missing_value_is_an_error() {
        assert!(Cli::try_parse_from(["ec2", "up", "--ttl"]).is_err());
    }
}
