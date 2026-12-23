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

    /// Use HOST for ssh/deploy instead of looking it up in AWS.
    #[arg(long, global = true, value_name = "HOST")]
    pub address: Option<String>,

    /// EC2 Name tag for the instance.
    #[arg(long, global = true, value_name = "TAG")]
    pub name: Option<String>,

    /// Project tag, used to scope list/destroy.
    #[arg(long, global = true, value_name = "NAME")]
    pub project: Option<String>,

    /// AWS region.
    #[arg(long, global = true, value_name = "REGION")]
    pub region: Option<String>,

    /// EC2 instance type (overrides ec2Host.instanceType).
    #[arg(long, global = true, value_name = "TYPE")]
    pub instance_type: Option<String>,

    /// Instance type used for the install, before resizing to --instance-type.
    #[arg(long, global = true, value_name = "TYPE")]
    pub provisioning_instance_type: Option<String>,

    /// Where nixos-anywhere builds the system: remote (default), local, or auto.
    /// Use `local` to build on this machine and copy the closure (avoids
    /// out-of-memory deaths on a small installer).
    #[arg(long, global = true, value_name = "WHEN")]
    pub build_on: Option<String>,

    /// Print every external command (aws/nix/ssh/rsync) before running it.
    #[arg(short = 'v', long, global = true)]
    pub verbose: bool,

    /// Terminate any existing instance before creating a new one.
    #[arg(long, global = true)]
    pub recreate: bool,

    /// Do not prompt before destructive steps.
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum Command {
    /// Create the instance if missing, then install NixOS (wipes the disk).
    Provision,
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
    /// Show the instance's state, type and host.
    Status,
    /// List managed instances for this project.
    List,
    /// Terminate the instance.
    Destroy {
        /// Also delete the security group and key pair.
        #[arg(long)]
        all: bool,
    },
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
            instance_type: self.instance_type.clone(),
            provisioning_instance_type: self.provisioning_instance_type.clone(),
            build_on: self.build_on.clone(),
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
        let a = parse(&["ec2", "--region", "us-west-2", "provision"]);
        assert_eq!(a.command, Command::Provision);
        assert_eq!(a.region.as_deref(), Some("us-west-2"));

        let b = parse(&["ec2", "provision", "--region=us-west-2"]);
        assert_eq!(b.region.as_deref(), Some("us-west-2"));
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
    fn parses_instance_type() {
        let c = parse(&["ec2", "provision", "--instance-type", "t3.micro"]);
        assert_eq!(c.instance_type.as_deref(), Some("t3.micro"));
    }

    #[test]
    fn parses_provisioning_instance_type() {
        let before = parse(&["ec2", "--provisioning-instance-type", "t3.small", "provision"]);
        assert_eq!(
            before.provisioning_instance_type.as_deref(),
            Some("t3.small")
        );

        let after = parse(&["ec2", "provision", "--provisioning-instance-type=t3.medium"]);
        assert_eq!(
            after.provisioning_instance_type.as_deref(),
            Some("t3.medium")
        );
    }

    #[test]
    fn parses_verbose() {
        assert!(parse(&["ec2", "provision", "--verbose"]).verbose);
        assert!(parse(&["ec2", "-v", "ssh"]).verbose);
        assert!(!parse(&["ec2", "provision"]).verbose);
    }

    #[test]
    fn parses_provision() {
        assert_eq!(parse(&["ec2", "provision"]).command, Command::Provision);
    }

    #[test]
    fn parses_build_on() {
        assert_eq!(
            parse(&["ec2", "--build-on", "local", "provision"])
                .build_on
                .as_deref(),
            Some("local")
        );
    }

    #[test]
    fn rejects_unknown_command() {
        assert!(Cli::try_parse_from(["ec2", "frobnicate"]).is_err());
    }

    #[test]
    fn rejects_flag_for_wrong_command() {
        assert!(Cli::try_parse_from(["ec2", "provision", "--all"]).is_err());
    }

    #[test]
    fn missing_value_is_an_error() {
        assert!(Cli::try_parse_from(["ec2", "provision", "--region"]).is_err());
    }
}
