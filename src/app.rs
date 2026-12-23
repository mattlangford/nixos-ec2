use crate::error::{anyhow, bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::aws::{reconcile_rules, Ec2, IngressRule, Instance, RunSpec};
use crate::config::{build_tags, Settings, HARDWARE_CONFIG, NIXOS_ANYWHERE_REV, VOLUME_TYPE};
use crate::tools::{Runner, Tools};

/// Find the address to operate on: an explicit override, or the public DNS/IP
/// of the instance tagged with this project's name.
pub fn resolve_host(ec2: &dyn Ec2, s: &Settings) -> Result<String> {
    if let Some(addr) = &s.address {
        return Ok(addr.clone());
    }
    let inst = ec2
        .find_instance_by_name(&s.name)?
        .ok_or_else(|| anyhow!("no instance named '{}'; run 'ec2 up' first", s.name))?;
    inst.host()
        .map(String::from)
        .ok_or_else(|| anyhow!("instance {} has no public address", inst.id))
}

/// Create the instance if needed. Returns the instance id. Idempotent unless
/// `recreate` is set.
pub fn provision(
    ec2: &dyn Ec2,
    tools: &dyn Tools,
    s: &Settings,
    recreate: bool,
    log: &mut dyn Write,
) -> Result<String> {
    if let Some(inst) = ec2.find_instance_by_name(&s.name)? {
        if !recreate {
            writeln!(log, ">> Instance '{}' already exists; reusing it.", s.name)?;
            if let Some(h) = inst.host() {
                writeln!(log, "   id:   {}\n   host: {h}", inst.id)?;
            }
            return Ok(inst.id);
        }
        writeln!(
            log,
            ">> Terminating existing instance {} (--recreate)...",
            inst.id
        )?;
        ec2.terminate(&inst.id)?;
        ec2.wait_terminated(&inst.id)?;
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

    // Network (always the default VPC).
    let vpc = ec2
        .default_vpc()?
        .context("no default VPC in this region")?;
    let subnet = ec2
        .first_subnet(&vpc)?
        .context("no public subnet in the default VPC (enable auto-assign public IPv4)")?;

    let sg_name = s.sg_name();
    let sg = match ec2.find_security_group(&sg_name, &vpc)? {
        Some(g) => g,
        None => {
            writeln!(log, ">> Creating security group '{sg_name}' ...")?;
            ec2.create_security_group(&sg_name, &vpc, &format!("NixOS {}", s.name))?
        }
    };
    for p in &s.tcp_ports {
        ec2.authorize_ingress(&sg, "tcp", *p, &s.allow_cidr)?;
    }
    for p in &s.udp_ports {
        ec2.authorize_ingress(&sg, "udp", *p, &s.allow_cidr)?;
    }
    writeln!(
        log,
        ">> Security group: {sg} (tcp: {:?} udp: {:?})",
        s.tcp_ports, s.udp_ports
    )?;

    // AMI + launch.
    let ami = ec2.resolve_ami(&s.ami_ssm_param())?;
    let root_device = ec2.ami_root_device(&ami)?;
    let tags = build_tags(&s.name, &s.project);

    if s.provisioning_instance_type == s.instance_type {
        writeln!(
            log,
            ">> Launching {} ({}) ...",
            s.provisioning_instance_type, s.arch
        )?;
    } else {
        writeln!(
            log,
            ">> Launching {} ({}) for the install; will resize to {} when done ...",
            s.provisioning_instance_type, s.arch, s.instance_type
        )?;
    }
    let spec = RunSpec {
        ami,
        instance_type: s.provisioning_instance_type.clone(),
        key_name: s.key_name.clone(),
        security_group: sg,
        subnet,
        root_device,
        disk_gb: s.disk_gb,
        volume_type: VOLUME_TYPE.to_string(),
        tags,
    };
    let id = ec2.run_instance(&spec)?;
    writeln!(
        log,
        ">> Waiting for {id} to be running + pass status checks ..."
    )?;
    ec2.wait_running(&id)?;
    ec2.wait_status_ok(&id)?;

    let inst = ec2.get_instance(&id)?;
    if let Some(h) = inst.host() {
        writeln!(log, ">> Instance ready: {id} ({h})")?;
    }
    Ok(id)
}

/// Make sure `id` is running at `want`, resizing if needed.
///
/// Resizing (stop → modify type → start) only happens when the type actually
/// differs; an instance left stopped by a previous run is started. No-op when
/// already running at the right type.
pub fn ensure_instance_type(
    ec2: &dyn Ec2,
    id: &str,
    want: &str,
    log: &mut dyn Write,
) -> Result<()> {
    let inst = ec2.get_instance(id)?;
    let needs_resize = inst.instance_type != want;

    if !needs_resize && inst.state == "running" {
        return Ok(());
    }

    if needs_resize {
        // A type change requires the instance to be stopped first.
        writeln!(
            log,
            ">> Resizing {id} {} -> {want} (stop/modify/start) ...",
            inst.instance_type
        )?;
        match inst.state.as_str() {
            "stopped" => {}
            "stopping" => ec2.wait_stopped(id)?,
            "pending" => {
                // A start is still in flight; let it settle before stopping.
                ec2.wait_running(id)?;
                ec2.stop_instance(id)?;
                ec2.wait_stopped(id)?;
            }
            _ => {
                // running
                ec2.stop_instance(id)?;
                ec2.wait_stopped(id)?;
            }
        }
        ec2.modify_instance_type(id, want)?;
        ec2.start_instance(id)?;
    } else {
        // Type already correct; just make sure it is running.
        match inst.state.as_str() {
            "pending" => {} // already coming up
            "stopping" => {
                ec2.wait_stopped(id)?;
                writeln!(log, ">> Starting {id} ...")?;
                ec2.start_instance(id)?;
            }
            _ => {
                // stopped (running returned early above)
                writeln!(log, ">> Starting {id} ...")?;
                ec2.start_instance(id)?;
            }
        }
    }

    ec2.wait_running(id)?;
    ec2.wait_status_ok(id)?;
    Ok(())
}

/// Bring the managed instance in line with the flake's `instanceType`
/// (stop → modify → start) without reinstalling. No-op when no instance is
/// found or the type already matches. Used by `deploy`, so an `instanceType`
/// change takes effect without a full re-provision.
pub fn reconcile_instance_type(ec2: &dyn Ec2, s: &Settings, log: &mut dyn Write) -> Result<()> {
    if let Some(inst) = ec2.find_instance_by_name(&s.name)? {
        ensure_instance_type(ec2, &inst.id, &s.instance_type, log)?;
    }
    Ok(())
}

/// Reconcile the managed security group's ingress with the flake's firewall:
/// open the ports it declares, and close single-port tcp/udp rules the tool
/// opened before that are no longer wanted (so tightening `allowCidr` or
/// removing a port actually takes effect). Only touches the tool-named group;
/// no-op if the VPC or group is missing.
pub fn reconcile_security_group(ec2: &dyn Ec2, s: &Settings, log: &mut dyn Write) -> Result<()> {
    let Some(vpc) = ec2.default_vpc()? else {
        return Ok(());
    };
    let sg = match ec2.find_security_group(&s.sg_name(), &vpc)? {
        Some(sg) => sg,
        None => {
            writeln!(log, ">> No security group '{}' to reconcile.", s.sg_name())?;
            return Ok(());
        }
    };

    let current = ec2.describe_ingress(&sg)?;
    let mut desired = Vec::new();
    for port in &s.tcp_ports {
        desired.push(IngressRule {
            proto: "tcp".into(),
            port: *port,
            cidr: s.allow_cidr.clone(),
        });
    }
    for port in &s.udp_ports {
        desired.push(IngressRule {
            proto: "udp".into(),
            port: *port,
            cidr: s.allow_cidr.clone(),
        });
    }

    let (add, remove) = reconcile_rules(&current, &desired);
    for rule in &add {
        writeln!(log, ">> SG open {} {}/{}", rule.proto, rule.port, rule.cidr)?;
        ec2.authorize_ingress(&sg, &rule.proto, rule.port, &rule.cidr)?;
    }
    for rule in &remove {
        writeln!(log, ">> SG close {} {}/{}", rule.proto, rule.port, rule.cidr)?;
        ec2.revoke_ingress(&sg, rule)?;
    }
    Ok(())
}

/// Terminate the instance. `all` also deletes the security group and key pair.
pub fn destroy(
    ec2: &dyn Ec2,
    inst: Option<&Instance>,
    s: &Settings,
    all: bool,
    log: &mut dyn Write,
) -> Result<()> {
    let Some(inst) = inst else {
        writeln!(log, ">> No instance named '{}' to destroy.", s.name)?;
        return Ok(());
    };
    let id = &inst.id;

    writeln!(log, ">> Terminating {id} ...")?;
    ec2.terminate(id)?;
    ec2.wait_terminated(id)?;

    if all {
        let sg_name = s.sg_name();
        writeln!(log, ">> Deleting security group '{sg_name}' ...")?;
        if let Err(e) = ec2.delete_security_group(&sg_name) {
            writeln!(log, "!! could not delete security group '{sg_name}': {e}")?;
        }
        writeln!(log, ">> Deleting key pair '{}' ...", s.key_name)?;
        if let Err(e) = ec2.delete_key_pair(&s.key_name) {
            writeln!(log, "!! could not delete key pair '{}': {e}", s.key_name)?;
        }
    }
    writeln!(log, ">> Done.")?;
    Ok(())
}

/// Local `path:` flake inputs that a remote `nixos-rebuild` cannot resolve.
/// Returns `(input name, absolute path)` from `flake.lock`.
pub fn local_flake_inputs(cwd: &Path) -> Result<Vec<(String, PathBuf)>> {
    let lock = cwd.join("flake.lock");
    if !lock.exists() {
        return Ok(Vec::new());
    }
    let data = std::fs::read(&lock).with_context(|| format!("reading {}", lock.display()))?;
    let json: serde_json::Value = serde_json::from_slice(&data).context("parsing flake.lock")?;
    let mut out = Vec::new();
    if let Some(nodes) = json["nodes"].as_object() {
        let root = json["root"].as_str().unwrap_or("root");
        if let Some(inputs) = nodes.get(root).and_then(|n| n["inputs"].as_object()) {
            for (name, node_ref) in inputs {
                let Some(key) = node_ref.as_str() else {
                    continue;
                };
                let locked = &nodes[key]["locked"];
                if locked["type"] == "path" {
                    if let Some(p) = locked["path"].as_str() {
                        if !name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                        {
                            bail!("flake input name '{name}' is unsafe for a remote path");
                        }
                        let path = if Path::new(p).is_absolute() {
                            PathBuf::from(p)
                        } else {
                            cwd.join(p)
                        };
                        out.push((name.clone(), path));
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Client `ssh` binary. Override with `EC2_SSH=/usr/bin/ssh` when the bundled
/// one cannot parse your `~/.ssh/config` (e.g. Apple's `UseKeychain`).
pub fn ssh_program() -> String {
    std::env::var("EC2_SSH").unwrap_or_else(|_| "ssh".to_string())
}

/// `-i <key>` when we have a usable key. `s.ssh_key` is set when one already
/// existed at resolve time; if `provision` just generated it in this run, fall
/// back to the default location so the install still gets `-i`.
/// Quote a string for POSIX `sh`, safe to embed in a remote command string.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn key_args(s: &Settings) -> Vec<String> {
    let key = s
        .ssh_key
        .as_ref()
        .or_else(|| s.key_path.exists().then_some(&s.key_path));
    match key {
        Some(p) => vec!["-i".to_string(), p.display().to_string()],
        None => Vec::new(),
    }
}

/// Arguments for `nix` (running nixos-anywhere).
pub fn install_args(s: &Settings, host: &str) -> Vec<String> {
    let mut a = vec![
        "run".to_string(),
        format!("github:nix-community/nixos-anywhere/{NIXOS_ANYWHERE_REV}"),
        "--".to_string(),
    ];
    a.extend(key_args(s));
    // OpenSSH 10 (bundled with nixos-anywhere) logs host-key acceptance,
    // post-quantum-KEX notices and pseudo-terminal hints at INFO level. Keep
    // the install output to errors; real failures are still reported.
    a.push("--ssh-option".to_string());
    a.push("LogLevel=ERROR".to_string());
    // During install Nix consults a local (unsigned) substitute store and, with
    // `require-sigs` on, spams "ignoring substitute ... from 'local'" and
    // re-fetches instead of using it. nixos-anywhere already copies with
    // `--no-check-sigs`, so this matches its trust model and avoids the extra
    // downloads (content hashes are still verified).
    a.push("--option".to_string());
    a.push("require-sigs".to_string());
    a.push("false".to_string());
    a.push("--flake".to_string());
    a.push(format!(".#{}", s.host));
    a.push("--build-on".to_string());
    a.push(s.build_on.clone());
    a.push("--generate-hardware-config".to_string());
    a.push("nixos-generate-config".to_string());
    a.push(HARDWARE_CONFIG.to_string());
    a.push("--target-host".to_string());
    a.push(format!("{}@{}", s.target_user, host));
    a
}

fn rsync_cmd(
    s: &Settings,
    host: &str,
    src: &Path,
    dest: &str,
    excludes: &[&str],
    mkpath: bool,
) -> Vec<String> {
    let key = key_args(s);
    let ssh = ssh_program();
    let ssh_cmd = if key.is_empty() {
        ssh
    } else {
        format!("{ssh} {}", key.join(" "))
    };
    let mut a = vec![
        "-rltpz".to_string(),
        "--delete".to_string(),
        "-e".to_string(),
        ssh_cmd,
    ];
    if mkpath {
        // The receiver only creates the final path component otherwise.
        a.push("--mkpath".to_string());
    }
    for ex in excludes {
        a.push("--exclude".to_string());
        a.push((*ex).to_string());
    }
    a.push(format!("{}/", src.display()));
    a.push(format!("root@{host}:{dest}/"));
    a
}

pub fn rsync_args(s: &Settings, host: &str, cwd: &Path) -> Vec<String> {
    // `.ec2-inputs` is managed by the per-input syncs; keeping it out of the
    // tree's `--delete` means it isn't wiped before they run.
    rsync_cmd(
        s,
        host,
        cwd,
        &s.remote_dir(),
        &[".git", "result", "result-*", "clients", ".ec2-inputs"],
        false,
    )
}

pub fn rsync_input_args(s: &Settings, host: &str, src: &Path, dest: &str) -> Vec<String> {
    rsync_cmd(
        s,
        host,
        src,
        dest,
        &[".git", "target", "result", "result-*"],
        true,
    )
}

/// Remote `nixos-rebuild`, with `--override-input` for any synced local inputs.
pub fn rebuild_args(s: &Settings, host: &str, overrides: &[(String, String)]) -> Vec<String> {
    let mut a = key_args(s);
    a.push(format!("root@{host}"));
    let flake = format!("{}#{}", s.remote_dir(), s.host);
    let mut cmd = format!("nixos-rebuild switch --flake {}", sh_quote(&flake));
    for (name, path) in overrides {
        cmd.push_str(&format!(
            " --override-input {} {}",
            sh_quote(name),
            sh_quote(&format!("path:{path}"))
        ));
    }
    a.push(cmd);
    a
}

pub fn install(runner: &dyn Runner, s: &Settings, host: &str) -> Result<()> {
    // `run_install` drops wget's progress meter and mutes the kexec phase.
    runner.run_install("nix", &install_args(s, host))
}

/// Best-effort: stop the pre-install `wget` on the target from drawing its
/// progress meter.
///
/// nixos-anywhere downloads the kexec tarball there with `wget <url> -O- |
/// tar -xv`; the meter and tar's file list share one stream and interleave,
/// garbling the output. `wget` reads `~/.wgetrc`, so we append two settings
/// before installing instead of trying to filter the output. Errors are
/// ignored: this is cosmetic and the install must proceed either way.
pub fn quiet_target_wget(runner: &dyn Runner, s: &Settings, host: &str) -> Result<()> {
    let mut args = vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=no".to_string(),
        "-o".to_string(),
        "UserKnownHostsFile=/dev/null".to_string(),
        "-o".to_string(),
        "LogLevel=ERROR".to_string(),
    ];
    args.extend(key_args(s));
    args.push(format!("{}@{}", s.target_user, host));
    // printf gets `\n`, so the remote file ends up with real newlines.
    let wgetrc = "grep -q '^showprogress' ~/.wgetrc 2>/dev/null || printf 'verbose = off\\nshowprogress = off\\n' >> ~/.wgetrc";
    args.push(wgetrc.to_string());
    runner.run(&ssh_program(), &args)
}

pub fn deploy(runner: &dyn Runner, s: &Settings, host: &str, cwd: &Path) -> Result<()> {
    let remote_dir = s.remote_dir();

    // Preflight: resolve local inputs before touching the remote tree, so a bad
    // lock or missing path can't leave the target half-synced.
    let mut inputs = Vec::new();
    for (name, path) in local_flake_inputs(cwd)? {
        if !path.exists() {
            bail!(
                "local flake input '{name}' points at {} which does not exist",
                path.display()
            );
        }
        inputs.push((name, path));
    }

    runner.run("rsync", &rsync_args(s, host, cwd))?;

    // The remote evaluates the flake itself, so a `path:` input pointing at the
    // dev machine is unresolvable there. Sync each one and override it.
    let mut overrides = Vec::new();
    for (name, path) in inputs {
        let dest = format!("{remote_dir}/.ec2-inputs/{name}");
        runner.run("rsync", &rsync_input_args(s, host, &path, &dest))?;
        overrides.push((name, dest));
    }

    runner.run(&ssh_program(), &rebuild_args(s, host, &overrides))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aws::Instance;
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    #[derive(Default)]
    struct MockEc2 {
        find: Option<Instance>,
        instance: Instance,
        key_exists_aws: bool,
        default_vpc: Option<String>,
        subnet: Option<String>,
        sg: Option<String>,
        ami: String,
        root_device: String,
        run_id: String,
        managed: Vec<Instance>,
        ingress: Vec<IngressRule>,
        imported: RefCell<Vec<String>>,
        authorized: RefCell<Vec<(String, u16)>>,
        revoked: RefCell<Vec<IngressRule>>,
        run_spec: RefCell<Option<RunSpec>>,
        terminated: RefCell<Vec<String>>,
        deleted_sg: RefCell<Vec<String>>,
        deleted_key: RefCell<Vec<String>>,
        /// Ordered log of state-changing calls, for asserting sequences.
        ops: RefCell<Vec<String>>,
        modified: RefCell<Vec<(String, String)>>,
    }

    impl Ec2 for MockEc2 {
        fn check_credentials(&self) -> Result<()> {
            Ok(())
        }
        fn find_instance_by_name(&self, _name: &str) -> Result<Option<Instance>> {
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
        fn describe_ingress(&self, _sg: &str) -> Result<Vec<IngressRule>> {
            Ok(self.ingress.clone())
        }
        fn revoke_ingress(&self, _sg: &str, rule: &IngressRule) -> Result<()> {
            self.revoked.borrow_mut().push(rule.clone());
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
        fn stop_instance(&self, _id: &str) -> Result<()> {
            self.ops.borrow_mut().push("stop".into());
            Ok(())
        }
        fn start_instance(&self, _id: &str) -> Result<()> {
            self.ops.borrow_mut().push("start".into());
            Ok(())
        }
        fn modify_instance_type(&self, id: &str, instance_type: &str) -> Result<()> {
            self.ops
                .borrow_mut()
                .push(format!("modify:{instance_type}"));
            self.modified
                .borrow_mut()
                .push((id.to_string(), instance_type.to_string()));
            Ok(())
        }
        fn wait_running(&self, _id: &str) -> Result<()> {
            self.ops.borrow_mut().push("wait_running".into());
            Ok(())
        }
        fn wait_stopped(&self, _id: &str) -> Result<()> {
            self.ops.borrow_mut().push("wait_stopped".into());
            Ok(())
        }
        fn wait_status_ok(&self, _id: &str) -> Result<()> {
            self.ops.borrow_mut().push("wait_status_ok".into());
            Ok(())
        }
        fn wait_terminated(&self, _id: &str) -> Result<()> {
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
            self.calls
                .borrow_mut()
                .push((program.to_string(), args.to_vec()));
            Ok(())
        }
    }

    fn settings() -> Settings {
        Settings {
            name: "nixos-web".into(),
            project: "proj".into(),
            host: "web".into(),
            arch: "x86_64".into(),
            instance_type: "t3.small".into(),
            provisioning_instance_type: "t3.medium".into(),
            build_on: "remote".into(),
            tcp_ports: vec![22, 80, 443],
            udp_ports: vec![51820],
            ssh_key: Some(PathBuf::from("/keys/k")),
            key_path: PathBuf::from("/keys/k"),
            key_name: "nixos-web".into(),
            disk_gb: 30,
            target_user: "ec2-user".into(),
            allow_cidr: "0.0.0.0/0".into(),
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
        let tools = MockTools {
            exists: true,
            ..Default::default()
        };
        let s = settings();
        let mut log = Vec::new();
        let id = provision(&m, &tools, &s, false, &mut log).unwrap();
        assert_eq!(id, "i-9");

        let spec = m.run_spec.borrow();
        let spec = spec.as_ref().expect("run_instance should have been called");
        assert_eq!(spec.disk_gb, 30);
        assert_eq!(spec.security_group, "sg-new");
        assert!(spec.tags.contains(&("Name".into(), "nixos-web".into())));
        assert!(spec.tags.contains(&("Project".into(), "proj".into())));
        assert!(spec
            .tags
            .contains(&("ManagedBy".into(), crate::config::MANAGED_BY.into())));

        let auth = m.authorized.borrow();
        assert!(auth.contains(&("tcp".into(), 22)));
        assert!(auth.contains(&("tcp".into(), 80)));
        assert!(auth.contains(&("udp".into(), 51820)));
    }

    #[test]
    fn provision_launches_at_provisioning_type() {
        let m = provisionable_mock();
        let tools = MockTools {
            exists: true,
            ..Default::default()
        };
        let s = Settings {
            instance_type: "t3.micro".into(),
            provisioning_instance_type: "t3.small".into(),
            ..settings()
        };
        let mut log = Vec::new();
        provision(&m, &tools, &s, false, &mut log).unwrap();
        let spec = m.run_spec.borrow();
        let spec = spec.as_ref().expect("run_instance should have been called");
        assert_eq!(spec.instance_type, "t3.small");
        let text = String::from_utf8(log).unwrap();
        assert!(
            text.contains("will resize to t3.micro"),
            "log should advertise the resize: {text}"
        );
    }

    #[test]
    fn ensure_instance_type_noop_when_already_correct() {
        let m = MockEc2 {
            instance: Instance {
                state: "running".into(),
                instance_type: "t3.small".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut log = Vec::new();
        ensure_instance_type(&m, "i-1", "t3.small", &mut log).unwrap();
        assert!(
            m.ops.borrow().is_empty(),
            "no AWS calls expected: {:?}",
            m.ops.borrow()
        );
    }

    #[test]
    fn reconcile_security_group_opens_and_closes() {
        let m = MockEc2 {
            default_vpc: Some("vpc-1".into()),
            sg: Some("sg-1".into()),
            ingress: vec![IngressRule {
                proto: "tcp".into(),
                port: 8080,
                cidr: "0.0.0.0/0".into(),
            }],
            ..Default::default()
        };
        let s = Settings {
            tcp_ports: vec![22, 80],
            udp_ports: vec![],
            allow_cidr: "0.0.0.0/0".into(),
            ..settings()
        };
        let mut log = Vec::new();
        reconcile_security_group(&m, &s, &mut log).unwrap();
        let auth = m.authorized.borrow();
        assert!(auth.contains(&("tcp".into(), 22)));
        assert!(auth.contains(&("tcp".into(), 80)));
        assert_eq!(auth.len(), 2);
        assert_eq!(
            &*m.revoked.borrow(),
            &[IngressRule {
                proto: "tcp".into(),
                port: 8080,
                cidr: "0.0.0.0/0".into()
            }]
        );
    }

    #[test]
    fn reconcile_security_group_noop_without_group() {
        let m = MockEc2 {
            default_vpc: Some("vpc-1".into()),
            ..Default::default()
        };
        let mut log = Vec::new();
        reconcile_security_group(&m, &settings(), &mut log).unwrap();
        assert!(m.authorized.borrow().is_empty());
        assert!(m.revoked.borrow().is_empty());
    }

    #[test]
    fn reconcile_instance_type_resizes_the_found_instance() {
        let m = MockEc2 {
            find: Some(Instance {
                id: "i-1".into(),
                ..Default::default()
            }),
            instance: Instance {
                state: "running".into(),
                instance_type: "t3.micro".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let s = Settings {
            instance_type: "t3.small".into(),
            ..settings()
        };
        let mut log = Vec::new();
        reconcile_instance_type(&m, &s, &mut log).unwrap();
        assert_eq!(
            &*m.modified.borrow(),
            &[("i-1".to_string(), "t3.small".to_string())]
        );
    }

    #[test]
    fn reconcile_instance_type_noop_without_instance() {
        let m = MockEc2::default();
        let mut log = Vec::new();
        reconcile_instance_type(&m, &settings(), &mut log).unwrap();
        assert!(m.ops.borrow().is_empty());
    }

    #[test]
    fn ensure_instance_type_resizes() {
        let m = MockEc2 {
            instance: Instance {
                state: "running".into(),
                instance_type: "t3.micro".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut log = Vec::new();
        ensure_instance_type(&m, "i-1", "t3.small", &mut log).unwrap();
        assert_eq!(
            &*m.ops.borrow(),
            &[
                "stop".to_string(),
                "wait_stopped".to_string(),
                "modify:t3.small".to_string(),
                "start".to_string(),
                "wait_running".to_string(),
                "wait_status_ok".to_string(),
            ]
        );
        assert_eq!(
            &*m.modified.borrow(),
            &[("i-1".to_string(), "t3.small".to_string())]
        );
    }

    #[test]
    fn ensure_instance_type_starts_stopped_instance() {
        let m = MockEc2 {
            instance: Instance {
                state: "stopped".into(),
                instance_type: "t3.small".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut log = Vec::new();
        ensure_instance_type(&m, "i-1", "t3.small", &mut log).unwrap();
        assert!(
            !m.ops.borrow().contains(&"stop".to_string()),
            "must not stop a stopped instance"
        );
        assert!(
            m.modified.borrow().is_empty(),
            "type already correct, no modify"
        );
        assert_eq!(
            &*m.ops.borrow(),
            &[
                "start".to_string(),
                "wait_running".to_string(),
                "wait_status_ok".to_string(),
            ]
        );
    }

    #[test]
    fn ensure_instance_type_waits_for_pending_without_resize() {
        let m = MockEc2 {
            instance: Instance {
                state: "pending".into(),
                instance_type: "t3.small".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut log = Vec::new();
        ensure_instance_type(&m, "i-1", "t3.small", &mut log).unwrap();
        // Must not stop an instance that is still launching; just wait it out.
        assert!(!m.ops.borrow().contains(&"stop".to_string()));
        assert!(m.modified.borrow().is_empty());
        assert_eq!(
            &*m.ops.borrow(),
            &["wait_running".to_string(), "wait_status_ok".to_string()]
        );
    }

    #[test]
    fn ensure_instance_type_resizes_pending_instance() {
        let m = MockEc2 {
            instance: Instance {
                state: "pending".into(),
                instance_type: "t3.small".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut log = Vec::new();
        ensure_instance_type(&m, "i-1", "t3.micro", &mut log).unwrap();
        // Wait for the launch to finish, *then* stop/modify/start. Stopping a
        // pending instance (or waiting for it to stop on its own) would hang.
        assert_eq!(
            &*m.ops.borrow(),
            &[
                "wait_running".to_string(),
                "stop".to_string(),
                "wait_stopped".to_string(),
                "modify:t3.micro".to_string(),
                "start".to_string(),
                "wait_running".to_string(),
                "wait_status_ok".to_string(),
            ]
        );
    }

    #[test]
    fn provision_reuses_existing_instance() {
        let m = MockEc2 {
            find: Some(Instance {
                id: "i-1".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let tools = MockTools::default();
        let mut log = Vec::new();
        let id = provision(&m, &tools, &settings(), false, &mut log).unwrap();
        assert_eq!(id, "i-1");
        assert!(
            m.run_spec.borrow().is_none(),
            "must not launch a second instance"
        );
        assert!(m.terminated.borrow().is_empty());
    }

    #[test]
    fn provision_recreate_terminates_first() {
        let m = MockEc2 {
            find: Some(Instance {
                id: "i-1".into(),
                ..Default::default()
            }),
            run_id: "i-2".into(),
            default_vpc: Some("vpc-1".into()),
            subnet: Some("subnet-1".into()),
            ami: "ami-1".into(),
            ..Default::default()
        };
        let tools = MockTools {
            exists: true,
            ..Default::default()
        };
        let mut log = Vec::new();
        let id = provision(&m, &tools, &settings(), true, &mut log).unwrap();
        assert_eq!(id, "i-2");
        assert_eq!(&*m.terminated.borrow(), &["i-1".to_string()]);
        assert!(m.run_spec.borrow().is_some());
    }

    #[test]
    fn provision_generates_and_imports_key_when_missing() {
        let mut m = provisionable_mock();
        m.key_exists_aws = false;
        let tools = MockTools {
            exists: false,
            ..Default::default()
        };
        let mut log = Vec::new();
        provision(&m, &tools, &settings(), false, &mut log).unwrap();
        assert_eq!(tools.generated.borrow().len(), 1);
        assert_eq!(&*m.imported.borrow(), &["nixos-web".to_string()]);
    }

    #[test]
    fn destroy_all_deletes_sg_and_key() {
        let m = MockEc2::default();
        let inst = Instance {
            id: "i-1".into(),
            ..Default::default()
        };
        let mut log = Vec::new();
        destroy(&m, Some(&inst), &settings(), true, &mut log).unwrap();
        assert_eq!(&*m.terminated.borrow(), &["i-1".to_string()]);
        assert_eq!(&*m.deleted_sg.borrow(), &["nixos-web-sg".to_string()]);
        assert_eq!(&*m.deleted_key.borrow(), &["nixos-web".to_string()]);
    }

    #[test]
    fn destroy_without_all_leaves_resources() {
        let m = MockEc2::default();
        let inst = Instance {
            id: "i-1".into(),
            ..Default::default()
        };
        let mut log = Vec::new();
        destroy(&m, Some(&inst), &settings(), false, &mut log).unwrap();
        assert!(m.deleted_sg.borrow().is_empty());
        assert!(m.deleted_key.borrow().is_empty());
    }

    #[test]
    fn install_args_include_flake_and_target() {
        let args = install_args(&settings(), "1.2.3.4");
        assert!(args.contains(
            &"github:nix-community/nixos-anywhere/8a02f36fb0e1451749e83d867dd3ab41ce8ef230"
                .to_string()
        ));
        assert!(args.contains(&".#web".to_string()));
        assert!(args.contains(&"ec2-user@1.2.3.4".to_string()));
        assert!(args.windows(2).any(|w| w == ["-i", "/keys/k"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--ssh-option", "LogLevel=ERROR"]));
        // Unsigned local substitutes must be accepted, or the install spams
        // "ignoring substitute ... from 'local'" and re-downloads.
        assert!(args
            .windows(3)
            .any(|w| w == ["--option", "require-sigs", "false"]));
    }

    #[test]
    fn install_args_respect_build_on() {
        let s = Settings {
            build_on: "local".into(),
            ..settings()
        };
        let args = install_args(&s, "1.2.3.4");
        assert!(args.windows(2).any(|w| w == ["--build-on", "local"]));
    }

    #[test]
    fn install_runs_nixos_anywhere() {
        let r = RecRunner::default();
        install(&r, &settings(), "1.2.3.4").unwrap();
        let calls = r.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "nix");
        assert!(calls[0].1.contains(&".#web".to_string()));
        assert!(calls[0].1.contains(&"ec2-user@1.2.3.4".to_string()));
    }

    #[test]
    fn quiet_target_wget_writes_wgetrc() {
        let r = RecRunner::default();
        quiet_target_wget(&r, &settings(), "1.2.3.4").unwrap();
        let calls = r.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "ssh");
        assert!(calls[0].1.contains(&"ec2-user@1.2.3.4".to_string()));
        assert!(calls[0].1.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(calls[0].1.windows(2).any(|w| w == ["-i", "/keys/k"]));
        // printf must get a literal backslash-n, not a raw newline.
        assert!(calls[0]
            .1
            .iter()
            .any(|a| a.contains("printf 'verbose = off\\nshowprogress = off\\n'")));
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
        assert!(calls[1]
            .1
            .iter()
            .any(|a| a.contains("nixos-rebuild switch --flake '/root/proj#web'")));
    }

    #[test]
    fn finds_local_flake_inputs() {
        let dir = std::env::temp_dir().join(format!("ec2-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("flake.lock"),
            r#"{
              "nodes": {
                "root": { "inputs": { "ec2": "ec2", "nixpkgs": "nixpkgs" } },
                "ec2": { "locked": { "type": "path", "path": "../tool" } },
                "nixpkgs": { "locked": { "type": "github", "owner": "NixOS" } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .unwrap();
        let inputs = local_flake_inputs(&dir).unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].0, "ec2");
        assert_eq!(inputs[0].1, dir.join("../tool"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn deploy_syncs_local_inputs_and_overrides_them() {
        let dir = std::env::temp_dir().join(format!("ec2-deploy-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("tool")).unwrap();
        std::fs::write(
            dir.join("flake.lock"),
            r#"{
              "nodes": {
                "root": { "inputs": { "ec2": "ec2" } },
                "ec2": { "locked": { "type": "path", "path": "tool" } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .unwrap();
        let r = RecRunner::default();
        deploy(&r, &settings(), "host", &dir).unwrap();
        let calls = r.calls.borrow();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, "rsync");
        assert!(
            calls[0].1.iter().any(|a| a.as_str() == ".ec2-inputs"),
            "tree sync must not --delete .ec2-inputs"
        );
        assert_eq!(calls[1].0, "rsync"); // the local input
        assert!(
            calls[1].1.contains(&"--mkpath".to_string()),
            "input rsync needs --mkpath"
        );
        assert!(calls[1]
            .1
            .contains(&"root@host:/root/proj/.ec2-inputs/ec2/".to_string()));
        assert_eq!(calls[2].0, "ssh");
        assert!(calls[2]
            .1
            .iter()
            .any(|a| a.contains("--override-input 'ec2' 'path:/root/proj/.ec2-inputs/ec2'")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sh_quote_is_shell_safe() {
        assert_eq!(sh_quote("plain"), "'plain'");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(sh_quote("$(rm -rf /)"), "'$(rm -rf /)'");
    }

    #[test]
    fn rejects_unsafe_local_input_names() {
        let dir = std::env::temp_dir().join(format!("ec2-badname-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("flake.lock"),
            r#"{
              "nodes": {
                "root": { "inputs": { "../evil": "x" } },
                "x": { "locked": { "type": "path", "path": "." } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .unwrap();
        assert!(local_flake_inputs(&dir).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn deploy_preflights_local_inputs_before_any_rsync() {
        let dir = std::env::temp_dir().join(format!("ec2-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("flake.lock"),
            r#"{
              "nodes": {
                "root": { "inputs": { "ec2": "ec2" } },
                "ec2": { "locked": { "type": "path", "path": "nope" } }
              },
              "root": "root",
              "version": 7
            }"#,
        )
        .unwrap();
        let r = RecRunner::default();
        assert!(deploy(&r, &settings(), "host", &dir).is_err());
        assert!(r.calls.borrow().is_empty(), "no rsync before preflight");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn key_args_uses_ssh_key_when_set() {
        assert_eq!(
            key_args(&settings()),
            vec!["-i".to_string(), "/keys/k".to_string()]
        );
    }

    #[test]
    fn key_args_falls_back_to_generated_key() {
        // Simulates `provision` having generated the key in this same run:
        // `ssh_key` is None but the default path now exists on disk.
        let path = std::env::temp_dir().join(format!("ec2-key-{}", std::process::id()));
        std::fs::write(&path, b"key").unwrap();
        let s = Settings {
            ssh_key: None,
            key_path: path.clone(),
            ..settings()
        };
        assert_eq!(
            key_args(&s),
            vec!["-i".to_string(), path.display().to_string()]
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn key_args_empty_when_no_key() {
        let s = Settings {
            ssh_key: None,
            key_path: PathBuf::from("/nonexistent/ec2-key"),
            ..settings()
        };
        assert!(key_args(&s).is_empty());
    }

    #[test]
    fn resolve_host_uses_instance_dns() {
        let m = MockEc2 {
            find: Some(Instance {
                id: "i-1".into(),
                public_dns: Some("ec2-1.example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(resolve_host(&m, &settings()).unwrap(), "ec2-1.example.com");
    }

    #[test]
    fn resolve_host_errors_without_instance() {
        let m = MockEc2::default();
        assert!(resolve_host(&m, &settings()).is_err());
    }

    #[test]
    fn resolve_host_prefers_explicit_address() {
        let m = MockEc2::default();
        let s = Settings {
            address: Some("my.host".into()),
            ..settings()
        };
        assert_eq!(resolve_host(&m, &s).unwrap(), "my.host");
    }
}
