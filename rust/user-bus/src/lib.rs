//! Authenticated local user bus shared by the service manager and keyring.
#![cfg(target_os = "linux")]
use std::{
    io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixStream,
    },
    time::Duration,
};
use zbus::{AuthMechanism, Connection, connection::Builder};
pub async fn connect(socket: Option<UnixStream>) -> io::Result<Connection> {
    let uid = unsafe { libc::geteuid() };
    let stream = if let Some(s) = socket {
        s.set_nonblocking(true)?;
        tokio::net::UnixStream::from_std(s)?
    } else {
        let path = format!("/run/user/{uid}/bus");
        let m = std::fs::symlink_metadata(&path)?;
        if !m.file_type().is_socket() || m.uid() != uid {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        tokio::net::UnixStream::connect(path).await?
    };
    if stream.peer_cred()?.uid() != uid {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Builder::unix_stream(stream)
        .auth_mechanism(AuthMechanism::External)
        .method_timeout(Duration::from_secs(30))
        .build()
        .await
        .map_err(io::Error::other)
}
