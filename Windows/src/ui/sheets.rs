//! Modal sheets: playlist picker, track editor, playlist/room/stream creation,
//! broadcaster control and playlist rename.

use egui::{
    Align, Align2, Color32, Frame, Id, Layout, Margin, Order, Pos2, Rect, RichText, ScrollArea,
    Sense, TextEdit, Ui, UiBuilder, Vec2,
};

use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets::{self, white_alpha};
use crate::app::{App, PlaylistCreateState, RoomCreateState, Sheet};
use crate::model::Track;

pub fn draw(app: &mut App, ctx: &egui::Context) {
    if app.ui.sheet == Sheet::None {
        return;
    }
    ctx.memory_mut(|memory| {
        memory.surrender_focus(Id::new("search-input"));
        memory.surrender_focus(Id::new("link-input"));
    });
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        close_sheet(app);
        return;
    }
    match app.ui.sheet.clone() {
        Sheet::None => {}
        Sheet::PlaylistPicker => picker(app, ctx),
        Sheet::TrackEditor(id) => track_editor(app, ctx, id),
        Sheet::PlaylistCreate => playlist_create(app, ctx),
        Sheet::RoomCreate => room_create(app, ctx),
        Sheet::StreamCreate => stream_create(app, ctx),
        Sheet::StreamControl(id) => stream_control(app, ctx, &id),
        Sheet::RenamePlaylist(id) => rename_playlist(app, ctx, id),
        Sheet::ConfirmClearQueue => confirm_clear_queue(app, ctx),
        Sheet::RoomPlaylistPicker => room_playlist_picker(app, ctx),
    }
}

/// Largest sheet size that still fits the current window with a 16 px margin
/// on every side. `modal` clamps to this, and sheets with absolute-rect
/// layouts (stream control) must request their size through the same helper
/// so the painted layout follows the clamped rect instead of the nominal one.
fn sheet_size(ctx: &egui::Context, size: Vec2) -> Vec2 {
    size.min(ctx.screen_rect().size() - Vec2::new(32.0, 32.0))
}

/// Modal sheet: the dimming backdrop and the dialog share a single
/// foreground layer. They used to be two separate areas — egui raises any
/// `Order::Foreground` area whose rect receives a press, so a click outside
/// the dialog could lift the backdrop *above* the sheet and leave the window
/// dimmed and unresponsive (Esc still worked because it is handled on the
/// context). One area makes that ordering impossible.
fn modal(ctx: &egui::Context, id: &str, size: Vec2, add: impl FnOnce(&mut Ui)) {
    let size = sheet_size(ctx, size);
    let screen = ctx.screen_rect();
    egui::Area::new(Id::new(id))
        .order(Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            ui.allocate_rect(screen, Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(150));
            let rect = Rect::from_center_size(screen.center(), size);
            ui.allocate_new_ui(UiBuilder::new().max_rect(rect), |ui| {
                Frame::none().fill(Color32::BLACK).show(ui, |ui| {
                    ui.set_width(size.x);
                    ui.set_min_height(size.y);
                    add(ui);
                });
            });
        });
}

fn close_sheet(app: &mut App) {
    match app.ui.sheet {
        Sheet::PlaylistPicker => {
            let came = app.ui.picker_came_from_selection;
            app.ui.picker = None;
            app.ui.picker_came_from_selection = false;
            if came {
                app.clear_selection();
            }
        }
        Sheet::TrackEditor(_) => app.ui.edit = None,
        Sheet::PlaylistCreate => {
            app.ui.playlist_create = PlaylistCreateState::default();
        }
        Sheet::RoomCreate | Sheet::ConfirmClearQueue => {}
        Sheet::StreamCreate | Sheet::StreamControl(_) => {}
        Sheet::RenamePlaylist(_) => {
            app.ui.rename = None;
        }
        Sheet::RoomPlaylistPicker => {
            app.ui.room_picker = None;
        }
        Sheet::None => {}
    }
    app.ui.sheet = Sheet::None;
}

/// Unified horizontal inset between the modal edge and the content column.
const H_PAD: f32 = 26.0;
/// Unified width of the content column inside a `modal` of the given width.
fn content_width(modal_width: f32) -> f32 {
    modal_width - 2.0 * H_PAD
}
/// Unified vertical gap between a field label and its control.
const LABEL_GAP: f32 = 7.0;
/// Unified input-field geometry for every sheet.
const FIELD_HEIGHT: f32 = 40.0;
const FIELD_FONT: f32 = 13.5;

/// Square plate behind a sheet title: one size and style for all windows.
fn header_icon(ui: &mut Ui, icon: Icon) {
    let size = 44.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().rect_filled(rect, 11.0, Theme::ACCENT_SOFT);
    icons::paint(
        ui.painter(),
        rect.shrink(size * 0.28),
        icon,
        Theme::ACCENT,
        1.3,
    );
}

/// Sheet title block: bold 17 heading plus a secondary subtitle line.
fn sheet_title(ui: &mut Ui, title: &str, subtitle: Option<String>) {
    ui.vertical(|ui| {
        ui.label(
            RichText::new(title)
                .font(Theme::bold(17.0))
                .color(Theme::TEXT),
        );
        if let Some(subtitle) = subtitle {
            ui.label(
                RichText::new(subtitle)
                    .font(Theme::font(12.5))
                    .color(Theme::TEXT_SECONDARY),
            );
        }
    });
}

fn split_footer(ui: &mut Ui, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    let (row, _) = ui.allocate_exact_size(Vec2::new(width, 36.0), Sense::hover());
    // Same inset as the content column so footer buttons align with the fields.
    let gap = H_PAD;
    let half = (width * 0.5 - gap).max(60.0);
    let left_rect = Rect::from_min_size(
        Pos2::new(row.left() + gap, row.top()),
        Vec2::new(half, 36.0),
    );
    let mut left_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(left_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    left(&mut left_ui);
    let right_rect = Rect::from_min_size(
        Pos2::new(row.left() + width * 0.5, row.top()),
        Vec2::new(width * 0.5 - gap, 36.0),
    );
    let mut right_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(right_rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    right(&mut right_ui);
}

fn plain_divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, white_alpha(20));
}

// ---------------------------------------------------------------------------
// Playlist picker
// ---------------------------------------------------------------------------

fn picker(app: &mut App, ctx: &egui::Context) {
    let Some(mut state) = app.ui.picker.clone() else {
        close_sheet(app);
        return;
    };
    let playlists = app.ordered_playlists();
    let prompted_tracks: Vec<Track> = state
        .track_ids
        .iter()
        .filter_map(|id| app.track(*id).cloned())
        .collect();
    let subtitle = if prompted_tracks.len() == 1 {
        format!("«{}»", prompted_tracks[0].display_title())
    } else {
        format!("Треков: {}", state.track_ids.len())
    };
    let content_height = if playlists.is_empty() {
        380.0
    } else {
        let list_height = (playlists.len() as f32 * 38.0 + 16.0).min(252.0);
        310.0 + list_height
    };
    let mut apply = false;
    let mut cancel = false;
    modal(
        ctx,
        "sheet-picker",
        Vec2::new(440.0, content_height),
        |ui| {
            ui.add_space(26.0);
            ui.horizontal(|ui| {
                ui.add_space(H_PAD);
                header_icon(ui, Icon::Plus);
                ui.add_space(12.0);
                sheet_title(ui, "Добавить в плейлист", Some(subtitle.clone()));
            });
            ui.add_space(16.0);
            plain_divider(ui);
            if playlists.is_empty() {
                ui.add_space(26.0);
                ui.vertical_centered(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                    icons::paint(
                        ui.painter(),
                        rect,
                        Icon::MusicList,
                        Theme::TEXT_TERTIARY,
                        1.2,
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Плейлистов пока нет")
                            .font(Theme::bold(13.5))
                            .color(Theme::TEXT),
                    );
                    ui.label(
                        RichText::new(
                            "Введите название нового плейлиста ниже — треки сразу попадут в него.",
                        )
                        .font(Theme::font(12.0))
                        .color(Theme::TEXT_SECONDARY),
                    );
                });
                ui.add_space(20.0);
            } else {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(440.0));
                        ScrollArea::vertical()
                            .id_salt("picker-list")
                            .max_height((playlists.len() as f32 * 38.0 + 8.0).min(252.0))
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for playlist in &playlists {
                                    let selected = state.selected.contains(&playlist.id);
                                    let width = ui.available_width() - 16.0;
                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(width, 36.0),
                                        Sense::click(),
                                    );
                                    if selected {
                                        ui.painter().rect_filled(rect, 11.0, Theme::SELECT_FILL);
                                    } else if response.hovered() {
                                        ui.painter().rect_filled(rect, 11.0, white_alpha(19));
                                    }
                                    icons::paint(
                                        ui.painter(),
                                        Rect::from_center_size(
                                            Pos2::new(rect.left() + 18.0, rect.center().y),
                                            Vec2::splat(13.0),
                                        ),
                                        Icon::MusicList,
                                        if selected {
                                            Theme::ACCENT
                                        } else {
                                            Theme::TEXT_SECONDARY
                                        },
                                        1.2,
                                    );
                                    let name_galley = widgets::ellipsized(
                                        ui,
                                        &playlist.name,
                                        if selected {
                                            Theme::bold(13.0)
                                        } else {
                                            Theme::font(13.0)
                                        },
                                        Theme::TEXT,
                                        rect.right() - 34.0 - (rect.left() + 35.0),
                                    );
                                    ui.painter().galley(
                                        Pos2::new(
                                            rect.left() + 35.0,
                                            rect.center().y - name_galley.size().y * 0.5,
                                        ),
                                        name_galley,
                                        Theme::TEXT,
                                    );
                                    let count = ui.painter().layout_no_wrap(
                                        playlist.track_ids.len().to_string(),
                                        Theme::mono(11.0),
                                        Theme::TEXT_TERTIARY,
                                    );
                                    ui.painter().galley(
                                        Pos2::new(
                                            rect.right() - 34.0 - count.size().x,
                                            rect.center().y - count.size().y * 0.5,
                                        ),
                                        count,
                                        Theme::TEXT_TERTIARY,
                                    );
                                    if selected {
                                        icons::paint(
                                            ui.painter(),
                                            Rect::from_center_size(
                                                Pos2::new(rect.right() - 18.0, rect.center().y),
                                                Vec2::splat(14.0),
                                            ),
                                            Icon::CheckCircle,
                                            Theme::ACCENT,
                                            1.2,
                                        );
                                    }
                                    if response.clicked() {
                                        if selected {
                                            state.selected.remove(&playlist.id);
                                        } else {
                                            state.selected.insert(playlist.id);
                                        }
                                    }
                                }
                            });
                    });
                });
                ui.add_space(6.0);
            }
            plain_divider(ui);
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.add_space(H_PAD);
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                icons::paint(ui.painter(), rect, Icon::Plus, Theme::ACCENT, 1.3);
                ui.add_space(8.0);
                ui.scope(|ui| {
                    ui.set_width(ui.available_width() - H_PAD);
                    let response = widgets::text_field(
                        ui,
                        &mut state.new_name,
                        "Новый плейлист",
                        FIELD_HEIGHT,
                        FIELD_FONT,
                        None,
                    );
                    if state.focus_name {
                        response.request_focus();
                        state.focus_name = false;
                    }
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        apply = true;
                    }
                });
            });
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(H_PAD);
                    if widgets::capsule_button(
                        ui,
                        "Добавить",
                        None,
                        36.0,
                        13.0,
                        Some(Theme::ACCENT_TINT),
                        true,
                    )
                    .clicked()
                    {
                        apply = true;
                    }
                    if widgets::capsule_button(ui, "Отмена", None, 36.0, 13.0, None, true).clicked()
                    {
                        cancel = true;
                    }
                });
            });
            ui.add_space(16.0);
        },
    );
    app.ui.picker = Some(state.clone());
    if apply {
        app.apply_playlist_picker(&state.track_ids, &state.selected, &state.new_name);
        close_sheet(app);
    } else if cancel {
        close_sheet(app);
    }
}

// ---------------------------------------------------------------------------
// Track editor
// ---------------------------------------------------------------------------

fn track_editor(app: &mut App, ctx: &egui::Context, track_id: uuid::Uuid) {
    let Some(mut state) = app.ui.edit.clone() else {
        close_sheet(app);
        return;
    };
    if state.track_id != track_id {
        close_sheet(app);
        return;
    }
    let Some(track) = app.track(track_id).cloned() else {
        close_sheet(app);
        return;
    };
    let subtitle = match track.source_label() {
        Some(label) => format!("{} · {}", track.display_title(), label),
        None => track.display_title(),
    };
    let mut save = false;
    let mut cancel = false;
    modal(ctx, "sheet-edit", Vec2::new(420.0, 470.0), |ui| {
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.add_space(H_PAD);
            header_icon(ui, Icon::Pencil);
            ui.add_space(12.0);
            sheet_title(ui, "Редактировать трек", Some(subtitle.clone()));
        });
        ui.add_space(16.0);
        plain_divider(ui);
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.add_space(H_PAD);
            ui.vertical(|ui| {
                ui.set_width(content_width(420.0));
                widgets::field_label(ui, "Название", None);
                ui.add_space(LABEL_GAP);
                let title_response = widgets::text_field(
                    ui,
                    &mut state.title,
                    "Название трека",
                    FIELD_HEIGHT,
                    FIELD_FONT,
                    Some(content_width(420.0)),
                );
                if app.ui.track_edit_focus {
                    title_response.request_focus();
                    app.ui.track_edit_focus = false;
                }
                if title_response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    ui.memory_mut(|m| m.request_focus(Id::new("edit-artist")));
                }
                ui.add_space(14.0);
                widgets::field_label(ui, "Исполнитель", None);
                ui.add_space(LABEL_GAP);
                let artist_response = {
                    let width = ui.available_width();
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(width, FIELD_HEIGHT), Sense::hover());
                    ui.painter().rect_filled(rect, 11.0, Theme::FIELD);
                    let mut child = ui.new_child(
                        UiBuilder::new()
                            .max_rect(rect.shrink2(Vec2::new(12.0, 0.0)))
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    let response = child.add(
                        TextEdit::singleline(&mut state.artist)
                            .id(Id::new("edit-artist"))
                            .frame(false)
                            .font(Theme::font(13.5))
                            .text_color(Theme::TEXT)
                            .hint_text(
                                RichText::new("Исполнитель")
                                    .size(13.5)
                                    .color(Theme::TEXT_TERTIARY),
                            )
                            .desired_width(f32::INFINITY)
                            .margin(Vec2::ZERO),
                    );
                    response
                };
                if artist_response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    save = true;
                }
                ui.add_space(14.0);
                ui.label(
                    RichText::new("Пустое название показывается как «Без названия», пустой исполнитель — «Неизвестный исполнитель».")
                        .font(Theme::font(11.0))
                        .color(Theme::TEXT_TERTIARY),
                );
            });
        });
        ui.add_space(16.0);
        plain_divider(ui);
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(H_PAD);
                if widgets::capsule_button(
                    ui,
                    "Сохранить",
                    None,
                    36.0,
                    13.0,
                    Some(Theme::ACCENT_TINT),
                    true,
                )
                .clicked()
                {
                    save = true;
                }
                if widgets::capsule_button(ui, "Отмена", None, 36.0, 13.0, None, true).clicked()
                {
                    cancel = true;
                }
            });
        });
        ui.add_space(16.0);
    });
    app.ui.edit = Some(state.clone());
    if save {
        if let Some(updated) = app.update_track_metadata(track_id, &state.title, &state.artist) {
            app.apply_metadata_update(&updated);
        }
        close_sheet(app);
    } else if cancel {
        close_sheet(app);
    }
}

// ---------------------------------------------------------------------------
// Playlist create
// ---------------------------------------------------------------------------

fn playlist_create(app: &mut App, ctx: &egui::Context) {
    let mut state = app.ui.playlist_create.clone();
    let mut create = false;
    let mut cancel = false;
    modal(
        ctx,
        "sheet-playlist-create",
        Vec2::new(440.0, 240.0),
        |ui| {
            ui.add_space(26.0);
            ui.horizontal(|ui| {
                ui.add_space(H_PAD);
                header_icon(ui, Icon::MusicList);
                ui.add_space(12.0);
                sheet_title(ui, "Новый плейлист", None);
            });
            ui.add_space(16.0);
            plain_divider(ui);
            ui.add_space(26.0);
            ui.horizontal(|ui| {
                ui.add_space(H_PAD);
                ui.scope(|ui| {
                    ui.set_width(content_width(440.0));
                    let response = widgets::text_field(
                        ui,
                        &mut state.name,
                        "название плейлиста",
                        FIELD_HEIGHT,
                        FIELD_FONT,
                        Some(content_width(440.0)),
                    );
                    if state.focus {
                        response.request_focus();
                        state.focus = false;
                    }
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        create = true;
                    }
                });
            });
            ui.add_space(26.0);
            plain_divider(ui);
            ui.add_space(16.0);
            split_footer(
                ui,
                |ui| {
                    if widgets::capsule_button(ui, "Отмена", None, 36.0, 13.0, None, true).clicked()
                    {
                        cancel = true;
                    }
                },
                |ui| {
                    let enabled = !state.name.trim().is_empty();
                    if widgets::capsule_button(
                        ui,
                        "Создать",
                        None,
                        36.0,
                        13.0,
                        Some(Theme::ACCENT_TINT),
                        enabled,
                    )
                    .clicked()
                        && enabled
                    {
                        create = true;
                    }
                },
            );
            ui.add_space(16.0);
        },
    );
    app.ui.playlist_create = state.clone();
    if create {
        if !state.name.trim().is_empty() {
            app.create_playlist(&state.name);
            app.ui.playlist_create = PlaylistCreateState::default();
            close_sheet(app);
        }
    } else if cancel {
        app.ui.playlist_create = PlaylistCreateState::default();
        close_sheet(app);
    }
}

// ---------------------------------------------------------------------------
// Room create
// ---------------------------------------------------------------------------

fn room_create(app: &mut App, ctx: &egui::Context) {
    let mut form = app.ui.room_form.clone();
    let playlists = app.library.playlists.clone();
    let mut check_server = false;
    let mut create = false;
    let mut cancel = false;
    let mut listen = false;
    let mut copy_share = false;
    // The modal clamps to the window (minimum 980×620), so size the scroll
    // body from the clamped height too: the 640 − 486 = 154 px reserved by
    // the header/divider/footer stay on screen and the footer is never cut.
    let size = sheet_size(ctx, Vec2::new(560.0, 640.0));
    modal(ctx, "sheet-room-create", size, |ui| {
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.add_space(H_PAD);
            header_icon(ui, Icon::People);
            ui.add_space(12.0);
            sheet_title(ui, "Новая комната", None);
        });
        ui.add_space(16.0);
        plain_divider(ui);
        ScrollArea::vertical()
            .id_salt("room-create-scroll")
            .max_height(486.0_f32.min(size.y - 154.0).max(140.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(H_PAD);
                if let Some(share) = form.created_share.clone() {
                    ui.horizontal(|ui| {
                        ui.add_space(H_PAD);
                        ui.vertical(|ui| {
                            ui.set_width(content_width(560.0));
                            widgets::success_label(ui, "Комната создана");
                            ui.add_space(10.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Отправьте эту ссылку участникам — она открывает комнату сразу с аудиопотоком сервера. Секрет находится после «#» и не уходит на сервер при обычном переходе по ссылке.")
                                        .size(12.5)
                                        .color(Theme::TEXT_SECONDARY),
                                )
                                .wrap(),
                            );
                            ui.add_space(14.0);
                            Frame::none()
                                .fill(Theme::FIELD)
                                .rounding(11.0)
                                .inner_margin(Margin::same(12.0))
                                .show(ui, |ui| {
                                    ui.set_width(484.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(crate::util::chunk_text(&share, 56))
                                                .font(Theme::mono(12.5))
                                                .color(Theme::TEXT),
                                        )
                                        .wrap(),
                                    );
                                });
                            if let Some(error) = &form.error {
                                ui.add_space(12.0);
                                widgets::error_label(ui, error);
                            }
                            ui.add_space(14.0);
                            if widgets::capsule_button(
                                ui,
                                "Скопировать ссылку",
                                Some(Icon::Copy),
                                36.0,
                                13.0,
                                None,
                                true,
                            )
                            .clicked()
                            {
                                copy_share = true;
                            }
                        });
                    });
                } else {
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.scope(|ui| {
                        ui.set_width(content_width(560.0));
                        widgets::text_field(
                            ui,
                            &mut form.name,
                            "название комнаты",
                            FIELD_HEIGHT,
                            FIELD_FONT,
                            Some(content_width(560.0)),
                        );
                    });
                });
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(560.0));
                        widgets::field_label(ui, "SoundLink сервер", None);
                        ui.add_space(LABEL_GAP);
                        ui.horizontal(|ui| {
                            ui.scope(|ui| {
                                ui.set_width(466.0);
                                widgets::text_field(
                                    ui,
                                    &mut form.server,
                                    "https://soundlink.example.com",
                                    FIELD_HEIGHT,
                                    FIELD_FONT,
                                    Some(466.0),
                                );
                            });
                            let probe = widgets::icon_circle(
                                ui,
                                Icon::Antenna,
                                34.0,
                                Theme::TEXT,
                                None,
                                true,
                                Some("Проверить сервер"),
                            );
                            if probe.clicked() {
                                check_server = true;
                            }
                        });
                        if form.server_checking {
                            ui.add_space(6.0);
                            widgets::spinner(ui, 8.0, Theme::TEXT);
                        }
                        if let Some(status) = &form.server_status {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(status.text.clone())
                                    .font(Theme::font(11.5))
                                    .color(if status.success {
                                        Theme::SUCCESS
                                    } else {
                                        Theme::DANGER
                                    }),
                            );
                        }
                    });
                });
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(560.0));
                        widgets::field_label(ui, "Источники", Some("ссылки - по одной в строке"));
                        ui.add_space(LABEL_GAP);
                        widgets::multiline_field(ui, &mut form.sources, 96.0, 13.0);
                    });
                });
                if !playlists.is_empty() {
                    ui.add_space(20.0);
                    ui.horizontal(|ui| {
                        ui.add_space(H_PAD);
                        ui.vertical(|ui| {
                            ui.set_width(content_width(560.0));
                            widgets::field_label(ui, "Локальные плейлисты", None);
                            ui.add_space(LABEL_GAP);
                            // No plate fill: rows sit on the sheet's black so
                            // the #131313 hover highlight stays visible.
                            Frame::none()
                                .rounding(11.0)
                                .inner_margin(Margin::same(10.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                for playlist in &playlists {
                                    let selected = form.selected_playlists.contains(&playlist.id);
                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), 34.0),
                                        Sense::click(),
                                    );
                                    if selected {
                                        ui.painter().rect_filled(rect, 11.0, Theme::SELECT_FILL);
                                    } else if response.hovered() {
                                        ui.painter().rect_filled(rect, 11.0, Theme::FIELD);
                                    }
                                    icons::paint(
                                        ui.painter(),
                                        Rect::from_center_size(
                                            Pos2::new(rect.left() + 17.0, rect.center().y),
                                            Vec2::splat(15.0),
                                        ),
                                        if selected {
                                            Icon::CheckCircle
                                        } else {
                                            Icon::Circle
                                        },
                                        if selected {
                                            Theme::ACCENT
                                        } else {
                                            Theme::TEXT_TERTIARY
                                        },
                                        1.2,
                                    );
                                    ui.painter().text(
                                        Pos2::new(rect.left() + 36.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        &playlist.name,
                                        if selected {
                                            Theme::bold(13.0)
                                        } else {
                                            Theme::font(13.0)
                                        },
                                        Theme::TEXT,
                                    );
                                    let count = ui.painter().layout_no_wrap(
                                        playlist.track_ids.len().to_string(),
                                        Theme::mono(11.5),
                                        Theme::TEXT_TERTIARY,
                                    );
                                    ui.painter().galley(
                                        Pos2::new(
                                            rect.right() - 10.0 - count.size().x,
                                            rect.center().y - count.size().y * 0.5,
                                        ),
                                        count,
                                        Theme::TEXT_TERTIARY,
                                    );
                                    if response.clicked() {
                                        if selected {
                                            form.selected_playlists.remove(&playlist.id);
                                        } else {
                                            form.selected_playlists.insert(playlist.id);
                                        }
                                    }
                                }
                            });
                        });
                    });
                }
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(560.0));
                        widgets::field_label(ui, "Настройки доступа", None);
                        ui.add_space(LABEL_GAP);
                        // No inset plate: the toggle row sits directly on the
                        // sheet background.
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Общий доступ")
                                    .font(Theme::bold(13.5))
                                    .color(Theme::TEXT),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::switch(ui, form.collaborative).clicked() {
                                    form.collaborative = !form.collaborative;
                                }
                            });
                        });
                    });
                });
                if let Some(error) = &form.error {
                    ui.add_space(20.0);
                    ui.horizontal(|ui| {
                        ui.add_space(H_PAD);
                        ui.vertical(|ui| {
                            ui.set_width(content_width(560.0));
                            widgets::error_label(ui, error);
                        });
                    });
                }
                }
                ui.add_space(H_PAD);
            });
        plain_divider(ui);
        ui.add_space(16.0);
        split_footer(
            ui,
            |ui| {
                if form.created_share.is_none() {
                    if widgets::capsule_button(ui, "Отмена", None, 36.0, 13.0, None, !form.creating)
                        .clicked()
                        && !form.creating
                    {
                        cancel = true;
                    }
                }
            },
            |ui| {
                if form.created_share.is_some() {
                    if widgets::capsule_button(
                        ui,
                        "Слушать",
                        None,
                        36.0,
                        13.0,
                        Some(Theme::ACCENT_TINT),
                        true,
                    )
                    .clicked()
                    {
                        listen = true;
                    }
                } else {
                    let enabled = !form.creating
                        && !form.name.trim().is_empty()
                        && !form.server.trim().is_empty();
                    let button = widgets::capsule_button(
                        ui,
                        if form.creating {
                            "Создание…"
                        } else {
                            "Создать комнату"
                        },
                        None,
                        36.0,
                        13.0,
                        Some(Theme::ACCENT_TINT),
                        enabled,
                    );
                    if button.clicked() && enabled {
                        create = true;
                    }
                }
            },
        );
        ui.add_space(16.0);
    });
    app.ui.room_form = form.clone();
    if copy_share {
        if let Some(share) = form.created_share.clone() {
            ctx.copy_text(share);
            app.show_toast("Ссылка-приглашение скопирована", false);
        }
    }
    if check_server {
        app.probe_room_server();
    }
    if create {
        app.start_create_room();
    } else if listen || cancel {
        app.ui.sheet = Sheet::None;
        if listen {
            app.ui.room_form = RoomCreateState::default();
        }
    }
}

// ---------------------------------------------------------------------------
// Room queue: pick local playlists to push into the active room
// ---------------------------------------------------------------------------

fn room_playlist_picker(app: &mut App, ctx: &egui::Context) {
    let Some(mut selected) = app.ui.room_picker.clone() else {
        close_sheet(app);
        return;
    };
    let playlists = app.library.playlists.clone();
    // Absolute geometry: a `Frame` with min-height grows BELOW short content,
    // so flow-only layouts leave the buttons floating with dead space under
    // them. The dialog rect is recomputed exactly like `modal` places it, and
    // the list, the bottom divider and the footer are pinned to it — the
    // buttons become a real footer on the window's lower edge.
    let size = sheet_size(ctx, Vec2::new(440.0, 680.0));
    let win = Rect::from_center_size(ctx.screen_rect().center(), size);
    // Flow header above: 26 top pad + 48 header row + 14 gap + 1 divider.
    let list_top = win.top() + 89.0 + 12.0;
    let divider_y = win.bottom() - 70.0;
    let list_rect = Rect::from_min_max(
        Pos2::new(win.min.x, list_top),
        Pos2::new(win.max.x, divider_y - 12.0),
    );
    let footer_rect = Rect::from_min_max(
        Pos2::new(win.min.x, divider_y + 14.0),
        Pos2::new(win.max.x, divider_y + 50.0),
    );
    let mut apply = false;
    let mut cancel = false;
    modal(ctx, "sheet-room-playlists", size, |ui| {
        ui.add_space(26.0);
        ui.allocate_ui_with_layout(
            Vec2::new(size.x, 48.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add_space(H_PAD);
                header_icon(ui, Icon::MusicList);
                ui.add_space(12.0);
                sheet_title(
                    ui,
                    "Плейлисты в очередь",
                    Some(
                        "Выбранные плейлисты добавятся в очередь комнаты одним списком".to_string(),
                    ),
                );
            },
        );
        ui.add_space(14.0);
        plain_divider(ui);
        if playlists.is_empty() {
            let title = ui.painter().layout_no_wrap(
                "В библиотеке нет плейлистов".to_string(),
                Theme::bold(13.5),
                Theme::TEXT,
            );
            let subtitle = ui.painter().layout_no_wrap(
                "Создайте плейлист — затем он появится здесь.".to_string(),
                Theme::font(12.0),
                Theme::TEXT_SECONDARY,
            );
            ui.painter().galley(
                Pos2::new(
                    list_rect.center().x - title.size().x * 0.5,
                    list_rect.center().y - 26.0,
                ),
                title,
                Theme::TEXT,
            );
            ui.painter().galley(
                Pos2::new(
                    list_rect.center().x - subtitle.size().x * 0.5,
                    list_rect.center().y + 2.0,
                ),
                subtitle,
                Theme::TEXT_SECONDARY,
            );
        } else {
            // List pinned to its own absolute band of the dialog; the viewport
            // height is forced (min_scrolled_height) so the band is always
            // filled, regardless of playlist count or nested layout math.
            ui.allocate_new_ui(UiBuilder::new().max_rect(list_rect), |ui| {
                ScrollArea::vertical()
                    .id_salt("room-playlist-list")
                    .auto_shrink([false, false])
                    .max_height(list_rect.height())
                    .min_scrolled_height(list_rect.height())
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        // Small top inset so the first row never touches the
                        // header divider.
                        ui.add_space(12.0);
                        for playlist in &playlists {
                            let picked = selected.contains(&playlist.id);
                            let (row, response) = ui.allocate_exact_size(
                                Vec2::new(list_rect.width(), 38.0),
                                Sense::click(),
                            );
                            let rect = Rect::from_min_max(
                                Pos2::new(row.left() + H_PAD, row.top()),
                                Pos2::new(row.right() - H_PAD, row.bottom()),
                            );
                            if picked {
                                ui.painter().rect_filled(rect, 11.0, Theme::SELECT_FILL);
                            } else if response.hovered() {
                                ui.painter().rect_filled(
                                    rect,
                                    11.0,
                                    Color32::from_rgb(0x13, 0x13, 0x13),
                                );
                            }
                            icons::paint(
                                ui.painter(),
                                Rect::from_center_size(
                                    Pos2::new(rect.left() + 17.0, rect.center().y),
                                    Vec2::splat(15.0),
                                ),
                                if picked {
                                    Icon::CheckCircle
                                } else {
                                    Icon::Circle
                                },
                                if picked {
                                    Theme::ACCENT
                                } else {
                                    Theme::TEXT_TERTIARY
                                },
                                1.2,
                            );
                            let name_galley = widgets::ellipsized(
                                ui,
                                &playlist.name,
                                if picked {
                                    Theme::bold(13.0)
                                } else {
                                    Theme::font(13.0)
                                },
                                Theme::TEXT,
                                rect.right() - 46.0 - (rect.left() + 36.0),
                            );
                            ui.painter().galley(
                                Pos2::new(
                                    rect.left() + 36.0,
                                    rect.center().y - name_galley.size().y * 0.5,
                                ),
                                name_galley,
                                Theme::TEXT,
                            );
                            let count = ui.painter().layout_no_wrap(
                                playlist.track_ids.len().to_string(),
                                Theme::mono(11.5),
                                Theme::TEXT_TERTIARY,
                            );
                            ui.painter().galley(
                                Pos2::new(
                                    rect.right() - 10.0 - count.size().x,
                                    rect.center().y - count.size().y * 0.5,
                                ),
                                count,
                                Theme::TEXT_TERTIARY,
                            );
                            if response.clicked() {
                                if picked {
                                    selected.remove(&playlist.id);
                                } else {
                                    selected.insert(playlist.id);
                                }
                            }
                        }
                    });
            });
        }
        // Bottom divider + button row pinned to the dialog's lower edge: this
        // is the footer, independent of how tall the list ended up being.
        let footer_divider = Rect::from_min_max(
            Pos2::new(win.min.x, divider_y),
            Pos2::new(win.max.x, divider_y + 1.0),
        );
        ui.allocate_rect(footer_divider, Sense::hover());
        ui.painter()
            .rect_filled(footer_divider, 0.0, white_alpha(20));
        ui.allocate_new_ui(
            UiBuilder::new()
                .max_rect(footer_rect)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                split_footer(
                    ui,
                    |ui| {
                        if widgets::capsule_button(ui, "Отмена", None, 36.0, 13.0, None, true)
                            .clicked()
                        {
                            cancel = true;
                        }
                    },
                    |ui| {
                        let enabled = !selected.is_empty();
                        if widgets::capsule_button(
                            ui,
                            "Добавить",
                            Some(Icon::Plus),
                            36.0,
                            13.0,
                            Some(Theme::ACCENT_TINT),
                            enabled,
                        )
                        .clicked()
                            && enabled
                        {
                            apply = true;
                        }
                    },
                );
            },
        );
    });
    app.ui.room_picker = Some(selected.clone());
    if apply {
        let ids: Vec<uuid::Uuid> = selected.iter().copied().collect();
        close_sheet(app);
        app.room_add_playlists(ids);
    } else if cancel {
        close_sheet(app);
    }
}

// ---------------------------------------------------------------------------
// Stream create
// ---------------------------------------------------------------------------

fn stream_create(app: &mut App, ctx: &egui::Context) {
    let mut form = app.ui.stream_form.clone();
    if form.source_id.is_none() {
        form.source_id = app.streams.selected_source_id.clone();
    }
    let sources = app.streams.sources.clone();
    let mut check_server = false;
    let mut start = false;
    let mut cancel = false;
    let mut refresh = false;
    // Same clamped-height handling as room_create: 600 − 458 = 142 px of
    // fixed header/footer chrome must stay visible when the modal shrinks.
    let size = sheet_size(ctx, Vec2::new(560.0, 600.0));
    modal(ctx, "sheet-stream-create", size, |ui| {
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.add_space(H_PAD);
            header_icon(ui, Icon::Radio);
            ui.add_space(12.0);
            sheet_title(ui, "Новая трансляция", None);
        });
        ui.add_space(16.0);
        plain_divider(ui);
        ScrollArea::vertical()
            .id_salt("stream-create-scroll")
            .max_height(458.0_f32.min(size.y - 142.0).max(140.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(H_PAD);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.scope(|ui| {
                        ui.set_width(content_width(560.0));
                        let response = widgets::text_field(
                            ui,
                            &mut form.name,
                            "название стрима",
                            FIELD_HEIGHT,
                            FIELD_FONT,
                            Some(content_width(560.0)),
                        );
                        if app.ui.stream_create_focus {
                            response.request_focus();
                            app.ui.stream_create_focus = false;
                        }
                    });
                });
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(560.0));
                        widgets::field_label(ui, "SoundLink сервер", None);
                        ui.add_space(LABEL_GAP);
                        ui.horizontal(|ui| {
                            ui.scope(|ui| {
                                ui.set_width(466.0);
                                widgets::text_field(
                                    ui,
                                    &mut form.server,
                                    "https://soundlink.example.com",
                                    FIELD_HEIGHT,
                                    FIELD_FONT,
                                    Some(466.0),
                                );
                            });
                            let probe = widgets::icon_circle(
                                ui,
                                Icon::Antenna,
                                34.0,
                                Theme::TEXT,
                                None,
                                true,
                                Some("Проверить сервер"),
                            );
                            if probe.clicked() {
                                check_server = true;
                            }
                        });
                        if form.server_checking {
                            ui.add_space(6.0);
                            widgets::spinner(ui, 8.0, Theme::TEXT);
                        }
                        if let Some(status) = &form.server_status {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(status.text.clone())
                                    .font(Theme::font(11.5))
                                    .color(if status.success {
                                        Theme::SUCCESS
                                    } else {
                                        Theme::DANGER
                                    }),
                            );
                        }
                    });
                });
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(560.0));
                        widgets::field_label(ui, "Источник", None);
                        ui.add_space(LABEL_GAP);
                        widgets::inset_block(ui, 10.0, |ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            if sources.is_empty() {
                                ui.horizontal(|ui| {
                                    let (rect, _) =
                                        ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                                    icons::paint(
                                        ui.painter(),
                                        rect,
                                        Icon::MicMute,
                                        Theme::TEXT_TERTIARY,
                                        1.1,
                                    );
                                    ui.label(
                                        RichText::new("Аудиовходы не найдены — подключите микрофон или виртуальное устройство")
                                            .font(Theme::font(12.0))
                                            .color(Theme::TEXT_TERTIARY),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if widgets::capsule_button(ui, "Обновить", None, 26.0, 11.5, None, true).clicked() {
                                            refresh = true;
                                        }
                                    });
                                });
                            } else {
                                for source in &sources {
                                    let selected = form.source_id.as_deref() == Some(source.id.as_str());
                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), 34.0),
                                        Sense::click(),
                                    );
                                    if selected {
                                        ui.painter().rect_filled(rect, 11.0, Theme::SELECT_FILL);
                                    } else if response.hovered() {
                                        ui.painter().rect_filled(rect, 11.0, white_alpha(14));
                                    }
                                    icons::paint(
                                        ui.painter(),
                                        Rect::from_center_size(
                                            Pos2::new(rect.left() + 17.0, rect.center().y),
                                            Vec2::splat(15.0),
                                        ),
                                        if selected {
                                            Icon::RecordCircle
                                        } else {
                                            Icon::Circle
                                        },
                                        if selected {
                                            Theme::ACCENT
                                        } else {
                                            Theme::TEXT_TERTIARY
                                        },
                                        1.2,
                                    );
                                    let name_galley = widgets::ellipsized(
                                        ui,
                                        &source.name,
                                        if selected {
                                            Theme::bold(13.0)
                                        } else {
                                            Theme::font(13.0)
                                        },
                                        Theme::TEXT,
                                        rect.right() - 46.0 - (rect.left() + 36.0),
                                    );
                                    ui.painter().galley(
                                        Pos2::new(rect.left() + 36.0, rect.center().y - name_galley.size().y * 0.5),
                                        name_galley,
                                        Theme::TEXT,
                                    );
                                    if response.clicked() {
                                        form.source_id = Some(source.id.clone());
                                    }
                                }
                            }
                        });
                    });
                });
                if let Some(error) = &form.error {
                    ui.add_space(20.0);
                    ui.horizontal(|ui| {
                        ui.add_space(H_PAD);
                        ui.vertical(|ui| {
                            ui.set_width(content_width(560.0));
                            widgets::error_label(ui, error);
                        });
                    });
                }
                ui.add_space(H_PAD);
            });
        plain_divider(ui);
        ui.add_space(16.0);
        split_footer(
            ui,
            |ui| {
                if widgets::capsule_button(ui, "Отмена", None, 36.0, 13.0, None, !form.creating)
                    .clicked()
                    && !form.creating
                {
                    cancel = true;
                }
            },
            |ui| {
                let enabled = !form.creating
                    && !form.name.trim().is_empty()
                    && !form.server.trim().is_empty()
                    && form.source_id.is_some();
                let button = widgets::capsule_button(
                    ui,
                    if form.creating {
                        "Запуск…"
                    } else {
                        "Начать эфир"
                    },
                    None,
                    36.0,
                    13.0,
                    Some(Theme::ACCENT_TINT),
                    enabled,
                );
                if button.clicked() && enabled {
                    start = true;
                }
            },
        );
        ui.add_space(16.0);
    });
    app.ui.stream_form = form.clone();
    if refresh {
        app.refresh_audio_sources();
    }
    if check_server {
        app.probe_stream_server();
    }
    if start {
        app.streams.selected_source_id = form.source_id.clone();
        app.start_new_stream();
    } else if cancel {
        close_sheet(app);
    }
}

// ---------------------------------------------------------------------------
// Stream control (broadcaster)
// ---------------------------------------------------------------------------

fn stream_control(app: &mut App, ctx: &egui::Context, stream_id: &str) {
    let saved = app
        .streams
        .saved
        .iter()
        .find(|s| s.id == stream_id)
        .cloned();
    let title = app
        .streams
        .info
        .as_ref()
        .map(|i| i.name.clone())
        .or_else(|| saved.as_ref().map(|s| s.name.clone()))
        .unwrap_or_else(|| "Трансляция".into());
    let share = saved
        .as_ref()
        .map(|s| s.share_url.clone())
        .unwrap_or_default();
    let status_text = if app.streams.is_switching_source {
        "Переключаем аудиоисточник…".to_string()
    } else if !app.streams.is_capturing {
        "Аудиоисточник не запущен".to_string()
    } else if !app.streams.is_broadcasting {
        "Нет соединения с сервером".to_string()
    } else {
        String::new()
    };
    let mut end_stream = false;
    let mut copy_link = false;
    let mut selected_source: Option<String> = None;
    let mut toggle_mute = false;
    let mut toggle_monitor = false;

    // The sheet must be laid out inside the *clamped* modal rect: at the
    // minimum window size (980×620) the nominal 900×640 would spill past the
    // lower edge. sheet_size mirrors the clamp applied inside modal(), so the
    // rect below matches the actual Area rect on screen.
    let control_size = sheet_size(ctx, Vec2::new(900.0, 640.0));
    // Left control column: 400 px at full size, but keep a proportional
    // share when the sheet shrinks so the chat column never collapses.
    let left_width = 400.0_f32.min(control_size.x * 0.45);
    modal(ctx, "sheet-stream-control", control_size, |ui| {
        let sheet_rect = Rect::from_min_size(ui.cursor().min, control_size);
        // Header.
        let header_rect = Rect::from_min_size(sheet_rect.min, Vec2::new(sheet_rect.width(), 72.0));
        let mut header = ui.new_child(
            UiBuilder::new()
                .max_rect(header_rect.shrink2(Vec2::new(H_PAD, 16.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        header.spacing_mut().item_spacing.x = 12.0;
        header_icon(&mut header, Icon::Radio);
        header.vertical(|ui| {
            ui.horizontal(|ui| {
                let available = 330.0;
                ui.scope(|ui| {
                    ui.set_max_width(available);
                    ui.add(
                        egui::Label::new(
                            RichText::new(title.clone())
                                .font(Theme::bold(17.0))
                                .color(Theme::TEXT),
                        )
                        .truncate(),
                    );
                });
                widgets::status_badge(
                    ui,
                    if app.streams.is_broadcasting {
                        "LIVE"
                    } else {
                        "OFFLINE"
                    },
                    if app.streams.is_broadcasting {
                        Theme::SUCCESS
                    } else {
                        Theme::DANGER
                    },
                );
            });
            if !status_text.is_empty() {
                ui.label(
                    RichText::new(status_text.clone())
                        .font(Theme::font(11.5))
                        .color(if app.streams.is_switching_source {
                            Theme::TEXT_SECONDARY
                        } else {
                            Theme::DANGER
                        }),
                );
            }
        });
        header.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::capsule_button(
                ui,
                "Закончить трансляцию",
                Some(Icon::Stop),
                36.0,
                13.0,
                Some(Color32::from_rgba_unmultiplied(0xFF, 0x6B, 0x72, 115)),
                true,
            )
            .clicked()
            {
                end_stream = true;
            }
        });
        // Centered listener pill.
        let pill_rect = Rect::from_center_size(
            Pos2::new(header_rect.center().x, header_rect.center().y),
            Vec2::new(150.0, 32.0),
        );
        ui.painter().rect_filled(pill_rect, 11.0, Theme::FIELD);
        icons::paint(
            ui.painter(),
            Rect::from_center_size(
                Pos2::new(pill_rect.left() + 22.0, pill_rect.center().y),
                Vec2::splat(12.0),
            ),
            Icon::People,
            Theme::ACCENT,
            1.1,
        );
        let listeners_label = ui.painter().layout_no_wrap(
            "СЛУШАЮТ".to_string(),
            Theme::font(10.5),
            Theme::TEXT_SECONDARY,
        );
        ui.painter().galley(
            Pos2::new(
                pill_rect.left() + 32.0,
                pill_rect.center().y - listeners_label.size().y * 0.5,
            ),
            listeners_label,
            Theme::TEXT_SECONDARY,
        );
        let number = ui.painter().layout_no_wrap(
            app.streams.listeners.to_string(),
            Theme::bold(16.0),
            Theme::TEXT,
        );
        ui.painter().galley(
            Pos2::new(
                pill_rect.right() - 14.0 - number.size().x,
                pill_rect.center().y - number.size().y * 0.5,
            ),
            number,
            Theme::TEXT,
        );
        ui.painter().rect_filled(
            Rect::from_min_size(
                Pos2::new(sheet_rect.left(), header_rect.bottom()),
                Vec2::new(sheet_rect.width(), 1.0),
            ),
            0.0,
            white_alpha(20),
        );

        // Body: left column + chat.
        let body_rect = Rect::from_min_size(
            Pos2::new(sheet_rect.left(), header_rect.bottom() + 1.0),
            Vec2::new(sheet_rect.width(), sheet_rect.height() - 73.0),
        );
        let left_rect =
            Rect::from_min_size(body_rect.min, Vec2::new(left_width, body_rect.height()));
        let mut left_ui = ui.new_child(UiBuilder::new().max_rect(left_rect));
        ScrollArea::vertical()
            .id_salt("stream-control-left")
            .auto_shrink([false, false])
            .show(&mut left_ui, |ui| {
                ui.add_space(H_PAD);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(left_width));
                        widgets::field_label(ui, "Поделиться", None);
                        ui.add_space(LABEL_GAP);
                        ui.horizontal(|ui| {
                            // Field + copy button fill the column exactly
                            // (304 px of the 348 px column at full size).
                            let field_width =
                                (ui.available_width() - 36.0 - ui.spacing().item_spacing.x)
                                    .max(140.0);
                            let (rect, _) = ui
                                .allocate_exact_size(Vec2::new(field_width, 44.0), Sense::hover());
                            ui.painter().rect_filled(rect, 11.0, Theme::FIELD);
                            let galley = ui.painter().layout(
                                crate::util::chunk_text(&share, 44),
                                Theme::mono(11.5),
                                Theme::TEXT,
                                rect.width() - 24.0,
                            );
                            ui.painter().galley(
                                Pos2::new(
                                    rect.left() + 12.0,
                                    rect.center().y - galley.size().y * 0.5,
                                ),
                                galley,
                                Theme::TEXT,
                            );
                            if widgets::icon_circle(
                                ui,
                                Icon::Copy,
                                36.0,
                                Theme::TEXT,
                                None,
                                true,
                                Some("Скопировать ссылку"),
                            )
                            .clicked()
                            {
                                copy_link = true;
                            }
                        });
                    });
                });
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(left_width));
                        widgets::field_label(ui, "Источник", None);
                        ui.add_space(LABEL_GAP);
                        widgets::inset_block(ui, 8.0, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            if app.streams.sources.is_empty() {
                                let (rect, _) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 34.0),
                                    Sense::hover(),
                                );
                                ui.painter().text(
                                    rect.left_center() + Vec2::new(0.0, 0.0),
                                    Align2::LEFT_CENTER,
                                    "Нет доступных аудиовходов",
                                    Theme::font(12.0),
                                    Theme::TEXT_TERTIARY,
                                );
                            } else {
                                for source in &app.streams.sources {
                                    let selected = app.streams.selected_source_id.as_deref()
                                        == Some(source.id.as_str());
                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), 34.0),
                                        Sense::click(),
                                    );
                                    if selected {
                                        ui.painter().rect_filled(rect, 11.0, Theme::SELECT_FILL);
                                    } else if response.hovered() {
                                        ui.painter().rect_filled(rect, 11.0, white_alpha(14));
                                    }
                                    icons::paint(
                                        ui.painter(),
                                        Rect::from_center_size(
                                            Pos2::new(rect.left() + 17.0, rect.center().y),
                                            Vec2::splat(15.0),
                                        ),
                                        if selected {
                                            Icon::RecordCircle
                                        } else {
                                            Icon::Circle
                                        },
                                        if selected {
                                            Theme::ACCENT
                                        } else {
                                            Theme::TEXT_TERTIARY
                                        },
                                        1.2,
                                    );
                                    let name_galley = widgets::ellipsized(
                                        ui,
                                        &source.name,
                                        if selected {
                                            Theme::bold(13.0)
                                        } else {
                                            Theme::font(13.0)
                                        },
                                        Theme::TEXT,
                                        rect.right()
                                            - if selected { 90.0 } else { 20.0 }
                                            - (rect.left() + 36.0),
                                    );
                                    ui.painter().galley(
                                        Pos2::new(
                                            rect.left() + 36.0,
                                            rect.center().y - name_galley.size().y * 0.5,
                                        ),
                                        name_galley,
                                        Theme::TEXT,
                                    );
                                    if selected {
                                        let label = ui.painter().layout_no_wrap(
                                            "в эфире".to_string(),
                                            Theme::font(10.5),
                                            Theme::ACCENT,
                                        );
                                        ui.painter().galley(
                                            Pos2::new(
                                                rect.right() - 10.0 - label.size().x,
                                                rect.center().y - label.size().y * 0.5,
                                            ),
                                            label,
                                            Theme::ACCENT,
                                        );
                                    }
                                    if response.clicked() {
                                        selected_source = Some(source.id.clone());
                                    }
                                }
                            }
                        });
                    });
                });
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    ui.vertical(|ui| {
                        ui.set_width(content_width(left_width));
                        widgets::field_label(ui, "Индикаторы", None);
                        ui.add_space(LABEL_GAP);
                        widgets::inset_block(ui, 14.0, |ui| {
                            ui.spacing_mut().item_spacing.y = 12.0;
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Звук")
                                        .font(Theme::bold(12.0))
                                        .color(Theme::TEXT_SECONDARY),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let (text, color) = if app.streams.is_switching_source {
                                        ("…".to_string(), Theme::TEXT_SECONDARY)
                                    } else if !app.streams.is_capturing {
                                        ("НЕТ СИГНАЛА".to_string(), Theme::DANGER)
                                    } else if app.streams.is_muted {
                                        ("MUTE".to_string(), Theme::DANGER)
                                    } else {
                                        (
                                            format!("{}%", (app.streams.level * 100.0) as i32),
                                            Theme::TEXT_TERTIARY,
                                        )
                                    };
                                    ui.label(
                                        RichText::new(text).font(Theme::mono(10.5)).color(color),
                                    );
                                });
                            });
                            let (bar_rect, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 7.0),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(bar_rect, 3.5, Theme::SLIDER_TRACK);
                            let fraction = if app.streams.is_muted {
                                0.0
                            } else {
                                app.streams.level as f32
                            };
                            let filled = Rect::from_min_size(
                                bar_rect.min,
                                Vec2::new(
                                    (bar_rect.width() * fraction).max(2.0),
                                    bar_rect.height(),
                                ),
                            );
                            let mut mesh = egui::Mesh::default();
                            let idx = mesh.vertices.len() as u32;
                            mesh.colored_vertex(filled.left_top(), Theme::SUCCESS);
                            mesh.colored_vertex(filled.right_top(), Theme::ACCENT);
                            mesh.colored_vertex(filled.right_bottom(), Theme::ACCENT);
                            mesh.colored_vertex(filled.left_bottom(), Theme::SUCCESS);
                            mesh.add_triangle(idx, idx + 1, idx + 2);
                            mesh.add_triangle(idx, idx + 2, idx + 3);
                            ui.painter().add(egui::Shape::mesh(mesh));
                            ui.horizontal(|ui| {
                                let (dot, _) =
                                    ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
                                ui.painter().circle_filled(
                                    dot.center(),
                                    4.0,
                                    if app.streams.is_broadcasting {
                                        Theme::SUCCESS
                                    } else {
                                        Theme::DANGER
                                    },
                                );
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(if app.streams.is_broadcasting {
                                            "Подключено к серверу"
                                        } else {
                                            "Нет соединения"
                                        })
                                        .font(Theme::bold(12.0))
                                        .color(Theme::TEXT),
                                    );
                                    ui.label(
                                        RichText::new(if app.streams.is_broadcasting {
                                            format!("{} кбит/с", app.streams.bitrate_kbps)
                                        } else {
                                            "переподключаемся…".to_string()
                                        })
                                        .font(Theme::mono(10.5))
                                        .color(Theme::TEXT_TERTIARY),
                                    );
                                });
                            });
                            // В12: capped uplink queue drops ADTS frames — surface
                            // the loss so a degraded broadcast is visible.
                            if app.streams.frames_dropped > 0 {
                                ui.label(
                                    RichText::new(format!(
                                        "потери кадров: {}",
                                        app.streams.frames_dropped
                                    ))
                                    .font(Theme::mono(10.5))
                                    .color(Theme::DANGER),
                                );
                            }
                        });
                    });
                });
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.add_space(H_PAD);
                    let mute_label = if app.streams.is_muted {
                        "Со звуком"
                    } else {
                        "Без звука"
                    };
                    if widgets::capsule_button(
                        ui,
                        mute_label,
                        Some(if app.streams.is_muted {
                            Icon::MicMute
                        } else {
                            Icon::Mic
                        }),
                        36.0,
                        13.0,
                        if app.streams.is_muted {
                            Some(Color32::from_rgba_unmultiplied(0xFF, 0x6B, 0x72, 90))
                        } else {
                            None
                        },
                        true,
                    )
                    .clicked()
                    {
                        toggle_mute = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(H_PAD);
                        let enabled = app.streams.is_capturing;
                        if widgets::capsule_button(
                            ui,
                            if app.streams.is_monitoring {
                                "Остановить проверку"
                            } else {
                                "Проверить звук"
                            },
                            Some(Icon::Speaker),
                            36.0,
                            13.0,
                            if app.streams.is_monitoring {
                                Some(Theme::ACCENT_TINT)
                            } else {
                                None
                            },
                            enabled,
                        )
                        .clicked()
                            && enabled
                        {
                            toggle_monitor = true;
                        }
                    });
                });
                ui.add_space(H_PAD);
            });

        // Divider between columns.
        let divider_x = left_rect.right();
        ui.painter().rect_filled(
            Rect::from_min_size(
                Pos2::new(divider_x, body_rect.top()),
                Vec2::new(1.0, body_rect.height()),
            ),
            0.0,
            white_alpha(20),
        );

        // Chat column.
        let chat_rect = Rect::from_min_max(
            Pos2::new(divider_x + 1.0, body_rect.top()),
            Pos2::new(sheet_rect.right(), body_rect.bottom()),
        );
        let mut chat_ui = ui.new_child(UiBuilder::new().max_rect(chat_rect));
        let header_height = 44.0;
        let mut chat_header = chat_ui.new_child(
            UiBuilder::new()
                .max_rect(Rect::from_min_size(
                    chat_rect.min,
                    Vec2::new(chat_rect.width(), header_height),
                ))
                .layout(Layout::left_to_right(Align::Center)),
        );
        chat_header.add_space(18.0);
        let (icon_rect, _) = chat_header.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
        icons::paint(
            chat_header.painter(),
            icon_rect,
            Icon::Bubble,
            Theme::ACCENT,
            1.1,
        );
        chat_header.label(
            RichText::new("Чат".to_uppercase())
                .font(Theme::font(10.5))
                .color(Theme::TEXT_TERTIARY),
        );
        let chat_body = Rect::from_min_max(
            Pos2::new(chat_rect.left() + 10.0, chat_rect.top() + header_height),
            Pos2::new(chat_rect.right() - 10.0, chat_rect.bottom()),
        );
        let mut chat_body_ui = chat_ui.new_child(UiBuilder::new().max_rect(chat_body));
        super::content::chat_panel(app, &mut chat_body_ui, chat_body, true);
    });

    if copy_link {
        app.copy_stream_invite(ctx);
        app.show_toast("Ссылка на трансляцию скопирована", false);
    }
    if let Some(source) = selected_source {
        app.change_capture_source(source);
    }
    if toggle_mute {
        app.toggle_stream_mute();
    }
    if toggle_monitor {
        app.toggle_stream_monitoring();
    }
    if end_stream {
        app.stop_broadcast(None);
    }
}

// ---------------------------------------------------------------------------
// Rename playlist
// ---------------------------------------------------------------------------

fn rename_playlist(app: &mut App, ctx: &egui::Context, id: uuid::Uuid) {
    let Some((_, mut name)) = app.ui.rename.clone() else {
        close_sheet(app);
        return;
    };
    let mut save = false;
    let mut cancel = false;
    modal(ctx, "sheet-rename", Vec2::new(420.0, 260.0), |ui| {
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.add_space(H_PAD);
            header_icon(ui, Icon::Pencil);
            ui.add_space(12.0);
            sheet_title(ui, "Переименовать плейлист", None);
        });
        ui.add_space(16.0);
        plain_divider(ui);
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.add_space(H_PAD);
            let response = widgets::text_field(
                ui,
                &mut name,
                "Название",
                FIELD_HEIGHT,
                FIELD_FONT,
                Some(content_width(420.0)),
            );
            if app.ui.rename_focus {
                response.request_focus();
                app.ui.rename_focus = false;
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                save = true;
            }
        });
        ui.add_space(26.0);
        plain_divider(ui);
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(H_PAD);
                if widgets::capsule_button(
                    ui,
                    "Сохранить",
                    None,
                    36.0,
                    13.0,
                    Some(Theme::ACCENT_TINT),
                    true,
                )
                .clicked()
                {
                    save = true;
                }
                if widgets::capsule_button(ui, "Отмена", None, 36.0, 13.0, None, true).clicked()
                {
                    cancel = true;
                }
            });
        });
        ui.add_space(16.0);
    });
    app.ui.rename = Some((id, name.clone()));
    if save {
        app.rename_playlist(id, &name);
        close_sheet(app);
    } else if cancel {
        close_sheet(app);
    }
}

// ---------------------------------------------------------------------------
// Confirm: clear the room queue
// ---------------------------------------------------------------------------

fn confirm_clear_queue(app: &mut App, ctx: &egui::Context) {
    let listeners = app.rooms.listeners;
    let count = app
        .rooms
        .snapshot
        .as_ref()
        .map(|s| s.queue.len())
        .unwrap_or(0);
    let mut confirm = false;
    let mut cancel = false;
    // Content-sized: header + divider + footer with even padding — a taller
    // min-height only leaves dead space under the buttons.
    modal(ctx, "sheet-confirm-queue", Vec2::new(440.0, 150.0), |ui| {
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.add_space(H_PAD);
            header_icon(ui, Icon::Trash);
            ui.add_space(12.0);
            sheet_title(
                ui,
                "Очистить очередь",
                Some(format!(
                    "С сервера будут удалены все треки комнаты ({count}){}. Действие нельзя отменить.",
                    if listeners > 0 {
                        format!(", их слушают: {listeners}")
                    } else {
                        String::new()
                    }
                )),
            );
        });
        ui.add_space(14.0);
        plain_divider(ui);
        ui.add_space(14.0);
        split_footer(
            ui,
            |ui| {
                if widgets::capsule_button(ui, "Отмена", None, 36.0, 13.0, None, true).clicked()
                {
                    cancel = true;
                }
            },
            |ui| {
                if widgets::capsule_button(
                    ui,
                    "Очистить",
                    Some(Icon::Trash),
                    36.0,
                    13.0,
                    Some(Color32::from_rgba_unmultiplied(0xFF, 0x6B, 0x72, 115)),
                    true,
                )
                .clicked()
                {
                    confirm = true;
                }
            },
        );
        ui.add_space(14.0);
    });
    if confirm {
        app.room_clear_queue();
        close_sheet(app);
    } else if cancel {
        close_sheet(app);
    }
}
