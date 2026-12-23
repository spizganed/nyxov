//! Which clips the library shows: search, filter menus and the sort.

use std::collections::BTreeSet;
use std::rc::Rc;

use super::*;

/// One filter menu of the library bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Facet {
    Game,
    Date,
    Length,
    Size,
    Format,
}

/// One row of a filter menu.
struct FacetRow {
    label: SharedString,
    count: Option<usize>,
    on: bool,
    /// A pick that replaces the last one closes the menu.
    closes: bool,
    pick: Rc<dyn Fn(&mut LibraryFilters)>,
}

impl FacetRow {
    /// One row for each value of a group that takes one value.
    fn one_of<T: Copy + PartialEq + 'static>(
        all: &[T],
        picked: Option<T>,
        label: impl Fn(T) -> SharedString,
        set: fn(&mut LibraryFilters, T),
    ) -> Vec<Self> {
        all.iter()
            .map(|&value| Self {
                label: label(value),
                count: None,
                on: picked == Some(value),
                closes: true,
                pick: Rc::new(move |f| set(f, value)),
            })
            .collect()
    }
}

fn flip<T: Ord>(set: &mut BTreeSet<T>, value: T) {
    if !set.remove(&value) {
        set.insert(value);
    }
}

impl NyxovApp {
    pub(super) fn shown_ix(&self) -> &[usize] {
        &self.shown_cache
    }

    /// The game of a clip: its tag, else its game folder.
    pub(super) fn game_of(&self, clip: &Clip) -> Option<String> {
        let tag = self.meta.get(&clip.path).and_then(|m| m.game.as_deref());
        library::game_label(clip, tag, &self.opts.save_dir)
    }

    /// Rebuild cached game label counts from current clips and metadata.
    pub(super) fn refresh_game_counts(&mut self) {
        let save_dir = &self.opts.save_dir;
        let label = |clip: &Clip| {
            let tag = self.meta.get(&clip.path).and_then(|m| m.game.as_deref());
            library::game_label(clip, tag, save_dir)
        };
        self.game_counts = library::game_counts(&self.clips, label);
        self.search_keys = library::search_keys(&self.clips, label);
    }

    pub(super) fn refresh_shown(&mut self, cx: &mut Context<Self>) {
        let search = library::Search {
            query: &self.query,
            keys: &self.search_keys,
        };
        let mut shown = library::arrange_with(
            &self.clips,
            self.prefs.sort,
            search,
            &self.filters,
            SystemTime::now(),
            |c| self.meta.get(&c.path).and_then(|m| m.duration),
            |c| self.game_of(c),
        );
        match self.filter {
            Filter::All => {}
            Filter::Starred => shown.retain(|&ix| self.prefs.is_starred(&self.clips[ix].path)),
            Filter::Edits => shown.retain(|&ix| library::is_edit(&self.clips[ix].path)),
            Filter::Originals => shown.retain(|&ix| !library::is_edit(&self.clips[ix].path)),
        }
        if let Some(file) = self.recording_file() {
            shown.retain(|&ix| self.clips[ix].path != file);
        }
        self.shown_bytes = shown.iter().map(|&ix| self.clips[ix].bytes).sum();
        self.shown_gen += 1;
        self.shown_cache = shown;
        // A card the filter hides is no target for Delete or F2.
        if self.page == Page::Library && !self.is_shown(self.selected.as_deref()) {
            self.selected = None;
        }
        if !self.picked.is_empty() {
            let shown_set: HashSet<&Path> = self
                .shown_cache
                .iter()
                .map(|&ix| self.clips[ix].path.as_path())
                .collect();
            let keep: HashSet<PathBuf> = std::mem::take(&mut self.picked)
                .into_iter()
                .filter(|p| shown_set.contains(p.as_path()))
                .collect();
            self.set_picked(keep);
            if self.picked.is_empty() {
                self.confirm_delete = false;
            }
        }
        self.sync_stage_nav(cx);
    }

    /// The search, a filter or the sort changed: the list starts at the
    /// top again.
    pub(super) fn refilter(&mut self, cx: &mut Context<Self>) {
        self.grid_top = true;
        self.refresh_shown(cx);
        cx.notify();
    }

    /// Enter in the search field: select the first match and go back to
    /// the grid, so the arrow keys work.
    pub(super) fn open_first_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(&ix) = self.shown_cache.first() {
            let path = self.clips[ix].path.clone();
            self.select_path(&path, cx);
        }
        window.focus(&self.focus, cx);
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Main {
            return;
        }
        self.back_to_library(window, cx);
        let handle = gpui_kit::Focusable::focus_handle(self.search.read(cx), cx);
        window.focus(&handle, cx);
    }

    /// Escape in the search field: clear it and go back to the list.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.query.clear();
        self.refilter(cx);
        window.focus(&self.focus, cx);
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.refilter(cx);
    }

    pub(super) fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Filter::All;
        self.filters = LibraryFilters::default();
        self.clear_search(window, cx);
    }

    pub fn set_sort(&mut self, sort: SortKey, cx: &mut Context<Self>) {
        self.prefs.sort = sort;
        self.refilter(cx);
        self.save_prefs();
    }

    /// The toolbar of the library: search, filter, sort and the count with
    /// the total size of the shown clips.
    pub(super) fn render_library_toolbar(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let total = self.shown_bytes;
        let entity = cx.entity();
        let filters = [
            Filter::All,
            Filter::Starred,
            Filter::Originals,
            Filter::Edits,
        ];
        let segments = vec![
            Segment::new(t("All"), t("Show all clips")).icon(Lucide::LayoutGrid),
            Segment::new(t("Starred"), t("Show starred clips only")).icon(Lucide::Star),
            Segment::new(t("Originals"), t("Show clips that are no saved edits"))
                .icon(Lucide::Film),
            Segment::new(t("Edits"), t("Show saved edits only")).icon(Lucide::Scissors),
        ];
        let has_any_filter = !self.filters.is_empty();
        h_flex()
            .id("library-header")
            .flex_shrink_0()
            // A narrow window or a large interface size takes a second line.
            .flex_wrap()
            .min_h(size::BAR)
            .py(space::XS)
            .px(space::XL)
            .gap(space::MD)
            .child(
                div()
                    .flex_1()
                    .min_w(size::SEARCH_MIN_W)
                    .max_w(size::SEARCH_W)
                    .on_action(
                        cx.listener(|this, _: &Escape, window, cx| this.clear_search(window, cx)),
                    )
                    .child(Input::new(&self.search).id("search-input")),
            )
            .child(segmented(
                "filter",
                segments,
                filters.iter().position(|&f| f == self.filter),
                // Room for the long names of German and Russian.
                rems(6.6),
                look,
                move |ix, _, cx| entity.update(cx, |this, cx| this.set_filter(filters[ix], cx)),
            ))
            .child(
                h_flex()
                    .id("filter-menus")
                    .flex_shrink_0()
                    .gap(space::XS)
                    .children(self.render_facets(look, cx))
                    .when(has_any_filter, |el| {
                        el.child(
                            Button::new("filters-clear-bar")
                                .ghost()
                                .label(t("Clear"))
                                .text_color(look.c(|p| p.text_muted))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_all_filters(window, cx)
                                })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .ml_auto()
                    .gap(space::MD)
                    .children(self.review_button(cx))
                    .child(self.render_sort(look, cx))
                    .child(
                        div()
                            .id("clip-count")
                            .font_features(crate::fonts::tnum())
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child({
                                let args: [&dyn std::fmt::Display; 2] =
                                    [&self.shown_cache.len(), &library::format_size(total)];
                                if self.shown_cache.len() == 1 {
                                    tf("{0} clip \u{b7} {1}", &args)
                                } else {
                                    tf("{0} clips \u{b7} {1}", &args)
                                }
                            })
                            .test_support(),
                    ),
            )
            .test_support()
    }

    /// The sort button and its menu: one row for each thing to sort by, with
    /// its two orders side by side.
    fn render_sort(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.prefs.sort;
        let (entity, app) = (cx.entity(), cx.entity());
        let look = *look;
        gpui_kit::component::popover::Popover::new("sort-popover")
            .anchor(Anchor::TopRight)
            .trigger(
                Button::new("sort")
                    .outline()
                    .icon(Icon::empty().path(ARROW_UP_DOWN))
                    .label(current.label())
                    .text_color(look.c(|p| p.text_muted))
                    .selected(self.sort_open)
                    .tooltip(tf("Sort by {0}", &[&current.label()])),
            )
            .open(self.sort_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| {
                    this.sort_open = *open;
                    cx.notify();
                });
            })
            .content(move |_, _, _| {
                const IDS: [(&str, Lucide); 5] = [
                    ("sort-date", Lucide::CalendarDays),
                    ("sort-size", Lucide::HardDrive),
                    ("sort-length", Lucide::Clock),
                    ("sort-name", Lucide::ALargeSmall),
                    ("sort-game", Lucide::Gamepad2),
                ];
                let rows = SortKey::rows().into_iter().zip(IDS);
                v_flex()
                    .id("sort-list")
                    .w(size::SORT_W)
                    .p(space::SM)
                    .gap(space::SM)
                    .children(rows.map(|((name, orders), (id, icon))| {
                        let app = app.clone();
                        let segments = orders
                            .iter()
                            .map(|o| Segment::new(o.order(), tf("Sort by {0}", &[&o.label()])))
                            .collect();
                        h_flex()
                            .justify_between()
                            .gap(space::MD)
                            .child(
                                h_flex()
                                    .gap(space::SM)
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text))
                                    .child(
                                        Icon::new(icon)
                                            .small()
                                            .text_color(look.c(|p| p.text_muted)),
                                    )
                                    .child(name),
                            )
                            .child(segmented(
                                id,
                                segments,
                                orders.iter().position(|&o| o == current),
                                size::SORT_ORDER_W,
                                &look,
                                move |ix, _, cx| {
                                    app.update(cx, |this, cx| {
                                        this.sort_open = false;
                                        this.set_sort(orders[ix], cx);
                                    })
                                },
                            ))
                    }))
                    .test_support()
            })
    }

    /// The rows of one filter menu. The first one takes the filter away.
    fn facet_rows(&self, facet: Facet) -> Vec<FacetRow> {
        let f = &self.filters;
        let (mut rows, clear): (Vec<FacetRow>, fn(&mut LibraryFilters)) = match facet {
            Facet::Game => (
                self.game_counts
                    .iter()
                    .map(|(name, count)| {
                        let game = name.clone();
                        FacetRow {
                            label: name.clone().into(),
                            count: Some(*count),
                            on: f.games.contains(name),
                            closes: false,
                            pick: Rc::new(move |f| flip(&mut f.games, game.clone())),
                        }
                    })
                    .collect(),
                |f| f.games.clear(),
            ),
            Facet::Date => (
                FacetRow::one_of(
                    &DatePreset::ALL,
                    f.date,
                    |d| d.label().into(),
                    |f, v| f.date = Some(v),
                ),
                |f| f.date = None,
            ),
            Facet::Length => (
                FacetRow::one_of(
                    &Limit::LENGTHS,
                    f.length,
                    |l| l.length_label().into(),
                    |f, v| f.length = Some(v),
                ),
                |f| f.length = None,
            ),
            Facet::Size => (
                FacetRow::one_of(
                    &Limit::SIZES,
                    f.size,
                    |l| l.size_label().into(),
                    |f, v| f.size = Some(v),
                ),
                |f| f.size = None,
            ),
            Facet::Format => (
                Format::ALL
                    .iter()
                    .map(|&format| FacetRow {
                        label: format.label().into(),
                        count: None,
                        on: f.formats.contains(&format),
                        closes: false,
                        pick: Rc::new(move |f| flip(&mut f.formats, format)),
                    })
                    .collect(),
                |f| f.formats.clear(),
            ),
        };
        let any = FacetRow {
            label: t("Any").into(),
            count: None,
            on: !rows.iter().any(|r| r.on),
            closes: true,
            pick: Rc::new(clear),
        };
        rows.insert(0, any);
        rows
    }

    /// The filter menus of the bar. A menu with nothing to choose is left out.
    fn render_facets(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        [
            (Facet::Game, "facet-game", Lucide::Gamepad2, t("Game")),
            (Facet::Date, "facet-date", Lucide::CalendarDays, t("Date")),
            (Facet::Length, "facet-length", Lucide::Clock, t("Length")),
            (Facet::Size, "facet-size", Lucide::HardDrive, t("Size")),
            (Facet::Format, "facet-format", Lucide::FilePlay, t("Format")),
        ]
        .into_iter()
        .filter(|(facet, ..)| *facet != Facet::Game || !self.game_counts.is_empty())
        .map(|(facet, id, icon, name)| self.render_facet(facet, id, icon, name, look, cx))
        .collect()
    }

    /// One filter menu: the button shows what is picked, the list stays open
    /// so more than one value can be picked.
    fn render_facet(
        &self,
        facet: Facet,
        id: &'static str,
        icon: Lucide,
        name: &'static str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = Rc::new(self.facet_rows(facet));
        let picked: Vec<String> = rows
            .iter()
            .skip(1)
            .filter(|r| r.on)
            .map(|r| r.label.to_string())
            .collect();
        let active = !picked.is_empty();
        let label = match picked.as_slice() {
            [] => name.to_string(),
            [one] => one.clone(),
            [first, rest @ ..] => format!("{first} +{}", rest.len()),
        };
        // A long game name must not push the bar into another line.
        let short = match label.char_indices().nth(22) {
            Some((end, _)) => format!("{}\u{2026}", &label[..end]),
            None => label,
        };
        let open = self.facet_open == Some(facet);
        let entity = cx.entity();
        let app = entity.clone();
        let look = *look;
        gpui_kit::component::popover::Popover::new((id, 1usize))
            .anchor(Anchor::TopLeft)
            .trigger(
                Button::new(id)
                    .outline()
                    .icon(Icon::new(icon))
                    .dropdown_caret(true)
                    .selected(open)
                    .label(short)
                    .tooltip(if active {
                        format!("{name}: {}", picked.join(", "))
                    } else {
                        name.to_string()
                    })
                    .when(active, |b| b.border_color(look.c(|p| p.signal)))
                    .text_color(if active {
                        look.c(|p| p.text)
                    } else {
                        look.c(|p| p.text_muted)
                    }),
            )
            .open(open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| {
                    if *open {
                        this.facet_open = Some(facet);
                    } else if this.facet_open == Some(facet) {
                        this.facet_open = None;
                    }
                    cx.notify();
                });
            })
            .content(move |_, _, cx| {
                let list = rows
                    .iter()
                    .enumerate()
                    .map(|(ix, row)| facet_row(ix, row, &app, &look));
                let list = v_flex()
                    .id("facet-list")
                    .w(size::FACET_W)
                    .max_h(size::PICKER_H)
                    .overflow_y_scroll()
                    .children(list)
                    .test_support();
                enter(list, "facet-list-in", cx.reduce_motion())
            })
            .into_any_element()
    }
}

/// One value of a filter menu: a check mark, the name and the number of clips.
fn facet_row(ix: usize, row: &FacetRow, app: &Entity<NyxovApp>, look: &Look) -> impl IntoElement {
    let (app, pick, closes) = (app.clone(), row.pick.clone(), row.closes);
    let hover = look.c(|p| p.hover);
    control(
        div().id(("facet-option", ix)),
        Role::CheckBox,
        row.label.clone(),
        row.on,
        look,
    )
    .flex()
    .items_center()
    .gap(space::SM)
    .px(space::SM)
    .py(space::XS)
    .rounded(size::RADIUS)
    .cursor_pointer()
    .hover(move |s| s.bg(hover))
    .text_size(text::BODY)
    .text_color(look.c(|p| p.text))
    .child(
        div()
            .size(size::ICON)
            .flex_shrink_0()
            .when(row.on, |el| el.child(Icon::new(IconName::Check).small())),
    )
    .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
    .children(
        row.count
            .map(|n| count_badge(n, look.c(|p| p.pressed), look.c(|p| p.text_muted))),
    )
    .on_click(move |_, _, cx| {
        app.update(cx, |this, cx| {
            pick(&mut this.filters);
            if closes {
                this.facet_open = None;
            }
            this.refilter(cx);
        })
    })
    .test_support()
}

/// A number in a small pill.
fn count_badge(count: usize, bg: gpui_kit::Hsla, fg: gpui_kit::Hsla) -> gpui_kit::Div {
    div()
        .px(space::XS)
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(text::BADGE)
        .font_features(crate::fonts::tnum())
        .child(count.to_string())
}
