//! A minimal SOCKS5 client (RFC 1928, user/password auth of RFC 1929): CONNECT by domain name,
//! so the proxy resolves the host as the user's network would; IP literals go as addresses.

use gogosql_abstractions::connection_options::ProxyOptions;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub async fn connect(proxy: &ProxyOptions, host: &str, port: u16) -> Result<TcpStream, String> {
    let err = |what: &str| format!("SOCKS proxy {}:{}: {what}", proxy.host, proxy.port);
    // Checked before connecting: a password without a user would otherwise be dropped (RFC 1929
    // sends both or nothing), and an empty host is a request no proxy can serve.
    if proxy.user.is_empty() && !proxy.password.is_empty() {
        return Err(err("a password is set without a user name"));
    }
    if host.trim().is_empty() {
        return Err(err("no target host was given"));
    }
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
            // RFC 1929: the sub-negotiation answers with its version, 1.
            if r[0] != 1 {
                return Err(err("bad reply"));
            }
            if r[1] != 0 {
                return Err(err("authentication refused"));
            }
        }
        _ => return Err(err("no acceptable authentication method")),
    }
    let msg = connect_request(host, port).ok_or_else(|| err("host name too long"))?;
    s.write_all(&msg).await.map_err(|e| err(&e.to_string()))?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head)
        .await
        .map_err(|e| err(&e.to_string()))?;
    if head[0] != 5 {
        return Err(err("bad reply"));
    }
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

/// The CONNECT request: an IPv4 or IPv6 literal as an address (ATYP 1 or 4), since strict proxies
/// refuse literals sent as names; anything else as a domain name (ATYP 3). `None` when a name is
/// longer than the protocol allows.
fn connect_request(host: &str, port: u16) -> Option<Vec<u8>> {
    let literal = host.trim_start_matches('[').trim_end_matches(']');
    let mut msg = vec![5, 1, 0];
    match literal.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            msg.push(1);
            msg.extend_from_slice(&ip.octets());
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            msg.push(4);
            msg.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            let len = u8::try_from(host.len()).ok()?;
            msg.extend_from_slice(&[3, len]);
            msg.extend_from_slice(host.as_bytes());
        }
    }
    msg.extend_from_slice(&port.to_be_bytes());
    Some(msg)
}

#[cfg(test)]
mod tests {
    use super::{connect, connect_request};
    use gogosql_abstractions::connection_options::ProxyOptions;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A peer answering the greeting correctly and the CONNECT with `reply`.
    async fn refused_with(reply: [u8; 4]) -> Result<(), String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 3];
            s.read_exact(&mut greeting).await.unwrap();
            s.write_all(&[5, 0]).await.unwrap();
            let mut request = [0u8; 10];
            s.read_exact(&mut request).await.unwrap();
            s.write_all(&reply).await.unwrap();
            s.write_all(&[0; 6]).await.unwrap();
        });
        let proxy = ProxyOptions {
            host: "127.0.0.1".into(),
            port,
            user: String::new(),
            password: String::new(),
        };
        connect(&proxy, "10.0.0.5", 1).await.map(|_| ())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_reply_of_another_protocol_version_is_refused() {
        let err = refused_with([4, 0, 0, 1]).await.unwrap_err();
        assert!(err.contains("bad reply"), "{err}");
        assert!(refused_with([5, 0, 0, 1]).await.is_ok());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_password_without_a_user_or_an_empty_host_is_refused_before_connecting() {
        // Port 9 on a closed address: the checks come first, so nothing is dialled.
        let mut proxy = ProxyOptions {
            host: "127.0.0.1".into(),
            port: 9,
            user: String::new(),
            password: "secret".into(),
        };
        let err = connect(&proxy, "db", 1).await.unwrap_err();
        assert!(err.contains("without a user"), "{err}");
        proxy.password.clear();
        let err = connect(&proxy, " ", 1).await.unwrap_err();
        assert!(err.contains("no target host"), "{err}");
    }

    #[test]
    fn ip_literals_are_sent_as_addresses() {
        assert_eq!(
            connect_request("10.0.0.5", 5432).unwrap(),
            vec![5, 1, 0, 1, 10, 0, 0, 5, 0x15, 0x38]
        );
        let v6 = connect_request("[::1]", 1).unwrap();
        assert_eq!(v6[3], 4);
        assert_eq!(v6.len(), 4 + 16 + 2);
        let name = connect_request("db", 1).unwrap();
        assert_eq!(name, vec![5, 1, 0, 3, 2, b'd', b'b', 0, 1]);
        assert!(connect_request(&"x".repeat(256), 1).is_none());
    }
}
