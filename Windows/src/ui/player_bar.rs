//! Floating player bar: now playing, transport controls, progress and volume.

use egui::{Align, Color32, Layout, Pos2, Rect, Sense, Ui, UiBuilder, Vec2};

use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets::{self, white_alpha};
use crate::app::{App, PlaybackMode};
use crate::util::TimeFormat;

pub const HEIGHT: f32 = 88.0;
pub const BOTTOM_MARGIN: f32 = 12.0;
pub const OVERLAY_HEIGHT: f32 = HEIGHT + BOTTOM_MARGIN;

pub fn draw(app: &mut App, ui: &mut Ui, rect: Rect) {
    widgets::draw_panel(ui.painter(), rect, 28.0);
    let content = Rect::from_min_max(
        Pos2::new(rect.left() + 22.0, rect.top()),
        Pos2::new(rect.right() - 22.0, rect.bottom()),
    );
    let left_rect = Rect::from_min_size(
        Pos2::new(content.left(), rect.top()),
        Vec2::new(330.0, rect.height()),
    );
    let right_rect = Rect::from_min_size(
        Pos2::new(content.right() - 140.0, rect.top()),
        Vec2::new(140.0, rect.height()),
    );
    let center_rect = Rect::from_min_max(
        Pos2::new(left_rect.right() + 18.0, rect.top()),
        Pos2::new(right_rect.left() - 18.0, rect.bottom()),
    );

    now_playing(app, ui, left_rect);
    center_controls(app, ui, center_rect);
    volume(app, ui, right_rect);
}

fn now_playing(app: &mut App, ui: &mut Ui, rect: Rect) {
    let live_listening =
        app.streams.listening_id.is_some() && app.playback.mode == PlaybackMode::Live;
    if let Some(track) = app.playback.current.clone() {
        let art_rect = Rect::from_min_size(
            Pos2::new(rect.left(), rect.center().y - 25.0),
            Vec2::splat(50.0),
        );
        widgets::artwork_into(ui, app, &track, art_rect, 8.0);
        let text_left = art_rect.right() + 12.0;
        let text_width = (rect.right() - text_left).max(30.0);
        let title = widgets::ellipsized(
            ui,
            &track.display_title(),
            Theme::font(13.0),
            Theme::TEXT,
            text_width,
        );
        ui.painter().galley(
            Pos2::new(text_left, rect.center().y - 17.0),
            title,
            Theme::TEXT,
        );
        let meta_y = rect.center().y + 2.0;
        let artist = widgets::ellipsized(
            ui,
            &track.display_artist(),
            Theme::font(12.0),
            Theme::TEXT_SECONDARY,
            text_width,
        );
        ui.painter().galley(
            Pos2::new(text_left, meta_y),
            artist.clone(),
            Theme::TEXT_SECONDARY,
        );
        let suffix = if live_listening {
            Some(("LIVE".to_string(), Theme::ACCENT))
        } else {
            track
                .source_label()
                .map(|label| (label, Theme::ACCENT_DEEP))
        };
        if let Some((label, color)) = suffix {
            let x = text_left + artist.size().x + 8.0;
            if x < rect.right() - 20.0 {
                let galley =
                    widgets::ellipsized(ui, &label, Theme::font(12.0), color, rect.right() - x);
                ui.painter().galley(Pos2::new(x, meta_y), galley, color);
            }
        }
    } else {
        let art_rect = Rect::from_min_size(
            Pos2::new(rect.left(), rect.center().y - 25.0),
            Vec2::splat(50.0),
        );
        ui.painter().rect_filled(art_rect, 10.0, white_alpha(18));
        icons::paint(
            ui.painter(),
            art_rect.shrink(16.0),
            Icon::MusicNote,
            Theme::TEXT_TERTIARY,
            1.2,
        );
        let text_left = art_rect.right() + 12.0;
        ui.painter().text(
            Pos2::new(text_left, rect.center().y - 12.0),
            egui::Align2::LEFT_CENTER,
            "Ничего не играет",
            Theme::font(13.0),
            Theme::TEXT_SECONDARY,
        );
        ui.painter().text(
            Pos2::new(text_left, rect.center().y + 9.0),
            egui::Align2::LEFT_CENTER,
            "Выберите трек из библиотеки",
            Theme::font(12.0),
            Theme::TEXT_TERTIARY,
        );
    }
}

fn center_controls(app: &mut App, ui: &mut Ui, rect: Rect) {
    let live_listening =
        app.streams.listening_id.is_some() && app.playback.mode == PlaybackMode::Live;
    if live_listening {
        return;
    }
    let room_locked = app.rooms.active_id.is_some() && !app.rooms.can_control();
    // In a room the transport belongs to everyone and the icons already say
    // what they do — hover hints on prev/play/next/repeat/mute are dropped.
    let in_room = app.rooms.active_id.is_some();
    let width = rect.width().min(520.0).max(120.0);
    let cx = rect.center().x;

    if room_locked {
        let progress_rect =
            Rect::from_center_size(Pos2::new(cx, rect.center().y), Vec2::new(width, 24.0));
        locked_progress(app, ui, progress_rect);
        return;
    }

    // Transport row: fixed 44 px height, ~10 px from the top edge.
    let controls_rect = Rect::from_min_size(
        Pos2::new(cx - width * 0.5, rect.top() + 9.0),
        Vec2::new(width, 44.0),
    );
    let mut controls = ui.new_child(
        UiBuilder::new()
            .max_rect(controls_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    controls.spacing_mut().item_spacing.x = 16.0;
    let has_track = app.playback.current.is_some();
    let can_next = has_track && !app.playback.queue.is_empty();
    let cluster_width = 36.0 + 16.0 + 44.0 + 16.0 + 36.0 + 16.0 + 34.0;
    controls.add_space(((width - cluster_width) * 0.5).max(0.0));

    let prev = widgets::bare_icon(
        &mut controls,
        Icon::Previous,
        36.0,
        if has_track {
            Theme::TEXT
        } else {
            Theme::TEXT_TERTIARY
        },
        has_track,
        if in_room {
            None
        } else {
            Some("Предыдущий")
        },
    );
    if prev.clicked() {
        app.previous_track();
    }
    let (play_rect, play_response) =
        controls.allocate_exact_size(Vec2::splat(44.0), Sense::click());
    controls
        .painter()
        .circle_filled(play_rect.center(), 22.0, Theme::ACCENT_DEEP);
    if app.playback.loading {
        let time = controls.ctx().input(|i| i.time);
        widgets::spinner_at(
            controls.painter(),
            play_rect.center(),
            8.0,
            Color32::WHITE,
            time,
        );
    } else {
        icons::paint(
            controls.painter(),
            play_rect.shrink(13.0),
            if app.playback.playing {
                Icon::Pause
            } else {
                Icon::Play
            },
            Color32::WHITE,
            1.6,
        );
    }
    if play_response.clicked() {
        app.toggle_play_pause();
    }
    if !in_room {
        play_response.on_hover_text(if app.playback.playing {
            "Пауза"
        } else {
            "Воспроизвести"
        });
    }

    let next = widgets::bare_icon(
        &mut controls,
        Icon::Next,
        36.0,
        if can_next {
            Theme::TEXT
        } else {
            Theme::TEXT_TERTIARY
        },
        can_next,
        if in_room {
            None
        } else {
            Some("Следующий")
        },
    );
    if next.clicked() {
        app.next_track();
    }
    let repeat = widgets::bare_icon(
        &mut controls,
        Icon::Repeat,
        34.0,
        if app.playback.repeat {
            Theme::ACCENT_DEEP
        } else {
            Theme::TEXT_SECONDARY
        },
        true,
        if in_room {
            None
        } else if app.playback.repeat {
            Some("Повтор текущего трека включён")
        } else {
            Some("Повторять текущий трек")
        },
    );
    if repeat.clicked() {
        app.toggle_repeat();
    }

    let progress_rect = Rect::from_min_size(
        Pos2::new(cx - width * 0.5, rect.top() + 58.0),
        Vec2::new(width, 20.0),
    );
    progress_row(app, ui, progress_rect);
}

fn progress_row(app: &mut App, ui: &mut Ui, rect: Rect) {
    let duration = app.player_snapshot.duration.max(
        app.playback
            .current
            .as_ref()
            .and_then(|t| t.duration)
            .unwrap_or(0.0),
    );
    let position = app.playback.scrub.unwrap_or(app.player_snapshot.position);
    let enabled = app.playback.current.is_some() && duration > 0.0;

    let left_rect = Rect::from_min_size(rect.min, Vec2::new(40.0, rect.height()));
    let slider_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 48.0, rect.center().y - 9.0),
        Vec2::new((rect.width() - 96.0).max(40.0), 18.0),
    );
    let right_rect = Rect::from_min_size(
        Pos2::new(rect.right() - 40.0, rect.top()),
        Vec2::new(40.0, rect.height()),
    );

    let left = ui.painter().layout_no_wrap(
        TimeFormat::clock(position),
        Theme::mono(11.0),
        Theme::TEXT_TERTIARY,
    );
    ui.painter().galley(
        Pos2::new(
            left_rect.right() - left.size().x,
            left_rect.center().y - left.size().y * 0.5,
        ),
        left,
        Theme::TEXT_TERTIARY,
    );

    let mut slider_ui = ui.new_child(UiBuilder::new().max_rect(slider_rect));
    let (response, requested) = widgets::slider(
        &mut slider_ui,
        egui::Id::new("player-progress"),
        position,
        duration.max(0.01),
        slider_rect.width(),
        enabled,
    );
    let mut commit = None;
    if let Some(value) = requested {
        if response.dragged() {
            app.playback.scrub = Some(value);
        } else if response.clicked() {
            commit = Some(value);
        }
    }
    if response.drag_stopped() {
        commit = app.playback.scrub.take();
    }
    if let Some(value) = commit {
        app.playback.scrub = None;
        app.seek_to(value);
    }

    let total = ui.painter().layout_no_wrap(
        TimeFormat::clock(duration),
        Theme::mono(11.0),
        Theme::TEXT_TERTIARY,
    );
    ui.painter().galley(
        Pos2::new(
            right_rect.left(),
            right_rect.center().y - total.size().y * 0.5,
        ),
        total,
        Theme::TEXT_TERTIARY,
    );
}

fn locked_progress(app: &mut App, ui: &mut Ui, rect: Rect) {
    let duration = app.player_snapshot.duration;
    let position = app.player_snapshot.position;
    let left_rect = Rect::from_min_size(rect.min, Vec2::new(40.0, rect.height()));
    let bar_rect = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.center().y),
        Vec2::new((rect.width() - 96.0).max(40.0), 4.0),
    );
    let right_rect = Rect::from_min_size(
        Pos2::new(rect.right() - 40.0, rect.top()),
        Vec2::new(40.0, rect.height()),
    );
    let left = ui.painter().layout_no_wrap(
        TimeFormat::clock(position),
        Theme::mono(11.0),
        Theme::TEXT_TERTIARY,
    );
    ui.painter().galley(
        Pos2::new(
            left_rect.right() - left.size().x,
            left_rect.center().y - left.size().y * 0.5,
        ),
        left,
        Theme::TEXT_TERTIARY,
    );
    ui.painter().rect_filled(bar_rect, 2.0, white_alpha(32));
    let fraction = if duration > 0.0 {
        (position / duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    ui.painter().rect_filled(
        Rect::from_min_size(
            bar_rect.min,
            Vec2::new(bar_rect.width() * fraction, bar_rect.height()),
        ),
        2.0,
        Theme::ACCENT_DEEP,
    );
    let right = ui.painter().layout_no_wrap(
        TimeFormat::clock(duration),
        Theme::mono(11.0),
        Theme::TEXT_TERTIARY,
    );
    ui.painter().galley(
        Pos2::new(
            right_rect.left(),
            right_rect.center().y - right.size().y * 0.5,
        ),
        right,
        Theme::TEXT_TERTIARY,
    );
}

fn volume(app: &mut App, ui: &mut Ui, rect: Rect) {
    // Same rule as the transport: no hover hints while a room is open.
    let in_room = app.rooms.active_id.is_some();
    let total = 30.0 + 7.0 + 95.0;
    let start_x = rect.right() - total;
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_size(
                Pos2::new(start_x, rect.top()),
                Vec2::new(total, rect.height()),
            ))
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 7.0;
    let muted = app.volume <= 0.001;
    let icon = if muted {
        Icon::SpeakerMute
    } else if app.volume < 0.5 {
        Icon::SpeakerLow
    } else {
        Icon::Speaker
    };
    let mute = widgets::bare_icon(
        &mut child,
        icon,
        30.0,
        if muted {
            Theme::TEXT_TERTIARY
        } else {
            Theme::TEXT
        },
        true,
        if in_room {
            None
        } else if muted {
            Some("Включить звук")
        } else {
            Some("Выключить звук")
        },
    );
    if mute.clicked() {
        app.toggle_mute();
    }
    let (_, value) = widgets::slider(
        &mut child,
        egui::Id::new("player-volume"),
        app.volume,
        1.0,
        95.0,
        true,
    );
    if let Some(value) = value {
        app.set_volume(value);
    }
}
