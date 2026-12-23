use crate::error::{anyhow, Context, Result};
use std::io::Write;
use std::path::Path;

use crate::aws::{Ec2, RunSpec};
use crate::config::{build_tags, Settings, MANAGED_BY};
use crate::tools::{Runner, Tools};

/// Find the address to operate on: an explicit override, or the public DNS/IP
/// of the instance tagged with this project's name.
pub fn resolve_host(ec2: &dyn Ec2, s: &Settings) -> Result<String> {
    if let Some(addr) = &s.address {
        return Ok(addr.clone());
    }
    let id = ec2
        .find_instance_by_name(&s.name)?
        .ok_or_else(|| anyhow!("no instance named '{}'; run 'ec2 up' first", s.name))?;
    let inst = ec2.get_instance(&id)?;
    inst.host()
        .map(String::from)
        .ok_or_else(|| anyhow!("instance {id} has no public address"))
}

/// Create the instance if needed. Returns the instance id. Idempotent unless
/// `recreate` is set.
pub fn provision(
    ec2: &dyn Ec2,
    tools: &dyn Tools,
    s: &Settings,
    recreate: bool,
    now: i64,
    log: &mut dyn Write,
) -> Result<String> {
    if let Some(id) = ec2.find_instance_by_name(&s.name)? {
        if !recreate {
            let inst = ec2.get_instance(&id)?;
            writeln!(log, ">> Instance '{}' already exists; reusing it.", s.name)?;
            if let Some(h) = inst.host() {
                writeln!(log, "   id:   {id}\n   host: {h}")?;
            }
            return Ok(id);
        }
        writeln!(log, ">> Terminating existing instance {id} (--recreate)...")?;
        ec2.terminate(&id)?;
        ec2.wait_terminated(&id)?;
    }

    // SSH key pair.
    let key_path = s.ssh_key.clone().unwrap_or_else(|| s.key_path.clone());
    if ec2.key_pair_exists(&s.key_name)? {
        writeln!(log, ">> SSH key pair '{}' already exists.", s.key_name)?;
    } else {
        if !tools.key_exists(&key_path) {
            writeln!(log, ">> Generating SSH key {} ...", key_path.display())?;
            tools.generate_ssh_key(&key_path, &s.key_name)?;
        }
        writeln!(log, ">> Importing public key '{}' ...", s.key_name)?;
        ec2.import_key_pair(&s.key_name, &key_path)?;
    }

    // Network.
    let vpc = match &s.vpc_id {
        Some(v) => v.clone(),
        None => ec2.default_vpc()?.context("no default VPC; set vpcId in .ec2.nix")?,
    };
    let subnet = match &s.subnet_id {
        Some(v) => v.clone(),
        None => ec2.first_subnet(&vpc)?.context("no subnet found; set subnetId in .ec2.nix")?,
    };

    let sg = match ec2.find_security_group(&s.sg_name, &vpc)? {
        Some(g) => g,
        None => {
            writeln!(log, ">> Creating security group '{}' ...", s.sg_name)?;
            ec2.create_security_group(&s.sg_name, &vpc, &format!("NixOS {}", s.name))?
        }
    };
    for p in &s.tcp_ports {
        ec2.authorize_ingress(&sg, "tcp", *p, &s.allow_cidr)?;
    }
    for p in &s.udp_ports {
        ec2.authorize_ingress(&sg, "udp", *p, &s.allow_cidr)?;
    }
    writeln!(log, ">> Security group: {sg} (tcp: {:?} udp: {:?})", s.tcp_ports, s.udp_ports)?;

    // AMI + launch.
    let ami = match &s.ami_id {
        Some(a) => a.clone(),
        None => ec2.resolve_ami(&s.ami_ssm_param)?,
    };
    let root_device = ec2.ami_root_device(&ami)?;
    let tags = build_tags(&s.name, &s.project, s.ttl.as_deref(), now, &s.extra_tags)?;

    writeln!(log, ">> Launching {} ({}) ...", s.instance_type, s.arch)?;
    let spec = RunSpec {
        ami,
        instance_type: s.instance_type.clone(),
        key_name: s.key_name.clone(),
        security_group: sg,
        subnet,
        root_device,
        disk_gb: s.disk_gb,
        volume_type: s.volume_type.clone(),
        tags,
    };
    let id = ec2.run_instance(&spec)?;
    writeln!(log, ">> Waiting for {id} to be running + pass status checks ...")?;
    ec2.wait_running(&id)?;
    ec2.wait_status_ok(&id)?;

    if s.enable_eip {
        writeln!(log, ">> Allocating and associating an Elastic IP ...")?;
        let alloc = ec2.allocate_eip()?;
        ec2.associate_eip(&id, &alloc)?;
    }

    let inst = ec2.get_instance(&id)?;
    if let Some(h) = inst.host() {
        writeln!(log, ">> Instance ready: {id} ({h})")?;
    }
    Ok(id)
}

/// Terminate the instance. `all` also releases its EIP and deletes the
/// security group and key pair.
pub fn destroy(ec2: &dyn Ec2, s: &Settings, all: bool, log: &mut dyn Write) -> Result<()> {
    let id = match ec2.find_instance_by_name(&s.name)? {
        Some(id) => id,
        None => {
            writeln!(log, ">> No instance named '{}' to destroy.", s.name)?;
            return Ok(());
        }
    };
    let eips = if all { ec2.eips_for_instance(&id).unwrap_or_default() } else { Vec::new() };

    writeln!(log, ">> Terminating {id} ...")?;
    ec2.terminate(&id)?;
    ec2.wait_terminated(&id)?;

    if all {
        for alloc in eips {
            writeln!(log, ">> Releasing EIP {alloc} ...")?;
            let _ = ec2.release_eip(&alloc);
        }
        writeln!(log, ">> Deleting security group '{}' ...", s.sg_name)?;
        let _ = ec2.delete_security_group(&s.sg_name);
        writeln!(log, ">> Deleting key pair '{}' ...", s.key_name)?;
        let _ = ec2.delete_key_pair(&s.key_name);
    }
    writeln!(log, ">> Done.")?;
    Ok(())
}

/// Terminate managed instances whose `DestroyAfter` tag has passed. Returns
/// how many were terminated.
pub fn gc(
    ec2: &dyn Ec2,
    project: Option<&str>,
    now: i64,
    log: &mut dyn Write,
) -> Result<usize> {
    let instances = ec2.list_managed(MANAGED_BY, project)?;
    let mut terminated = 0;
    for inst in instances {
        if let Some(after) = inst.destroy_after {
            if after < now {
                writeln!(log, ">> TTL expired: terminating {} ...", inst.id)?;
                ec2.terminate(&inst.id)?;
                terminated += 1;
            }
        }
    }
    if terminated == 0 {
        writeln!(log, ">> Nothing expired.")?;
    }
    Ok(terminated)
}

pub fn key_args(s: &Settings) -> Vec<String> {
    match &s.ssh_key {
        Some(p) => vec!["-i".to_string(), p.display().to_string()],
        None => Vec::new(),
    }
}

/// Arguments for `nix` (running nixos-anywhere).
pub fn install_args(s: &Settings, host: &str) -> Vec<String> {
    let mut a = vec![
        "run".to_string(),
        format!("github:nix-community/nixos-anywhere/{}", s.nixos_anywhere_rev),
        "--".to_string(),
    ];
    a.extend(key_args(s));
    a.push("--flake".to_string());
    a.push(format!(".#{}", s.host));
    a.push("--build-on".to_string());
    a.push("remote".to_string());
    if let Some(hw) = &s.hardware_config {
        a.push("--generate-hardware-config".to_string());
        a.push("nixos-generate-config".to_string());
        a.push(hw.clone());
    }
    a.push("--target-host".to_string());
    a.push(format!("{}@{}", s.target_user, host));
    a
}

pub fn rsync_args(s: &Settings, host: &str, cwd: &Path) -> Vec<String> {
    let key = key_args(s);
    let ssh_cmd = if key.is_empty() { "ssh".to_string() } else { format!("ssh {}", key.join(" ")) };
    let mut a = vec!["-rltpz".to_string(), "--delete".to_string(), "-e".to_string(), ssh_cmd];
    for ex in [".git", "result", "result-*", "clients"] {
        a.push("--exclude".to_string());
        a.push(ex.to_string());
    }
    a.push(format!("{}/", cwd.display()));
    a.push(format!("root@{host}:{}/", s.remote_dir));
    a
}

pub fn rebuild_args(s: &Settings, host: &str) -> Vec<String> {
    let mut a = key_args(s);
    a.push(format!("root@{host}"));
    a.push(format!("nixos-rebuild switch --flake '{}#{}'", s.remote_dir, s.host));
    a
}

pub fn install(runner: &dyn Runner, s: &Settings, host: &str) -> Result<()> {
    runner.run("nix", &install_args(s, host))
}

pub fn deploy(runner: &dyn Runner, s: &Settings, host: &str, cwd: &Path) -> Result<()> {
    runner.run("rsync", &rsync_args(s, host, cwd))?;
    runner.run("ssh", &rebuild_args(s, host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aws::Instance;
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    #[derive(Default)]
    struct MockEc2 {
        find: Option<String>,
        instance: Instance,
        key_exists_aws: bool,
        default_vpc: Option<String>,
        subnet: Option<String>,
        sg: Option<String>,
        ami: String,
        root_device: String,
        run_id: String,
        managed: Vec<Instance>,
        eips: Vec<String>,
        imported: RefCell<Vec<String>>,
        authorized: RefCell<Vec<(String, u16)>>,
        run_spec: RefCell<Option<RunSpec>>,
        terminated: RefCell<Vec<String>>,
        released: RefCell<Vec<String>>,
        deleted_sg: RefCell<Vec<String>>,
        deleted_key: RefCell<Vec<String>>,
    }

    impl Ec2 for MockEc2 {
        fn check_credentials(&self) -> Result<()> {
            Ok(())
        }
        fn find_instance_by_name(&self, _name: &str) -> Result<Option<String>> {
            Ok(self.find.clone())
        }
        fn get_instance(&self, _id: &str) -> Result<Instance> {
            Ok(self.instance.clone())
        }
        fn list_managed(&self, _managed_by: &str, _project: Option<&str>) -> Result<Vec<Instance>> {
            Ok(self.managed.clone())
        }
        fn key_pair_exists(&self, _name: &str) -> Result<bool> {
            Ok(self.key_exists_aws)
        }
        fn import_key_pair(&self, name: &str, _path: &Path) -> Result<()> {
            self.imported.borrow_mut().push(name.to_string());
            Ok(())
        }
        fn delete_key_pair(&self, name: &str) -> Result<()> {
            self.deleted_key.borrow_mut().push(name.to_string());
            Ok(())
        }
        fn default_vpc(&self) -> Result<Option<String>> {
            Ok(self.default_vpc.clone())
        }
        fn first_subnet(&self, _vpc: &str) -> Result<Option<String>> {
            Ok(self.subnet.clone())
        }
        fn find_security_group(&self, _name: &str, _vpc: &str) -> Result<Option<String>> {
            Ok(self.sg.clone())
        }
        fn create_security_group(&self, _name: &str, _vpc: &str, _desc: &str) -> Result<String> {
            Ok("sg-new".to_string())
        }
        fn delete_security_group(&self, name: &str) -> Result<()> {
            self.deleted_sg.borrow_mut().push(name.to_string());
            Ok(())
        }
        fn authorize_ingress(&self, _sg: &str, proto: &str, port: u16, _cidr: &str) -> Result<()> {
            self.authorized.borrow_mut().push((proto.to_string(), port));
            Ok(())
        }
        fn resolve_ami(&self, _ssm: &str) -> Result<String> {
            Ok(self.ami.clone())
        }
        fn ami_root_device(&self, _ami: &str) -> Result<String> {
            Ok(self.root_device.clone())
        }
        fn run_instance(&self, spec: &RunSpec) -> Result<String> {
            *self.run_spec.borrow_mut() = Some(spec.clone());
            Ok(self.run_id.clone())
        }
        fn wait_running(&self, _id: &str) -> Result<()> {
            Ok(())
        }
        fn wait_status_ok(&self, _id: &str) -> Result<()> {
            Ok(())
        }
        fn wait_terminated(&self, _id: &str) -> Result<()> {
            Ok(())
        }
        fn allocate_eip(&self) -> Result<String> {
            Ok("eip-alloc".to_string())
        }
        fn associate_eip(&self, _i: &str, _a: &str) -> Result<()> {
            Ok(())
        }
        fn eips_for_instance(&self, _i: &str) -> Result<Vec<String>> {
            Ok(self.eips.clone())
        }
        fn release_eip(&self, alloc: &str) -> Result<()> {
            self.released.borrow_mut().push(alloc.to_string());
            Ok(())
        }
        fn terminate(&self, id: &str) -> Result<()> {
            self.terminated.borrow_mut().push(id.to_string());
            Ok(())
        }
    }

    #[derive(Default)]
    struct MockTools {
        exists: bool,
        generated: RefCell<Vec<PathBuf>>,
    }

    impl Tools for MockTools {
        fn key_exists(&self, _path: &Path) -> bool {
            self.exists
        }
        fn generate_ssh_key(&self, path: &Path, _comment: &str) -> Result<()> {
            self.generated.borrow_mut().push(path.to_path_buf());
            Ok(())
        }
        fn home_dir(&self) -> PathBuf {
            PathBuf::from("/home/tester")
        }
    }

    #[derive(Default)]
    struct RecRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl Runner for RecRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<()> {
            self.calls.borrow_mut().push((program.to_string(), args.to_vec()));
            Ok(())
        }
    }

    fn settings() -> Settings {
        Settings {
            name: "nixos-web".into(),
            project: "proj".into(),
            host: "web".into(),
            arch: "x86_64".into(),
            tcp_ports: vec![22, 80, 443],
            udp_ports: vec![51820],
            ssh_key: Some(PathBuf::from("/keys/k")),
            key_path: PathBuf::from("/keys/k"),
            key_name: "nixos-web".into(),
            disk_gb: 30,
            sg_name: "nixos-web-sg".into(),
            target_user: "ec2-user".into(),
            remote_dir: "/root/proj".into(),
            nixos_anywhere_rev: crate::config::DEFAULT_ANYWHERE_REV.to_string(),
            ..Default::default()
        }
    }

    fn provisionable_mock() -> MockEc2 {
        MockEc2 {
            default_vpc: Some("vpc-1".into()),
            subnet: Some("subnet-1".into()),
            ami: "ami-1".into(),
            root_device: "/dev/xvda".into(),
            run_id: "i-9".into(),
            instance: Instance {
                id: "i-9".into(),
                public_dns: Some("ec2-1.example.com".into()),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn provision_creates_instance_with_expected_tags_and_ports() {
        let m = provisionable_mock();
        let tools = MockTools { exists: true, ..Default::default() };
        let s = settings();
        let mut log = Vec::new();
        let id = provision(&m, &tools, &s, false, 1000, &mut log).unwrap();
        assert_eq!(id, "i-9");

        let spec = m.run_spec.borrow();
        let spec = spec.as_ref().expect("run_instance should have been called");
        assert_eq!(spec.disk_gb, 30);
        assert_eq!(spec.security_group, "sg-new");
        assert!(spec.tags.contains(&("Name".into(), "nixos-web".into())));
        assert!(spec.tags.contains(&("Project".into(), "proj".into())));
        assert!(spec.tags.contains(&("ManagedBy".into(), MANAGED_BY.into())));

        let auth = m.authorized.borrow();
        assert!(auth.contains(&("tcp".into(), 22)));
        assert!(auth.contains(&("tcp".into(), 80)));
        assert!(auth.contains(&("udp".into(), 51820)));
    }

    #[test]
    fn provision_reuses_existing_instance() {
        let m = MockEc2 { find: Some("i-1".into()), ..Default::default() };
        let tools = MockTools::default();
        let mut log = Vec::new();
        let id = provision(&m, &tools, &settings(), false, 1000, &mut log).unwrap();
        assert_eq!(id, "i-1");
        assert!(m.run_spec.borrow().is_none(), "must not launch a second instance");
        assert!(m.terminated.borrow().is_empty());
    }

    #[test]
    fn provision_recreate_terminates_first() {
        let m = MockEc2 {
            find: Some("i-1".into()),
            run_id: "i-2".into(),
            default_vpc: Some("vpc-1".into()),
            subnet: Some("subnet-1".into()),
            ami: "ami-1".into(),
            ..Default::default()
        };
        let tools = MockTools { exists: true, ..Default::default() };
        let mut log = Vec::new();
        let id = provision(&m, &tools, &settings(), true, 1000, &mut log).unwrap();
        assert_eq!(id, "i-2");
        assert_eq!(&*m.terminated.borrow(), &["i-1".to_string()]);
        assert!(m.run_spec.borrow().is_some());
    }

    #[test]
    fn provision_generates_and_imports_key_when_missing() {
        let mut m = provisionable_mock();
        m.key_exists_aws = false;
        let tools = MockTools { exists: false, ..Default::default() };
        let mut log = Vec::new();
        provision(&m, &tools, &settings(), false, 1000, &mut log).unwrap();
        assert_eq!(tools.generated.borrow().len(), 1);
        assert_eq!(&*m.imported.borrow(), &["nixos-web".to_string()]);
    }

    #[test]
    fn provision_sets_ttl_tags() {
        let m = provisionable_mock();
        let tools = MockTools { exists: true, ..Default::default() };
        let s = Settings { ttl: Some("8h".into()), ..settings() };
        let mut log = Vec::new();
        provision(&m, &tools, &s, false, 1000, &mut log).unwrap();
        let spec = m.run_spec.borrow();
        let spec = spec.as_ref().unwrap();
        assert!(spec.tags.contains(&("DestroyAfter".into(), "29800".into())));
    }

    #[test]
    fn destroy_all_releases_and_deletes() {
        let m = MockEc2 {
            find: Some("i-1".into()),
            eips: vec!["eip-1".into()],
            ..Default::default()
        };
        let mut log = Vec::new();
        destroy(&m, &settings(), true, &mut log).unwrap();
        assert_eq!(&*m.terminated.borrow(), &["i-1".to_string()]);
        assert_eq!(&*m.released.borrow(), &["eip-1".to_string()]);
        assert_eq!(&*m.deleted_sg.borrow(), &["nixos-web-sg".to_string()]);
        assert_eq!(&*m.deleted_key.borrow(), &["nixos-web".to_string()]);
    }

    #[test]
    fn destroy_without_all_leaves_resources() {
        let m = MockEc2 { find: Some("i-1".into()), eips: vec!["eip-1".into()], ..Default::default() };
        let mut log = Vec::new();
        destroy(&m, &settings(), false, &mut log).unwrap();
        assert!(m.released.borrow().is_empty());
        assert!(m.deleted_sg.borrow().is_empty());
        assert!(m.deleted_key.borrow().is_empty());
    }

    #[test]
    fn gc_terminates_only_expired() {
        let m = MockEc2 {
            managed: vec![
                Instance { id: "old".into(), destroy_after: Some(1), ..Default::default() },
                Instance { id: "new".into(), destroy_after: Some(9999), ..Default::default() },
                Instance { id: "none".into(), destroy_after: None, ..Default::default() },
            ],
            ..Default::default()
        };
        let mut log = Vec::new();
        let n = gc(&m, Some("proj"), 1000, &mut log).unwrap();
        assert_eq!(n, 1);
        assert_eq!(&*m.terminated.borrow(), &["old".to_string()]);
    }

    #[test]
    fn install_args_include_flake_and_target() {
        let args = install_args(&settings(), "1.2.3.4");
        assert!(args.contains(&"github:nix-community/nixos-anywhere/8a02f36fb0e1451749e83d867dd3ab41ce8ef230".to_string()));
        assert!(args.contains(&".#web".to_string()));
        assert!(args.contains(&"ec2-user@1.2.3.4".to_string()));
        assert!(args.windows(2).any(|w| w == ["-i", "/keys/k"]));
    }

    #[test]
    fn deploy_runs_rsync_then_ssh() {
        let r = RecRunner::default();
        deploy(&r, &settings(), "host", Path::new("/work")).unwrap();
        let calls = r.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "rsync");
        assert_eq!(calls[1].0, "ssh");
        assert!(calls[0].1.contains(&"/work/".to_string()));
        assert!(calls[0].1.contains(&"root@host:/root/proj/".to_string()));
        assert!(calls[1].1.contains(&"root@host".to_string()));
        assert!(calls[1].1.iter().any(|a| a.contains("nixos-rebuild switch --flake '/root/proj#web'")));
    }

    #[test]
    fn resolve_host_prefers_explicit_address() {
        let m = MockEc2::default();
        let s = Settings { address: Some("my.host".into()), ..settings() };
        assert_eq!(resolve_host(&m, &s).unwrap(), "my.host");
    }
}
