use super::{Error, Route, TIMEOUT, bounded};
use native_tls::{Certificate, Protocol, TlsConnector};
use serde_json::Value;
use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, time::Instant};

pub(super) fn secure(route: Route, profile: &Value) -> Result<Route, Error> {
    let tls = &profile["transport"]["tls"];
    let path = tls["ca_file"].as_str().unwrap_or("");
    if tls["mode"] == "disabled" && path.is_empty() {
        return Ok(route);
    }
    if tls["mode"] != "verify-full" {
        return Err(Error::Configuration);
    }
    let mut builder = TlsConnector::builder();
    builder.min_protocol_version(Some(Protocol::Tlsv12));
    if !path.is_empty() {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| Error::Configuration)?;
        let metadata = file.metadata().map_err(|_| Error::Configuration)?;
        if !metadata.is_file() || metadata.len() > 1 << 20 {
            return Err(Error::Configuration);
        }
        let mut bytes = Vec::new();
        file.take((1 << 20) + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Configuration)?;
        if bytes.len() > 1 << 20 {
            return Err(Error::Configuration);
        }
        let certs = Certificate::stack_from_pem(&bytes).map_err(|_| Error::Configuration)?;
        if certs.is_empty() {
            return Err(Error::Configuration);
        }
        builder.disable_built_in_roots(true);
        for cert in certs {
            builder.add_root_certificate(cert);
        }
    }
    let connector = builder.build().map_err(|_| Error::Configuration)?;
    let host = profile["connection"]["host"]
        .as_str()
        .ok_or(Error::Configuration)?;
    let socket = route.socket.try_clone()?;
    let stream = bounded(&socket, Instant::now() + TIMEOUT, || {
        connector
            .connect(host, route)
            .map_err(|_| Error::Connection)
    })?;
    Ok(Route {
        socket,
        stream: Box::new(stream),
    })
}
