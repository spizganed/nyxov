use std::fmt;
use std::io;

/// Errors of the cloud bridge. Messages never hold tokens, secrets or arguments.
#[derive(Debug)]
pub enum CloudError {
    /// No `rclone` in `PATH` or next to the binary.
    RcloneNotFound,
    /// Google Drive needs a client ID and secret from the user or the app.
    DriveCredentialsRequired,
    /// A process or file error.
    Io(io::Error),
    /// `rclone` exited with an error.
    Rclone { code: Option<i32>, message: String },
    /// `rclone` printed output that Revry cannot read.
    Parse(String),
    /// The OAuth flow failed or needs an unsupported step.
    OAuth(String),
    /// A call ran longer than its limit. The process is killed.
    Timeout(&'static str),
    /// A link upload failed: network, host answer or file.
    Share(String),
    /// The caller cancelled an upload. The process is killed.
    Cancelled,
}

impl fmt::Display for CloudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RcloneNotFound => write!(f, "rclone not found in PATH or next to revry"),
            Self::DriveCredentialsRequired => write!(
                f,
                "Google Drive needs your own OAuth client ID and secret: rclone no longer \
                 ships a shared one. Create them in the Google Cloud console and enter them \
                 in Advanced settings"
            ),
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Rclone { code, message } => match code {
                Some(c) => write!(f, "rclone failed (exit {c}): {message}"),
                None => write!(f, "rclone failed: {message}"),
            },
            Self::Parse(m) => write!(f, "cannot read rclone output: {m}"),
            Self::OAuth(m) => write!(f, "oauth failed: {m}"),
            Self::Timeout(what) => write!(f, "timeout: {what}"),
            Self::Share(m) => write!(f, "{m}"),
            Self::Cancelled => write!(f, "upload cancelled"),
        }
    }
}

impl CloudError {
    /// True when the failure is a lost connection, not an answer of a server.
    pub fn is_network(&self) -> bool {
        match self {
            Self::Timeout(_) => true,
            Self::Share(m) => m.starts_with("cannot reach") || m.starts_with("no answer from"),
            _ => false,
        }
    }
}

/// A short line from a host or rclone failure text: the first line, without an
/// rclone log prefix, at most 120 characters. `None` for an empty text, a web
/// page or a JSON body: those mean nothing in a message.
pub(crate) fn short_answer(raw: &str) -> Option<String> {
    let t = raw.trim();
    let head: String = t.chars().take(200).collect::<String>().to_ascii_lowercase();
    if t.is_empty()
        || t.starts_with('<')
        || t.starts_with('{')
        || head.contains("<html")
        || head.contains("<!doctype")
    {
        return None;
    }
    let mut line = t.lines().next().unwrap_or("").trim();
    // `2026/12/17 01:02:03 ` (19 characters, then a space).
    let b = line.as_bytes();
    if b.len() > 20
        && b[..19].iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'/',
            10 => *c == b' ',
            13 | 16 => *c == b':',
            _ => c.is_ascii_digit(),
        })
    {
        line = line[19..].trim_start();
    }
    for level in ["CRITICAL", "ERROR", "NOTICE", "WARNING", "INFO", "DEBUG"] {
        if let Some(rest) = line.strip_prefix(level)
            && let Some(rest) = rest.trim_start().strip_prefix(':')
        {
            line = rest.trim_start();
            break;
        }
    }
    if line.is_empty() {
        return None;
    }
    Some(line.chars().take(120).collect())
}

impl std::error::Error for CloudError {}

impl From<io::Error> for CloudError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_answer_cleans_texts() {
        let ok = |s: &str| short_answer(s);
        assert_eq!(
            ok("2026/12/17 01:02:03 CRITICAL: Failed to x\nmore"),
            Some("Failed to x".into())
        );
        assert_eq!(ok("ERROR : f.mp4: boom"), Some("f.mp4: boom".into()));
        assert_eq!(ok("{\"error\":1}"), None);
        assert_eq!(ok("<!DOCTYPE html><html>"), None);
        assert_eq!(ok("  "), None);
        assert_eq!(ok(&"a".repeat(300)).unwrap().chars().count(), 120);
    }

    #[test]
    fn network_errors_are_told_apart() {
        assert!(CloudError::Timeout("x").is_network());
        assert!(CloudError::Share("cannot reach Catbox: dns".into()).is_network());
        assert!(!CloudError::Share("Catbox refused the file (HTTP 413)".into()).is_network());
    }
}
