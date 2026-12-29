use egui::{Color32, FontFamily, FontId, TextStyle};

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(
        ((r as u16 * a as u16) / 255) as u8,
        ((g as u16 * a as u16) / 255) as u8,
        ((b as u16 * a as u16) / 255) as u8,
        a,
    )
}

pub struct Theme;
impl Theme {
    pub const BG: Color32 = Color32::BLACK;
    pub const PANEL: Color32 = Color32::from_rgb(0x21, 0x21, 0x21);
    /// Solid dark surface for input fields, source tags and quiet buttons.
    pub const FIELD: Color32 = Color32::from_rgb(0x13, 0x13, 0x13);
    /// Track selection fill / border (multi-select).
    pub const SELECT_FILL: Color32 = Color32::from_rgb(0x1C, 0x17, 0x2A);
    pub const SELECT_BORDER: Color32 = Color32::from_rgb(0x32, 0x2A, 0x48);
    /// Selected row inside the sidebar.
    pub const SIDEBAR_SELECT: Color32 = Color32::from_rgb(0x3C, 0x36, 0x4E);
    pub const HOVER: Color32 = rgba(255, 255, 255, 19);
    pub const TEXT: Color32 = rgba(255, 255, 255, 245);
    pub const TEXT_SECONDARY: Color32 = rgba(255, 255, 255, 158);
    pub const TEXT_TERTIARY: Color32 = rgba(255, 255, 255, 97);
    pub const ACCENT: Color32 = Color32::from_rgb(0xA5, 0x8B, 0xFF);
    /// Deep accent for the player bar: play/pause, filled sliders, active
    /// repeat and the now-playing source tag.
    pub const ACCENT_DEEP: Color32 = Color32::from_rgb(0x61, 0x4E, 0xA2);
    /// Empty slider trough.
    pub const SLIDER_TRACK: Color32 = Color32::from_rgb(0x34, 0x34, 0x34);
    pub const ACCENT_STRONG: Color32 = Color32::from_rgb(0x7C, 0x5C, 0xFF);
    pub const ACCENT_SOFT: Color32 = rgba(0xA5, 0x8B, 0xFF, 51);
    pub const DANGER: Color32 = Color32::from_rgb(0xFF, 0x6B, 0x72);
    pub const SUCCESS: Color32 = Color32::from_rgb(0x5B, 0xE3, 0x7D);
    pub const ACCENT_TINT: Color32 = rgba(0x7C, 0x5C, 0xFF, 140);

    pub fn font(size: f32) -> FontId {
        FontId::new(size, FontFamily::Proportional)
    }
    pub fn bold(size: f32) -> FontId {
        FontId::new(size, FontFamily::Name("bold".into()))
    }
    pub fn mono(size: f32) -> FontId {
        FontId::new(size, FontFamily::Monospace)
    }
}

fn register_font(
    fonts: &mut egui::FontDefinitions,
    family: egui::FontFamily,
    name: &str,
    bytes: Vec<u8>,
) -> bool {
    if bytes.is_empty() {
        return false;
    }
    fonts
        .font_data
        .insert(name.to_string(), egui::FontData::from_owned(bytes));
    let list = fonts.families.entry(family).or_default();
    list.insert(0, name.to_string());
    true
}

fn load_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut bold_loaded = false;
    #[cfg(windows)]
    {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
        let dir = std::path::PathBuf::from(windir).join("Fonts");
        if let Ok(bytes) = std::fs::read(dir.join("segoeui.ttf")) {
            register_font(
                &mut fonts,
                egui::FontFamily::Proportional,
                "segoe-ui",
                bytes,
            );
        }
        for bold in ["segoeuib.ttf", "seguisb.ttf"] {
            if let Ok(bytes) = std::fs::read(dir.join(bold)) {
                bold_loaded = register_font(
                    &mut fonts,
                    egui::FontFamily::Name("bold".into()),
                    "segoe-ui-bold",
                    bytes,
                );
                if bold_loaded {
                    break;
                }
            }
        }
        if let Ok(bytes) = std::fs::read(dir.join("consola.ttf")) {
            register_font(&mut fonts, egui::FontFamily::Monospace, "consolas", bytes);
        }
    }
    #[cfg(not(windows))]
    {
        let base = std::path::Path::new("/System/Library/Fonts");
        let candidates = [
            (base.join("SFNS.ttf"), false),
            (base.join("Supplemental/Arial.ttf"), false),
            (base.join("Supplemental/Arial Bold.ttf"), true),
            (base.join("Supplemental/Arial Unicode.ttf"), false),
        ];
        for (path, bold) in candidates {
            if let Ok(bytes) = std::fs::read(&path) {
                if bold && !bold_loaded {
                    bold_loaded = register_font(
                        &mut fonts,
                        egui::FontFamily::Name("bold".into()),
                        "system-bold",
                        bytes,
                    );
                } else {
                    register_font(
                        &mut fonts,
                        egui::FontFamily::Proportional,
                        "system-ui",
                        bytes,
                    );
                }
            }
        }
    }
    if !bold_loaded {
        let fallback = fonts
            .families
            .get(&egui::FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        fonts
            .families
            .insert(egui::FontFamily::Name("bold".into()), fallback);
    }
    ctx.set_fonts(fonts);
}

pub fn install(ctx: &egui::Context) {
    load_fonts(ctx);
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = Theme::BG;
    style.visuals.window_fill = Theme::BG;
    style.visuals.extreme_bg_color = Theme::BG;
    style.visuals.widgets.noninteractive.bg_fill = Color32::TRANSPARENT;
    style.visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
    style.visuals.widgets.hovered.bg_fill = Theme::HOVER;
    style.visuals.widgets.active.bg_fill = Theme::HOVER;
    // Flat Windows look: no outline strokes on egui widgets or windows.
    let no_stroke = egui::Stroke::new(0.0_f32, Color32::TRANSPARENT);
    style.visuals.widgets.noninteractive.bg_stroke = no_stroke;
    style.visuals.widgets.inactive.bg_stroke = no_stroke;
    style.visuals.widgets.hovered.bg_stroke = no_stroke;
    style.visuals.widgets.active.bg_stroke = no_stroke;
    style.visuals.window_stroke = no_stroke;
    style.visuals.selection.bg_fill = Theme::ACCENT_SOFT;
    style.visuals.selection.stroke = no_stroke;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    // Context menus stay content-sized; this caps the popup's sizing-pass
    // width so nothing inside can stretch a menu to egui's 400 px default.
    style.spacing.menu_width = 240.0;
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating = true;
    style.text_styles = [
        (TextStyle::Body, Theme::font(13.0)),
        (TextStyle::Button, Theme::font(13.0)),
        (TextStyle::Heading, Theme::bold(17.0)),
        (TextStyle::Monospace, Theme::mono(12.0)),
        (TextStyle::Small, Theme::font(11.0)),
    ]
    .into();
    ctx.set_style(style);
}
