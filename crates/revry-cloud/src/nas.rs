use std::time::Duration;

use crate::error::CloudError;
use crate::rclone::{
    Rclone, rclone_error, read_ini_section, upsert_ini_section, validate_remote_name,
};

const PATH_KEY: &str = "revry_path";

/// Home lab remote types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NasKind {
    Sftp,
    WebDav,
    Smb,
    S3,
}

impl NasKind {
    pub const ALL: [Self; 4] = [Self::Sftp, Self::WebDav, Self::Smb, Self::S3];

    /// The name to show in the UI.
    pub fn label(self) -> &'static str {
        match self {
            Self::Sftp => "SFTP",
            Self::WebDav => "WebDAV",
            Self::Smb => "SMB",
            Self::S3 => "S3",
        }
    }

    pub fn rclone_type(self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::WebDav => "webdav",
            Self::Smb => "smb",
            Self::S3 => "s3",
        }
    }

    pub fn remote_name(self) -> String {
        format!("revry_{}", self.rclone_type())
    }
}

/// The secret field of the form.
#[derive(Clone)]
pub enum NasSecret {
    /// A password, or the S3 secret key.
    Password(String),
    /// A private key file path (SFTP only).
    KeyFile(String),
}

/// The 4-field form. For S3: `host` is the endpoint, `user` the access key,
/// the secret is the secret key, `path` is the bucket.
#[derive(Clone)]
pub struct NasForm {
    pub kind: NasKind,
    pub host: String,
    pub user: String,
    pub secret: NasSecret,
    pub path: String,
}

impl std::fmt::Debug for NasForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NasForm")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("user", &self.user)
            .field("secret", &"<hidden>")
            .field("path", &self.path)
            .finish()
    }
}

impl NasForm {
    /// The form with folder paths in rclone form (`/` separators, no outer
    /// slashes, except the leading one of an absolute SFTP path).
    /// A UNC host such as `\\nas\share` is split: the host stays, the share
    /// leads the path.
    pub fn normalized(&self) -> Self {
        let mut f = self.clone();
        f.host = f.host.trim().to_string();
        let absolute = f.path.trim().starts_with(['/', '\\']);
        f.path = clean_path(&f.path);
        // An SFTP path is relative to the login home unless it starts at `/`.
        if f.kind == NasKind::Sftp && absolute {
            f.path = format!("/{}", f.path);
        }
        if f.kind == NasKind::Smb {
            let h = f.host.replace('\\', "/");
            if let Some(unc) = h.strip_prefix("//") {
                let (host, share) = unc.split_once('/').unwrap_or((unc, ""));
                let share = clean_path(share);
                f.host = host.to_string();
                f.path = [share, f.path]
                    .iter()
                    .filter(|p| !p.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("/");
            }
        }
        f
    }
}

fn clean_path(p: &str) -> String {
    p.trim()
        .replace('\\', "/")
        .split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

impl Rclone {
    /// The folder the user chose for a remote (empty when none). Uploads go below it.
    pub fn remote_path(&self, remote: &str) -> String {
        read_ini_section(&self.config, remote)
            .ok()
            .and_then(|pairs| {
                pairs
                    .into_iter()
                    .find(|(k, _)| k == PATH_KEY)
                    .map(|(_, v)| v)
            })
            .unwrap_or_default()
    }

    /// Create or replace the NAS remote. Passwords go through `rclone obscure`.
    /// Writes the section directly to the private config file so secrets never enter `argv`.
    /// Returns the remote name.
    pub fn add_nas(&self, form: &NasForm) -> Result<String, CloudError> {
        let form = &form.normalized();
        let mut entries: Vec<(&str, String)> = vec![("type", form.kind.rclone_type().to_string())];
        match form.kind {
            NasKind::Sftp => {
                entries.push(("host", form.host.clone()));
                entries.push(("user", form.user.clone()));
                match &form.secret {
                    NasSecret::Password(p) => entries.push(("pass", self.obscure(p)?)),
                    NasSecret::KeyFile(k) => entries.push(("key_file", k.clone())),
                }
            }
            NasKind::WebDav => {
                entries.push(("url", form.host.clone()));
                entries.push(("vendor", "other".into()));
                entries.push(("user", form.user.clone()));
                entries.push(("pass", self.obscure(password(form)?)?));
            }
            NasKind::Smb => {
                entries.push(("host", form.host.clone()));
                entries.push(("user", form.user.clone()));
                entries.push(("pass", self.obscure(password(form)?)?));
            }
            NasKind::S3 => {
                // S3 secret keys are stored as plain text by rclone: no obscure.
                entries.push(("provider", "Other".into()));
                entries.push(("endpoint", form.host.clone()));
                entries.push(("access_key_id", form.user.clone()));
                entries.push(("secret_access_key", password(form)?.to_string()));
            }
        }
        // Not an rclone option: rclone ignores it, Revry reads it back.
        entries.push((PATH_KEY, form.path.clone()));
        let remote = form.kind.remote_name();
        let pairs: Vec<(&str, &str)> = entries.iter().map(|(k, v)| (*k, v.as_str())).collect();
        upsert_ini_section(&self.config, &remote, &pairs)?;
        Ok(remote)
    }

    /// Run `rclone lsd remote:path` with a timeout.
    pub fn test_connection(
        &self,
        remote: &str,
        path: &str,
        timeout: Duration,
    ) -> Result<(), CloudError> {
        validate_remote_name(remote)?;
        let target = format!("{remote}:{path}");
        let secs = format!("{}s", timeout.as_secs().max(1));
        let o = self.run(
            &[
                "lsd",
                "--contimeout",
                &secs,
                "--timeout",
                &secs,
                "--",
                &target,
            ],
            None,
            timeout + Duration::from_secs(2),
            "connection test",
        )?;
        if o.code == Some(0) {
            Ok(())
        } else {
            Err(rclone_error(&o))
        }
    }
}

fn password(form: &NasForm) -> Result<&str, CloudError> {
    match &form.secret {
        NasSecret::Password(p) => Ok(p),
        NasSecret::KeyFile(_) => Err(CloudError::Parse("a key file works only with SFTP".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(kind: NasKind, host: &str, path: &str) -> NasForm {
        NasForm {
            kind,
            host: host.into(),
            user: String::new(),
            secret: NasSecret::Password(String::new()),
            path: path.into(),
        }
    }

    #[test]
    fn paths_use_slashes_and_unc_hosts_split() {
        let f = form(NasKind::Smb, r"\\nas\share\clips", r"\a\b\").normalized();
        assert_eq!(
            (f.host.as_str(), f.path.as_str()),
            ("nas", "share/clips/a/b")
        );
        let f = form(NasKind::Smb, "nas", "/share/").normalized();
        assert_eq!((f.host.as_str(), f.path.as_str()), ("nas", "share"));
        let f = form(NasKind::Sftp, "nas", "").normalized();
        assert_eq!(f.path, "");
        // SFTP keeps an absolute path absolute; other kinds drop the slash.
        let f = form(NasKind::Sftp, "nas", "/srv/clips/").normalized();
        assert_eq!(f.path, "/srv/clips");
        let f = form(NasKind::Sftp, "nas", "clips").normalized();
        assert_eq!(f.path, "clips");
    }

    #[test]
    fn the_path_is_stored_with_the_remote() {
        let dir = tempfile::tempdir().unwrap();
        let rc = Rclone::new("rclone", dir.path().join("rclone.conf")).unwrap();
        let mut f = form(NasKind::S3, "https://s3.example", "bucket\\dir");
        f.secret = NasSecret::Password("k".into());
        let remote = rc.add_nas(&f).unwrap();
        assert_eq!(rc.remote_path(&remote), "bucket/dir");
        assert_eq!(rc.remote_path("missing"), "");
    }
}
