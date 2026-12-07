//! Reads the few `~/.ssh/config` keywords a tunnel needs: HostName, Port, User, IdentityFile and
//! ProxyJump. As OpenSSH does, the first value found for a keyword wins.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostConfig {
    pub host_name: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub identity_files: Vec<String>,
    pub proxy_jump: Option<String>,
}

/// The configuration of `alias` from the user's `~/.ssh/config`, when the file exists.
pub fn lookup(alias: &str) -> Option<HostConfig> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let text =
        std::fs::read_to_string(std::path::Path::new(&home).join(".ssh").join("config")).ok()?;
    let found = parse(&text, alias);
    (found != HostConfig::default()).then_some(found)
}

fn matches(pattern: &str, host: &str) -> bool {
    fn go(p: &[u8], h: &[u8]) -> bool {
        match (p.first(), h.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], h) || (!h.is_empty() && go(p, &h[1..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &h[1..]),
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => go(&p[1..], &h[1..]),
            _ => false,
        }
    }
    go(pattern.as_bytes(), host.as_bytes())
}

pub fn parse(text: &str, alias: &str) -> HostConfig {
    let mut out = HostConfig::default();
    let mut active = true;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once(|c: char| c.is_whitespace() || c == '=') {
            Some((k, v)) => (
                k.to_ascii_lowercase(),
                v.trim().trim_start_matches('=').trim(),
            ),
            None => continue,
        };
        let value = value.trim_matches('"').to_string();
        match key.as_str() {
            "host" => {
                let mut positive = false;
                let mut negative = false;
                for pattern in value.split_whitespace() {
                    if let Some(neg) = pattern.strip_prefix('!') {
                        negative |= matches(neg, alias);
                    } else {
                        positive |= matches(pattern, alias);
                    }
                }
                active = positive && !negative;
            }
            "match" => active = false,
            _ if !active => {}
            "hostname" if out.host_name.is_none() => out.host_name = Some(value),
            "port" if out.port.is_none() => out.port = value.parse().ok(),
            "user" if out.user.is_none() => out.user = Some(value),
            "identityfile" => out.identity_files.push(value),
            "proxyjump" if out.proxy_jump.is_none() => out.proxy_jump = Some(value),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_match_wins() {
        let text = "Host db\n  HostName 10.0.0.5\n  User me\n  Port 2200\nHost *\n  User other\n  IdentityFile ~/.ssh/id_x\n";
        let c = super::parse(text, "db");
        assert_eq!(c.host_name.as_deref(), Some("10.0.0.5"));
        assert_eq!(c.user.as_deref(), Some("me"));
        assert_eq!(c.port, Some(2200));
        assert_eq!(c.identity_files, vec!["~/.ssh/id_x".to_string()]);
    }
}
