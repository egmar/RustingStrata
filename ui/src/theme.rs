//! Basalt Studio dark palette and shared control builders.
//!
//! Colors and metrics are ported from Basalt Studio's design tokens
//! (ui/strata/tokens.css `[data-theme="dark"]` and ui/strata/components.css),
//! so the RustingStrata UI matches the reference design: near-black
//! background, raised surfaces, hairline borders and an emerald accent.

use windows_reactor::{
    Button, CornerRadius, Color, FontWeight, ResourceOverrides, TextBlock, Thickness, View,
    VerticalAlignment,
};

// ----- palette (Basalt dark) -----

pub const BG: Color = Color::rgb(0x0e, 0x11, 0x13);
pub const SURFACE: Color = Color::rgb(0x16, 0x1a, 0x1d);
pub const SURFACE_2: Color = Color::rgb(0x1d, 0x22, 0x26);
pub const LINE: Color = Color::rgb(0x2a, 0x30, 0x36);
pub const LINE_SOFT: Color = Color::rgb(0x22, 0x27, 0x2c);
pub const INK: Color = Color::rgb(0xee, 0xf1, 0xf3);
pub const INK_SOFT: Color = Color::rgb(0xc7, 0xcd, 0xd3);
pub const INK_MUTED: Color = Color::rgb(0x8e, 0x97, 0x9f);
pub const ACCENT: Color = Color::rgb(0x34, 0xd3, 0x99);
pub const ACCENT_HOVER: Color = Color::rgb(0x4a, 0xde, 0x80);
pub const ACCENT_INK: Color = Color::rgb(0x05, 0x2e, 0x20);
pub const ACCENT_TEXT: Color = Color::rgb(0x4a, 0xde, 0x80);
/// 12% accent over the surface, like `--st-accent-tint`.
pub const ACCENT_TINT: Color = Color::argb(0x1f, 0x34, 0xd3, 0x99);
/// Amber warning (poll failures, stale data; issue #15).
pub const WARN: Color = Color::rgb(0xe5, 0xa5, 0x3c);
/// 12% amber over the surface, the warning counterpart of `ACCENT_TINT`.
pub const WARN_TINT: Color = Color::argb(0x1f, 0xe5, 0xa5, 0x3c);
/// Red danger (the fit badge's "Too large"; issue #44).
pub const DANGER: Color = Color::rgb(0xe5, 0x5c, 0x5c);
/// 12% red over the surface, the danger counterpart of `ACCENT_TINT`.
pub const DANGER_TINT: Color = Color::argb(0x1f, 0xe5, 0x5c, 0x5c);

// ----- radii (Basalt: sm 8, md 14, lg 20, pill) -----

pub const R_SM: f64 = 8.0;
pub const R_MD: f64 = 14.0;
pub const R_LG: f64 = 20.0;

// ----- text -----

/// TextBlock with the Basalt type scale; vertically centered so it sits
/// correctly inside horizontal rows.
pub fn text(content: impl AsRef<str>, size: f64, color: Color, weight: FontWeight) -> View {
    View::from(
        TextBlock::new()
            .text(content)
            .font_size(size)
            .foreground(color)
            .font_weight(weight)
            .vertical_alignment(VerticalAlignment::Center),
    )
}

pub fn label(content: impl AsRef<str>) -> View {
    text(content, 13.0, INK_MUTED, FontWeight::MEDIUM)
}

pub fn strong(content: impl AsRef<str>) -> View {
    text(content, 14.0, INK, FontWeight::SEMI_BOLD)
}

/// 11px uppercase muted group label, like `.navgroup__label`.
pub fn group_label(content: impl AsRef<str>) -> View {
    text(content.as_ref().to_ascii_uppercase(), 11.0, INK_MUTED, FontWeight::MEDIUM)
}

// ----- button resource overrides -----

fn base_button(radius: f64) -> ResourceOverrides {
    ResourceOverrides::new()
        .set("ControlCornerRadius", CornerRadius::uniform(radius))
        .set("ButtonBorderBrush", Color::transparent())
        .set("ButtonBorderBrushPointerOver", Color::transparent())
        .set("ButtonBorderBrushPressed", Color::transparent())
        .set("ButtonBorderBrushDisabled", Color::transparent())
}

/// Emerald primary button (`.st-btn--primary`): accent background, dark ink
/// text, hover lightens.
pub fn primary_resources() -> ResourceOverrides {
    base_button(R_MD)
        .set("ButtonBackground", ACCENT)
        .set("ButtonBackgroundPointerOver", ACCENT_HOVER)
        .set("ButtonBackgroundPressed", ACCENT_HOVER)
        .set("ButtonBackgroundDisabled", Color::argb(0x59, 0x34, 0xd3, 0x99))
        .set("ButtonForeground", ACCENT_INK)
        .set("ButtonForegroundPointerOver", ACCENT_INK)
        .set("ButtonForegroundPressed", ACCENT_INK)
}

/// Outlined secondary button (`.st-btn--secondary`).
pub fn secondary_resources() -> ResourceOverrides {
    base_button(R_MD)
        .set("ButtonBackground", Color::transparent())
        .set("ButtonBackgroundPointerOver", SURFACE_2)
        .set("ButtonBackgroundPressed", SURFACE_2)
        .set("ButtonBorderBrush", LINE)
        .set("ButtonBorderBrushPointerOver", LINE)
        .set("ButtonBorderBrushPressed", LINE)
        .set("ButtonBorderThemeThickness", Thickness::uniform(1.5))
        .set("ButtonForeground", INK)
        .set("ButtonForegroundPointerOver", INK)
}

/// Flat 36x36 icon button (`.st-btn--icon`).
pub fn icon_resources() -> ResourceOverrides {
    base_button(10.0)
        .set("ButtonBackground", Color::transparent())
        .set("ButtonBackgroundPointerOver", SURFACE_2)
        .set("ButtonBackgroundPressed", SURFACE_2)
        .set("ButtonForeground", INK_MUTED)
        .set("ButtonForegroundPointerOver", INK)
        .set("ButtonForegroundPressed", INK)
}

/// Sidebar navigation item (`.navitem`): transparent, hover surface-2.
pub fn nav_resources() -> ResourceOverrides {
    base_button(10.0)
        .set("ButtonBackground", Color::transparent())
        .set("ButtonBackgroundPointerOver", SURFACE_2)
        .set("ButtonBackgroundPressed", SURFACE_2)
        .set("ButtonForeground", INK_SOFT)
        .set("ButtonForegroundPointerOver", INK)
        .set("ButtonForegroundPressed", INK)
}

/// Session row in the sidebar (`.navsession`): smaller, muted.
pub fn session_resources() -> ResourceOverrides {
    base_button(R_SM)
        .set("ButtonBackground", Color::transparent())
        .set("ButtonBackgroundPointerOver", SURFACE_2)
        .set("ButtonBackgroundPressed", SURFACE_2)
        .set("ButtonForeground", INK_MUTED)
        .set("ButtonForegroundPointerOver", INK)
        .set("ButtonForegroundPressed", INK)
}

// ----- shared builders -----

/// Primary button with centered content; `content` should carry its own
/// foreground (the button foreground resource does not reach local text).
pub fn primary_button(content: View, on_click: impl windows_reactor::IntoUnitCallback) -> View {
    View::from(
        Button::new()
            .content(content)
            .padding(Thickness::new(18.0, 0.0, 18.0, 0.0))
            .height(42.0)
            .resource_overrides(primary_resources())
            .on_click(on_click),
    )
}

pub fn secondary_button(content: View, on_click: impl windows_reactor::IntoUnitCallback) -> View {
    View::from(
        Button::new()
            .content(content)
            .padding(Thickness::new(14.0, 0.0, 14.0, 0.0))
            .height(36.0)
            .resource_overrides(secondary_resources())
            .on_click(on_click),
    )
}

pub fn icon_button(content: View, on_click: impl windows_reactor::IntoUnitCallback) -> View {
    View::from(
        Button::new()
            .content(content)
            .padding(Thickness::uniform(0.0))
            .width(36.0)
            .height(36.0)
            .resource_overrides(icon_resources())
            .on_click(on_click),
    )
}

/// Raised card (`.st-card`): surface background, hairline border, 20px radius.
pub fn card(content: View) -> windows_reactor::Border {
    windows_reactor::Border::new()
        .background(SURFACE)
        .border_brush(LINE)
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(R_LG))
        .padding(Thickness::uniform(20.0))
        .content(content)
}

/// Status dot: a small filled circle.
pub fn dot(color: Color, size: f64) -> View {
    View::from(
        windows_reactor::Border::new()
            .width(size)
            .height(size)
            .corner_radius(CornerRadius::uniform(size / 2.0))
            .background(color)
            .vertical_alignment(VerticalAlignment::Center),
    )
}
