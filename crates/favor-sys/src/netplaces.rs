//! Network places (SFTP, FTP/FTPS, SMB, WebDAV) mounted via `rclone mount` (FUSE)
//! into `$XDG_RUNTIME_DIR/favor-net/<name>`.
//!
//! Configuration is passed exclusively via `RCLONE_CONFIG_<NAME>_*` environment variables
//! (with `RCLONE_CONFIG=/dev/null`) so passwords are never written into an `rclone.conf` file.
//! All mount/unmount calls are blocking: run them off the UI thread.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Supported remote filesystem schemes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    Sftp,
    Ftp,
    Ftps,
    Smb,
    Dav,
    Davs,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::Sftp => "sftp",
            Scheme::Ftp => "ftp",
            Scheme::Ftps => "ftps",
            Scheme::Smb => "smb",
            Scheme::Dav => "dav",
            Scheme::Davs => "davs",
        }
    }

    pub fn rclone_type(self) -> &'static str {
        match self {
            Scheme::Sftp => "sftp",
            Scheme::Ftp | Scheme::Ftps => "ftp",
            Scheme::Smb => "smb",
            Scheme::Dav | Scheme::Davs => "webdav",
        }
    }

    pub fn supports_anonymous(self) -> bool {
        matches!(self, Scheme::Ftp | Scheme::Ftps | Scheme::Smb)
    }

    pub fn supports_domain(self) -> bool {
        matches!(self, Scheme::Smb)
    }

    pub fn badge(self) -> &'static str {
        match self {
            Scheme::Sftp => "SFTP",
            Scheme::Ftp => "FTP",
            Scheme::Ftps => "FTPS",
            Scheme::Smb => "SMB",
            Scheme::Dav => "WebDAV",
            Scheme::Davs => "WebDAV",
        }
    }
}

/// Parsed network server address (without password).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetAddress {
    pub scheme: Scheme,
    pub host: String,
    pub port: Option<u16>,
    pub user: String,
    pub path: String,
    pub share: String,
}

impl NetAddress {
    /// The host is surely a computer, not a word: an IP address or a name of the home network.
    pub fn names_a_computer(&self) -> bool {
        self.host.parse::<std::net::IpAddr>().is_ok() || self.host.to_ascii_lowercase().ends_with(".local")
    }

    /// Canonical URL string without password.
    pub fn canonical(&self) -> String {
        let mut out = String::new();
        out.push_str(self.scheme.as_str());
        out.push_str("://");
        if !self.user.is_empty() {
            out.push_str(&percent_encode_userinfo(&self.user));
            out.push('@');
        }
        if self.host.contains(':') {
            out.push('[');
            out.push_str(&self.host);
            out.push(']');
        } else {
            out.push_str(&self.host);
        }
        if let Some(p) = self.port {
            out.push(':');
            out.push_str(&p.to_string());
        }
        if self.scheme == Scheme::Smb {
            if !self.share.is_empty() {
                out.push('/');
                out.push_str(&percent_encode_path(&self.share));
                let sub = self.path.trim_start_matches('/');
                if !sub.is_empty() {
                    out.push('/');
                    out.push_str(&percent_encode_path(sub));
                }
            }
        } else if !self.path.is_empty() {
            if !self.path.starts_with('/') {
                out.push('/');
            }
            out.push_str(&percent_encode_path(&self.path));
        }
        out
    }

    /// Human-readable display title:
    /// - SMB with share: `<share> on <host>`
    /// - SFTP with user: `<user>@<host>`
    /// - Otherwise: `<host>`
    pub fn title(&self) -> String {
        match self.scheme {
            Scheme::Smb if !self.share.is_empty() => format!("{} on {}", self.share, self.host),
            Scheme::Sftp if !self.user.is_empty() => format!("{}@{}", self.user, self.host),
            _ => self.host.clone(),
        }
    }
}

/// Address parse errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Empty,
    UnsupportedScheme(String),
    MissingHost,
    InvalidPort(String),
    InvalidFormat(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Empty => write!(f, "Address is empty"),
            ParseError::UnsupportedScheme(s) => write!(f, "Unsupported protocol: {s}"),
            ParseError::MissingHost => write!(f, "Server host is missing"),
            ParseError::InvalidPort(p) => write!(f, "Invalid port: {p}"),
            ParseError::InvalidFormat(msg) => write!(f, "Invalid server address: {msg}"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Credentials supplied for mounting.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Credentials {
    pub user: String,
    pub password: String,
    pub domain: String,
}

/// Currently mounted network location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mounted {
    pub address: String,
    pub mount_point: PathBuf,
    pub title: String,
}

/// Errors returned by `mount` and `unmount`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountError {
    AuthFailed(String),
    HostUnreachable(String),
    ShareNotFound(String),
    ToolMissing(String),
    Timeout(String),
    Io(String),
    Failed(String),
}

impl fmt::Display for MountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MountError::AuthFailed(detail) => {
                if detail.is_empty() {
                    write!(f, "Authentication failed")
                } else {
                    write!(f, "Authentication failed: {detail}")
                }
            }
            MountError::HostUnreachable(detail) => {
                if detail.is_empty() {
                    write!(f, "Server is unreachable")
                } else {
                    write!(f, "Server is unreachable: {detail}")
                }
            }
            MountError::ShareNotFound(detail) => {
                if detail.is_empty() {
                    write!(f, "Shared folder not found")
                } else {
                    write!(f, "Shared folder not found: {detail}")
                }
            }
            MountError::ToolMissing(tool) => write!(f, "Required tool not found: {tool}"),
            MountError::Timeout(detail) => {
                if detail.is_empty() {
                    write!(f, "Connection timed out")
                } else {
                    write!(f, "Connection timed out: {detail}")
                }
            }
            MountError::Io(msg) => write!(f, "{msg}"),
            MountError::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for MountError {}

/// Parses a server address in URL form (`sftp://`, `ftp://`, `ftps://`, `smb://`, `dav://`,
/// `davs://`), SCP shorthand (`user@host:/path`), Windows UNC shorthand (`\\host\share`), or
/// only the computer (`host[:port][/path]`): its files over SSH.
pub fn parse_address(s: &str) -> Result<NetAddress, ParseError> {
    let raw = s.trim();
    if raw.is_empty() {
        return Err(ParseError::Empty);
    }

    // Windows UNC shorthand: \\host\share[\subpath]
    if let Some(rest) = raw.strip_prefix("\\\\") {
        let normalized = rest.replace('\\', "/");
        let mut parts = normalized.split('/');
        let host = parts.next().unwrap_or("").trim();
        if host.is_empty() {
            return Err(ParseError::MissingHost);
        }
        validate_host(host)?;
        let share = parts.next().unwrap_or("").trim().to_string();
        let tail: Vec<&str> = parts.filter(|seg| !seg.is_empty()).collect();
        let path = if tail.is_empty() {
            String::new()
        } else {
            format!("/{}", tail.join("/"))
        };
        return Ok(NetAddress {
            scheme: Scheme::Smb,
            host: host.to_string(),
            port: None,
            user: String::new(),
            path,
            share,
        });
    }

    // Standard URL: scheme://[user@]host[:port][/path]
    if let Some((scheme_str, rest)) = raw.split_once("://") {
        let scheme = match scheme_str.to_ascii_lowercase().as_str() {
            "sftp" => Scheme::Sftp,
            "ftp" => Scheme::Ftp,
            "ftps" => Scheme::Ftps,
            "smb" => Scheme::Smb,
            "dav" => Scheme::Dav,
            "davs" => Scheme::Davs,
            other => return Err(ParseError::UnsupportedScheme(other.to_string())),
        };

        let (authority, raw_path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };

        let (user, hostport) = match authority.rfind('@') {
            Some(idx) => {
                let userinfo = &authority[..idx];
                // Strip any inline password if present (never stored in NetAddress).
                let user_part = userinfo.split(':').next().unwrap_or("");
                (percent_decode(user_part), &authority[idx + 1..])
            }
            None => (String::new(), authority),
        };

        let (host, port) = parse_host_port(hostport)?;
        let decoded_path = percent_decode(raw_path);

        if scheme == Scheme::Smb {
            let trimmed = decoded_path.trim_start_matches('/');
            let (share, sub) = match trimmed.find('/') {
                Some(idx) => {
                    let sh = &trimmed[..idx];
                    let rest_p = trimmed[idx + 1..].trim_matches('/');
                    let p = if rest_p.is_empty() {
                        String::new()
                    } else {
                        format!("/{rest_p}")
                    };
                    (sh.to_string(), p)
                }
                None => (trimmed.to_string(), String::new()),
            };
            return Ok(NetAddress {
                scheme,
                host,
                port,
                user,
                path: sub,
                share,
            });
        }

        return Ok(NetAddress {
            scheme,
            host,
            port,
            user,
            path: decoded_path,
            share: String::new(),
        });
    }

    // SCP shorthand: user@host:/path or user@[::1]:/path or user@host
    if let Some(at_idx) = raw.rfind('@') {
        let user_raw = &raw[..at_idx];
        let rest = &raw[at_idx + 1..];
        if user_raw.is_empty() {
            return Err(ParseError::InvalidFormat("empty username".into()));
        }
        let (host, path_raw) = if let Some(after_open) = rest.strip_prefix('[') {
            let close = after_open
                .find(']')
                .ok_or_else(|| ParseError::InvalidFormat("unclosed IPv6 bracket".into()))?;
            let h = &after_open[..close];
            let tail = &after_open[close + 1..];
            let p = if tail.is_empty() {
                ""
            } else if let Some(p_after) = tail.strip_prefix(':') {
                p_after
            } else {
                return Err(ParseError::InvalidFormat(tail.to_string()));
            };
            (h, p)
        } else if let Some((h, p)) = rest.split_once(':') {
            (h, p)
        } else {
            (rest, "")
        };

        if host.is_empty() {
            return Err(ParseError::MissingHost);
        }
        validate_host(host)?;

        return Ok(NetAddress {
            scheme: Scheme::Sftp,
            host: host.to_string(),
            port: None,
            user: percent_decode(user_raw),
            path: percent_decode(path_raw),
            share: String::new(),
        });
    }

    if raw.starts_with(['/', '.', '~']) || raw.contains(char::is_whitespace) {
        return Err(ParseError::InvalidFormat(
            "expected scheme://host, user@host:/path, or \\\\host\\share".into(),
        ));
    }
    let (hostport, path) = raw.split_at(raw.find('/').unwrap_or(raw.len()));
    let (host, port) = parse_host_port(hostport)?;
    Ok(NetAddress {
        scheme: Scheme::Sftp,
        host,
        port,
        user: String::new(),
        path: percent_decode(path),
        share: String::new(),
    })
}

fn parse_host_port(hostport: &str) -> Result<(String, Option<u16>), ParseError> {
    if hostport.is_empty() {
        return Err(ParseError::MissingHost);
    }

    if let Some(after_open) = hostport.strip_prefix('[') {
        let close = after_open
            .find(']')
            .ok_or_else(|| ParseError::InvalidFormat("unclosed IPv6 bracket".into()))?;
        let host = &after_open[..close];
        if host.is_empty() {
            return Err(ParseError::MissingHost);
        }
        validate_host(host)?;
        let tail = &after_open[close + 1..];
        if tail.is_empty() {
            return Ok((host.to_string(), None));
        }
        if let Some(port_str) = tail.strip_prefix(':') {
            let port = parse_port(port_str)?;
            return Ok((host.to_string(), Some(port)));
        }
        return Err(ParseError::InvalidFormat(tail.to_string()));
    }

    if let Some((host, port_str)) = hostport.split_once(':') {
        if host.is_empty() {
            return Err(ParseError::MissingHost);
        }
        validate_host(host)?;
        let port = parse_port(port_str)?;
        return Ok((host.to_string(), Some(port)));
    }

    validate_host(hostport)?;
    Ok((hostport.to_string(), None))
}

fn parse_port(s: &str) -> Result<u16, ParseError> {
    if s.is_empty() {
        return Err(ParseError::InvalidPort(s.to_string()));
    }
    let port: u16 = s
        .parse()
        .map_err(|_| ParseError::InvalidPort(s.to_string()))?;
    if port == 0 {
        return Err(ParseError::InvalidPort(s.to_string()));
    }
    Ok(port)
}

fn validate_host(host: &str) -> Result<(), ParseError> {
    if host.is_empty() {
        return Err(ParseError::MissingHost);
    }
    if host
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return Err(ParseError::InvalidFormat(format!("invalid host: {host}")));
    }
    Ok(())
}

/// Decodes `%XX` byte sequences into UTF-8 text.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_encode_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b';') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':' | b'@' | b'+' | b',')
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Deterministic rclone remote name (uppercase `[A-Z0-9_]` suitable for `RCLONE_CONFIG_<NAME>_*`).
pub fn rclone_remote_name(addr: &NetAddress) -> String {
    let mut raw = String::from("FAVOR_");
    raw.push_str(&addr.scheme.as_str().to_ascii_uppercase());
    if !addr.user.is_empty() {
        raw.push('_');
        push_sanitized_ident(&mut raw, &addr.user);
    }
    raw.push('_');
    push_sanitized_ident(&mut raw, &addr.host);
    if let Some(port) = addr.port {
        raw.push('_');
        raw.push_str(&port.to_string());
    }
    if !addr.share.is_empty() {
        raw.push('_');
        push_sanitized_ident(&mut raw, &addr.share);
    }
    let trimmed = raw.trim_end_matches('_');
    if trimmed.len() > 56 {
        trimmed[..56].trim_end_matches('_').to_string()
    } else {
        trimmed.to_string()
    }
}

fn push_sanitized_ident(out: &mut String, s: &str) {
    let mut prev_us = out.ends_with('_');
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_uppercase());
            prev_us = false;
        } else if !prev_us {
            out.push('_');
            prev_us = true;
        }
    }
}

/// Builds the environment variables configuring an in-memory rclone remote.
pub fn build_rclone_env(
    addr: &NetAddress,
    creds: &Credentials,
    obscured_pass: Option<&str>,
) -> Vec<(String, String)> {
    let remote = rclone_remote_name(addr);
    let prefix = format!("RCLONE_CONFIG_{remote}_");
    let effective_user = if !creds.user.is_empty() {
        creds.user.as_str()
    } else {
        addr.user.as_str()
    };

    let mut env = vec![
        ("RCLONE_CONFIG".to_string(), "/dev/null".to_string()),
        (format!("{prefix}TYPE"), addr.scheme.rclone_type().to_string()),
    ];

    match addr.scheme {
        Scheme::Sftp => {
            env.push((format!("{prefix}HOST"), addr.host.clone()));
            if let Some(p) = addr.port {
                env.push((format!("{prefix}PORT"), p.to_string()));
            }
            if !effective_user.is_empty() {
                env.push((format!("{prefix}USER"), effective_user.to_string()));
            }
            if let Some(pass) = obscured_pass.filter(|p| !p.is_empty()) {
                env.push((format!("{prefix}PASS"), pass.to_string()));
            }
        }
        Scheme::Ftp | Scheme::Ftps => {
            env.push((format!("{prefix}HOST"), addr.host.clone()));
            if let Some(p) = addr.port {
                env.push((format!("{prefix}PORT"), p.to_string()));
            }
            let ftp_user = if effective_user.is_empty() {
                "anonymous"
            } else {
                effective_user
            };
            env.push((format!("{prefix}USER"), ftp_user.to_string()));
            if let Some(pass) = obscured_pass.filter(|p| !p.is_empty()) {
                env.push((format!("{prefix}PASS"), pass.to_string()));
            }
            if addr.scheme == Scheme::Ftps {
                if addr.port == Some(990) {
                    env.push((format!("{prefix}TLS"), "true".to_string()));
                } else {
                    env.push((format!("{prefix}EXPLICIT_TLS"), "true".to_string()));
                }
            }
        }
        Scheme::Smb => {
            env.push((format!("{prefix}HOST"), addr.host.clone()));
            if let Some(p) = addr.port {
                env.push((format!("{prefix}PORT"), p.to_string()));
            }
            let smb_user = if effective_user.is_empty() {
                "guest"
            } else {
                effective_user
            };
            env.push((format!("{prefix}USER"), smb_user.to_string()));
            if let Some(pass) = obscured_pass.filter(|p| !p.is_empty()) {
                env.push((format!("{prefix}PASS"), pass.to_string()));
            }
            if !creds.domain.is_empty() {
                env.push((format!("{prefix}DOMAIN"), creds.domain.clone()));
            }
        }
        Scheme::Dav | Scheme::Davs => {
            let http_scheme = if addr.scheme == Scheme::Davs {
                "https"
            } else {
                "http"
            };
            let host_fmt = if addr.host.contains(':') {
                format!("[{}]", addr.host)
            } else {
                addr.host.clone()
            };
            let port_fmt = addr.port.map(|p| format!(":{p}")).unwrap_or_default();
            let path_fmt = if addr.path.is_empty() {
                String::new()
            } else if addr.path.starts_with('/') {
                addr.path.clone()
            } else {
                format!("/{}", addr.path)
            };
            let url = format!("{http_scheme}://{host_fmt}{port_fmt}{path_fmt}");
            env.push((format!("{prefix}URL"), url));
            env.push((format!("{prefix}VENDOR"), "other".to_string()));
            if !effective_user.is_empty() {
                env.push((format!("{prefix}USER"), effective_user.to_string()));
            }
            if let Some(pass) = obscured_pass.filter(|p| !p.is_empty()) {
                env.push((format!("{prefix}PASS"), pass.to_string()));
            }
        }
    }

    env
}

/// Computes the `<remote>:<path>` argument passed to `rclone mount`.
pub fn rclone_mount_spec(addr: &NetAddress) -> String {
    let remote = rclone_remote_name(addr);
    match addr.scheme {
        Scheme::Smb => {
            if addr.share.is_empty() {
                format!("{remote}:")
            } else {
                let sub = addr.path.trim_start_matches('/');
                if sub.is_empty() {
                    format!("{remote}:{}", addr.share)
                } else {
                    format!("{remote}:{}/{sub}", addr.share)
                }
            }
        }
        Scheme::Dav | Scheme::Davs => format!("{remote}:"),
        Scheme::Sftp | Scheme::Ftp | Scheme::Ftps => {
            if addr.path.is_empty() {
                format!("{remote}:")
            } else {
                format!("{remote}:{}", addr.path)
            }
        }
    }
}

/// Obscures a password by piping it to `rclone obscure -`.
pub fn obscure_password(password: &str) -> Result<String, MountError> {
    let mut child = Command::new("rclone")
        .args(["obscure", "-"])
        .env("RCLONE_CONFIG", "/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                MountError::ToolMissing("rclone".into())
            } else {
                MountError::Io(format!("Failed to start rclone obscure: {e}"))
            }
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(password.as_bytes())
            .map_err(|e| MountError::Io(format!("Failed to write password to rclone: {e}")))?;
    }

    let out = child
        .wait_with_output()
        .map_err(|e| MountError::Io(format!("rclone obscure failed: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(MountError::Failed(if err.is_empty() {
            "rclone obscure exited with error".into()
        } else {
            err
        }));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(&['\r', '\n'][..])
        .to_string())
}

/// Mounts a remote server into `<runtime_dir>/favor-net/<dir>` using `rclone mount --daemon`.
pub fn mount(
    addr: &NetAddress,
    creds: &Credentials,
    runtime_dir: &Path,
) -> Result<Mounted, MountError> {
    let effective_user = if !creds.user.is_empty() {
        creds.user.as_str()
    } else {
        addr.user.as_str()
    };

    let obscured = if !creds.password.is_empty() {
        Some(obscure_password(&creds.password)?)
    } else if matches!(addr.scheme, Scheme::Ftp | Scheme::Ftps)
        && (effective_user.is_empty() || effective_user.eq_ignore_ascii_case("anonymous"))
    {
        // rclone FTP backend expects a non-empty obscured password even for anonymous logins.
        Some(obscure_password("anonymous")?)
    } else {
        None
    };

    mount_with_obscured(addr, creds, obscured.as_deref(), runtime_dir)
}

/// The address with a computer of the home network (`name.local`, or only `name`) replaced by its
/// IP address: rclone asks nothing but DNS, which does not know them.
fn reachable(addr: &NetAddress) -> NetAddress {
    use std::net::ToSocketAddrs;
    let mut out = addr.clone();
    // WebDAV and FTPS keep the name: the server and its certificate go by it.
    let by_name = matches!(addr.scheme, Scheme::Dav | Scheme::Davs | Scheme::Ftps);
    let local = addr.host.to_ascii_lowercase().ends_with(".local");
    if by_name || addr.host.contains(':') || (addr.host.contains('.') && !local) {
        return out;
    }
    let mut names = vec![addr.host.clone()];
    if !local {
        names.push(format!("{}.local", addr.host));
    }
    for name in names {
        let Ok(found) = (name.as_str(), 0).to_socket_addrs() else { continue };
        let found: Vec<_> = found.map(|a| a.ip()).collect();
        let ip = found.iter().find(|ip| ip.is_ipv4() && !ip.is_loopback());
        if let Some(ip) = ip.or(found.iter().find(|ip| ip.is_ipv4())).or(found.first()) {
            out.host = ip.to_string();
            break;
        }
    }
    out
}

/// Same as [`mount`], but accepts an already-obscured password (e.g. loaded from `net-passwords`).
pub fn mount_with_obscured(
    addr: &NetAddress,
    creds: &Credentials,
    obscured_pass: Option<&str>,
    runtime_dir: &Path,
) -> Result<Mounted, MountError> {
    let base = net_base_dir(runtime_dir);
    fs::create_dir_all(&base)
        .map_err(|e| MountError::Io(format!("Cannot create {}: {e}", base.display())))?;
    let _ = fs::set_permissions(&base, fs::Permissions::from_mode(0o700));

    let effective_user = if !creds.user.is_empty() {
        creds.user.as_str()
    } else {
        addr.user.as_str()
    };
    let mut display_addr = addr.clone();
    if display_addr.user.is_empty() && !effective_user.is_empty() {
        display_addr.user = effective_user.to_string();
    }
    let canonical = display_addr.canonical();
    let title = display_addr.title();

    // If this exact address is already mounted, return the existing mount point.
    if let Ok(proc_mounts) = fs::read_to_string("/proc/mounts") {
        let existing = list_mounted(&proc_mounts, runtime_dir);
        if let Some(found) = existing.into_iter().find(|m| m.address == canonical) {
            return Ok(found);
        }
    }

    let dir_name = mount_dir_name(&display_addr, &base);
    let mount_point = base.join(&dir_name);
    fs::create_dir_all(&mount_point)
        .map_err(|e| MountError::Io(format!("Cannot create mount dir: {e}")))?;

    let log_path = base.join(format!(".{dir_name}.log"));
    let log_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|e| MountError::Io(format!("Cannot create rclone log: {e}")))?;

    let target = reachable(addr);
    let env_vars = build_rclone_env(&target, creds, obscured_pass);
    let spec = rclone_mount_spec(&target);

    let mut cmd = Command::new("rclone");
    cmd.arg("mount")
        .arg(&spec)
        .arg(&mount_point)
        .args([
            "--daemon",
            "--vfs-cache-mode",
            "writes",
            "--dir-cache-time",
            "30s",
            "--volname",
            &title,
            "--log-level",
            "ERROR",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));
    for (k, v) in &env_vars {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_file(&log_path);
            let _ = fs::remove_dir(&mount_point);
            return Err(if e.kind() == std::io::ErrorKind::NotFound {
                MountError::ToolMissing("rclone".into())
            } else {
                MountError::Io(format!("Failed to start rclone: {e}"))
            });
        }
    };

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(proc_mounts) = fs::read_to_string("/proc/mounts") {
            if is_mount_present(&proc_mounts, &mount_point) {
                let _ = write_meta(&base, &dir_name, &canonical, &title);
                let _ = fs::remove_file(&log_path);
                let _ = child.try_wait();
                return Ok(Mounted {
                    address: canonical,
                    mount_point,
                    title,
                });
            }
        }

        if let Ok(Some(status)) = child.try_wait() {
            // Re-check /proc/mounts once in case daemon became ready right as parent exited.
            if status.success() {
                if let Ok(proc_mounts) = fs::read_to_string("/proc/mounts") {
                    if is_mount_present(&proc_mounts, &mount_point) {
                        let _ = write_meta(&base, &dir_name, &canonical, &title);
                        let _ = fs::remove_file(&log_path);
                        return Ok(Mounted {
                            address: canonical,
                            mount_point,
                            title,
                        });
                    }
                }
            }
            let log_text = fs::read_to_string(&log_path).unwrap_or_default();
            let _ = fs::remove_file(&log_path);
            let _ = fs::remove_dir(&mount_point);
            return Err(classify_rclone_error(&log_text));
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let log_text = fs::read_to_string(&log_path).unwrap_or_default();
            let _ = fs::remove_file(&log_path);
            let _ = fs::remove_dir(&mount_point);
            let tail = last_lines(&log_text, 4);
            if !tail.is_empty() {
                let classified = classify_rclone_error(&log_text);
                if !matches!(classified, MountError::Failed(_)) {
                    return Err(classified);
                }
            }
            return Err(MountError::Timeout(tail));
        }

        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Unmounts a network FUSE mount point with `fusermount3 -u` and removes the empty directory.
pub fn unmount(mount_point: &Path) -> Result<(), MountError> {
    let out = match Command::new("fusermount3")
        .arg("-u")
        .arg(mount_point)
        .output()
    {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Command::new("fusermount")
            .arg("-u")
            .arg(mount_point)
            .output()
            .map_err(|e2| {
                if e2.kind() == std::io::ErrorKind::NotFound {
                    MountError::ToolMissing("fusermount3".into())
                } else {
                    MountError::Io(format!("Failed to run fusermount: {e2}"))
                }
            })?,
        Err(e) => return Err(MountError::Io(format!("Failed to run fusermount3: {e}"))),
    };

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(MountError::Failed(if stderr.is_empty() {
            "fusermount3 failed".into()
        } else {
            stderr
        }));
    }

    if let (Some(parent), Some(name)) = (
        mount_point.parent(),
        mount_point.file_name().and_then(|n| n.to_str()),
    ) {
        let _ = fs::remove_file(meta_path(parent, name));
    }
    if mount_point.exists() {
        let _ = fs::remove_dir(mount_point);
    }
    Ok(())
}

/// Lists active `fuse.rclone` mounts located under `<runtime_dir>/favor-net/`.
pub fn list_mounted(proc_mounts: &str, runtime_dir: &Path) -> Vec<Mounted> {
    let base = net_base_dir(runtime_dir);
    let mut out = Vec::new();
    for line in proc_mounts.lines() {
        let mut parts = line.split_whitespace();
        let (Some(src), Some(target), Some(fstype)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if fstype != "fuse.rclone" {
            continue;
        }
        let target_unesc = unescape_proc_mount(target);
        let mp = PathBuf::from(&target_unesc);
        if !mp.starts_with(&base) || mp == base {
            continue;
        }
        let dir_name = mp
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (address, title) = read_meta(&base, &dir_name).unwrap_or_else(|| {
            let fallback_addr = unescape_proc_mount(src);
            let fallback_title = if dir_name.is_empty() {
                fallback_addr.clone()
            } else {
                dir_name.clone()
            };
            (fallback_addr, fallback_title)
        });
        out.push(Mounted {
            address,
            mount_point: mp,
            title,
        });
    }
    out
}

/// Classifies rclone error output into specific user-actionable [`MountError`] variants.
pub fn classify_rclone_error(stderr: &str) -> MountError {
    let tail = last_lines(stderr, 4);
    let lower = stderr.to_ascii_lowercase();

    if lower.contains("unable to authenticate")
        || lower.contains("authentication failed")
        || lower.contains("auth failed")
        || lower.contains("permission denied")
        || lower.contains("login incorrect")
        || lower.contains("login failed")
        || lower.contains("530 ")
        || lower.contains("401 unauthorized")
        || lower.contains("unauthorized")
        || lower.contains("status_logon_failure")
        || lower.contains("logon failure")
        || lower.contains("status_access_denied")
        || lower.contains("access is denied")
        || lower.contains("no supported methods remain")
        || lower.contains("bad password")
        || lower.contains("invalid credentials")
    {
        return MountError::AuthFailed(tail);
    }

    if lower.contains("status_bad_network_name")
        || lower.contains("bad network name")
        || lower.contains("no such share")
        || lower.contains("share not found")
        || lower.contains("tree connect failed")
        || lower.contains("status_object_name_not_found")
        || lower.contains("directory not found")
        || lower.contains("404 not found")
    {
        return MountError::ShareNotFound(tail);
    }

    if lower.contains("no such host")
        || lower.contains("connection refused")
        || lower.contains("no route to host")
        || lower.contains("network is unreachable")
        || lower.contains("host is down")
        || lower.contains("i/o timeout")
        || lower.contains("connection timed out")
        || lower.contains("dial tcp")
        || lower.contains("failed to connect")
        || lower.contains("couldn't connect")
    {
        return MountError::HostUnreachable(tail);
    }

    MountError::Failed(if tail.is_empty() {
        "rclone mount failed".into()
    } else {
        tail
    })
}

fn net_base_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("favor-net")
}

fn is_mount_present(proc_mounts: &str, mount_point: &Path) -> bool {
    for line in proc_mounts.lines() {
        let mut parts = line.split_whitespace();
        let (Some(_src), Some(target), Some(fstype)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if fstype == "fuse.rclone" && Path::new(&unescape_proc_mount(target)) == mount_point {
            return true;
        }
    }
    false
}

fn unescape_proc_mount(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let d0 = bytes[i + 1];
            let d1 = bytes[i + 2];
            let d2 = bytes[i + 3];
            if (b'0'..=b'3').contains(&d0)
                && (b'0'..=b'7').contains(&d1)
                && (b'0'..=b'7').contains(&d2)
            {
                let val = ((d0 - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn mount_dir_name(addr: &NetAddress, base: &Path) -> String {
    let raw = match addr.scheme {
        Scheme::Smb if !addr.share.is_empty() => format!("smb-{}-{}", addr.host, addr.share),
        Scheme::Sftp if !addr.user.is_empty() => format!("sftp-{}@{}", addr.user, addr.host),
        _ => format!("{}-{}", addr.scheme.as_str(), addr.host),
    };
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '@') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let stem = if clean.is_empty() || clean == "." || clean == ".." {
        "remote".to_string()
    } else {
        clean
    };
    if !base.join(&stem).exists() {
        return stem;
    }
    for idx in 2..=99 {
        let candidate = format!("{stem}-{idx}");
        if !base.join(&candidate).exists() {
            return candidate;
        }
    }
    format!("{stem}-{}", std::process::id())
}

fn meta_path(base: &Path, dir_name: &str) -> PathBuf {
    base.join(format!(".{dir_name}.meta"))
}

fn write_meta(base: &Path, dir_name: &str, address: &str, title: &str) -> std::io::Result<()> {
    let path = meta_path(base, dir_name);
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    writeln!(f, "address={}", address.replace('\n', ""))?;
    writeln!(f, "title={}", title.replace('\n', ""))?;
    Ok(())
}

fn read_meta(base: &Path, dir_name: &str) -> Option<(String, String)> {
    let text = fs::read_to_string(meta_path(base, dir_name)).ok()?;
    let mut address = String::new();
    let mut title = String::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("address=") {
            address = v.to_string();
        } else if let Some(v) = line.strip_prefix("title=") {
            title = v.to_string();
        }
    }
    if address.is_empty() && title.is_empty() {
        None
    } else {
        Some((address, title))
    }
}

fn last_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_schemes_and_shorthands() {
        let sftp = parse_address("sftp://alice@files.example.com:2222/srv/shared%20docs").unwrap();
        assert_eq!(sftp.scheme, Scheme::Sftp);
        assert_eq!(sftp.user, "alice");
        assert_eq!(sftp.host, "files.example.com");
        assert_eq!(sftp.port, Some(2222));
        assert_eq!(sftp.path, "/srv/shared docs");
        assert_eq!(sftp.title(), "alice@files.example.com");

        let scp = parse_address("bob@10.0.0.5:/var/backups").unwrap();
        assert_eq!(scp.scheme, Scheme::Sftp);
        assert_eq!(scp.user, "bob");
        assert_eq!(scp.host, "10.0.0.5");
        assert_eq!(scp.port, None);
        assert_eq!(scp.path, "/var/backups");
        assert_eq!(scp.title(), "bob@10.0.0.5");

        let unc = parse_address(r"\\nas.local\Media\Movies 2026").unwrap();
        assert_eq!(unc.scheme, Scheme::Smb);
        assert_eq!(unc.host, "nas.local");
        assert_eq!(unc.share, "Media");
        assert_eq!(unc.path, "/Movies 2026");
        assert_eq!(unc.title(), "Media on nas.local");

        let smb = parse_address("smb://192.168.1.20/Public%20Share/Docs").unwrap();
        assert_eq!(smb.scheme, Scheme::Smb);
        assert_eq!(smb.host, "192.168.1.20");
        assert_eq!(smb.share, "Public Share");
        assert_eq!(smb.path, "/Docs");
        assert_eq!(smb.title(), "Public Share on 192.168.1.20");

        let smb_root = parse_address("smb://nas.local").unwrap();
        assert_eq!(smb_root.share, "");
        assert_eq!(smb_root.path, "");
        assert_eq!(smb_root.title(), "nas.local");

        let ftp = parse_address("ftp://ftp.debian.org/debian").unwrap();
        assert_eq!(ftp.scheme, Scheme::Ftp);
        assert_eq!(ftp.host, "ftp.debian.org");
        assert_eq!(ftp.path, "/debian");
        assert_eq!(ftp.title(), "ftp.debian.org");

        let ftps = parse_address("ftps://backup.example.org:990").unwrap();
        assert_eq!(ftps.scheme, Scheme::Ftps);
        assert_eq!(ftps.port, Some(990));
        assert_eq!(ftps.path, "");

        let dav = parse_address("dav://local.lan:8080/webdav").unwrap();
        assert_eq!(dav.scheme, Scheme::Dav);
        assert_eq!(dav.port, Some(8080));
        assert_eq!(dav.path, "/webdav");

        let davs = parse_address("davs://alice@cloud.example.com/remote.php/dav/files/alice").unwrap();
        assert_eq!(davs.scheme, Scheme::Davs);
        assert_eq!(davs.user, "alice");
        assert_eq!(davs.host, "cloud.example.com");
        assert_eq!(davs.path, "/remote.php/dav/files/alice");
    }

    #[test]
    fn a_computer_alone_is_its_files_over_ssh() {
        for (text, canonical) in [
            ("192.168.1.102", "sftp://192.168.1.102"),
            ("FavorOS-PC.local/home", "sftp://FavorOS-PC.local/home"),
            ("nas:2222", "sftp://nas:2222"),
        ] {
            assert_eq!(parse_address(text).unwrap().canonical(), canonical);
        }
        assert!(parse_address("192.168.1.102").unwrap().names_a_computer());
        assert!(!parse_address("Documents").unwrap().names_a_computer());
        for text in ["/home", "./a", "~/a", "my folder"] {
            assert!(parse_address(text).is_err(), "{text}");
        }
    }

    #[test]
    fn local_names_become_addresses_and_others_stay() {
        assert_eq!(reachable(&parse_address("sftp://localhost/a").unwrap()).host, "127.0.0.1");
        for text in ["sftp://server.example.com", "sftp://10.0.0.5", "sftp://[::1]", "dav://localhost"] {
            let a = parse_address(text).unwrap();
            assert_eq!(reachable(&a), a);
        }
    }

    /// Mounts `FAVOR_TEST_NET` (signing in with `FAVOR_TEST_NET_PASSWORD`) and lists it.
    #[test]
    #[ignore = "needs a server"]
    fn mounts_a_real_server() {
        let addr = parse_address(&std::env::var("FAVOR_TEST_NET").unwrap()).unwrap();
        let creds = Credentials { password: std::env::var("FAVOR_TEST_NET_PASSWORD").unwrap(), ..Default::default() };
        let run = std::env::temp_dir().join(format!("netplaces-{}", std::process::id()));
        fs::create_dir_all(&run).unwrap();
        let m = mount(&addr, &creds, &run).unwrap();
        let names: Vec<_> = fs::read_dir(&m.mount_point).unwrap().flatten().map(|e| e.file_name()).collect();
        fs::write(m.mount_point.join("written"), "here").unwrap();
        println!("{} {names:?}", m.title);
        std::thread::sleep(Duration::from_secs(7));
        unmount(&m.mount_point).unwrap();
    }

    #[test]
    fn parses_ipv6_and_percent_encoding_and_rejects_invalid() {
        let v6 = parse_address("sftp://[::1]:2200/my%20folder").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, Some(2200));
        assert_eq!(v6.path, "/my folder");
        assert_eq!(v6.canonical(), "sftp://[::1]:2200/my%20folder");

        let v6_dav = parse_address("davs://[2001:db8::1]/files%20dir").unwrap();
        assert_eq!(v6_dav.host, "2001:db8::1");
        assert_eq!(v6_dav.port, None);
        assert_eq!(v6_dav.path, "/files dir");

        let v6_scp = parse_address("root@[::1]:/etc").unwrap();
        assert_eq!(v6_scp.scheme, Scheme::Sftp);
        assert_eq!(v6_scp.host, "::1");
        assert_eq!(v6_scp.path, "/etc");

        assert_eq!(parse_address("   "), Err(ParseError::Empty));
        assert!(matches!(
            parse_address("http://example.com"),
            Err(ParseError::UnsupportedScheme(_))
        ));
        assert_eq!(parse_address("sftp://"), Err(ParseError::MissingHost));
        assert!(matches!(
            parse_address("sftp://host:notaport"),
            Err(ParseError::InvalidPort(_))
        ));
        assert!(matches!(
            parse_address("sftp://host:0"),
            Err(ParseError::InvalidPort(_))
        ));
        assert!(matches!(
            parse_address("just some words"),
            Err(ParseError::InvalidFormat(_))
        ));
    }

    #[test]
    fn builds_rclone_remote_name_and_env_vars() {
        let smb = parse_address("smb://files.local:445/Shared%20Docs/Reports").unwrap();
        assert_eq!(rclone_remote_name(&smb), "FAVOR_SMB_FILES_LOCAL_445_SHARED_DOCS");
        assert_eq!(
            rclone_mount_spec(&smb),
            "FAVOR_SMB_FILES_LOCAL_445_SHARED_DOCS:Shared Docs/Reports"
        );
        let env = build_rclone_env(
            &smb,
            &Credentials {
                user: "alex".into(),
                password: String::new(),
                domain: "CORP".into(),
            },
            Some("OBSCURED123"),
        );
        assert!(env.contains(&("RCLONE_CONFIG".into(), "/dev/null".into())));
        assert!(env.contains(&(
            "RCLONE_CONFIG_FAVOR_SMB_FILES_LOCAL_445_SHARED_DOCS_TYPE".into(),
            "smb".into()
        )));
        assert!(env.contains(&(
            "RCLONE_CONFIG_FAVOR_SMB_FILES_LOCAL_445_SHARED_DOCS_DOMAIN".into(),
            "CORP".into()
        )));
        assert!(env.contains(&(
            "RCLONE_CONFIG_FAVOR_SMB_FILES_LOCAL_445_SHARED_DOCS_PASS".into(),
            "OBSCURED123".into()
        )));

        let davs = parse_address("davs://[::1]:8443/remote.php/dav").unwrap();
        let dav_env = build_rclone_env(&davs, &Credentials::default(), None);
        assert!(dav_env.iter().any(|(k, v)| k.ends_with("_TYPE") && v == "webdav"));
        assert!(dav_env.iter().any(|(k, v)| k.ends_with("_VENDOR") && v == "other"));
        assert!(dav_env
            .iter()
            .any(|(k, v)| k.ends_with("_URL") && v == "https://[::1]:8443/remote.php/dav"));

        let ftps_explicit = parse_address("ftps://ftp.example.com").unwrap();
        let ftps_env = build_rclone_env(&ftps_explicit, &Credentials::default(), None);
        assert!(ftps_env
            .iter()
            .any(|(k, v)| k.ends_with("_EXPLICIT_TLS") && v == "true"));

        let ftps_implicit = parse_address("ftps://ftp.example.com:990").unwrap();
        let ftps_imp_env = build_rclone_env(&ftps_implicit, &Credentials::default(), None);
        assert!(ftps_imp_env
            .iter()
            .any(|(k, v)| k.ends_with("_TLS") && v == "true"));
    }

    #[test]
    fn parses_proc_mounts_for_fuse_rclone_in_favor_net() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("favor-net");
        fs::create_dir_all(&base).unwrap();
        write_meta(&base, "sftp-alex@nas.local", "sftp://alex@nas.local/data", "alex@nas.local")
            .unwrap();

        let mp_sftp = base.join("sftp-alex@nas.local");
        let mp_smb = base.join("smb-nas-Public Share");
        let mp_smb_escaped = mp_smb.to_string_lossy().replace(' ', "\\040");

        let proc_mounts = format!(
            "/dev/nvme0n1p2 / ext4 rw,relatime 0 0\n\
             remote:/other /mnt/other fuse.rclone rw,nosuid,nodev 0 0\n\
             FAVOR_SFTP_ALEX_NAS_LOCAL:/data {} fuse.rclone rw,nosuid,nodev,relatime 0 0\n\
             FAVOR_SMB_NAS_PUBLIC_SHARE:Public\\040Share {} fuse.rclone rw,nosuid,nodev 0 0\n",
            mp_sftp.display(),
            mp_smb_escaped,
        );

        let list = list_mounted(&proc_mounts, tmp.path());
        assert_eq!(list.len(), 2);

        assert_eq!(list[0].mount_point, mp_sftp);
        assert_eq!(list[0].address, "sftp://alex@nas.local/data");
        assert_eq!(list[0].title, "alex@nas.local");

        assert_eq!(list[1].mount_point, mp_smb);
        assert_eq!(list[1].title, "smb-nas-Public Share");
    }

    #[test]
    fn classifies_three_rclone_error_kinds() {
        let auth = classify_rclone_error(
            "2026/12/09 05:00:00 ERROR : Failed to create file system for \"FAVOR_SFTP:\": couldn't connect ssh: ssh: handshake failed: ssh: unable to authenticate, attempted methods [none password], no supported methods remain",
        );
        assert!(matches!(auth, MountError::AuthFailed(_)));

        let auth_ftp = classify_rclone_error("CRITICAL: Failed to create file system: 530 Login incorrect");
        assert!(matches!(auth_ftp, MountError::AuthFailed(_)));

        let unreachable = classify_rclone_error(
            "ERROR : dial tcp 192.168.99.99:22: connect: no route to host",
        );
        assert!(matches!(unreachable, MountError::HostUnreachable(_)));

        let dns = classify_rclone_error(
            "ERROR : Failed to create file system: dial tcp: lookup missing.local: no such host",
        );
        assert!(matches!(dns, MountError::HostUnreachable(_)));

        let share = classify_rclone_error(
            "ERROR : couldn't connect SMB: tree connect failed: response error: STATUS_BAD_NETWORK_NAME",
        );
        assert!(matches!(share, MountError::ShareNotFound(_)));
    }
}
