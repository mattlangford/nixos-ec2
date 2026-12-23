use crate::error::{bail, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::duration::parse_duration;
use crate::flake::Flake;

pub const DEFAULT_REGION: &str = "us-east-2";
pub const DEFAULT_INSTANCE_TYPE: &str = "t3.small";
pub const DEFAULT_DISK_GB: u32 = 30;
pub const DEFAULT_VOLUME_TYPE: &str = "gp3";
pub const DEFAULT_TARGET_USER: &str = "ec2-user";
pub const DEFAULT_HW_CONFIG: &str = "./hardware-configuration.nix";
pub const DEFAULT_ANYWHERE_REV: &str = "8a02f36fb0e1451749e83d867dd3ab41ce8ef230";
pub const MANAGED_BY: &str = "nixos-ec2";

/// The parsed contents of `.ec2.nix`. Every key is optional.
#[derive(Debug, Default)]
pub struct FileConfig {
    pub project: Option<String>,
    pub host: Option<String>,
    pub name: Option<String>,
    pub region: Option<String>,
    pub instance_type: Option<String>,
    pub disk_size_gb: Option<u32>,
    pub volume_type: Option<String>,
    pub target_user: Option<String>,
    pub ssh_key: Option<String>,
    pub key_name: Option<String>,
    pub vpc_id: Option<String>,
    pub subnet_id: Option<String>,
    pub allow_cidr: Option<String>,
    pub enable_eip: Option<bool>,
    pub ports_tcp: Vec<u16>,
    pub ports_udp: Vec<u16>,
    pub ttl: Option<String>,
    pub hardware_config: Option<String>,
    pub nixos_anywhere_rev: Option<String>,
    pub remote_dir: Option<String>,
    pub ami_id: Option<String>,
    pub ami_ssm_param: Option<String>,
    pub extra_tags: Option<String>,
    pub security_group_name: Option<String>,
}

impl FileConfig {
    /// Build from the JSON produced by `nix eval --json --file .ec2.nix`.
    /// Written by hand instead of deriving `serde::Deserialize` so the crate
    /// does not pull in the proc-macro dependency tree.
    pub fn from_value(v: &serde_json::Value) -> Self {
        let string = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
        let number = |k: &str| v.get(k).and_then(|x| x.as_u64()).map(|n| n as u32);
        let boolean = |k: &str| v.get(k).and_then(|x| x.as_bool());
        let ports = |k: &str| -> Vec<u16> {
            v.get(k)
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|n| n.as_u64()).map(|n| n as u16).collect())
                .unwrap_or_default()
        };
        FileConfig {
            project: string("project"),
            host: string("host"),
            name: string("name"),
            region: string("region"),
            instance_type: string("instanceType"),
            disk_size_gb: number("diskSizeGB"),
            volume_type: string("volumeType"),
            target_user: string("targetUser"),
            ssh_key: string("sshKey"),
            key_name: string("keyName"),
            vpc_id: string("vpcId"),
            subnet_id: string("subnetId"),
            allow_cidr: string("allowCidr"),
            enable_eip: boolean("enableEip"),
            ports_tcp: ports("portsTcp"),
            ports_udp: ports("portsUdp"),
            ttl: string("ttl"),
            hardware_config: string("hardwareConfig"),
            nixos_anywhere_rev: string("nixosAnywhereRev"),
            remote_dir: string("remoteDir"),
            ami_id: string("amiId"),
            ami_ssm_param: string("amiSsmParam"),
            extra_tags: string("extraTags"),
            security_group_name: string("securityGroupName"),
        }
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
    pub ttl: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub project: String,
    pub host: String,
    pub name: String,
    pub region: String,
    pub arch: String,
    pub instance_type: String,
    pub disk_gb: u32,
    pub volume_type: String,
    pub target_user: String,
    /// Private key we will actually use, if one exists locally.
    pub ssh_key: Option<PathBuf>,
    /// Where a key would be generated if AWS has none.
    pub key_path: PathBuf,
    pub key_name: String,
    pub vpc_id: Option<String>,
    pub subnet_id: Option<String>,
    pub allow_cidr: String,
    pub enable_eip: bool,
    /// Includes 22, from the flake firewall + extras.
    pub tcp_ports: Vec<u16>,
    pub udp_ports: Vec<u16>,
    pub ttl: Option<String>,
    pub hardware_config: Option<String>,
    pub nixos_anywhere_rev: String,
    pub remote_dir: String,
    pub ami_id: Option<String>,
    pub ami_ssm_param: String,
    pub extra_tags: Vec<(String, String)>,
    pub sg_name: String,
    pub address: Option<String>,
}

fn env_of(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).cloned().filter(|s| !s.is_empty())
}

/// First Some wins.
fn first_of(a: Option<String>, b: Option<String>, c: Option<String>) -> Option<String> {
    a.or(b).or(c)
}

fn pick(a: Option<String>, b: Option<String>, c: Option<String>, default: &str) -> String {
    first_of(a, b, c).unwrap_or_else(|| default.to_string())
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Map a Nix system string to the EC2 AMI architecture name.
pub fn arch_for_system(system: &str) -> Result<&'static str> {
    match system {
        "x86_64-linux" => Ok("x86_64"),
        "aarch64-linux" => Ok("arm64"),
        other => bail!("unsupported Nix system '{other}' (expected x86_64-linux or aarch64-linux)"),
    }
}

/// Union of the flake's ports, the extra ports and the always-open ports,
/// sorted and de-duplicated.
pub fn merge_ports(flake: &[u16], extra: &[u16], always: &[u16]) -> Vec<u16> {
    let mut v: Vec<u16> = flake.iter().chain(extra).chain(always).copied().collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Turn an arbitrary project directory name into a safe AWS tag value.
pub fn sanitize_project(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .collect()
}

/// Parse `Key=Value,Key2=Value2` into a list of tags.
pub fn parse_extra_tags(s: &str) -> Vec<(String, String)> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
            None => (p.to_string(), String::new()),
        })
        .collect()
}

/// Build the full tag set for a new instance.
pub fn build_tags(
    name: &str,
    project: &str,
    ttl: Option<&str>,
    now: i64,
    extra: &[(String, String)],
) -> Result<Vec<(String, String)>> {
    let mut tags = vec![
        ("Name".to_string(), name.to_string()),
        ("Project".to_string(), project.to_string()),
        ("ManagedBy".to_string(), MANAGED_BY.to_string()),
    ];
    if let Some(ttl) = ttl {
        let secs = parse_duration(ttl)?;
        tags.push(("DestroyAfter".to_string(), (now + secs as i64).to_string()));
        tags.push(("Ttl".to_string(), ttl.to_string()));
    }
    for (k, v) in extra {
        tags.push((k.clone(), v.clone()));
    }
    Ok(tags)
}

#[allow(clippy::too_many_arguments)]
pub fn resolve(
    cli: &Overrides,
    file: &FileConfig,
    env: &BTreeMap<String, String>,
    flake: &dyn Flake,
    project_default: &str,
    home: &Path,
) -> Result<Settings> {
    let host = match first_of(
        cli.host_name.clone(),
        env_of(env, "EC2_HOST_NAME"),
        file.host.clone(),
    ) {
        Some(h) => h,
        None => {
            let names = flake.config_names()?;
            match names.len() {
                1 => names.into_iter().next().unwrap(),
                0 => bail!("no nixosConfigurations found in this flake"),
                _ => bail!(
                    "this flake has {} configurations; set 'host' in .ec2.nix or pass --host-name",
                    names.len()
                ),
            }
        }
    };

    let system = flake.host_system(&host)?.unwrap_or_default();
    let arch = arch_for_system(&system)?;

    let tcp_ports = merge_ports(&flake.tcp_ports(&host)?, &file.ports_tcp, &[22]);
    let udp_ports = merge_ports(&flake.udp_ports(&host)?, &file.ports_udp, &[]);

    let project = sanitize_project(
        &first_of(
            cli.project.clone(),
            env_of(env, "EC2_PROJECT"),
            file.project.clone(),
        )
        .unwrap_or_else(|| project_default.to_string()),
    );

    let name = first_of(cli.name.clone(), env_of(env, "EC2_NAME"), file.name.clone())
        .unwrap_or_else(|| format!("{project}-{host}"));

    let region = pick(
        cli.region.clone(),
        env_of(env, "EC2_REGION"),
        file.region.clone(),
        DEFAULT_REGION,
    );

    let instance_type = pick(
        None,
        env_of(env, "EC2_INSTANCE_TYPE"),
        file.instance_type.clone(),
        DEFAULT_INSTANCE_TYPE,
    );

    let disk_gb = env_of(env, "EC2_DISK_GB")
        .and_then(|s| s.parse::<u32>().ok())
        .or(file.disk_size_gb)
        .unwrap_or(DEFAULT_DISK_GB);

    let volume_type = pick(
        None,
        env_of(env, "EC2_VOLUME_TYPE"),
        file.volume_type.clone(),
        DEFAULT_VOLUME_TYPE,
    );

    let target_user = pick(
        None,
        env_of(env, "EC2_TARGET_USER"),
        file.target_user.clone(),
        DEFAULT_TARGET_USER,
    );

    let hardware_config = first_of(
        env_of(env, "EC2_HW_CONFIG"),
        file.hardware_config.clone(),
        Some(DEFAULT_HW_CONFIG.to_string()),
    )
    .filter(|s| !s.is_empty());

    let nixos_anywhere_rev = pick(
        None,
        env_of(env, "EC2_ANYWHERE_REV"),
        file.nixos_anywhere_rev.clone(),
        DEFAULT_ANYWHERE_REV,
    );

    let remote_dir = pick(
        None,
        env_of(env, "EC2_REMOTE_DIR"),
        file.remote_dir.clone(),
        &format!("/root/{project}"),
    );

    let vpc_id = first_of(env_of(env, "EC2_VPC_ID"), file.vpc_id.clone(), None);
    let subnet_id = first_of(env_of(env, "EC2_SUBNET_ID"), file.subnet_id.clone(), None);

    let allow_cidr = pick(
        None,
        env_of(env, "EC2_ALLOW_CIDR"),
        file.allow_cidr.clone(),
        "0.0.0.0/0",
    );

    let enable_eip = env_of(env, "EC2_ENABLE_EIP")
        .and_then(|s| parse_bool(&s))
        .or(file.enable_eip)
        .unwrap_or(false);

    let ami_id = first_of(env_of(env, "EC2_AMI_ID"), file.ami_id.clone(), None);
    let ami_ssm_param = pick(
        None,
        env_of(env, "EC2_AMI_SSM_PARAM"),
        file.ami_ssm_param.clone(),
        &format!("/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-{arch}"),
    );

    let ttl = first_of(cli.ttl.clone(), env_of(env, "EC2_TTL"), file.ttl.clone());
    if let Some(t) = &ttl {
        parse_duration(t)?; // fail early on a bad duration
    }

    let key_name = first_of(env_of(env, "EC2_KEY_NAME"), file.key_name.clone(), None)
        .unwrap_or_else(|| name.clone());
    let key_path = home.join(".ssh").join(&key_name);
    let ssh_key = first_of(
        env_of(env, "EC2_SSH_KEY"),
        file.ssh_key.clone(),
        if key_path.exists() { Some(key_path.display().to_string()) } else { None },
    )
    .map(PathBuf::from);

    let sg_name = pick(
        None,
        env_of(env, "EC2_SECURITY_GROUP_NAME"),
        file.security_group_name.clone(),
        &format!("{name}-sg"),
    );

    let address = first_of(cli.address.clone(), env_of(env, "EC2_ADDRESS"), None);

    Ok(Settings {
        project,
        host,
        name,
        region,
        arch: arch.to_string(),
        instance_type,
        disk_gb,
        volume_type,
        target_user,
        ssh_key,
        key_path,
        key_name,
        vpc_id,
        subnet_id,
        allow_cidr,
        enable_eip,
        tcp_ports,
        udp_ports,
        ttl,
        hardware_config,
        nixos_anywhere_rev,
        remote_dir,
        ami_id,
        ami_ssm_param,
        extra_tags: parse_extra_tags(file.extra_tags.as_deref().unwrap_or("")),
        sg_name,
        address,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flake::FakeFlake;
    use std::collections::BTreeMap;

    fn flake() -> FakeFlake {
        FakeFlake {
            hosts: vec!["web".into()],
            system: Some("x86_64-linux".into()),
            tcp: vec![80, 443],
            udp: vec![51820],
        }
    }

    fn resolve_with(
        cli: Overrides,
        file: FileConfig,
        env: &[(&str, &str)],
    ) -> Result<Settings> {
        let env: BTreeMap<String, String> =
            env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let home = Path::new("/home/tester");
        resolve(&cli, &file, &env, &flake(), "nixos-ec2", home)
    }

    #[test]
    fn derives_arch_ports_and_defaults() {
        let s = resolve_with(Overrides::default(), FileConfig::default(), &[]).unwrap();
        assert_eq!(s.host, "web");
        assert_eq!(s.arch, "x86_64");
        assert_eq!(s.project, "nixos-ec2");
        assert_eq!(s.name, "nixos-ec2-web");
        assert_eq!(s.region, DEFAULT_REGION);
        // 22 is always present, union with the flake's ports, sorted.
        assert_eq!(s.tcp_ports, vec![22, 80, 443]);
        assert_eq!(s.udp_ports, vec![51820]);
        assert_eq!(s.ami_ssm_param, "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-x86_64");
        assert_eq!(s.sg_name, "nixos-ec2-web-sg");
        assert!(!s.enable_eip);
    }

    #[test]
    fn arm64_maps_to_arm_arch() {
        let f = FakeFlake {
            hosts: vec!["web".into()],
            system: Some("aarch64-linux".into()),
            tcp: vec![],
            udp: vec![],
        };
        let s = resolve(
            &Overrides::default(),
            &FileConfig::default(),
            &BTreeMap::new(),
            &f,
            "p",
            Path::new("/home/t"),
        )
        .unwrap();
        assert_eq!(s.arch, "arm64");
        assert!(s.ami_ssm_param.ends_with("-arm64"));
    }

    #[test]
    fn precedence_is_cli_then_env_then_file() {
        let file = FileConfig {
            region: Some("eu-west-1".into()),
            instance_type: Some("m5.large".into()),
            ..Default::default()
        };
        let cli = Overrides {
            region: Some("us-west-2".into()),
            ..Default::default()
        };
        let s = resolve_with(cli, file, &[("EC2_INSTANCE_TYPE", "c5.large")]).unwrap();
        assert_eq!(s.region, "us-west-2"); // CLI beats file
        assert_eq!(s.instance_type, "c5.large"); // env beats file
    }

    #[test]
    fn extra_ports_merge() {
        let file = FileConfig {
            ports_tcp: vec![5432, 80],
            ports_udp: vec![51820, 123],
            ..Default::default()
        };
        let s = resolve_with(Overrides::default(), file, &[]).unwrap();
        assert_eq!(s.tcp_ports, vec![22, 80, 443, 5432]);
        assert_eq!(s.udp_ports, vec![123, 51820]);
    }

    #[test]
    fn multiple_hosts_without_pick_errors() {
        let f = FakeFlake {
            hosts: vec!["a".into(), "b".into()],
            system: Some("x86_64-linux".into()),
            tcp: vec![],
            udp: vec![],
        };
        let err = resolve(
            &Overrides::default(),
            &FileConfig::default(),
            &BTreeMap::new(),
            &f,
            "p",
            Path::new("/home/t"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("--host-name"));
    }

    #[test]
    fn empty_hardware_config_disables_it() {
        let file = FileConfig {
            hardware_config: Some(String::new()),
            ..Default::default()
        };
        let s = resolve_with(Overrides::default(), file, &[]).unwrap();
        assert!(s.hardware_config.is_none());
    }

    #[test]
    fn bad_ttl_is_rejected() {
        let cli = Overrides {
            ttl: Some("nope".into()),
            ..Default::default()
        };
        assert!(resolve_with(cli, FileConfig::default(), &[]).is_err());
    }

    #[test]
    fn project_is_sanitized() {
        assert_eq!(sanitize_project("my cool/project"), "my-cool-project");
    }

    #[test]
    fn extra_tags_parse() {
        assert_eq!(
            parse_extra_tags("Owner=me,Project=web"),
            vec![
                ("Owner".to_string(), "me".to_string()),
                ("Project".to_string(), "web".to_string())
            ]
        );
    }

    #[test]
    fn tags_include_managed_by_and_ttl_epoch() {
        let tags = build_tags("box", "rsvp", Some("8h"), 1000, &[]).unwrap();
        assert!(tags.contains(&("Name".into(), "box".into())));
        assert!(tags.contains(&("Project".into(), "rsvp".into())));
        assert!(tags.contains(&("ManagedBy".into(), MANAGED_BY.into())));
        assert!(tags.contains(&("DestroyAfter".into(), "29800".into())));
        assert!(tags.contains(&("Ttl".into(), "8h".into())));
    }

    #[test]
    fn merge_ports_dedups() {
        assert_eq!(merge_ports(&[80, 22], &[22, 443], &[22]), vec![22, 80, 443]);
    }

    #[test]
    fn parses_ec2_nix_json() {
        let v = serde_json::json!({
            "project": "rsvp",
            "instanceType": "t3.small",
            "diskSizeGB": 20,
            "enableEip": true,
            "portsTcp": [5432, 80]
        });
        let f = FileConfig::from_value(&v);
        assert_eq!(f.project.as_deref(), Some("rsvp"));
        assert_eq!(f.instance_type.as_deref(), Some("t3.small"));
        assert_eq!(f.disk_size_gb, Some(20));
        assert_eq!(f.enable_eip, Some(true));
        assert_eq!(f.ports_tcp, vec![5432, 80]);
        assert_eq!(f.host, None);
    }

    #[test]
    fn missing_keys_default_to_none() {
        let f = FileConfig::from_value(&serde_json::json!({}));
        assert_eq!(f.project, None);
        assert!(f.ports_tcp.is_empty());
    }
}
