//! The settings workspace shares the app window and platform title bar.

use egui::{Color32, Frame, Margin, RichText, ScrollArea, TextEdit, Ui, vec2};

use crate::theme::{self, icon};

use super::{App, Page, widgets};

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
enum Category {
    #[default]
    General,
    Accounts,
    Playback,
    Audio,
    Downloads,
    Connections,
    Shortcuts,
    Network,
    Updates,
}

impl Category {
    const ALL: [Self; 9] = [
        Self::General,
        Self::Accounts,
        Self::Playback,
        Self::Audio,
        Self::Downloads,
        Self::Connections,
        Self::Shortcuts,
        Self::Network,
        Self::Updates,
    ];

    fn details(self) -> (&'static str, char, &'static str) {
        match self {
            Self::General => (
                "General",
                icon::SPARKLES,
                "appearance theme mode light dark system colour color size zoom home gradient desktop notifications window graphics renderer metal dx12 opengl restart",
            ),
            Self::Accounts => (
                "Accounts",
                icon::CIRCLE_USER,
                "account sign in sign out login logout google spotify youtube music channel",
            ),
            Self::Playback => (
                "Playback",
                icon::PLAY,
                "autoplay output device songs music videos sponsorblock skip automix crossfade queue",
            ),
            Self::Audio => (
                "Audio",
                icon::HEADPHONES,
                "hi-res hires lossless dolby atmos quality loudness normalization addon",
            ),
            Self::Downloads => (
                "Downloads",
                icon::DOWNLOAD,
                "download storage folder location change open offline m4a",
            ),
            Self::Connections => (
                "Connections",
                icon::LINK,
                "discord last.fm lastfm scrobble import transfer spotify playlists liked songs youtube music",
            ),
            Self::Shortcuts => (
                "Shortcuts",
                icon::LIST_CHECKS,
                "keyboard keys hotkeys player search lyrics settings back forward",
            ),
            Self::Network => (
                "Network",
                icon::RADIO,
                "proxy system custom address connection test internet restart",
            ),
            Self::Updates => (
                "Updates",
                icon::HISTORY,
                "version update check download restart",
            ),
        }
    }

    fn matches(self, query: &str) -> bool {
        let (title, _, keywords) = self.details();
        let title = title.to_ascii_lowercase();
        query
            .split_whitespace()
            .all(|word| title.contains(word) || keywords.contains(word))
    }

    fn show(self, app: &mut App, ui: &mut Ui) {
        match self {
            Self::General => {
                super::settings_appearance(app, ui);
                #[cfg(target_os = "macos")]
                super::settings_notifications(app, ui);
                super::settings_window(app, ui);
            }
            Self::Accounts => super::settings_account(app, ui),
            Self::Playback => super::settings_playback(app, ui),
            Self::Audio => super::settings_audio(app, ui),
            Self::Downloads => super::settings_downloads(ui),
            Self::Connections => {
                super::settings_connections(app, ui);
                if !app.spotify_mode {
                    crate::ui::transfer::settings_section(app, ui);
                }
            }
            Self::Shortcuts => super::settings_shortcuts(ui),
            Self::Network => super::settings_network(app, ui),
            Self::Updates => super::settings_updates(app, ui),
        }
    }
}

#[derive(Clone, Default)]
struct Navigation {
    visit: u64,
    category: Category,
    query: String,
}

pub(super) fn show(app: &mut App, ui: &mut Ui) {
    let id = egui::Id::unique("settings-workspace-navigation");
    let mut nav: Navigation = ui.data(|data| data.get_temp(id)).unwrap_or_default();
    if nav.visit != app.page_visit {
        nav = Navigation {
            visit: app.page_visit,
            ..Default::default()
        };
    }

    let (sidebar, content) = if theme::light() {
        (
            Color32::from_rgb(238, 240, 244),
            Color32::from_rgb(249, 250, 252),
        )
    } else {
        (Color32::from_rgb(26, 29, 35), Color32::from_rgb(32, 35, 42))
    };
    let width = (ui.available_width() * 0.25).clamp(138.0, 216.0);
    let side = egui::Panel::left("settings-sidebar")
        .exact_size(width)
        .resizable(false)
        .show_separator_line(true)
        .frame(Frame::new().fill(sidebar).inner_margin(Margin {
            left: 12,
            right: 12,
            top: 48,
            bottom: 12,
        }))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Frame::new()
                .fill(theme::glass(0.07))
                .corner_radius(8)
                .inner_margin(Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(icon::SEARCH)
                                .font(theme::icon_font(14.0))
                                .color(theme::text_dim()),
                        );
                        let search = TextEdit::singleline(&mut nav.query)
                            .frame(Frame::NONE)
                            .hint_text("Search settings")
                            .desired_width(ui.available_width());
                        ui.add(search);
                    });
                });
            ui.add_space(16.0);

            let query = nav.query.trim().to_ascii_lowercase();
            let visible: Vec<_> = Category::ALL
                .into_iter()
                .filter(|category| category.matches(&query))
                .collect();
            if !visible.contains(&nav.category)
                && let Some(first) = visible.first()
            {
                nav.category = *first;
            }
            ScrollArea::vertical()
                .id_salt("settings-categories")
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Image::new(egui::include_image!("../../../assets/icon/icon.png"))
                                .fit_to_exact_size(vec2(32.0, 32.0)),
                        );
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Dawn FM")
                                    .font(theme::bold(15.0))
                                    .color(theme::text()),
                            );
                            ui.label(
                                RichText::new(format!("v{}", crate::update::current_version()))
                                    .font(theme::regular(11.0))
                                    .color(theme::text_dim()),
                            );
                        });
                    });
                    ui.add_space(14.0);
                    ui.spacing_mut().item_spacing.y = 3.0;
                    for category in visible.iter().copied() {
                        if category_button(ui, category, nav.category == category).clicked() {
                            nav.category = category;
                        }
                    }
                    if visible.is_empty() {
                        ui.label(
                            RichText::new("No matching sections")
                                .font(theme::regular(12.0))
                                .color(theme::text_dim()),
                        );
                    }
                });
            !visible.is_empty()
        });
    app.scroll_panes.push(side.response.rect);

    let good_match = side.inner;
    let pane = egui::CentralPanel::default()
        .frame(
            Frame::new()
                .fill(content)
                .inner_margin(Margin::symmetric(18, 0)),
        )
        .show(ui, |ui| {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let back =
                    widgets::icon_button(ui, icon::CHEVRON_LEFT, 18.0, "Back to player", false);
                if back.clicked() {
                    if app.back.is_empty() {
                        app.go(Page::Home);
                    } else {
                        app.nav_back();
                    }
                }
                ui.heading(
                    RichText::new("Settings")
                        .font(theme::bold(19.0))
                        .color(theme::text()),
                );
                ui.label(
                    RichText::new("/")
                        .font(theme::regular(15.0))
                        .color(theme::text_faint()),
                );
                ui.label(
                    RichText::new(if good_match {
                        nav.category.details().0
                    } else {
                        "Search"
                    })
                    .font(theme::semibold(15.0))
                    .color(theme::text_dim()),
                );
            });
            ui.add_space(8.0);
            ui.separator();
            ScrollArea::vertical()
                .id_salt(("settings-body", nav.visit, nav.category))
                .auto_shrink(false)
                .show(ui, |ui| {
                    if good_match {
                        nav.category.show(app, ui);
                    } else {
                        ui.add_space(22.0);
                        ui.label(
                            RichText::new("No settings match your search.")
                                .font(theme::regular(14.0))
                                .color(theme::text_dim()),
                        );
                    }
                    ui.add_space(24.0);
                })
                .inner_rect
        });
    app.scroll_panes.push(pane.inner);
    ui.data_mut(|data| data.insert_temp(id, nav));
}

fn category_button(ui: &mut Ui, category: Category, selected: bool) -> egui::Response {
    let (label, glyph, _) = category.details();
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, label));
    if selected || resp.hovered() || resp.has_focus() {
        ui.painter()
            .rect_filled(r, 8.0, theme::glass(if selected { 0.14 } else { 0.08 }));
    }
    let icon_center = egui::pos2(r.left() + 16.0, r.center().y);
    widgets::icon_at(ui, icon_center, glyph, 15.0, theme::text_dim());
    ui.painter().text(
        egui::pos2(r.left() + 31.0, r.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        if selected {
            theme::semibold(13.0)
        } else {
            theme::regular(13.0)
        },
        theme::text(),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
