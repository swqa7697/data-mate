use serde_json::Value;
use std::{env, fs, process::Command};
pub fn fixture(variable: &str, prefix: &str, port: &str) -> Value {
    let manifest = env::var_os(variable).expect("owned fixture manifest is required");
    let m: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let container = m["container"].as_str().unwrap();
    let owner = m["owner"].as_str().unwrap();
    assert!(owner.starts_with(prefix));
    let docker = |args: &[&str]| {
        let out = Command::new("docker").args(args).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    assert_eq!(
        docker(&[
            "inspect",
            "--format",
            "{{index .Config.Labels \"com.data-mate.fixture\"}}",
            container
        ]),
        owner
    );
    assert_eq!(
        docker(&["port", container, port]),
        format!("127.0.0.1:{}", m["port"])
    );
    m
}

pub struct Database(pub data_mate_core::pool::Registry<data_mate_core::pool::DatabaseConnection>);

impl Database {
    pub fn new() -> Self {
        Self(data_mate_core::pool::Registry::new(std::time::Duration::from_secs(300)).unwrap())
    }
    pub fn execute(
        &self,
        p: &Value,
        secrets: &Value,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        let bytes = self
            .0
            .execute_json(p, secrets, &[], "fixture-revision", tool, args)?;
        Ok(serde_json::from_slice(&bytes).unwrap())
    }
}

/// Send synthetic setup only after the caller has verified the exact container and loopback port.
#[allow(dead_code)]
pub fn seed(container: &str, args: &[&str], input: &[u8]) {
    use std::{io::Write, process::Stdio};
    let mut c = Command::new("docker")
        .args([
            "exec",
            "-i",
            "--env",
            "HOME=/tmp",
            "--env",
            "DO_NOT_TRACK=1",
            container,
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(input).unwrap();
    assert!(c.wait().unwrap().success(), "owned fixture setup failed");
}
