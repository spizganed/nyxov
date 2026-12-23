//! Diagnostics, the report export, the logs folder and the uninstall.

use super::*;

impl Setup {
    pub(super) fn run_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.diagnostics = Diagnostics::Running;
        self.diagnostics_copied = false;
        self.diagnostics_error = None;
        self.diagnostics_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::daemon::run_doctor(false) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.diagnostics = match result {
                    Ok(out) => Diagnostics::Ready(out),
                    Err(e) => Diagnostics::Failed(e),
                };
                this.diagnostics_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Run `nyxov doctor fast` for the self-check card.
    pub(super) fn run_selfcheck(&mut self, cx: &mut Context<Self>) {
        self.selfcheck = Diagnostics::Running;
        self.selfcheck_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { crate::daemon::run_selfcheck() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.selfcheck = match result {
                    Ok(out) => Diagnostics::Ready(out),
                    Err(e) => Diagnostics::Failed(e),
                };
                this.selfcheck_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Run the full report in the background, then copy it (`save` false)
    /// or write it to `nyxov-report-<date>.txt` next to the clips (or in
    /// Downloads when that folder is missing).
    pub(super) fn export_report(&mut self, save: bool, cx: &mut Context<Self>) {
        if self.diagnostics_busy {
            return;
        }
        self.diagnostics_busy = true;
        self.diagnostics_copied = false;
        self.diagnostics_saved = None;
        self.diagnostics_error = None;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let text = crate::daemon::run_doctor(true)?;
                    if !save {
                        return Ok((text, None));
                    }
                    let clips = Config::load(&nyxov_core::config::config_path())
                        .unwrap_or_default()
                        .resolved_save_dir();
                    let dir = if clips.is_dir() {
                        clips
                    } else {
                        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                            .map(|h| PathBuf::from(h).join("Downloads"))
                            .unwrap_or_default()
                    };
                    let name = format!(
                        "nyxov-report-{}.txt",
                        jiff::ZonedDateTime::now().strftime("%Y-%m-%d")
                    );
                    let path = dir.join(name);
                    std::fs::write(&path, &text)
                        .map_err(|e| tf("Cannot save the report: {0}", &[&e]))?;
                    Ok((text, Some(path)))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.diagnostics_busy = false;
                match res {
                    Ok((text, None)) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        this.diagnostics_copied = true;
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs(2)).await;
                            let _ = this.update(cx, |this, cx| {
                                this.diagnostics_copied = false;
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    Ok((_, Some(path))) => {
                        this.diagnostics_saved =
                            Some(tf("Report saved to {0}", &[&path.display()]));
                    }
                    Err(e) => this.diagnostics_error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_logs_folder(&mut self, cx: &mut Context<Self>) {
        self.diagnostics_error = None;
        let dir = nyxov_core::config::state_dir();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::files::open_folder(&dir) })
                .await;
            if let Err(e) = res {
                let _ = this.update(cx, |this, cx| {
                    this.diagnostics_error = Some(e);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Remove the AppImage and what it wrote, then quit. An error stays
    /// on the page.
    #[cfg(not(target_os = "windows"))]
    pub(super) fn uninstall(&mut self, image: PathBuf, cx: &mut Context<Self>) {
        self.confirm = None;
        self.uninstall_error = None;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::autostart::uninstall(&image) })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(()) => cx.quit(),
                Err(e) => {
                    this.uninstall_error = Some(tf("Cannot remove Nyxov: {0}", &[&e]));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }
}
