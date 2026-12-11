//! Download all assets from one release and authenticate the candidate before execution.
use super::{checksums, metadata, select};
use reqwest::{Client, Url, redirect::Policy};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::Write,
    os::{
        fd::{AsRawFd, BorrowedFd, IntoRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::PathBuf,
    process::Command,
    time::Duration,
};
use tempfile::TempDir;
use tokio::io::unix::AsyncFd;

const REPOSITORY: &str = "swqa7697/data-mate";
const FAILED: &str = "release verification failed; installation preserved";
pub struct Candidate {
    pub path: PathBuf,
    _directory: TempDir,
}
fn safe(url: &Url) -> bool {
    url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}
async fn download(
    client: &Client,
    url: String,
    mut limit: usize,
    out: &mut impl Write,
) -> Option<String> {
    let mut r = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .ok()?;
    if r.status() != 200
        || r.content_length().is_some_and(|n| n > limit as u64)
        || r.headers()
            .iter()
            .map(|(k, v)| k.as_str().len() + v.as_bytes().len() + 4)
            .sum::<usize>()
            > 65536
    {
        return None;
    }
    let mut hash = Sha256::new();
    while let Some(b) = r.chunk().await.ok()? {
        limit = limit.checked_sub(b.len())?;
        out.write_all(&b).ok()?;
        hash.update(&b);
    }
    Some(format!("{:x}", hash.finalize()))
}
fn client() -> reqwest::ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 || !safe(attempt.url()) {
                attempt.error("invalid release redirect")
            } else {
                attempt.follow()
            }
        }))
        .user_agent("data-mate")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
}
async fn acquire(current: &str, cancel: i32) -> Option<Candidate> {
    let client = client().build().ok()?;
    let (platform, meta, sums) = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        (
            "linux_amd64",
            "release_linux_amd64.txt",
            "SHA256SUMS_linux_amd64",
        )
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        ("darwin_arm64", "release.txt", "SHA256SUMS")
    } else {
        return None;
    };
    let mut api = vec![];
    download(
        &client,
        format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"),
        1 << 20,
        &mut api,
    )
    .await?;
    let version = select(&api, current.as_bytes(), platform, REPOSITORY)?;
    let base = format!("https://github.com/{REPOSITORY}/releases/download/v{version}/");
    let mut raw = vec![];
    let meta_hash = download(&client, format!("{base}{meta}"), 4096, &mut raw).await?;
    let m = metadata(std::str::from_utf8(&raw).ok()?)?;
    if m["version"] != version || m["platform"] != platform {
        return None;
    }
    raw.clear();
    download(&client, format!("{base}{sums}"), 65536, &mut raw).await?;
    let hashes = checksums(std::str::from_utf8(&raw).ok()?, platform)?;
    if hashes[meta] != meta_hash {
        return None;
    }
    let dir = tempfile::Builder::new()
        .prefix("data-mate-download-")
        .tempdir()
        .ok()?;
    let path = dir.path().join("data-mate");
    let binary = format!("data-mate_{platform}");
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(&path)
        .ok()?;
    let hash = download(
        &client,
        format!("{base}{binary}"),
        crate::installation::MAX_BINARY as usize,
        &mut file,
    )
    .await?;
    file.sync_all().ok()?;
    if unsafe { libc::close(file.into_raw_fd()) } != 0 {
        return None;
    }
    if hashes[&binary] != hash {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let sig = format!("{binary}.sig");
        let mut b = Vec::new();
        let hash = download(&client, format!("{base}{sig}"), 4096, &mut b).await?;
        if hashes[&sig] != hash {
            return None;
        }
        std::fs::write(dir.path().join("data-mate.sig"), b).ok()?;
    }
    if !publisher(&path, cancel) {
        return None;
    }
    let mut c = Command::new(&path);
    c.arg("__release-metadata");
    let b = run(c, cancel)?;
    if b.len() > 4096 {
        return None;
    }
    crate::json::validate(&b, 64).ok()?;
    if serde_json::from_slice::<serde_json::Value>(&b).ok()? != m {
        return None;
    }
    Some(Candidate {
        path,
        _directory: dir,
    })
}
pub(super) fn publisher(path: &std::path::Path, _cancel: i32) -> bool {
    #[cfg(target_os = "linux")]
    {
        if !crate::installation::signature(
            path,
            include_bytes!("../../../../internal/distribution/linux-public.pem"),
        ) {
            return false;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = Command::new("/usr/bin/codesign");
        c.args(["--verify","--strict","-R",r#"=anchor apple generic and identifier "io.github.swqa7697.data-mate" and certificate leaf[subject.OU] = "JDNRPL924Q" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"#]).arg(path);
        if run(c, _cancel).is_none() {
            return false;
        }
    }
    true
}
pub(super) fn run(mut c: Command, cancel: i32) -> Option<Vec<u8>> {
    c.env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LC_ALL", "C");
    let mut out = Vec::new();
    crate::process::run(c, cancel, Duration::from_secs(45), 65536, &mut out)
        .ok()?
        .success()
        .then_some(out)
}
pub fn latest(current: &str, cancel: BorrowedFd<'_>) -> Result<Candidate, &'static str> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| FAILED)?;
    rt.block_on(async{
        let fd=unsafe{AsyncFd::register(cancel)}.map_err(|_|FAILED)?;
        tokio::select!{ biased; _=fd.readable()=>Err("cancelled"), result=acquire(current,cancel.as_raw_fd())=>result.ok_or(FAILED)}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader},
        process::{Child, Stdio},
    };
    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    #[test]
    fn redirects_and_limits_on_a_private_https_origin() {
        let dir = tempfile::tempdir().unwrap();
        let cert = dir.path().join("ca.pem");
        let key = dir.path().join("server.key");
        let config = dir.path().join("openssl.cnf");
        fs::write(&config,"[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=localhost\n[ext]\nbasicConstraints=critical,CA:TRUE\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n").unwrap();
        assert!(
            Command::new("openssl")
                .args([
                    "req", "-new", "-x509", "-newkey", "rsa:2048", "-sha256", "-nodes", "-days",
                    "1", "-config"
                ])
                .arg(config)
                .arg("-keyout")
                .arg(&key)
                .arg("-out")
                .arg(&cert)
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        let src = r#"import http.server,ssl,sys,socket
socket.getfqdn=lambda name: "localhost"
class Server(http.server.BaseHTTPRequestHandler):
 def log_message(self,*a): pass
 def do_GET(self):
  if self.path=="/asset":
   self.send_response(200);self.end_headers();self.wfile.write(b"fixture")
  else:
   self.send_response(302);self.send_header("Location","http://invalid.local/" if self.path=="/downgrade" else "/loop" if self.path=="/loop" else "/asset");self.end_headers()
server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Server)
ctx=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER);ctx.load_cert_chain(sys.argv[1],sys.argv[2]);server.socket=ctx.wrap_socket(server.socket,server_side=True);print(server.server_port,flush=True);server.serve_forever()
"#;
        let mut server = Server(
            Command::new("python3")
                .args(["-c", src])
                .arg(&cert)
                .arg(&key)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut port = String::new();
        BufReader::new(server.0.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        let url = format!("https://127.0.0.1:{}", port.trim().parse::<u16>().unwrap());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let client = client()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .add_root_certificate(
                    reqwest::Certificate::from_pem(&fs::read(cert).unwrap()).unwrap(),
                )
                .build()
                .unwrap();
            let mut body = vec![];
            assert!(
                download(&client, format!("{url}/redirect"), 7, &mut body)
                    .await
                    .is_some()
            );
            assert_eq!(body, b"fixture");
            for (path, limit) in [("asset", 6), ("downgrade", 7), ("loop", 7)] {
                assert!(
                    download(&client, format!("{url}/{path}"), limit, &mut vec![])
                        .await
                        .is_none()
                );
            }
        });
    }
}
