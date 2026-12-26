//! Basalt Studio dark palette and shared control builders.
//!
//! The palette is ported from Basalt Studio's design tokens
//! (ui/strata/tokens.css `[data-theme="dark"]` and ui/strata/components.css),
//! so the RustingStrata UI matches the reference design: near-black
//! background, raised surfaces, hairline borders and an emerald accent.
//! Metrics (spacing, radii, control heights) follow the Fluent-aligned token
//! layer below (epic #2 phase 1, issue #69).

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

// ----- Fluent design tokens (epic #2 phase 1, issue #69) -----
// The full Fluent scale is defined here up front: the shared builders below
// consume what they need and the page children (issues #70-#74) consume the
// rest. Tokens with no consumer yet carry #[allow(dead_code)], the same
// keep-for-callers pattern as markdown::strip_fences. Values validated
// against WinUI Gallery v3.1.0 stock controls at 96 DPI: 32px control height,
// 4px control corner radius, 8px overlay corner radius, ~12px button padding,
// 4px/16px inter-control gaps.

/// Spacing step on the Fluent 4px grid (Fluent 2 spacing scale:
/// 4/8/12/16/20/24/32/40/48/64).
#[allow(dead_code)]
pub const SP_4: f64 = 4.0;
/// Spacing step on the Fluent 4px grid.
#[allow(dead_code)]
pub const SP_8: f64 = 8.0;
/// Spacing step on the Fluent 4px grid; matches the measured stock WinUI
/// button padding (~12px).
pub const SP_12: f64 = 12.0;
/// Spacing step on the Fluent 4px grid.
pub const SP_16: f64 = 16.0;
/// Spacing step on the Fluent 4px grid; card padding.
pub const SP_20: f64 = 20.0;
/// Spacing step on the Fluent 4px grid.
#[allow(dead_code)]
pub const SP_24: f64 = 24.0;
/// Spacing step on the Fluent 4px grid.
#[allow(dead_code)]
pub const SP_32: f64 = 32.0;
/// Spacing step on the Fluent 4px grid.
#[allow(dead_code)]
pub const SP_40: f64 = 40.0;
/// Spacing step on the Fluent 4px grid.
#[allow(dead_code)]
pub const SP_48: f64 = 48.0;
/// Spacing step on the Fluent 4px grid.
#[allow(dead_code)]
pub const SP_64: f64 = 64.0;

/// Control corner radius: Fluent 2 / WinUI 3 `ControlCornerRadius` (4px,
/// pixel-measured on WinUI Gallery stock buttons).
pub const R_CONTROL: f64 = 4.0;
/// Container and overlay corner radius: WinUI 3 `OverlayCornerRadius` (8px,
/// pixel-measured on a WinUI Gallery ContentDialog); cards, banners, panels.
pub const R_CONTAINER: f64 = 8.0;
/// Small corner radius for sub-32px shapes (Fluent 2 small radius).
#[allow(dead_code)]
pub const R_SMALL: f64 = 2.0;
/// Fully-rounded pill radius for true badges (epic #2 O4): half the height.
pub fn r_pill(height: f64) -> f64 {
    height / 2.0
}

/// Standard control height: WinUI 3 stock 32px (measured on WinUI Gallery
/// buttons, text boxes and checkboxes).
pub const H_CONTROL: f64 = 32.0;
/// Prominent control height: epic #2 open question O2 default (40px).
pub const H_PROMINENT: f64 = 40.0;

/// 1px hairline border; replaces the dropped 1.5px border override.
pub const HAIRLINE: f64 = 1.0;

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
    base_button(R_CONTROL)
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
    base_button(R_CONTROL)
        .set("ButtonBackground", Color::transparent())
        .set("ButtonBackgroundPointerOver", SURFACE_2)
        .set("ButtonBackgroundPressed", SURFACE_2)
        .set("ButtonBorderBrush", LINE)
        .set("ButtonBorderBrushPointerOver", LINE)
        .set("ButtonBorderBrushPressed", LINE)
        // Border thickness is not overridden (issue #69 dropped the 1.5px
        // override): the stock WinUI 1px hairline applies.
        .set("ButtonForeground", INK)
        .set("ButtonForegroundPointerOver", INK)
}

/// Flat 32x32 icon button (`.st-btn--icon`).
pub fn icon_resources() -> ResourceOverrides {
    base_button(R_CONTROL)
        .set("ButtonBackground", Color::transparent())
        .set("ButtonBackgroundPointerOver", SURFACE_2)
        .set("ButtonBackgroundPressed", SURFACE_2)
        .set("ButtonForeground", INK_MUTED)
        .set("ButtonForegroundPointerOver", INK)
        .set("ButtonForegroundPressed", INK)
}

/// Sidebar navigation item (`.navitem`): transparent, hover surface-2.
pub fn nav_resources() -> ResourceOverrides {
    base_button(R_CONTROL)
        .set("ButtonBackground", Color::transparent())
        .set("ButtonBackgroundPointerOver", SURFACE_2)
        .set("ButtonBackgroundPressed", SURFACE_2)
        .set("ButtonForeground", INK_SOFT)
        .set("ButtonForegroundPointerOver", INK)
        .set("ButtonForegroundPressed", INK)
}

/// Session row in the sidebar (`.navsession`): smaller, muted.
pub fn session_resources() -> ResourceOverrides {
    base_button(R_CONTROL)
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
            .padding(Thickness::new(SP_16, 0.0, SP_16, 0.0))
            .height(H_PROMINENT)
            .resource_overrides(primary_resources())
            .on_click(on_click),
    )
}

pub fn secondary_button(content: View, on_click: impl windows_reactor::IntoUnitCallback) -> View {
    View::from(
        Button::new()
            .content(content)
            .padding(Thickness::new(SP_12, 0.0, SP_12, 0.0))
            .height(H_CONTROL)
            .resource_overrides(secondary_resources())
            .on_click(on_click),
    )
}

pub fn icon_button(content: View, on_click: impl windows_reactor::IntoUnitCallback) -> View {
    View::from(
        Button::new()
            .content(content)
            .padding(Thickness::uniform(0.0))
            .width(H_CONTROL)
            .height(H_CONTROL)
            .resource_overrides(icon_resources())
            .on_click(on_click),
    )
}

/// Raised card (`.st-card`): surface background, hairline border, 8px
/// container radius, padding on the 4px grid.
pub fn card(content: View) -> windows_reactor::Border {
    windows_reactor::Border::new()
        .background(SURFACE)
        .border_brush(LINE)
        .border_thickness(Thickness::uniform(HAIRLINE))
        .corner_radius(CornerRadius::uniform(R_CONTAINER))
        .padding(Thickness::uniform(SP_20))
        .content(content)
}

/// Status dot: a small filled circle.
pub fn dot(color: Color, size: f64) -> View {
    View::from(
        windows_reactor::Border::new()
            .width(size)
            .height(size)
            .corner_radius(CornerRadius::uniform(r_pill(size)))
            .background(color)
            .vertical_alignment(VerticalAlignment::Center),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spacing_scale_is_on_the_fluent_4px_grid() {
        let scale = [SP_4, SP_8, SP_12, SP_16, SP_20, SP_24, SP_32, SP_40, SP_48, SP_64];
        assert_eq!(
            scale,
            [4.0, 8.0, 12.0, 16.0, 20.0, 24.0, 32.0, 40.0, 48.0, 64.0]
        );
        for step in scale {
            assert_eq!(step % 4.0, 0.0, "spacing step {step} is off the 4px grid");
        }
    }

    #[test]
    fn radii_match_the_fluent_scale() {
        assert_eq!(R_CONTROL, 4.0);
        assert_eq!(R_CONTAINER, 8.0);
        assert_eq!(R_SMALL, 2.0);
        assert!(R_SMALL < R_CONTROL && R_CONTROL < R_CONTAINER);
    }

    #[test]
    fn control_heights_match_the_epic_o2_defaults() {
        assert_eq!(H_CONTROL, 32.0);
        assert_eq!(H_PROMINENT, 40.0);
    }

    #[test]
    fn hairline_is_one_px() {
        assert_eq!(HAIRLINE, 1.0);
    }

    #[test]
    fn pill_helper_is_half_the_height() {
        assert_eq!(r_pill(H_CONTROL), 16.0);
        assert_eq!(r_pill(H_PROMINENT), 20.0);
        assert_eq!(r_pill(20.0), 10.0);
    }

    /// Re-setting a resource key to the expected value leaves the override map
    /// unchanged only when it already held that value (ResourceOverrides
    /// exposes no getters), which pins each builder's ControlCornerRadius.
    #[test]
    fn button_resources_use_the_control_radius() {
        for resources in [
            primary_resources(),
            secondary_resources(),
            icon_resources(),
            nav_resources(),
            session_resources(),
        ] {
            assert_eq!(
                resources
                    .clone()
                    .set("ControlCornerRadius", CornerRadius::uniform(R_CONTROL)),
                resources
            );
        }
    }

    /// The 1.5px ButtonBorderThemeThickness override is dropped (issue #69):
    /// re-adding it must change the override set, i.e. it is not present.
    #[test]
    fn secondary_resources_drop_the_1_5px_border_override() {
        assert_ne!(
            secondary_resources(),
            secondary_resources().set("ButtonBorderThemeThickness", Thickness::uniform(1.5))
        );
    }
}
