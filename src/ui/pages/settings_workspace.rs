//! Toolbar tabs and native window for macOS Settings.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use egui::{
    Color32, Frame, Margin, RichText, ScrollArea, Ui, ViewportBuilder, ViewportCommand, ViewportId, WindowLevel,
    pos2, vec2,
};

use crate::theme::{self, icon};

use super::{App, widgets};

const TITLE: &str = "Dawn FM Settings";
const SIZE: egui::Vec2 = vec2(640.0, 540.0);
const TAB_ANIMATION: f32 = 0.14;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
enum Tab {
    #[default]
    Appearance,
    Playback,
    Connections,
    Shortcuts,
    About,
}

impl Tab {
    const ALL: [Self; 5] = [
        Self::Appearance,
        Self::Playback,
        Self::Connections,
        Self::Shortcuts,
        Self::About,
    ];

    fn details(self) -> (&'static str, Option<char>) {
        match self {
            Self::Appearance => ("Appearance", Some(icon::SPARKLES)),
            Self::Playback => ("Playback", Some(icon::PLAY)),
            Self::Connections => ("Connections", Some(icon::LINK)),
            Self::Shortcuts => ("Shortcuts", Some(icon::LIST_CHECKS)),
            Self::About => ("About", None),
        }
    }

    fn show(self, app: &mut App, ui: &mut Ui) {
        match self {
            Self::Appearance => {
                super::settings_appearance(app, ui);
                super::settings_window(app, ui);
            }
            Self::Playback => {
                super::settings_playback(app, ui);
                super::settings_audio(app, ui);
                super::settings_downloads(app, ui);
                super::settings_cache(app, ui);
            }
            Self::Connections => {
                super::settings_account(app, ui);
                super::settings_connections(app, ui);
                if !app.spotify_mode {
                    crate::ui::transfer::settings_section(app, ui);
                }
                super::settings_network(app, ui);
                super::settings_privacy(app, ui);
            }
            Self::Shortcuts => super::settings_shortcuts(app, ui),
            Self::About => {
                ui.vertical_centered(|ui| {
                    ui.add_space(18.0);
                    ui.add(
                        egui::Image::new(egui::include_image!("../../../assets/icon/icon.png"))
                            .fit_to_exact_size(vec2(72.0, 72.0)),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Dawn FM")
                            .font(theme::bold(26.0))
                            .color(theme::text()),
                    );
                    ui.label(
                        RichText::new(format!("Version {}", crate::update::current_version()))
                            .font(theme::regular(13.0))
                            .color(theme::text_dim()),
                    );
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(concat!("Open source · ", env!("CARGO_PKG_LICENSE")))
                            .font(theme::regular(13.0))
                            .color(theme::text_dim()),
                    );
                    ui.add_space(6.0);
                    ui.hyperlink_to(
                        RichText::new("View on GitHub")
                            .font(theme::semibold(13.0))
                            .color(theme::text()),
                        env!("CARGO_PKG_REPOSITORY"),
                    );
                });
                super::settings_updates(app, ui);
                super::settings_feedback(ui);
                if crate::update::installed() || crate::update::portable_dir().is_some() {
                    uninstall(app, ui);
                }
            }
        }
    }
}

fn uninstall(app: &mut App, ui: &mut Ui) {
    let id = egui::Id::unique("confirm-uninstall");
    ui.add_space(12.0);
    if widgets::pill(ui, "Uninstall Dawn FM…", None, false).clicked() {
        ui.data_mut(|data| data.insert_temp(id, false));
    }
    let Some(mut delete) = ui.data(|data| data.get_temp::<bool>(id)) else { return };
    let mut cancel = false;
    let mut confirm = false;
    let modal = egui::Modal::new(id).show(ui.ctx(), |ui| {
        ui.set_width(360.0);
        ui.heading("Move Dawn FM to the Trash?");
        ui.label("Dawn FM will quit. Your settings will stay on this Mac.");
        ui.add_space(10.0);
        ui.checkbox(&mut delete, "Permanently delete all downloaded songs, offline lyrics and related cache files from all download folders.");
        let busy = !crate::downloads::active().is_empty();
        if busy {
            ui.label("Finish or cancel active downloads first.");
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            cancel = ui.button("Cancel").clicked();
            confirm = ui.add_enabled(!busy, egui::Button::new(if delete { "Uninstall and delete songs" } else { "Uninstall and keep songs" })).clicked();
        });
    });
    if cancel || modal.should_close() || confirm {
        ui.data_mut(|data| data.remove::<bool>(id));
    } else {
        ui.data_mut(|data| data.insert_temp(id, delete));
    }
    if confirm && !cancel {
        if let Err(e) = crate::update::trash_current_bundle() {
            rfd::MessageDialog::new().set_title("Can't uninstall Dawn FM").set_description(e.to_string()).show();
            return;
        }
        if delete && let Err(e) = crate::downloads::uninstall_downloads() {
            rfd::MessageDialog::new().set_title("Some files were kept").set_description(e.to_string()).show();
        }
        app.quit(ui.ctx());
    }
}

#[derive(Clone, Copy, Default)]
struct Navigation {
    tab: Tab,
    changed_at: Option<f64>,
    reset_scroll: bool,
}

// Eframe runs both native viewport callbacks on its event-loop thread. The
// deferred callback captures no App state and borrows it only while drawing.
thread_local! {
    static APP: RefCell<Weak<RefCell<App>>> = const { RefCell::new(Weak::new()) };
}

pub(in crate::ui) struct Host(Rc<RefCell<App>>);

impl Host {
    pub(in crate::ui) fn new(app: App) -> Self {
        let app = Rc::new(RefCell::new(app));
        APP.with_borrow_mut(|slot| *slot = Rc::downgrade(&app));
        Self(app)
    }
}

impl eframe::App for Host {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.0.borrow_mut().logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.0.borrow_mut().ui(ui, frame);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.0.borrow_mut().raw_input_hook(ctx, raw);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.0.borrow_mut().save(storage);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.0.borrow_mut().on_exit(gl);
    }
}

pub(in crate::ui) fn window(app: &App, ctx: &egui::Context) {
    let id = viewport_id();
    // Let the player paint first, then create one inactive, hidden native window
    // once input settles. Keep its surface alive between visits. A hidden window
    // needs no frame loop and must not pin the player's artwork.
    let created = ctx.input(|i| i.raw.viewports.contains_key(&id));
    if !app.settings_window_open && !created {
        let idle = ctx.input(|i| i.time) - app.mouse_last_moved;
        if idle < 1.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(1.0 - idle));
            return;
        }
    }
    let fullscreen = app.fullscreen || ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
    let builder = ViewportBuilder::default()
        .with_title(TITLE)
        .with_active(false)
        .with_visible(false)
        .with_window_level(if fullscreen { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal })
        .with_inner_size(SIZE / ctx.zoom_factor())
        .with_resizable(false)
        .with_minimize_button(false)
        .with_maximize_button(false)
        .with_fullsize_content_view(true)
        .with_titlebar_shown(false)
        .with_title_shown(false)
        .with_movable_by_background(false);
    ctx.show_viewport_deferred(id, builder, |ui, class| {
        if class == egui::ViewportClass::Deferred
            && let Some(app) = APP.with_borrow(Weak::upgrade)
        {
            draw_window(&mut app.borrow_mut(), ui);
        }
    });
    // Wake the native window as well as egui: a hidden viewport can still have
    // a repaint outstanding from close, so egui may coalesce a new request.
    if app.settings_window_first_frame {
        crate::images::pin_textures(true);
        if let Some(window) = theme::macos_window(TITLE) {
            unsafe { let () = objc2::msg_send![&*window, setAlphaValue: 0.0_f64]; }
            ctx.send_viewport_cmd_to(id, ViewportCommand::Visible(true));
        }
        ctx.send_viewport_cmd_to(id, ViewportCommand::RequestPaintWhileHidden);
        if !created {
            // An immediate launch into Settings needs a pass to create the surface
            // before eframe can deliver the first paint request.
            ctx.request_repaint();
        }
    } else if app.settings_window_focus {
        ctx.request_repaint_of(id);
    }
}

fn draw_window(app: &mut App, ui: &mut Ui) {
    if !app.settings_window_open {
        return;
    }
    let ctx = ui.ctx().clone();
    let close = ctx.input(|input| {
        input.viewport().close_requested()
            || (app.capturing_shortcut.is_none() && input.modifiers.command && input.key_pressed(egui::Key::W))
    });
    if close {
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        if let (Some(owner), Some(window)) = (theme::macos_window("Dawn FM"), theme::macos_window(TITLE)) {
            unsafe { let () = objc2::msg_send![&*owner, removeChildWindow: &*window]; }
        }
        egui::Popup::close_all(&ctx);
        ctx.memory_mut(|memory| memory.stop_text_input());
        crate::images::pin_textures(false);
        app.set_capturing_shortcut(None);
        app.lastfm_error = None;
        app.lastfm_custom_open = crate::lastfm::has_custom_credentials();
        app.settings_window_open = false;
        app.settings_window_focus = false;
        app.settings_window_first_frame = false;
        app.settings_connections_pending = false;
        ctx.request_repaint_of(ViewportId::ROOT);
        return;
    }
    let open_connections = std::mem::take(&mut app.settings_connections_pending);
    let opening = std::mem::take(&mut app.settings_window_first_frame);
    if opening {
        let navigation = Navigation {
            tab: if open_connections { Tab::Connections } else { Tab::Appearance },
            changed_at: None,
            reset_scroll: true,
        };
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique("preferences-navigation"), navigation));
    } else if open_connections {
        let id = egui::Id::unique("preferences-navigation");
        let mut navigation: Navigation = ctx.data(|data| data.get_temp(id)).unwrap_or_default();
        navigation.tab = Tab::Connections;
        navigation.reset_scroll = true;
        navigation.changed_at = Some(ctx.input(|input| input.time));
        ctx.data_mut(|data| data.insert_temp(id, navigation));
    }
    let now_instant = std::time::Instant::now();
    let (changed_before, blend) = app.sync_appearance_fade(&ctx, now_instant);
    let accent = app.accent_fade.update(app.target_accent(blend), now_instant);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("accent"), accent));
    let colour_before = crate::preset::colour().id;
    let prev_mix = theme::push_mode_mix(blend);
    show(app, ui);
    theme::push_mode_mix(prev_mix);
    if opening {
        prepare_native_window();
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    }
    if std::mem::take(&mut app.settings_window_focus) {
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }
    let (changed_after, _) = app.sync_appearance_fade(&ctx, now_instant);
    let colour_changed = crate::preset::colour().id != colour_before;
    if app.appearance_animating() || changed_before || changed_after || colour_changed {
        ctx.request_repaint();
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    // Settings edits may affect the player. Scrolling and hover animations can
    // stay entirely in this viewport.
    let edited = ctx.input(|input| {
        input.pointer.any_released()
            || input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Key { pressed: true, .. }))
    });
    if edited || !app.actions.is_empty() {
        ctx.request_repaint_of(ViewportId::ROOT);
    }
}

pub(in crate::ui) fn viewport_id() -> ViewportId {
    ViewportId::from_hash_of("settings-window")
}

fn prepare_native_window() {
    let Some(window) = theme::macos_window(TITLE) else {
        return;
    };
    unsafe {
        let animate = !theme::reduced_motion();
        let () = objc2::msg_send![&*window, setAlphaValue: if animate { 0.0_f64 } else { 1.0_f64 }];
        for button in [1_usize, 2] {
            let control: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> =
                objc2::msg_send![&*window, standardWindowButton: button];
            if let Some(control) = control {
                let () = objc2::msg_send![&*control, setHidden: true];
            }
        }
        // The builder already fixes the content size in native points.
        let () = objc2::msg_send![&*window, center];
        // Keep Settings in the active macOS fullscreen Space as an auxiliary
        // window. This does not change its level during normal windowed use.
        let () = objc2::msg_send![&*window, setCollectionBehavior: 1_usize << 8];
        // Order Settings above its owner so the main app cannot cover it after
        // regaining focus; child windows remain scoped to Dawn FM, not other apps.
        if let Some(owner) = theme::macos_window("Dawn FM") {
            let () = objc2::msg_send![&*owner, addChildWindow: &*window, ordered: 1_isize];
        }
        if !animate {
            return;
        }
        // Fade the positioned window as one surface, including its native controls.
        let animation = objc2::class!(NSAnimationContext);
        let () = objc2::msg_send![animation, beginGrouping];
        let context: objc2::rc::Retained<objc2::runtime::AnyObject> =
            objc2::msg_send![animation, currentContext];
        let () = objc2::msg_send![&*context, setDuration: 0.12_f64];
        let animator: objc2::rc::Retained<objc2::runtime::AnyObject> =
            objc2::msg_send![&*window, animator];
        let () = objc2::msg_send![&*animator, setAlphaValue: 1.0_f64];
        let () = objc2::msg_send![animation, endGrouping];
    }
}

fn show(app: &mut App, ui: &mut Ui) {
    let id = egui::Id::unique("preferences-navigation");
    let mut nav: Navigation = ui.data(|data| data.get_temp(id)).unwrap_or_default();
    let now = ui.input(|input| input.time);
    let pane = theme::mix_color(Color32::from_gray(21), Color32::WHITE);
    let toolbar = theme::mix_color(Color32::from_gray(28), Color32::from_gray(248));

    let header = egui::Panel::top("preferences-toolbar")
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::new().fill(toolbar).inner_margin(Margin {
            top: 12,
            bottom: 10,
            ..Margin::ZERO
        }))
        .show(ui, |ui| {
            let width = ui.available_width();
            // AppKit background dragging would also move the window from a slider.
            let toolbar = egui::Rect::from_min_size(ui.max_rect().min, vec2(width, crate::ui::titlebar::HEIGHT));
            crate::ui::titlebar::drag_strip(ui, toolbar, "settings-toolbar");
            let gap = 12.0;
            let count = Tab::ALL.len() as f32;
            let tab_width = ((width - (count - 1.0) * gap - 140.0) / count).clamp(56.0, 72.0);
            let total = tab_width * count + gap * (count - 1.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.add_space(((width - total) * 0.5 - gap).max(0.0));
                for tab in Tab::ALL {
                    if tab_button(ui, tab, tab_width, tab == nav.tab).clicked() && tab != nav.tab {
                        if nav.tab == Tab::Shortcuts {
                            app.set_capturing_shortcut(None);
                        }
                        nav.tab = tab;
                        nav.reset_scroll = true;
                        nav.changed_at = Some(now);
                    }
                }
            });
        });
    let header_rect = header.response.rect;
    ui.painter().hline(
        header_rect.x_range(),
        header_rect.bottom(),
        egui::Stroke::new(1.0, theme::glass(0.12)),
    );

    let opacity = nav.changed_at.filter(|_| !theme::reduced_motion()).map_or(1.0, |changed| {
        let t = ((now - changed) as f32 / TAB_ANIMATION).clamp(0.0, 1.0);
        0.65 + 0.35 * theme::ease_out(t)
    });
    if opacity < 1.0 {
        ui.ctx().request_repaint();
    }
    egui::CentralPanel::default()
        .frame(Frame::new().fill(pane))
        .show(ui, |ui| {
            let salt = ("preferences-pane", nav.tab, app.settings_window_visit);
            if std::mem::take(&mut nav.reset_scroll) {
                egui::scroll_area::State::default().store(ui.ctx(), ui.make_persistent_id(egui::IdSalt::new(salt)));
            }
            ScrollArea::vertical()
                .id_salt(salt)
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.set_opacity(opacity);
                    Frame::new()
                        .inner_margin(Margin::symmetric(24, 16))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            nav.tab.show(app, ui);
                        });
                });
        });
    ui.data_mut(|data| data.insert_temp(id, nav));
}

fn tab_button(ui: &mut Ui, tab: Tab, width: f32, selected: bool) -> egui::Response {
    let (label, glyph) = tab.details();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 62.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, label));
    let selection = theme::anim_bool(
        ui.ctx(),
        response.id.with("selected"),
        selected,
        TAB_ANIMATION,
    );
    let hover = theme::anim_bool(
        ui.ctx(),
        response.id.with("hover"),
        response.hovered() || response.has_focus(),
        TAB_ANIMATION,
    );
    ui.painter().rect(
        rect,
        12.0,
        theme::glass(0.04 * hover + 0.08 * selection),
        egui::Stroke::new(1.0, theme::glass(0.12 * selection)),
        egui::StrokeKind::Inside,
    );
    let normal = theme::mix_ink(Color32::from_gray(174), Color32::from_gray(90));
    let active = theme::mix_ink(Color32::from_gray(244), Color32::from_gray(22));
    let foreground = theme::lerp_color(normal, active, selection);
    let center = pos2(rect.center().x, rect.top() + 21.0);
    if let Some(glyph) = glyph {
        widgets::icon_at(ui, center, glyph, 20.0, foreground);
    } else {
        let stroke = egui::Stroke::new(1.6, foreground);
        ui.painter().circle_stroke(center, 8.5, stroke);
        ui.painter()
            .circle_filled(center - vec2(0.0, 3.3), 1.0, foreground);
        ui.painter()
            .vline(center.x, center.y..=center.y + 4.0, stroke);
    }
    ui.painter().text(
        pos2(rect.center().x, rect.top() + 45.0),
        egui::Align2::CENTER_CENTER,
        label,
        if selected {
            theme::semibold(11.5)
        } else {
            theme::regular(11.5)
        },
        foreground,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_stays_hidden_until_requested_and_reopens_on_the_requested_tab() {
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let id = viewport_id();
        let mut app = App::mock_headless();
        let player = |app: &App, time, created| {
            let mut raw = egui::RawInput { time: Some(time), ..Default::default() };
            if created {
                raw.viewports.entry(id).or_default().parent = Some(ViewportId::ROOT);
            }
            let mut out = ctx.run_ui(raw, |_| window(app, &ctx));
            out.textures_delta.clear();
            out.viewport_output.remove(&id)
        };
        let settings = |app: &mut App, time, close| {
            let mut raw = egui::RawInput {
                viewport_id: id,
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE)),
                ..Default::default()
            };
            let info = raw.viewports.entry(id).or_default();
            info.parent = Some(ViewportId::ROOT);
            if close {
                info.events.push(egui::ViewportEvent::Close);
            }
            let mut out = ctx.run_ui(raw, |ui| draw_window(app, ui));
            out.textures_delta.clear();
            out.viewport_output.remove(&id).unwrap().commands
        };

        assert!(player(&app, 0.0, false).is_none());
        let idle = player(&app, 1.1, false).unwrap();
        assert_eq!(idle.builder.visible, Some(false));
        assert_eq!(idle.builder.active, Some(false));
        assert!(idle.commands.is_empty());

        for (time, tab) in [(2.0, Tab::Connections), (3.0, Tab::Appearance)] {
            if tab == Tab::Connections {
                app.go_account_settings();
            } else {
                app.go(crate::ui::Page::Settings);
            }
            let opening = player(&app, time, true).unwrap();
            assert!(opening.commands.contains(&ViewportCommand::RequestPaintWhileHidden));
            let first = settings(&mut app, time + 0.01, false);
            assert!(first.contains(&ViewportCommand::Visible(true)));
            assert!(first.contains(&ViewportCommand::Focus));
            let nav = ctx.data(|d| d.get_temp::<Navigation>(egui::Id::unique("preferences-navigation"))).unwrap();
            assert_eq!(nav.tab, tab);
            assert!(!app.settings_window_first_frame);

            app.lastfm_error = Some("test".into());
            let closing = settings(&mut app, time + 0.2, true);
            assert!(closing.contains(&ViewportCommand::Visible(false)));
            assert!(!app.settings_window_open && app.lastfm_error.is_none());
            app.mouse_last_moved = time + 0.2;
            let retained = player(&app, time + 0.3, true).unwrap();
            assert!(retained.commands.is_empty());
        }
    }
}
