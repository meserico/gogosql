//! Reads the few `~/.ssh/config` keywords a tunnel needs: HostName, Port, User, IdentityFile and
//! ProxyJump. As OpenSSH does, the first value found for a keyword wins, and `Include`
//! directives are read in place (paths relative to `~/.ssh`, `~` and glob patterns expanded).

use std::path::{Path, PathBuf};

/// How deep `Include` may nest, as in OpenSSH: a file including itself stops here.
const MAX_INCLUDE_DEPTH: usize = 16;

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
    let home = Path::new(&home);
    let text = std::fs::read_to_string(home.join(".ssh").join("config")).ok()?;
    let found = parse(&text, alias, home);
    (found != HostConfig::default()).then_some(found)
}

/// A `Host` pattern (`*` any run, `?` one character, case-insensitive) against `host`. Iterative,
/// keeping only the last `*` to fall back to, so it takes O(pattern × host) at worst instead of
/// the exponential time of a recursive match on patterns such as `*a*a*a*b`.
fn matches(pattern: &str, host: &str) -> bool {
    wildcard(pattern, host, true)
}

/// `*` and `?` matching shared by host patterns (case-insensitive) and `Include` file names
/// (exact).
fn wildcard(pattern: &str, host: &str, fold_case: bool) -> bool {
    let (p, h) = (pattern.as_bytes(), host.as_bytes());
    let (mut pi, mut hi) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while hi < h.len() {
        match p.get(pi) {
            Some(b'*') => {
                star = Some((pi, hi));
                pi += 1;
            }
            Some(b'?') => {
                pi += 1;
                hi += 1;
            }
            Some(c) if (fold_case && c.eq_ignore_ascii_case(&h[hi])) || *c == h[hi] => {
                pi += 1;
                hi += 1;
            }
            _ => match star {
                // The last `*` swallows one more character and the match goes on from there.
                Some((star_p, star_h)) => {
                    pi = star_p + 1;
                    hi = star_h + 1;
                    star = Some((star_p, star_h + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

/// What the `%` tokens of a configuration value stand for.
#[derive(Debug, Clone, Default)]
pub struct Tokens<'a> {
    /// `%h`: the host name (in HostName itself, the alias as typed).
    pub host: &'a str,
    /// `%n`: the alias as typed.
    pub alias: &'a str,
    /// `%p`: the port.
    pub port: u16,
    /// `%r`: the remote user.
    pub remote_user: &'a str,
    /// `%u`: the local user.
    pub local_user: &'a str,
}

/// Expands `%h`, `%n`, `%p`, `%r`, `%u` and `%%` in a configuration value; any other token is
/// kept as written.
pub fn expand_tokens(value: &str, tokens: &Tokens<'_>) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(tokens.host),
            Some('n') => out.push_str(tokens.alias),
            Some('p') => out.push_str(&tokens.port.to_string()),
            Some('r') => out.push_str(tokens.remote_user),
            Some('u') => out.push_str(tokens.local_user),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// The configuration of `alias` in `text`, a `~/.ssh/config` of the user whose home is `home`.
pub fn parse(text: &str, alias: &str, home: &Path) -> HostConfig {
    let mut out = HostConfig::default();
    let mut active = true;
    parse_into(text, alias, home, 0, &mut active, &mut out);
    out
}

/// Reads `text` into `out`; `active` says whether the lines being read apply to `alias`.
fn parse_into(
    text: &str,
    alias: &str,
    home: &Path,
    depth: usize,
    active: &mut bool,
    out: &mut HostConfig,
) {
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
        if key == "include" {
            if *active && depth < MAX_INCLUDE_DEPTH {
                for pattern in value.split_whitespace() {
                    for file in include_files(pattern.trim_matches('"'), home) {
                        if let Ok(included) = std::fs::read_to_string(&file) {
                            // A Host line inside the included file ends with that file.
                            let mut inner = *active;
                            parse_into(&included, alias, home, depth + 1, &mut inner, out);
                        }
                    }
                }
            }
            continue;
        }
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
                *active = positive && !negative;
            }
            "match" => *active = false,
            _ if !*active => {}
            "hostname" if out.host_name.is_none() => out.host_name = Some(value),
            "port" if out.port.is_none() => out.port = value.parse().ok(),
            "user" if out.user.is_none() => out.user = Some(value),
            // `IdentityFile none` names no file, as in OpenSSH.
            "identityfile" if !value.eq_ignore_ascii_case("none") => out.identity_files.push(value),
            "proxyjump" if out.proxy_jump.is_none() => out.proxy_jump = Some(value),
            _ => {}
        }
    }
}

/// The files an `Include` pattern names, sorted: `~/` is the home folder, a relative path is
/// under `~/.ssh`, and `*` / `?` in any component match file names.
fn include_files(pattern: &str, home: &Path) -> Vec<PathBuf> {
    let path = match pattern.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if Path::new(pattern).is_absolute() => PathBuf::from(pattern),
        None => home.join(".ssh").join(pattern),
    };
    let mut found = vec![PathBuf::new()];
    for component in path.components() {
        let text = component.as_os_str().to_string_lossy();
        if !text.contains(['*', '?']) {
            for base in &mut found {
                base.push(component);
            }
            continue;
        }
        let mut next = Vec::new();
        for base in &found {
            let Ok(entries) = std::fs::read_dir(base) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                // Hidden files only when the pattern asks for them, as a shell glob.
                if (!name.starts_with('.') || text.starts_with('.'))
                    && wildcard(&text, &name, false)
                {
                    next.push(base.join(&*name));
                }
            }
        }
        next.sort();
        found = next;
    }
    found.retain(|f| f.is_file());
    found
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_match_wins() {
        let text = "Host db\n  HostName 10.0.0.5\n  User me\n  Port 2200\nHost *\n  User other\n  IdentityFile ~/.ssh/id_x\n";
        let c = super::parse(text, "db", std::path::Path::new("/nonexistent"));
        assert_eq!(c.host_name.as_deref(), Some("10.0.0.5"));
        assert_eq!(c.user.as_deref(), Some("me"));
        assert_eq!(c.port, Some(2200));
        assert_eq!(c.identity_files, vec!["~/.ssh/id_x".to_string()]);
        let c = super::parse(
            "Host db\n  IdentityFile none\n",
            "db",
            std::path::Path::new("/nonexistent"),
        );
        assert!(c.identity_files.is_empty());
    }

    #[test]
    fn patterns_match_without_backtracking_blowup() {
        assert!(super::matches("db-*", "DB-prod"));
        assert!(super::matches("d?-*d", "db-prod"));
        assert!(!super::matches("db-?", "db-12"));
        assert!(super::matches("*", ""));
        let host = "a".repeat(60);
        let start = std::time::Instant::now();
        assert!(!super::matches("*a*a*a*a*a*a*a*a*a*a*b", &host));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn tokens_expand_as_openssh_does() {
        let tokens = super::Tokens {
            host: "db",
            alias: "db",
            port: 2222,
            remote_user: "ada",
            local_user: "me",
        };
        assert_eq!(super::expand_tokens("%h.internal", &tokens), "db.internal");
        assert_eq!(
            super::expand_tokens("~/.ssh/%r_%u_%p_%n%%%x", &tokens),
            "~/.ssh/ada_me_2222_db%%x"
        );
    }

    #[test]
    fn include_reads_files_in_place() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(
            ssh.join("config.d").join("10-work"),
            "Host db\n  HostName db.work\n  User ada\n",
        )
        .unwrap();
        std::fs::write(
            ssh.join("config.d").join("20-other"),
            "Host db\n  Port 2200\n",
        )
        .unwrap();
        std::fs::write(ssh.join("config.d").join("loop"), "Include config.d/loop\n").unwrap();
        std::fs::write(home.path().join("extra"), "Host db\n  IdentityFile ~/k\n").unwrap();
        let text = "Include config.d/* ~/extra\nHost db\n  User late\n  HostName late\nHost other\n  Include config.d/10-work\n";
        let c = super::parse(text, "db", home.path());
        assert_eq!(c.host_name.as_deref(), Some("db.work"));
        assert_eq!(c.user.as_deref(), Some("ada"));
        assert_eq!(c.port, Some(2200));
        assert_eq!(c.identity_files, vec!["~/k".to_string()]);
        // An Include inside a block that does not apply is skipped.
        let c = super::parse(
            "Host other\n  Include config.d/10-work\n",
            "db",
            home.path(),
        );
        assert_eq!(c, super::HostConfig::default());
    }
}
