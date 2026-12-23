use crate::error::{bail, Context, Result};
use serde_json::Value;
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
    pub ttl: Option<String>,
    pub destroy_after: Option<i64>,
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
pub trait Ec2 {
    fn check_credentials(&self) -> Result<()>;
    fn find_instance_by_name(&self, name: &str) -> Result<Option<String>>;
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
    fn resolve_ami(&self, ssm_param: &str) -> Result<String>;
    fn ami_root_device(&self, ami: &str) -> Result<String>;
    fn run_instance(&self, spec: &RunSpec) -> Result<String>;
    fn wait_running(&self, id: &str) -> Result<()>;
    fn wait_status_ok(&self, id: &str) -> Result<()>;
    fn wait_terminated(&self, id: &str) -> Result<()>;
    fn allocate_eip(&self) -> Result<String>;
    fn associate_eip(&self, instance: &str, allocation: &str) -> Result<()>;
    fn eips_for_instance(&self, instance: &str) -> Result<Vec<String>>;
    fn release_eip(&self, allocation: &str) -> Result<()>;
    fn terminate(&self, id: &str) -> Result<()>;
}

pub struct AwsCli {
    pub region: String,
}

fn v(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

impl AwsCli {
    pub fn new(region: impl Into<String>) -> Self {
        Self { region: region.into() }
    }

    fn exec(&self, args: &[String]) -> Result<Output> {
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
            bail!("aws {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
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
            bail!("aws {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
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
    let state = obj["State"]["Name"].as_str().unwrap_or_default().to_string();
    let non_empty = |k: &str| -> Option<String> {
        obj[k].as_str().filter(|s| !s.is_empty()).map(String::from)
    };
    let mut ttl = None;
    let mut destroy_after = None;
    if let Some(tags) = obj["Tags"].as_array() {
        for t in tags {
            match (t["Key"].as_str(), t["Value"].as_str()) {
                (Some("Ttl"), Some(v)) => ttl = Some(v.to_string()),
                (Some("DestroyAfter"), Some(v)) => destroy_after = v.parse::<i64>().ok(),
                _ => {}
            }
        }
    }
    Ok(Instance {
        id,
        state,
        public_dns: non_empty("PublicDnsName"),
        public_ip: non_empty("PublicIpAddress"),
        instance_type: obj["InstanceType"].as_str().unwrap_or_default().to_string(),
        ttl,
        destroy_after,
    })
}

impl Ec2 for AwsCli {
    fn check_credentials(&self) -> Result<()> {
        self.check(&v(&["sts", "get-caller-identity"]))
            .context("AWS credentials are not usable (run 'aws configure')")
    }

    fn find_instance_by_name(&self, name: &str) -> Result<Option<String>> {
        let j = self.json(&v(&[
            "ec2",
            "describe-instances",
            "--filters",
            &format!("Name=tag:Name,Values={name}"),
            "Name=instance-state-name,Values=pending,running,stopping,stopped",
            "--query",
            "Reservations[].Instances[].InstanceId",
        ]))?;
        Ok(j.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()).map(String::from))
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
        self.check(&v(&["ec2", "import-key-pair", "--key-name", name, "--public-key-material", &material]))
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
        let j = self.json(&v(&[
            "ec2",
            "describe-subnets",
            "--filters",
            &format!("Name=vpc-id,Values={vpc}"),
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
        // Duplicate rules are expected on re-runs; ignore their error.
        let perm = format!(
            "IpProtocol={proto},FromPort={port},ToPort={port},IpRanges=[{{CidrIp={cidr}}}]"
        );
        let mut args = v(&["ec2", "authorize-security-group-ingress", "--group-id", sg, "--ip-permissions"]);
        args.push(perm);
        let _ = self.check(&args);
        Ok(())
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
        let j = self.json(&v(&[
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
        ]))?;
        Self::string_field(&j, "run-instances InstanceId")
    }

    fn wait_running(&self, id: &str) -> Result<()> {
        self.check(&v(&["ec2", "wait", "instance-running", "--instance-ids", id]))
    }
    fn wait_status_ok(&self, id: &str) -> Result<()> {
        self.check(&v(&["ec2", "wait", "instance-status-ok", "--instance-ids", id]))
    }
    fn wait_terminated(&self, id: &str) -> Result<()> {
        self.check(&v(&["ec2", "wait", "instance-terminated", "--instance-ids", id]))
    }

    fn allocate_eip(&self) -> Result<String> {
        let j = self.json(&v(&["ec2", "allocate-address", "--domain", "vpc", "--query", "AllocationId"]))?;
        Self::string_field(&j, "allocate-address AllocationId")
    }

    fn associate_eip(&self, instance: &str, allocation: &str) -> Result<()> {
        self.check(&v(&["ec2", "associate-address", "--instance-id", instance, "--allocation-id", allocation]))
    }

    fn eips_for_instance(&self, instance: &str) -> Result<Vec<String>> {
        let j = self.json(&v(&[
            "ec2",
            "describe-addresses",
            "--filters",
            &format!("Name=instance-id,Values={instance}"),
            "--query",
            "Addresses[].AllocationId",
        ]))?;
        Ok(j.as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default())
    }

    fn release_eip(&self, allocation: &str) -> Result<()> {
        self.check(&v(&["ec2", "release-address", "--allocation-id", allocation]))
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
    fn parses_instance_with_tags() {
        let obj = json!({
            "InstanceId": "i-123",
            "State": { "Name": "running" },
            "PublicDnsName": "ec2-1-2-3-4.example.com",
            "PublicIpAddress": "1.2.3.4",
            "InstanceType": "t3.small",
            "Tags": [
                { "Key": "Name", "Value": "box" },
                { "Key": "Ttl", "Value": "8h" },
                { "Key": "DestroyAfter", "Value": "29800" }
            ]
        });
        let i = parse_instance(&obj).unwrap();
        assert_eq!(i.id, "i-123");
        assert_eq!(i.state, "running");
        assert_eq!(i.host(), Some("ec2-1-2-3-4.example.com"));
        assert_eq!(i.ttl.as_deref(), Some("8h"));
        assert_eq!(i.destroy_after, Some(29800));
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
    fn missing_instance_id_is_an_error() {
        assert!(parse_instance(&json!({})).is_err());
    }
}
