//! A minimal SOCKS5 client (RFC 1928, user/password auth of RFC 1929): CONNECT by domain name,
//! so the proxy resolves the host as the user's network would.

use gogosql_abstractions::connection_options::ProxyOptions;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub async fn connect(proxy: &ProxyOptions, host: &str, port: u16) -> Result<TcpStream, String> {
    let err = |what: &str| format!("SOCKS proxy {}:{}: {what}", proxy.host, proxy.port);
    let mut s = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|e| err(&e.to_string()))?;
    let with_auth = !proxy.user.is_empty();
    let greeting: &[u8] = if with_auth { &[5, 2, 0, 2] } else { &[5, 1, 0] };
    s.write_all(greeting)
        .await
        .map_err(|e| err(&e.to_string()))?;
    let mut reply = [0u8; 2];
    s.read_exact(&mut reply)
        .await
        .map_err(|e| err(&e.to_string()))?;
    if reply[0] != 5 {
        return Err(err("not a SOCKS5 proxy"));
    }
    match reply[1] {
        0 => {}
        2 if with_auth => {
            let (u, p) = (proxy.user.as_bytes(), proxy.password.as_bytes());
            if u.len() > 255 || p.len() > 255 {
                return Err(err("user or password too long"));
            }
            let mut msg = vec![1, u.len() as u8];
            msg.extend_from_slice(u);
            msg.push(p.len() as u8);
            msg.extend_from_slice(p);
            s.write_all(&msg).await.map_err(|e| err(&e.to_string()))?;
            let mut r = [0u8; 2];
            s.read_exact(&mut r)
                .await
                .map_err(|e| err(&e.to_string()))?;
            if r[1] != 0 {
                return Err(err("authentication refused"));
            }
        }
        _ => return Err(err("no acceptable authentication method")),
    }
    if host.len() > 255 {
        return Err(err("host name too long"));
    }
    let mut msg = vec![5, 1, 0, 3, host.len() as u8];
    msg.extend_from_slice(host.as_bytes());
    msg.extend_from_slice(&port.to_be_bytes());
    s.write_all(&msg).await.map_err(|e| err(&e.to_string()))?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head)
        .await
        .map_err(|e| err(&e.to_string()))?;
    if head[1] != 0 {
        return Err(err(&format!(
            "the proxy refused {host}:{port} (code {})",
            head[1]
        )));
    }
    let skip = match head[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len)
                .await
                .map_err(|e| err(&e.to_string()))?;
            len[0] as usize
        }
        _ => return Err(err("bad reply")),
    };
    let mut rest = vec![0u8; skip + 2];
    s.read_exact(&mut rest)
        .await
        .map_err(|e| err(&e.to_string()))?;
    Ok(s)
}
