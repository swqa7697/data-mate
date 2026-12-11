use super::{Endpoint, Error};
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::IpAddr,
};

pub(super) fn credentials<'a>(
    proxy: &'a Value,
    secrets: &'a Value,
) -> Result<(&'a [u8], &'a [u8]), Error> {
    let user = proxy["username"].as_str().unwrap_or("");
    let pass = secrets["proxy_password"].as_str().unwrap_or("");
    if proxy["kind"] != "socks5"
        || user.len() > 255
        || pass.len() > 255
        || (user.is_empty() && !pass.is_empty())
    {
        return Err(Error::Configuration);
    }
    Ok((user.as_bytes(), pass.as_bytes()))
}
pub(super) fn forward(
    stream: &mut (impl Read + Write),
    target: Endpoint<'_>,
    (user, pass): (&[u8], &[u8]),
) -> Result<(), Error> {
    let offer: &[u8] = if user.is_empty() {
        &[5, 1, 0]
    } else {
        &[5, 2, 0, 2]
    };
    stream.write_all(offer)?;
    let mut selection = [0; 2];
    stream.read_exact(&mut selection)?;
    match selection {
        [5, 0] => {}
        [5, 2] if !user.is_empty() => {
            stream.write_all(&[1, user.len() as u8])?;
            stream.write_all(user)?;
            stream.write_all(&[pass.len() as u8])?;
            stream.write_all(pass)?;
            stream.read_exact(&mut selection)?;
            if selection != [1, 0] {
                return Err(Error::Connection);
            }
        }
        _ => return Err(Error::Connection),
    }
    let mut request = vec![5, 1, 0];
    match target.host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            request.push(1);
            request.extend(ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            request.push(4);
            request.extend(ip.octets());
        }
        Err(_) => {
            request.extend([3, target.host.len() as u8]);
            request.extend(target.host.as_bytes());
        }
    }
    request.extend(target.port.to_be_bytes());
    stream.write_all(&request)?;
    let mut reply = [0; 4];
    stream.read_exact(&mut reply)?;
    if reply[..3] != [5, 0, 0] {
        return Err(Error::Connection);
    }
    let size = match reply[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0];
            stream.read_exact(&mut len)?;
            usize::from(len[0])
        }
        _ => return Err(Error::Connection),
    };
    stream.read_exact(&mut [0; 257][..size + 2])?;
    Ok(())
}
