use crate::error::{bail, Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Output};

/// The subset of an EC2 instance this tool cares about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Instance {
    pub id: String,
    pub state: String,
    pub public_dns: Option<String>,
    pub public_ip: Option<String>,
    pub instance_type: String,
}

impl Instance {
    pub fn host(&self) -> Option<&str> {
        self.public_dns.as_deref().or(self.public_ip.as_deref())
    }
}

/// Everything needed to launch an instance.
#[derive(Debug, Clone)]
pub struct RunSpec {
    pub ami: String,
    pub instance_type: String,
    pub key_name: String,
    pub security_group: String,
    pub subnet: String,
    pub root_device: String,
    pub disk_gb: u32,
    pub volume_type: String,
    pub tags: Vec<(String, String)>,
}

/// All AWS operations the orchestration layer needs. Implemented for real by
/// [`AwsCli`] and faked in tests, so the decision logic can be tested without
/// touching AWS.
/// A single single-port ingress rule — the only kind this tool manages.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct IngressRule {
    pub proto: String,
    pub port: u16,
    pub cidr: String,
}

/// Parse `SecurityGroups[0].IpPermissions` into the single-port tcp/udp IPv4
/// rules the tool manages (ignoring ranges, other protocols, IPv6 and refs).
pub fn parse_ingress(permissions: &Value) -> Vec<IngressRule> {
    let mut out = Vec::new();
    let Some(list) = permissions.as_array() else {
        return out;
    };
    for perm in list {
        let Some(proto) = perm["IpProtocol"].as_str() else {
            continue;
        };
        if proto != "tcp" && proto != "udp" {
            continue;
        }
        let (Some(from), Some(to)) = (perm["FromPort"].as_u64(), perm["ToPort"].as_u64()) else {
            continue;
        };
        if from != to {
            continue;
        }
        let Ok(port) = u16::try_from(from) else {
            continue;
        };
        if let Some(ranges) = perm["IpRanges"].as_array() {
            for r in ranges {
                if let Some(cidr) = r["CidrIp"].as_str() {
                    out.push(IngressRule {
                        proto: proto.to_string(),
                        port,
                        cidr: cidr.to_string(),
                    });
                }
            }
        }
    }
    out
}

/// What to add and what to remove to turn `current` into `desired`.
pub fn reconcile_rules(
    current: &[IngressRule],
    desired: &[IngressRule],
) -> (Vec<IngressRule>, Vec<IngressRule>) {
    let cur: BTreeSet<IngressRule> = current.iter().cloned().collect();
    let des: BTreeSet<IngressRule> = desired.iter().cloned().collect();
    (
        des.difference(&cur).cloned().collect(),
        cur.difference(&des).cloned().collect(),
    )
}

pub fn revoke_ingress_args(sg: &str, rule: &IngressRule) -> Vec<String> {
    let perm = format!(
        "IpProtocol={},FromPort={},ToPort={},IpRanges=[{{CidrIp={}}}]",
        rule.proto, rule.port, rule.port, rule.cidr
    );
    let mut args = v(&[
        "ec2",
        "revoke-security-group-ingress",
        "--group-id",
        sg,
        "--ip-permissions",
    ]);
    args.push(perm);
    args
}

pub trait Ec2 {
    fn check_credentials(&self) -> Result<()>;
    /// The instance tagged `Name=<name>`, if one exists and isn't terminated.
    fn find_instance_by_name(&self, name: &str) -> Result<Option<Instance>>;
    fn get_instance(&self, id: &str) -> Result<Instance>;
    fn list_managed(&self, managed_by: &str, project: Option<&str>) -> Result<Vec<Instance>>;
    fn key_pair_exists(&self, name: &str) -> Result<bool>;
    fn import_key_pair(&self, name: &str, private_key_path: &Path) -> Result<()>;
    fn delete_key_pair(&self, name: &str) -> Result<()>;
    fn default_vpc(&self) -> Result<Option<String>>;
    fn first_subnet(&self, vpc: &str) -> Result<Option<String>>;
    fn find_security_group(&self, name: &str, vpc: &str) -> Result<Option<String>>;
    fn create_security_group(&self, name: &str, vpc: &str, description: &str) -> Result<String>;
    fn delete_security_group(&self, name: &str) -> Result<()>;
    fn authorize_ingress(&self, sg: &str, proto: &str, port: u16, cidr: &str) -> Result<()>;
    fn describe_ingress(&self, sg: &str) -> Result<Vec<IngressRule>>;
    fn revoke_ingress(&self, sg: &str, rule: &IngressRule) -> Result<()>;
    fn resolve_ami(&self, ssm_param: &str) -> Result<String>;
    fn ami_root_device(&self, ami: &str) -> Result<String>;
    fn run_instance(&self, spec: &RunSpec) -> Result<String>;
    fn stop_instance(&self, id: &str) -> Result<()>;
    fn start_instance(&self, id: &str) -> Result<()>;
    fn modify_instance_type(&self, id: &str, instance_type: &str) -> Result<()>;
    fn wait_running(&self, id: &str) -> Result<()>;
    fn wait_stopped(&self, id: &str) -> Result<()>;
    fn wait_status_ok(&self, id: &str) -> Result<()>;
    fn wait_terminated(&self, id: &str) -> Result<()>;
    fn terminate(&self, id: &str) -> Result<()>;
}

pub struct AwsCli {
    pub region: String,
    pub verbose: bool,
}

fn v(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

impl AwsCli {
    pub fn new(region: impl Into<String>, verbose: bool) -> Self {
        Self {
            region: region.into(),
            verbose,
        }
    }

    fn exec(&self, args: &[String]) -> Result<Output> {
        let mut full = vec!["--region".to_string(), self.region.clone()];
        full.extend(args.iter().cloned());
        crate::tools::log_command(self.verbose, "aws", &full);
        Command::new("aws")
            .arg("--region")
            .arg(&self.region)
            .args(args)
            .output()
            .context("failed to run 'aws' (is it on PATH?)")
    }

    fn json(&self, args: &[String]) -> Result<Value> {
        let mut with_out = args.to_vec();
        with_out.push("--output".into());
        with_out.push("json".into());
        let out = self.exec(&with_out)?;
        if !out.status.success() {
            bail!(
                "aws {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        if out.stdout.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&out.stdout)
            .with_context(|| format!("could not parse json from 'aws {}'", args.join(" ")))
    }

    fn check(&self, args: &[String]) -> Result<()> {
        let out = self.exec(args)?;
        if !out.status.success() {
            bail!(
                "aws {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    fn string_field(j: &Value, context: &str) -> Result<String> {
        j.as_str()
            .map(String::from)
            .with_context(|| format!("missing value: {context}"))
    }
}

/// Parse the JSON object for a single instance into an [`Instance`].
pub fn parse_instance(obj: &Value) -> Result<Instance> {
    let id = obj["InstanceId"]
        .as_str()
        .context("instance json has no InstanceId")?
        .to_string();
    let state = obj["State"]["Name"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let non_empty =
        |k: &str| -> Option<String> { obj[k].as_str().filter(|s| !s.is_empty()).map(String::from) };
    Ok(Instance {
        id,
        state,
        public_dns: non_empty("PublicDnsName"),
        public_ip: non_empty("PublicIpAddress"),
        instance_type: obj["InstanceType"].as_str().unwrap_or_default().to_string(),
    })
}

/// Build the argv for `ec2 run-instances`. Pure so it can be asserted in tests.
pub fn run_instance_args(spec: &RunSpec) -> Vec<String> {
    let tag_items: Vec<String> = spec
        .tags
        .iter()
        .map(|(k, val)| format!("{{Key={k},Value={val}}}"))
        .collect();
    let tag_spec = format!("ResourceType=instance,Tags=[{}]", tag_items.join(","));
    let bdm = format!(
        "DeviceName={},Ebs={{VolumeSize={},VolumeType={},DeleteOnTermination=true}}",
        spec.root_device, spec.disk_gb, spec.volume_type
    );
    v(&[
        "ec2",
        "run-instances",
        "--image-id",
        &spec.ami,
        "--instance-type",
        &spec.instance_type,
        "--key-name",
        &spec.key_name,
        "--security-group-ids",
        &spec.security_group,
        "--subnet-id",
        &spec.subnet,
        "--associate-public-ip-address",
        "--block-device-mappings",
        &bdm,
        "--tag-specifications",
        &tag_spec,
        "--query",
        "Instances[0].InstanceId",
    ])
}

/// Build the argv for `ec2 modify-instance-attribute`. `--instance-type`
/// expects an `AttributeValue` struct; the CLI shorthand is `Value=<type>`.
pub fn modify_instance_type_args(id: &str, instance_type: &str) -> Vec<String> {
    v(&[
        "ec2",
        "modify-instance-attribute",
        "--instance-id",
        id,
        "--instance-type",
        &format!("Value={instance_type}"),
    ])
}

/// Build the argv for `ec2 authorize-security-group-ingress`.
pub fn authorize_ingress_args(sg: &str, proto: &str, port: u16, cidr: &str) -> Vec<String> {
    let perm =
        format!("IpProtocol={proto},FromPort={port},ToPort={port},IpRanges=[{{CidrIp={cidr}}}]");
    let mut args = v(&[
        "ec2",
        "authorize-security-group-ingress",
        "--group-id",
        sg,
        "--ip-permissions",
    ]);
    args.push(perm);
    args
}

/// Pick the single instance matching a Name tag. Refuses to guess when several
/// match: a same-named box in another project/account would be dangerous to
/// reuse or terminate.
pub fn select_instance(instances: &[serde_json::Value]) -> Result<Option<Instance>> {
    match instances {
        [] => Ok(None),
        [one] => Ok(Some(parse_instance(one)?)),
        many => {
            let ids: Vec<&str> = many
                .iter()
                .filter_map(|i| i["InstanceId"].as_str())
                .collect();
            bail!(
                "{} instances match the Name tag: {}; refusing to guess (retag them)",
                many.len(),
                ids.join(", ")
            )
        }
    }
}

impl Ec2 for AwsCli {
    fn check_credentials(&self) -> Result<()> {
        self.check(&v(&["sts", "get-caller-identity"]))
            .context("AWS credentials are not usable (run 'aws configure')")
    }

    fn find_instance_by_name(&self, name: &str) -> Result<Option<Instance>> {
        let j = self.json(&v(&[
            "ec2",
            "describe-instances",
            "--filters",
            &format!("Name=tag:Name,Values={name}"),
            "Name=instance-state-name,Values=pending,running,stopping,stopped",
            "--query",
            "Reservations[].Instances[]",
        ]))?;
        select_instance(j.as_array().map(Vec::as_slice).unwrap_or(&[]))
    }

    fn get_instance(&self, id: &str) -> Result<Instance> {
        let j = self.json(&v(&[
            "ec2",
            "describe-instances",
            "--instance-ids",
            id,
            "--query",
            "Reservations[0].Instances[0]",
        ]))?;
        if j.is_null() {
            bail!("instance {id} not found");
        }
        parse_instance(&j)
    }

    fn list_managed(&self, managed_by: &str, project: Option<&str>) -> Result<Vec<Instance>> {
        let mut args = v(&[
            "ec2",
            "describe-instances",
            "--filters",
            &format!("Name=tag:ManagedBy,Values={managed_by}"),
            "Name=instance-state-name,Values=pending,running,stopping,stopped",
        ]);
        if let Some(p) = project {
            args.push(format!("Name=tag:Project,Values={p}"));
        }
        args.push("--query".into());
        args.push("Reservations[].Instances[]".into());
        let j = self.json(&args)?;
        let mut out = Vec::new();
        if let Some(arr) = j.as_array() {
            for item in arr {
                out.push(parse_instance(item)?);
            }
        }
        Ok(out)
    }

    fn key_pair_exists(&self, name: &str) -> Result<bool> {
        let out = self.exec(&v(&["ec2", "describe-key-pairs", "--key-names", name]))?;
        Ok(out.status.success())
    }

    fn import_key_pair(&self, name: &str, private_key_path: &Path) -> Result<()> {
        let material = format!("fileb://{}.pub", private_key_path.display());
        self.check(&v(&[
            "ec2",
            "import-key-pair",
            "--key-name",
            name,
            "--public-key-material",
            &material,
        ]))
    }

    fn delete_key_pair(&self, name: &str) -> Result<()> {
        self.check(&v(&["ec2", "delete-key-pair", "--key-name", name]))
    }

    fn default_vpc(&self) -> Result<Option<String>> {
        let j = self.json(&v(&[
            "ec2",
            "describe-vpcs",
            "--filters",
            "Name=is-default,Values=true",
            "--query",
            "Vpcs[0].VpcId",
        ]))?;
        Ok(j.as_str().map(String::from))
    }

    fn first_subnet(&self, vpc: &str) -> Result<Option<String>> {
        // Only a subnet that auto-assigns public IPv4 will be reachable.
        let j = self.json(&v(&[
            "ec2",
            "describe-subnets",
            "--filters",
            &format!("Name=vpc-id,Values={vpc}"),
            "Name=state,Values=available",
            "Name=map-public-ip-on-launch,Values=true",
            "--query",
            "Subnets[0].SubnetId",
        ]))?;
        Ok(j.as_str().map(String::from))
    }

    fn find_security_group(&self, name: &str, vpc: &str) -> Result<Option<String>> {
        let j = self.json(&v(&[
            "ec2",
            "describe-security-groups",
            "--filters",
            &format!("Name=group-name,Values={name}"),
            &format!("Name=vpc-id,Values={vpc}"),
            "--query",
            "SecurityGroups[0].GroupId",
        ]))?;
        Ok(j.as_str().map(String::from))
    }

    fn create_security_group(&self, name: &str, vpc: &str, description: &str) -> Result<String> {
        let j = self.json(&v(&[
            "ec2",
            "create-security-group",
            "--group-name",
            name,
            "--description",
            description,
            "--vpc-id",
            vpc,
            "--query",
            "GroupId",
        ]))?;
        Self::string_field(&j, "create-security-group GroupId")
    }

    fn delete_security_group(&self, name: &str) -> Result<()> {
        self.check(&v(&["ec2", "delete-security-group", "--group-name", name]))
    }

    fn authorize_ingress(&self, sg: &str, proto: &str, port: u16, cidr: &str) -> Result<()> {
        let args = authorize_ingress_args(sg, proto, port, cidr);
        let out = self.exec(&args)?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        // Re-runs are expected to hit duplicate rules; that is the only error
        // we tolerate. Permission/malformed-CIDR errors must surface.
        if stderr.contains("InvalidPermission.Duplicate") {
            return Ok(());
        }
        bail!("aws {} failed: {}", args.join(" "), stderr.trim())
    }

    fn describe_ingress(&self, sg: &str) -> Result<Vec<IngressRule>> {
        let j = self.json(&v(&[
            "ec2",
            "describe-security-groups",
            "--group-ids",
            sg,
            "--query",
            "SecurityGroups[0].IpPermissions",
        ]))?;
        Ok(parse_ingress(&j))
    }

    fn revoke_ingress(&self, sg: &str, rule: &IngressRule) -> Result<()> {
        self.check(&revoke_ingress_args(sg, rule))
    }

    fn resolve_ami(&self, ssm_param: &str) -> Result<String> {
        let j = self.json(&v(&[
            "ssm",
            "get-parameter",
            "--name",
            ssm_param,
            "--query",
            "Parameter.Value",
        ]))?;
        Self::string_field(&j, "ssm Parameter.Value")
    }

    fn ami_root_device(&self, ami: &str) -> Result<String> {
        let j = self.json(&v(&[
            "ec2",
            "describe-images",
            "--image-ids",
            ami,
            "--query",
            "Images[0].RootDeviceName",
        ]))?;
        Ok(j.as_str().unwrap_or("/dev/xvda").to_string())
    }

    fn run_instance(&self, spec: &RunSpec) -> Result<String> {
        let j = self.json(&run_instance_args(spec))?;
        Self::string_field(&j, "run-instances InstanceId")
    }

    fn stop_instance(&self, id: &str) -> Result<()> {
        self.check(&v(&["ec2", "stop-instances", "--instance-ids", id]))
    }

    fn start_instance(&self, id: &str) -> Result<()> {
        self.check(&v(&["ec2", "start-instances", "--instance-ids", id]))
    }

    fn modify_instance_type(&self, id: &str, instance_type: &str) -> Result<()> {
        self.check(&modify_instance_type_args(id, instance_type))
    }

    fn wait_running(&self, id: &str) -> Result<()> {
        self.check(&v(&[
            "ec2",
            "wait",
            "instance-running",
            "--instance-ids",
            id,
        ]))
    }
    fn wait_stopped(&self, id: &str) -> Result<()> {
        self.check(&v(&[
            "ec2",
            "wait",
            "instance-stopped",
            "--instance-ids",
            id,
        ]))
    }
    fn wait_status_ok(&self, id: &str) -> Result<()> {
        self.check(&v(&[
            "ec2",
            "wait",
            "instance-status-ok",
            "--instance-ids",
            id,
        ]))
    }
    fn wait_terminated(&self, id: &str) -> Result<()> {
        self.check(&v(&[
            "ec2",
            "wait",
            "instance-terminated",
            "--instance-ids",
            id,
        ]))
    }

    fn terminate(&self, id: &str) -> Result<()> {
        self.check(&v(&["ec2", "terminate-instances", "--instance-ids", id]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_instance() {
        let obj = json!({
            "InstanceId": "i-123",
            "State": { "Name": "running" },
            "PublicDnsName": "ec2-1-2-3-4.example.com",
            "PublicIpAddress": "1.2.3.4",
            "InstanceType": "t3.small",
        });
        let i = parse_instance(&obj).unwrap();
        assert_eq!(i.id, "i-123");
        assert_eq!(i.state, "running");
        assert_eq!(i.host(), Some("ec2-1-2-3-4.example.com"));
        assert_eq!(i.instance_type, "t3.small");
    }

    #[test]
    fn empty_public_fields_become_none_and_fall_back_to_ip() {
        let obj = json!({
            "InstanceId": "i-1",
            "State": { "Name": "stopped" },
            "PublicDnsName": "",
            "PublicIpAddress": "9.9.9.9",
        });
        let i = parse_instance(&obj).unwrap();
        assert_eq!(i.public_dns, None);
        assert_eq!(i.host(), Some("9.9.9.9"));
    }

    #[test]
    fn run_instance_args_include_launch_spec() {
        let spec = RunSpec {
            ami: "ami-1".into(),
            instance_type: "t3.small".into(),
            key_name: "k".into(),
            security_group: "sg-1".into(),
            subnet: "subnet-1".into(),
            root_device: "/dev/xvda".into(),
            disk_gb: 20,
            volume_type: "gp3".into(),
            tags: vec![("Name".into(), "box".into())],
        };
        let args = run_instance_args(&spec);
        assert!(args.contains(&"ami-1".to_string()));
        assert!(args.contains(&"t3.small".to_string()));
        assert!(args.contains(&"subnet-1".to_string()));
        assert!(args.contains(
            &"DeviceName=/dev/xvda,Ebs={VolumeSize=20,VolumeType=gp3,DeleteOnTermination=true}"
                .to_string()
        ));
        assert!(args.contains(&"ResourceType=instance,Tags=[{Key=Name,Value=box}]".to_string()));
    }

    #[test]
    fn modify_instance_type_args_build_attribute_value() {
        let args = modify_instance_type_args("i-123", "t3.micro");
        assert!(args.contains(&"ec2".to_string()));
        assert!(args.contains(&"modify-instance-attribute".to_string()));
        assert!(args.contains(&"i-123".to_string()));
        assert!(args.contains(&"Value=t3.micro".to_string()));
    }

    #[test]
    fn parses_managed_ingress_only() {
        let v = serde_json::json!([
            { "IpProtocol": "tcp", "FromPort": 80, "ToPort": 80, "IpRanges": [{ "CidrIp": "0.0.0.0/0" }] },
            { "IpProtocol": "udp", "FromPort": 51820, "ToPort": 51820, "IpRanges": [{ "CidrIp": "0.0.0.0/0" }] },
            { "IpProtocol": "tcp", "FromPort": 8000, "ToPort": 9000, "IpRanges": [{ "CidrIp": "0.0.0.0/0" }] },
            { "IpProtocol": "-1", "IpRanges": [] },
            { "IpProtocol": "tcp", "FromPort": 22, "ToPort": 22, "Ipv6Ranges": [{ "CidrIpv6": "::/0" }] }
        ]);
        assert_eq!(
            parse_ingress(&v),
            vec![
                IngressRule { proto: "tcp".into(), port: 80, cidr: "0.0.0.0/0".into() },
                IngressRule { proto: "udp".into(), port: 51820, cidr: "0.0.0.0/0".into() },
            ]
        );
    }

    #[test]
    fn reconcile_rules_adds_and_removes() {
        let cur = vec![
            IngressRule { proto: "tcp".into(), port: 8080, cidr: "0.0.0.0/0".into() },
            IngressRule { proto: "tcp".into(), port: 80, cidr: "0.0.0.0/0".into() },
        ];
        let des = vec![
            IngressRule { proto: "tcp".into(), port: 80, cidr: "0.0.0.0/0".into() },
            IngressRule { proto: "tcp".into(), port: 443, cidr: "0.0.0.0/0".into() },
        ];
        let (add, remove) = reconcile_rules(&cur, &des);
        assert_eq!(
            add,
            vec![IngressRule { proto: "tcp".into(), port: 443, cidr: "0.0.0.0/0".into() }]
        );
        assert_eq!(
            remove,
            vec![IngressRule { proto: "tcp".into(), port: 8080, cidr: "0.0.0.0/0".into() }]
        );
    }

    #[test]
    fn authorize_ingress_args_build_ip_permission() {
        let args = authorize_ingress_args("sg-1", "tcp", 22, "10.0.0.0/8");
        assert!(args.contains(&"sg-1".to_string()));
        assert!(args.contains(
            &"IpProtocol=tcp,FromPort=22,ToPort=22,IpRanges=[{CidrIp=10.0.0.0/8}]".to_string()
        ));
    }

    #[test]
    fn refuses_ambiguous_instances() {
        let none = serde_json::json!([]);
        assert!(select_instance(none.as_array().unwrap()).unwrap().is_none());

        let one = serde_json::json!([{ "InstanceId": "i-1", "State": { "Name": "running" } }]);
        assert_eq!(select_instance(one.as_array().unwrap()).unwrap().unwrap().id, "i-1");

        let two = serde_json::json!([{ "InstanceId": "i-1" }, { "InstanceId": "i-2" }]);
        assert!(select_instance(two.as_array().unwrap()).is_err());
    }

    #[test]
    fn missing_instance_id_is_an_error() {
        assert!(parse_instance(&json!({})).is_err());
    }
}
