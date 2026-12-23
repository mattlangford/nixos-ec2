use crate::error::{bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::flake::Flake;

pub const DEFAULT_REGION: &str = "us-east-2";
pub const DEFAULT_INSTANCE_TYPE: &str = "t3.small";
/// Smallest burstable types with enough RAM (~2 GiB) to kexec the ~430 MiB
/// NixOS installer and build the closure on the remote box.
pub const DEFAULT_PROVISIONING_X86: &str = "t3.medium";
pub const DEFAULT_PROVISIONING_ARM: &str = "t4g.medium";
/// Where nixos-anywhere builds the system (see `app::install_args`).
pub const DEFAULT_BUILD_ON: &str = "remote";
pub const DEFAULT_DISK_GB: u32 = 30;
pub const DEFAULT_TARGET_USER: &str = "ec2-user";
pub const DEFAULT_ALLOW_CIDR: &str = "0.0.0.0/0";
pub const VOLUME_TYPE: &str = "gp3";
pub const HARDWARE_CONFIG: &str = "./hardware-configuration.nix";
pub const NIXOS_ANYWHERE_REV: &str = "8a02f36fb0e1451749e83d867dd3ab41ce8ef230";
pub const MANAGED_BY: &str = "nixos-ec2";

/// The evaluated `config.ec2Host` attrset from the NixOS module in `module.nix`.
/// Every field is optional, so a flake that does not import the module still
/// works with the built-in defaults below.
#[derive(Debug, Default)]
pub struct Ec2Options {
    pub project: Option<String>,
    pub name: Option<String>,
    pub region: Option<String>,
    pub instance_type: Option<String>,
    pub provisioning_instance_type: Option<String>,
    pub build_on: Option<String>,
    pub disk_size_gb: Option<u32>,
    pub ssh_key: Option<String>,
    pub key_name: Option<String>,
    pub target_user: Option<String>,
    pub allow_cidr: Option<String>,
}

impl Ec2Options {
    pub fn from_value(v: &serde_json::Value) -> Result<Self> {
        let string = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
        let disk_size_gb = match v.get("diskSizeGB") {
            None | Some(serde_json::Value::Null) => None,
            Some(x) => {
                let n = x
                    .as_u64()
                    .with_context(|| format!("diskSizeGB {x} is not an integer"))?;
                Some(
                    u32::try_from(n)
                        .with_context(|| format!("diskSizeGB {n} is out of range"))?,
                )
            }
        };
        Ok(Ec2Options {
            project: string("project"),
            name: string("name"),
            region: string("region"),
            instance_type: string("instanceType"),
            provisioning_instance_type: string("provisioningInstanceType"),
            build_on: string("buildOn"),
            disk_size_gb,
            ssh_key: string("sshKey"),
            key_name: string("keyName"),
            target_user: string("targetUser"),
            allow_cidr: string("allowCidr"),
        })
    }
}

/// Values that come from the command line (highest precedence).
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub host_name: Option<String>,
    pub address: Option<String>,
    pub name: Option<String>,
    pub project: Option<String>,
    pub region: Option<String>,
    pub instance_type: Option<String>,
    pub provisioning_instance_type: Option<String>,
    pub build_on: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub project: String,
    pub host: String,
    pub name: String,
    pub region: String,
    pub arch: String,
    pub instance_type: String,
    /// Type the box is launched as for the install, before resizing to
    /// `instance_type`.
    pub provisioning_instance_type: String,
    /// Where nixos-anywhere builds the system: `remote`, `local` or `auto`.
    pub build_on: String,
    pub disk_gb: u32,
    pub target_user: String,
    /// Private key we will actually use, if one exists locally.
    pub ssh_key: Option<PathBuf>,
    /// Where a key would be generated if AWS has none.
    pub key_path: PathBuf,
    pub key_name: String,
    pub allow_cidr: String,
    /// Includes 22, from the flake firewall.
    pub tcp_ports: Vec<u16>,
    pub udp_ports: Vec<u16>,
    pub address: Option<String>,
}

impl Settings {
    pub fn sg_name(&self) -> String {
        format!("{}-sg", self.name)
    }

    pub fn remote_dir(&self) -> String {
        format!("/root/{}", self.project)
    }

    pub fn ami_ssm_param(&self) -> String {
        format!(
            "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-{}",
            self.arch
        )
    }
}

/// CLI value wins, then the flake's `ec2Host` option, then the default.
fn pick(cli: Option<String>, opt: Option<String>, default: &str) -> String {
    cli.or(opt).unwrap_or_else(|| default.to_string())
}

/// Map a Nix system string to the EC2 AMI architecture name.
pub fn arch_for_system(system: &str) -> Result<&'static str> {
    match system {
        "x86_64-linux" => Ok("x86_64"),
        "aarch64-linux" => Ok("arm64"),
        other => bail!("unsupported Nix system '{other}' (expected x86_64-linux or aarch64-linux)"),
    }
}

/// Default provisioning type for an EC2 arch name (from [`arch_for_system`]).
/// Resizing cannot change architecture, so the provisioning type must match the
/// runtime instance's family.
pub fn auto_provisioning_type(arch: &str) -> Result<&'static str> {
    match arch {
        "x86_64" => Ok(DEFAULT_PROVISIONING_X86),
        "arm64" => Ok(DEFAULT_PROVISIONING_ARM),
        other => bail!(
            "no default provisioning instance type for arch '{other}'; set ec2Host.provisioningInstanceType"
        ),
    }
}

/// Expand a leading `~` in a user-supplied path. The `ec2Host.sshKey` option is
/// documented as `~/.ssh/<name>`, which the shell would expand but Nix does not.
fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// Union, sorted and de-duplicated. Used to add the always-open ports.
pub fn merge_ports(flake: &[u16], always: &[u16]) -> Vec<u16> {
    let mut v: Vec<u16> = flake.iter().chain(always).copied().collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Turn an arbitrary project directory name into a safe AWS tag value.
pub fn sanitize_project(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Build the tag set for a new instance.
pub fn build_tags(name: &str, project: &str) -> Vec<(String, String)> {
    vec![
        ("Name".to_string(), name.to_string()),
        ("Project".to_string(), project.to_string()),
        ("ManagedBy".to_string(), MANAGED_BY.to_string()),
    ]
}

pub fn resolve(
    cli: &Overrides,
    flake: &dyn Flake,
    project_default: &str,
    home: &Path,
) -> Result<Settings> {
    let host = match cli.host_name.clone() {
        Some(h) => h,
        None => {
            let names = flake.config_names()?;
            match names.len() {
                1 => names.into_iter().next().unwrap(),
                0 => bail!("no nixosConfigurations found in this flake"),
                _ => bail!(
                    "this flake has {} configurations; pass --host-name to choose one",
                    names.len()
                ),
            }
        }
    };

    // Everything per-host comes back from one `nix eval`.
    let info = flake.inspect(&host)?;
    let opts = Ec2Options::from_value(&info.ec2)?;

    let arch = arch_for_system(info.system.as_deref().unwrap_or_default())?;
    let tcp_ports = merge_ports(&info.tcp_ports, &[22]);
    let udp_ports = merge_ports(&info.udp_ports, &[]);

    let project = sanitize_project(
        &cli.project
            .clone()
            .or(opts.project)
            .unwrap_or_else(|| project_default.to_string()),
    );
    let name = sanitize_project(
        &cli.name
            .clone()
            .or(opts.name)
            .unwrap_or_else(|| format!("{project}-{host}")),
    );

    let region = pick(cli.region.clone(), opts.region, DEFAULT_REGION);
    let instance_type = pick(
        cli.instance_type.clone(),
        opts.instance_type,
        DEFAULT_INSTANCE_TYPE,
    );
    // Provisioning type: an explicit choice (CLI > flake) or auto by arch.
    let provisioning_instance_type = match cli
        .provisioning_instance_type
        .clone()
        .or(opts.provisioning_instance_type)
    {
        Some(t) => t,
        None => auto_provisioning_type(arch)?.to_string(),
    };
    let build_on = pick(cli.build_on.clone(), opts.build_on, DEFAULT_BUILD_ON);
    let disk_gb = opts.disk_size_gb.unwrap_or(DEFAULT_DISK_GB);
    let target_user = opts
        .target_user
        .unwrap_or_else(|| DEFAULT_TARGET_USER.to_string());
    let allow_cidr = opts
        .allow_cidr
        .unwrap_or_else(|| DEFAULT_ALLOW_CIDR.to_string());

    let key_name = opts.key_name.unwrap_or_else(|| name.clone());
    let key_path = home.join(".ssh").join(&key_name);
    let ssh_key = opts
        .ssh_key
        .map(|p| expand_tilde(&p, home))
        .or_else(|| key_path.exists().then(|| key_path.clone()));

    Ok(Settings {
        project,
        host,
        name,
        region,
        arch: arch.to_string(),
        instance_type,
        provisioning_instance_type,
        build_on,
        disk_gb,
        target_user,
        ssh_key,
        key_path,
        key_name,
        allow_cidr,
        tcp_ports,
        udp_ports,
        address: cli.address.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flake::FakeFlake;

    fn flake(ec2: serde_json::Value) -> FakeFlake {
        FakeFlake {
            hosts: vec!["web".into()],
            system: Some("x86_64-linux".into()),
            tcp: vec![80, 443],
            udp: vec![51820],
            ec2,
        }
    }

    fn resolve_with(cli: Overrides, ec2: serde_json::Value) -> Result<Settings> {
        resolve(&cli, &flake(ec2), "nixos-ec2", Path::new("/home/tester"))
    }

    #[test]
    fn derives_arch_ports_and_defaults() {
        let s = resolve_with(Overrides::default(), serde_json::json!({})).unwrap();
        assert_eq!(s.host, "web");
        assert_eq!(s.arch, "x86_64");
        assert_eq!(s.project, "nixos-ec2");
        assert_eq!(s.name, "nixos-ec2-web");
        assert_eq!(s.region, DEFAULT_REGION);
        assert_eq!(s.instance_type, DEFAULT_INSTANCE_TYPE);
        // Auto by arch: x86_64 -> t3.small.
        assert_eq!(s.provisioning_instance_type, DEFAULT_PROVISIONING_X86);
        assert_eq!(s.tcp_ports, vec![22, 80, 443]); // 22 always present, sorted
        assert_eq!(s.udp_ports, vec![51820]);
        assert_eq!(s.sg_name(), "nixos-ec2-web-sg");
        assert_eq!(s.remote_dir(), "/root/nixos-ec2");
        assert!(s.ami_ssm_param().ends_with("x86_64"));
    }

    #[test]
    fn reads_options_from_the_flake() {
        let s = resolve_with(
            Overrides::default(),
            serde_json::json!({
                "project": "rsvp",
                "name": "rsvp-prod",
                "instanceType": "t3.micro",
                "diskSizeGB": 20,
                "targetUser": "ubuntu",
                "allowCidr": "10.0.0.0/8"
            }),
        )
        .unwrap();
        assert_eq!(s.project, "rsvp");
        assert_eq!(s.name, "rsvp-prod");
        assert_eq!(s.instance_type, "t3.micro");
        assert_eq!(s.disk_gb, 20);
        assert_eq!(s.target_user, "ubuntu");
        assert_eq!(s.allow_cidr, "10.0.0.0/8");
    }

    #[test]
    fn cli_overrides_flake_options() {
        let cli = Overrides {
            instance_type: Some("c5.large".into()),
            region: Some("eu-west-1".into()),
            ..Default::default()
        };
        let s = resolve_with(
            cli,
            serde_json::json!({ "instanceType": "t3.micro", "region": "us-east-2" }),
        )
        .unwrap();
        assert_eq!(s.instance_type, "c5.large");
        assert_eq!(s.region, "eu-west-1");
    }

    #[test]
    fn arm64_maps_to_arm_arch() {
        let f = FakeFlake {
            hosts: vec!["web".into()],
            system: Some("aarch64-linux".into()),
            ..Default::default()
        };
        let s = resolve(&Overrides::default(), &f, "p", Path::new("/home/t")).unwrap();
        assert_eq!(s.arch, "arm64");
        assert!(s.ami_ssm_param().ends_with("-arm64"));
        assert_eq!(s.provisioning_instance_type, DEFAULT_PROVISIONING_ARM);
    }

    #[test]
    fn auto_provisioning_type_by_arch() {
        assert_eq!(auto_provisioning_type("x86_64").unwrap(), "t3.medium");
        assert_eq!(auto_provisioning_type("arm64").unwrap(), "t4g.medium");
        assert!(auto_provisioning_type("riscv64").is_err());
    }

    #[test]
    fn provisioning_type_precedence() {
        // Flake option beats auto.
        let s = resolve_with(
            Overrides::default(),
            serde_json::json!({ "provisioningInstanceType": "t3.medium" }),
        )
        .unwrap();
        assert_eq!(s.provisioning_instance_type, "t3.medium");

        // CLI beats the flake option.
        let cli = Overrides {
            provisioning_instance_type: Some("m5.large".into()),
            ..Default::default()
        };
        let s = resolve_with(
            cli,
            serde_json::json!({ "provisioningInstanceType": "t3.medium" }),
        )
        .unwrap();
        assert_eq!(s.provisioning_instance_type, "m5.large");

        // The runtime type is independent of the provisioning type.
        let cli = Overrides {
            instance_type: Some("t3.micro".into()),
            ..Default::default()
        };
        let s = resolve_with(cli, serde_json::json!({})).unwrap();
        assert_eq!(s.instance_type, "t3.micro");
        assert_eq!(s.provisioning_instance_type, "t3.medium");
    }

    #[test]
    fn expands_tilde_in_ssh_key() {
        let s = resolve_with(
            Overrides::default(),
            serde_json::json!({ "sshKey": "~/.ssh/id_ed25519" }),
        )
        .unwrap();
        assert_eq!(
            s.ssh_key.as_deref(),
            Some(Path::new("/home/tester/.ssh/id_ed25519"))
        );

        // Absolute paths are left untouched.
        let s = resolve_with(
            Overrides::default(),
            serde_json::json!({ "sshKey": "/abs/key" }),
        )
        .unwrap();
        assert_eq!(s.ssh_key.as_deref(), Some(Path::new("/abs/key")));
    }

    #[test]
    fn multiple_hosts_without_pick_errors() {
        let f = FakeFlake {
            hosts: vec!["a".into(), "b".into()],
            system: Some("x86_64-linux".into()),
            ..Default::default()
        };
        let err = resolve(&Overrides::default(), &f, "p", Path::new("/home/t")).unwrap_err();
        assert!(err.to_string().contains("--host-name"));
    }

    #[test]
    fn project_is_sanitized() {
        assert_eq!(sanitize_project("my cool/project"), "my-cool-project");
    }

    #[test]
    fn tags_include_name_project_and_managed_by() {
        let tags = build_tags("box", "rsvp");
        assert!(tags.contains(&("Name".into(), "box".into())));
        assert!(tags.contains(&("Project".into(), "rsvp".into())));
        assert!(tags.contains(&("ManagedBy".into(), MANAGED_BY.into())));
    }

    #[test]
    fn merge_ports_dedups_and_sorts() {
        assert_eq!(merge_ports(&[80, 22], &[22]), vec![22, 80]);
    }

    #[test]
    fn parses_ec2_options_json() {
        let opts = Ec2Options::from_value(&serde_json::json!({
            "project": "rsvp",
            "instanceType": "t3.small",
            "diskSizeGB": 20,
            "sshKey": "/keys/k",
            "targetUser": "ubuntu"
        }))
        .unwrap();
        assert_eq!(opts.project.as_deref(), Some("rsvp"));
        assert_eq!(opts.instance_type.as_deref(), Some("t3.small"));
        assert_eq!(opts.provisioning_instance_type.as_deref(), None);
        assert_eq!(opts.disk_size_gb, Some(20));
        assert_eq!(opts.ssh_key.as_deref(), Some("/keys/k"));
        assert_eq!(opts.target_user.as_deref(), Some("ubuntu"));
        assert_eq!(opts.region, None);

        let with_provisioning = Ec2Options::from_value(&serde_json::json!({
            "provisioningInstanceType": "t4g.small"
        }))
        .unwrap();
        assert_eq!(
            with_provisioning.provisioning_instance_type.as_deref(),
            Some("t4g.small")
        );
    }

    #[test]
    fn rejects_out_of_range_disk_size() {
        assert!(Ec2Options::from_value(&serde_json::json!({ "diskSizeGB": 5_000_000_000u64 })).is_err());
    }
}
