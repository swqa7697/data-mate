#[path = "../../../test-support/keystore.rs"]
mod keystore;
use data_mate_storage::{Installation, REVISION, Root};
use data_mate_vault::{
    Cipher,
    mutation::{Mutation, Stage},
    provider,
    repository::{self, Repository},
};
use serde_json::{Value, json};
use std::fs;
fn profile(alias: &str) -> Value {
    json!({"id":data_mate_storage::new_id(),"alias":alias,"driver":"postgres","connection":{"host":"localhost","port":5432,"database":"app","username":"reader"},"transport":{"tls":{"mode":"disabled"}}})
}
fn apply(
    r: &Root,
    i: &Installation<'_>,
    v: &Repository,
    ps: Value,
    patches: Value,
    stage: impl FnMut(Stage) -> bool,
) -> Result<String, repository::Error> {
    let m:Mutation=serde_json::from_value(json!({"expected":r.preview()?.revision,"profiles":{"version":1,"connections":ps},"patches":patches})).unwrap();
    v.apply(&i.write_lease(None)?, m, stage)
}
fn profile_list(r: &Root) -> Value {
    json!(r.preview().unwrap().connections)
}
fn credential(
    r: &Root,
    i: &Installation<'_>,
    repo: &Repository,
    index: usize,
) -> Result<String, repository::Error> {
    let p = &r.preview()?.connections[index];
    Ok(repo.credential(&i.read_lease(None)?, p)?.password.clone())
}
#[test]
fn vault_transactions_and_crash_recovery() {
    let t = tempfile::tempdir().unwrap();
    let r = Root::resolve(false, Some(t.path()), t.path()).unwrap();
    let i = r.initialize(None).unwrap();
    let keys = keystore::Keys::default();
    let v = Repository::initialize(&i, None).unwrap();
    let initial = r.preview().unwrap().revision;
    v.unlock(&i, false, None, &keys, None).unwrap();
    assert_eq!(keys.state.lock().unwrap().calls, 0);
    assert_eq!(v.state(), "absent");
    let p = profile("one");
    let id = p["id"].as_str().unwrap();
    assert!(matches!(
        v.unlock(&i, true, Some("stale"), &keys, None),
        Err(repository::Error::Storage(REVISION))
    ));
    v.unlock(&i, true, Some(&initial), &keys, None).unwrap();
    let calls = keys.state.lock().unwrap().calls;
    for point in [
        Stage::Reserved,
        Stage::Encrypted,
        Stage::Pin,
        Stage::BeforeCommit,
    ] {
        let before = i
            .read_lease(None)
            .unwrap()
            .with_reader(|r| r.keyset())
            .unwrap()
            .reserved;
        let e = apply(
            &r,
            &i,
            &v,
            json!([p]),
            json!({id:{"password":"synthetic-password"}}),
            |s| s as i32 != point as i32,
        );
        assert!(e.is_err());
        assert_eq!(r.preview().unwrap().revision, initial);
        assert_eq!(
            i.read_lease(None)
                .unwrap()
                .with_reader(|r| r.keyset())
                .unwrap()
                .reserved,
            before + 1
        );
    }
    apply(
        &r,
        &i,
        &v,
        json!([p]),
        json!({id:{"password":"synthetic-password"}}),
        |_| true,
    )
    .unwrap();
    assert_eq!(credential(&r, &i, &v, 0).unwrap(), "synthetic-password");
    let prior = profile_list(&r);
    let rev = r.preview().unwrap().revision;
    keys.state.lock().unwrap().denied = true;
    apply(
        &r,
        &i,
        &v,
        prior.clone(),
        json!({id:{"password":"replaced-synthetic"}}),
        |_| true,
    )
    .unwrap();
    assert_ne!(r.preview().unwrap().revision, rev);
    assert_eq!(keys.state.lock().unwrap().calls, calls);
    let restarted = Repository::initialize(&i, None).unwrap();
    assert!(matches!(
        restarted.unlock(&i, false, None, &keys, None),
        Err(repository::Error::Provider(provider::Error::Denied))
    ));
    keys.state.lock().unwrap().denied = false;
    restarted.unlock(&i, false, None, &keys, None).unwrap();
    assert_eq!(
        credential(&r, &i, &restarted, 0).unwrap(),
        "replaced-synthetic"
    );
    apply(&r, &i, &v, json!([]), json!({}), |_| true).unwrap();
    assert!(r.preview().unwrap().connections.is_empty());
    let b = fs::read(t.path().join("data-mate.db")).unwrap();
    for s in [
        b"synthetic-password".as_slice(),
        b"replaced-synthetic",
        keys.state
            .lock()
            .unwrap()
            .bytes
            .as_ref()
            .unwrap()
            .as_slice(),
    ] {
        assert!(!b.windows(s.len()).any(|part| part == s));
    }
}
#[test]
fn authenticated_tampering_and_usage_limit() {
    let t = tempfile::tempdir().unwrap();
    let r = Root::resolve(false, Some(t.path()), t.path()).unwrap();
    let i = r.initialize(None).unwrap();
    let keys = keystore::Keys::default();
    let repo = Repository::initialize(&i, None).unwrap();
    repo.unlock(&i, true, None, &keys, None).unwrap();
    let p = profile("first");
    let id = p["id"].as_str().unwrap();
    apply(
        &r,
        &i,
        &repo,
        json!([p]),
        json!({id:{"password":"synthetic"}}),
        |_| true,
    )
    .unwrap();
    let p = r.preview().unwrap().connections.remove(0);
    let reference = p.credential_ref.as_ref().unwrap();
    let original = i
        .read_lease(None)
        .unwrap()
        .with_reader(|r| r.bundle(reference))
        .unwrap()
        .data;
    let cipher = Cipher::from_keyset(keys.state.lock().unwrap().bytes.as_ref().unwrap()).unwrap();
    let binding = vec![
        "data-mate/credential-bundle",
        "1",
        &i.identity().root_digest,
        &i.identity().installation_id,
        &p.id,
        reference,
    ];
    let set = |bytes: &[u8]| {
        let _w = i.write_lease(None).unwrap();
        let db = rusqlite::Connection::open(t.path().join("data-mate.db")).unwrap();
        db.execute(
            "UPDATE bundles SET ciphertext=?1 WHERE reference=?2",
            rusqlite::params![bytes, reference],
        )
        .unwrap();
    };
    let plain = cipher
        .decrypt(&original, &serde_json::to_vec(&binding).unwrap())
        .unwrap();
    for n in 0..binding.len() {
        let mut aad = binding.clone();
        aad[n] = "substituted";
        set(&cipher
            .encrypt(&plain, &serde_json::to_vec(&aad).unwrap())
            .unwrap());
        assert!(credential(&r, &i, &repo, 0).is_err(), "binding {n}");
    }
    for payload in [
        r#"{"version":2,"secrets":{}}"#,
        r#"{"version":1,"secrets":{"unknown":"x"}}"#,
        r#"{"version":1,"secrets":{"password":"a","password":"b"}}"#,
    ] {
        set(&cipher
            .encrypt(payload.as_bytes(), &serde_json::to_vec(&binding).unwrap())
            .unwrap());
        assert!(credential(&r, &i, &repo, 0).is_err());
    }
    set(&original);
    {
        let _w = i.write_lease(None).unwrap();
        let db = rusqlite::Connection::open(t.path().join("data-mate.db")).unwrap();
        db.execute("UPDATE keyset SET reserved=1000000", [])
            .unwrap();
    }
    let before = r.preview().unwrap().revision;
    assert!(matches!(
        apply(
            &r,
            &i,
            &repo,
            profile_list(&r),
            json!({id:{"password":"next"}}),
            |_| true
        ),
        Err(repository::Error::Vault(
            data_mate_vault::mutation::Error::Limit
        ))
    ));
    assert_eq!(r.preview().unwrap().revision, before);
    assert_eq!(credential(&r, &i, &repo, 0).unwrap(), "synthetic");
}

#[test]
fn interrupted_key_creation_and_aggregate_ciphertext_limits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = Root::resolve(false, Some(tmp.path()), tmp.path()).unwrap();
    let installation = root.initialize(None).unwrap();
    let keys = keystore::Keys::default();
    keys.state.lock().unwrap().interrupt_creation = true;
    let repo = Repository::initialize(&installation, None).unwrap();
    assert!(repo.unlock(&installation, true, None, &keys, None).is_err());
    let metadata = || {
        installation
            .read_lease(None)
            .unwrap()
            .with_reader(|r| r.keyset())
            .unwrap()
    };
    let intent = metadata();
    assert_eq!(intent.phase, "intent");
    assert_eq!(intent.reserved, 0);
    let recovered = Repository::initialize(&installation, None).unwrap();
    assert!(
        recovered
            .unlock(&installation, false, None, &keys, None)
            .is_err()
    );
    recovered
        .unlock(&installation, true, None, &keys, None)
        .unwrap();
    assert_eq!(metadata().phase, "ready");
    assert_eq!(metadata().fingerprint, intent.fingerprint);
    let raw = "\0".repeat(128 << 10);
    let patch = json!({"password":raw,"ssh_password":raw,"ssh_private_key":raw,"ssh_key_passphrase":raw,"proxy_password":raw});
    for (n, alias) in ["first", "second", "over-limit"].into_iter().enumerate() {
        let p = profile(alias);
        let id = p["id"].as_str().unwrap();
        let mut profiles = profile_list(&root);
        profiles.as_array_mut().unwrap().push(p.clone());
        let prior = root.preview().unwrap().revision;
        let saved = apply(
            &root,
            &installation,
            &recovered,
            profiles,
            json!({id:patch}),
            |_| true,
        );
        assert_eq!(saved.is_ok(), n < 2);
        if n == 2 {
            assert_eq!(root.preview().unwrap().revision, prior)
        }
    }
    let bytes = keys.state.lock().unwrap().bytes.take().unwrap();
    let missing = Repository::initialize(&installation, None).unwrap();
    let before = metadata();
    assert!(matches!(
        missing.unlock(&installation, true, None, &keys, None),
        Err(repository::Error::Provider(provider::Error::Missing))
    ));
    assert_eq!(metadata().fingerprint, before.fingerprint);
    assert_eq!(metadata().reserved, before.reserved);
    keys.state.lock().unwrap().bytes = Some(bytes);
    missing
        .unlock(&installation, false, None, &keys, None)
        .unwrap();
}
