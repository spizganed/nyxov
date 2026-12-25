//! The library page: the grid, its cards, the selection and the keyboard steps.

use super::*;
use crate::setup::Session;
use gpui_kit::{ExternalDragPayload, FileDragPaths};

/// Thickness of the edge of a picked clip, over its hairline.
const PICK_EDGE: Pixels = px(3.);
/// The corners of a thumbnail lie inside the hairline of its card.
const THUMB_RADIUS: Pixels = px(13.);

impl NyxovApp {
    /// Keep `set` as the multi-selection. One clip is the plain selection.
    pub(super) fn set_picked(&mut self, set: HashSet<PathBuf>) {
        if set.len() < 2 {
            self.picked.clear();
            if let Some(only) = set.into_iter().next() {
                self.selected = Some(only);
            }
        } else {
            self.picked = set;
        }
    }

    /// Ctrl+click toggles a card, Shift+click selects the cards from the
    /// last click to this one, in the order of the grid.
    fn pick_card(&mut self, path: &Path, range: bool, cx: &mut Context<Self>) {
        let mut set = if self.picked.is_empty() {
            self.selected.iter().cloned().collect()
        } else {
            std::mem::take(&mut self.picked)
        };
        if range {
            let at = |p: &Path| {
                self.shown_cache
                    .iter()
                    .position(|&ix| self.clips[ix].path == p)
            };
            // The anchor can be gone or filtered out.
            let from = self.anchor.as_deref().and_then(at);
            let from = from.or_else(|| self.selected.as_deref().and_then(at));
            if let Some(b) = at(path) {
                let a = from.unwrap_or(b);
                self.anchor = Some(self.clips[self.shown_cache[a]].path.clone());
                set = self.shown_cache[a.min(b)..=a.max(b)]
                    .iter()
                    .map(|&ix| self.clips[ix].path.clone())
                    .collect();
            }
        } else {
            self.anchor = Some(path.to_path_buf());
            if !set.remove(path) {
                set.insert(path.to_path_buf());
            }
        }
        self.anchor.get_or_insert_with(|| path.to_path_buf());
        self.selected = Some(path.to_path_buf());
        if set.is_empty() {
            self.selected = None;
        }
        self.set_picked(set);
        cx.notify();
    }

    /// Ctrl+A in the library: select every shown clip.
    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        let all = self
            .shown_cache
            .iter()
            .map(|&ix| self.clips[ix].path.clone())
            .collect();
        self.set_picked(all);
        cx.notify();
    }

    /// The files that a drag of the card `path` takes along: the whole
    /// multi-selection when the card is part of it, in the order of the grid.
    pub fn dragged_files(&self, path: &Path) -> Vec<PathBuf> {
        if !self.picked.contains(path) {
            return vec![path.to_path_buf()];
        }
        self.shown_cache
            .iter()
            .map(|&ix| &self.clips[ix].path)
            .filter(|p| self.picked.contains(*p))
            .cloned()
            .collect()
    }

    /// The card rows of the grid, as ranges of the shown list.
    fn card_rows(&self) -> Vec<Range<usize>> {
        grid_rows(self.shown_cache.len(), self.columns)
    }

    /// The clip ids of the cards in view. From the list, not from
    /// `render_grid_line`: the list keeps the rows that did not change.
    pub(super) fn cards_in_view(&self) -> Vec<u64> {
        let top = self.grid_list.logical_scroll_top().item_ix;
        (top..self.grid_lines.len())
            .take_while(|&line| self.grid_list.item_is_below_viewport(line) == Some(false))
            .filter_map(|line| self.shown_cache.get(self.grid_lines[line].clone()))
            .flatten()
            .filter_map(|&ix| self.clips.get(ix))
            .map(Clip::id)
            .collect()
    }

    /// Scroll the selected card into view in the next frame, when the grid
    /// has its new lines.
    pub(super) fn scroll_to_selected(&mut self) {
        self.reveal = true;
    }

    fn reveal_selected(&self) {
        let Some(sel) = &self.selected else {
            return;
        };
        let Some(at) = self
            .shown_cache
            .iter()
            .position(|&ix| &self.clips[ix].path == sel)
        else {
            return;
        };
        let line = self.grid_lines.iter().position(|r| r.contains(&at));
        if let Some(line) = line {
            self.grid_list.scroll_to_reveal_item(line);
        }
    }

    /// The first clip in view and how far its line is scrolled, unless the
    /// grid is at the top. From the lines of the last frame.
    fn grid_anchor(&self) -> Option<(u64, Pixels)> {
        let top = self.grid_list.logical_scroll_top();
        if top.item_ix == 0 && top.offset_in_item <= px(0.) {
            return None;
        }
        let at = top.item_ix;
        let line = (at..self.grid_heads.len()).find(|&l| self.grid_heads[l] != 0)?;
        let offset = if line == at {
            top.offset_in_item
        } else {
            px(0.)
        };
        Some((self.grid_heads[line], offset))
    }

    /// Scroll the new lines so that the clip `id` is first in view again.
    fn restore_anchor(&self, (id, offset): (u64, Pixels)) {
        let Some(at) = self
            .shown_cache
            .iter()
            .position(|&ix| self.clips[ix].id() == id)
        else {
            return;
        };
        let Some(line) = self.grid_lines.iter().position(|r| r.contains(&at)) else {
            return;
        };
        self.grid_list.scroll_to(ListOffset {
            item_ix: line,
            offset_in_item: offset,
        });
    }

    /// Where the selected clip is in the shown list.
    fn cursor(&self) -> Option<usize> {
        let sel = self.selected.as_ref()?;
        self.shown_cache
            .iter()
            .position(|&ix| &self.clips[ix].path == sel)
    }

    /// An arrow key in the grid moves the selection, with Shift (`extend`)
    /// it extends it.
    pub(super) fn select_step(&mut self, step: Arrow, extend: bool, cx: &mut Context<Self>) {
        let next = match (self.cursor(), step) {
            (None, Arrow::Right | Arrow::Down) => 0,
            (None, _) => usize::MAX,
            (Some(at), step) => grid_step(&self.card_rows(), at, step),
        };
        self.select_at(next, extend, cx);
    }

    /// Page Up and Page Down: as many rows as are in view, less one.
    pub(super) fn select_page(&mut self, step: Arrow, cx: &mut Context<Self>) {
        let Some(mut at) = self.cursor() else {
            return self.select_step(step, false, cx);
        };
        let rows = self.card_rows();
        let in_view = self.cards_in_view().len().div_ceil(self.columns.max(1));
        for _ in 0..in_view.saturating_sub(1).max(1) {
            at = grid_step(&rows, at, step);
        }
        self.select_at(at, false, cx);
    }

    /// Select the card at `next` of the shown list, or the last one if the
    /// list is shorter. `extend` selects from the anchor to it.
    pub(super) fn select_at(&mut self, next: usize, extend: bool, cx: &mut Context<Self>) {
        let Some(last) = self.shown_cache.len().checked_sub(1) else {
            return;
        };
        let next = next.min(last);
        let path = self.clips[self.shown_cache[next]].path.clone();
        if !extend {
            return self.select_path(&path, cx);
        }
        let from = self
            .anchor
            .as_ref()
            .and_then(|a| {
                self.shown_cache
                    .iter()
                    .position(|&ix| &self.clips[ix].path == a)
            })
            .or_else(|| self.cursor())
            .unwrap_or(next);
        let set = self.shown_cache[from.min(next)..=from.max(next)]
            .iter()
            .map(|&ix| self.clips[ix].path.clone())
            .collect();
        self.anchor = Some(self.clips[self.shown_cache[from]].path.clone());
        self.selected = Some(path);
        self.set_picked(set);
        self.scroll_to_selected();
        cx.notify();
    }

    /// The clips a key acts on in the library: the picked ones in the order
    /// of the grid, else the selected card.
    pub(super) fn targets(&self, cx: &App) -> Vec<PathBuf> {
        if self.picked.is_empty() {
            return self.target_path(cx).into_iter().collect();
        }
        self.shown_cache
            .iter()
            .map(|&ix| &self.clips[ix].path)
            .filter(|p| self.picked.contains(*p))
            .cloned()
            .collect()
    }

    /// Enter in the grid: open the selected clip.
    pub(super) fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.selected.clone() {
            self.open_path(&path, cx);
        }
    }

    fn set_hover(&mut self, item: Hover, on: bool, cx: &mut Context<Self>) {
        let next = match (on, self.hover) {
            (true, _) => Some(item),
            (false, Some(now)) if now == item => None,
            (false, _) => return,
        };
        if self.hover != next {
            self.hover = next;
            cx.notify();
        }
    }

    /// The bar of a multi-selection. It floats over the bottom of the
    /// library, like the bar of unsaved changes in Settings.
    fn render_pick_bar(&mut self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.picked.len() >= 2;
        if on {
            self.pick_count = self.picked.len();
        }
        let count = self.pick_count;
        let bar = h_flex()
            .id("pick-bar")
            .w(size::DIRTY_BAR_W)
            .max_w_full()
            .py(space::SM)
            .pl(space::LG)
            .pr(space::SM)
            .gap(space::MD)
            .bg(look.c(|p| p.panel))
            .border_1()
            .border_color(look.c(|p| p.tick))
            .rounded(size::RADIUS_LG)
            .child(
                div()
                    .id("pick-count")
                    .flex_1()
                    .min_w_0()
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text))
                    .child(tf("{0} selected", &[&count]))
                    .test_support(),
            )
            .child(
                Button::new("pick-clear")
                    .ghost()
                    .label(t("Clear selection"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.picked.clear();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("pick-delete")
                    .danger()
                    .label(t("Delete"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    })),
            )
            .test_support();
        let bar = div().max_w_full().child(bar);
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(space::LG)
            .px(space::XL)
            .flex()
            .justify_center()
            .child(shown("pick-bar-shown", on, size::STEP_SHIFT, bar))
    }

    /// The default clip folder is missing and no clip was ever starred: the
    /// first save makes the folder. Any other missing folder is a lost one.
    fn new_install(&self) -> bool {
        self.prefs.starred.is_empty() && self.opts.save_dir == Config::default().resolved_save_dir()
    }

    /// The Library page: header, then the grid or a message.
    pub(super) fn render_library(
        &mut self,
        look: &Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match &self.library {
            Library::Loading => div()
                .id("library-loading")
                .flex_1()
                .flex()
                .justify_center()
                .pt(space::XL)
                .child(Spinner::new().color(look.c(|p| p.text_muted)))
                .into_any_element(),
            Library::Failed(msg) => div()
                .id("library-error")
                .flex_1()
                .p(space::LG)
                .child(message(
                    t("Cannot read the clip folder"),
                    tf(
                        "{0}. Check folder permissions or pick another folder in Settings.",
                        &[&msg],
                    ),
                    look,
                ))
                .test_support()
                .into_any_element(),
            Library::Missing if !self.new_install() => v_flex()
                .id("library-missing")
                .flex_1()
                .items_center()
                .justify_center()
                .gap(space::MD)
                .p(space::XL)
                .child(message(
                    t("Cannot read the clip folder"),
                    tf(
                        "{0} does not exist. Connect its drive or pick another folder in Settings.",
                        &[&self.opts.save_dir.display()],
                    ),
                    look,
                ))
                .child(
                    Button::new("missing-settings")
                        .outline()
                        .label(t("Settings"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings(Category::Clips, window, cx)
                        })),
                )
                .test_support()
                .into_any_element(),
            Library::Missing | Library::Ready if self.clips.is_empty() => v_flex()
                .id("library-empty")
                .flex_1()
                .items_center()
                .justify_center()
                .gap(space::MD)
                .p(space::XL)
                .child(message(
                    t("No clips yet"),
                    t(
                        "Nyxov keeps the last moments in a replay buffer. Save one when \
                       something good happens.",
                    ),
                    look,
                ))
                .child(key_hint(
                    t("Press {0} in-game to capture your first clip"),
                    &self.opts.hotkey,
                    look,
                ))
                .child(
                    Button::new("open-clip-folder")
                        .outline()
                        .icon(IconName::FolderOpen)
                        .label(t("Open clip folder"))
                        .on_click(cx.listener(|this, _, _, cx| this.open_clip_folder(cx))),
                )
                .test_support()
                .into_any_element(),
            Library::Ready if self.shown_cache.is_empty() => v_flex()
                .id("library-no-match")
                .flex_1()
                .items_center()
                .justify_center()
                .gap(space::MD)
                .p(space::XL)
                .child(message(
                    t("No clips match"),
                    t("Nothing fits the search or the filter."),
                    look,
                ))
                .child(
                    Button::new("clear-filters")
                        .outline()
                        .label(t("Clear filters"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.clear_all_filters(window, cx)),
                        ),
                )
                .test_support()
                .into_any_element(),
            _ => self.render_grid(look, window, cx),
        };
        let show_controls = self.library == Library::Ready && !self.clips.is_empty();
        v_flex()
            .id("library")
            .relative()
            .size_full()
            .when(show_controls, |el| {
                el.child(self.render_library_toolbar(look, cx))
            })
            .child(match self.list_seq {
                0 => body,
                seq => enter_from(
                    v_flex().flex_1().min_h_0().w_full().child(body),
                    ("library-list", seq),
                    self.list_from,
                    cx.reduce_motion(),
                ),
            })
            .child(self.render_pick_bar(look, cx))
            .into_any_element()
    }

    /// The grid: rows of cards in one list. Only the lines
    /// in view render; `grid_list` scrolls to a line.
    fn render_grid(
        &mut self,
        look: &Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rem = window.rem_size();
        let pad = space::XL.to_pixels(rem);
        let gap = f32::from(space::MD.to_pixels(rem));
        // The client-side frame keeps a transparent shadow margin and a
        // border on each side that is not tiled.
        let frame = match window.window_decorations() {
            gpui_kit::Decorations::Client { tiling } => {
                let side = |tiled: bool| {
                    if tiled {
                        px(0.)
                    } else {
                        window.client_inset().unwrap_or(px(20.)) + size::HAIRLINE
                    }
                };
                side(tiling.left) + side(tiling.right)
            }
            _ => px(0.),
        };
        let avail = f32::from(window.viewport_size().width - frame - pad * 2.0);
        let height = f32::from(self.grid_list.viewport_bounds().size.height);
        let fit = fit_grid(
            (avail, height),
            self.shown_cache.len(),
            f32::from(size::CARD_MIN_W.to_pixels(rem)),
            gap,
            // The hairlines of the card too.
            f32::from(size::CARD_TEXT_H.to_pixels(rem) + size::HAIRLINE * 2.0),
        );
        // The rows read this while the list lays them out, when the list itself
        // cannot be asked.
        let row_h = (height / fit.rows.unwrap_or(1).max(1) as f32).max(1.0);
        // The height of the list is known after it was drawn once.
        let seen = (window.viewport_size(), rem);
        if self.grid_seen != Some(seen) || height == 0.0 {
            self.grid_seen = Some(seen);
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }
        let cols = fit.cols;
        self.columns = cols;
        let width = fit.card_w;
        let key = (self.shown_cache.len(), cols);
        let lines = (key != self.grid_key).then(|| grid_rows(key.0, cols));
        self.grid_key = key;
        let to_top = std::mem::take(&mut self.grid_top);
        let changed = lines.as_ref().is_some_and(|l| *l != self.grid_lines);
        if changed || to_top {
            // A new clip or another column count keeps the first clip in
            // view; a new search, filter or sort starts at the top.
            let anchor = (!to_top).then(|| self.grid_anchor()).flatten();
            self.grid_list
                .reset(lines.as_ref().map_or(self.grid_lines.len(), Vec::len));
            if let Some(lines) = lines {
                self.grid_lines = lines;
            }
            if let Some(anchor) = anchor {
                self.restore_anchor(anchor);
            }
        } else if fit != self.grid_fit || row_h != self.grid_row_h {
            self.grid_list.remeasure();
        }
        self.grid_fit = fit;
        self.grid_row_h = row_h;
        if std::mem::take(&mut self.reveal) {
            self.reveal_selected();
        }
        if changed || self.heads_gen != self.shown_gen {
            self.heads_gen = self.shown_gen;
            self.grid_heads = self
                .grid_lines
                .iter()
                .map(|r| self.clips[self.shown_cache[r.start]].id())
                .collect();
        }
        self.card_w = width;
        let look = *look;
        div()
            .id("clip-grid")
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                list(
                    self.grid_list.clone(),
                    cx.processor(move |this, ix, window, cx| {
                        this.render_grid_line(ix, gap, &look, window, cx)
                    }),
                )
                .size_full()
                .px(pad)
                // A row has its gap below: with whole rows the last one ends
                // at the edge like all others.
                .when(fit.rows.is_none(), |el| el.pb(space::XL)),
            )
            .when(fit.rows.is_some(), |el| {
                // Above the list, so it gets the wheel first.
                el.child(
                    div()
                        .id("grid-wheel")
                        .absolute()
                        .inset_0()
                        .on_scroll(cx.listener(|this, ev: &gpui_kit::ScrollEvent, window, cx| {
                            // A touchpad scrolls freely.
                            let gpui_kit::ScrollDelta::Lines(lines) = ev.delta else {
                                return;
                            };
                            if lines.y != 0.0 && !ev.modifiers.control {
                                cx.stop_propagation();
                                this.scroll_row(lines.y > 0.0, window, cx);
                            }
                        })),
                )
            })
            .test_support()
            .into_any_element()
    }

    /// The top of the view in rows.
    fn grid_row(&self) -> f32 {
        let top = self.grid_list.logical_scroll_top();
        top.item_ix as f32 + f32::from(top.offset_in_item) / self.grid_row_h
    }

    /// One notch of the mouse wheel: one row, so the page keeps whole rows.
    fn scroll_row(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let last =
            self.grid_lines.len() - self.grid_fit.rows.unwrap_or(0).min(self.grid_lines.len());
        let now = self.grid_row();
        // Fast notches add up.
        let from = self.grid_scroll.map_or(now, |(_, _, to)| to as f32);
        let to = match up {
            true => (from - 0.01).ceil() as usize - usize::from(from > 0.01),
            false => (from + 0.01).floor() as usize + 1,
        };
        let running = self.grid_scroll.is_some();
        self.grid_scroll = Some((Instant::now(), now, to.min(last)));
        if !running {
            self.scroll_step(window, cx);
        }
    }

    /// Move the grid toward the row of `scroll_row`, once for each frame.
    fn scroll_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((since, from, to)) = self.grid_scroll else {
            return;
        };
        let time = Motion::Panel.duration(cx.reduce_motion()).as_secs_f32();
        let t = match time > 0.0 {
            true => (since.elapsed().as_secs_f32() / time).min(1.0),
            false => 1.0,
        };
        let at = from + (to as f32 - from) * Motion::ease(t);
        let (item_ix, part) = if t < 1.0 {
            (at.max(0.0) as usize, at.max(0.0).fract())
        } else {
            self.grid_scroll = None;
            (to, 0.0)
        };
        self.grid_list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(part * self.grid_row_h),
        });
        cx.notify();
        if self.grid_scroll.is_some() {
            cx.on_next_frame(window, |this, window, cx| this.scroll_step(window, cx));
        }
    }

    /// Row `ix` of the grid.
    fn render_grid_line(
        &mut self,
        ix: usize,
        gap: f32,
        look: &Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(range) = self.grid_lines.get(ix) else {
            return div().into_any_element();
        };
        let focused = self.focus.is_focused(window);
        h_flex()
            .id(("row", ix))
            .gap(px(gap))
            // Room for the focus ring of the first row. It is a part of the
            // gap, so all rows have the same height.
            .pt(space::XXS)
            .map(|el| match self.grid_fit.rows {
                Some(_) => el.h(px(self.grid_row_h)),
                None => el.pb(px(gap) - space::XXS.to_pixels(window.rem_size())),
            })
            .items_start()
            .children(
                range
                    .clone()
                    .map(|i| {
                        let clip = &self.clips[self.shown_cache[i]];
                        self.render_card(clip, self.card_w, focused, look, window, cx)
                    })
                    .collect::<Vec<_>>(),
            )
            .test_support()
            .into_any_element()
    }

    /// One card: thumbnail with the length, then title, size and date. It
    /// rises and takes an accent edge under the pointer (Press spring).
    fn render_card(
        &self,
        clip: &Clip,
        width: f32,
        focused: bool,
        look: &Look,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let look = *look;
        let id = clip.id();
        let favorited = self.prefs.is_starred(&clip.path);
        let keyed = self.selected.as_ref() == Some(&clip.path);
        let selected = if self.picked.is_empty() {
            keyed
        } else {
            self.picked.contains(&clip.path)
        };
        let multi = !self.picked.is_empty();
        let hovered = self.hover == Some(Hover::Card(id));
        let renaming = self
            .rename
            .as_ref()
            .filter(|r| r.path == clip.path)
            .map(|r| r.error.clone());
        let meta = self.meta.get(&clip.path);
        let duration = meta.and_then(|m| m.duration);
        let thumb = meta.map(|m| m.thumb.clone());
        let thumb_h = self.grid_fit.thumb_h;
        let thumb_images = self.thumb_images.clone();
        let reduce = cx.reduce_motion();
        let fade_in = self.entering.contains(&clip.path);
        let collapse = (self.leaving.as_ref() == Some(&clip.path))
            .then(|| Motion::Panel.duration(reduce))
            .filter(|d| !d.is_zero());
        let rename_field = renaming.as_ref().map(|_| {
            div()
                .on_action(
                    cx.listener(|this, _: &Escape, window, cx| this.cancel_rename(window, cx)),
                )
                .child(Input::new(&self.rename_input).id("rename-input").small())
        });
        let (open_path, menu_path, star_path, copy_path, folder_path, delete_path) = (
            clip.path.clone(),
            clip.path.clone(),
            clip.path.clone(),
            clip.path.clone(),
            clip.path.clone(),
            clip.path.clone(),
        );
        let on_click = cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
            if this.rename.as_ref().is_some_and(|r| r.path == open_path) {
                // A click in the title field is not a card click.
                return;
            }
            this.commit_rename(true, window, cx);
            window.focus(&this.focus, cx);
            let keys = ev.modifiers();
            if keys.shift || keys.control {
                this.pick_card(&open_path, keys.shift, cx);
                return;
            }
            this.open_path(&open_path, cx);
        });
        let on_hover = cx.listener(move |this, hovered: &bool, _, cx| {
            this.set_hover(Hover::Card(id), *hovered, cx)
        });
        // gpui starts no file drag on X11. In the title field a drag selects
        // text.
        let can_drag =
            (cfg!(windows) || self.opts.session == Session::Wayland) && renaming.is_none();
        let app = cx.entity();
        // The buttons stay while the menu of one of them is open.
        let sharing = self.share_menu.as_ref() == Some(&clip.path);
        let share_path = clip.path.clone();
        let links = self.prefs.links();
        let game = self.game_of(clip);
        let clip = clip.clone();
        // `pick` eases the selected look in and out.
        Eased::new(("card-pick", id), selected, move |pick| {
            Eased::new(("card-lift", id), hovered, move |lift| {
                // Flat: the accent edge marks the pick and the hover.
                let ring = Look::mix(look.c(|p| p.border), look.accent(), pick.max(lift));
                let mut shadow: Vec<BoxShadow> = Vec::new();
                // A picked clip has a thick edge outside its hairline.
                let edge = if multi { PICK_EDGE * pick } else { px(0.) };
                if keyed && focused {
                    // The keyboard focus ring sits outside the selection ring.
                    shadow.push(BoxShadow {
                        color: look.c(|p| p.focus),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: size::FOCUS + edge,
                        inset: false,
                    });
                }
                if edge > px(0.) {
                    shadow.push(BoxShadow {
                        color: look.accent(),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: edge,
                        inset: false,
                    });
                }
                let title = match renaming {
                    Some(error) => v_flex()
                        .gap(space::XXS)
                        .children(rename_field)
                        .child(match error {
                            Some(e) => error_line("rename-error", e, &look)
                                .test_support()
                                .into_any_element(),
                            None => {
                                card_detail_line(&clip, game.as_deref(), &look).into_any_element()
                            }
                        })
                        .into_any_element(),
                    None => v_flex()
                        .gap(space::XXS)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(text::BODY)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(look.c(|p| p.text))
                                .child(clip.title.clone()),
                        )
                        .child(card_detail_line(&clip, game.as_deref(), &look))
                        .into_any_element(),
                };
                // The buttons fade with the lift of the card.
                let overlay = (hovered || sharing || lift > 0.0).then(|| {
                    let button = |name: &'static str, icon: Icon, tip: &'static str| {
                        Button::new((name, id)).ghost().icon(icon).tooltip(tip)
                    };
                    let (star, copy, folder, delete) = (
                        star_path.clone(),
                        copy_path.clone(),
                        folder_path.clone(),
                        delete_path.clone(),
                    );
                    h_flex()
                        .absolute()
                        .opacity(if sharing { 1.0 } else { lift })
                        .top(space::XS)
                        .right(space::XS)
                        .gap(space::XXS)
                        .p(space::XXS)
                        .rounded(size::RADIUS + px(3.))
                        // The panel colour: the icons have the text colour
                        // of the theme, which is dark in the light theme.
                        .bg(look.c(|p| p.panel).opacity(0.9))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            button(
                                "card-star",
                                if favorited {
                                    IconName::StarFill.into()
                                } else {
                                    IconName::Star.into()
                                },
                                if favorited {
                                    t("Remove star")
                                } else {
                                    t("Star")
                                },
                            )
                            .on_click({
                                let app = app.clone();
                                move |_, window, cx| {
                                    let path = star.clone();
                                    app.update(cx, |this, cx| {
                                        this.clip_action(ClipAction::ToggleStar, path, window, cx)
                                    })
                                }
                            }),
                        )
                        .child(
                            button(
                                "card-copy",
                                IconName::Copy.into(),
                                t("Copy clip to clipboard"),
                            )
                            .on_click({
                                let app = app.clone();
                                move |_, window, cx| {
                                    let path = copy.clone();
                                    app.update(cx, |this, cx| {
                                        this.clip_action(ClipAction::CopyFile, path, window, cx)
                                    })
                                }
                            }),
                        )
                        .child(quick_share_menu(
                            id,
                            share_path.clone(),
                            sharing,
                            links,
                            &app,
                            &look,
                        ))
                        .child(
                            button(
                                "card-folder",
                                IconName::FolderOpen.into(),
                                t("Show in folder"),
                            )
                            .on_click({
                                let app = app.clone();
                                move |_, window, cx| {
                                    let path = folder.clone();
                                    app.update(cx, |this, cx| {
                                        this.clip_action(
                                            ClipAction::ShowInFileManager,
                                            path,
                                            window,
                                            cx,
                                        )
                                    })
                                }
                            }),
                        )
                        .child(
                            button("card-delete", Icon::empty().path(TRASH), t("Delete")).on_click(
                                {
                                    let app = app.clone();
                                    move |_, _, cx| {
                                        let path = delete.clone();
                                        app.update(cx, |this, cx| {
                                            this.delete_ask = Some(path);
                                            cx.notify();
                                        })
                                    }
                                },
                            ),
                        )
                });
                let card = div()
                    .id(("clip", id))
                    .role(Role::ListItem)
                    .aria_label(card_name(&clip, duration))
                    .aria_selected(selected)
                    // The arrows move this card, the focus stays on the page.
                    .when(keyed, |el| el.aria_active_descendant())
                    .w(px(width))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .rounded(size::RADIUS_LG)
                    .border_1()
                    .border_color(ring)
                    .bg(Look::mix(
                        Look::mix(look.c(|p| p.panel), look.c(|p| p.lift), lift),
                        look.c(|p| p.selected),
                        pick,
                    ))
                    .shadow(shadow)
                    .cursor_pointer()
                    .child(
                        card_thumb(thumb, &thumb_images, thumb_h, duration, favorited, &look)
                            .children(overlay),
                    )
                    .child(
                        div()
                            .px(space::SM)
                            .py(space::SM)
                            .min_w_0()
                            .min_h(size::CARD_TEXT_H)
                            .child(title),
                    )
                    .on_click(on_click)
                    .on_hover(on_hover)
                    // Outside the window the drag becomes a file drag of the
                    // system.
                    .when(can_drag, |el| {
                        let (label, files) = (app.clone(), app.clone());
                        let title = SharedString::from(&clip.title);
                        el.on_drag(clip.path.clone(), move |path, offset, _, cx| {
                            let text = match label.read(cx).dragged_files(path).len() {
                                0 | 1 => title.clone(),
                                n => tf("{0} selected", &[&n]).into(),
                            };
                            cx.new(|_| DragLabel { text, offset })
                        })
                        .external_drag_payload(
                            move |path: &PathBuf, _, cx| {
                                let files = files.read(cx).dragged_files(path);
                                Some(ExternalDragPayload::Files(FileDragPaths::new(
                                    files.into_iter().map(|file| (file, false)),
                                )))
                            },
                        )
                    })
                    .test_support()
                    .context_menu(move |menu, _, _| {
                        let (app, path) = (app.clone(), menu_path.clone());
                        clip_menu(menu, favorited, move |action, window, cx| {
                            let path = path.clone();
                            app.update(cx, |this, cx| this.clip_action(action, path, window, cx))
                        })
                    });
                let slot = div().w(px(width)).flex_shrink_0().relative().child(card);
                if let Some(motion) = collapse {
                    slot.overflow_hidden()
                        .with_animation(
                            ("card-out", id),
                            Animation::new(motion).with_easing(Motion::ease),
                            move |el, t| el.w(px(width * (1.0 - t))).opacity(1.0 - t),
                        )
                        .into_any_element()
                } else if fade_in {
                    enter(slot, ("card-in", id), reduce)
                } else {
                    slot.into_any_element()
                }
            })
            .into_any_element()
        })
        .into_any_element()
    }
}

/// The share button of a card and its menu: ready for Discord, a link, or
/// the dialog of the editor.
fn quick_share_menu(
    id: u64,
    path: PathBuf,
    open: bool,
    links: crate::ui::Links,
    app: &Entity<NyxovApp>,
    look: &Look,
) -> impl IntoElement {
    use crate::edit::DISCORD_MB;
    let (this, app, look) = (app.clone(), app.clone(), *look);
    let mine = path.clone();
    Popover::new(("quick-share", id))
        .rounded(size::RADIUS_LG)
        .anchor(Anchor::TopRight)
        .trigger(
            Button::new(("card-share", id))
                .ghost()
                .icon(Icon::new(Lucide::Share2))
                .selected(open)
                .tooltip(t("Quick share")),
        )
        .open(open)
        .on_open_change(move |open, _, cx| {
            this.update(cx, |this, cx| {
                if *open {
                    this.share_menu = Some(mine.clone());
                } else if this.share_menu.as_ref() == Some(&mine) {
                    this.share_menu = None;
                }
                cx.notify();
            });
        })
        .content(move |_, _, cx| {
            let run = |what: Option<QuickShare>| {
                let (app, path) = (app.clone(), path.clone());
                move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                    app.update(cx, |this, cx| this.quick_share(&path, what, cx))
                }
            };
            let row = |id: gpui_kit::ElementId, icon: AnyElement, label: String, about: String| {
                Button::new(id)
                    .ghost()
                    .w_full()
                    .h_auto()
                    .px(space::SM)
                    .py(space::XS)
                    .justify_start()
                    .accessibility_label(label.clone())
                    .child(
                        h_flex()
                            .w_full()
                            .gap(space::MD)
                            .child(
                                h_flex()
                                    .size(size::ICON)
                                    .flex_shrink_0()
                                    .justify_center()
                                    .child(icon),
                            )
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .items_start()
                                    .child(div().text_size(text::BODY).child(label))
                                    .child(note(about, &look)),
                            ),
                    )
            };
            let hosts = links.hosts(nyxov_cloud::Expiry::Hours24);
            let public = t("The link is public. Anyone who gets it can watch the clip.");
            let upload = match hosts[..] {
                [] => None,
                // Nothing to choose: one click uploads.
                [host] => Some(
                    row(
                        ("quick-link", 0usize).into(),
                        crate::ui::host_logo(host).into_any_element(),
                        t("Upload and copy a link").to_string(),
                        format!("{} · {}", host.name(), links.note(host)),
                    )
                    .tooltip(public)
                    .on_click(run(Some(QuickShare::Link(0))))
                    .into_any_element(),
                ),
                _ => {
                    let buttons = hosts.into_iter().enumerate().map(|(ix, host)| {
                        let tip = format!("{} · {}", host.name(), links.note(host));
                        Button::new(("quick-link", ix))
                            .outline()
                            .small()
                            .accessibility_label(host.name())
                            .child(crate::ui::host_logo(host))
                            .child(host.name())
                            .tooltip(tip)
                            .on_click(run(Some(QuickShare::Link(ix))))
                    });
                    Some(
                        v_flex()
                            .px(space::SM)
                            .py(space::XS)
                            .gap(space::XS)
                            .child(
                                div()
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text))
                                    .child(t("Upload and copy a link")),
                            )
                            .child(h_flex().flex_wrap().gap(space::XS).children(buttons))
                            .child(note(public, &look))
                            .into_any_element(),
                    )
                }
            };
            let menu = v_flex()
                .id("quick-share-menu")
                .w(size::QUICK_W)
                .gap(space::XS)
                .child(
                    row(
                        "quick-discord".into(),
                        Icon::empty()
                            .path(crate::assets::BRAND_DISCORD)
                            .size(size::ICON)
                            .into_any_element(),
                        tf("Fit into Discord ({0} MB)", &[&DISCORD_MB]),
                        t("Copies the file, ready to paste.").to_string(),
                    )
                    .on_click(run(Some(QuickShare::Discord))),
                )
                .children(upload)
                .child(
                    row(
                        "quick-more".into(),
                        Icon::new(Lucide::SlidersHorizontal)
                            .size(size::ICON)
                            .into_any_element(),
                        t("More options").to_string(),
                        t("Size, format and cuts, in the editor.").to_string(),
                    )
                    .on_click(run(None)),
                )
                .test_support();
            enter(menu, "quick-share-in", cx.reduce_motion())
        })
}

/// The label at the pointer while a card is dragged inside the window.
struct DragLabel {
    text: SharedString,
    /// The pointer in the card: gpui draws the label from the card's corner.
    offset: gpui_kit::Point<Pixels>,
}

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *Look::global(cx);
        div()
            .pl(self.offset.x + px(12.))
            .pt(self.offset.y + px(12.))
            .child(
                div()
                    .px(space::SM)
                    .py(space::XS)
                    .rounded(size::RADIUS)
                    .border_1()
                    .border_color(look.accent())
                    .bg(look.c(|p| p.panel))
                    .font_family(crate::fonts::FAMILY)
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text))
                    .child(self.text.clone()),
            )
    }
}

/// The thumbnail of a card: 16:9, with the length in a badge. The slot
/// keeps its height while the image loads, so cards do not move.
fn card_thumb(
    thumb: Option<Result<PathBuf, String>>,
    cache: &Entity<ThumbCache>,
    height: f32,
    duration: Option<std::time::Duration>,
    favorited: bool,
    look: &Look,
) -> Div {
    let slot = div()
        .relative()
        .w_full()
        .h(px(height))
        .overflow_hidden()
        // The clip of the card is square, so the picture rounds itself.
        .rounded_t(THUMB_RADIUS)
        .bg(look.c(|p| p.stage))
        .flex()
        .items_center()
        .justify_center();
    let slot = match thumb {
        Some(Ok(path)) => slot.child(
            img(path)
                .image_cache(cache)
                .size_full()
                .rounded_t(THUMB_RADIUS)
                .object_fit(ObjectFit::Cover)
                .with_fallback({
                    let color = look.c(|p| p.on_stage);
                    move || {
                        gpui_kit::component::Icon::new(IconName::TriangleAlert)
                            .text_color(color)
                            .into_any_element()
                    }
                }),
        ),
        Some(Err(_)) => slot.child(
            gpui_kit::component::Icon::new(IconName::TriangleAlert)
                .small()
                .text_color(look.c(|p| p.on_stage)),
        ),
        None => slot.bg(look.c(|p| p.hover)),
    };
    let slot = slot.when(favorited, |el| {
        el.child(
            div()
                .absolute()
                .top(space::XS)
                .left(space::XS)
                .p(space::XXS)
                .rounded(size::RADIUS)
                .bg(look.c(|p| p.stage).opacity(0.78))
                .child(favorite_icon(true, look).size(size::STAR)),
        )
    });
    slot.children(duration.map(|d| {
        div()
            .absolute()
            .bottom(space::XS)
            .right(space::XS)
            .px(space::XS)
            .rounded(size::RADIUS_SM)
            .bg(look.c(|p| p.stage).opacity(0.78))
            .font_features(crate::fonts::tnum())
            .text_size(text::DETAIL)
            .text_color(look.c(|p| p.on_stage))
            .child(format_duration(d))
    }))
}

/// What a screen reader reads for a card: the title, the length (once it is
/// known) and the date.
fn card_name(clip: &Clip, duration: Option<std::time::Duration>) -> String {
    let date = crate::library::format_date(clip.modified);
    match duration.map(crate::library::format_duration) {
        Some(length) => format!("{}, {length}, {date}", clip.title),
        None => format!("{}, {date}", clip.title),
    }
}

fn card_detail_line(clip: &Clip, game: Option<&str>, look: &Look) -> impl IntoElement {
    div()
        .truncate()
        .font_features(crate::fonts::tnum())
        .text_size(text::DETAIL)
        .text_color(look.c(|p| p.text_muted))
        .child(card_detail(clip, game))
}
