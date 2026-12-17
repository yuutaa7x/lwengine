//! Fluent-inspired look for the settings window: Windows 11 colours, rounded
//! cards, and a collapsible left navigation rail.
//!
//! Everything here is pure `egui` painting so the GUI keeps its dependency
//! set and builds on every platform. SF Pro Rounded is embedded in the binary
//! for body and heading text; the bundled egui fonts act as glyph fallback and
//! the system monospace font is used for paths when available.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    Frame, InnerResponse, Layout, Margin, Painter, Rect, Response, Shadow, Stroke, StrokeKind,
    TextStyle, Ui, Vec2,
};

/// Radius of cards and tiles, in points.
pub const CARD_RADIUS: u8 = 8;
/// Radius of buttons, inputs, and other controls, in points.
pub const CONTROL_RADIUS: u8 = 4;

/// Colours for one theme mode.
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Page background behind the cards.
    pub window_bg: Color32,
    /// Left navigation rail.
    pub sidebar_bg: Color32,
    /// Card background.
    pub card_bg: Color32,
    /// Card background on hover.
    pub card_hover: Color32,
    /// Hairline border around cards and controls.
    pub border: Color32,
    /// Stronger border for hovered controls.
    pub border_strong: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    /// Text on top of an accent fill.
    pub on_accent: Color32,
    pub input_bg: Color32,
    pub control_bg: Color32,
    pub control_hover: Color32,
    pub control_active: Color32,
    pub nav_selected: Color32,
    pub nav_hover: Color32,
    pub success: Color32,
    pub danger: Color32,
    pub warning: Color32,
}

impl Palette {
    /// Build the Fluent palette for dark or light mode.
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                window_bg: rgb(0x20, 0x20, 0x20),
                sidebar_bg: rgb(0x1b, 0x1b, 0x1b),
                card_bg: rgb(0x2b, 0x2b, 0x2b),
                card_hover: rgb(0x32, 0x32, 0x32),
                border: rgb(0x3a, 0x3a, 0x3a),
                border_strong: rgb(0x55, 0x55, 0x55),
                text: rgb(0xff, 0xff, 0xff),
                muted: rgb(0xa6, 0xa6, 0xa6),
                accent: rgb(0x4c, 0xc2, 0xff),
                accent_hover: rgb(0x6c, 0xce, 0xff),
                on_accent: rgb(0x00, 0x1a, 0x2b),
                input_bg: rgb(0x1f, 0x1f, 0x1f),
                control_bg: rgb(0x2d, 0x2d, 0x2d),
                control_hover: rgb(0x39, 0x39, 0x39),
                control_active: rgb(0x26, 0x26, 0x26),
                nav_selected: rgb(0x33, 0x33, 0x33),
                nav_hover: rgb(0x2a, 0x2a, 0x2a),
                success: rgb(0x6c, 0xcb, 0x5f),
                danger: rgb(0xff, 0x99, 0xa4),
                warning: rgb(0xfc, 0xe1, 0x00),
            }
        } else {
            Self {
                dark,
                window_bg: rgb(0xf3, 0xf3, 0xf3),
                sidebar_bg: rgb(0xe9, 0xe9, 0xe9),
                card_bg: rgb(0xff, 0xff, 0xff),
                card_hover: rgb(0xf9, 0xf9, 0xf9),
                border: rgb(0xe0, 0xe0, 0xe0),
                border_strong: rgb(0xc4, 0xc4, 0xc4),
                text: rgb(0x1b, 0x1b, 0x1b),
                muted: rgb(0x5c, 0x5c, 0x5c),
                accent: rgb(0x00, 0x67, 0xc0),
                accent_hover: rgb(0x1a, 0x7a, 0xd0),
                on_accent: rgb(0xff, 0xff, 0xff),
                input_bg: rgb(0xff, 0xff, 0xff),
                control_bg: rgb(0xfb, 0xfb, 0xfb),
                control_hover: rgb(0xf0, 0xf0, 0xf0),
                control_active: rgb(0xe6, 0xe6, 0xe6),
                nav_selected: rgb(0xda, 0xda, 0xda),
                nav_hover: rgb(0xe0, 0xe0, 0xe0),
                success: rgb(0x0f, 0x7b, 0x0f),
                danger: rgb(0xc4, 0x2b, 0x1c),
                warning: rgb(0x9d, 0x5d, 0x00),
            }
        }
    }

    /// Replace the fixed Fluent blue with the Windows accent colour, deriving
    /// the hover shade and readable label colour from it.
    pub fn with_accent(mut self, accent: Color32) -> Self {
        self.accent = accent;
        self.accent_hover = if self.dark {
            mix(accent, Color32::WHITE, 0.18)
        } else {
            mix(accent, Color32::BLACK, 0.12)
        };
        self.on_accent = if luminance(accent) > 0.55 {
            rgb(0x1b, 0x1b, 0x1b)
        } else {
            Color32::WHITE
        };
        self
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let blend = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(
        blend(a.r(), b.r()),
        blend(a.g(), b.g()),
        blend(a.b(), b.b()),
    )
}

/// Cubic ease-out used by UI transitions (fast start, gentle settle).
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn luminance(color: Color32) -> f32 {
    (0.299 * f32::from(color.r()) + 0.587 * f32::from(color.g()) + 0.114 * f32::from(color.b()))
        / 255.0
}

/// Font family used for headings and other semi-bold text.
fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Semi-bold font at `size`, matching the Fluent heading weight.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, semibold_family())
}

/// SF Pro Rounded Regular, bundled for the Fluent settings UI.
const FONT_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/SF-Pro-Rounded-Regular.otf");
/// SF Pro Rounded Semibold, used for headings and selected nav items.
const FONT_SEMIBOLD: &[u8] = include_bytes!("../../../assets/fonts/SF-Pro-Rounded-Semibold.otf");

/// Install the Fluent typography: SF Pro Rounded for body and headings with
/// the bundled egui fonts as glyph fallback, and the system monospace font
/// for paths.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let proportional = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    fonts.font_data.insert(
        "sf-rounded-regular".to_owned(),
        Arc::new(FontData::from_static(FONT_REGULAR)),
    );
    let mut body = vec!["sf-rounded-regular".to_owned()];
    body.extend(proportional.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, body);

    fonts.font_data.insert(
        "sf-rounded-semibold".to_owned(),
        Arc::new(FontData::from_static(FONT_SEMIBOLD)),
    );
    let mut heading = vec![
        "sf-rounded-semibold".to_owned(),
        "sf-rounded-regular".to_owned(),
    ];
    heading.extend(proportional.iter().cloned());
    fonts.families.insert(semibold_family(), heading);

    if let Some(dir) = font_dir() {
        let mono = load_family(
            &mut fonts,
            "fluent-mono",
            &dir,
            &["consola.ttf", "cour.ttf"],
        );
        if !mono.is_empty() {
            let monospace = fonts
                .families
                .get(&FontFamily::Monospace)
                .cloned()
                .unwrap_or_default();
            let mut list = mono;
            list.extend(monospace);
            fonts.families.insert(FontFamily::Monospace, list);
        }
    }
    ctx.set_fonts(fonts);
}

fn font_dir() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    Some(windir.join("Fonts"))
}

fn load_family(
    fonts: &mut FontDefinitions,
    name: &str,
    dir: &std::path::Path,
    files: &[&str],
) -> Vec<String> {
    let mut keys = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let Ok(bytes) = std::fs::read(dir.join(file)) else {
            continue;
        };
        let key = format!("{name}-{index}");
        fonts
            .font_data
            .insert(key.clone(), Arc::new(FontData::from_owned(bytes)));
        keys.push(key);
    }
    keys
}

/// Apply the Fluent style for `dark` mode to every egui style slot and return
/// the palette the widgets should paint with. `windows_accent` swaps the fixed
/// Fluent blue for the user's Windows accent colour when it can be read.
pub fn apply(ctx: &Context, dark: bool, windows_accent: bool) -> Palette {
    let mut palette = Palette::new(dark);
    if windows_accent && let Some(accent) = windows_accent_color() {
        palette = palette.with_accent(accent);
    }
    ctx.set_theme(if dark {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });

    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = palette.window_bg;
    visuals.window_fill = palette.card_bg;
    visuals.window_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.faint_bg_color = palette.card_bg;
    visuals.extreme_bg_color = palette.input_bg;
    visuals.code_bg_color = palette.input_bg;
    visuals.override_text_color = Some(palette.text);
    visuals.weak_text_color = Some(palette.muted);
    visuals.hyperlink_color = palette.accent;
    visuals.warn_fg_color = palette.warning;
    visuals.error_fg_color = palette.danger;
    visuals.selection.bg_fill = palette.accent.gamma_multiply(0.35);
    visuals.selection.stroke = Stroke::new(1.0_f32, palette.accent);
    visuals.window_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(90),
    };
    visuals.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(70),
    };

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = palette.card_bg;
    widgets.noninteractive.weak_bg_fill = palette.card_bg;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.noninteractive.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    widgets.inactive.bg_fill = palette.input_bg;
    widgets.inactive.weak_bg_fill = palette.control_bg;
    widgets.inactive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    widgets.inactive.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.inactive.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    widgets.hovered.bg_fill = palette.control_hover;
    widgets.hovered.weak_bg_fill = palette.control_hover;
    widgets.hovered.bg_stroke = Stroke::new(1.0_f32, palette.border_strong);
    widgets.hovered.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.hovered.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    widgets.active.bg_fill = palette.control_active;
    widgets.active.weak_bg_fill = palette.control_active;
    widgets.active.bg_stroke = Stroke::new(1.0_f32, palette.border_strong);
    widgets.active.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.active.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    widgets.open.bg_fill = palette.control_hover;
    widgets.open.weak_bg_fill = palette.control_hover;
    widgets.open.bg_stroke = Stroke::new(1.0_f32, palette.border_strong);
    widgets.open.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.open.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.combo_width = 120.0;
        style.spacing.window_margin = Margin::same(16);
        style.spacing.menu_margin = Margin::same(6);
        style.spacing.indent = 16.0;
        style.text_styles = [
            (TextStyle::Heading, FontId::new(22.0, semibold_family())),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(14.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Small,
                FontId::new(12.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            ),
        ]
        .into();
    });
    palette
}

/// A Fluent card: rounded fill, hairline border, comfortable padding.
pub fn card<R>(
    ui: &mut Ui,
    palette: Palette,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    Frame::new()
        .fill(palette.card_bg)
        .stroke(Stroke::new(1.0_f32, palette.border))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui)
        })
}

/// Page title with a muted one-line description, like a Settings page header.
pub fn page_header(ui: &mut Ui, palette: Palette, title: &str, subtitle: &str) {
    ui.label(
        egui::RichText::new(title)
            .font(FontId::new(26.0, semibold_family()))
            .color(palette.text),
    );
    if !subtitle.is_empty() {
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(subtitle)
                .size(13.0)
                .color(palette.muted),
        );
    }
    ui.add_space(14.0);
}

/// Section title inside a card.
pub fn section_title(ui: &mut Ui, palette: Palette, title: &str) -> Response {
    ui.label(
        egui::RichText::new(title)
            .font(semibold(15.0))
            .color(palette.text),
    )
}

/// Filled, rounded button painted in one pass so the hover colour is exact.
fn filled_button(
    ui: &mut Ui,
    enabled: bool,
    text: &str,
    fill: Color32,
    hover: Color32,
    fg: Color32,
) -> Response {
    let font = FontId::new(14.0, FontFamily::Proportional);
    let galley = ui.fonts(|fonts| fonts.layout_no_wrap(text.to_owned(), font.clone(), fg));
    let size = Vec2::new(
        (galley.size().x + 28.0).max(72.0),
        (galley.size().y + 14.0).max(32.0),
    );
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let visual = if enabled {
        fill
    } else {
        fill.gamma_multiply(0.4)
    };
    let hover_t = ui.ctx().animate_bool_with_time(
        response.id.with("hover"),
        enabled && response.hovered(),
        0.12,
    );
    let paint = mix(visual, hover, hover_t);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(CONTROL_RADIUS), paint);
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        fg.gamma_multiply(if enabled { 1.0 } else { 0.6 }),
    );
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Accent-filled primary button.
pub fn primary_button(ui: &mut Ui, palette: Palette, text: &str) -> Response {
    filled_button(
        ui,
        ui.is_enabled(),
        text,
        palette.accent,
        palette.accent_hover,
        palette.on_accent,
    )
}

/// Accent-filled primary button that can be disabled.
pub fn primary_button_enabled(
    ui: &mut Ui,
    palette: Palette,
    enabled: bool,
    text: &str,
) -> Response {
    filled_button(
        ui,
        enabled,
        text,
        palette.accent,
        palette.accent_hover,
        palette.on_accent,
    )
}

/// Destructive (red) button.
pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    filled_button(
        ui,
        ui.is_enabled(),
        text,
        rgb(0xc4, 0x2b, 0x1c),
        rgb(0xd6, 0x3b, 0x2c),
        Color32::WHITE,
    )
}

/// Small coloured pill for statuses such as "ok" or "missing".
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    Frame::new()
        .fill(color.gamma_multiply(0.22))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.0).color(color));
        })
        .response
}

/// Page shown in the navigation rail.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NavIcon {
    Library,
    Monitors,
    PowerMedia,
    Status,
}

/// One row in the left navigation rail, with a Win11-style accent pill when
/// selected. `expand` runs from 0 (icon only, label as hover tooltip) to 1
/// (icon plus label); intermediate values slide the icon and fade the label
/// while the sidebar animates. Call `.clicked()` on the response to switch
/// pages.
pub fn nav_item(
    ui: &mut Ui,
    palette: Palette,
    selected: bool,
    icon: NavIcon,
    label: &str,
    expand: f32,
) -> Response {
    let expand = expand.clamp(0.0, 1.0);
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 38.0), egui::Sense::click());
    let hover_t =
        ui.ctx()
            .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.12);
    if selected {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(CONTROL_RADIUS),
            palette.nav_selected,
        );
    } else if hover_t > 0.0 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(CONTROL_RADIUS),
            palette.sidebar_bg.lerp_to_gamma(palette.nav_hover, hover_t),
        );
    }
    if selected {
        let pill = Rect::from_center_size(
            egui::pos2(rect.left() + 4.0 + 2.0 * expand, rect.center().y),
            Vec2::new(3.0, 16.0),
        );
        ui.painter()
            .rect_filled(pill, CornerRadius::same(2), palette.accent);
    }
    let color = if selected {
        palette.text
    } else {
        palette.muted
    };
    let icon_x = egui::lerp(rect.center().x..=(rect.left() + 24.0), expand);
    let icon_rect = Rect::from_center_size(egui::pos2(icon_x, rect.center().y), Vec2::splat(18.0));
    draw_nav_icon(ui.painter(), icon_rect, icon, color);
    if expand > 0.01 {
        let alpha = (255.0 * expand).round() as u8;
        let text_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
        ui.painter().text(
            egui::pos2(rect.left() + 44.0 + (1.0 - expand) * 8.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            FontId::new(
                14.0,
                if selected {
                    semibold_family()
                } else {
                    FontFamily::Proportional
                },
            ),
            text_color,
        );
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if expand < 0.5 {
        response.on_hover_text(label)
    } else {
        response
    }
}

/// Icon for the compact sidebar's action buttons.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SidebarIcon {
    Refresh,
    Pause,
    Play,
}

/// Bare square button that toggles the sidebar between expanded and
/// icon-only. Draws the three-line "navigation menu" glyph.
pub fn sidebar_toggle_button(ui: &mut Ui, palette: Palette, collapsed: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::click());
    let hover_t =
        ui.ctx()
            .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.12);
    if hover_t > 0.0 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(CONTROL_RADIUS),
            palette.sidebar_bg.lerp_to_gamma(palette.nav_hover, hover_t),
        );
    }
    let stroke = Stroke::new(1.5_f32, palette.text);
    let c = rect.center();
    for dy in [-5.0_f32, 0.0, 5.0] {
        ui.painter().line_segment(
            [
                egui::pos2(c.x - 7.0, c.y + dy),
                egui::pos2(c.x + 7.0, c.y + dy),
            ],
            stroke,
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(if collapsed {
            "Expand sidebar"
        } else {
            "Collapse sidebar"
        })
}

/// Compact sidebar action button with a painted glyph and a hover tooltip.
pub fn sidebar_action_button(ui: &mut Ui, palette: Palette, icon: SidebarIcon) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(40.0, 32.0), egui::Sense::click());
    let hover_t =
        ui.ctx()
            .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.12);
    if hover_t > 0.0 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(CONTROL_RADIUS),
            palette.sidebar_bg.lerp_to_gamma(palette.nav_hover, hover_t),
        );
    }
    let painter = ui.painter();
    let c = rect.center();
    let stroke = Stroke::new(1.5_f32, palette.text);
    match icon {
        SidebarIcon::Pause => {
            let bar = Stroke::new(2.2_f32, palette.text);
            for dx in [-3.5_f32, 3.5] {
                painter.line_segment(
                    [
                        egui::pos2(c.x + dx, c.y - 5.0),
                        egui::pos2(c.x + dx, c.y + 5.0),
                    ],
                    bar,
                );
            }
        }
        SidebarIcon::Play => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 4.0, c.y - 6.0),
                    egui::pos2(c.x + 6.0, c.y),
                    egui::pos2(c.x - 4.0, c.y + 6.0),
                ],
                palette.text,
                Stroke::NONE,
            ));
        }
        SidebarIcon::Refresh => {
            let radius = 6.5_f32;
            let points: Vec<_> = (0..=22)
                .map(|step| {
                    let angle = -0.6 + step as f32 / 22.0 * std::f32::consts::TAU * 0.85;
                    egui::pos2(c.x + radius * angle.cos(), c.y + radius * angle.sin())
                })
                .collect();
            painter.add(egui::Shape::line(points, stroke));
            // Arrow head at the open end of the arc.
            let tip = egui::pos2(c.x + radius * 0.82, c.y - radius * 0.55);
            painter.line_segment([tip, tip + Vec2::new(-4.5, -1.5)], stroke);
            painter.line_segment([tip, tip + Vec2::new(1.0, 4.5)], stroke);
        }
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn draw_nav_icon(painter: &Painter, rect: Rect, icon: NavIcon, color: Color32) {
    let stroke = Stroke::new(1.4_f32, color);
    let c = rect.center();
    match icon {
        NavIcon::Library => {
            let size = 6.5;
            let gap = 2.5;
            let draw = |x: f32, y: f32| {
                let r = Rect::from_min_size(egui::pos2(x, y), Vec2::splat(size));
                painter.rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Inside);
            };
            draw(c.x - size - gap / 2.0, c.y - size - gap / 2.0);
            draw(c.x + gap / 2.0, c.y - size - gap / 2.0);
            draw(c.x - size - gap / 2.0, c.y + gap / 2.0);
            draw(c.x + gap / 2.0, c.y + gap / 2.0);
        }
        NavIcon::Monitors => {
            let screen = Rect::from_center_size(egui::pos2(c.x, c.y - 1.5), Vec2::new(15.0, 10.0));
            painter.rect_stroke(screen, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.line_segment(
                [egui::pos2(c.x, screen.bottom()), egui::pos2(c.x, c.y + 6.5)],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - 4.0, c.y + 6.5),
                    egui::pos2(c.x + 4.0, c.y + 6.5),
                ],
                stroke,
            );
        }
        NavIcon::PowerMedia => {
            let frame = Rect::from_center_size(c, Vec2::new(16.0, 13.0));
            painter.rect_stroke(frame, CornerRadius::same(3), stroke, StrokeKind::Inside);
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 2.5, c.y - 3.5),
                    egui::pos2(c.x + 3.5, c.y),
                    egui::pos2(c.x - 2.5, c.y + 3.5),
                ],
                color,
                Stroke::NONE,
            ));
        }
        NavIcon::Status => {
            painter.circle_stroke(c, 7.5, stroke);
            painter.line_segment(
                [egui::pos2(c.x, c.y - 3.0), egui::pos2(c.x, c.y + 1.0)],
                stroke,
            );
            painter.circle_filled(egui::pos2(c.x, c.y + 3.6), 1.1, color);
        }
    }
}

/// Secondary (outlined) button, used for everything that is not the one
/// primary action on a page.
pub fn secondary_button(ui: &mut Ui, palette: Palette, text: &str) -> Response {
    secondary_button_colored(ui, palette, text, palette.text)
}

/// Secondary button with a custom label colour, for destructive actions that
/// should not be filled red.
pub fn secondary_button_colored(
    ui: &mut Ui,
    palette: Palette,
    text: &str,
    color: Color32,
) -> Response {
    let enabled = ui.is_enabled();
    let font = FontId::new(14.0, FontFamily::Proportional);
    let galley = ui.fonts(|fonts| fonts.layout_no_wrap(text.to_owned(), font.clone(), color));
    let size = Vec2::new(
        (galley.size().x + 26.0).max(72.0),
        (galley.size().y + 12.0).max(32.0),
    );
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let hover_t = ui.ctx().animate_bool_with_time(
        response.id.with("hover"),
        enabled && response.hovered(),
        0.12,
    );
    let base = if enabled {
        palette.control_bg
    } else {
        palette.control_bg.gamma_multiply(0.5)
    };
    let fill = mix(base, palette.control_hover, hover_t);
    let border = mix(palette.border, palette.border_strong, hover_t);
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(CONTROL_RADIUS),
        fill,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color.gamma_multiply(if enabled { 1.0 } else { 0.5 }),
    );
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Windows 11 style toggle switch. Clicking flips `on` and marks the response
/// as changed, so callers can use it exactly like `ui.checkbox`.
pub fn toggle(ui: &mut Ui, palette: Palette, on: &mut bool) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(40.0, 20.0), egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(response.id, *on, 0.16);
    let track = if *on {
        palette.accent
    } else if palette.dark {
        rgb(0x5a, 0x5a, 0x5a)
    } else {
        rgb(0xc4, 0xc4, 0xc4)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), track);
    let knob_x = egui::lerp((rect.left() + 10.0)..=(rect.right() - 10.0), t);
    painter.circle_filled(
        egui::pos2(knob_x, rect.center().y),
        7.0,
        if *on {
            Color32::WHITE
        } else if palette.dark {
            rgb(0x9a, 0x9a, 0x9a)
        } else {
            rgb(0x8a, 0x8a, 0x8a)
        },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// One Settings-style row: title and description on the left, the control on
/// the right.
pub fn setting_row<R>(
    ui: &mut Ui,
    palette: Palette,
    title: &str,
    description: &str,
    add_control: impl FnOnce(&mut Ui) -> R,
) -> R {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(egui::RichText::new(title).size(14.0).color(palette.text));
            if !description.is_empty() {
                ui.label(
                    egui::RichText::new(description)
                        .size(12.0)
                        .color(palette.muted),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), add_control)
            .inner
    })
    .inner
}

/// Hairline divider that matches the card border.
pub fn divider(ui: &mut Ui, palette: Palette) {
    ui.add_space(6.0);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, palette.border);
    ui.add_space(6.0);
}

/// Whether Windows is configured to use its dark app theme.
///
/// Reads the per-user `AppsUseLightTheme` value through `reg.exe` so the GUI
/// does not need a registry dependency; any failure falls back to dark, which
/// is also the default on non-Windows platforms.
pub fn system_prefers_dark() -> bool {
    #[cfg(windows)]
    {
        if let Some(light) = windows_apps_use_light_theme() {
            return !light;
        }
    }
    true
}

#[cfg(windows)]
fn windows_apps_use_light_theme() -> Option<bool> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_apps_use_light_theme(&String::from_utf8_lossy(&output.stdout))
}

/// Parse `reg query ... /v AppsUseLightTheme` output.
fn parse_apps_use_light_theme(output: &str) -> Option<bool> {
    for line in output.lines() {
        if !line.contains("AppsUseLightTheme") {
            continue;
        }
        return match line.split_whitespace().last()? {
            "0x0" | "0" => Some(false),
            "0x1" | "1" => Some(true),
            _ => None,
        };
    }
    None
}

/// The user's Windows accent colour, read from the Settings accent value
/// (`Explorer\Accent\AccentColorMenu`) with `DWM\AccentColor` as fallback.
pub fn windows_accent_color() -> Option<Color32> {
    #[cfg(windows)]
    {
        let menu = query_reg(
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Accent",
            "AccentColorMenu",
        );
        if let Some(color) = menu.as_deref().and_then(parse_accent_color) {
            return Some(color);
        }
        let dwm = query_reg(r"HKCU\Software\Microsoft\Windows\DWM", "AccentColor");
        dwm.as_deref().and_then(parse_accent_color)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
fn query_reg(key: &str, value: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("reg")
        .args(["query", key, "/v", value])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Parse the `AccentColor` registry DWORD, stored as `0xAABBGGRR`.
fn parse_accent_color(output: &str) -> Option<Color32> {
    for line in output.lines() {
        if !line.contains("AccentColor") {
            continue;
        }
        let raw = line.split_whitespace().last()?;
        let digits = raw
            .strip_prefix("0x")
            .or_else(|| raw.strip_prefix("0X"))
            .unwrap_or(raw);
        let value = u32::from_str_radix(digits, 16).ok()?;
        return Some(Color32::from_rgb(
            (value & 0xFF) as u8,
            ((value >> 8) & 0xFF) as u8,
            ((value >> 16) & 0xFF) as u8,
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_registry_dword_values() {
        let dark = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\r\n    AppsUseLightTheme    REG_DWORD    0x0\r\n";
        assert_eq!(parse_apps_use_light_theme(dark), Some(false));
        let light = "    AppsUseLightTheme    REG_DWORD    0x1\r\n";
        assert_eq!(parse_apps_use_light_theme(light), Some(true));
        assert_eq!(
            parse_apps_use_light_theme("    AppsUseLightTheme    REG_DWORD    0x7\r\n"),
            None
        );
        assert_eq!(parse_apps_use_light_theme("nothing here"), None);
    }

    #[test]
    fn parses_windows_accent_dword_as_abgr() {
        let output = "    AccentColor    REG_DWORD    0xffd47800\r\n";
        assert_eq!(
            parse_accent_color(output),
            Some(Color32::from_rgb(0x00, 0x78, 0xd4))
        );
        let menu = "    AccentColorMenu    REG_DWORD    0xffd47800\r\n";
        assert_eq!(
            parse_accent_color(menu),
            Some(Color32::from_rgb(0x00, 0x78, 0xd4))
        );
        assert_eq!(parse_accent_color("nothing here"), None);
    }

    #[test]
    fn with_accent_overrides_primary_colours() {
        let accent = Color32::from_rgb(0x00, 0x78, 0xd4);
        let palette = Palette::new(true).with_accent(accent);
        assert_eq!(palette.accent, accent);
        assert_eq!(palette.on_accent, Color32::WHITE);
        assert_ne!(palette.accent_hover, accent);
    }

    #[test]
    fn apply_switches_visuals_between_light_and_dark() {
        let ctx = Context::default();
        let dark = apply(&ctx, true, false);
        assert!(dark.dark);
        assert!(ctx.style().visuals.dark_mode);
        let light = apply(&ctx, false, false);
        assert!(!light.dark);
        assert!(!ctx.style().visuals.dark_mode);
        assert_ne!(dark.window_bg, light.window_bg);
    }
}
