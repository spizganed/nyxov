//! Review mode: the new clips one by one on the Clip page, with a bar to
//! keep, star or delete each. `crate::review` says which clips are new.

use super::*;
use crate::review::Reviewed;

impl NyxovApp {
    /// The key of the clip folder in `Prefs::reviewed`.
    fn review_key(&self) -> String {
        self.opts.save_dir.to_string_lossy().into_owned()
    }

    /// The switch in Settings. On starts from now, off forgets everything.
    pub(super) fn set_review_clips(&mut self, on: bool) {
        self.prefs.reviewed = on.then(BTreeMap::new);
        self.review = None;
        self.watch_clip_folder();
        self.save_prefs();
    }

    /// The clips that a clip folder holds on its first use are not new.
    /// True when that changed the preferences.
    pub(super) fn watch_clip_folder(&mut self) -> bool {
        let key = self.review_key();
        match &mut self.prefs.reviewed {
            Some(folders) if !folders.contains_key(&key) => {
                folders.insert(key, Reviewed::new(update::unix_now()));
                true
            }
            _ => false,
        }
    }

    /// The new clips, oldest first.
    fn review_queue(&self) -> Vec<&Clip> {
        let folders = self.prefs.reviewed.as_ref();
        let Some(reviewed) = folders.and_then(|f| f.get(&self.review_key())) else {
            return Vec::new();
        };
        let recording = self.recording_file();
        self.clips
            .iter()
            .rev()
            .filter(|c| {
                reviewed.is_new(c)
                    && recording != Some(c.path.as_path())
                    && !self.deleting.contains(&c.path)
            })
            .collect()
    }

    /// The keys of the review work: it runs and no other screen covers it.
    pub(super) fn reviewing(&self) -> bool {
        self.screen == Screen::Main && self.review.is_some()
    }

    fn start_review(&mut self, cx: &mut Context<Self>) {
        let key = self.review_key();
        if let Some(reviewed) = (self.prefs.reviewed.as_mut()).and_then(|f| f.get_mut(&key)) {
            reviewed.compact(&self.clips, update::unix_now());
        }
        self.review = Some(0);
        self.review_next(cx);
    }

    /// Play the oldest new clip, or end the review.
    pub(super) fn review_next(&mut self, cx: &mut Context<Self>) {
        match self.review_queue().first().map(|c| c.path.clone()) {
            Some(path) => self.review_open(&path, cx),
            None => self.leave_clip(cx),
        }
    }

    pub(super) fn review_open(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.open_path(path, cx);
        if self.screen == Screen::Main {
            self.stage.update(cx, |s, _| s.play_from_open());
        }
    }

    /// The user decided on `path`: it is not new any more.
    pub(super) fn mark_reviewed(&mut self, path: &Path) {
        let key = self.review_key();
        let reviewed = self.prefs.reviewed.as_mut().and_then(|f| f.get_mut(&key));
        if let (Some(reviewed), Some(name)) = (reviewed, path.file_name()) {
            reviewed.decide(&name.to_string_lossy());
            self.save_prefs();
        }
    }

    pub(super) fn review_keep(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.target_path(cx) else {
            return;
        };
        // A clip on its way to the Trash is decided.
        if !self.reviewing() || self.deleting.contains(&path) {
            return;
        }
        self.mark_reviewed(&path);
        self.review = self.review.map(|n| n + 1);
        self.review_next(cx);
    }

    pub(super) fn review_star(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.target_path(cx).filter(|_| self.reviewing()) else {
            return;
        };
        if !self.prefs.is_starred(&path) {
            self.toggle_stars(std::slice::from_ref(&path), cx);
        }
        // The star could not be saved: stay on the clip.
        if self.prefs.is_starred(&path) {
            self.review_keep(cx);
        }
    }

    /// "Review (N)" in the library, while there are new clips.
    pub(super) fn review_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let count = self.review_queue().len();
        (count > 0).then(|| {
            Button::new("review")
                .outline()
                .label(tf("Review ({0})", &[&count]))
                .on_click(cx.listener(|this, _, _, cx| this.start_review(cx)))
        })
    }

    /// The bar over the clip: the place in the review and the choices.
    pub(super) fn render_review_bar(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let decided = self.review?;
        let queue = self.review_queue();
        let shown = self.target_path(cx);
        let at = queue.iter().position(|c| Some(&c.path) == shown.as_ref());
        // The shown clip is not in the queue after a rename or a delete.
        let total = decided + queue.len() + usize::from(at.is_none());
        let place = tf("{0} of {1}", &[&(decided + at.unwrap_or(0) + 1), &total]);
        let done_key = SHORTCUTS
            .iter()
            .find(|s| s.id == "cancel")
            .map_or("escape", |s| s.key_in(&self.prefs.shortcuts));
        let button = |id: &'static str, label: &'static str, key: String| {
            Button::new(id)
                .outline()
                .label(label)
                .child(keycap(key, look))
        };
        Some(
            h_flex()
                .id("review-bar")
                .role(Role::Group)
                .aria_label(place.clone())
                .flex_shrink_0()
                .flex_wrap()
                .py(space::XS)
                .px(space::LG)
                .gap(space::SM)
                .bg(look.c(|p| p.panel))
                .border_b_1()
                .border_color(look.c(|p| p.border))
                .child(
                    div()
                        .font_features(crate::fonts::tnum())
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(place),
                )
                .child(div().flex_1())
                .child(
                    button("review-keep", t("Keep"), "Enter".into())
                        .on_click(cx.listener(|this, _, _, cx| this.review_keep(cx))),
                )
                .child(
                    button("review-star", t("Star"), "B".into())
                        .on_click(cx.listener(|this, _, _, cx| this.review_star(cx))),
                )
                .child(
                    button("review-delete", t("Delete"), "Del".into())
                        .on_click(cx.listener(|this, _, _, cx| this.delete_key(cx))),
                )
                .child(
                    button(
                        "review-done",
                        t("Done"),
                        crate::setup::shortcut_label(done_key),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.back_to_library(window, cx))),
                )
                .test_support()
                .into_any_element(),
        )
    }
}
