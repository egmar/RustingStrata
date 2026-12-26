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

/// UI font family: Segoe UI Variable (epic #2 issue #8, resolved; ships with
/// Win11 and matches stock WinUI). Issue #75 pins it at the theme::text()
/// choke point below and at direct TextBlock sites in app.rs; input controls
/// (TextBox/ComboBox/ContentDialog) keep the framework default, which is the
/// same family on Win11. Glyph TextBlocks (chevrons) are deliberately not
/// pinned: their codepoints were verified against segoeui.ttf, not Segoe UI
/// Variable (WinUI font fallback covers any gap).
pub const FONT_UI: &str = "Segoe UI Variable";
/// Code font family: Cascadia Code (epic #2 open question O8, orchestrator
/// ruling on issue #75). Only the Regular weight is registered system-wide,
/// so bold code text renders faux-bold; QA verifies the rendering.
pub const FONT_CODE: &str = "Cascadia Code";

// ----- Fluent type ramp (epic #2, issue #75) -----
/// Caption 12 — secondary text: stamps, badges, pill labels, table cells,
/// form labels, hints, group labels.
pub const FS_CAPTION: f64 = 12.0;
/// Body 14 — primary text: message body, row and card titles, button
/// labels, sentences. Body Strong is FS_BODY paired with
/// FontWeight::SEMI_BOLD (see `strong()`); there is no separate size
/// constant because the Strong variant shares Body's size.
pub const FS_BODY: f64 = 14.0;
/// Subtitle 20 — hero values (monitor metric readouts) and the loaded-model
/// name; paired with SEMI_BOLD.
pub const FS_SUBTITLE: f64 = 20.0;
/// Title 28 — page titles; paired with SEMI_BOLD.
pub const FS_TITLE: f64 = 28.0;
/// Documented off-ramp exception (issue #75 acceptance criteria): the code
/// font size. Code blocks and monospace tables keep the previous Consolas
/// 12.5 so their density is unchanged under Cascadia Code; a monospace face
/// does not sit on the Segoe UI Variable ramp.
pub const FS_CODE: f64 = 12.5;

// ----- iconography (epic #2, issue #76) -----
/// Inline icon size: 16px — icons embedded in buttons alongside text labels
/// (Send, Open in browser, chevron toggles). Fluent 2 iconography standard.
pub const ICON_INLINE: f64 = 16.0;
/// Navigation and toolbar icon size: 20px — sidebar nav items, icon-only
/// toolbar buttons, standalone card icons. Matches the WinUI SymbolIcon
/// default (IconElement FontSize = 20), which windows-reactor 0.101 exposes
/// no override for.
pub const ICON_NAV: f64 = 20.0;

// ----- markdown content typography (issue #75 orchestrator ruling A) -----
/// Named exceptions to the Fluent ramp for markdown header levels, referenced
/// by markdown.rs (Block::Header payloads) and rendered at app.rs Block::Header.
/// Ruling A: sizes UNCHANGED (20/18/16) — markdown renders user content, not
/// app chrome, and the ramp has no 16/18 step; collapsing ##/### to 14px would
/// weaken header hierarchy inside chat bubbles. The pinning test
/// markdown::tests::header_levels_map_to_font_sizes stays valid untouched.
pub const MD_H1: f64 = 20.0;
pub const MD_H2: f64 = 18.0;
pub const MD_H3: f64 = 16.0;

/// TextBlock with the Basalt type scale; vertically centered so it sits
/// correctly inside horizontal rows. Issue #75: pins FONT_UI here — the
/// single choke point most text flows through.
pub fn text(content: impl AsRef<str>, size: f64, color: Color, weight: FontWeight) -> View {
    View::from(
        TextBlock::new()
            .text(content)
            .font_family(FONT_UI)
            .font_size(size)
            .foreground(color)
            .font_weight(weight)
            .vertical_alignment(VerticalAlignment::Center),
    )
}

/// Caption 12 muted medium label (issue #75: was 13px, snapped to the ramp).
pub fn label(content: impl AsRef<str>) -> View {
    text(content, FS_CAPTION, INK_MUTED, FontWeight::MEDIUM)
}

/// Body Strong: Body 14 semibold, the Fluent emphasis style (issue #75:
/// size unchanged, now named on the ramp).
pub fn strong(content: impl AsRef<str>) -> View {
    text(content, FS_BODY, INK, FontWeight::SEMI_BOLD)
}

/// Caption 12 muted group label, sentence case, like `.navgroup__label`
/// (issue #75 / epic O7: was 11px uppercase; the to_ascii_uppercase
/// transform is dropped per the orchestrator ruling).
pub fn group_label(content: impl AsRef<str>) -> View {
    text(content, FS_CAPTION, INK_MUTED, FontWeight::MEDIUM)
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

    #[test]
    fn fluent_type_ramp_values() {
        // Issue #75: the ramp is Caption 12 / Body 14 / Subtitle 20 /
        // Title 28, strictly increasing; Body Strong shares Body's size.
        assert_eq!(FS_CAPTION, 12.0);
        assert_eq!(FS_BODY, 14.0);
        assert_eq!(FS_SUBTITLE, 20.0);
        assert_eq!(FS_TITLE, 28.0);
        assert!(FS_CAPTION < FS_BODY && FS_BODY < FS_SUBTITLE && FS_SUBTITLE < FS_TITLE);
    }

    #[test]
    fn code_font_size_is_the_documented_off_ramp_exception() {
        // Issue #75 acceptance: the only size outside the ramp is the code
        // font's, kept at the previous Consolas 12.5 for density parity.
        assert_eq!(FS_CODE, 12.5);
    }

    #[test]
    fn font_families_are_the_issue_75_ruling_pins() {
        assert_eq!(FONT_UI, "Segoe UI Variable");
        assert_eq!(FONT_CODE, "Cascadia Code");
    }

    #[test]
    fn icon_sizes_are_the_fluent_standard_16_20() {
        // Issue #76 acceptance: icon sizes are only 16 inline / 20 nav+toolbar.
        assert_eq!(ICON_INLINE, 16.0);
        assert_eq!(ICON_NAV, 20.0);
    }

    #[test]
    fn markdown_header_sizes_are_named_content_exceptions() {
        // Issue #75 ruling A: markdown header levels keep their 20/18/16
        // hierarchy as named constants (content typography, not app chrome);
        // the values are deliberately NOT on the Fluent ramp.
        assert_eq!(MD_H1, 20.0);
        assert_eq!(MD_H2, 18.0);
        assert_eq!(MD_H3, 16.0);
        assert!(MD_H1 > MD_H2 && MD_H2 > MD_H3);
        assert!(MD_H3 > FS_BODY); // headers stay above body text
    }
}
