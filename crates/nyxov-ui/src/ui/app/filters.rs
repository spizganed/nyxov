//! Which clips the library shows: search, filters, game chips and the sort.

use super::*;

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

    fn toggle_game_filter(&mut self, game: String, cx: &mut Context<Self>) {
        if !self.filters.games.remove(&game) {
            self.filters.games.insert(game);
        }
        self.refilter(cx);
    }

    fn clear_game_filters(&mut self, cx: &mut Context<Self>) {
        if !self.filters.games.is_empty() {
            self.filters.games.clear();
            self.refilter(cx);
        }
    }

    fn clear_advanced_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filters.clear_advanced();
        self.date_from_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.date_to_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.refilter(cx);
    }

    pub(super) fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Filter::All;
        self.filters.clear_all();
        self.date_from_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.date_to_input
            .update(cx, |s, cx| s.set_value("", window, cx));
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
        let current = self.prefs.sort;
        let sort = Button::new("sort")
            .outline()
            .icon(Icon::empty().path(ARROW_UP_DOWN))
            .label(current.label())
            .text_color(look.c(|p| p.text_muted))
            .tooltip(tf("Sort by {0}", &[&current.label()]))
            .dropdown_menu_with_anchor(Anchor::BottomRight, {
                let entity = entity.clone();
                move |menu, _, _| {
                    let entity = entity.clone();
                    sort_menu(menu, current, move |key, _, cx| {
                        entity.update(cx, |this, cx| this.set_sort(key, cx))
                    })
                }
            });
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
        let adv_count = self.filters.advanced_count();
        let filters_label = if adv_count > 0 {
            tf("Filters ({0})", &[&adv_count])
        } else {
            t("Filters").to_string()
        };
        let filters_btn = Button::new("filters-toggle")
            .outline()
            .label(filters_label)
            .icon(IconName::ChevronDown)
            .text_color(if adv_count > 0 || self.filters_open {
                look.c(|p| p.text)
            } else {
                look.c(|p| p.text_muted)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.filters_open = !this.filters_open;
                cx.notify();
            }));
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
                rems(4.5),
                look,
                move |ix, _, cx| entity.update(cx, |this, cx| this.set_filter(filters[ix], cx)),
            ))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .ml_auto()
                    .gap(space::MD)
                    .children(self.review_button(cx))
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
                    })
                    .child(filters_btn)
                    .child(sort)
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

    /// Game/app filter row built strictly from clip labels in the library.
    /// Shows chips (up to 8) or a compact multi-select dropdown when many.
    pub(super) fn render_game_chips(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.game_counts.is_empty() {
            return None;
        }
        let all_active = self.filters.games.is_empty();
        if self.game_counts.len() > 8 {
            let selected_n = self.filters.games.len();
            let label = if selected_n > 0 {
                tf("Games ({0})", &[&selected_n])
            } else {
                t("Games").to_string()
            };
            let entity = cx.entity();
            let items = self.game_counts.clone();
            let selected = self.filters.games.clone();
            let dropdown = Button::new("games-dropdown")
                .outline()
                .small()
                .label(label)
                .icon(IconName::ChevronDown)
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                    let entity = entity.clone();
                    let items = items.clone();
                    let selected = selected.clone();
                    let menu = menu.item(
                        gpui_kit::component::menu::PopupMenuItem::element({
                            let all_active = selected.is_empty();
                            move |_, cx| {
                                let look = *Look::global(cx);
                                h_flex()
                                    .gap(space::SM)
                                    .py(space::XS)
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text))
                                    .child(
                                        div()
                                            .w(size::ICON)
                                            .flex_shrink_0()
                                            .when(all_active, |el| {
                                                el.child(Icon::new(IconName::Check).small())
                                            }),
                                    )
                                    .child(t("All"))
                            }
                        })
                        .on_click({
                            let entity = entity.clone();
                            move |_, _, cx| {
                                entity.update(cx, |this, cx| this.clear_game_filters(cx))
                            }
                        }),
                    );
                    items.into_iter().fold(menu, |menu, (name, count)| {
                        let checked = selected.contains(&name);
                        let toggle_name = name.clone();
                        let entity = entity.clone();
                        menu.item(
                            gpui_kit::component::menu::PopupMenuItem::element(move |_, cx| {
                                let look = *Look::global(cx);
                                h_flex()
                                    .gap(space::SM)
                                    .py(space::XS)
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text))
                                    .child(
                                        div().w(size::ICON).flex_shrink_0().when(checked, |el| {
                                            el.child(Icon::new(IconName::Check).small())
                                        }),
                                    )
                                    .child(name.clone())
                                    .child(count_badge(
                                        count,
                                        look.c(|p| p.pressed),
                                        look.c(|p| p.text_muted),
                                    ))
                            })
                            .on_click(move |_, _, cx| {
                                let n = toggle_name.clone();
                                entity.update(cx, |this, cx| this.toggle_game_filter(n, cx));
                            }),
                        )
                    })
                });
            return Some(
                h_flex()
                    .id("game-chips")
                    .flex_shrink_0()
                    .px(space::XL)
                    .pb(space::SM)
                    .gap(space::XS)
                    .child(dropdown)
                    .when(!all_active, |el| {
                        el.child(
                            filter_chip("game-chip-all", t("All").into(), false, look).on_click(
                                cx.listener(|this, _, _, cx| this.clear_game_filters(cx)),
                            ),
                        )
                    })
                    .test_support()
                    .into_any_element(),
            );
        }
        let mut row = h_flex()
            .id("game-chips")
            .flex_shrink_0()
            .flex_wrap()
            .px(space::XL)
            .pb(space::SM)
            .gap(space::XS)
            .child(
                filter_chip("game-chip-all", t("All").into(), all_active, look)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_game_filters(cx)))
                    .test_support(),
            );
        for (ix, (name, count)) in self.game_counts.iter().enumerate() {
            let active = self.filters.games.contains(name);
            let toggle_name = name.clone();
            row = row.child(
                count_chip(("game-chip", ix), name, *count, active, look)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_game_filter(toggle_name.clone(), cx);
                    }))
                    .test_support(),
            );
        }
        Some(row.test_support().into_any_element())
    }

    /// Collapsed advanced filters panel (Date, Length, Size, Format).
    pub(super) fn render_filters_panel(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.filters_open {
            return None;
        }
        let mut date_row = h_flex()
            .gap(space::XS)
            .items_center()
            .flex_wrap()
            .child(filter_group_label(t("Date"), look));
        for (ix, &preset) in DatePreset::ALL.iter().enumerate() {
            let active = self.filters.dates.contains(&preset);
            date_row = date_row.child(
                filter_chip(("date-chip", ix), preset.label().into(), active, look).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.filters.dates.remove(&preset) {
                            this.filters.dates.insert(preset);
                        }
                        this.refilter(cx);
                    }),
                ),
            );
        }
        date_row = date_row
            .child(
                div()
                    .w(rems(7.2))
                    .child(Input::new(&self.date_from_input).id("date-from")),
            )
            .child(
                div()
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(t("To")),
            )
            .child(
                div()
                    .w(rems(7.2))
                    .child(Input::new(&self.date_to_input).id("date-to")),
            );

        let mut length_row = h_flex()
            .gap(space::XS)
            .items_center()
            .child(filter_group_label(t("Length"), look));
        for (ix, &range) in LengthRange::ALL.iter().enumerate() {
            let active = self.filters.lengths.contains(&range);
            length_row = length_row.child(
                filter_chip(("length-chip", ix), range.label().into(), active, look).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.filters.lengths.remove(&range) {
                            this.filters.lengths.insert(range);
                        }
                        this.refilter(cx);
                    }),
                ),
            );
        }

        let mut size_row = h_flex()
            .gap(space::XS)
            .items_center()
            .child(filter_group_label(t("Size"), look));
        for (ix, &range) in SizeRange::ALL.iter().enumerate() {
            let active = self.filters.sizes.contains(&range);
            size_row = size_row.child(
                filter_chip(("size-chip", ix), range.label().into(), active, look).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.filters.sizes.remove(&range) {
                            this.filters.sizes.insert(range);
                        }
                        this.refilter(cx);
                    }),
                ),
            );
        }

        let mut format_row = h_flex()
            .gap(space::XS)
            .items_center()
            .child(filter_group_label(t("Format"), look));
        for (ix, &fmt) in Format::ALL.iter().enumerate() {
            let active = self.filters.formats.contains(&fmt);
            format_row = format_row.child(
                filter_chip(("format-chip", ix), fmt.label().into(), active, look).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.filters.formats.remove(&fmt) {
                            this.filters.formats.insert(fmt);
                        }
                        this.refilter(cx);
                    }),
                ),
            );
        }

        let clear_disabled = self.filters.advanced_count() == 0;
        Some(
            h_flex()
                .id("filters-panel")
                .flex_shrink_0()
                .flex_wrap()
                .mx(space::XL)
                .mb(space::SM)
                .px(space::MD)
                .py(space::SM)
                .gap(space::MD)
                .bg(look.c(|p| p.panel))
                .border_1()
                .border_color(look.c(|p| p.tick))
                .rounded(size::RADIUS_LG)
                .child(date_row)
                .child(length_row)
                .child(size_row)
                .child(format_row)
                .when(!clear_disabled, |el| {
                    el.child(
                        Button::new("filters-clear")
                            .ghost()
                            .small()
                            .label(t("Clear"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_advanced_filters(window, cx);
                            })),
                    )
                })
                .test_support()
                .into_any_element(),
        )
    }
}

/// Size and date under the title of a card.
fn filter_group_label(label: &'static str, look: &Look) -> impl IntoElement {
    div()
        .text_size(text::DETAIL)
        .text_color(look.c(|p| p.text_muted))
        .mr(space::XXS)
        .child(label)
}

fn filter_chip(
    id: impl Into<gpui_kit::ElementId>,
    label: String,
    active: bool,
    look: &Look,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    chip_body(id, label.clone(), active, look).child(label)
}

/// A filter chip of a game: its name and the number of clips in a badge.
fn count_chip(
    id: impl Into<gpui_kit::ElementId>,
    name: &str,
    count: usize,
    active: bool,
    look: &Look,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let (bg, fg) = if active {
        (look.on_accent().opacity(0.2), look.on_accent())
    } else {
        (look.c(|p| p.pressed), look.c(|p| p.text_muted))
    };
    chip_body(id, format!("{name} \u{b7} {count}"), active, look)
        .flex()
        .items_center()
        .gap(space::XS)
        .child(name.to_string())
        .child(count_badge(count, bg, fg))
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

/// The frame of a chip. `label` is its name for a screen reader.
fn chip_body(
    id: impl Into<gpui_kit::ElementId>,
    label: String,
    active: bool,
    look: &Look,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let accent = look.c(|p| p.signal);
    let bg = if active { accent } else { look.c(|p| p.panel) };
    let border = if active { accent } else { look.c(|p| p.tick) };
    let fg = if active {
        look.on_accent()
    } else {
        look.c(|p| p.text)
    };
    control(div().id(id), Role::Button, label, active, look)
        .px(space::SM)
        .py(space::XXS)
        .rounded(size::RADIUS)
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(text::DETAIL)
        .text_color(fg)
        .cursor_pointer()
}
