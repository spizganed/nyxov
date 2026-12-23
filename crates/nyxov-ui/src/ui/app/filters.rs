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
    toggle: Rc<dyn Fn(&mut LibraryFilters)>,
}

impl FacetRow {
    /// One row for each value of a group. A click adds or removes the value.
    fn group<T: Copy + Ord + 'static>(
        all: &[T],
        picked: &BTreeSet<T>,
        label: fn(T) -> &'static str,
        set: fn(&mut LibraryFilters) -> &mut BTreeSet<T>,
    ) -> Vec<Self> {
        all.iter()
            .map(|&value| Self {
                label: label(value).into(),
                count: None,
                on: picked.contains(&value),
                toggle: Rc::new(move |f| flip(set(f), value)),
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

    /// Clear the picked values of one filter menu.
    fn clear_facet(&mut self, facet: Facet, window: &mut Window, cx: &mut Context<Self>) {
        match facet {
            Facet::Game => self.filters.games.clear(),
            Facet::Date => {
                self.filters.dates.clear();
                self.clear_date_range(window, cx);
            }
            Facet::Length => self.filters.lengths.clear(),
            Facet::Size => self.filters.sizes.clear(),
            Facet::Format => self.filters.formats.clear(),
        }
        self.refilter(cx);
    }

    fn clear_date_range(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filters.date_from = None;
        self.filters.date_to = None;
        for input in [&self.date_from_input, &self.date_to_input] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    pub(super) fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Filter::All;
        self.filters = LibraryFilters::default();
        self.clear_date_range(window, cx);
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
            Segment::new(t("All"), t("Show all clips")),
            Segment::new(t("Starred"), t("Show starred clips only")),
            Segment::new(t("Originals"), t("Show clips that are no saved edits")),
            Segment::new(t("Edits"), t("Show saved edits only")),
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
                rems(5.4),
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
                const IDS: [&str; 5] = [
                    "sort-date",
                    "sort-size",
                    "sort-length",
                    "sort-name",
                    "sort-game",
                ];
                let rows = SortKey::rows().into_iter().zip(IDS);
                v_flex()
                    .id("sort-list")
                    .w(size::SORT_W)
                    .p(space::SM)
                    .gap(space::SM)
                    .children(rows.map(|((name, orders), id)| {
                        let app = app.clone();
                        let segments = orders
                            .iter()
                            .map(|o| Segment::new(o.order(), tf("Sort by {0}", &[&o.label()])))
                            .collect();
                        h_flex()
                            .justify_between()
                            .gap(space::MD)
                            .child(
                                div()
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text))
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

    /// The rows of one filter menu.
    fn facet_rows(&self, facet: Facet) -> Vec<FacetRow> {
        let f = &self.filters;
        match facet {
            Facet::Game => self
                .game_counts
                .iter()
                .map(|(name, count)| {
                    let game = name.clone();
                    FacetRow {
                        label: name.clone().into(),
                        count: Some(*count),
                        on: f.games.contains(name),
                        toggle: Rc::new(move |f| flip(&mut f.games, game.clone())),
                    }
                })
                .collect(),
            Facet::Date => FacetRow::group(&DatePreset::ALL, &f.dates, DatePreset::label, |f| {
                &mut f.dates
            }),
            Facet::Length => {
                FacetRow::group(&LengthRange::ALL, &f.lengths, LengthRange::label, |f| {
                    &mut f.lengths
                })
            }
            Facet::Size => FacetRow::group(&SizeRange::ALL, &f.sizes, SizeRange::label, |f| {
                &mut f.sizes
            }),
            Facet::Format => {
                FacetRow::group(&Format::ALL, &f.formats, Format::label, |f| &mut f.formats)
            }
        }
    }

    /// The filter menus of the bar. A menu with nothing to choose is left out.
    fn render_facets(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        [
            (Facet::Game, "facet-game", t("Game")),
            (Facet::Date, "facet-date", t("Date")),
            (Facet::Length, "facet-length", t("Length")),
            (Facet::Size, "facet-size", t("Size")),
            (Facet::Format, "facet-format", t("Format")),
        ]
        .into_iter()
        .filter(|(facet, ..)| *facet != Facet::Game || !self.game_counts.is_empty())
        .map(|(facet, id, name)| self.render_facet(facet, id, name, look, cx))
        .collect()
    }

    /// One filter menu: the button shows what is picked, the list stays open
    /// so more than one value can be picked.
    fn render_facet(
        &self,
        facet: Facet,
        id: &'static str,
        name: &'static str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = Rc::new(self.facet_rows(facet));
        let mut picked: Vec<String> = rows
            .iter()
            .filter(|r| r.on)
            .map(|r| r.label.to_string())
            .collect();
        if facet == Facet::Date {
            let (from, to) = (self.filters.date_from, self.filters.date_to);
            if from.is_some() || to.is_some() {
                let day = |d: Option<jiff::civil::Date>| d.map(|d| d.to_string());
                picked.push(format!(
                    "{}\u{2013}{}",
                    day(from).unwrap_or_default(),
                    day(to).unwrap_or_default()
                ));
            }
        }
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
        let dates = (facet == Facet::Date)
            .then(|| (self.date_from_input.clone(), self.date_to_input.clone()));
        let entity = cx.entity();
        let app = entity.clone();
        let look = *look;
        gpui_kit::component::popover::Popover::new((id, 1usize))
            .anchor(Anchor::TopLeft)
            .trigger(
                Button::new(id)
                    .outline()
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
            .content(move |_, _, _| {
                let list = rows
                    .iter()
                    .enumerate()
                    .map(|(ix, row)| facet_row(ix, row, &app, &look));
                v_flex()
                    .id("facet-list")
                    .w(size::FACET_W)
                    .max_h(size::PICKER_H)
                    .overflow_y_scroll()
                    .children(list)
                    .children(dates.clone().map(|(from, to)| {
                        h_flex()
                            .p(space::SM)
                            .gap(space::XS)
                            .child(div().flex_1().child(Input::new(&from).id("date-from")))
                            .child(
                                div()
                                    .text_size(text::DETAIL)
                                    .text_color(look.c(|p| p.text_muted))
                                    .child("\u{2013}"),
                            )
                            .child(div().flex_1().child(Input::new(&to).id("date-to")))
                    }))
                    .when(active, |el| {
                        let app = app.clone();
                        el.child(
                            Button::new("facet-clear")
                                .ghost()
                                .w_full()
                                .label(t("Clear"))
                                .text_color(look.c(|p| p.text_muted))
                                .on_click(move |_, window, cx| {
                                    app.update(cx, |this, cx| this.clear_facet(facet, window, cx))
                                }),
                        )
                    })
                    .test_support()
            })
            .into_any_element()
    }
}

/// One value of a filter menu: a check mark, the name and the number of clips.
fn facet_row(ix: usize, row: &FacetRow, app: &Entity<NyxovApp>, look: &Look) -> impl IntoElement {
    let (app, toggle) = (app.clone(), row.toggle.clone());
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
            toggle(&mut this.filters);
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
