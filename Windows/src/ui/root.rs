//! Window layout: top bar, sidebar, content, floating player bar, drag ghost,
//! toast and modal sheets.

use egui::{
    Align2, Color32, Frame, Id, Margin, Order, Pos2, Rect, RichText, Sense, UiBuilder, Vec2,
};

use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets;
use super::{content, player_bar, sheets, sidebar, top_bar};
use crate::app::{App, DragPayload};

pub fn draw(app: &mut App, ctx: &egui::Context) {
    egui::CentralPanel::default()
        .frame(Frame::none().fill(Theme::BG))
        .show(ctx, |ui| {
            let screen = ui.max_rect();
            // Top bar.
            let top_rect = Rect::from_min_size(screen.min, Vec2::new(screen.width(), 64.0));
            let mut top_ui = ui.new_child(UiBuilder::new().max_rect(top_rect));
            top_bar::draw(app, &mut top_ui);

            let body_top = top_rect.bottom();
            let body = Rect::from_min_max(
                Pos2::new(screen.left(), body_top),
                Pos2::new(screen.right(), screen.bottom()),
            );

            // Sidebar panel.
            let sidebar_rect = Rect::from_min_max(
                Pos2::new(body.left() + 12.0, body.top() + 2.0),
                Pos2::new(
                    body.left() + 12.0 + 232.0,
                    (body.bottom() - 110.0).max(body.top() + 40.0),
                ),
            );
            widgets::draw_panel(ui.painter(), sidebar_rect, 24.0);
            sidebar::draw(app, ui, sidebar_rect);

            // Content. The floating player bar always overlays the bottom of
            // the window, so the content area (and its track list) must stop
            // at its top edge instead of spilling past the lower border.
            let content_bottom =
                (screen.bottom() - player_bar::OVERLAY_HEIGHT).max(body.top() + 80.0);
            let content_rect = Rect::from_min_max(
                Pos2::new(sidebar_rect.right() + 12.0, body.top() + 2.0),
                Pos2::new(screen.right() - 12.0, content_bottom),
            );
            content::draw(app, ui, content_rect);

            // Floating player bar.
            let player_rect = Rect::from_min_size(
                Pos2::new(
                    screen.left() + 12.0,
                    screen.bottom() - player_bar::BOTTOM_MARGIN - player_bar::HEIGHT,
                ),
                Vec2::new(screen.width() - 24.0, player_bar::HEIGHT),
            );
            player_bar::draw(app, ui, player_rect);

            if app.ui.drag.is_some() {
                drag_ghost(app, ctx);
            }
            if app.toast.is_some() {
                toast(app, ctx);
            }
            sheets::draw(app, ctx);
        });
}

fn drag_ghost(app: &App, ctx: &egui::Context) {
    let Some(payload) = &app.ui.drag else {
        return;
    };
    let label = match payload {
        DragPayload::Tracks(ids) => {
            format!(
                "{} {}",
                ids.len(),
                crate::util::tracks_word(ids.len() as i64)
            )
        }
        DragPayload::Playlist(_) => "Переместить плейлист".to_string(),
    };
    let pointer = ctx.pointer_latest_pos().unwrap_or(Pos2::ZERO);
    egui::Area::new(Id::new("drag-ghost"))
        .order(Order::Tooltip)
        .fixed_pos(pointer + Vec2::new(14.0, 12.0))
        .show(ctx, |ui| {
            Frame::none()
                .fill(Color32::from_rgba_unmultiplied(0x2A, 0x28, 0x30, 245))
                .rounding(14.0)
                .inner_margin(Margin::symmetric(12.0, 7.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                        icons::paint(ui.painter(), rect, Icon::MusicList, Theme::ACCENT, 1.1);
                        ui.label(
                            RichText::new(label)
                                .font(Theme::font(12.0))
                                .color(Theme::TEXT),
                        );
                    });
                });
        });
}

fn toast(app: &mut App, ctx: &egui::Context) {
    let Some(toast) = app.toast.clone() else {
        return;
    };
    let elapsed = toast.created.elapsed().as_secs_f32();
    let duration = toast.duration.as_secs_f32();
    let alpha = if duration - elapsed < 0.35 {
        ((duration - elapsed) / 0.35).clamp(0.0, 1.0)
    } else {
        1.0
    };
    egui::Area::new(Id::new("toast"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 72.0))
        .show(ctx, |ui| {
            let fill = if toast.is_error {
                Color32::from_rgba_unmultiplied(0x6B, 0x28, 0x2C, (225.0 * alpha) as u8)
            } else {
                Color32::from_rgba_unmultiplied(0x33, 0x28, 0x58, (225.0 * alpha) as u8)
            };
            Frame::none()
                .fill(fill)
                .rounding(19.0)
                .inner_margin(Margin::symmetric(16.0, 11.0))
                .show(ui, |ui| {
                    ui.set_max_width(540.0);
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                        icons::paint(
                            ui.painter(),
                            rect,
                            if toast.is_error {
                                Icon::Exclamation
                            } else {
                                Icon::CheckCircle
                            },
                            if toast.is_error {
                                Theme::DANGER
                            } else {
                                Theme::SUCCESS
                            },
                            1.2,
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(&toast.text)
                                    .font(Theme::font(13.0))
                                    .color(Theme::TEXT),
                            )
                            .wrap(),
                        );
                    });
                });
        });
}
