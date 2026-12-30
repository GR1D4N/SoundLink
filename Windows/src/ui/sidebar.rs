//! Sidebar: library, playlists, rooms and live streams.

use egui::{Align, Color32, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui, UiBuilder, Vec2};

use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets;
use crate::app::{App, DragPayload, Sheet};
use crate::model::{Playlist, SavedRoom, SavedStream};
use crate::rooms::Connection;

pub fn draw(app: &mut App, ui: &mut Ui, rect: Rect) {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
    child.set_clip_rect(rect);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(&mut child, |ui| {
            let margin = Rect::from_min_max(
                Pos2::new(rect.left() + 10.0, rect.top() + 16.0),
                Pos2::new(rect.right() - 10.0, rect.bottom() - 20.0),
            );
            let mut content = ui.new_child(UiBuilder::new().max_rect(margin));
            content.set_width(margin.width());
            content.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
            draw_content(app, &mut content);
        });
}

fn draw_content(app: &mut App, ui: &mut Ui) {
    app.ui.playlist_row_rects.clear();

    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new("БИБЛИОТЕКА")
                .font(Theme::font(10.5))
                .color(Theme::TEXT_TERTIARY),
        );
    });
    ui.add_space(6.0);

    let all_selected = app.selected_playlist.is_none()
        && app.selected_room.is_none()
        && app.selected_stream.is_none();
    let response = sidebar_item(
        ui,
        Icon::MusicList,
        "ALL TRACK’S",
        Some(app.library.tracks.len()),
        all_selected,
        all_selected,
    );
    if response.clicked() {
        widgets::clear_text_focus(ui.ctx());
        all_tracks(app);
    }
    response.clone().context_menu(|ui| {
        if menu_item(ui, "Поделиться", Icon::Copy) {
            app.export_library_to_file();
            ui.close_menu();
        }
    });

    playlists_section(app, ui);
    rooms_section(app, ui);
    streams_section(app, ui);
}

fn all_tracks(app: &mut App) {
    app.leave_stream_active();
    app.open_room(None);
    app.clear_playlist_selection();
    app.selected_playlist = None;
    app.selected_stream = None;
    app.clear_selection();
    app.ui.scroll_content_top = true;
}

fn playlists_section(app: &mut App, ui: &mut Ui) {
    ui.add_space(18.0);
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.label(
            RichText::new("PLAYLIST’S")
                .font(Theme::font(10.5))
                .color(Theme::TEXT_TERTIARY),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::small_plus(ui, "Новый плейлист").clicked() {
                app.ui.playlist_create = crate::app::PlaylistCreateState {
                    name: String::new(),
                    focus: true,
                };
                app.ui.sheet = Sheet::PlaylistCreate;
            }
        });
    });
    ui.add_space(4.0);

    if !app.selected_playlists.is_empty() {
        playlist_selection_bar(app, ui);
        ui.add_space(8.0);
    }

    let playlists = app.library.playlists.clone();
    if !playlists.is_empty() {
        ui.add_space(2.0);
    }
    for playlist in playlists {
        playlist_row(app, ui, &playlist);
    }
}

fn playlist_selection_bar(app: &mut App, ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover());
    ui.painter().rect_filled(
        rect,
        13.0,
        Color32::from_rgba_unmultiplied(0x7C, 0x5C, 0xFF, 72),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(8.0, 0.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 4.0;
    let icon_rect = Rect::from_center_size(
        Pos2::new(child.cursor().left_center().x + 6.0, rect.center().y),
        Vec2::splat(12.0),
    );
    icons::paint(
        child.painter(),
        icon_rect,
        Icon::CheckCircle,
        Theme::ACCENT,
        1.2,
    );
    child.add_space(16.0);
    child.label(
        RichText::new(format!("Выбрано: {}", app.selected_playlists.len()))
            .font(Theme::font(11.5))
            .color(Theme::TEXT),
    );
    child.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let clear = ui.allocate_exact_size(Vec2::new(22.0, 26.0), Sense::click());
        icons::paint(
            ui.painter(),
            Rect::from_center_size(clear.0.center(), Vec2::splat(11.0)),
            Icon::Close,
            Theme::TEXT_SECONDARY,
            1.2,
        );
        if clear.1.clicked() {
            app.clear_playlist_selection();
        }
        clear.1.on_hover_text("Снять выделение (Esc)");

        if widgets::capsule_button(ui, "Экспорт", Some(Icon::Copy), 26.0, 11.0, None, true)
            .clicked()
        {
            app.export_selected_playlists_to_file();
        }
    });
}

fn playlist_row(app: &mut App, ui: &mut Ui, playlist: &Playlist) {
    let selected = app.selected_playlist == Some(playlist.id);
    let bulk = app.selected_playlists.contains(&playlist.id);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 36.0),
        Sense::click_and_drag(),
    );
    app.ui.playlist_row_rects.push((playlist.id, rect));
    let bg = if selected {
        Theme::SIDEBAR_SELECT
    } else if bulk {
        Theme::SIDEBAR_SELECT
    } else if response.hovered() {
        Color32::from_rgb(0x32, 0x32, 0x32)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 11.0, bg);
    let icon = if bulk {
        Icon::CheckCircle
    } else {
        Icon::MusicList
    };
    icons::paint(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.left() + 18.0, rect.center().y),
            Vec2::splat(13.0),
        ),
        icon,
        if selected || bulk {
            Theme::ACCENT
        } else {
            Theme::TEXT_SECONDARY
        },
        1.2,
    );
    let count = ui.painter().layout_no_wrap(
        playlist.track_ids.len().to_string(),
        Theme::mono(11.0),
        Theme::TEXT_TERTIARY,
    );
    let name_galley = widgets::ellipsized(
        ui,
        &playlist.name,
        egui::FontId::new(
            13.0,
            if selected || bulk {
                egui::FontFamily::Name("bold".into())
            } else {
                egui::FontFamily::Proportional
            },
        ),
        if selected {
            Theme::TEXT
        } else {
            Theme::TEXT_SECONDARY
        },
        rect.right() - 10.0 - count.size().x - 8.0 - (rect.left() + 35.0),
    );
    ui.painter().galley(
        Pos2::new(
            rect.left() + 35.0,
            rect.center().y - name_galley.size().y * 0.5,
        ),
        name_galley,
        if selected {
            Theme::TEXT
        } else {
            Theme::TEXT_SECONDARY
        },
    );
    ui.painter().galley(
        Pos2::new(
            rect.right() - 10.0 - count.size().x,
            rect.center().y - count.size().y * 0.5,
        ),
        count,
        Theme::TEXT_TERTIARY,
    );

    if response.drag_started() {
        app.ui.drag = Some(DragPayload::Playlist(playlist.id));
    }
    if response.clicked() {
        widgets::clear_text_focus(ui.ctx());
        let shift = ui.input(|i| i.modifiers.shift);
        if !shift {
            app.leave_stream_active();
        }
        app.handle_playlist_click(playlist.id, shift);
    }
    let id = playlist.id;
    let name = playlist.name.clone();
    response.context_menu(|ui| {
        if menu_item(ui, "Поделиться", Icon::Copy) {
            app.export_playlist_to_file(id);
            ui.close_menu();
        }
        if menu_item(ui, "Переименовать", Icon::Pencil) {
            app.ui.rename = Some((id, name.clone()));
            app.ui.rename_focus = true;
            app.ui.sheet = Sheet::RenamePlaylist(id);
            ui.close_menu();
        }
        ui.separator();
        if menu_item(ui, "Удалить плейлист", Icon::Trash) {
            app.delete_playlist(id);
            ui.close_menu();
        }
        if menu_item(ui, "Удалить из библиотеки", Icon::CloseCircle) {
            app.delete_playlist_from_library(id);
            ui.close_menu();
        }
    });
}

fn rooms_section(app: &mut App, ui: &mut Ui) {
    ui.add_space(18.0);
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.label(
            RichText::new("ROOM’S")
                .font(Theme::font(10.5))
                .color(Theme::TEXT_TERTIARY),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::small_plus(ui, "Новая комната").clicked() {
                app.ui.room_form = Default::default();
                app.ui.sheet = Sheet::RoomCreate;
            }
        });
    });
    ui.add_space(4.0);
    if !app.rooms.saved.is_empty() {
        ui.add_space(2.0);
    }
    let rooms = app.rooms.saved.clone();
    for room in rooms {
        room_row(app, ui, &room);
    }
}

fn room_row(app: &mut App, ui: &mut Ui, room: &SavedRoom) {
    let selected = app.selected_room.as_deref() == Some(room.id.as_str());
    let live = app.rooms.active_id.as_deref() == Some(room.id.as_str())
        && app.rooms.connection == Connection::Online;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    if selected {
        ui.painter().rect_filled(rect, 11.0, Theme::SIDEBAR_SELECT);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 11.0, Color32::from_rgb(0x32, 0x32, 0x32));
    }
    let icon = if room.host_token.is_some() {
        Icon::PersonWave
    } else {
        Icon::People
    };
    icons::paint(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.left() + 18.0, rect.center().y),
            Vec2::splat(14.0),
        ),
        icon,
        if selected || live {
            Theme::ACCENT
        } else {
            Theme::TEXT_SECONDARY
        },
        1.2,
    );
    let name_galley = widgets::ellipsized(
        ui,
        &room.name,
        egui::FontId::new(
            13.0,
            if selected {
                egui::FontFamily::Name("bold".into())
            } else {
                egui::FontFamily::Proportional
            },
        ),
        if selected {
            Theme::TEXT
        } else {
            Theme::TEXT_SECONDARY
        },
        rect.right() - 26.0 - (rect.left() + 35.0),
    );
    ui.painter().galley(
        Pos2::new(
            rect.left() + 35.0,
            rect.center().y - name_galley.size().y * 0.5,
        ),
        name_galley,
        if selected {
            Theme::TEXT
        } else {
            Theme::TEXT_SECONDARY
        },
    );
    if live {
        ui.painter().circle_filled(
            Pos2::new(rect.right() - 13.0, rect.center().y),
            3.0,
            Theme::SUCCESS,
        );
    }
    if response.clicked() {
        widgets::clear_text_focus(ui.ctx());
        open_room(app, room);
    }
    let room_clone = room.clone();
    response.context_menu(|ui| {
        if menu_item(ui, "Скопировать ссылку", Icon::Link) {
            ui.ctx().copy_text(room_clone.share_url.clone());
            app.show_toast("Ссылка-приглашение скопирована", false);
            ui.close_menu();
        }
        if menu_item(ui, "Переподключиться", Icon::Refresh) {
            open_room(app, &room_clone);
            ui.close_menu();
        }
        ui.separator();
        if room_clone.host_token.is_some() {
            if menu_item(ui, "Удалить комнату", Icon::Trash) {
                app.room_forget(room_clone.clone());
                ui.close_menu();
            }
        } else if menu_item(ui, "Забыть комнату", Icon::Trash) {
            app.room_forget(room_clone.clone());
            ui.close_menu();
        }
    });
}

fn open_room(app: &mut App, room: &SavedRoom) {
    app.leave_stream_active();
    app.open_room(Some(room.id.clone()));
    if app.rooms.active_id.as_deref() != Some(room.id.as_str()) {
        app.activate_room(&room.id);
    } else if app.rooms.connection != Connection::Online {
        app.rooms.reset_retry();
        app.rooms.did_notify_unavailable = false;
        app.rooms.reconnect_deadline = None;
        app.room_connect_socket();
    }
}

fn streams_section(app: &mut App, ui: &mut Ui) {
    ui.add_space(18.0);
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.label(
            RichText::new("STREAM’S")
                .font(Theme::font(10.5))
                .color(Theme::TEXT_TERTIARY),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::small_plus(ui, "Новая трансляция").clicked() {
                present_stream_create(app);
            }
        });
    });
    ui.add_space(4.0);
    if !app.streams.saved.is_empty() {
        ui.add_space(2.0);
    }
    let streams = app.streams.saved.clone();
    for stream in streams {
        stream_row(app, ui, &stream);
    }
}

pub fn present_stream_create(app: &mut App) {
    if let Some(control) = app.streams.control_stream().cloned() {
        app.open_stream_control(control);
        return;
    }
    app.refresh_audio_sources();
    app.ui.stream_form = Default::default();
    app.ui.stream_form.source_id = app.streams.selected_source_id.clone();
    app.ui.stream_create_focus = true;
    app.ui.sheet = Sheet::StreamCreate;
}

fn stream_row(app: &mut App, ui: &mut Ui, stream: &SavedStream) {
    let selected = app.selected_stream.as_deref() == Some(stream.id.as_str())
        || app.streams.control_id.as_deref() == Some(stream.id.as_str());
    let live = (app.streams.control_id.as_deref() == Some(stream.id.as_str())
        || app.streams.active_id.as_deref() == Some(stream.id.as_str()))
        && app.streams.live;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    if selected {
        ui.painter().rect_filled(rect, 11.0, Theme::SIDEBAR_SELECT);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 11.0, Color32::from_rgb(0x32, 0x32, 0x32));
    }
    let icon = if stream.is_host() {
        Icon::Radio
    } else {
        Icon::Headphones
    };
    icons::paint(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.left() + 18.0, rect.center().y),
            Vec2::splat(14.0),
        ),
        icon,
        if selected || live {
            Theme::ACCENT
        } else {
            Theme::TEXT_SECONDARY
        },
        1.2,
    );
    let name_galley = widgets::ellipsized(
        ui,
        &stream.name,
        egui::FontId::new(
            13.0,
            if selected {
                egui::FontFamily::Name("bold".into())
            } else {
                egui::FontFamily::Proportional
            },
        ),
        if selected {
            Theme::TEXT
        } else {
            Theme::TEXT_SECONDARY
        },
        rect.right() - 26.0 - (rect.left() + 35.0),
    );
    ui.painter().galley(
        Pos2::new(
            rect.left() + 35.0,
            rect.center().y - name_galley.size().y * 0.5,
        ),
        name_galley,
        if selected {
            Theme::TEXT
        } else {
            Theme::TEXT_SECONDARY
        },
    );
    if live {
        ui.painter().circle_filled(
            Pos2::new(rect.right() - 13.0, rect.center().y),
            3.0,
            Theme::SUCCESS,
        );
    }
    if response.clicked() {
        widgets::clear_text_focus(ui.ctx());
        if stream.is_host() {
            app.open_stream_control(stream.clone());
        } else {
            app.open_stream_sidebar(stream.clone());
        }
    }
    let stream_clone = stream.clone();
    response.context_menu(|ui| {
        if menu_item(ui, "Скопировать ссылку", Icon::Link) {
            ui.ctx().copy_text(stream_clone.share_url.clone());
            app.show_toast("Ссылка на трансляцию скопирована", false);
            ui.close_menu();
        }
        if stream_clone.is_host() && menu_item(ui, "Окно управления", Icon::Radio) {
            app.open_stream_control(stream_clone.clone());
            ui.close_menu();
        }
        ui.separator();
        if stream_clone.is_host() {
            if menu_item(ui, "Закончить трансляцию", Icon::Stop) {
                app.stop_broadcast(Some(stream_clone.id.clone()));
                ui.close_menu();
            }
        } else if menu_item(ui, "Выход", Icon::Close) {
            app.forget_stream(stream_clone.clone());
            ui.close_menu();
        }
    });
}

fn sidebar_item(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    count: Option<usize>,
    selected: bool,
    accent_icon: bool,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    if selected {
        ui.painter().rect_filled(rect, 11.0, Theme::SIDEBAR_SELECT);
        ui.painter()
            .rect_stroke(rect, 11.0, Stroke::new(1.0_f32, Theme::SELECT_BORDER));
    } else if response.hovered() {
        // Same hover plate as playlist / room / stream rows.
        ui.painter()
            .rect_filled(rect, 11.0, Color32::from_rgb(0x32, 0x32, 0x32));
    }
    icons::paint(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.left() + 18.0, rect.center().y),
            Vec2::splat(14.0),
        ),
        icon,
        if accent_icon {
            Theme::ACCENT
        } else {
            Theme::TEXT_SECONDARY
        },
        1.2,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 35.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::new(
            13.0,
            if selected {
                egui::FontFamily::Name("bold".into())
            } else {
                egui::FontFamily::Proportional
            },
        ),
        if selected {
            Theme::TEXT
        } else {
            Theme::TEXT_SECONDARY
        },
    );
    if let Some(count) = count {
        let galley =
            ui.painter()
                .layout_no_wrap(count.to_string(), Theme::mono(11.0), Theme::TEXT_TERTIARY);
        ui.painter().galley(
            Pos2::new(
                rect.right() - 10.0 - galley.size().x,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            Theme::TEXT_TERTIARY,
        );
    }
    response
}

fn menu_item(ui: &mut Ui, label: &str, icon: Icon) -> bool {
    // Full-row clickable item sized to its content. Allocating
    // `ui.available_width()` used to stretch every context menu to the
    // popup's sizing width (egui defaults it to `spacing.menu_width`), which
    // made the menus far too wide. The measured galley doubles as the drawn
    // text, so the width and the label can never drift apart.
    let galley = ui.fonts(|f| f.layout_no_wrap(label.to_owned(), Theme::font(12.5), Theme::TEXT));
    let width = (38.0 + galley.size().x)
        .clamp(180.0, 260.0)
        .min(ui.available_width());
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, 5.0, Theme::HOVER);
    }
    icons::paint(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.left() + 9.0, rect.center().y),
            Vec2::splat(14.0),
        ),
        icon,
        Theme::TEXT_SECONDARY,
        1.1,
    );
    ui.painter().galley(
        Pos2::new(rect.left() + 26.0, rect.center().y - galley.size().y * 0.5),
        galley,
        Theme::TEXT,
    );
    response.clicked()
}
