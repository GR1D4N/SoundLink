//! Reusable widgets reproducing the SwiftUI look with plain egui painting.
//! Liquid-glass surfaces become solid dark-grey panels, as requested for the
//! Windows client.

use egui::{
    Align, Color32, FontId, Frame, Id, Layout, Margin, Pos2, Rect, Response, RichText, Rounding,
    Sense, Shape, Stroke, TextEdit, Ui, UiBuilder, Vec2,
};

use super::icons::{self, Icon};
use super::theme::Theme;
use crate::app::App;
use crate::model::Track;

pub fn white_alpha(alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(255, 255, 255, alpha)
}

pub fn clear_text_focus(ctx: &egui::Context) {
    ctx.memory_mut(|memory| {
        memory.surrender_focus(Id::new("search-input"));
        memory.surrender_focus(Id::new("link-input"));
        memory.surrender_focus(Id::new("room-add-input"));
        memory.surrender_focus(Id::new("stream-chat-input"));
        memory.surrender_focus(Id::new("stream-nick"));
    });
}

pub fn draw_panel(painter: &egui::Painter, rect: Rect, radius: f32) {
    painter.rect_filled(rect, Rounding::same(radius), Theme::PANEL);
}

pub fn spinner_at(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32, time: f64) {
    let start = (time as f32) * 5.0;
    let points: Vec<Pos2> = (0..20)
        .map(|i| {
            let angle = start + i as f32 / 20.0 * std::f32::consts::TAU;
            center + Vec2::new(angle.cos(), angle.sin()) * radius
        })
        .collect();
    painter.add(Shape::line(
        points,
        Stroke::new((radius * 0.22).max(1.2), color),
    ));
}

pub fn spinner(ui: &mut Ui, radius: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(radius * 2.0), Sense::hover());
    let time = ui.ctx().input(|i| i.time) as f32;
    let center = rect.center();
    let start = time * 5.0;
    let points: Vec<Pos2> = (0..20)
        .map(|i| {
            let angle = start + i as f32 / 20.0 * std::f32::consts::TAU;
            center + Vec2::new(angle.cos(), angle.sin()) * radius
        })
        .collect();
    ui.painter().add(Shape::line(
        points,
        Stroke::new((radius * 0.22).max(1.2), color),
    ));
}

/// Circle icon button with an optional tint.
pub fn icon_circle(
    ui: &mut Ui,
    icon: Icon,
    diameter: f32,
    icon_color: Color32,
    tint: Option<Color32>,
    interactive: bool,
    tooltip: Option<&str>,
) -> Response {
    let sense = if interactive {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(diameter), sense);
    let hovered = response.hovered();
    let fill = tint.unwrap_or_else(|| {
        if hovered {
            white_alpha(30)
        } else {
            white_alpha(18)
        }
    });
    ui.painter()
        .circle_filled(rect.center(), diameter * 0.5, fill);
    icons::paint(
        ui.painter(),
        rect.shrink(diameter * 0.26),
        icon,
        icon_color,
        (diameter * 0.085).max(1.2),
    );
    if let Some(tooltip) = tooltip {
        response.clone().on_hover_text(tooltip);
    }
    response
}

/// Circular neutral icon button used in the player bar and headers.
pub fn plain_icon(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    tooltip: Option<&str>,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, 6.0, white_alpha(18));
    }
    icons::paint(
        ui.painter(),
        rect.shrink(size * 0.22),
        icon,
        color,
        (size * 0.07).max(1.1),
    );
    if let Some(tooltip) = tooltip {
        response.clone().on_hover_text(tooltip);
    }
    response
}

/// Icon button with no background plate: the glyph is rendered directly.
/// Hovering only brightens the symbol.
pub fn bare_icon(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    interactive: bool,
    tooltip: Option<&str>,
) -> Response {
    let sense = if interactive {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), sense);
    let paint_color = if interactive && response.hovered() {
        Theme::TEXT
    } else {
        color
    };
    icons::paint(
        ui.painter(),
        rect.shrink(size * 0.22),
        icon,
        paint_color,
        (size * 0.075).max(1.2),
    );
    if let Some(tooltip) = tooltip {
        response.clone().on_hover_text(tooltip);
    }
    response
}

/// Capsule button with an optional leading icon.
pub fn capsule_button(
    ui: &mut Ui,
    label: &str,
    icon: Option<Icon>,
    height: f32,
    font_size: f32,
    accent_tint: Option<Color32>,
    enabled: bool,
) -> Response {
    let text_color = Theme::TEXT;
    let font = Theme::font(font_size);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), text_color);
    let padding = 18.0;
    let icon_space = if icon.is_some() { 19.0 } else { 0.0 };
    let width = galley.size().x + padding * 2.0 + icon_space;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    let hovered = enabled && response.hovered();
    let fill = if let Some(tint) = accent_tint {
        if hovered {
            Color32::from_rgba_unmultiplied(
                tint.r(),
                tint.g(),
                tint.b(),
                tint.a().saturating_add(30),
            )
        } else {
            tint
        }
    } else if hovered {
        Color32::from_rgb(0x1F, 0x1F, 0x1F)
    } else {
        Theme::FIELD
    };
    let radius = height * 0.5;
    ui.painter().rect_filled(rect, radius, fill);
    let content_width = galley.size().x + icon_space;
    let mut x = rect.center().x - content_width * 0.5;
    if let Some(icon) = icon {
        let icon_rect = Rect::from_center_size(
            Pos2::new(x + 7.0, rect.center().y),
            Vec2::splat(font_size + 1.0),
        );
        icons::paint(
            ui.painter(),
            icon_rect,
            icon,
            if enabled {
                text_color
            } else {
                Theme::TEXT_TERTIARY
            },
            1.3,
        );
        x += 19.0;
    }
    let pos = Pos2::new(x, rect.center().y - galley.size().y * 0.5);
    let color = if enabled {
        text_color
    } else {
        Theme::TEXT_TERTIARY
    };
    ui.painter().galley(pos, galley, color);
    response
}

/// Background-free "+" glyph used for the sidebar section headers.
pub fn small_plus(ui: &mut Ui, tooltip: &str) -> Response {
    bare_icon(
        ui,
        Icon::Plus,
        24.0,
        Theme::TEXT_SECONDARY,
        true,
        Some(tooltip),
    )
}

/// Inset text field matching `insetField`.
pub fn text_field(
    ui: &mut Ui,
    text: &mut String,
    hint: &str,
    height: f32,
    font_size: f32,
    width: Option<f32>,
) -> Response {
    let width = width.unwrap_or_else(|| ui.available_width());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    paint_field_background(ui, rect, 11.0);
    let inner = Rect::from_min_max(
        rect.min + Vec2::new(12.0, 0.0),
        rect.max - Vec2::new(12.0, 0.0),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let response = child.add(
        TextEdit::singleline(text)
            .frame(false)
            .font(Theme::font(font_size))
            .text_color(Theme::TEXT)
            .hint_text(
                RichText::new(hint)
                    .size(font_size)
                    .color(Theme::TEXT_TERTIARY),
            )
            .desired_width(f32::INFINITY)
            .margin(Vec2::new(0.0, 0.0)),
    );
    response
}

fn paint_field_background(ui: &Ui, rect: Rect, radius: f32) {
    ui.painter().rect_filled(rect, radius, Theme::FIELD);
}

pub fn multiline_field(ui: &mut Ui, text: &mut String, height: f32, font_size: f32) -> Response {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    paint_field_background(ui, rect, 11.0);
    let inner = rect.shrink2(Vec2::new(8.0, 6.0));
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::top_down(Align::Min)),
    );
    let response = child.add(
        TextEdit::multiline(text)
            .frame(false)
            .font(Theme::font(font_size))
            .text_color(Theme::TEXT)
            .desired_width(f32::INFINITY)
            .desired_rows(4)
            .margin(Vec2::new(0.0, 0.0)),
    );
    response
}

/// Thin progress slider. Returns the response and, while the user interacts,
/// the requested value.
pub fn slider(
    ui: &mut Ui,
    id: Id,
    value: f64,
    max: f64,
    width: f32,
    enabled: bool,
) -> (Response, Option<f64>) {
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (rect, _response) = ui.allocate_exact_size(Vec2::new(width, 18.0), sense);
    let response = ui.interact(rect, id, sense);
    let track = Rect::from_center_size(rect.center(), Vec2::new(width, 4.0));
    let fraction = if max > 0.0 {
        (value / max).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let track_color = Theme::SLIDER_TRACK;
    let fill_color = if enabled {
        Theme::ACCENT_DEEP
    } else {
        Theme::TEXT_TERTIARY
    };
    ui.painter().rect_filled(track, 2.0, track_color);
    let filled = Rect::from_min_size(
        track.min,
        Vec2::new(track.width() * fraction, track.height()),
    );
    ui.painter().rect_filled(filled, 2.0, fill_color);
    let knob_x = track.left() + track.width() * fraction;
    let hovered = enabled && (response.hovered() || response.dragged());
    let knob_radius = if hovered { 7.0 } else { 5.0 };
    ui.painter()
        .circle_filled(Pos2::new(knob_x, track.center().y), knob_radius, fill_color);
    let mut requested = None;
    if enabled && (response.dragged() || response.clicked()) {
        if let Some(pointer) = response.interact_pointer_pos() {
            let fraction = ((pointer.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64;
            requested = Some(fraction * max);
        }
    }
    (response, requested)
}

/// iOS-style switch. Returns the response; caller toggles the value on click.
pub fn switch(ui: &mut Ui, value: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(38.0, 22.0), Sense::click());
    let bg = if value {
        Theme::ACCENT_STRONG
    } else {
        white_alpha(40)
    };
    ui.painter().rect_filled(rect, 11.0, bg);
    let knob_x = if value {
        rect.right() - 11.0
    } else {
        rect.left() + 11.0
    };
    ui.painter()
        .circle_filled(Pos2::new(knob_x, rect.center().y), 9.0, Color32::WHITE);
    response
}

pub fn artwork_into(ui: &mut Ui, app: &mut App, track: &Track, rect: Rect, radius: f32) {
    let size = rect.width().min(rect.height());
    if let Some(texture) = app.artwork_texture(ui.ctx(), track) {
        ui.painter().image(
            texture.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        ui.painter()
            .rect_filled(rect, radius, Color32::from_rgb(0x26, 0x26, 0x2e));
        icons::paint(
            ui.painter(),
            rect.shrink(size * 0.32),
            Icon::MusicNote,
            Theme::TEXT_TERTIARY,
            (size * 0.03).max(1.0),
        );
    }
}

/// Lays out `text` with an ellipsis when it does not fit in `max_width`.
pub fn ellipsized(
    ui: &Ui,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), color);
    if galley.size().x <= max_width || max_width <= 4.0 {
        return galley;
    }
    let chars: Vec<char> = text.chars().collect();
    let measure = |count: usize| -> std::sync::Arc<egui::Galley> {
        let candidate: String = chars[..count].iter().collect::<String>() + "…";
        ui.painter().layout_no_wrap(candidate, font.clone(), color)
    };
    // Грубая прикидка: сколько символов СРЕДНЕЙ ширины влезает в max_width.
    // Она равна истинному ответу только на моноширинном тексте, поэтому
    // сначала тестируем саму оценку, а бинпоиск запускаем уже с её границ —
    // на длинных заголовках галлеи пересобираются заметно меньше log2(n).
    let estimate = ((chars.len() as f32 * max_width / galley.size().x) as usize)
        .saturating_sub(4)
        .max(1)
        .min(chars.len().saturating_sub(1));
    let mut best = None;
    let probed = measure(estimate);
    let (mut low, mut high) = if probed.size().x <= max_width {
        best = Some(probed);
        // Полная строка заведомо шире max_width (иначе выход выше), значит
        // candidate(len) не влезет никогда — верхняя граница len - 1.
        (estimate + 1, chars.len() - 1)
    } else {
        (1, estimate.saturating_sub(1))
    };
    while low <= high {
        let mid = (low + high) / 2;
        let candidate = measure(mid);
        if candidate.size().x <= max_width {
            best = Some(candidate);
            low = mid + 1;
        } else {
            high = mid - 1;
        }
    }
    // Если даже одиночный символ с «…» не влезает, возвращаем «…» — как и
    // раньше (старый код обрывал цикл на mid == 0 с тем же итогом).
    best.unwrap_or_else(|| measure(0))
}

pub fn status_badge(ui: &mut Ui, text: &str, color: Color32) {
    let font = Theme::font(10.5);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_uppercase(), font, color);
    let width = galley.size().x + 26.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::hover());
    ui.painter().rect_filled(rect, 11.0, Theme::FIELD);
    ui.painter()
        .circle_filled(Pos2::new(rect.left() + 10.0, rect.center().y), 3.5, color);
    ui.painter().galley(
        Pos2::new(rect.left() + 18.0, rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
}

pub fn field_label(ui: &mut Ui, text: &str, hint: Option<&str>) {
    ui.label(
        RichText::new(text.to_uppercase())
            .font(Theme::font(10.5))
            .color(Theme::TEXT_TERTIARY),
    );
    if let Some(hint) = hint {
        ui.label(RichText::new(hint).size(11.0).color(Theme::TEXT_SECONDARY));
    }
}

pub fn inset_block(ui: &mut Ui, padding: f32, add: impl FnOnce(&mut Ui)) {
    Frame::none()
        .fill(Theme::FIELD)
        .rounding(Rounding::same(11.0))
        .inner_margin(Margin::same(padding))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

pub fn error_label(ui: &mut Ui, text: &str) {
    ui.horizontal_wrapped(|ui| {
        let icon_rect = Rect::from_center_size(
            ui.cursor().left_center() + Vec2::new(7.0, 8.0),
            Vec2::splat(13.0),
        );
        icons::paint(
            ui.painter(),
            icon_rect,
            Icon::Exclamation,
            Theme::DANGER,
            1.2,
        );
        ui.add_space(18.0);
        ui.label(RichText::new(text).size(12.5).color(Theme::DANGER));
    });
}

pub fn success_label(ui: &mut Ui, text: &str) {
    ui.horizontal_wrapped(|ui| {
        let icon_rect = Rect::from_center_size(
            ui.cursor().left_center() + Vec2::new(8.0, 9.0),
            Vec2::splat(15.0),
        );
        icons::paint(
            ui.painter(),
            icon_rect,
            Icon::CheckCircle,
            Theme::SUCCESS,
            1.3,
        );
        ui.add_space(20.0);
        ui.label(
            RichText::new(text)
                .font(Theme::bold(15.0))
                .color(Theme::SUCCESS),
        );
    });
}
