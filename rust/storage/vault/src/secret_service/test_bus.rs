//! Each fixture owns its bus process and its daemon's temporary home.
use std::{
    io::{BufRead, BufReader},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, Command, Stdio},
};
pub(super) struct ChildGuard(pub(super) Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub(super) struct Bus {
    _daemon: ChildGuard,
    pub home: tempfile::TempDir,
    pub address: String,
    path: PathBuf,
}
impl Bus {
    pub fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("bus");
        let address = format!("unix:path={}", path.display());
        let mut daemon = ChildGuard(
            Command::new("dbus-daemon")
                .args([
                    "--session",
                    "--nofork",
                    "--nopidfile",
                    "--print-address=1",
                    "--address",
                    &address,
                ])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut bound = String::new();
        BufReader::new(daemon.0.stdout.take().unwrap())
            .read_line(&mut bound)
            .unwrap();
        assert!(bound.starts_with(&address));
        Self {
            _daemon: daemon,
            home,
            address,
            path,
        }
    }
    pub fn socket(&self) -> UnixStream {
        UnixStream::connect(&self.path).unwrap()
    }
}
