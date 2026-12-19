use std::fmt;
use std::io;

/// Errors of a link upload. Messages never hold tokens or secrets.
#[derive(Debug)]
pub enum CloudError {
    /// A file error.
    Io(io::Error),
    /// The file cannot be sent as it is.
    Parse(String),
    /// A link upload failed: network, host answer or file.
    Share(String),
    /// The caller cancelled an upload.
    Cancelled,
}

impl fmt::Display for CloudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Parse(m) => write!(f, "{m}"),
            Self::Share(m) => write!(f, "{m}"),
            Self::Cancelled => write!(f, "upload cancelled"),
        }
    }
}

impl CloudError {
    /// True when the failure is a lost connection, not an answer of a server.
    pub fn is_network(&self) -> bool {
        matches!(self, Self::Share(m) if m.starts_with("cannot reach") || m.starts_with("no answer from"))
    }
}

/// A short line from a host answer: the first line, at most 120 characters.
/// `None` for an empty text, a web page or a JSON body: those mean nothing in
/// a message.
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
    let line = t.lines().next().unwrap_or("").trim();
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
        assert_eq!(ok("Failed to x\nmore"), Some("Failed to x".into()));
        assert_eq!(ok("{\"error\":1}"), None);
        assert_eq!(ok("<!DOCTYPE html><html>"), None);
        assert_eq!(ok("  "), None);
        assert_eq!(ok(&"a".repeat(300)).unwrap().chars().count(), 120);
    }

    #[test]
    fn network_errors_are_told_apart() {
        assert!(CloudError::Share("cannot reach Catbox: dns".into()).is_network());
        assert!(!CloudError::Share("Catbox refused the file (HTTP 413)".into()).is_network());
    }
}
