//! Hides who and where a report came from: user and host names, the home
//! folder, network addresses, hardware and account ids. Used by
//! `nyxov doctor` and the app's "Copy report".

use std::path::Path;

/// Whole-word matches of these are left alone (a user called "user" would
/// wreck every sentence); they are still hidden as path segments.
const COMMON: [&str; 12] = [
    "user",
    "admin",
    "administrator",
    "root",
    "test",
    "guest",
    "default",
    "steam",
    "game",
    "games",
    "gamer",
    "system",
];
/// System folders: a user with such a name is only hidden under `home/` or `Users/`.
const SYSTEM_DIRS: [&str; 16] = [
    "dev", "usr", "bin", "etc", "var", "tmp", "lib", "sys", "proc", "run", "root", "opt", "mnt",
    "srv", "boot", "sbin",
];

/// What identifies this machine and person.
#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub home: Option<String>,
    pub users: Vec<String>,
    pub hosts: Vec<String>,
    /// Optional custom save directory (outside `$HOME`) to replace with `<save_dir>`.
    pub save_dir: Option<String>,
}

impl Identity {
    /// Read from the environment, the home folder and the OS host name.
    pub fn detect() -> Self {
        let env = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let home = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        let mut users: Vec<String> = ["USERNAME", "USER"].iter().filter_map(|k| env(k)).collect();
        users.extend(
            home.as_deref()
                .and_then(|h| Path::new(h).file_name())
                .map(|n| n.to_string_lossy().into_owned()),
        );
        let hosts: Vec<String> = ["COMPUTERNAME", "HOSTNAME"]
            .iter()
            .filter_map(|k| env(k))
            .chain(unix_hostnames())
            .collect();
        let mut id = Identity {
            home,
            users,
            hosts,
            save_dir: None,
        };
        id.clean();
        id
    }

    /// Also scrub a custom save directory (outside `$HOME`) to `<save_dir>`.
    pub fn with_save_dir(mut self, dir: &Path) -> Self {
        let s = dir.to_string_lossy().into_owned();
        if s.len() > 1 && self.home.as_deref().is_none_or(|h| !s.starts_with(h)) {
            self.save_dir = Some(s);
        }
        self
    }

    /// Trim, add the short form of dotted host names, drop names under 2
    /// characters and duplicates.
    fn clean(&mut self) {
        let mut hosts = Vec::new();
        for h in &self.hosts {
            let h = h.trim();
            hosts.push(h.to_string());
            if let Some((short, _)) = h.split_once('.') {
                hosts.push(short.to_string());
            }
        }
        self.hosts = hosts;
        for list in [&mut self.users, &mut self.hosts] {
            for n in list.iter_mut() {
                *n = n.trim().to_string();
            }
            list.retain(|n| n.chars().count() >= 2);
            let mut seen: Vec<String> = Vec::new();
            list.retain(|n| {
                let k = n.to_lowercase();
                !seen.contains(&k) && {
                    seen.push(k);
                    true
                }
            });
        }
    }
}

/// The host name from `/etc/hostname` and the OS on Unix; none elsewhere
/// (Windows has `COMPUTERNAME`).
fn unix_hostnames() -> Vec<String> {
    #[cfg(unix)]
    {
        std::fs::read_to_string("/etc/hostname")
            .ok()
            .into_iter()
            .chain(os_hostname())
            .collect()
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

#[cfg(unix)]
fn os_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for `buf.len()` bytes.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

/// `text` with identifying details replaced (see the module docs).
pub fn redact(text: &str, id: &Identity) -> String {
    let ci = cfg!(windows);
    let mut out = text.to_string();
    if let Some(h) = id.home.as_deref().filter(|h| h.len() > 1) {
        let end = |_: &str, after: &str| !after.starts_with(is_word);
        out = replace_matching(&out, h, "~", ci, end);
        out = replace_matching(&out, &h.replace('\\', "/"), "~", ci, end);
        // As TOML and the debug output of Rust write it.
        out = replace_matching(&out, &h.replace('\\', r"\\"), "~", ci, end);
    }
    if let Some(s) = id.save_dir.as_deref().filter(|s| s.len() > 1) {
        let end = |_: &str, after: &str| !after.starts_with(is_word);
        out = replace_matching(&out, s, "<save_dir>", ci, end);
        out = replace_matching(&out, &s.replace('\\', "/"), "<save_dir>", ci, end);
        out = replace_matching(&out, &s.replace('\\', r"\\"), "<save_dir>", ci, end);
    }
    out = redact_serials(&out);
    out = redact_tokens(&out);
    for host in &id.hosts {
        out = replace_matching(&out, host, "<host>", true, |b, a| {
            whole_word(b, a) && !in_angles(b, a)
        });
    }
    for user in &id.users {
        let lower = user.to_lowercase();
        let long = user.chars().count() >= 4 && !COMMON.contains(&lower.as_str());
        out = replace_matching(&out, user, "<user>", true, |b, a| {
            if in_angles(b, a) {
                return false;
            }
            let sep = |c: char| c == '/' || c == '\\';
            let seg_end = a
                .chars()
                .next()
                .is_none_or(|c| sep(c) || c.is_whitespace() || "\"',;)".contains(c));
            let bl = b.to_ascii_lowercase();
            let under_home =
                bl.ends_with("/home/") || bl.ends_with("/users/") || bl.ends_with("\\users\\");
            let segment = b.ends_with(sep)
                && seg_end
                && (under_home || !SYSTEM_DIRS.contains(&lower.as_str()));
            segment || (long && whole_word(b, a))
        });
    }
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn whole_word(before: &str, after: &str) -> bool {
    !before.ends_with(is_word) && !after.starts_with(is_word)
}

/// Inside one of our own `<tags>`.
fn in_angles(before: &str, after: &str) -> bool {
    before.ends_with('<') && after.starts_with('>')
}

/// Replaces `needle` where `keep(text_before, text_after)` holds.
/// ASCII case-insensitive when `ci`.
fn replace_matching(
    text: &str,
    needle: &str,
    with: &str,
    ci: bool,
    keep: impl Fn(&str, &str) -> bool,
) -> String {
    let (hay, pat) = if ci {
        (text.to_ascii_lowercase(), needle.to_ascii_lowercase())
    } else {
        (text.to_string(), needle.to_string())
    };
    let mut out = String::new();
    let mut last = 0;
    let mut from = 0;
    while let Some(i) = hay[from..].find(&pat) {
        let start = from + i;
        let end = start + pat.len();
        if keep(&text[..start], &text[end..]) {
            out.push_str(&text[last..start]);
            out.push_str(with);
            last = end;
            from = end;
        } else {
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out.push_str(&text[last..]);
    out
}

/// `serial: X`, `SerialNumber=X`, `Serial No: X`: the value becomes `<serial>`.
fn redact_serials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let lc = line.to_ascii_lowercase();
        let b = lc.as_bytes();
        let mut last = 0;
        let mut from = 0;
        while let Some(i) = lc[from..].find("serial") {
            from += i + 6;
            let mut p = from;
            for s in ["number", " number", "_number", " no.", " no", "_no", "no"] {
                if lc[p..].starts_with(s) {
                    p += s.len();
                    break;
                }
            }
            let skip = |mut p: usize, set: &[u8]| {
                while p < b.len() && set.contains(&b[p]) {
                    p += 1;
                }
                p
            };
            p = skip(p, b" \"'");
            if p >= b.len() || !matches!(b[p], b':' | b'=') {
                continue;
            }
            let start = skip(p + 1, b" \"'");
            let mut end = start;
            while end < b.len() && !b[end].is_ascii_whitespace() && !b",\"'".contains(&b[end]) {
                end += 1;
            }
            if end > start && &line[start..end] != "<serial>" {
                out.push_str(&line[last..start]);
                out.push_str("<serial>");
                last = end;
                from = end;
            }
        }
        out.push_str(&line[last..]);
    }
    out
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || ".:-_@+%".contains(c)
}

/// Walks the text token by token and replaces addresses and ids.
fn redact_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let skip = rest.find(is_token_char).unwrap_or(rest.len());
        out.push_str(&rest[..skip]);
        rest = &rest[skip..];
        let n = rest.find(|c| !is_token_char(c)).unwrap_or(rest.len());
        let tok = &rest[..n];
        rest = &rest[n..];
        let core = tok.trim_end_matches(['.', ':', '-', '_', '%', '+']);
        let tail = &tok[core.len()..];
        let after_userdata = {
            let o = out.to_ascii_lowercase();
            o.ends_with("userdata/") || o.ends_with("userdata\\")
        };
        match classify(core, after_userdata) {
            Some(tag) => out.push_str(tag),
            None => match core.split_once(':').filter(|(ip, port)| {
                !port.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) && is_ipv4(ip)
            }) {
                Some((ip, port)) => {
                    out.push_str(if keep_ip(ip) { ip } else { "<ip>" });
                    out.push(':');
                    out.push_str(port);
                }
                None => out.push_str(core),
            },
        }
        out.push_str(tail);
    }
    out
}

fn classify(t: &str, after_userdata: bool) -> Option<&'static str> {
    let lc = t.to_ascii_lowercase();
    if t.contains('@') {
        let (local, domain) = t.split_once('@')?;
        let ok = !local.is_empty() && domain.contains('.') && !domain.starts_with('.');
        return ok.then_some("<email>");
    }
    if lc.starts_with("s-1-5-21-") && lc[2..].bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return Some("<sid>");
    }
    if is_uuid(lc.strip_prefix("gpu-").unwrap_or(&lc)) {
        return Some("<uuid>");
    }
    if is_mac(&lc) {
        return Some("<mac>");
    }
    if is_ipv4(t) {
        return (!keep_ip(t)).then_some("<ip>");
    }
    if is_ipv6(&lc) {
        return Some("<ip6>");
    }
    let digits = !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if digits && ((t.len() == 17 && t.starts_with("7656119")) || after_userdata) {
        return Some("<steamid>");
    }
    None
}

fn keep_ip(ip: &str) -> bool {
    ip == "127.0.0.1" || ip == "0.0.0.0"
}

fn is_ipv4(t: &str) -> bool {
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|p| {
            (1..=3).contains(&p.len())
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().is_ok_and(|n| n <= 255)
        })
}

fn is_ipv6(t: &str) -> bool {
    // A real address has `::` or all 8 groups; `12:34:56:78` is no address.
    let colons = t.matches(':').count();
    colons >= 3
        && (colons == 7 || t.contains("::"))
        && t.bytes().any(|b| b.is_ascii_hexdigit())
        && t.split(':')
            .all(|g| g.len() <= 4 && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_mac(t: &str) -> bool {
    [':', '-'].iter().any(|&sep| {
        let g: Vec<&str> = t.split(sep).collect();
        g.len() == 6
            && g.iter()
                .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

fn is_uuid(t: &str) -> bool {
    let g: Vec<&str> = t.split('-').collect();
    g.len() == 5
        && g.iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> Identity {
        let mut id = Identity {
            home: Some("/home/bobby".into()),
            users: vec!["bobby".into(), "Al".into()],
            hosts: vec!["DESKTOP-9X2K".into(), "rig.lan".into()],
            save_dir: Some("/mnt/clips".into()),
        };
        id.clean();
        id
    }

    fn r(t: &str) -> String {
        redact(t, &id())
    }

    #[test]
    fn escaped_windows_paths() {
        let id = Identity {
            home: Some(r"C:\Users\bobby".into()),
            users: Vec::new(),
            hosts: Vec::new(),
            save_dir: Some(r"D:\My Clips".into()),
        };
        let t = r#"save_dir: "D:\\My Clips\\CS2", log: "C:\\Users\\bobby\\x""#;
        assert_eq!(
            redact(t, &id),
            r#"save_dir: "<save_dir>\\CS2", log: "~\\x""#
        );
    }

    #[test]
    fn home_and_user() {
        assert_eq!(r("/home/bobby/Videos"), "~/Videos");
        assert_eq!(r("/mnt/clips/CS2/foo.mp4"), "<save_dir>/CS2/foo.mp4");
        assert_eq!(
            r("/mnt/users/bobby/x /mnt/Users/Al"),
            "/mnt/users/<user>/x /mnt/Users/<user>"
        );
        assert_eq!(r("owner bobby here"), "owner <user> here");
        assert_eq!(r("bobbys"), "bobbys");
        // Short user name: path segment only.
        assert_eq!(r("Al went; /x/Al/y"), "Al went; /x/<user>/y");
        let dev = Identity {
            home: Some("/home/dev".into()),
            users: vec!["dev".into()],
            ..Default::default()
        };
        assert_eq!(redact("/dev/dri /home/dev/x", &dev), "/dev/dri ~/x");
        let user = Identity {
            users: vec!["user".into()],
            ..Default::default()
        };
        assert_eq!(
            redact("user of /srv/user/x", &user),
            "user of /srv/<user>/x"
        );
    }

    #[test]
    fn windows_home() {
        let w = Identity {
            home: Some("C:\\Users\\Bob".into()),
            users: vec!["Bob".into()],
            ..Default::default()
        };
        for t in ["C:\\Users\\Bob\\x", "c:\\users\\bob\\x", "C:/Users/Bob/x"] {
            let out = redact(t, &w).to_lowercase().replace('\\', "/");
            if cfg!(windows) {
                assert_eq!(out, "~/x", "{t}");
            } else {
                assert!(!out.contains("bob") || t.contains("C:"), "{t}");
            }
        }
        assert_eq!(
            redact("C:\\Users\\Other\\Bob\\x", &w),
            "C:\\Users\\Other\\<user>\\x"
        );
    }

    #[test]
    fn hosts() {
        assert_eq!(
            r("host desktop-9x2k up, rig.lan, rig"),
            "host <host> up, <host>, <host>"
        );
        assert_eq!(r("rigging"), "rigging");
        assert_eq!(r("<ip> <user>"), "<ip> <user>");
    }

    #[test]
    fn addresses() {
        assert_eq!(
            r("a 192.0.2.20 b 127.0.0.1 0.0.0.0"),
            "a <ip> b 127.0.0.1 0.0.0.0"
        );
        assert_eq!(r("198.51.100.3:8080."), "<ip>:8080.");
        assert_eq!(
            r("fe80::1c2:3d4:5e6:7f8 and 2001:db8:0:0:0:0:0:1"),
            "<ip6> and <ip6>"
        );
        assert_eq!(r("aa:bb:cc:dd:ee:0f AA-BB-CC-DD-EE-0F"), "<mac> <mac>");
        assert_eq!(r("mail jo.doe+x@example.com."), "mail <email>.");
        assert_eq!(r("S-1-5-21-1004336348-1177238915-682003330-1001"), "<sid>");
    }

    #[test]
    fn ids() {
        assert_eq!(
            r("GPU-3f2a1b4c-0d5e-6f70-8192-a3b4c5d6e7f8 {123e4567-e89b-12d3-a456-426614174000}"),
            "<uuid> {<uuid>}"
        );
        assert_eq!(r("id 76561198012345678"), "id <steamid>");
        assert_eq!(
            r("Steam/userdata/12345678/config"),
            "Steam/userdata/<steamid>/config"
        );
        assert_eq!(r("Serial Number: ABC123XYZ"), "Serial Number: <serial>");
        assert_eq!(r("SerialNumber=ABC123,x=1"), "SerialNumber=<serial>,x=1");
        assert_eq!(
            r("\"serial\": \"S3Z9NB0K\"\nnext"),
            "\"serial\": \"<serial>\"\nnext"
        );
        assert_eq!(
            r("Serial No: 99-XX\nmodel Foo"),
            "Serial No: <serial>\nmodel Foo"
        );
    }

    #[test]
    fn leaves_normal_text() {
        let t = "driver 10.0.26300.10251 v0.2.0 62.28.104 at 12:34:56 on 2026-12-19 12:34:56.789 \
                 1920x1080 10de:1f08 0000:01:00.0 60 fps 45% 1.5 GiB 0x7ff6a1b2c3d4 \
                 crash at 0x7ffe:0x1:0x2 serial_port open 12:34:56:78 kernel 6.1.172";
        assert_eq!(r(t), t);
    }
}
