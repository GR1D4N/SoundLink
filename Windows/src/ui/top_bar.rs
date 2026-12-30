//! Custom top bar: app title, sticky link field and the search field.

use egui::{
    Align, Color32, Id, Layout, Pos2, Rect, RichText, Sense, TextEdit, Ui, UiBuilder, Vec2,
};

use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets;
use crate::app::App;
use crate::paths::APP_VERSION;

pub fn draw(app: &mut App, ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 64.0), Sense::hover());
    let content = Rect::from_min_max(
        Pos2::new(rect.left() + 12.0, rect.top()),
        Pos2::new(rect.right() - 12.0, rect.bottom()),
    );
    let row_height = 40.0;
    let row_y = content.center().y - row_height * 0.5;
    let title_rect = Rect::from_min_size(
        Pos2::new(content.left(), row_y),
        Vec2::new(232.0, row_height),
    );
    let search_rect = Rect::from_min_size(
        Pos2::new(content.right() - 216.0, row_y),
        Vec2::new(216.0, row_height),
    );
    let link_rect = Rect::from_min_max(
        Pos2::new(title_rect.right() + 12.0, row_y),
        Pos2::new(search_rect.left() - 12.0, row_y + row_height),
    );

    title(app, ui, title_rect);
    link_field(app, ui, link_rect);
    search_field(app, ui, search_rect);
}

fn title(app: &mut App, ui: &mut Ui, rect: Rect) {
    let response = ui.interact(rect, Id::new("topbar-title"), Sense::click());
    if response.clicked() {
        let now = std::time::Instant::now();
        let recent = app
            .ui
            .title_click_at
            .map(|at| now.duration_since(at).as_millis() < 500)
            .unwrap_or(false);
        app.ui.title_clicks = if recent {
            app.ui.title_clicks.saturating_add(1)
        } else {
            1
        };
        app.ui.title_click_at = Some(now);
        if app.ui.title_clicks >= 3 {
            app.ui.title_clicks = 0;
            app.ui.version_reveal = !app.ui.version_reveal;
        }
    }

    let font = Theme::bold(17.0);
    let galley = ui
        .painter()
        .layout_no_wrap("SoundLink".to_string(), font, Theme::TEXT);
    let mut y = rect.center().y - galley.size().y * 0.5;
    if app.ui.version_reveal {
        y -= 6.0;
    }
    ui.painter().galley(
        Pos2::new(rect.center().x - galley.size().x * 0.5, y),
        galley,
        Theme::TEXT,
    );
    if app.ui.version_reveal {
        let small = ui.painter().layout_no_wrap(
            APP_VERSION.to_string(),
            Theme::font(10.5),
            Theme::TEXT_TERTIARY,
        );
        ui.painter().galley(
            Pos2::new(rect.center().x - small.size().x * 0.5, y + 20.0),
            small,
            Theme::TEXT_TERTIARY,
        );
    }
}

fn link_field(app: &mut App, ui: &mut Ui, rect: Rect) {
    let add_size = 40.0;
    let field_rect = Rect::from_min_max(
        rect.min,
        Pos2::new(rect.right() - add_size - 10.0, rect.bottom()),
    );
    let focused = app.ui.link_has_focus;
    let fill = if focused {
        Color32::from_rgb(0x2F, 0x29, 0x43)
    } else {
        Theme::FIELD
    };
    ui.painter().rect_filled(field_rect, 20.0, fill);

    let inner = Rect::from_min_max(
        field_rect.min + Vec2::new(14.0, 0.0),
        field_rect.max - Vec2::new(14.0, 0.0),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 8.0;
    let icon_rect = Rect::from_center_size(
        Pos2::new(child.cursor().left_center().x + 12.0, inner.center().y),
        Vec2::new(24.0, 28.0),
    );
    let icon_response = child.interact(icon_rect, Id::new("link-pick"), Sense::click());
    // No hover plate on the icon: it lives inside the field and only opens
    // the path picker on click.
    icons::paint(
        child.painter(),
        icon_rect.shrink(6.0),
        Icon::Link,
        Theme::TEXT_TERTIARY,
        1.2,
    );
    if icon_response.clicked() {
        app.ui.path_menu_open = !app.ui.path_menu_open;
        app.ui.path_menu_pos = Some(icon_rect.left_bottom() + Vec2::new(0.0, 6.0));
        // The click that opened the menu must not be treated as an outside
        // click on the very same frame (it used to close the menu instantly,
        // so the picker never appeared).
        app.ui.path_menu_skip_outside = app.ui.path_menu_open;
    }
    icon_response.on_hover_text("Выбрать файл или папку");
    child.add_space(24.0);

    let request_focus = app.ui.last_link_focus_request != app.ui.link_focus_request;
    if request_focus {
        app.ui.last_link_focus_request = app.ui.link_focus_request;
    }
    let response = child.add(
        TextEdit::singleline(&mut app.link_input)
            .id(Id::new("link-input"))
            .frame(false)
            .font(Theme::font(13.0))
            .text_color(Theme::TEXT)
            .hint_text(
                RichText::new("Ссылка, путь к файлу или папке…")
                    .size(13.0)
                    .color(Theme::TEXT_SECONDARY),
            )
            .desired_width(f32::INFINITY)
            .margin(Vec2::ZERO),
    );
    app.ui.link_has_focus = response.has_focus();
    if request_focus {
        response.request_focus();
    }
    let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if enter {
        app.submit_link_field();
    }

    let add_rect = Rect::from_min_size(
        Pos2::new(field_rect.right() + 10.0, rect.top()),
        Vec2::splat(add_size),
    );
    let can_submit = !app.link_input.trim().is_empty() && !app.is_adding;
    let add_response = ui.interact(add_rect, Id::new("link-add"), Sense::click());
    let add_fill = if can_submit {
        Color32::from_rgb(0x2F, 0x29, 0x43)
    } else if add_response.hovered() {
        Color32::from_rgb(0x1F, 0x1F, 0x1F)
    } else {
        Theme::FIELD
    };
    ui.painter()
        .circle_filled(add_rect.center(), add_size * 0.5, add_fill);
    if app.is_adding {
        let time = ui.ctx().input(|i| i.time);
        widgets::spinner_at(ui.painter(), add_rect.center(), 8.0, Color32::WHITE, time);
    } else {
        icons::paint(
            ui.painter(),
            add_rect.shrink(12.0),
            Icon::Plus,
            if can_submit {
                Color32::WHITE
            } else {
                Theme::TEXT_TERTIARY
            },
            2.0,
        );
    }
    if can_submit && add_response.clicked() {
        app.submit_link_field();
    }
    add_response.on_hover_text("Добавить (Enter)");

    path_menu(app, ui);
}

fn path_menu(app: &mut App, ui: &mut Ui) {
    if !app.ui.path_menu_open {
        return;
    }
    let Some(pos) = app.ui.path_menu_pos else {
        app.ui.path_menu_open = false;
        return;
    };
    let mut action: Option<u8> = None;
    let response = egui::Area::new(Id::new("path-menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ui.ctx(), |ui| {
            egui::Frame::none()
                .fill(Color32::from_rgb(32, 32, 36))
                .rounding(12.0)
                .inner_margin(egui::Margin::same(6.0))
                .show(ui, |ui| {
                    ui.set_width(170.0);
                    if ui
                        .add_sized(
                            Vec2::new(170.0, 30.0),
                            egui::Button::new(
                                RichText::new("Файлы…").size(12.5).color(Theme::TEXT),
                            )
                            .fill(Color32::TRANSPARENT),
                        )
                        .clicked()
                    {
                        action = Some(0);
                    }
                    if ui
                        .add_sized(
                            Vec2::new(170.0, 30.0),
                            egui::Button::new(
                                RichText::new("Папка…").size(12.5).color(Theme::TEXT),
                            )
                            .fill(Color32::TRANSPARENT),
                        )
                        .clicked()
                    {
                        action = Some(1);
                    }
                });
        });
    if let Some(action) = action {
        app.ui.path_menu_open = false;
        app.ui.path_menu_skip_outside = false;
        match action {
            0 => choose_files(app),
            _ => choose_folder(app),
        }
    } else if ui.input(|i| i.pointer.any_click()) {
        // Skip exactly the frame in which the icon click opened the menu —
        // otherwise the same click is seen as "outside" and the menu closes
        // before it is ever visible.
        if app.ui.path_menu_skip_outside {
            app.ui.path_menu_skip_outside = false;
        } else if let Some(pointer) = ui.ctx().pointer_latest_pos() {
            if !response.response.rect.contains(pointer) {
                app.ui.path_menu_open = false;
            }
        }
    }
}

fn search_field(app: &mut App, ui: &mut Ui, rect: Rect) {
    let focused = app.ui.search_has_focus;
    let fill = if focused {
        Color32::from_rgb(0x1F, 0x1F, 0x1F)
    } else {
        Theme::FIELD
    };
    ui.painter().rect_filled(rect, 20.0, fill);
    let inner = Rect::from_min_max(
        rect.min + Vec2::new(14.0, 0.0),
        rect.max - Vec2::new(12.0, 0.0),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 8.0;
    let search_icon = Rect::from_center_size(
        Pos2::new(inner.left() + 6.0, inner.center().y),
        Vec2::splat(13.0),
    );
    icons::paint(
        child.painter(),
        search_icon,
        Icon::Search,
        Theme::TEXT_TERTIARY,
        1.2,
    );
    child.add_space(13.0);

    let placeholder = if let Some(playlist) = app.selected_playlist_ref() {
        let name = playlist.name.trim();
        if name.is_empty() {
            "Поиск в плейлисте".to_string()
        } else {
            format!("Поиск: {name}")
        }
    } else {
        "Поиск по всем трекам".to_string()
    };
    let clear_width = if app.search_text.is_empty() {
        0.0
    } else {
        18.0
    };
    let response = child.add(
        TextEdit::singleline(&mut app.search_text)
            .id(Id::new("search-input"))
            .frame(false)
            .font(Theme::font(13.0))
            .text_color(Theme::TEXT)
            .hint_text(
                RichText::new(placeholder)
                    .size(13.0)
                    .color(Theme::TEXT_TERTIARY),
            )
            .desired_width((child.available_width() - clear_width).max(20.0))
            .margin(Vec2::ZERO),
    );
    app.ui.search_has_focus = response.has_focus();
    if response.changed() {
        app.on_search_changed();
    }
    if !app.search_text.is_empty() {
        let clear_rect = Rect::from_center_size(
            Pos2::new(inner.right() - 7.0, inner.center().y),
            Vec2::splat(16.0),
        );
        let clear = child.interact(clear_rect, Id::new("search-clear"), Sense::click());
        icons::paint(
            child.painter(),
            clear_rect,
            Icon::CloseCircle,
            Theme::TEXT_TERTIARY,
            1.2,
        );
        if clear.clicked() {
            app.search_text.clear();
            app.on_search_changed();
        }
    }
}

fn choose_files(app: &mut App) {
    // В11: async dialog so the panel never blocks the UI thread.
    let net = app.net.clone();
    let net_task = net.clone();
    net.spawn(async move {
        let net = net_task;
        let Some(paths) = rfd::AsyncFileDialog::new()
            .set_title("Выберите файл или папку")
            .pick_files()
            .await
        else {
            return;
        };
        let selected: Vec<String> = paths
            .into_iter()
            .map(|p| p.path().to_string_lossy().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        net.ui(move |app| apply_chosen_paths(app, selected));
    });
}

fn choose_folder(app: &mut App) {
    let net = app.net.clone();
    let net_task = net.clone();
    net.spawn(async move {
        let net = net_task;
        let Some(path) = rfd::AsyncFileDialog::new()
            .set_title("Выберите папку")
            .pick_folder()
            .await
        else {
            return;
        };
        let selected = vec![path.path().to_string_lossy().to_string()];
        net.ui(move |app| apply_chosen_paths(app, selected));
    });
}

fn apply_chosen_paths(app: &mut App, selected: Vec<String>) {
    // В14: append to (not overwrite) whatever the user already typed.
    let added = app.append_link_lines(selected);
    if added > 1 {
        app.show_toast(
            format!("В поле ссылки добавлено строк: {added}. Нажмите + или Enter"),
            false,
        );
    }
}
