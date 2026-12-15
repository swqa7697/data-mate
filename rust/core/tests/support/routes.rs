//! Loopback SSH and SOCKS5 peers forward only to the fixture port checked by support::fixture.
use super::support;
use russh::{
    Channel, keys,
    server::{self, Auth, Msg},
};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

fn permitted(host: &str, requested: u32, owned: u16) -> bool {
    requested == u32::from(owned) && matches!(host, "localhost" | "127.0.0.1" | "database.invalid")
}
struct Ssh {
    pass: bool,
    public: keys::PublicKey,
    port: u16,
}
impl server::Handler for Ssh {
    type Error = russh::Error;
    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(
            if self.pass && user == "fixture" && password == "synthetic-route-secret" {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
    }
    async fn auth_publickey(
        &mut self,
        user: &str,
        key: server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(
            if !self.pass
                && user == "fixture"
                && key.public_key.key_data() == self.public.key_data()
            {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
    }
    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _origin: &str,
        _source: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if permitted(host, port, self.port) {
            let mut db = TcpStream::connect(("127.0.0.1", self.port)).await?;
            reply.accept().await;
            tokio::spawn(async move {
                let mut stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut db).await;
            });
        }
        Ok(())
    }
}
async fn field(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let n = stream.read_u8().await?;
    let mut value = vec![0; n as usize];
    stream.read_exact(&mut value).await?;
    Ok(value)
}
async fn socks(mut client: TcpStream, auth: bool, port: u16) -> io::Result<()> {
    if client.read_u8().await? != 5 {
        return Ok(());
    }
    let offered = field(&mut client).await?;
    let method = if auth { 2 } else { 0 };
    if !offered.contains(&method) {
        return Ok(());
    }
    client.write_all(&[5, method]).await?;
    if auth {
        let version = client.read_u8().await?;
        let user = field(&mut client).await?;
        let pass = field(&mut client).await?;
        if version != 1 || user != b"fixture" || pass != b"synthetic-route-secret" {
            client.write_all(&[1, 1]).await?;
            return Ok(());
        }
        client.write_all(&[1, 0]).await?;
    }
    let mut header = [0; 4];
    client.read_exact(&mut header).await?;
    if header[..3] != [5, 1, 0] {
        return Ok(());
    }
    let host = match header[3] {
        1 => {
            let mut ip = [0; 4];
            client.read_exact(&mut ip).await?;
            std::net::Ipv4Addr::from(ip).to_string()
        }
        3 => String::from_utf8(field(&mut client).await?).unwrap_or_default(),
        _ => return Ok(()),
    };
    if !permitted(&host, u32::from(client.read_u16().await?), port) {
        return Ok(());
    }
    let mut db = TcpStream::connect(("127.0.0.1", port)).await?;
    client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
    tokio::io::copy_bidirectional(&mut client, &mut db).await?;
    Ok(())
}

struct Peer {
    port: u16,
    active: Arc<AtomicUsize>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}
impl Peer {
    fn start(
        kind: &'static str,
        target: u16,
        host: keys::PrivateKey,
        user: keys::PublicKey,
    ) -> Self {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stop, mut done) = tokio::sync::oneshot::channel();
        let active = Arc::new(AtomicUsize::default());
        let count = active.clone();
        let join = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let listener = TcpListener::from_std(listener).unwrap();
                    let config = Arc::new(server::Config {
                        keys: vec![host],
                        auth_rejection_time: Duration::ZERO,
                        ..Default::default()
                    });
                    loop {
                        let (stream, _) =
                            tokio::select! { _=&mut done=>break,r=listener.accept()=>r.unwrap() };
                        let user = user.clone();
                        let cfg = config.clone();
                        let active = count.clone();
                        active.fetch_add(1, Ordering::SeqCst);
                        tokio::spawn(async move {
                            if kind.starts_with("ssh") {
                                if let Ok(session) = server::run_stream(
                                    cfg,
                                    stream,
                                    Ssh {
                                        pass: kind == "ssh-password",
                                        public: user,
                                        port: target,
                                    },
                                )
                                .await
                                {
                                    let _ = session.await;
                                }
                            } else {
                                let _ = socks(stream, kind == "socks-auth", target).await;
                            }
                            active.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                });
        });
        Self {
            port,
            active,
            stop: Some(stop),
            join: Some(join),
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.stop.take().unwrap().send(());
        self.join.take().unwrap().join().unwrap();
    }
}

pub fn exercise(
    pool: &support::Database,
    m: &Value,
    p: &Value,
    s: &Value,
    tool: &str,
    args: &Value,
    rejected: Option<(&str, Value, &str)>,
) {
    let temp = tempfile::tempdir().unwrap();
    let keygen = |name: &str, pass: &str| {
        let path = temp.path().join(name);
        assert!(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", pass, "-f"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        path
    };
    let host = keygen("host", "");
    let identity = keygen("client", "fixture-passphrase");
    let host_key = keys::load_secret_key(&host, None).unwrap();
    let public =
        keys::PublicKey::from_openssh(&fs::read_to_string(identity.with_extension("pub")).unwrap())
            .unwrap();
    let root = Path::new(m["root"].as_str().unwrap());
    let target = u16::try_from(m["port"].as_u64().unwrap()).unwrap();
    let tls = matches!(p["driver"].as_str(), Some("mysql" | "mariadb" | "postgres"));
    for kind in ["ssh-password", "ssh-key", "socks-auth", "socks-none"] {
        let peer = Peer::start(kind, target, host_key.clone(), public.clone());
        let mut profile = p.clone();
        let mut secrets = s.clone();
        let mut hosts = String::new();
        let port = peer.port;
        if kind.starts_with("ssh") {
            let auth = if kind == "ssh-key" { "key" } else { "password" };
            profile["transport"]["ssh"] =
                json!({"host":"127.0.0.1","port":port,"user":"fixture","auth":auth});
            if auth == "key" {
                secrets["ssh_private_key"] = fs::read_to_string(&identity).unwrap().into();
                secrets["ssh_key_passphrase"] = "fixture-passphrase".into();
            } else {
                secrets["ssh_password"] = "synthetic-route-secret".into();
            }
            let key = host_key.public_key().to_openssh().unwrap();
            let key = key.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
            hosts = format!("[127.0.0.1]:{port} {key}\n");
            if kind == "ssh-password" && p["driver"] == "mysql" {
                // A write flush must preserve incoming data, including TLS tickets.
                // Split the server greeting to exercise an unread SSH packet tail.
                use std::io::{Read, Write};
                let mut route =
                    data_mate_transport::Route::connect(&profile, &secrets, hosts.as_bytes())
                        .unwrap();
                route.read_exact(&mut [0; 4]).unwrap();
                route.flush().unwrap();
                let mut protocol = [0];
                route.read_exact(&mut protocol).unwrap();
                assert_eq!(protocol, [10]);
            }
        } else {
            profile["transport"]["proxy"] = json!({"kind":"socks5","host":"127.0.0.1","port":port});
            if kind == "socks-auth" {
                profile["transport"]["proxy"]["username"] = "fixture".into();
                secrets["proxy_password"] = "synthetic-route-secret".into();
            }
        }
        let run = |p: &Value, s: &Value, h: &str, t: &str, a: &Value| {
            pool.0
                .execute_json(p, s, h.as_bytes(), "fixture-revision", t, a)
        };
        for mode in if tls {
            &["disabled", "verify-full"][..]
        } else {
            &["disabled"]
        } {
            profile["transport"]["tls"] = json!({"mode":mode});
            if *mode == "verify-full" {
                profile["transport"]["tls"]["ca_file"] = json!(root.join("ca.crt"));
                profile["connection"]["host"] = "localhost".into();
            }
            let bytes = run(&profile, &secrets, &hosts, tool, args)
                .unwrap_or_else(|e| panic!("{kind}/{mode}: {e}"));
            if tool == "query" {
                let r: Value = serde_json::from_slice(&bytes).unwrap();
                assert!(r["rows"][0][0] == 3 || r["rows"][0][0] == "3");
            }
            if let Some((tool, args, code)) = &rejected {
                assert_eq!(
                    run(&profile, &secrets, &hosts, tool, args).unwrap_err(),
                    *code
                );
            }
        }
        if tls {
            let mut bad = profile.clone();
            bad["connection"]["host"] = "database.invalid".into();
            assert_eq!(
                run(&bad, &secrets, &hosts, "test", &json!({})).unwrap_err(),
                "CONNECT_FAILED"
            );
            let mut bad = profile.clone();
            bad["transport"]["tls"]["ca_file"] = json!(root.join("bad.crt"));
            assert_eq!(
                run(&bad, &secrets, &hosts, "test", &json!({})).unwrap_err(),
                "CONNECT_FAILED"
            );
        }
        if matches!(kind, "ssh-password" | "socks-auth") {
            let mut wrong = secrets.clone();
            wrong[if kind == "ssh-password" {
                "ssh_password"
            } else {
                "proxy_password"
            }] = "synthetic-invalid".into();
            assert_eq!(
                run(&profile, &wrong, &hosts, "test", &json!({})).unwrap_err(),
                "CONNECT_FAILED"
            );
            if kind == "ssh-password" {
                assert_eq!(
                    run(&profile, &secrets, "", "test", &json!({})).unwrap_err(),
                    "CONNECT_FAILED"
                );
            }
        }
        if profile["driver"] == "postgres" {
            let operation = data_mate_core::pool::Operation::default();
            std::thread::scope(|scope| {
                let sleep = scope.spawn(|| {
                    pool.0.execute_controlled(
                        &operation,
                        &profile,
                        &secrets,
                        hosts.as_bytes(),
                        "fixture-revision",
                        "query",
                        &json!({"sql":"SELECT /* fixture route */ pg_catalog.pg_sleep(20)"}),
                    )
                });
                let active = || {
                    let raw=run(&profile,&secrets,&hosts,"query",&json!({"sql":"SELECT EXISTS(SELECT FROM pg_catalog.pg_stat_activity WHERE query LIKE 'SELECT /* fixture route */%' AND state='active')"})).unwrap();
                    serde_json::from_slice::<Value>(&raw).unwrap()["rows"][0][0] == true
                };
                let until = Instant::now() + Duration::from_secs(4);
                while !active() {
                    assert!(Instant::now() < until);
                }
                operation.cancel();
                assert_eq!(sleep.join().unwrap().unwrap_err().failure.code, "CANCELLED");
                while active() {
                    assert!(Instant::now() < until);
                }
            });
        }
        run(&profile, &secrets, &hosts, tool, args).unwrap();
        pool.0.invalidate(profile["id"].as_str().unwrap());
        let end = Instant::now() + Duration::from_secs(3);
        while peer.active.load(Ordering::SeqCst) > 0 {
            assert!(Instant::now() < end, "{kind} remained open");
            std::thread::yield_now();
        }
    }
}
