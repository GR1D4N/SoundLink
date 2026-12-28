//! Vector icons drawn with egui shapes (no icon font dependency).

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    Previous,
    Next,
    Repeat,
    Shuffle,
    Plus,
    Minus,
    Close,
    CloseCircle,
    Search,
    Link,
    Trash,
    Check,
    CheckCircle,
    Speaker,
    SpeakerLow,
    SpeakerMute,
    MusicNote,
    MusicList,
    ArrowUpCircle,
    Exclamation,
    Stop,
    Mic,
    MicMute,
    Copy,
    Antenna,
    People,
    PersonWave,
    Radio,
    Headphones,
    Pencil,
    Circle,
    RecordCircle,
    Bubble,
    Refresh,
}

pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32, weight: f32) {
    let size = rect.width().min(rect.height());
    if size <= 0.0 {
        return;
    }
    let min = rect.min + Vec2::new((rect.width() - size) * 0.5, (rect.height() - size) * 0.5);
    let rect = Rect::from_min_size(min, Vec2::splat(size));
    let p = |x: f32, y: f32| rect.min + Vec2::new(x * size, y * size);
    let stroke = Stroke::new(weight.max(1.0), color);
    let thin = Stroke::new((weight * 0.8).max(1.0), color);
    let tri = |points: Vec<Pos2>| Shape::convex_polygon(points, color, Stroke::NONE);

    match icon {
        Icon::Play => {
            painter.add(tri(vec![p(0.3, 0.2), p(0.82, 0.5), p(0.3, 0.8)]));
        }
        Icon::Pause => {
            painter.rect_filled(Rect::from_min_max(p(0.27, 0.2), p(0.43, 0.8)), 1.5, color);
            painter.rect_filled(Rect::from_min_max(p(0.57, 0.2), p(0.73, 0.8)), 1.5, color);
        }
        Icon::Previous => {
            painter.add(tri(vec![p(0.66, 0.2), p(0.66, 0.8), p(0.2, 0.5)]));
            painter.rect_filled(Rect::from_min_max(p(0.2, 0.2), p(0.28, 0.8)), 1.0, color);
        }
        Icon::Next => {
            painter.add(tri(vec![p(0.34, 0.2), p(0.34, 0.8), p(0.8, 0.5)]));
            painter.rect_filled(Rect::from_min_max(p(0.72, 0.2), p(0.8, 0.8)), 1.0, color);
        }
        Icon::Repeat => {
            painter.add(Shape::line(
                vec![p(0.24, 0.36), p(0.72, 0.36), p(0.8, 0.44)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![p(0.76, 0.64), p(0.28, 0.64), p(0.2, 0.56)],
                stroke,
            ));
            painter.line_segment(
                [p(0.55, 0.14), p(0.55, 0.32)],
                Stroke::new(1.0_f32, Color32::TRANSPARENT),
            );
            // Arrow heads.
            painter.add(Shape::line(
                vec![p(0.24, 0.22), p(0.24, 0.42), p(0.4, 0.32)],
                thin,
            ));
            painter.add(Shape::line(
                vec![p(0.76, 0.78), p(0.76, 0.58), p(0.6, 0.68)],
                thin,
            ));
        }
        Icon::Shuffle => {
            // Two crossing arrows: the top input flows to the bottom-right
            // arrow and the bottom input to the top-right arrow. The second
            // strand is drawn in two parts with a gap at the crossing, so the
            // icon reads as an over/under weave instead of a broken X.
            painter.add(Shape::line(
                vec![p(0.14, 0.32), p(0.44, 0.32), p(0.68, 0.68)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![p(0.14, 0.68), p(0.44, 0.68), p(0.52, 0.56)],
                stroke,
            ));
            painter.add(Shape::line(vec![p(0.6, 0.44), p(0.68, 0.32)], stroke));
            // Arrow heads centered on the line ends.
            painter.add(tri(vec![p(0.86, 0.32), p(0.66, 0.2), p(0.66, 0.44)]));
            painter.add(tri(vec![p(0.86, 0.68), p(0.66, 0.56), p(0.66, 0.8)]));
        }
        Icon::Plus => {
            painter.line_segment([p(0.5, 0.2), p(0.5, 0.8)], stroke);
            painter.line_segment([p(0.2, 0.5), p(0.8, 0.5)], stroke);
        }
        Icon::Minus => {
            painter.line_segment([p(0.22, 0.5), p(0.78, 0.5)], stroke);
        }
        Icon::Close => {
            painter.line_segment([p(0.26, 0.26), p(0.74, 0.74)], stroke);
            painter.line_segment([p(0.74, 0.26), p(0.26, 0.74)], stroke);
        }
        Icon::CloseCircle => {
            painter.circle_stroke(p(0.5, 0.5), size * 0.38, stroke);
            painter.line_segment([p(0.36, 0.36), p(0.64, 0.64)], thin);
            painter.line_segment([p(0.64, 0.36), p(0.36, 0.64)], thin);
        }
        Icon::Search => {
            painter.circle_stroke(p(0.43, 0.43), size * 0.27, stroke);
            painter.line_segment([p(0.63, 0.63), p(0.82, 0.82)], stroke);
        }
        Icon::Link => {
            // Two rounded links forming a chain.
            painter.circle_stroke(p(0.36, 0.64), size * 0.2, thin);
            painter.circle_stroke(p(0.64, 0.36), size * 0.2, thin);
            painter.line_segment([p(0.3, 0.7), p(0.7, 0.3)], thin);
        }
        Icon::Trash => {
            painter.line_segment([p(0.22, 0.3), p(0.78, 0.3)], thin);
            painter.add(Shape::line(
                vec![p(0.38, 0.3), p(0.42, 0.18), p(0.58, 0.18), p(0.62, 0.3)],
                thin,
            ));
            painter.add(Shape::line(
                vec![p(0.3, 0.34), p(0.34, 0.82), p(0.66, 0.82), p(0.7, 0.34)],
                thin,
            ));
            painter.line_segment([p(0.45, 0.44), p(0.46, 0.72)], thin);
            painter.line_segment([p(0.55, 0.44), p(0.54, 0.72)], thin);
        }
        Icon::Check => {
            painter.add(Shape::line(
                vec![p(0.2, 0.52), p(0.42, 0.74), p(0.82, 0.28)],
                stroke,
            ));
        }
        Icon::CheckCircle => {
            painter.circle_filled(p(0.5, 0.5), size * 0.42, color);
            painter.add(Shape::line(
                vec![p(0.3, 0.52), p(0.45, 0.66), p(0.72, 0.36)],
                Stroke::new(weight.max(1.2), Color32::from_rgb(20, 16, 30)),
            ));
        }
        Icon::Speaker => {
            painter.add(tri(vec![
                p(0.14, 0.38),
                p(0.32, 0.38),
                p(0.48, 0.22),
                p(0.48, 0.78),
                p(0.32, 0.62),
                p(0.14, 0.62),
            ]));
            painter.add(Shape::line(
                vec![p(0.58, 0.36), p(0.7, 0.5), p(0.58, 0.64)],
                thin,
            ));
            painter.add(Shape::line(
                vec![p(0.68, 0.26), p(0.84, 0.5), p(0.68, 0.74)],
                thin,
            ));
        }
        Icon::SpeakerLow => {
            painter.add(tri(vec![
                p(0.14, 0.38),
                p(0.32, 0.38),
                p(0.48, 0.22),
                p(0.48, 0.78),
                p(0.32, 0.62),
                p(0.14, 0.62),
            ]));
            painter.add(Shape::line(
                vec![p(0.6, 0.35), p(0.74, 0.5), p(0.6, 0.65)],
                thin,
            ));
        }
        Icon::SpeakerMute => {
            painter.add(tri(vec![
                p(0.14, 0.38),
                p(0.32, 0.38),
                p(0.48, 0.22),
                p(0.48, 0.78),
                p(0.32, 0.62),
                p(0.14, 0.62),
            ]));
            painter.line_segment([p(0.62, 0.38), p(0.82, 0.62)], thin);
            painter.line_segment([p(0.82, 0.38), p(0.62, 0.62)], thin);
        }
        Icon::MusicNote => {
            painter.line_segment([p(0.58, 0.18), p(0.58, 0.66)], thin);
            painter.line_segment([p(0.58, 0.18), p(0.8, 0.26)], thin);
            painter.circle_filled(p(0.46, 0.7), size * 0.16, color);
        }
        Icon::MusicList => {
            painter.line_segment([p(0.18, 0.28), p(0.62, 0.28)], thin);
            painter.line_segment([p(0.18, 0.46), p(0.62, 0.46)], thin);
            painter.line_segment([p(0.18, 0.64), p(0.5, 0.64)], thin);
            painter.line_segment([p(0.78, 0.2), p(0.78, 0.62)], thin);
            painter.circle_filled(p(0.68, 0.66), size * 0.1, color);
        }
        Icon::ArrowUpCircle => {
            painter.circle_filled(p(0.5, 0.5), size * 0.44, color);
            painter.line_segment(
                [p(0.5, 0.72), p(0.5, 0.3)],
                Stroke::new(weight.max(1.2), Color32::from_rgb(10, 10, 12)),
            );
            painter.add(Shape::line(
                vec![p(0.36, 0.44), p(0.5, 0.28), p(0.64, 0.44)],
                Stroke::new(weight.max(1.2), Color32::from_rgb(10, 10, 12)),
            ));
        }
        Icon::Exclamation => {
            painter.add(tri(vec![p(0.5, 0.12), p(0.92, 0.86), p(0.08, 0.86)]));
            painter.line_segment([p(0.5, 0.36), p(0.5, 0.62)], stroke);
            painter.circle_filled(p(0.5, 0.72), size * 0.045, color);
        }
        Icon::Stop => {
            painter.rect_filled(Rect::from_min_max(p(0.24, 0.24), p(0.76, 0.76)), 1.5, color);
        }
        Icon::Mic => {
            painter.rect_filled(
                Rect::from_min_max(p(0.38, 0.14), p(0.62, 0.58)),
                size * 0.12,
                color,
            );
            painter.add(Shape::line(
                vec![
                    p(0.26, 0.48),
                    p(0.26, 0.58),
                    p(0.5, 0.72),
                    p(0.74, 0.58),
                    p(0.74, 0.48),
                ],
                thin,
            ));
            painter.line_segment([p(0.5, 0.72), p(0.5, 0.86)], thin);
            painter.line_segment([p(0.36, 0.86), p(0.64, 0.86)], thin);
        }
        Icon::MicMute => {
            painter.rect_filled(
                Rect::from_min_max(p(0.38, 0.14), p(0.62, 0.52)),
                size * 0.12,
                color,
            );
            painter.add(Shape::line(
                vec![p(0.26, 0.46), p(0.26, 0.56), p(0.5, 0.68), p(0.64, 0.62)],
                thin,
            ));
            painter.line_segment([p(0.5, 0.68), p(0.5, 0.84)], thin);
            painter.line_segment([p(0.36, 0.84), p(0.64, 0.84)], thin);
            painter.line_segment([p(0.2, 0.16), p(0.82, 0.84)], Stroke::new(weight, color));
        }
        Icon::Copy => {
            painter.rect_stroke(Rect::from_min_max(p(0.2, 0.3), p(0.66, 0.84)), 3.0, thin);
            painter.rect_stroke(Rect::from_min_max(p(0.34, 0.16), p(0.82, 0.68)), 3.0, thin);
        }
        Icon::Antenna => {
            // Radio tower: beacon dot with symmetric signal arcs, mast and legs.
            painter.circle_filled(p(0.5, 0.22), size * 0.07, color);
            for radius in [0.16_f32, 0.28_f32] {
                for (a_from, a_to) in [
                    (-0.75_f32, 0.75_f32),
                    (std::f32::consts::PI - 0.75, std::f32::consts::PI + 0.75),
                ] {
                    let mut points = Vec::new();
                    for step in 0..=7 {
                        let t = a_from + (a_to - a_from) * step as f32 / 7.0;
                        points.push(p(0.5 + radius * t.cos(), 0.22 + radius * t.sin()));
                    }
                    painter.add(Shape::line(points, thin));
                }
            }
            painter.line_segment([p(0.5, 0.36), p(0.5, 0.86)], thin);
            painter.line_segment([p(0.5, 0.58), p(0.34, 0.86)], thin);
            painter.line_segment([p(0.5, 0.58), p(0.66, 0.86)], thin);
            painter.line_segment([p(0.41, 0.74), p(0.59, 0.74)], thin);
        }
        Icon::People => {
            painter.circle_filled(p(0.36, 0.34), size * 0.13, color);
            painter.circle_filled(p(0.66, 0.38), size * 0.11, color);
            painter.add(Shape::convex_polygon(
                vec![
                    p(0.12, 0.82),
                    p(0.2, 0.58),
                    p(0.36, 0.5),
                    p(0.52, 0.58),
                    p(0.6, 0.82),
                ],
                color,
                Stroke::NONE,
            ));
            painter.add(Shape::convex_polygon(
                vec![
                    p(0.5, 0.82),
                    p(0.56, 0.62),
                    p(0.68, 0.54),
                    p(0.8, 0.62),
                    p(0.86, 0.82),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::PersonWave => {
            painter.circle_filled(p(0.42, 0.32), size * 0.14, color);
            painter.add(Shape::convex_polygon(
                vec![
                    p(0.16, 0.84),
                    p(0.24, 0.6),
                    p(0.42, 0.52),
                    p(0.6, 0.6),
                    p(0.68, 0.84),
                ],
                color,
                Stroke::NONE,
            ));
            painter.add(Shape::line(
                vec![p(0.7, 0.36), p(0.8, 0.46), p(0.7, 0.56)],
                thin,
            ));
            painter.add(Shape::line(
                vec![p(0.78, 0.26), p(0.9, 0.46), p(0.78, 0.66)],
                thin,
            ));
        }
        Icon::Radio => {
            painter.circle_filled(p(0.5, 0.5), size * 0.09, color);
            for (radius, start) in [(0.2, 0.6), (0.33, 0.5)] {
                for offset in [0.0, std::f32::consts::PI] {
                    let mut points = Vec::new();
                    for step in 0..9 {
                        let angle = start + offset + step as f32 * 0.12;
                        points.push(p(0.5 + radius * angle.cos(), 0.5 + radius * angle.sin()));
                    }
                    painter.add(Shape::line(points, thin));
                }
            }
        }
        Icon::Headphones => {
            painter.add(Shape::line(
                (0..=16)
                    .map(|i| {
                        let angle = std::f32::consts::PI + i as f32 / 16.0 * std::f32::consts::PI;
                        p(0.5 + 0.34 * angle.cos(), 0.56 + 0.34 * angle.sin())
                    })
                    .collect(),
                thin,
            ));
            painter.rect_filled(Rect::from_min_max(p(0.14, 0.56), p(0.28, 0.78)), 2.0, color);
            painter.rect_filled(Rect::from_min_max(p(0.72, 0.56), p(0.86, 0.78)), 2.0, color);
        }
        Icon::Pencil => {
            painter.add(Shape::convex_polygon(
                vec![
                    p(0.2, 0.8),
                    p(0.28, 0.56),
                    p(0.66, 0.18),
                    p(0.82, 0.34),
                    p(0.44, 0.72),
                ],
                color,
                Stroke::NONE,
            ));
            painter.line_segment([p(0.28, 0.56), p(0.44, 0.72)], thin);
        }
        Icon::Circle => {
            painter.circle_stroke(p(0.5, 0.5), size * 0.32, thin);
        }
        Icon::RecordCircle => {
            painter.circle_stroke(p(0.5, 0.5), size * 0.34, thin);
            painter.circle_filled(p(0.5, 0.5), size * 0.16, color);
        }
        Icon::Bubble => {
            painter.rect_filled(
                Rect::from_min_max(p(0.14, 0.18), p(0.86, 0.7)),
                size * 0.16,
                color,
            );
            painter.add(tri(vec![p(0.3, 0.68), p(0.28, 0.88), p(0.46, 0.68)]));
        }
        Icon::Refresh => {
            painter.circle_stroke(p(0.5, 0.5), size * 0.3, thin);
            painter.add(tri(vec![p(0.62, 0.1), p(0.9, 0.18), p(0.72, 0.38)]));
        }
    }
}
