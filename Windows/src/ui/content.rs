//! Content area: library list, room queue and live-stream chat.

use std::time::Instant;

use egui::{
    Align, Align2, Color32, Frame, Id, Layout, Margin, Pos2, Rect, RichText, ScrollArea, Sense,
    Stroke, TextEdit, Ui, UiBuilder, Vec2,
};

use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets::{self, white_alpha};
use crate::app::{App, Sheet};
use crate::model::{StreamChatMessage, Track};
use crate::rooms::Connection;
use crate::util::TimeFormat;

pub fn draw(app: &mut App, ui: &mut Ui, rect: Rect) {
    if app.selected_room.is_some() {
        room_view(app, ui, rect);
    } else if app.selected_stream.is_some() {
        stream_view(app, ui, rect);
    } else {
        library_view(app, ui, rect);
    }
}

// ---------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------

fn library_view(app: &mut App, ui: &mut Ui, rect: Rect) {
    let tracks = app.visible_tracks();
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(rect);

    library_header(app, &mut child, &tracks);

    if tracks.is_empty() {
        empty_state(app, &mut child, rect);
        return;
    }

    let list_rect = Rect::from_min_max(
        Pos2::new(rect.left() + 14.0, child.cursor().top() + 4.0),
        Pos2::new(rect.right() - 14.0, rect.bottom()),
    );
    let row_height = 58.0;
    let scroll_to_top = app.ui.scroll_content_top;
    ui.allocate_new_ui(UiBuilder::new().max_rect(list_rect), |list_ui| {
        list_ui.set_clip_rect(list_rect);
        let mut area = ScrollArea::vertical()
            .id_salt("library-scroll")
            .auto_shrink([false, false]);
        if scroll_to_top {
            area = area.vertical_scroll_offset(0.0);
        }
        area.show_rows(list_ui, row_height, tracks.len() + 3, |ui, range| {
            ui.spacing_mut().item_spacing.y = 2.0;
            if scroll_to_top && range.start <= 0 {
                ui.scroll_to_cursor(Some(Align::TOP));
            }
            for index in range {
                if let Some(track) = tracks.get(index) {
                    track_row(app, ui, track, index, &tracks, false);
                }
            }
        });
    });
    if scroll_to_top {
        app.ui.scroll_content_top = false;
    }
}

fn library_header(app: &mut App, ui: &mut Ui, tracks: &[Track]) {
    let title = app.current_title();
    let meta = app.current_meta_text(tracks);
    Frame::none()
        .inner_margin(Margin {
            left: 24.0,
            right: 24.0,
            top: 24.0,
            bottom: 16.0,
        })
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(title)
                                .font(Theme::bold(28.0))
                                .color(Theme::TEXT),
                        )
                        .truncate(),
                    );
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(meta)
                            .font(Theme::font(12.5))
                            .color(Theme::TEXT_SECONDARY),
                    );
                });
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 42.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if app.selected_tracks.len() > 0 {
                            selection_bar(app, ui);
                        } else if !tracks.is_empty() {
                            let response = widgets::icon_circle(
                                ui,
                                Icon::Shuffle,
                                42.0,
                                Theme::ACCENT,
                                Some(Theme::FIELD),
                                true,
                                Some("Перемешать и включить"),
                            );
                            if response.clicked() {
                                let queue = tracks.to_vec();
                                app.shuffle_and_play(queue);
                            }
                        }
                    },
                );
            });
        });
}

fn selection_bar(app: &mut App, ui: &mut Ui) {
    let in_playlist = app.selected_playlist.is_some();
    let count = app.selected_tracks.len();
    let clear = widgets::plain_icon(
        ui,
        Icon::Close,
        30.0,
        Theme::TEXT_SECONDARY,
        Some("Снять выделение"),
    );
    if clear.clicked() {
        app.clear_selection();
    }
    let delete_label = if in_playlist {
        "Убрать"
    } else {
        "Удалить"
    };
    if widgets::capsule_button(ui, delete_label, Some(Icon::Trash), 36.0, 12.5, None, true)
        .clicked()
    {
        app.delete_selected_tracks();
    }
    if widgets::capsule_button(ui, "Поделиться", Some(Icon::Copy), 36.0, 12.5, None, true).clicked()
    {
        let ids = app.ordered_selected_track_ids();
        app.export_tracks_to_file(&ids);
    }
    if widgets::capsule_button(ui, "В плейлист", Some(Icon::Plus), 36.0, 12.5, None, true).clicked()
    {
        let ids = app.ordered_selected_track_ids();
        app.ui.picker_came_from_selection = true;
        app.present_playlist_picker(ids, String::new());
    }
    let (rect, _) = ui.allocate_exact_size(Vec2::new(118.0, 36.0), Sense::hover());
    ui.painter().rect_filled(
        rect,
        18.0,
        Color32::from_rgba_unmultiplied(0x7C, 0x5C, 0xFF, 140),
    );
    icons::paint(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.left() + 17.0, rect.center().y),
            Vec2::splat(13.0),
        ),
        Icon::CheckCircle,
        Theme::ACCENT,
        1.2,
    );
    let galley =
        ui.painter()
            .layout_no_wrap(format!("Выбрано: {count}"), Theme::font(12.5), Theme::TEXT);
    ui.painter().galley(
        Pos2::new(rect.left() + 27.0, rect.center().y - galley.size().y * 0.5),
        galley,
        Theme::TEXT,
    );
}

fn empty_state(app: &mut App, ui: &mut Ui, rect: Rect) {
    let searching = !app.applied_search.is_empty();
    let in_playlist = app.selected_playlist.is_some();
    let (title, subtitle, icon) = if searching {
        (
            "Ничего не найдено".to_string(),
            if let Some(playlist) = app.selected_playlist_ref() {
                format!(
                    "В плейлисте «{}» нет треков по этому запросу.\nПоиск идёт только по выбранному плейлисту.",
                    playlist.name
                )
            } else {
                "Попробуйте изменить запрос".to_string()
            },
            Icon::Search,
        )
    } else if in_playlist {
        (
            "Плейлист пока пуст".to_string(),
            "Перетащите треки сюда или в любую часть окна, либо добавьте через контекстное меню"
                .to_string(),
            Icon::MusicList,
        )
    } else {
        (
            "Библиотека пуста".to_string(),
            "Вставьте ссылку на трек или плейлист в строку сверху\nи нажмите +".to_string(),
            Icon::Link,
        )
    };

    let top = rect.top() + (rect.height() * 0.28).max(80.0);
    let cx = rect.center().x;
    ui.painter().circle_filled(
        Pos2::new(cx, top + 38.0),
        38.0,
        Color32::from_rgba_unmultiplied(255, 255, 255, 26),
    );
    icons::paint(
        ui.painter(),
        Rect::from_center_size(Pos2::new(cx, top + 38.0), Vec2::splat(28.0)),
        icon,
        Theme::TEXT_TERTIARY,
        1.4,
    );
    let title_galley = ui
        .painter()
        .layout_no_wrap(title, Theme::bold(17.0), Theme::TEXT);
    ui.painter().galley(
        Pos2::new(cx - title_galley.size().x * 0.5, top + 94.0),
        title_galley,
        Theme::TEXT,
    );
    let mut y = top + 124.0;
    for line in subtitle.lines() {
        let galley =
            ui.painter()
                .layout_no_wrap(line.to_string(), Theme::font(13.0), Theme::TEXT_SECONDARY);
        ui.painter().galley(
            Pos2::new(cx - galley.size().x * 0.5, y),
            galley,
            Theme::TEXT_SECONDARY,
        );
        y += 19.0;
    }
}

fn track_row(
    app: &mut App,
    ui: &mut Ui,
    track: &Track,
    index: usize,
    tracks: &[Track],
    room: bool,
) {
    let width = ui.available_width();
    let (rect, row_response) =
        ui.allocate_exact_size(Vec2::new(width, 56.0), Sense::click_and_drag());
    let is_selected = if room {
        app.rooms.selected.contains(&track.id)
    } else {
        app.selected_tracks.contains(&track.id)
    };
    let is_current = app.playback.current.as_ref().map(|t| t.id) == Some(track.id)
        || (room
            && app
                .rooms
                .snapshot
                .as_ref()
                .and_then(|s| s.playback.track_id.as_deref())
                .and_then(|id| uuid::Uuid::parse_str(id).ok())
                == Some(track.id));
    let is_playing = is_current && app.playback.playing;
    let hovered = row_response.hovered();
    let radius = if room { 12.0 } else { 14.0 };
    // Highlight plate is a few pixels narrower than the row so it never
    // reaches the sidebar edge on the left or the window border on the right.
    let hi_rect = rect.shrink2(Vec2::new(6.0, 0.0));
    let bg = if is_selected {
        Theme::SELECT_FILL
    } else if hovered {
        Theme::FIELD
    } else if is_current {
        Color32::from_rgba_unmultiplied(0xA5, 0x8B, 0xFF, 23)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(hi_rect, radius, bg);
    if is_selected {
        ui.painter()
            .rect_stroke(hi_rect, radius, Stroke::new(1.0_f32, Theme::SELECT_BORDER));
    }

    // Number / selection slot.
    let number_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 12.0, rect.center().y - 17.0),
        Vec2::new(28.0, 34.0),
    );
    let number_response = ui.interact(number_rect, Id::new(("row-num", track.id)), Sense::click());
    let _accent = is_current || is_selected;
    if is_selected {
        icons::paint(
            ui.painter(),
            Rect::from_center_size(number_rect.center(), Vec2::splat(13.0)),
            Icon::Check,
            Theme::ACCENT,
            1.6,
        );
    } else if is_current {
        icons::paint(
            ui.painter(),
            Rect::from_center_size(number_rect.center(), Vec2::splat(13.0)),
            if is_playing {
                Icon::Speaker
            } else {
                Icon::SpeakerLow
            },
            Theme::ACCENT,
            1.1,
        );
    } else {
        let galley = ui.painter().layout_no_wrap(
            (index + 1).to_string(),
            Theme::mono(12.0),
            Theme::TEXT_TERTIARY,
        );
        ui.painter().galley(
            number_rect.center() - galley.size() * 0.5,
            galley,
            Theme::TEXT_TERTIARY,
        );
    }

    // Artwork + text.
    let art_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 52.0, rect.center().y - 19.0),
        Vec2::splat(38.0),
    );
    widgets::artwork_into(ui, app, track, art_rect, 7.0);

    // Right side: duration, source badge — removing tracks is only available
    // from the context menu (ПКМ). Inset matches the track number's left
    // indent inside the row highlight.
    let duration_galley = ui.painter().layout_no_wrap(
        track.duration_clock(),
        Theme::mono(12.0),
        Theme::TEXT_TERTIARY,
    );
    let duration_right = hi_rect.right() - 12.0;
    let duration_left = duration_right - 44.0;
    ui.painter().galley(
        Pos2::new(
            duration_right - duration_galley.size().x,
            rect.center().y - duration_galley.size().y * 0.5,
        ),
        duration_galley,
        Theme::TEXT_TERTIARY,
    );
    let mut text_right = duration_left - 12.0;
    if let Some(label) = track.source_label() {
        let galley = ui
            .painter()
            .layout_no_wrap(label, Theme::bold(10.0), Theme::TEXT);
        let badge_width = galley.size().x + 16.0;
        let badge_rect = Rect::from_min_size(
            Pos2::new(text_right - badge_width, rect.center().y - 11.0),
            Vec2::new(badge_width, 22.0),
        );
        ui.painter().rect_filled(badge_rect, 11.0, Theme::FIELD);
        ui.painter().galley(
            badge_rect.center() - galley.size() * 0.5,
            galley,
            Theme::TEXT,
        );
        text_right = badge_rect.left() - 12.0;
    }

    let title_font = if room && is_current {
        Theme::bold(13.5)
    } else {
        Theme::font(13.5)
    };
    let title_color = if is_current {
        Theme::ACCENT
    } else {
        Theme::TEXT
    };
    let title_galley = widgets::ellipsized(
        ui,
        &track.display_title(),
        title_font,
        title_color,
        (text_right - (rect.left() + 102.0)).max(20.0),
    );
    ui.painter().galley(
        Pos2::new(rect.left() + 102.0, rect.center().y - 19.0),
        title_galley,
        title_color,
    );
    let artist_galley = widgets::ellipsized(
        ui,
        &track.display_artist(),
        Theme::font(12.0),
        Theme::TEXT_SECONDARY,
        (text_right - (rect.left() + 102.0)).max(20.0),
    );
    ui.painter().galley(
        Pos2::new(rect.left() + 102.0, rect.center().y + 3.0),
        artist_galley,
        Theme::TEXT_SECONDARY,
    );

    // Selection click on the number.
    if number_response.clicked() {
        widgets::clear_text_focus(ui.ctx());
        let shift = ui.input(|i| i.modifiers.shift);
        if room {
            app.rooms.toggle_selection(track.id, shift);
        } else {
            app.toggle_track_selection(track.id, shift);
        }
        return;
    }

    // Clicking the row body plays the track.
    if row_response.clicked() {
        if let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) {
            if number_rect.contains(pointer) {
                return;
            }
        }
        widgets::clear_text_focus(ui.ctx());
        if room {
            if app.rooms.can_control() {
                app.room_play_track(track.id);
            }
        } else {
            app.play_track(track.clone(), tracks.to_vec());
        }
    }
    if row_response.drag_started() && !room {
        let ids = bulk_ids(app, tracks, track.id, false);
        app.ui.drag = Some(crate::app::DragPayload::Tracks(ids));
    }

    let bulk = bulk_ids(app, tracks, track.id, room);
    row_response.context_menu(|ui| {
        if !room || app.rooms.can_control() {
            if menu_item(ui, "Слушать", Icon::Play) {
                if room {
                    app.room_play_track(track.id);
                } else {
                    app.play_track(track.clone(), tracks.to_vec());
                }
                ui.close_menu();
            }
        }
        if !room && menu_item(ui, "Редактировать трек…", Icon::Pencil) {
            app.present_track_editor(track.id);
            ui.close_menu();
        }
        if room {
            let add_label = if bulk.len() > 1 {
                format!("Добавить треки ({})…", bulk.len())
            } else {
                "Добавить трек…".to_string()
            };
            if menu_item(ui, &add_label, Icon::Plus) {
                let selected = app.rooms.tracks_with_ids(&bulk);
                app.rooms.clear_selection();
                app.add_room_tracks_to_library(selected);
                ui.close_menu();
            }
        } else {
            ui.menu_button(
                if bulk.len() > 1 {
                    format!("Добавить выбранные ({}) в плейлист", bulk.len())
                } else {
                    "Добавить в плейлист".to_string()
                },
                |ui| {
                    let playlists = app.ordered_playlists();
                    if playlists.is_empty() {
                        ui.label("Нет плейлистов");
                    } else {
                        for playlist in playlists {
                            if ui.button(&playlist.name).clicked() {
                                app.add_tracks_to_playlist(&bulk, playlist.id);
                                ui.close_menu();
                            }
                        }
                    }
                },
            );
            if let Some(playlist_id) = app.selected_playlist {
                let position = app
                    .library
                    .playlists
                    .iter()
                    .find(|p| p.id == playlist_id)
                    .and_then(|p| p.track_ids.iter().position(|id| *id == track.id));
                let playlist_len = app
                    .library
                    .playlists
                    .iter()
                    .find(|p| p.id == playlist_id)
                    .map(|p| p.track_ids.len())
                    .unwrap_or(0);
                if let Some(position) = position {
                    ui.separator();
                    if bulk.len() == 1 {
                        if ui
                            .add_enabled(position > 0, egui::Button::new("Переместить вверх"))
                            .clicked()
                        {
                            app.move_track_in_playlist(playlist_id, position, -1);
                            ui.close_menu();
                        }
                        if ui
                            .add_enabled(
                                position + 1 < playlist_len,
                                egui::Button::new("Переместить вниз"),
                            )
                            .clicked()
                        {
                            app.move_track_in_playlist(playlist_id, position, 1);
                            ui.close_menu();
                        }
                    }
                    if menu_item(
                        ui,
                        if bulk.len() > 1 {
                            "Убрать выбранные из плейлиста"
                        } else {
                            "Убрать из плейлиста"
                        },
                        Icon::Minus,
                    ) {
                        let ids: std::collections::HashSet<uuid::Uuid> =
                            bulk.iter().copied().collect();
                        app.remove_tracks_from_playlist(&ids, playlist_id);
                        app.clear_selection();
                        ui.close_menu();
                    }
                }
            }
        }
        ui.separator();
        if menu_item(ui, "Скопировать ссылку", Icon::Link) {
            ui.ctx().copy_text(track.source_url.clone());
            app.show_toast("Ссылка скопирована", false);
            ui.close_menu();
        }
        if room {
            ui.separator();
            if app.rooms.can_control() && menu_item(ui, "Убрать из комнаты", Icon::Trash)
            {
                app.room_remove_track(track.id);
                ui.close_menu();
            }
        } else if menu_item(
            ui,
            if bulk.len() > 1 {
                "Удалить выбранные из библиотеки"
            } else {
                "Удалить из библиотеки"
            },
            Icon::Trash,
        ) {
            delete_bulk(app, &bulk);
            ui.close_menu();
        }
    });
}

/// Track ids the bulk context actions should apply to — computed from the
/// `tracks` slice already rendered by the list. The app-layer helpers clone
/// the whole visible library (`visible_tracks` / `queue_tracks`) on every
/// row, which this avoids.
fn bulk_ids(app: &App, tracks: &[Track], track_id: uuid::Uuid, room: bool) -> Vec<uuid::Uuid> {
    let selected = if room {
        &app.rooms.selected
    } else {
        &app.selected_tracks
    };
    if !selected.contains(&track_id) || selected.len() <= 1 {
        return vec![track_id];
    }
    let ordered: Vec<uuid::Uuid> = tracks
        .iter()
        .filter(|track| selected.contains(&track.id))
        .map(|track| track.id)
        .collect();
    if ordered.len() > 1 {
        ordered
    } else {
        vec![track_id]
    }
}

fn delete_bulk(app: &mut App, ids: &[uuid::Uuid]) {
    if let Some(current) = app.playback.current.as_ref() {
        if ids.contains(&current.id) {
            app.stop_playback();
        }
    }
    let set: std::collections::HashSet<uuid::Uuid> = ids.iter().copied().collect();
    app.remove_tracks_from_library(&set);
}

// ---------------------------------------------------------------------------
// Room
// ---------------------------------------------------------------------------

fn room_view(app: &mut App, ui: &mut Ui, rect: Rect) {
    let tracks = app.rooms.queue_tracks();
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(rect);

    room_header(app, &mut child, &tracks);
    if app.rooms.can_control() {
        room_add_field(app, &mut child);
    }

    if tracks.is_empty() {
        room_empty_state(app, &mut child, rect);
        return;
    }

    let list_rect = Rect::from_min_max(
        Pos2::new(rect.left() + 14.0, child.cursor().top() + 2.0),
        Pos2::new(rect.right() - 14.0, rect.bottom()),
    );
    ui.allocate_new_ui(UiBuilder::new().max_rect(list_rect), |list_ui| {
        list_ui.set_clip_rect(list_rect);
        ScrollArea::vertical()
            .id_salt("room-scroll")
            .auto_shrink([false, false])
            .show_rows(list_ui, 58.0, tracks.len() + 3, |ui, range| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for index in range {
                    if let Some(track) = tracks.get(index) {
                        track_row(app, ui, track, index, &tracks, true);
                    }
                }
            });
    });
}

fn room_header(app: &mut App, ui: &mut Ui, tracks: &[Track]) {
    let name = app
        .rooms
        .snapshot
        .as_ref()
        .map(|s| s.name.clone())
        .or_else(|| app.rooms.active_room().map(|r| r.name.clone()))
        .unwrap_or_else(|| "Комната".into());
    let meta = {
        let duration: f64 = tracks.iter().filter_map(|t| t.duration).sum();
        let mut parts = vec![TimeFormat::tracks_meta(tracks.len(), duration)];
        if app.rooms.listeners > 0 {
            parts.push(format!("слушают: {}", app.rooms.listeners));
        }
        parts.join(" · ")
    };
    let connected = app.rooms.connection == Connection::Online;
    let status_text = if connected {
        "live"
    } else if app.rooms.connection == Connection::Connecting {
        "подключение…"
    } else {
        "офлайн"
    };
    let status_color = if connected {
        Theme::SUCCESS
    } else {
        Theme::TEXT_TERTIARY
    };
    let selection_count = app.rooms.selected.len();

    Frame::none()
        .inner_margin(Margin {
            left: 24.0,
            right: 24.0,
            top: 24.0,
            bottom: 16.0,
        })
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(name)
                                    .font(Theme::bold(28.0))
                                    .color(Theme::TEXT),
                            )
                            .truncate(),
                        );
                        widgets::status_badge(ui, status_text, status_color);
                    });
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(meta)
                            .font(Theme::font(12.5))
                            .color(Theme::TEXT_SECONDARY),
                    );
                });
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 42.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if selection_count > 0 {
                            let clear = widgets::plain_icon(
                                ui,
                                Icon::Close,
                                30.0,
                                Theme::TEXT_SECONDARY,
                                Some("Снять выделение"),
                            );
                            if clear.clicked() {
                                app.rooms.clear_selection();
                            }
                            if widgets::capsule_button(
                                ui,
                                "В библиотеку",
                                Some(Icon::Plus),
                                36.0,
                                12.5,
                                None,
                                true,
                            )
                            .clicked()
                            {
                                let selected = app.rooms.selected_tracks_in_queue();
                                app.rooms.clear_selection();
                                app.add_room_tracks_to_library(selected);
                            }
                            if app.rooms.can_control()
                                && widgets::capsule_button(
                                    ui,
                                    "Удалить",
                                    Some(Icon::Trash),
                                    36.0,
                                    12.5,
                                    None,
                                    true,
                                )
                                .clicked()
                            {
                                let ids: Vec<uuid::Uuid> = app
                                    .rooms
                                    .selected_tracks_in_queue()
                                    .into_iter()
                                    .map(|t| t.id)
                                    .collect();
                                app.room_remove_tracks(ids);
                            }
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::new(118.0, 36.0), Sense::hover());
                            ui.painter().rect_filled(
                                rect,
                                18.0,
                                Color32::from_rgba_unmultiplied(0x7C, 0x5C, 0xFF, 140),
                            );
                            icons::paint(
                                ui.painter(),
                                Rect::from_center_size(
                                    Pos2::new(rect.left() + 17.0, rect.center().y),
                                    Vec2::splat(13.0),
                                ),
                                Icon::CheckCircle,
                                Theme::ACCENT,
                                1.2,
                            );
                            let galley = ui.painter().layout_no_wrap(
                                format!("Выбрано: {selection_count}"),
                                Theme::font(12.5),
                                Theme::TEXT,
                            );
                            ui.painter().galley(
                                Pos2::new(
                                    rect.left() + 27.0,
                                    rect.center().y - galley.size().y * 0.5,
                                ),
                                galley,
                                Theme::TEXT,
                            );
                        } else if !tracks.is_empty() && app.rooms.can_control() {
                            let response = widgets::icon_circle(
                                ui,
                                Icon::Shuffle,
                                42.0,
                                Theme::ACCENT,
                                Some(Theme::FIELD),
                                true,
                                Some("Перемешать и включить"),
                            );
                            if response.clicked() {
                                app.room_shuffle();
                            }
                            // Right-to-left layout: this lands directly left of the
                            // shuffle button. It opens the styled confirmation sheet.
                            if widgets::capsule_button(
                                ui,
                                "Очистить очередь",
                                Some(Icon::Trash),
                                36.0,
                                12.0,
                                None,
                                true,
                            )
                            .clicked()
                            {
                                app.ui.sheet = Sheet::ConfirmClearQueue;
                            }
                        }
                    },
                );
            });
        });
}

fn room_add_field(app: &mut App, ui: &mut Ui) {
    let mut outer = ui.new_child(
        UiBuilder::new()
            .max_rect(ui.available_rect_before_wrap())
            .layout(Layout::top_down(Align::Min)),
    );
    outer.add_space(0.0);
    let padding = 24.0;
    let width = (ui.available_width() - padding * 2.0).max(50.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 40.0), Sense::hover());
    let rect = Rect::from_min_size(Pos2::new(rect.left() + padding, rect.top()), rect.size());
    let focused = app.ui.room_add_focus;
    // Active field plate: solid #312945 (same accent family as the top-bar
    // link field) instead of the translucent accent that washed out over rows.
    let fill = if focused {
        Color32::from_rgb(0x31, 0x29, 0x45)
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
    child.spacing_mut().item_spacing.x = 10.0;
    // The leading "+" opens the playlist picker. It deliberately gets no
    // hover plate — the field itself is the visual anchor.
    let plus_center = Pos2::new(inner.left() + 7.0, inner.center().y);
    let plus_rect = Rect::from_center_size(plus_center, Vec2::splat(14.0));
    let plus_hit = Rect::from_center_size(plus_center, Vec2::new(22.0, 28.0));
    let plus = child.interact(plus_hit, Id::new("room-add-playlists"), Sense::click());
    icons::paint(child.painter(), plus_rect, Icon::Plus, Theme::ACCENT, 1.3);
    if plus.clicked() {
        app.ui.room_picker = Some(std::collections::HashSet::new());
        app.ui.sheet = Sheet::RoomPlaylistPicker;
    }
    plus.on_hover_text("Добавить плейлисты в очередь…");
    child.add_space(17.0);
    let response = child.add(
        TextEdit::singleline(&mut app.ui.room_add_text)
            .id(Id::new("room-add-input"))
            .frame(false)
            .font(Theme::font(13.0))
            .text_color(Theme::TEXT)
            .hint_text(
                RichText::new("Добавить в комнату: ссылку на трек или плейлист…")
                    .size(13.0)
                    .color(Theme::TEXT_TERTIARY),
            )
            .desired_width(f32::INFINITY)
            .margin(Vec2::ZERO),
    );
    app.ui.room_add_focus = response.has_focus();
    let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if enter {
        let value = std::mem::take(&mut app.ui.room_add_text);
        app.room_add_link(value);
    }
    if app.rooms.busy {
        widgets::spinner(&mut child, 8.0, Color32::WHITE);
    } else if !app.ui.room_add_text.trim().is_empty() {
        let submit_rect = Rect::from_center_size(
            Pos2::new(inner.right() - 8.0, inner.center().y),
            Vec2::splat(18.0),
        );
        let submit = child.interact(submit_rect, Id::new("room-add-submit"), Sense::click());
        icons::paint(
            child.painter(),
            submit_rect,
            Icon::ArrowUpCircle,
            Theme::ACCENT,
            1.2,
        );
        if submit.clicked() {
            let value = std::mem::take(&mut app.ui.room_add_text);
            app.room_add_link(value);
        }
    }
    ui.add_space(12.0);
}

fn room_empty_state(app: &mut App, ui: &mut Ui, rect: Rect) {
    let can_control = app.rooms.can_control();
    let cx = rect.center().x;
    // Anchor below the header and the add-link field (the cursor sits right
    // after them); anchoring on `rect.top` pushed the hint under the field.
    let base = ui.cursor().top().max(rect.top() + 40.0);
    let top = base + ((rect.bottom() - base) * 0.22).max(24.0);
    ui.painter().circle_filled(
        Pos2::new(cx, top + 38.0),
        38.0,
        Color32::from_rgba_unmultiplied(255, 255, 255, 26),
    );
    icons::paint(
        ui.painter(),
        Rect::from_center_size(Pos2::new(cx, top + 38.0), Vec2::splat(28.0)),
        Icon::People,
        Theme::TEXT_TERTIARY,
        1.4,
    );
    let title = if can_control {
        "В очереди комнаты пока пусто"
    } else {
        "Хост ещё ничего не добавил"
    };
    let title_galley =
        ui.painter()
            .layout_no_wrap(title.to_string(), Theme::bold(17.0), Theme::TEXT);
    ui.painter().galley(
        Pos2::new(cx - title_galley.size().x * 0.5, top + 94.0),
        title_galley,
        Theme::TEXT,
    );
    let subtitle = if can_control {
        "Вставьте ссылку на трек, плейлист или конфиг SoundLink в поле выше — музыка заиграет для всех."
    } else {
        "Как только появятся треки, они включатся здесь автоматически."
    };
    let mut y = top + 124.0;
    for line in wrap_text(subtitle, 56) {
        let galley = ui
            .painter()
            .layout_no_wrap(line, Theme::font(13.0), Theme::TEXT_SECONDARY);
        ui.painter().galley(
            Pos2::new(cx - galley.size().x * 0.5, y),
            galley,
            Theme::TEXT_SECONDARY,
        );
        y += 19.0;
    }
}

/// Greedy word wrap measured in characters (not bytes), so Cyrillic text
/// breaks at the intended width instead of twice as early.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.chars().count() + word.chars().count() + 1 > width && !current.is_empty() {
            lines.push(current);
            current = String::new();
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

// ---------------------------------------------------------------------------
// Stream (listener)
// ---------------------------------------------------------------------------

fn stream_view(app: &mut App, ui: &mut Ui, rect: Rect) {
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(rect);
    stream_header(app, &mut child);
    let separator = Rect::from_min_size(child.cursor().min, Vec2::new(rect.width(), 1.0));
    ui.painter().rect_filled(separator, 0.0, white_alpha(18));
    child.add_space(1.0);
    if app.streams.needs_login() {
        stream_login(app, &mut child, rect);
    } else {
        let chat_rect = Rect::from_min_max(
            Pos2::new(rect.left(), child.cursor().top()),
            Pos2::new(rect.right(), rect.bottom()),
        );
        stream_chat(app, &mut child, chat_rect, false);
    }
}

fn stream_header(app: &mut App, ui: &mut Ui) {
    let title = app
        .streams
        .info
        .as_ref()
        .map(|i| i.name.clone())
        .or_else(|| app.streams.current_stream().map(|s| s.name.clone()))
        .unwrap_or_else(|| "Трансляция".into());
    let live = app.streams.live;
    let listeners = app.streams.listeners;
    Frame::none()
        .inner_margin(Margin {
            left: 24.0,
            right: 24.0,
            top: 24.0,
            bottom: 16.0,
        })
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(title)
                                    .font(Theme::bold(28.0))
                                    .color(Theme::TEXT),
                            )
                            .truncate(),
                        );
                        widgets::status_badge(
                            ui,
                            if live { "LIVE" } else { "ОЖИДАНИЕ" },
                            if live {
                                Theme::SUCCESS
                            } else {
                                Theme::TEXT_TERTIARY
                            },
                        );
                    });
                });
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 28.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(format!("СЛУШАЮТ: {listeners}"))
                                .font(Theme::font(10.5))
                                .color(Theme::TEXT_TERTIARY),
                        );
                    },
                );
            });
        });
}

fn stream_login(app: &mut App, ui: &mut Ui, rect: Rect) {
    let top = rect.top() + (rect.height() * 0.22).max(80.0);
    let cx = rect.center().x;
    ui.painter().circle_filled(
        Pos2::new(cx, top + 34.0),
        34.0,
        Color32::from_rgba_unmultiplied(255, 255, 255, 26),
    );
    icons::paint(
        ui.painter(),
        Rect::from_center_size(Pos2::new(cx, top + 34.0), Vec2::splat(26.0)),
        Icon::Bubble,
        Color32::from_rgb(0x13, 0x13, 0x13),
        1.2,
    );
    let title_galley = ui.painter().layout_no_wrap(
        "Вход в чат трансляции".to_string(),
        Theme::bold(18.0),
        Theme::TEXT,
    );
    ui.painter().galley(
        Pos2::new(cx - title_galley.size().x * 0.5, top + 82.0),
        title_galley,
        Theme::TEXT,
    );

    let field_width = 260.0;
    let button_width = 74.0;
    let gap = 8.0;
    let total = field_width + gap + button_width;
    let left = cx - total * 0.5;
    let row_y = top + 118.0;
    let field_rect = Rect::from_min_size(Pos2::new(left, row_y), Vec2::new(field_width, 40.0));
    let focused = app.ui.stream_login_focus;
    let field_fill = if focused {
        Color32::from_rgba_unmultiplied(0x7C, 0x5C, 0xFF, 55)
    } else {
        Theme::FIELD
    };
    ui.painter().rect_filled(field_rect, 11.0, field_fill);
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(field_rect.shrink2(Vec2::new(14.0, 0.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    let response = child.add(
        TextEdit::singleline(&mut app.ui.stream_login_nick)
            .id(Id::new("stream-nick"))
            .frame(false)
            .font(Theme::font(13.5))
            .text_color(Theme::TEXT)
            .hint_text(
                RichText::new("NICKNAME")
                    .size(13.5)
                    .color(Theme::TEXT_TERTIARY),
            )
            .desired_width(f32::INFINITY)
            .margin(Vec2::ZERO),
    );
    // Nicknames are capped at NICK_MAX_CHARS (the server truncates the same
    // way), and pasting longer text is clipped on the spot.
    let nick_chars = app.ui.stream_login_nick.chars().count();
    if nick_chars > crate::streams::NICK_MAX_CHARS {
        app.ui.stream_login_nick = crate::streams::clamped_nick(&app.ui.stream_login_nick);
    }
    if nick_chars >= crate::streams::NICK_MAX_CHARS - 3 {
        ui.painter().text(
            Pos2::new(field_rect.right() - 10.0, field_rect.center().y),
            Align2::RIGHT_CENTER,
            format!(
                "{}/{}",
                app.ui.stream_login_nick.chars().count(),
                crate::streams::NICK_MAX_CHARS
            ),
            Theme::mono(10.0),
            Theme::TEXT_TERTIARY,
        );
    }
    app.ui.stream_login_focus = response.has_focus();
    if app.ui.stream_login_focus == false && app.ui.nick_focus {
        response.request_focus();
        app.ui.nick_focus = false;
    }
    let login_enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

    let button_rect = Rect::from_min_size(
        Pos2::new(field_rect.right() + gap, row_y),
        Vec2::new(button_width, 40.0),
    );
    let enabled = !app.ui.stream_login_nick.trim().is_empty() && !app.streams.is_logging_in;
    let button = ui.interact(button_rect, Id::new("stream-login"), Sense::click());
    ui.painter().rect_filled(
        button_rect,
        20.0,
        if enabled {
            Color32::from_rgb(0x13, 0x13, 0x13)
        } else {
            white_alpha(20)
        },
    );
    let login_text = ui.painter().layout_no_wrap(
        "Войти".to_string(),
        Theme::font(13.0),
        if enabled {
            Color32::WHITE
        } else {
            Theme::TEXT_TERTIARY
        },
    );
    ui.painter().galley(
        button_rect.center() - login_text.size() * 0.5,
        login_text,
        if enabled {
            Color32::WHITE
        } else {
            Theme::TEXT_TERTIARY
        },
    );
    if app.streams.is_logging_in {
        widgets::spinner(ui, 9.0, Color32::WHITE);
    }
    if (button.clicked() || login_enter) && enabled {
        let nick = app.ui.stream_login_nick.clone();
        app.login_stream(nick);
    }

    if let Some(error) = app.streams.login_error.clone() {
        let galley = ui
            .painter()
            .layout_no_wrap(error, Theme::font(12.0), Theme::DANGER);
        ui.painter().galley(
            Pos2::new(cx - galley.size().x * 0.5, row_y + 56.0),
            galley,
            Theme::DANGER,
        );
    }
}

/// Public entry point for the broadcaster's chat column in the control sheet.
pub fn chat_panel(app: &mut App, ui: &mut Ui, rect: Rect, control: bool) {
    stream_chat(app, ui, rect, control);
}

fn stream_chat(app: &mut App, ui: &mut Ui, rect: Rect, control: bool) {
    use crate::streams::{CHAT_COUNTER_VISIBLE_FROM, CHAT_MAX_CHARS};

    // Render only the newest 150 messages: the stored log holds up to 400 and
    // cloning + laying all of them out every frame is wasted work — older
    // messages are unreachable above the stick-to-bottom viewport anyway.
    let all = &app.streams.chat;
    let start = all.len().saturating_sub(150);
    let chat = all[start..].to_vec();
    let live = app.streams.live;
    let own_ids: std::collections::HashSet<String> = chat
        .iter()
        .filter(|m| app.streams.is_own(m))
        .map(|m| m.id.clone())
        .collect();

    // §2.2 (P5): a strip under the input carries the kick banner, the send
    // cooldown countdown and the length counter; it appears with reserved
    // space so the input never jumps.
    let kicked = app.streams.chat_kicked;
    let now = Instant::now();
    let cooldown_secs = app
        .streams
        .chat_retry_at
        .map(|until| Some(until.saturating_duration_since(now).as_secs_f64().ceil() as i64))
        .unwrap_or(None);
    let notice: Option<(String, egui::Color32)> = if kicked {
        Some((
            app.streams
                .chat_error
                .clone()
                .unwrap_or_else(|| "Временный бан за спам: чат отключён".to_string()),
            Theme::DANGER,
        ))
    } else if let Some(secs) = cooldown_secs {
        let label = app
            .streams
            .chat_retry_label
            .clone()
            .unwrap_or_else(|| "Слишком часто".to_string());
        Some((
            format!("{label} — попробуйте через {secs} c"),
            Theme::DANGER,
        ))
    } else if let Some(error) = app.streams.chat_error.clone() {
        Some((error, Theme::DANGER))
    } else {
        None
    };
    let strip_height = if notice.is_some() { 18.0 } else { 0.0 };
    let input_height = 58.0 + strip_height;
    let list_rect = Rect::from_min_max(
        Pos2::new(rect.left(), rect.top()),
        Pos2::new(rect.right(), rect.bottom() - input_height),
    );
    let mut list_ui = ui.new_child(UiBuilder::new().max_rect(list_rect));
    list_ui.set_clip_rect(list_rect);
    if chat.is_empty() {
        list_ui.add_space(18.0);
        list_ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(
                RichText::new(if live {
                    "Сообщений пока нет — начните разговор"
                } else {
                    "Эфир ещё не начался, но чат уже открыт"
                })
                .size(12.5)
                .color(Theme::TEXT_TERTIARY),
            );
        });
    }
    ScrollArea::vertical()
        .id_salt(if control {
            "control-chat"
        } else {
            "stream-chat"
        })
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(&mut list_ui, |ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.add_space(10.0);
            for message in &chat {
                chat_row(app, ui, message, own_ids.contains(&message.id), control);
            }
            ui.add_space(4.0);
        });

    // Input row (lifted by the notice strip when one is shown).
    let strip_rect = Rect::from_min_max(
        Pos2::new(
            rect.left() + 20.0,
            rect.bottom() - 10.0 - strip_height + 2.0,
        ),
        Pos2::new(rect.right() - 20.0, rect.bottom() - 8.0),
    );
    let input_rect = Rect::from_min_max(
        Pos2::new(rect.left() + 20.0, rect.bottom() - input_height + 2.0),
        Pos2::new(rect.right() - 20.0, strip_rect.top() - 2.0),
    );
    let focused = if control {
        app.ui.control_chat_focus
    } else {
        app.ui.stream_chat_focus
    };
    let input_fill = if focused {
        Color32::from_rgba_unmultiplied(0x7C, 0x5C, 0xFF, 55)
    } else {
        Theme::FIELD
    };
    ui.painter().rect_filled(input_rect, 20.0, input_fill);
    let inner = Rect::from_min_max(
        input_rect.min + Vec2::new(14.0, 0.0),
        input_rect.max - Vec2::new(12.0, 0.0),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let draft = if control {
        &mut app.ui.control_chat_draft
    } else {
        &mut app.ui.stream_chat_draft
    };
    let response = child.add(
        TextEdit::singleline(draft)
            .id(if control {
                Id::new("control-chat-input")
            } else {
                Id::new("stream-chat-input")
            })
            .frame(false)
            .font(Theme::font(13.0))
            .text_color(Theme::TEXT)
            .hint_text(
                RichText::new("Сообщение…")
                    .size(13.0)
                    .color(Theme::TEXT_TERTIARY),
            )
            .desired_width(f32::INFINITY)
            .margin(Vec2::ZERO),
    );
    if control {
        app.ui.control_chat_focus = response.has_focus();
    } else {
        app.ui.stream_chat_focus = response.has_focus();
    }
    if if control { false } else { app.ui.chat_focus } {
        response.request_focus();
        app.ui.chat_focus = false;
    }
    // §2.2: hard input limit of 1000 characters (matches the server's
    // SL_CHAT_MAX_RUNES). Paste beyond the limit is truncated on the spot,
    // so a rejected send is impossible from this client.
    let mut draft_chars = draft.chars().count();
    if draft_chars > CHAT_MAX_CHARS {
        let kept: String = draft.chars().take(CHAT_MAX_CHARS).collect();
        draft_chars = kept.chars().count();
        *draft = kept;
    }
    let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let empty = if control {
        app.ui.control_chat_draft.trim().is_empty()
    } else {
        app.ui.stream_chat_draft.trim().is_empty()
    };
    // Send-disabled while a cooldown runs or after a kick (until the manual
    // reconnect button clears it).
    let locked = kicked || cooldown_secs.is_some();
    let send_rect = Rect::from_center_size(
        Pos2::new(inner.right() - 10.0, inner.center().y),
        Vec2::splat(24.0),
    );
    let send = ui.interact(send_rect, Id::new("chat-send"), Sense::click());
    icons::paint(
        ui.painter(),
        send_rect,
        Icon::ArrowUpCircle,
        if empty || locked {
            Theme::TEXT_TERTIARY
        } else {
            Theme::ACCENT
        },
        1.2,
    );
    if (send.clicked() || enter) && !empty && !locked {
        let text = if control {
            std::mem::take(&mut app.ui.control_chat_draft)
        } else {
            std::mem::take(&mut app.ui.stream_chat_draft)
        };
        app.send_chat(text);
        if !control {
            ui.ctx().memory_mut(|m| m.request_focus(response.id));
        }
    }

    // Notice strip: kick banner (+ manual reconnect), cooldown countdown,
    // server error line, and the length counter near the limit.
    if strip_height > 0.0 {
        if let Some((text, color)) = notice.as_ref() {
            ui.painter().text(
                strip_rect.left_center(),
                Align2::LEFT_CENTER,
                content_truncate(text, 64),
                Theme::font(11.5),
                *color,
            );
        }
        if kicked {
            let button_rect = Rect::from_min_size(
                Pos2::new(strip_rect.right() - 150.0, strip_rect.center().y - 9.0),
                Vec2::new(150.0, 18.0),
            );
            let button = ui.interact(
                button_rect,
                Id::new(if control {
                    "control-chat-kick-reconnect"
                } else {
                    "stream-chat-kick-reconnect"
                }),
                Sense::click(),
            );
            ui.painter().text(
                button_rect.right_center(),
                Align2::RIGHT_CENTER,
                "Переподключить чат",
                Theme::font(11.5),
                if button.hovered() {
                    Theme::ACCENT
                } else {
                    Theme::TEXT_SECONDARY
                },
            );
            if button.clicked() {
                app.reconnect_chat();
            }
        }
    }
    // Counter appears as the draft approaches the hard limit.
    if draft_chars >= CHAT_COUNTER_VISIBLE_FROM {
        ui.painter().text(
            Pos2::new(inner.right() - 34.0, inner.center().y),
            Align2::RIGHT_CENTER,
            format!("{draft_chars}/{CHAT_MAX_CHARS}"),
            Theme::mono(10.0),
            if draft_chars >= CHAT_MAX_CHARS {
                Theme::DANGER
            } else {
                Theme::TEXT_TERTIARY
            },
        );
    }
}

/// One-line truncation for the notice strip (keeps the paint path cheap).
fn content_truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if out.chars().count() < text.chars().count() {
        out.push('…');
    }
    out
}

fn chat_row(app: &mut App, ui: &mut Ui, message: &StreamChatMessage, own: bool, control: bool) {
    let width = ui.available_width();
    let host = message.host;
    let time = TimeFormat::chat_time(message.date());
    let fill = if host {
        Color32::from_rgba_unmultiplied(0xA5, 0x8B, 0xFF, 26)
    } else {
        Color32::TRANSPARENT
    };
    let frame = Frame::none().fill(fill).rounding(9.0).inner_margin(Margin {
        left: 10.0,
        right: 10.0,
        top: 5.0,
        bottom: 5.0,
    });
    frame.show(ui, |ui| {
        ui.set_width(width - 20.0);
        ui.horizontal_top(|ui| {
            ui.scope(|ui| {
                ui.set_width(38.0);
                ui.label(
                    RichText::new(time)
                        .font(Theme::mono(10.5))
                        .color(Theme::TEXT_TERTIARY),
                );
            });
            ui.add_space(8.0);
            let nick_size = if host { 14.5 } else { 12.5 };
            let nick_font = if host {
                Theme::bold(nick_size)
            } else {
                Theme::font(nick_size)
            };
            let nick_color = if host {
                Theme::ACCENT
            } else if own {
                Theme::TEXT
            } else {
                Theme::TEXT_SECONDARY
            };
            ui.label(
                RichText::new(&message.nick)
                    .font(nick_font)
                    .color(nick_color),
            );
            ui.add_space(4.0);
            let text_width = (ui.available_width() - if control { 32.0 } else { 8.0 }).max(40.0);
            ui.scope(|ui| {
                ui.set_max_width(text_width);
                ui.add(
                    egui::Label::new(
                        RichText::new(&message.text)
                            .font(Theme::font(13.0))
                            .color(Theme::TEXT),
                    )
                    .wrap(),
                );
            });
            if control {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::new(24.0, 20.0), Sense::click());
                    icons::paint(
                        ui.painter(),
                        rect.shrink(5.0),
                        Icon::Trash,
                        if response.hovered() {
                            Theme::DANGER
                        } else {
                            Theme::TEXT_TERTIARY
                        },
                        1.1,
                    );
                    if response.clicked() {
                        app.delete_stream_chat_message(message.id.clone());
                    }
                });
            }
        });
    });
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
