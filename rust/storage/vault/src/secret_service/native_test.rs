use super::test_bus::{Bus, ChildGuard};
use super::{Error, Operation, Request, run};
use std::{
    os::fd::AsFd,
    process::{Command, Stdio},
    time::Duration,
};
use zeroize::Zeroizing;
#[test]
#[ignore = "requires dbus-daemon and gnome-keyring-daemon in an isolated Linux fixture"]
fn native_secret_service_lifecycle() {
    let bus = Bus::new();
    let home = &bus.home;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let start = || {
        let daemon = ChildGuard(
            Command::new("gnome-keyring-daemon")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", home.path())
                .env("XDG_DATA_HOME", home.path())
                .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
                .args([
                    "--foreground",
                    "--components=secrets",
                    "--control-directory",
                ])
                .arg(home.path().join("control"))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = daemon.0.id();
        runtime.block_on(async {
            let conn = data_mate_user_bus::connect(Some(bus.socket()))
                .await
                .unwrap();
            let end = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                if let Ok(msg) = conn
                    .call_method(
                        Some("org.freedesktop.DBus"),
                        "/org/freedesktop/DBus",
                        Some("org.freedesktop.DBus"),
                        "GetConnectionUnixProcessID",
                        &"org.freedesktop.secrets",
                    )
                    .await
                    && msg.body().deserialize::<u32>().ok() == Some(pid)
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < end,
                    "private keyring failed to start"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        daemon
    };
    let daemon = start();
    let (cancel, _hold) = std::io::pipe().unwrap();
    let account = "a".repeat(64);
    let other = "b".repeat(64);
    let key = crate::generate_keyset().unwrap();
    let password = b"synthetic-fixture-keyring-password";
    let ask = |_: bool, _: u8| Ok(Zeroizing::new(password.to_vec()));
    let run_op = |account: &str,
                  op: Operation<'_>,
                  prompt: &super::PasswordPrompt<'_>,
                  interactive: bool| {
        runtime.block_on(run(
            Request {
                account,
                interactive,
                operation: op,
                password: prompt,
            },
            cancel.as_fd(),
            Some(bus.socket()),
        ))
    };
    assert!(matches!(
        run_op(&account, Operation::Load, &ask, false),
        Err(Error::Missing)
    ));
    let prompts = std::cell::Cell::new(0);
    let create = |is_create: bool, attempt: u8| {
        assert!(is_create);
        assert_eq!(attempt, 1);
        prompts.set(prompts.get() + 1);
        Ok(Zeroizing::new(password.to_vec()))
    };
    assert_eq!(
        *run_op(&account, Operation::CreateIfAbsent(&key), &create, true).unwrap(),
        *key
    );
    assert_eq!(prompts.get(), 1);
    assert_eq!(
        *run_op(
            &account,
            Operation::CreateIfAbsent(b"different"),
            &ask,
            false
        )
        .unwrap(),
        *key
    );
    run_op(&other, Operation::CreateIfAbsent(b"unrelated"), &ask, false).unwrap();
    drop(daemon);
    let restarted = std::cell::RefCell::new(Some(start()));
    assert!(matches!(
        run_op(&account, Operation::Load, &ask, false),
        Err(Error::Locked) | Err(Error::Terminal)
    ));
    let canceled = |_, _| Err(Error::Cancelled);
    assert!(matches!(
        run_op(&account, Operation::Load, &canceled, true),
        Err(Error::Cancelled)
    ));
    let wrong = std::cell::Cell::new(0);
    assert!(matches!(
        run_op(
            &account,
            Operation::Load,
            &|_, attempt| {
                wrong.set(wrong.get() + 1);
                assert_eq!(attempt, wrong.get());
                Ok(Zeroizing::new(b"wrong".to_vec()))
            },
            true
        ),
        Err(Error::Password)
    ));
    assert_eq!(wrong.get(), 3);
    // Changing the owning bus connection during password entry must abort the request.
    let replace = |_, _| {
        drop(restarted.borrow_mut().take());
        Ok(Zeroizing::new(password.to_vec()))
    };
    assert!(matches!(
        run_op(&account, Operation::Load, &replace, true),
        Err(Error::ProviderChanged)
    ));
    let _owner = start();
    let tries = std::cell::Cell::new(0);
    let unlock = |new: bool, attempt: u8| {
        assert!(!new);
        tries.set(tries.get() + 1);
        assert_eq!(attempt, tries.get());
        Ok(Zeroizing::new(if attempt == 1 {
            b"wrong".to_vec()
        } else {
            password.to_vec()
        }))
    };
    assert_eq!(
        *run_op(&account, Operation::Load, &unlock, true).unwrap(),
        *key
    );
    assert_eq!(tries.get(), 2);
    run_op(&account, Operation::Delete, &ask, false).unwrap();
    assert!(matches!(
        run_op(&account, Operation::Load, &ask, false),
        Err(Error::Missing)
    ));
    assert_eq!(
        *run_op(&other, Operation::Load, &ask, false).unwrap(),
        b"unrelated"
    );
    let mut dirs = vec![home.path().to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let file = entry.unwrap();
            let kind = file.file_type().unwrap();
            if kind.is_dir() {
                dirs.push(file.path())
            }
            if kind.is_file() {
                let raw = std::fs::read(file.path()).unwrap();
                for needle in [password.as_slice(), key.as_slice()] {
                    assert!(
                        !raw.windows(needle.len()).any(|w| w == needle),
                        "plaintext in fixture file"
                    );
                }
            }
        }
    }
}
