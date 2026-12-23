//! End-to-end smoke tests for the built binary. No AWS involved.
use std::process::Command;

fn ec2() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ec2"))
}

#[test]
fn help_lists_commands() {
    let out = ec2().arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for cmd in ["provision", "deploy", "destroy", "list"] {
        assert!(stdout.contains(cmd), "help should mention `{cmd}`");
    }
}

#[test]
fn version_is_printed() {
    let out = ec2().arg("--version").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("ec2"));
}

#[test]
fn install_command_is_gone() {
    assert!(!ec2().arg("install").output().unwrap().status.success());
}

#[test]
fn up_command_is_gone() {
    assert!(!ec2().arg("up").output().unwrap().status.success());
}

#[test]
fn provision_help_works() {
    // `--help` stops before doing anything.
    let out = ec2().args(["provision", "--help"]).output().unwrap();
    assert!(out.status.success());
}

#[test]
fn unknown_command_fails() {
    let out = ec2().arg("frobnicate").output().unwrap();
    assert!(!out.status.success());
}
