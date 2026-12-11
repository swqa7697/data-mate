//! Exercise the session on its wire. A blocked database call returns on cancellation.
use super::*;
use serde_json::{Value, json, value::RawValue};
use std::{
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::mpsc,
    thread,
    time::Duration,
};

struct Database(mpsc::Sender<()>);
impl Backend for Database {
    fn call(&self, name: &str, _: &RawValue, fd: BorrowedFd<'_>) -> Result<Box<RawValue>, i32> {
        if name == "list_connections" {
            panic!("synthetic-private-value");
        }
        if name == "query" {
            self.0.send(()).unwrap();
            let mut p = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            assert!(
                unsafe { libc::poll(&mut p, 1, 10_000) } > 0,
                "request did not receive cancellation"
            );
            return Err(-32800);
        }
        Ok(serde_json::value::to_raw_value(
            &json!({"content":[{"type":"text","text":"{}"}],"structuredContent":{}}),
        )
        .unwrap())
    }
}
struct Client(BufReader<UnixStream>);
impl Client {
    fn send(&mut self, id: Value, method: &str, params: Value) {
        let mut msg = json!({"jsonrpc":"2.0","method":method,"params":params});
        if !id.is_null() {
            msg["id"] = id
        }
        writeln!(self.0.get_mut(), "{msg}").unwrap();
    }
    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}
#[test]
fn malformed_requests_and_cancellation_preserve_the_session() {
    let (client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut c = Client(BufReader::new(client));
    let (cancel, stop) = io::pipe().unwrap();
    let (entered, ready) = mpsc::channel();
    thread::scope(|scope| {
        let worker = scope.spawn(move || serve(server, &Database(entered), "test", cancel.as_fd()));
        c.send(json!(0), "tools/list", json!({}));
        assert_eq!(c.read()["error"]["code"], -32600);
        c.send(json!(1),"initialize",json!({"clientInfo":{"name":"fixture","version":"1"},"capabilities":{},"protocolVersion":"2025-11-25"}));
        assert_eq!(c.read()["result"]["protocolVersion"], "2025-11-25");
        c.send(Value::Null, "notifications/initialized", json!({}));
        c.send(json!(2), "tools/list", json!({}));
        let reply = c.read();
        let tools = reply["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 13);
        assert!(
            tools
                .iter()
                .all(|t| t["annotations"]["readOnlyHint"] == true
                    && t["inputSchema"]["additionalProperties"] == false)
        );
        for (line, code) in [
            (
                r#"{"id":"x","id":2,"jsonrpc":"2.0","method":"ping"}"#,
                -32600,
            ),
            ("{", -32700),
        ] {
            writeln!(c.0.get_mut(), "{line}").unwrap();
            assert_eq!(c.read()["error"]["code"], code);
        }
        c.send(json!(9),"tools/call",json!({"name":"query","arguments":{"connection":"test","sql":"select 1","password":"private-test-string"}}));
        let bad = c.read();
        assert!(bad["error"].is_object());
        assert!(!bad.to_string().contains("private-test-string"));
        c.send(
            json!(8),
            "tools/call",
            json!({"name":"list_connections","arguments":{}}),
        );
        let error = c.read();
        assert_eq!(
            error["result"]["structuredContent"]["error"]["code"],
            "SERVICE_UNAVAILABLE"
        );
        assert!(!error.to_string().contains("synthetic-private-value"));
        let args = json!({"name":"query","arguments":{"connection":"test","sql":"select 1"}});
        for id in [json!(9007199254740993_i64), json!("9007199254740993")] {
            c.send(id, "tools/call", args.clone());
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        for id in [json!("9007199254740993"), json!(9007199254740993_i64)] {
            c.send(
                Value::Null,
                "notifications/cancelled",
                json!({"requestId":id}),
            );
            assert_eq!(c.read()["id"], id);
        }
        c.send(json!(9), "ping", json!({}));
        assert_eq!(c.read()["result"], json!({}));
        for id in 10..26 {
            c.send(json!(id), "tools/call", args.clone());
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        c.send(json!(30), "tools/call", args.clone());
        assert_eq!(
            c.read()["result"]["structuredContent"]["error"]["code"],
            "RESOURCE_LIMIT"
        );
        c.send(json!(31), "ping", json!({}));
        assert_eq!(c.read()["error"]["code"], -32000);
        c.send(json!(10), "tools/call", args);
        c.send(
            Value::Null,
            "notifications/cancelled",
            json!({"requestId":10}),
        );
        assert_eq!(c.read()["id"], 10);
        assert!(ready.try_recv().is_err());
        drop(stop);
        let _ = worker.join().unwrap();
    });
}
