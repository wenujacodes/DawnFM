//! Dialogs: new and edited playlists, collaborators, confirmations, and their parts.

use egui::{Color32, Ui};

use crate::backend::Req;
use crate::i18n::t;
use crate::model::Target;
use crate::theme;

use super::{Action, App, Dialog, notes, pages, widgets};

impl App {
    pub(super) fn draw_dialog(&mut self, ctx: &egui::Context) {
        if let Some(Dialog::ConfirmDelete { id, title }) = &self.dialog {
            let (id, title) = (id.clone(), title.clone());
            let body = format!("\u{201c}{title}\u{201d} will be removed from your YouTube Music library. This can't be undone.");
            match confirm_delete(ctx, &t!("delete_playlist_confirm"), &body, &t!("delete_playlist")) {
                Some(true) => {
                    self.backend.request(Req::DeletePlaylist(id));
                    self.dialog = None;
                }
                Some(false) => self.dialog = None,
                None => {}
            }
            return;
        }
        if let Some(Dialog::ConfirmDeleteDownload { id, title }) = &self.dialog {
            let body = format!("Permanently delete the local copy of “{title}”, its offline lyrics and cached files? Your online library will stay unchanged.");
            if let Some(yes) = confirm_delete(ctx, "Delete download?", &body, "Delete download") {
                if yes {
                    self.backend.request(Req::DeleteDownload(id.clone()));
                }
                self.dialog = None;
            }
            return;
        }
        let Some(mut dialog) = self.dialog.take() else { return };
        let opacity = theme::anim(ctx, "dialog-opacity", if self.dialog_closing { 0.0 } else { 1.0 }, 0.24);
        if self.dialog_closing && opacity <= 0.01 {
            self.dialog = None;
            self.dialog_closing = false;
            return;
        }
        let accent = self.accent_color();
        let mut done = false;
        let heading = match &dialog {
            Dialog::Credits { .. } => "Song credits".into(),
            Dialog::PickPlaylist(_) => "Save to playlist".into(),
            Dialog::NewPlaylist { .. } => t!("new_playlist"),
            Dialog::EditPlaylist { .. } => t!("edit_playlist"),
            Dialog::ConfirmDelete { .. } => t!("delete_playlist"),
            Dialog::ConfirmDeleteDownload { .. } => "Delete download".into(),
            Dialog::Collaborate { .. } => t!("collaborate"),
        };
        // The same modal card as "Delete playlist?" and the update dialog.
        let modal = egui::Modal::new(egui::Id::unique("playlist-dialog"))
            .frame(notes::surface_frame())
            .backdrop_color(theme::with_alpha(theme::shade(0.42), opacity))
            .show(ctx, |ui| {
            ui.set_opacity(opacity);
            ui.set_width(440.0_f32.min(ctx.content_rect().width() - 48.0));
            crate::glass::surface(
                ui,
                egui::Id::unique("playlist-dialog-glass"),
                egui::Margin { left: 26, right: 26, top: 24, bottom: 22 },
                crate::glass::quiet_panel(16.0, theme::light(), 1.0),
                egui::Frame::NONE,
                |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    ui.label(egui::RichText::new(&*heading).font(theme::bold(22.0)).color(theme::text()));
                    ui.add_space(18.0);
                    match &mut dialog {
                        Dialog::Credits { track, result } => {
                            ui.label(egui::RichText::new(&track.title).font(theme::semibold(17.0)).color(theme::text()));
                            ui.label(egui::RichText::new(track.artist_line()).color(theme::text_dim()));
                            ui.add_space(16.0);
                            match result {
                                None => { ui.spinner(); }
                                Some(None) => { ui.label("Couldn't load song credits."); }
                                Some(Some(credits)) => {
                                    egui::ScrollArea::vertical()
                                        .max_height((ctx.content_rect().height() - 230.0).clamp(80.0, 360.0))
                                        .show(ui, |ui| {
                                            let mut has_credits = false;
                                            for (role, names) in credits.sections.iter().filter(|(_, names)| !names.is_empty()) {
                                                has_credits = true;
                                                field_label(ui, role);
                                                for name in names {
                                                    ui.label(name);
                                                }
                                                ui.add_space(12.0);
                                            }
                                            if !has_credits {
                                                ui.label("No credits are available for this track.");
                                            }
                                            if !credits.sources.is_empty() {
                                                field_label(ui, "Source");
                                                ui.label(credits.sources.join(", "));
                                            }
                                        });
                                }
                            }
                            ui.add_space(16.0);
                            done |= done_button(ui);
                        }
                        Dialog::PickPlaylist(tracks) => {
                            if dialog_row(ui, None, Some(theme::icon::LIST_PLUS), &t!("new_playlist")) {
                                // The name form replaces this picker in the same modal.
                                self.actions.push(Action::NewPlaylist(tracks.clone()));
                                ctx.request_repaint();
                            }
                            ui.add_space(6.0);
                            pages::divider(ui);
                            ui.add_space(6.0);
                            let spotify = tracks.first().is_some_and(|track| crate::spotify::is_spotify_id(&track.id));
                            let library = if spotify { &self.spotify_library } else { &self.library };
                            let cards = library.as_ref().map(|l| &l.playlists);
                            egui::ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]).show(ui, |ui| {
                                for card in cards.into_iter().flatten() {
                                    if let Target::Playlist(id) = &card.target {
                                        let playlist = if spotify { id.starts_with("spotify:playlist:") } else { id.starts_with("PL") };
                                        if !playlist { continue; }
                                        if dialog_row(ui, Some(&card.thumbs), None, &card.title) {
                                            let video_ids = tracks.iter().map(|t| t.id.clone()).collect();
                                            self.backend.request(Req::AddToPlaylist { playlist_id: id.clone(), video_ids });
                                            done = true;
                                        }
                                    }
                                }
                            });
                        }
                        Dialog::NewPlaylist { title, tracks, spotify } => {
                            let name = text_field(ui, &t!("name"), title, false, &t!("my_playlist"));
                            if ui.memory(|m| m.focused().is_none()) { name.request_focus(); }
                            ui.add_space(8.0);
                            ui.label(egui::RichText::new(t!("private_only_you")).font(theme::regular(12.5)).color(theme::text_faint()));
                            ui.add_space(24.0);
                            let enter = name.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            let (ok, cancel) = dialog_buttons(ui, &t!("create"), !title.trim().is_empty(), accent);
                            if (ok || enter) && !title.trim().is_empty() {
                                self.backend.request(Req::CreatePlaylist { title: title.trim().to_owned(), video_ids: tracks.iter().map(|t| t.id.clone()).collect(), spotify: *spotify });
                                done = true;
                            }
                            done |= cancel;
                        }
                        Dialog::EditPlaylist { id, title, description, privacy } => {
                            text_field(ui, &t!("name"), title, false, &t!("playlist_name"));
                            ui.add_space(16.0);
                            text_field(ui, &t!("description"), description, true, &t!("add_optional_description"));
                            ui.add_space(16.0);
                            field_label(ui, "Visibility");
                            privacy_picker(ui, privacy);
                            ui.add_space(26.0);
                            let (ok, cancel) = dialog_buttons(ui, &t!("save"), !title.trim().is_empty(), accent);
                            if ok {
                                self.backend.request(Req::EditPlaylist { id: id.clone(), title: title.trim().to_owned(), description: description.clone(), privacy: privacy.clone() });
                                done = true;
                            }
                            done |= cancel;
                        }
                        Dialog::Collaborate { info, busy, confirm_off, .. } => done = self.collaborate_dialog(ui, info, busy, confirm_off, accent),
                        Dialog::ConfirmDelete { .. } | Dialog::ConfirmDeleteDownload { .. } => unreachable!("drawn by confirm_delete"),
                    }
                },
            );
        });
        let dismissed = modal.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if done || dismissed {
            self.dialog_closing = true;
        }
        if self.dialog_closing && opacity <= 0.01 {
            self.dialog = None;
            self.dialog_closing = false;
        } else {
            self.dialog = Some(dialog);
        }
    }

    /// The Collaborate dialog's body: the two switches, the invite link and who has
    /// joined. True once it's closed.
    fn collaborate_dialog(&mut self, ui: &mut Ui, info: &mut Option<crate::ytm::Collaboration>, busy: &mut bool, confirm_off: &mut bool, accent: Color32) -> bool {
        use crate::ytm::CollabChange;
        let Some(c) = info.clone() else {
            ui.label(egui::RichText::new("Loading…").font(theme::regular(14.0)).color(theme::text_dim()));
            ui.add_space(24.0);
            return done_button(ui);
        };
        let mut change = None;
        if *confirm_off {
            ui.label(egui::RichText::new("Turn off collaboration?").font(theme::semibold(15.0)).color(theme::text()));
            ui.add_space(6.0);
            ui.label(egui::RichText::new("Collaborators will be removed from the playlist. Songs they added stay.").font(theme::regular(13.0)).color(theme::text_dim()));
            ui.add_space(24.0);
            let (ok, cancel) = dialog_buttons(ui, "Turn off", !*busy, accent);
            if ok {
                change = Some(CollabChange::Collaborate(false));
            }
            if ok || cancel {
                *confirm_off = false;
            }
        } else {
            ui.add_enabled_ui(!*busy, |ui| {
                let desc = if c.private && !c.on { "Collaborators can add songs. Makes this private playlist unlisted." } else { "Collaborators can add songs." };
                pages::setting_row(ui, "Collaborate", Some(desc), |ui| {
                    let mut on = c.on;
                    if pages::toggle(ui, &mut on, "Collaborate").changed() {
                        if on { change = Some(CollabChange::Collaborate(true)) } else { *confirm_off = true }
                    }
                });
                if c.on {
                    pages::setting_row(ui, "Allow new collaborators", Some("Turn off to stop new people joining with the link."), |ui| {
                        let mut on = c.allow_new;
                        if pages::toggle(ui, &mut on, "Allow new collaborators").changed() {
                            change = Some(CollabChange::AllowNew(on));
                        }
                    });
                }
            });
            if c.on {
                ui.add_space(10.0);
                if let Some(link) = c.invite_link.as_deref().filter(|_| c.allow_new) {
                    if widgets::pill(ui, "Copy invite link", Some(theme::icon::LINK), true).clicked() {
                        ui.ctx().copy_text(link.to_owned());
                        self.toast("Invite link copied. Whoever opens it can add songs.");
                    }
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Send the link to the people you want to add. They join from YouTube Music.").font(theme::regular(12.5)).color(theme::text_faint()));
                } else {
                    ui.label(egui::RichText::new("New collaborators can't join. Turn on Allow new collaborators for an invite link.").font(theme::regular(12.5)).color(theme::text_faint()));
                }
                ui.add_space(16.0);
                field_label(ui, "Collaborators");
                if c.collaborators.is_empty() {
                    ui.label(egui::RichText::new("No one has joined yet.").font(theme::regular(13.5)).color(theme::text_dim()));
                }
                for name in &c.collaborators {
                    ui.label(egui::RichText::new(name).font(theme::regular(14.0)).color(theme::text()));
                    ui.add_space(4.0);
                }
            }
            ui.add_space(24.0);
            // Each switch applies right away, so there's nothing to cancel.
            if done_button(ui) {
                return true;
            }
        }
        if let Some(change) = change {
            *busy = true;
            self.backend.request(Req::SetCollaboration { info: c, change });
        }
        false
    }
}

fn field_label(ui: &mut Ui, label: &str) {
    ui.label(egui::RichText::new(label).font(theme::semibold(13.0)).color(theme::text_dim()));
    ui.add_space(8.0);
}

/// A labelled text box on a glass fill, like the jam and transfer pages' inputs.
pub(super) fn text_field(ui: &mut Ui, label: &str, text: &mut String, multiline: bool, hint: &str) -> egui::Response {
    text_field_styled(ui, label, text, multiline, false, hint)
}

pub(super) fn password_field(ui: &mut Ui, label: &str, text: &mut String, hint: &str) -> egui::Response {
    text_field_styled(ui, label, text, false, true, hint)
}

fn text_field_styled(ui: &mut Ui, label: &str, text: &mut String, multiline: bool, password: bool, hint: &str) -> egui::Response {
    use egui::{Sense, vec2};
    if !label.is_empty() {
        field_label(ui, label);
    }
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), if multiline { 96.0 } else { 42.0 }), Sense::hover());
    // Painted first, so the text box draws over it.
    let bg = ui.painter().add(egui::Shape::Noop);
    let radius = 8.0;
    let inner = rect.shrink2(vec2(18.0, if multiline { 10.0 } else { 7.0 }));
    let edit = if multiline {
        egui::TextEdit::multiline(text).desired_rows(4)
    } else {
        egui::TextEdit::singleline(text).password(password).align(egui::Align2::LEFT_CENTER)
    };
    let resp = ui.put(
        inner,
        edit.hint_text(egui::RichText::new(hint).color(theme::text_faint())).font(theme::regular(14.0)).frame(egui::Frame::NONE).desired_width(inner.width()),
    );
    let focus = theme::anim_bool(ui.ctx(), resp.id.with("focus"), resp.has_focus(), 0.15);
    if crate::renderer::active() == crate::renderer::Renderer::OpenGl {
        crate::glass::paint_at(ui, bg, resp.id.with("glass"), rect, crate::glass::input(radius, theme::light(), focus * 0.65, 1.0));
        if focus > 0.01 {
            ui.painter().rect_stroke(rect, radius, egui::Stroke::new(1.5, theme::glass(0.24 * focus)), egui::StrokeKind::Inside);
        }
    } else {
        ui.painter().set(bg, egui::Shape::Vec(vec![
            egui::Shape::rect_filled(rect, radius, theme::glass(0.08 + 0.03 * focus)),
            egui::Shape::rect_stroke(rect, radius, egui::Stroke::new(1.0, theme::glass(0.06 + 0.18 * focus)), egui::StrokeKind::Inside),
        ]));
    }
    resp
}

/// Private / Unlisted / Public as one segmented control; nothing picked keeps the current setting.
fn privacy_picker(ui: &mut Ui, privacy: &mut Option<String>) {
    use egui::{Sense, pos2, vec2};
    let (track, track_resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click_and_drag());
    let track_resp = track_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let light = theme::light();
    if crate::renderer::active() == crate::renderer::Renderer::OpenGl {
        crate::glass::paint(ui, ui.scope_id().with("privacy-track-glass"), track, crate::glass::control(crate::glass::Corner::Capsule, light, 0.0, 1.0));
    } else {
        ui.painter().rect_filled(track, 19.0, theme::glass(0.08));
    }
    let options = [("PRIVATE", "Private"), ("UNLISTED", "Unlisted"), ("PUBLIC", "Public")];
    let w = (track.width() - 6.0) / options.len() as f32;
    let cells: Vec<egui::Rect> = (0..options.len())
        .map(|i| egui::Rect::from_min_size(track.min + vec2(3.0 + w * i as f32, 3.0), vec2(w, track.height() - 6.0)))
        .collect();
    let sel_idx = privacy.as_deref().and_then(|v| options.iter().position(|(k, _)| *k == v));

    let seg_id = ui.scope_id().with("privacy-seg");
    let ox = track.min.x;
    let first = cells[0].center().x - ox;
    let last = cells[options.len() - 1].center().x - ox;
    let mut d = crate::glass::load_thumb(ui.ctx(), seg_id);
    let dragged = crate::glass::drag_target(ui.ctx(), seg_id, &track_resp, ox, d.pos.value, first, last, 8.0);
    let held = track_resp.is_pointer_button_down_on() || track_resp.dragged();
    let nearest = |x: f32| {
        (0..options.len())
            .min_by(|a, b| (cells[*a].center().x - ox - x).abs().total_cmp(&(cells[*b].center().x - ox - x).abs()))
            .unwrap_or(0)
    };
    let pointer = ui.input(|i| i.pointer.interact_pos());
    let origin = ui.input(|i| i.pointer.press_origin());
    if track_resp.drag_stopped() || (track_resp.clicked() && dragged.is_none()) {
        let p = pointer.map_or(d.pos.value + ox, |p| p.x);
        let moved = origin.is_some_and(|o| (p - o.x).abs() > 4.0);
        let picked = if moved {
            nearest(d.pos.value)
        } else {
            cells.iter().position(|c| p >= c.min.x && p < c.max.x).unwrap_or(nearest(p - ox))
        };
        if !moved && sel_idx == Some(picked) {
            *privacy = None;
        } else {
            *privacy = Some(options[picked].0.to_owned());
        }
    }

    let sel_idx = privacy.as_deref().and_then(|v| options.iter().position(|(k, _)| *k == v));
    if let Some(sel) = sel_idx {
        let target = dragged.unwrap_or(cells[sel].center().x - ox);
        let rest = vec2(w, track.height() - 4.0);
        let lifted = vec2(w * 1.06 + 4.0, track.height() * 1.28);
        if track_resp.clicked() && d.lift.value < 0.3 {
            d.lift.value = 0.31;
        }
        let follow = if dragged.is_some() && !track_resp.clicked() {
            crate::glass::Tuning::new(0.13, 0.9)
        } else {
            crate::glass::Tuning::new(0.36, 0.80)
        };
        let f = d.step(ui.ctx(), target, follow, held, rest, lifted);
        crate::glass::store_thumb(ui.ctx(), seg_id, d);

        let thumb = egui::Rect::from_center_size(pos2(ox + d.pos.value, track.center().y), f.size);
        let knob = if light { Color32::WHITE } else { Color32::from_gray(96) };
        if crate::renderer::active() == crate::renderer::Renderer::OpenGl {
            let mut style = crate::glass::thumb_glass(thumb, &f, knob, light, 1.0);
            style.material.blur = 0.0;
            style.material.refraction *= 0.72;
            style.material.depth *= 0.55;
            style.material.dispersion *= 0.08;
            style.material.dark_edge *= 0.14;
            style.material.inner_glow *= 1.8;
            style.material.shadow *= 0.45;
            style.material.saturation = 1.0;
            crate::glass::paint(ui, seg_id.with("thumb"), thumb, style);
        } else {
            ui.painter().rect_filled(thumb, thumb.height() * 0.5, knob);
        }
    }

    for (i, (_, label)) in options.into_iter().enumerate() {
        let r = cells[i];
        let on = sel_idx == Some(i);
        let h = crate::glass::spring_bool(ui.ctx(), ui.scope_id().with(("privacy-h", i)), track_resp.hovered() && pointer.is_some_and(|p| r.contains(p)), crate::glass::Tuning::SNAP);
        let s = crate::glass::spring_bool(ui.ctx(), ui.scope_id().with(("privacy-s", i)), on, crate::glass::Tuning::SNAP);
        let fg_on = if light { Color32::from_gray(18) } else { Color32::WHITE };
        let color = theme::lerp_color(theme::with_alpha(theme::text(), 0.70 + 0.30 * h), fg_on, s);
        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, label, theme::semibold(13.0), color);
    }
    if privacy.is_none() {
        ui.add_space(8.0);
        ui.label(egui::RichText::new("Unchanged. Pick one to change who can see it.").font(theme::regular(12.5)).color(theme::text_faint()));
    }
}

/// Cancel and a primary button, right-aligned: (primary clicked, cancel clicked).
fn dialog_buttons(ui: &mut Ui, primary: &str, enabled: bool, accent: Color32) -> (bool, bool) {
    use egui::{Sense, vec2};
    let (mut ok, mut cancel) = (false, false);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let fg = if accent.r() as u32 + accent.g() as u32 + accent.b() as u32 > 480 { Color32::from_gray(15) } else { Color32::WHITE };
        let g = ui.painter().layout_no_wrap(primary.to_owned(), theme::semibold(14.0), fg);
        let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 40.0, 38.0), if enabled { Sense::click() } else { Sense::hover() });
        let resp = widgets::named(resp, primary);
        let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() && enabled, 0.15);
        let fill = theme::lerp_color(accent, Color32::WHITE, 0.12 * h);
        ui.painter().rect_filled(rect, 19.0, theme::with_alpha(fill, if enabled { 1.0 } else { 0.35 }));
        ui.painter().galley_with_override_text_color(rect.center() - g.size() / 2.0, g, theme::with_alpha(fg, if enabled { 1.0 } else { 0.6 }));
        ok = resp.clicked();
        cancel = widgets::pill(ui, &t!("cancel"), None, false).clicked();
    });
    (ok, cancel)
}

/// A lone right-aligned Done for a dialog whose changes apply as they're made.
fn done_button(ui: &mut Ui) -> bool {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| widgets::pill(ui, &t!("done"), None, true).clicked()).inner
}

/// A playlist (or "New playlist") row in the Add to playlist dialog.
fn dialog_row(ui: &mut Ui, thumbs: Option<&[crate::model::Thumb]>, glyph: Option<char>, label: &str) -> bool {
    use egui::{Sense, pos2, vec2};
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
    let resp = widgets::named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 { ui.painter().rect_filled(rect, 10.0, theme::glass(0.08 * h)); }
    let art = egui::Rect::from_center_size(pos2(rect.left() + 28.0, rect.center().y), vec2(40.0, 40.0));
    match (thumbs, glyph) {
        (Some(t), _) => widgets::paint_cover(ui, art, t, 6.0, 1.0),
        (None, Some(g)) => {
            ui.painter().rect_filled(art, 6.0, theme::glass(0.1));
            widgets::icon_at(ui, art.center(), g, 18.0, theme::text());
        }
        _ => {}
    }
    let x = art.right() + 14.0;
    widgets::text_at(ui, pos2(x, rect.center().y - 9.0), label, theme::semibold(14.0), theme::text(), rect.right() - x - 10.0);
    resp.clicked()
}

/// "Delete playlist?" as a modal card: Some(true) delete, Some(false) cancel, None still open.
fn confirm_delete(ctx: &egui::Context, heading: &str, body: &str, action: &str) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::unique("confirm-delete")).frame(notes::surface_frame()).backdrop_color(theme::shade(0.55)).show(ctx, |ui| {
        ui.set_width(400.0_f32.min(ctx.content_rect().width() - 48.0));
        crate::glass::surface(
            ui,
            egui::Id::unique("confirm-delete-glass"),
            egui::Margin { left: 26, right: 26, top: 24, bottom: 22 },
            crate::glass::quiet_panel(16.0, theme::light(), 1.0),
            egui::Frame::NONE,
            |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                ui.label(egui::RichText::new(heading).font(theme::bold(22.0)).color(theme::text()));
                ui.add_space(10.0);
                ui.add(egui::Label::new(egui::RichText::new(body).font(theme::regular(14.0)).color(theme::text_dim())).wrap());
                ui.add_space(22.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    // Destructive action in red, white text.
                    let label = t!("delete");
                    let g = ui.painter().layout_no_wrap(label.to_string(), theme::semibold(14.0), Color32::WHITE);
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(g.size().x + 40.0, 38.0), egui::Sense::click());
                    let resp = widgets::named(resp, action).on_hover_cursor(egui::CursorIcon::PointingHand);
                    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
                    ui.painter().rect_filled(rect, 19.0, theme::lerp_color(Color32::from_rgb(214, 40, 57), Color32::from_rgb(236, 56, 72), h));
                    ui.painter().galley(rect.center() - g.size() / 2.0, g, Color32::WHITE);
                    if resp.clicked() {
                        answer = Some(true);
                    }
                    if widgets::pill(ui, &t!("cancel"), None, false).clicked() {
                        answer = Some(false);
                    }
                });
            },
        );
    });
    if answer.is_none() && (modal.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
        answer = Some(false);
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_playlist_from_picker_keeps_the_song_and_accepts_typing() {
        for (id, spotify) in [("video", false), ("spotify:track:abc", true)] {
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx, "");
            let mut app = App::mock_headless();
            app.logged_in = !spotify;
            app.spotify_user = spotify.then(|| "listener".into());
            let song = crate::model::Track {
                id: id.into(), title: "Song".into(), artists: vec![], album: None, duration: None,
                thumbs: vec![], track_nr: None, plays: None, music_video: false, explicit: false,
            };
            app.apply(Action::AddToPlaylist(vec![song.clone()]));
            let mut frame = |time, events| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0))),
                    time: Some(time), events, ..Default::default()
                };
                let mut output = ctx.run_ui(input, |_| {
                    for action in std::mem::take(&mut app.actions) {
                        app.apply(action);
                    }
                    app.draw_dialog(&ctx);
                });
                output.textures_delta.clear();
                output
            };
            frame(0.0, vec![]);
            let picker = frame(0.3, vec![]);
            let pos = picker.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == t!("new_playlist") => Some(text.pos + text.galley.size() * 0.5),
                _ => None,
            }).expect("New playlist row");
            let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            frame(0.4, vec![egui::Event::PointerMoved(pos), button(true)]);
            frame(0.5, vec![button(false)]);
            frame(0.6, vec![]);
            frame(1.0, vec![egui::Event::Text("Road trip".into())]);
            assert!(!app.dialog_closing);
            let Some(Dialog::NewPlaylist { title, tracks, spotify: source }) = app.dialog else { panic!("name form disappeared") };
            assert_eq!(title, "Road trip");
            assert_eq!(tracks, [song]);
            assert_eq!(source, spotify);
        }
    }
}
