//! Anonymous link upload to a free host (see [`ShareHost`]). One blocking
//! HTTPS POST with a streamed multipart body. Litterbox and Catbox answer
//! with the link as plain text, the others with JSON.
//!
//! The upload takes any file path: to share an edited clip, export or
//! shrink it to a file first, then pass that file.

use std::fs::File;
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, SendBody};

use crate::error::{CloudError, short_answer};

const MIB: u64 = 1024 * 1024;

/// One progress report of an upload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    pub bytes: u64,
    pub total_bytes: u64,
}

impl Progress {
    /// Percent done, 0 to 100.
    pub fn percent(&self) -> u8 {
        if self.total_bytes == 0 {
            return 0;
        }
        (self.bytes.saturating_mul(100) / self.total_bytes).min(100) as u8
    }
}

/// How long Litterbox keeps the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expiry {
    Hour1,
    Hours12,
    Hours24,
    Hours72,
}

impl Expiry {
    pub const ALL: [Expiry; 4] = [Self::Hour1, Self::Hours12, Self::Hours24, Self::Hours72];

    /// The `time` field value of the API.
    pub fn api(self) -> &'static str {
        match self {
            Self::Hour1 => "1h",
            Self::Hours12 => "12h",
            Self::Hours24 => "24h",
            Self::Hours72 => "72h",
        }
    }

    /// The text for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Self::Hour1 => "1 h",
            Self::Hours12 => "12 h",
            Self::Hours24 => "24 h",
            Self::Hours72 => "72 h",
        }
    }
}

/// A link host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareHost {
    Litterbox(Expiry),
    Catbox,
    /// Anonymous upload into a new guest account and public folder. The
    /// link is a download page.
    Gofile,
    /// Permanent, a direct link to the file.
    Pomf,
    /// The link is a page with the video, for 30 days.
    Quax,
    /// The link is a download page, for two days.
    Tmpfiles,
    /// The account of the user (see [`Login`]). The link is a page with the
    /// video. Not an official way in: Streamable documents no upload.
    Streamable,
}

/// The account for [`ShareHost::Streamable`].
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub user: String,
    pub password: String,
}

/// The password never gets into a log.
impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Login(..)")
    }
}

impl Login {
    /// The `Authorization` header (HTTP basic).
    fn header(&self) -> String {
        const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let text = format!("{}:{}", self.user, self.password);
        let mut out = String::from("Basic ");
        for part in text.as_bytes().chunks(3) {
            let word = (0..3).fold(0, |w, i| {
                w << 8 | u32::from(part.get(i).copied().unwrap_or(0))
            });
            for i in 0..4 {
                out.push(match i <= part.len() {
                    true => char::from(SET[(word >> (18 - 6 * i) & 63) as usize]),
                    false => '=',
                });
            }
        }
        out
    }
}

impl ShareHost {
    pub fn name(self) -> &'static str {
        match self {
            Self::Litterbox(_) => "Litterbox",
            Self::Catbox => "Catbox",
            Self::Gofile => "Gofile",
            Self::Pomf => "Pomf",
            Self::Quax => "qu.ax",
            Self::Tmpfiles => "tmpfiles",
            Self::Streamable => "Streamable",
        }
    }

    /// Biggest file the host takes, in bytes.
    pub fn limit(self) -> u64 {
        match self {
            Self::Litterbox(_) | Self::Pomf => 1024 * MIB,
            Self::Catbox => 200 * MIB,
            Self::Quax => 256 * MIB,
            Self::Tmpfiles => 100 * MIB,
            // The free plan. It also takes at most 10 minutes.
            Self::Streamable => 250 * MIB,
            // The API documents no file size limit.
            Self::Gofile => u64::MAX,
        }
    }

    /// The limit as text; `None` when the host has none.
    pub fn limit_label(self) -> Option<&'static str> {
        Some(match self {
            Self::Litterbox(_) | Self::Pomf => "1 GB",
            Self::Catbox => "200 MB",
            Self::Quax => "256 MB",
            Self::Tmpfiles => "100 MB",
            Self::Streamable => "250 MB",
            Self::Gofile => return None,
        })
    }

    /// Whether the host takes a file with this extension.
    pub fn takes(self, ext: &str) -> bool {
        self != Self::Quax || ["mp4", "webm", "gif"].contains(&ext)
    }

    /// Form fields before the file.
    fn fields(self) -> Vec<(&'static str, &'static str)> {
        match self {
            Self::Litterbox(t) => vec![("reqtype", "fileupload"), ("time", t.api())],
            Self::Catbox => vec![("reqtype", "fileupload")],
            Self::Gofile | Self::Pomf | Self::Streamable => Vec::new(),
            // Days.
            Self::Quax => vec![("expiry", "30")],
            // Seconds: the longest it takes.
            Self::Tmpfiles => vec![("expire", "172800")],
        }
    }

    /// Form field name of the file part.
    fn file_field(self) -> &'static str {
        match self {
            Self::Gofile | Self::Tmpfiles | Self::Streamable => "file",
            Self::Pomf | Self::Quax => "files[]",
            Self::Litterbox(_) | Self::Catbox => "fileToUpload",
        }
    }

    /// The link in the answer of the host.
    fn parse_answer(self, body: &str) -> Result<String, CloudError> {
        match self {
            Self::Gofile => parse_json(body, "/data/downloadPage"),
            Self::Tmpfiles => parse_json(body, "/data/url"),
            Self::Streamable => parse_shortcode(body),
            Self::Pomf | Self::Quax => parse_json(body, "/files/0/url"),
            Self::Litterbox(_) | Self::Catbox => parse_url(body),
        }
    }

    /// Why a file of `bytes` cannot go to this host, or `None`.
    pub fn block(self, bytes: u64) -> Option<String> {
        (bytes > self.limit()).then(|| {
            format!(
                "The clip is {}. {} takes up to {}.",
                size_text(bytes),
                self.name(),
                self.limit_label().unwrap_or_default()
            )
        })
    }
}

/// The API addresses. Tests point them at a local server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareHosts {
    pub litterbox: String,
    pub catbox: String,
    pub gofile: String,
    pub pomf: String,
    pub quax: String,
    pub tmpfiles: String,
    pub streamable: String,
}

impl Default for ShareHosts {
    fn default() -> Self {
        Self {
            litterbox: "https://litterbox.catbox.moe/resources/internals/api.php".into(),
            catbox: "https://catbox.moe/user/api.php".into(),
            // The upload fleet picks the closest region.
            gofile: "https://upload.gofile.io/uploadfile".into(),
            pomf: "https://pomf.lain.la/upload.php".into(),
            quax: "https://qu.ax/upload".into(),
            tmpfiles: "https://tmpfiles.org/api/v1/upload".into(),
            streamable: "https://api.streamable.com/upload".into(),
        }
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * MIB {
        format!("{:.1} GB", bytes as f64 / (1024 * MIB) as f64)
    } else {
        format!("{} MB", bytes.div_ceil(MIB))
    }
}

/// The multipart body around the file: bytes before it and bytes after it.
fn multipart(
    boundary: &str,
    fields: &[(&str, &str)],
    file_field: &str,
    file_name: &str,
) -> (Vec<u8>, Vec<u8>) {
    let mut head = String::new();
    for (k, v) in fields {
        head.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
        ));
    }
    let safe: String = file_name
        .chars()
        .map(|c| {
            if matches!(c, '"' | '\r' | '\n' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    head.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{file_field}\"; \
         filename=\"{safe}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    ));
    (
        head.into_bytes(),
        format!("\r\n--{boundary}--\r\n").into_bytes(),
    )
}

/// The link in the answer of a host. A host error is plain text too, so
/// anything that is not an `https://` link is an error.
fn parse_url(body: &str) -> Result<String, CloudError> {
    let t = body.trim();
    if t.starts_with("https://") && !t.contains(char::is_whitespace) {
        return Ok(t.to_string());
    }
    Err(CloudError::Share(match short_answer(t) {
        Some(answer) => format!("the host answered: {answer}"),
        None => "the host sent no link".into(),
    }))
}

/// The link at `at` of a JSON answer. An answer without it gives its
/// `message` or `status` as the error.
fn parse_json(body: &str, at: &str) -> Result<String, CloudError> {
    let v: serde_json::Value = serde_json::from_str(body.trim()).map_err(|_| {
        CloudError::Share(match short_answer(body) {
            Some(answer) => format!("the host answered: {answer}"),
            None => "the host sent no link".into(),
        })
    })?;
    match v.pointer(at).and_then(|l| l.as_str()) {
        Some(link) if link.starts_with("https://") && !link.contains(char::is_whitespace) => {
            Ok(link.to_string())
        }
        _ => {
            let why = ["message", "description", "status"]
                .into_iter()
                .filter_map(|key| v[key].as_str())
                .find(|text| !["ok", "success"].contains(text))
                .and_then(short_answer);
            Err(CloudError::Share(match why {
                Some(why) => format!("the host answered: {why}"),
                None => "the host sent no link".into(),
            }))
        }
    }
}

/// The link of a Streamable answer: `{"shortcode": "abc12", "status": 1}`.
fn parse_shortcode(body: &str) -> Result<String, CloudError> {
    let v: serde_json::Value = serde_json::from_str(body.trim()).unwrap_or_default();
    match v["shortcode"].as_str() {
        Some(code) if !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric()) => {
            Ok(format!("https://streamable.com/{code}"))
        }
        _ => Err(CloudError::Share("the host sent no link".into())),
    }
}

/// Whether Streamable takes this account. It sends no file.
pub fn check_login(hosts: &ShareHosts, login: &Login) -> Result<bool, CloudError> {
    let sent = agent(Duration::from_secs(20))
        .post(&hosts.streamable)
        .header("Authorization", login.header())
        .send_empty();
    match sent {
        // Without a file a good account gets another error.
        Ok(r) => match r.status().as_u16() {
            401 | 403 => Ok(false),
            500..=599 => Err(CloudError::Share(
                "The host is having problems, so wait a bit.".into(),
            )),
            _ => Ok(true),
        },
        Err(e) => Err(CloudError::Share(format!("cannot reach Streamable: {e}"))),
    }
}

/// A short hint for the HTTP status of a refused upload.
fn status_hint(status: u16) -> Option<&'static str> {
    match status {
        401 => Some("The host does not accept the account."),
        413 => Some("The file is too big for this host."),
        429 => Some("Too many uploads. Wait a minute."),
        403 => Some("The host blocked the upload."),
        500..=599 => Some("The host is having problems, so wait a bit."),
        _ => None,
    }
}

/// Counts the bytes of the file, reports them and stops on cancel.
struct Counting<'a, R> {
    inner: R,
    sent: u64,
    total: u64,
    on_progress: &'a mut dyn FnMut(Progress),
    cancel: &'a AtomicBool,
    /// Dropped once the whole file is on the wire: ends the cancel watch.
    sending: Option<mpsc::Sender<()>>,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.inner.read(buf)?;
        if n == 0 {
            self.sending = None;
        }
        self.sent += n as u64;
        (self.on_progress)(Progress {
            bytes: self.sent,
            total_bytes: self.total,
        });
        Ok(n)
    }
}

// ring has no post-quantum key exchange, which rustls flags as deprecated.
// The classic exchange is enough for a public link host.
#[allow(deprecated)]
fn agent(send_body: Duration) -> Agent {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::WebPki)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let config = Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_send_body(Some(send_body))
        // Ends a dead upload long before the budget above.
        .timeout_per_write(Some(Duration::from_secs(60)))
        // The host reads the whole file before it answers.
        .timeout_recv_response(Some(Duration::from_secs(300)))
        .build();
    Agent::new_with_config(config)
}

fn boundary() -> String {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("nyxov-{t:x}-{:x}", std::process::id())
}

/// Upload `file` to `host` and return the public link. `on_progress` runs
/// for each chunk. Only Streamable needs `login`. When `cancel` becomes true the call ends with `Cancelled`.
pub fn share(
    hosts: &ShareHosts,
    host: ShareHost,
    login: Option<&Login>,
    file: &Path,
    on_progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<String, CloudError> {
    let f = File::open(file)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(CloudError::Share("only regular files can be shared".into()));
    }
    let bytes = meta.len();
    if let Some(why) = host.block(bytes) {
        return Err(CloudError::Share(why));
    }
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| CloudError::Parse("local file has no name".into()))?;
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !host.takes(&ext.to_ascii_lowercase()) {
        return Err(CloudError::Share(format!(
            "{} takes no {ext} files",
            host.name()
        )));
    }
    let b = boundary();
    let (head, tail) = multipart(&b, &host.fields(), host.file_field(), name);
    let total = (head.len() as u64) + bytes + (tail.len() as u64);
    let url = match host {
        ShareHost::Litterbox(_) => &hosts.litterbox,
        ShareHost::Catbox => &hosts.catbox,
        ShareHost::Gofile => &hosts.gofile,
        ShareHost::Pomf => &hosts.pomf,
        ShareHost::Quax => &hosts.quax,
        ShareHost::Tmpfiles => &hosts.tmpfiles,
        ShareHost::Streamable => &hosts.streamable,
    };
    let login = match (host, login) {
        (ShareHost::Streamable, None) => {
            return Err(CloudError::Share("no account is connected".into()));
        }
        // No other host may see the account.
        (ShareHost::Streamable, login) => login.map(Login::header),
        _ => None,
    };
    // Stalled writes end the call; the budget grows with the file (assumes at least 100 KB/s).
    let send_budget = Duration::from_secs(120 + total / 100_000);
    let agent = agent(send_budget);
    let watched = agent.clone();
    let (sending, sent) = mpsc::channel();
    let sent = std::thread::scope(|s| {
        // `Counting` sees no cancel while a socket write blocks, so this
        // thread closes the socket.
        s.spawn(move || {
            while sent.recv_timeout(Duration::from_millis(100))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                if cancel.load(Ordering::Relaxed) {
                    watched.shutdown();
                    return;
                }
            }
        });
        let mut body = Cursor::new(head)
            .chain(Counting {
                inner: f.take(bytes),
                sent: 0,
                total: bytes,
                on_progress,
                cancel,
                sending: Some(sending),
            })
            .chain(Cursor::new(tail));
        let mut post = agent.post(url);
        if let Some(login) = login {
            post = post.header("Authorization", login);
        }
        post.header("Content-Type", format!("multipart/form-data; boundary={b}"))
            .header("Content-Length", total.to_string())
            .send(SendBody::from_reader(&mut body))
    });
    // A finished upload is public already: keep its link even after a late cancel.
    let mut resp = match sent {
        Ok(r) => r,
        Err(_) if cancel.load(Ordering::Relaxed) => return Err(CloudError::Cancelled),
        Err(e) => {
            log::warn!(
                "upload of {name} to {}: cannot reach host: {e}",
                host.name()
            );
            return Err(CloudError::Share(format!(
                "cannot reach {}: {e}",
                host.name()
            )));
        }
    };
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().map_err(|e| {
        log::warn!(
            "upload of {name} to {}: HTTP {status}, no answer: {e}",
            host.name()
        );
        CloudError::Share(format!("no answer from {}: {e}", host.name()))
    })?;
    if !(200..300).contains(&status) {
        log::warn!(
            "upload of {name} to {}: HTTP {status}, answer: {:?}",
            host.name(),
            text.trim().chars().take(120).collect::<String>()
        );
        let mut msg = format!("{} refused the file (HTTP {status})", host.name());
        if let Some(hint) = status_hint(status) {
            msg = format!("{msg}. {hint}");
        } else if let Some(answer) = short_answer(&text) {
            msg = format!("{msg}: {answer}");
        }
        return Err(CloudError::Share(msg));
    }
    host.parse_answer(&text).inspect_err(|e| {
        log::warn!("upload of {name} to {}: HTTP {status}, {e}", host.name());
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_has_fields_then_the_file_part() {
        let (head, tail) = multipart(
            "B",
            &ShareHost::Litterbox(Expiry::Hours24).fields(),
            "fileToUpload",
            "my \"clip\".mp4",
        );
        let head = String::from_utf8(head).unwrap();
        assert_eq!(
            head,
            "--B\r\nContent-Disposition: form-data; name=\"reqtype\"\r\n\r\nfileupload\r\n\
             --B\r\nContent-Disposition: form-data; name=\"time\"\r\n\r\n24h\r\n\
             --B\r\nContent-Disposition: form-data; name=\"fileToUpload\"; \
             filename=\"my _clip_.mp4\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        );
        assert_eq!(tail, b"\r\n--B--\r\n");
    }

    #[test]
    fn catbox_sends_no_time_field() {
        assert_eq!(ShareHost::Catbox.fields(), [("reqtype", "fileupload")]);
        let times: Vec<_> = Expiry::ALL.iter().map(|e| e.api()).collect();
        assert_eq!(times, ["1h", "12h", "24h", "72h"]);
    }

    #[test]
    fn limits_block_with_a_reason() {
        let lit = ShareHost::Litterbox(Expiry::Hour1);
        assert_eq!(lit.block(1024 * MIB), None);
        assert!(lit.block(1024 * MIB + 1).unwrap().contains("up to 1 GB"));
        assert_eq!(ShareHost::Catbox.block(200 * MIB), None);
        let why = ShareHost::Catbox.block(300 * MIB).unwrap();
        assert_eq!(why, "The clip is 300 MB. Catbox takes up to 200 MB.");
        assert!(
            ShareHost::Catbox
                .block(2048 * MIB)
                .unwrap()
                .contains("2.0 GB")
        );
    }

    #[test]
    fn answer_must_be_one_https_link() {
        assert_eq!(
            parse_url(" https://litter.catbox.moe/ab12.mp4\n").unwrap(),
            "https://litter.catbox.moe/ab12.mp4"
        );
        for bad in [
            "",
            "No file",
            "http://x.y/a",
            "https://a b",
            "https://a\nhttps://b",
        ] {
            assert!(matches!(parse_url(bad), Err(CloudError::Share(_))), "{bad}");
        }
    }

    #[test]
    fn gofile_sends_only_the_file_part() {
        let host = ShareHost::Gofile;
        let (head, _) = multipart("B", &host.fields(), host.file_field(), "clip.webm");
        assert_eq!(
            String::from_utf8(head).unwrap(),
            "--B\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"clip.webm\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        );
        assert_eq!(host.block(50 * 1024 * MIB), None);
    }

    #[test]
    fn gofile_answer_gives_the_download_page() {
        let ok = r#"{"status":"ok","data":{"id":"d4c5","type":"file",
            "downloadPage":"https://gofile.io/d/x7k2p9Qm","guestToken":"t"}}"#;
        assert_eq!(
            ShareHost::Gofile.parse_answer(ok).unwrap(),
            "https://gofile.io/d/x7k2p9Qm"
        );
        let gofile = |body| ShareHost::Gofile.parse_answer(body);
        let Err(CloudError::Share(msg)) = gofile(r#"{"status":"error-limits"}"#) else {
            panic!("an error status is no link");
        };
        assert_eq!(msg, "the host answered: error-limits");
        for bad in [
            "",
            "https://gofile.io/d/x",
            r#"{"status":"ok","data":{}}"#,
            r#"{"status":"ok","data":{"downloadPage":"http://gofile.io/d/x"}}"#,
        ] {
            assert!(matches!(gofile(bad), Err(CloudError::Share(_))), "{bad}");
        }
    }

    /// The answers are real ones of 2026-12-23.
    #[test]
    fn json_hosts_give_their_link_or_their_reason() {
        let pomf = r#"{"success": true, "files": [{"hash": "87", "name": "t.mp4",
            "url": "https:\/\/pomf2.lain.la\/f\/968huvfc.mp4", "size": 7099}]}"#;
        let quax = r#"{"files":[{"duplicate":false,"expires":1800645741,
            "url":"https://qu.ax/rT89l"}],"success":true}"#;
        let tmp = r#"{"status":"success","data":{"url":"https://tmpfiles.org/wu/c.mp4"}}"#;
        for (host, body, link) in [
            (
                ShareHost::Pomf,
                pomf,
                "https://pomf2.lain.la/f/968huvfc.mp4",
            ),
            (ShareHost::Quax, quax, "https://qu.ax/rT89l"),
            (ShareHost::Tmpfiles, tmp, "https://tmpfiles.org/wu/c.mp4"),
        ] {
            assert_eq!(host.parse_answer(body).unwrap(), link);
        }
        let bad = r#"{"status":"error","message":"Invalid file name."}"#;
        let Err(CloudError::Share(msg)) = ShareHost::Tmpfiles.parse_answer(bad) else {
            panic!("an error is no link");
        };
        assert_eq!(msg, "the host answered: Invalid file name.");
        assert!(ShareHost::Quax.takes("mp4") && !ShareHost::Quax.takes("mkv"));
        assert!(ShareHost::Pomf.takes("mkv"));
    }

    #[test]
    fn statuses_get_a_hint() {
        assert_eq!(
            status_hint(522),
            Some("The host is having problems, so wait a bit.")
        );
        assert_eq!(status_hint(413), Some("The file is too big for this host."));
        assert_eq!(status_hint(404), None);
    }

    #[test]
    fn a_web_page_answer_is_not_shown() {
        let page = "<!DOCTYPE html>\n<html><head><title>502</title></head></html>";
        assert_eq!(short_answer(page), None);
        assert_eq!(short_answer("  <html>x</html>"), None);
        assert_eq!(short_answer(""), None);
        assert_eq!(
            short_answer("File too large.\nmore"),
            Some("File too large.".into())
        );
        let Err(CloudError::Share(msg)) = parse_url(page) else {
            panic!("a page is no link");
        };
        assert!(!msg.contains('<'), "{msg}");
    }
}
