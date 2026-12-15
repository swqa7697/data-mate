#[path = "../../test-support/keystore.rs"]
mod keystore;
#[path = "support/routes.rs"]
mod routes;
mod support;
use serde_json::json;
use std::{fs, path::Path};

#[test]
#[ignore = "requires an owned Redis fixture"]
fn authorized_key_pages() {
    let f = support::fixture("DATA_MATE_REDIS_FIXTURE", "dm-redis-", "6379/tcp");
    support::seed(
        f["container"].as_str().unwrap(),
        &[
            "sh",
            "-ec",
            r#"export REDISCLI_AUTH="$(cat /fixture/admin-password)"; if [ "$(redis-cli -n 1 exists view:list)" = 0 ]; then exec redis-cli -n 1 -e --quoted-input; else cat >/dev/null; fi"#,
        ],
        b"SET private:secret hidden\nSET view:empty empty\nRPUSH view:list a b c\n",
    );
    let root = Path::new(f["root"].as_str().unwrap());
    let password = fs::read_to_string(root.join("reader-password")).unwrap();
    let secrets = json!({"password":password.trim()});
    let profile = json!({"id":"redis-fixture","driver":"redis","alias":"fixture","connection":{"host":"localhost","port":f["port"],"database":"1","username":"reader"},"transport":{"tls":{"mode":"disabled"}},"limits":{"query_timeout_ms":10000}});
    let pool = support::Database::new();
    let run = |tool, args| pool.execute(&profile, &secrets, tool, &args);
    let summary = run("describe_database", json!({})).unwrap();
    assert_eq!(summary["version"], 2);
    assert!(
        summary["keyspace"]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["pattern"] == "view:*")
    );
    assert!(!summary.to_string().contains("private:"));
    routes::exercise(
        &pool,
        &f,
        &profile,
        &secrets,
        "describe_key",
        &json!({"key":{"encoding":"utf8","value":"view:list"}}),
        Some((
            "read_key",
            json!({"key":{"encoding":"utf8","value":"private:secret"}}),
            "PERMISSION_DENIED",
        )),
    );
    let page = run("list_keys", json!({"page_size":1})).unwrap();
    assert!(page["next_cursor"].is_string());
    run(
        "list_keys",
        json!({"page_size":1,"cursor":page["next_cursor"]}),
    )
    .unwrap();
    let key = json!({"encoding":"utf8","value":"view:list"});
    assert_eq!(
        run("describe_key", json!({"key":key})).unwrap()["length"],
        3
    );
    let first = run("read_key", json!({"key":key,"page_size":1})).unwrap();
    let second = run(
        "read_key",
        json!({"key":key,"page_size":1,"cursor":first["next_cursor"]}),
    )
    .unwrap();
    assert_ne!(first["items"], second["items"]);
    assert_eq!(
        run(
            "read_key",
            json!({"key":{"encoding":"utf8","value":"private:secret"}})
        )
        .unwrap_err(),
        "PERMISSION_DENIED"
    );
    management(&f["port"], password.trim(), &pool);
}

// Exercise the public management wire while the fixture account and endpoint are available.
// The in-memory provider prevents access to the user's OS credential store.
fn management(port: &serde_json::Value, password: &str, pool: &support::Database) {
    use data_mate_core::{
        management::{Diagnostics, serve},
        pool::Admission,
    };
    use data_mate_storage::Root;
    use data_mate_vault::repository::Repository;
    use serde_json::Value;
    use std::{
        io::{Read, Write},
        os::{fd::AsFd, unix::net::UnixStream},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    let temp = tempfile::tempdir().unwrap();
    let root = Root::resolve(false, Some(temp.path()), temp.path()).unwrap();
    let installation = root.initialize(None).unwrap();
    let vault = Repository::initialize(&installation, None).unwrap();
    let rev = || {
        installation
            .read_lease(None)
            .unwrap()
            .with_reader(|r| r.snapshot())
            .unwrap()
            .revision
    };
    let original = rev();
    let keys = keystore::Keys::default();
    vault
        .unlock(&installation, true, Some(&original), &keys, None)
        .unwrap();
    let gate = Arc::new(Admission::default());
    let diag = Diagnostics::default();
    let enabled = AtomicBool::new(false);
    let (signal, _keep) = std::io::pipe().unwrap();
    let request = |q: Value| {
        let (server, mut client) = UnixStream::pair().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                serve(
                    &server,
                    &installation,
                    &vault,
                    &pool.0,
                    &gate,
                    &diag,
                    signal.as_fd(),
                    &enabled,
                    |_, _| {
                        enabled.store(true, Ordering::Release);
                        Ok(())
                    },
                )
                .unwrap()
            });
            let raw = serde_json::to_vec(&q).unwrap();
            client.write_all(&(raw.len() as u32).to_be_bytes()).unwrap();
            client.write_all(&raw).unwrap();
            let mut result = vec![];
            loop {
                let mut header = [0; 4];
                client.read_exact(&mut header).unwrap();
                let mut raw = vec![0; u32::from_be_bytes(header) as usize];
                client.read_exact(&mut raw).unwrap();
                assert!(
                    !raw.windows(password.len())
                        .any(|s| s == password.as_bytes())
                );
                let frame: Value = serde_json::from_slice(&raw).unwrap();
                let done = frame.get("reply").is_some();
                result.push(frame);
                if done {
                    return result;
                }
            }
        })
    };
    let id = data_mate_storage::new_id();
    let profile = json!({"id":id,"alias":"fixture","driver":"redis","connection":{"host":"127.0.0.1","port":port,"database":"1","username":"reader"},"transport":{"tls":{"mode":"disabled"}}});
    let add = json!({"operation":"mutate","profile_id":id,"mutation":{"expected":original,"profiles":{"version":1,"connections":[profile]},"patches":{&id:{"password":password}}}});
    let reply = request(add.clone());
    assert_eq!(
        reply[0]["reply"]["outcome"]["profiles_saved"], true,
        "{reply:?}"
    );
    let current = rev();
    assert_ne!(original, current);
    assert_eq!(
        request(add)[0]["reply"]["error"],
        data_mate_storage::REVISION.message
    );
    let results =
        request(json!({"operation":"test","targets":[{"profile_id":id,"alias":"fixture"}]}));
    assert_eq!(results[0]["result"]["ok"], true, "{results:?}");
    let presence = request(json!({"operation":"credential-presence","expected":current}));
    assert_eq!(presence[0]["reply"]["credentials"][0]["password"], true);
    assert_eq!(
        request(json!({"operation":"enable"}))[0]["reply"]["mcp_enabled"],
        true
    );
    let delete = request(
        json!({"operation":"mutate","profile_id":id,"mutation":{"expected":current,"profiles":{"version":1,"connections":[]}}}),
    );
    assert_eq!(delete[0]["reply"]["outcome"]["profiles_saved"], true);
    let restored = Repository::initialize(&installation, None).unwrap();
    restored
        .unlock(&installation, false, None, &keys, None)
        .unwrap();
}
