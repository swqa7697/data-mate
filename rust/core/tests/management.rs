//! The listener authenticates the socket before this private protocol starts.
use data_mate_core::{
    management::{Diagnostics, serve},
    pool::{Admission, Registry},
};
use data_mate_storage::Root;
use data_mate_vault::repository::Repository;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    sync::{Arc, atomic::AtomicBool, mpsc},
    thread,
    time::Duration,
};

fn send(mut socket: &UnixStream, v: &Value) {
    let raw = serde_json::to_vec(v).unwrap();
    socket.write_all(&(raw.len() as u32).to_be_bytes()).unwrap();
    socket.write_all(&raw).unwrap();
}
fn receive(mut socket: &UnixStream) -> Value {
    let mut hdr = [0; 4];
    socket.read_exact(&mut hdr).unwrap();
    let mut body = vec![0; u32::from_be_bytes(hdr) as usize];
    socket.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}
#[test]
fn private_management_admission_and_cancellation() {
    let tmp = tempfile::tempdir().unwrap();
    let r = Root::resolve(false, Some(tmp.path()), tmp.path()).unwrap();
    let i = r.initialize(None).unwrap();
    let repo = Repository::initialize(&i, None).unwrap();
    let registry = Registry::new(Duration::from_secs(30)).unwrap();
    let gate = Arc::new(Admission::default());
    let shared = Diagnostics::default();
    let enabled = AtomicBool::new(false);
    let (cancel, _keep) = std::io::pipe().unwrap();
    thread::scope(|scope| {
        let (enter, wait) = mpsc::channel();
        let mut clients = vec![];
        for n in 0..5 {
            let (server, client) = UnixStream::pair().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let (i, repo, reg, gate, shared, enabled, fd) = (
                &i,
                &repo,
                &registry,
                &gate,
                &shared,
                &enabled,
                cancel.as_fd(),
            );
            let enter = enter.clone();
            scope.spawn(move || {
                serve(
                    &server,
                    i,
                    repo,
                    reg,
                    gate,
                    shared,
                    fd,
                    enabled,
                    |_, stop| {
                        enter.send(()).unwrap();
                        let mut poll = libc::pollfd {
                            fd: stop.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        assert_eq!(unsafe { libc::poll(&mut poll, 1, 5000) }, 1);
                        Err("context canceled")
                    },
                )
                .unwrap();
            });
            send(&client, &json!({"operation":"enable"}));
            if n < 4 {
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                clients.push(client)
            } else {
                assert_eq!(
                    receive(&client)["reply"]["error"],
                    "service unavailable; run mcp start"
                );
            }
        }
        // A malformed unsolicited answer cancels an active enable request.
        send(&clients[0], &json!({"id":"never-issued","cancel":true}));
        assert_eq!(receive(&clients[0])["reply"]["error"], "context canceled");
        drop(clients);
    });
    assert!(r.preview().unwrap().connections.is_empty());
}
