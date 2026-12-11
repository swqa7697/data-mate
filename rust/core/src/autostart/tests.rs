use super::*;
use sha2::{Digest, Sha256};
use std::{os::unix::fs::PermissionsExt, process::Command};

pub(super) fn fixture() -> (tempfile::TempDir, Root, Identity) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(r#"user dir & "quotes" %n ${USER}"#);
    let path = home.join(".local/share/data-mate");
    let digest = format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()));
    let root = Root::for_lease(path, digest, true).unwrap();
    mkdir(&root.path).unwrap();
    let mut id = root.initialize(None).unwrap().identity().clone();
    id.executable = Some(root.executable());
    (temp, root, id)
}

#[test]
fn login_registration_preserves_foreign_and_partial_files() {
    let (temp, root, id) = fixture();
    let registration = Registration::new(&root).unwrap();
    #[cfg(target_os = "macos")]
    let dir = registration.directory(-1, Duration::from_secs(1)).unwrap();
    #[cfg(target_os = "linux")]
    let dir = registration.home.join(".config/systemd/user");
    let task = registration.task(&id, &dir).unwrap();
    assert!(!task.complete().unwrap());
    registration.disable(&id, &dir).unwrap();
    assert!(!dir.exists());
    for _ in 0..2 {
        task.publish(task.inspect().unwrap()).unwrap();
        assert!(task.complete().unwrap());
    }
    let mut foreign = id.clone();
    foreign.installation_id = data_mate_storage::new_id();
    assert!(matches!(
        registration.disable(&foreign, &dir),
        Err(Error::Conflict)
    ));
    assert!(task.complete().unwrap());
    if let Some(link) = &task.link {
        fs::remove_file(link).unwrap();
        assert!(!task.complete().unwrap());
        symlink("/foreign", link).unwrap();
        assert!(matches!(task.inspect(), Err(Error::Conflict)));
        fs::remove_file(link).unwrap();
        task.publish(task.inspect().unwrap()).unwrap();
    }
    fs::write(&task.path, b"user-edited job").unwrap();
    assert!(matches!(
        registration.disable(&id, &dir),
        Err(Error::Conflict)
    ));
    fs::write(&task.path, &task.definition).unwrap();
    registration.disable(&id, &dir).unwrap();
    assert!(!task.complete().unwrap());
    assert!(matches!(
        registration.disable(&id, &temp.path().join("LaunchAgents")),
        Err(Error::Conflict)
    ));
    #[cfg(target_os = "linux")]
    {
        let config = temp.path().join("manager config");
        let link = temp.path().join("config link");
        fs::create_dir(&config).unwrap();
        symlink(&config, &link).unwrap();
        let dir = link.join("systemd/user");
        let paths = [
            link.join("systemd/user.control"),
            temp.path().join("systemd/transient"),
            config.join("systemd/user"),
        ];
        assert_eq!(
            platform::user_directory(registration.home, Some(&paths)).unwrap(),
            dir
        );
        mkdir(&dir).unwrap();
        let wants = temp.path().join("external wants");
        mkdir(&wants).unwrap();
        symlink(&wants, dir.join("default.target.wants")).unwrap();
        let task = registration.task(&id, &dir).unwrap();
        platform::check_paths(registration.home, Some(&paths), &dir).unwrap();
        task.publish(task.inspect().unwrap()).unwrap();
        assert!(task.complete().unwrap());
        let other = registration.home.join(".config/systemd/user");
        assert!(matches!(
            platform::check_paths(
                registration.home,
                Some(&[other.with_file_name("user.control"), other]),
                &dir
            ),
            Err(Error::Conflict)
        ));
        registration.disable(&id, &dir).unwrap();
        assert!(matches!(
            platform::user_directory(
                registration.home,
                Some(&[
                    "/etc/systemd/user.control".into(),
                    "/etc/systemd/user".into()
                ])
            ),
            Err(Error::Conflict)
        ));
    }
}

fn manager(cmd: Command) {
    let mut output = Vec::new();
    let status =
        crate::process::run(cmd, -1, Duration::from_secs(10), 1 << 16, &mut output).unwrap();
    assert!(
        status.success(),
        "manager error {}",
        String::from_utf8_lossy(&output)
    );
}

#[test]
#[ignore = "requires DATA_MATE_NATIVE_TEST=1 and a running user login manager"]
fn native_login_task() {
    assert_eq!(std::env::var("DATA_MATE_NATIVE_TEST").as_deref(), Ok("1"));
    let (_temp, root, id) = fixture();
    let registration = Registration::new(&root).unwrap();
    let budget = Duration::from_secs(3);
    let session = registration.session(-1, budget).unwrap();
    assert!(!session.is_empty());
    let dir = registration.directory(-1, budget).unwrap();
    let task = registration.task(&id, &dir).unwrap();
    let exe = root.executable();
    mkdir(exe.parent().unwrap()).unwrap();
    fs::write(
        &exe,
        b"#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.out\" && /bin/mv \"$0.out\" \"$0.args\"\n",
    )
    .unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    #[cfg(target_os = "macos")]
    let _job = {
        struct Job(String, PathBuf);
        impl Drop for Job {
            fn drop(&mut self) {
                let mut cmd = Command::new("/bin/launchctl");
                cmd.args(["bootout", &self.0]).arg(&self.1);
                manager(cmd);
            }
        }
        let label = format!("com.data-mate.autostart.fixture.{}", id.installation_id);
        let path = _temp.path().join(format!("{label}.plist"));
        fs::write(
            &path,
            task.definition.replace(
                "<string>com.data-mate.autostart</string>",
                &format!("<string>{label}</string>"),
            ),
        )
        .unwrap();
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        let mut cmd = Command::new("/bin/launchctl");
        cmd.args(["bootstrap", &domain]).arg(&path);
        manager(cmd);
        Job(domain, path)
    };
    #[cfg(target_os = "linux")]
    let _job = {
        let runtime = format!("/run/user/{}", unsafe { libc::geteuid() });
        let dir = Path::new(&runtime).join("systemd/user");
        let created = !dir.exists();
        mkdir(&dir).unwrap();
        let mut file = tempfile::Builder::new()
            .prefix("data-mate-autostart-test-")
            .suffix(".service")
            .tempfile_in(&dir)
            .unwrap();
        file.write_all(task.definition.as_bytes()).unwrap();
        file.flush().unwrap();
        let mut cmd = Command::new("/usr/bin/systemctl");
        cmd.args(["--user", "start"])
            .arg(file.path().file_name().unwrap())
            .env_clear()
            .env("XDG_RUNTIME_DIR", &runtime)
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={runtime}/bus"),
            );
        manager(cmd);
        struct Job(Option<tempfile::NamedTempFile>, Option<PathBuf>);
        impl Drop for Job {
            fn drop(&mut self) {
                drop(self.0.take());
                if let Some(dir) = self.1.take() {
                    let _ = fs::remove_dir(dir);
                }
            }
        }
        Job(Some(file), created.then_some(dir))
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let args = loop {
        match fs::read_to_string(exe.with_extension("args")) {
            Ok(raw) => break raw,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(e) => panic!("login fixture invocation failed: {e}"),
        }
    };
    assert_eq!(
        args,
        format!("__autostart\n--installation\n{}\n", id.installation_id)
    );
    assert_eq!(registration.session(-1, budget).unwrap(), session);
}

thread_local! {static LOGIN:std::cell::RefCell<Option<String>>=const{std::cell::RefCell::new(None)};}
pub(super) fn session_override() -> Option<String> {
    LOGIN.with_borrow(Clone::clone)
}
pub(super) fn session(value: &str) {
    LOGIN.set(Some(value.into()));
}
