//! Direct capture on Linux: the switch puts the helper into the system by
//! itself. The desktop asks for the password (`pkexec`).

use std::process::Command;

use gpui_kit::Context;

use super::Setup;
use crate::i18n::{t, tf};

/// The setup that the switch started.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) enum DirectSetup {
    #[default]
    Idle,
    /// The desktop asks for the password, or the setup runs.
    Asking,
    /// The user has to log in again: a login keeps its groups.
    LoginAgain,
    Failed(String),
}

impl DirectSetup {
    pub(super) fn text(&self) -> Option<String> {
        Some(match self {
            Self::Idle => return None,
            Self::Asking => t("Waiting for your password.").into(),
            Self::LoginAgain => {
                t("Direct capture is set up. Log out and in again to use it.").into()
            }
            Self::Failed(why) => tf("Direct capture could not be set up: {0}", &[why]),
        })
    }
}

/// True when the switch can do the setup. Else the row shows the command.
pub(super) fn can_ask() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        cfg!(target_os = "linux")
            && std::env::var_os("PATH").is_some_and(|path| {
                std::env::split_paths(&path).any(|d| d.join("pkexec").is_file())
            })
    })
}

/// The program that root can start: the AppImage itself, because root cannot
/// read what it mounts for the user.
pub(super) fn program() -> Option<std::path::PathBuf> {
    std::env::var_os("APPIMAGE")
        .map(std::path::PathBuf::from)
        .or_else(|| Some(std::env::current_exe().ok()?.with_file_name("nyxov")))
}

/// Runs the setup when the helper is missing or old. `None`: nothing to do.
/// Blocks while the user types the password.
fn run() -> Option<DirectSetup> {
    #[cfg(target_os = "linux")]
    {
        use nyxov_kms::client::{Failure, check};
        match check() {
            Err(Failure::NotSetUp | Failure::WrongVersion) => {}
            Err(Failure::NotInGroup) => return Some(DirectSetup::LoginAgain),
            _ => return None,
        }
    }
    let failed = |why: String| Some(DirectSetup::Failed(why));
    let Some(program) = program() else {
        return failed("nyxov?".into());
    };
    let out = match Command::new("pkexec")
        .arg(program)
        .arg("setup-direct-capture")
        .output()
    {
        Ok(out) => out,
        Err(e) => return failed(e.to_string()),
    };
    match out.status.code() {
        Some(0) => Some(DirectSetup::LoginAgain),
        // 126: the user closed the window. 127: no right, or a wrong password.
        Some(126 | 127) => failed(t("no password was given.").into()),
        _ => {
            let text = String::from_utf8_lossy(&out.stderr);
            let last = text.lines().rev().find(|l| !l.trim().is_empty());
            failed(last.unwrap_or("?").trim().to_owned())
        }
    }
}

impl Setup {
    /// After the switch went on: set the helper up. When that fails the
    /// switch goes off again.
    pub(super) fn set_up_direct(&mut self, cx: &mut Context<Self>) {
        // Off in tests.
        if !self.opts.background || !can_ask() || self.direct_setup == DirectSetup::Asking {
            return;
        }
        self.direct_setup = DirectSetup::Asking;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = cx.background_executor().spawn(async { run() }).await;
            let _ = this.update(cx, |this, cx| {
                this.direct_setup = done.unwrap_or_default();
                if matches!(this.direct_setup, DirectSetup::Failed(_)) {
                    this.edit(cx, |c| c.direct_capture = false);
                }
                cx.notify();
            });
        })
        .detach();
    }
}
