//! The Streamable account in the keyring of the system: the Secret Service on
//! Linux (KWallet, GNOME Keyring, KeePassXC), the Credential Manager on
//! Windows. Nothing of it is in a file of Nyxov but the user name.
//!
//! All calls block, and the keyring can ask the user to unlock it.

use nyxov_cloud::Login;

pub type Result<T> = std::result::Result<T, String>;

pub fn save(login: &Login) -> Result<()> {
    sys::save(login).map_err(|e| e.to_string())
}

/// `None`: no account is stored.
pub fn load() -> Result<Option<Login>> {
    sys::load().map_err(|e| e.to_string())
}

pub fn delete() -> Result<()> {
    sys::delete().map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
mod sys {
    use super::Login;
    use std::collections::HashMap;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

    type Error = Box<dyn std::error::Error>;
    type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

    const NAME: &str = "org.freedesktop.secrets";
    const ITEM: &str = "org.freedesktop.Secret.Item";

    struct Service {
        conn: Connection,
        session: OwnedObjectPath,
    }

    fn attributes(user: Option<&str>) -> HashMap<&str, &str> {
        let mut a = HashMap::from([("application", "nyxov"), ("service", "streamable")]);
        a.extend(user.map(|u| ("username", u)));
        a
    }

    impl Service {
        fn open() -> Result<Self, Error> {
            let conn = Connection::session()?;
            let service = proxy(&conn, "/org/freedesktop/secrets", "Service")?;
            // The session bus belongs to the user, so no second encryption.
            let (_, session): (OwnedValue, OwnedObjectPath) =
                service.call("OpenSession", &("plain", Value::from("")))?;
            Ok(Self { conn, session })
        }

        fn at<'a>(&self, path: &'a str, what: &'a str) -> Result<Proxy<'a>, Error> {
            proxy(&self.conn, path, what)
        }

        /// Let the user answer the dialog of the keyring, when it has one.
        fn prompt(&self, path: &ObjectPath<'_>) -> Result<(), Error> {
            if path.as_str() == "/" {
                return Ok(());
            }
            let prompt = self.at(path.as_str(), "Prompt")?;
            let mut done = prompt.receive_signal("Completed")?;
            prompt.call::<_, _, ()>("Prompt", &"")?;
            let answer = done.next().ok_or("the keyring gave no answer")?;
            let (dismissed, _): (bool, OwnedValue) = answer.body().deserialize()?;
            match dismissed {
                true => Err("the keyring stays locked".into()),
                false => Ok(()),
            }
        }

        fn unlock(&self, paths: &[OwnedObjectPath]) -> Result<(), Error> {
            let service = self.at("/org/freedesktop/secrets", "Service")?;
            let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
                service.call("Unlock", &(paths,))?;
            self.prompt(&prompt)
        }

        fn items(&self) -> Result<Vec<OwnedObjectPath>, Error> {
            let service = self.at("/org/freedesktop/secrets", "Service")?;
            let (mut open, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
                service.call("SearchItems", &(attributes(None),))?;
            if !locked.is_empty() {
                self.unlock(&locked)?;
                open.extend(locked);
            }
            Ok(open)
        }
    }

    fn proxy<'a>(conn: &Connection, path: &'a str, what: &str) -> Result<Proxy<'a>, Error> {
        let interface = format!("org.freedesktop.Secret.{what}");
        Ok(Proxy::new(conn, NAME, path, interface)?)
    }

    pub fn save(login: &Login) -> Result<(), Error> {
        let s = Service::open()?;
        // One account: an old one with another name goes first.
        remove(&s)?;
        let service = s.at("/org/freedesktop/secrets", "Service")?;
        let home: OwnedObjectPath = service.call("ReadAlias", &("default",))?;
        if home.as_str() == "/" {
            return Err("it has no default keyring".into());
        }
        s.unlock(std::slice::from_ref(&home))?;
        let label = format!("{ITEM}.Label");
        let attrs = format!("{ITEM}.Attributes");
        let props = HashMap::from([
            (label.as_str(), Value::from("Nyxov: Streamable")),
            (attrs.as_str(), Value::from(attributes(Some(&login.user)))),
        ]);
        let secret = (
            &s.session,
            Vec::<u8>::new(),
            login.password.as_bytes(),
            "text/plain",
        );
        let home = s.at(home.as_str(), "Collection")?;
        let (_, prompt): (OwnedObjectPath, OwnedObjectPath) =
            home.call("CreateItem", &(props, secret, true))?;
        s.prompt(&prompt)
    }

    pub fn load() -> Result<Option<Login>, Error> {
        let s = Service::open()?;
        let Some(path) = s.items()?.into_iter().next() else {
            return Ok(None);
        };
        let item = s.at(path.as_str(), "Item")?;
        let attrs: HashMap<String, String> = item.get_property("Attributes")?;
        let ((_, _, password, _),): (Secret,) = item.call("GetSecret", &(&s.session,))?;
        Ok(attrs.get("username").map(|user| Login {
            user: user.clone(),
            password: String::from_utf8_lossy(&password).into_owned(),
        }))
    }

    fn remove(s: &Service) -> Result<(), Error> {
        for path in s.items()? {
            let prompt: OwnedObjectPath = s.at(path.as_str(), "Item")?.call("Delete", &())?;
            s.prompt(&prompt)?;
        }
        Ok(())
    }

    pub fn delete() -> Result<(), Error> {
        remove(&Service::open()?)
    }
}

#[cfg(target_os = "windows")]
mod sys {
    use super::Login;
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };
    use windows::core::{HSTRING, PWSTR, Result};

    fn target() -> HSTRING {
        HSTRING::from("Nyxov/Streamable")
    }

    pub fn save(login: &Login) -> Result<()> {
        let mut name: Vec<u16> = target().iter().copied().chain([0]).collect();
        let mut user: Vec<u16> = login.user.encode_utf16().chain([0]).collect();
        let mut password = login.password.clone().into_bytes();
        let c = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            UserName: PWSTR(user.as_mut_ptr()),
            CredentialBlobSize: password.len() as u32,
            CredentialBlob: password.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: all pointers of `c` are valid during the call, which only
        // reads them.
        unsafe { CredWriteW(&c, 0) }
    }

    pub fn load() -> Result<Option<Login>> {
        let mut c = std::ptr::null_mut();
        // SAFETY: `c` is a valid out pointer. After a success it points to a
        // credential until `CredFree`.
        unsafe {
            match CredReadW(&target(), CRED_TYPE_GENERIC, None, &mut c) {
                Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
                r => r?,
            }
            let blob = match (*c).CredentialBlobSize as usize {
                0 => &[][..],
                n => std::slice::from_raw_parts((*c).CredentialBlob, n),
            };
            let login = Login {
                user: (*c).UserName.to_string().unwrap_or_default(),
                password: String::from_utf8_lossy(blob).into_owned(),
            };
            CredFree(c.cast());
            Ok(Some(login))
        }
    }

    pub fn delete() -> Result<()> {
        // SAFETY: the name lives during the call.
        match unsafe { CredDeleteW(&target(), CRED_TYPE_GENERIC, None) } {
            Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
            r => r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes into the real keyring, which can ask to unlock.
    #[test]
    #[ignore = "needs a keyring"]
    fn the_keyring_gives_the_account_back() {
        assert_eq!(load().unwrap(), None, "a real account is stored");
        for user in ["a@example.com", "b@example.com"] {
            let login = Login {
                user: user.into(),
                password: "pä:ss wörd".into(),
            };
            save(&login).unwrap();
            assert!(load().unwrap() == Some(login));
        }
        delete().unwrap();
        assert_eq!(load().unwrap(), None);
        delete().unwrap();
    }
}
