//! Reads the few `~/.ssh/config` keywords a tunnel needs: HostName, Port, User, IdentityFile and
//! ProxyJump. As OpenSSH does, the first value found for a keyword wins, and `Include`
//! directives are read in place (paths relative to `~/.ssh`, `~` and glob patterns expanded),
//! each file at most once and at most [`MAX_INCLUDE_DEPTH`] deep.
//!
//! `Host` blocks and `Match` blocks with the criteria `all`, `host` and `originalhost` (each
//! negatable with `!`, comma-separated patterns, all criteria required) apply as in OpenSSH. A
//! `Match` block with any other criterion (`exec`, `user`, `localuser`, `canonical`, `final`,
//! `localnetwork`, `tagged`…) is treated as not matching: those need a shell command or state a
//! tunnel does not have, and running commands from a configuration file is never done here.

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
    let mut reader = ConfigReader {
        alias,
        home,
        active: true,
        seen: std::collections::HashSet::new(),
    };
    // The main file counts as read: an Include of it does not read it again.
    if let Ok(main) = home.join(".ssh").join("config").canonicalize() {
        reader.seen.insert(main);
    }
    reader.read(text, 0, &mut out);
    out
}

/// One reading of a configuration and the files it includes.
struct ConfigReader<'a> {
    alias: &'a str,
    home: &'a Path,
    /// Whether the lines being read apply to `alias`.
    active: bool,
    /// Every file read so far: an Include naming one again (itself, or through a glob) is
    /// skipped, so includes cannot multiply even within the depth limit.
    seen: std::collections::HashSet<PathBuf>,
}

impl ConfigReader<'_> {
    fn read(&mut self, text: &str, depth: usize, out: &mut HostConfig) {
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
                if self.active && depth < MAX_INCLUDE_DEPTH {
                    for pattern in value.split_whitespace() {
                        for file in include_files(pattern.trim_matches('"'), self.home) {
                            let canonical = file.canonicalize().unwrap_or(file);
                            if !self.seen.insert(canonical.clone()) {
                                continue;
                            }
                            if let Ok(included) = std::fs::read_to_string(&canonical) {
                                // A Host or Match line inside the included file ends with it.
                                let outer = self.active;
                                self.read(&included, depth + 1, out);
                                self.active = outer;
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
                            negative |= matches(neg, self.alias);
                        } else {
                            positive |= matches(pattern, self.alias);
                        }
                    }
                    self.active = positive && !negative;
                }
                "match" => {
                    // `host` is matched against the host name as configured so far, as OpenSSH
                    // does after HostName; `originalhost` against the alias as typed.
                    let host = out.host_name.as_deref().unwrap_or(self.alias);
                    self.active = match_block(&value, host, self.alias);
                }
                _ if !self.active => {}
                "hostname" if out.host_name.is_none() => out.host_name = Some(value),
                "port" if out.port.is_none() => out.port = value.parse().ok(),
                "user" if out.user.is_none() => out.user = Some(value),
                // `IdentityFile none` names no file, as in OpenSSH.
                "identityfile" if !value.eq_ignore_ascii_case("none") => {
                    out.identity_files.push(value)
                }
                "proxyjump" if out.proxy_jump.is_none() => out.proxy_jump = Some(value),
                _ => {}
            }
        }
    }
}

/// Whether a `Match` line's criteria all hold. Supported: `all`, `host` and `originalhost`,
/// each negatable with a leading `!`; any other criterion makes the block not match (see the
/// module documentation).
fn match_block(criteria: &str, host: &str, alias: &str) -> bool {
    let mut words = criteria.split_whitespace();
    let mut any = false;
    while let Some(word) = words.next() {
        any = true;
        let (negated, name) = match word.strip_prefix('!') {
            Some(name) => (true, name),
            None => (false, word),
        };
        let holds = match name.to_ascii_lowercase().as_str() {
            "all" => true,
            "host" | "originalhost" => {
                let Some(list) = words.next() else {
                    return false;
                };
                let subject = if name.eq_ignore_ascii_case("host") {
                    host
                } else {
                    alias
                };
                matches_list(list, subject)
            }
            _ => return false,
        };
        if holds == negated {
            return false;
        }
    }
    any
}

/// A comma-separated pattern list as `Match` takes it: some positive pattern matches and no
/// negated one (`!pattern`) does.
fn matches_list(list: &str, subject: &str) -> bool {
    let mut positive = false;
    for pattern in list.split(',') {
        match pattern.strip_prefix('!') {
            Some(neg) if matches(neg, subject) => return false,
            Some(_) => {}
            None => positive |= matches(pattern, subject),
        }
    }
    positive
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

    #[test]
    fn match_blocks_apply_by_host_original_host_and_all() {
        let home = std::path::Path::new("/nonexistent");
        let text = "Host db\n  HostName db.internal\n\
                    Match host *.internal !originalhost other\n  User ada\n\
                    Match originalhost db,!x\n  Port 2200\n\
                    Match exec \"true\"\n  IdentityFile ~/never\n\
                    Match !host db.internal\n  IdentityFile ~/neither\n\
                    Match all\n  ProxyJump bastion\n";
        let c = super::parse(text, "db", home);
        assert_eq!(c.host_name.as_deref(), Some("db.internal"));
        assert_eq!(c.user.as_deref(), Some("ada"));
        assert_eq!(c.port, Some(2200));
        assert_eq!(c.proxy_jump.as_deref(), Some("bastion"));
        // `exec` and the other criteria never match; a negated criterion that holds fails.
        assert!(c.identity_files.is_empty(), "{:?}", c.identity_files);
        // A negated pattern in the list excludes the host.
        let c = super::parse("Match originalhost d*,!db\n  User no\n", "db", home);
        assert_eq!(c.user, None);
    }

    #[test]
    fn a_file_including_itself_through_a_glob_is_read_once() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("d")).unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(
                ssh.join("d").join(name),
                "Include d/*\nHost db\n  IdentityFile ~/k\n",
            )
            .unwrap();
        }
        let c = super::parse("Include d/*\n", "db", home.path());
        // Each of the three files once, never 3^16 reads.
        assert_eq!(c.identity_files.len(), 3);
    }
}
