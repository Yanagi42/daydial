//! Dual editorial color palettes (Light: Warm Paper & Ink / Dark: Obsidian & Amber-Emerald Studio),
//! 8+1 Swiss category swatches calibrated pixel-for-pixel with `daydial-core::card_svg::color_key_hex`,
//! and 7-category + IdleAfk semantic tokens from `docs/DESIGN.md`.
//!
//! Pure RGBA floats — ZERO Direct2D / DirectWrite / WARP factory overhead so the 4–5 MB resident
//! CPU-SDF capsule shares the exact same color tokens as the on-demand Direct2D dashboard.

use daydial_core::model::{Category, RulesConfig, ThemeMode};
use daydial_core::rules::resolve_category;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorF {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl ColorF {
    pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 1.0)
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    pub const fn to_d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a,
        }
    }

    /// Composite this translucent color over an opaque background (`SrcOver`).
    pub fn over(self, bg: ColorF) -> ColorF {
        let a = self.a.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        ColorF {
            r: self.r * a + bg.r * inv,
            g: self.g * a + bg.g * inv,
            b: self.b * a + bg.b * inv,
            a: 1.0,
        }
    }

    /// Relative luminance per WCAG 2.1 (sRGB linearized).
    pub fn relative_luminance(self) -> f32 {
        fn lin(c: f32) -> f32 {
            let c = c.clamp(0.0, 1.0);
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// WCAG 2.1 contrast ratio against an opaque background color.
    pub fn contrast_ratio(self, bg: ColorF) -> f32 {
        let l1 = self.relative_luminance();
        let l2 = bg.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }
}

impl From<ColorF> for D2D1_COLOR_F {
    #[inline]
    fn from(c: ColorF) -> Self {
        c.to_d2d()
    }
}

/// Human-friendly Chinese label for each curated Swiss swatch key.
pub fn palette_label_zh(color_key: &str) -> &'static str {
    match color_key.trim().to_ascii_lowercase().as_str() {
        "steel" => "钢蓝",
        "amber" => "琥珀",
        "violet" => "岩紫",
        "coral" => "珊瑚",
        "slate" => "青铜",
        "rose" => "玫瑰",
        "emerald" => "翠绿",
        "teal" => "松石",
        "indigo" => "靛蓝",
        _ => "石灰",
    }
}

/// Human-friendly English label for each curated Swiss swatch key.
pub fn palette_label_en(color_key: &str) -> &'static str {
    match color_key.trim().to_ascii_lowercase().as_str() {
        "steel" => "Steel",
        "amber" => "Amber",
        "violet" => "Violet",
        "coral" => "Coral",
        "slate" => "Bronze",
        "rose" => "Rose",
        "emerald" => "Emerald",
        "teal" => "Teal",
        "indigo" => "Indigo",
        _ => "Stone",
    }
}

/// Bilingual label for each curated Swiss swatch key.
#[inline]
pub fn palette_label(color_key: &str, is_en: bool) -> &'static str {
    if is_en {
        palette_label_en(color_key)
    } else {
        palette_label_zh(color_key)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub is_dark: bool,
    pub caption_colorref: u32, // 0x00BBGGRR for Win11 DWMWA_CAPTION_COLOR
    pub bg: ColorF,
    pub surface: ColorF,
    pub surface_subtle: ColorF,
    pub hover: ColorF,
    pub tooltip_bg: ColorF,
    pub border: ColorF,
    pub grid: ColorF,
    pub text: ColorF,
    pub sub: ColorF,
    pub muted: ColorF,
    pub accent: ColorF,
    pub accent_soft: ColorF,
    pub amber: ColorF,
    pub amber_text: ColorF,
    pub amber_soft: ColorF,
    pub danger: ColorF,
    pub danger_soft: ColorF,
    // Semantic 7 categories + IdleAfk
    pub cat_deep_focus: ColorF,
    pub cat_engineering: ColorF,
    pub cat_design_writing: ColorF,
    pub cat_research_web: ColorF,
    pub cat_comms_chat: ColorF,
    pub cat_media_meeting: ColorF,
    pub cat_uncategorized: ColorF,
    // Additional curated Swiss category swatches (`rose`, `teal`, `indigo`)
    pub swatch_rose: ColorF,
    pub swatch_teal: ColorF,
    pub swatch_indigo: ColorF,
    // Resident floating capsule tokens
    pub pill_bg_top: ColorF,
    pub pill_bg_bot: ColorF,
    pub pill_bg_hover_top: ColorF,
    pub pill_bg_hover_bot: ColorF,
    pub pill_rim: ColorF,
    pub pill_rim_hover: ColorF,
    pub pill_rim_privacy: ColorF,
    pub shadow_alpha: f32,
}

impl Theme {
    /// Maps any of the 9 curated Swiss dual-theme swatch keys (plus `"muted"`) to its exact
    /// Light (`Warm Paper`) or Dark (`Obsidian Studio`) color — pixel-identical to `card_svg::color_key_hex`.
    pub fn palette_color(&self, color_key: &str) -> ColorF {
        match color_key.trim().to_ascii_lowercase().as_str() {
            "steel" => self.cat_engineering,
            "amber" => self.cat_design_writing,
            "violet" => self.cat_research_web,
            "coral" => self.cat_comms_chat,
            "slate" => self.cat_media_meeting,
            "rose" => self.swatch_rose,
            "emerald" => self.cat_deep_focus,
            "teal" => self.swatch_teal,
            "indigo" => self.swatch_indigo,
            _ => self.cat_uncategorized,
        }
    }

    /// Crisp tinted pill/badge background for a curated swatch key.
    pub fn palette_soft(&self, color_key: &str) -> ColorF {
        let base = self.palette_color(color_key);
        let is_muted = !matches!(
            color_key.trim().to_ascii_lowercase().as_str(),
            "steel" | "amber" | "violet" | "coral" | "slate" | "rose" | "emerald" | "teal" | "indigo"
        );
        let a = match (self.is_dark, is_muted) {
            (true, true) => 0.16,
            (true, false) => 0.16,
            (false, true) => 0.13,
            (false, false) => 0.11,
        };
        base.with_alpha(a)
    }

    /// WCAG AA+ readable foreground text color paired with `palette_soft(color_key)` on both themes.
    pub fn palette_text(&self, color_key: &str) -> ColorF {
        match (color_key.trim().to_ascii_lowercase().as_str(), self.is_dark) {
            ("steel", false) => ColorF::rgb(35, 84, 122),
            ("amber", false) => self.amber_text, // #9C5E0B (5.25:1+)
            ("violet", false) => ColorF::rgb(90, 77, 130),
            ("coral", false) => ColorF::rgb(166, 66, 50), // deep signal coral (> 5.0:1)
            ("slate", false) => ColorF::rgb(115, 86, 61), // deep bronze (> 5.0:1)
            ("rose", false) => ColorF::rgb(158, 38, 80),  // #9E2650 (> 6.0:1 over soft wash)
            ("emerald", false) => self.accent, // #1B7A5E (> 4.8:1 over soft wash)
            ("teal", false) => ColorF::rgb(22, 108, 110),
            ("indigo", false) => self.swatch_indigo, // #3F519A (> 6.5:1)
            ("steel", true) => ColorF::rgb(118, 174, 216), // #76AED8 (> 6.0:1 over dark soft wash)
            ("amber", true) => self.amber_text,            // #E0A44B (> 6.5:1)
            ("violet", true) => ColorF::rgb(174, 162, 214), // #AEA2D6 (> 5.8:1)
            ("coral", true) => ColorF::rgb(235, 138, 118), // #EB8A76 (> 5.8:1)
            ("slate", true) => ColorF::rgb(194, 163, 134), // #C2A386 (> 6.0:1)
            ("rose", true) => ColorF::rgb(240, 134, 170),  // #F086AA (> 5.8:1 over dark soft wash)
            ("emerald", true) => self.accent,              // #3FB58E (> 6.0:1)
            ("teal", true) => self.swatch_teal,            // #4BB6B8 (> 6.2:1)
            ("indigo", true) => ColorF::rgb(144, 162, 232), // #90A2E8 (> 5.8:1)
            _ => self.sub,
        }
    }

    /// Resolves the live fill/dot color of a built-in or user-created category via `RulesConfig`.
    pub fn category_def_color(
        &self,
        rules: &RulesConfig,
        cat: Category,
        cat_id: Option<&str>,
    ) -> ColorF {
        if cat.is_idle() && cat_id.is_none() {
            return self.surface_subtle;
        }
        let def = resolve_category(rules, cat, cat_id);
        if def.id == "idle_afk" {
            self.surface_subtle
        } else {
            self.palette_color(&def.color_key)
        }
    }

    /// Resolves the live soft pill background of a built-in or custom category via `RulesConfig`.
    pub fn category_def_soft(
        &self,
        rules: &RulesConfig,
        cat: Category,
        cat_id: Option<&str>,
    ) -> ColorF {
        if cat.is_idle() && cat_id.is_none() {
            return self.surface_subtle;
        }
        let def = resolve_category(rules, cat, cat_id);
        if def.id == "idle_afk" {
            self.surface_subtle
        } else {
            self.palette_soft(&def.color_key)
        }
    }

    /// Resolves the WCAG AA+ foreground pill text color of a built-in or custom category.
    pub fn category_def_text(
        &self,
        rules: &RulesConfig,
        cat: Category,
        cat_id: Option<&str>,
    ) -> ColorF {
        if cat.is_idle() && cat_id.is_none() {
            return self.sub;
        }
        let def = resolve_category(rules, cat, cat_id);
        self.palette_text(&def.color_key)
    }

    pub const fn category_color(&self, cat: Category) -> ColorF {
        match cat {
            Category::DeepFocus => self.cat_deep_focus,
            Category::Engineering => self.cat_engineering,
            Category::DesignWriting => self.cat_design_writing,
            Category::ResearchWeb => self.cat_research_web,
            Category::CommsChat => self.cat_comms_chat,
            Category::MediaMeeting => self.cat_media_meeting,
            Category::Uncategorized => self.cat_uncategorized,
            Category::IdleAfk => self.surface_subtle,
        }
    }

    pub const fn category_soft(&self, cat: Category) -> ColorF {
        let a = if self.is_dark { 0.15 } else { 0.12 };
        self.category_color(cat).with_alpha(a)
    }

    /// 5-step Chronometer Emerald intensity ramp (`0..=4`) for View 2's 20-week heatmap.
    pub const fn heatmap_level_color(&self, level: u8) -> ColorF {
        match level {
            0 => {
                if self.is_dark {
                    ColorF::rgba(255, 255, 255, 0.045)
                } else {
                    ColorF::rgba(24, 25, 28, 0.055)
                }
            }
            1 => self.accent.with_alpha(0.24),
            2 => self.accent.with_alpha(0.48),
            3 => self.accent.with_alpha(0.74),
            _ => self.accent.with_alpha(0.98),
        }
    }

    /// Semantic color for Focus Quality Index (`0..=100`).
    pub const fn focus_score_color(&self, score: u8) -> ColorF {
        if score >= 75 {
            self.accent
        } else if score >= 50 {
            self.amber_text
        } else {
            self.danger
        }
    }

    /// Semantic color for daily context switch count.
    pub const fn switches_color(&self, switches: u32) -> ColorF {
        if switches > 75 {
            self.danger
        } else if switches > 45 {
            self.amber_text
        } else {
            self.text
        }
    }

    /// Crisp 45° passive-media hatch stripe color over `MediaMeeting` blocks.
    pub const fn passive_hatch_color(&self) -> ColorF {
        if self.is_dark {
            ColorF::rgba(255, 255, 255, 0.22)
        } else {
            ColorF::rgba(255, 255, 255, 0.36)
        }
    }
}

pub const THEME_PAPER: Theme = Theme {
    is_dark: false,
    caption_colorref: 0x00F0F4F5, // #F5F4F0
    bg: ColorF::rgb(245, 244, 240),
    surface: ColorF::rgb(255, 255, 255),
    surface_subtle: ColorF::rgb(236, 234, 227),
    hover: ColorF::rgb(230, 227, 218),
    tooltip_bg: ColorF::rgba(255, 255, 255, 0.97),
    border: ColorF::rgba(24, 25, 28, 0.09),
    grid: ColorF::rgba(24, 25, 28, 0.055),
    text: ColorF::rgb(24, 25, 28),
    sub: ColorF::rgb(94, 96, 104),
    muted: ColorF::rgb(100, 102, 111),
    accent: ColorF::rgb(27, 122, 94),
    accent_soft: ColorF::rgba(27, 122, 94, 0.11),
    amber: ColorF::rgb(184, 115, 20),
    amber_text: ColorF::rgb(156, 94, 11),
    amber_soft: ColorF::rgba(184, 115, 20, 0.12),
    danger: ColorF::rgb(192, 74, 62),
    danger_soft: ColorF::rgba(192, 74, 62, 0.11),
    cat_deep_focus: ColorF::rgb(27, 122, 94),       // #1B7A5E emerald
    cat_engineering: ColorF::rgb(43, 98, 140),      // #2B628C steel
    cat_design_writing: ColorF::rgb(190, 123, 22),  // #BE7B16 amber
    cat_research_web: ColorF::rgb(107, 94, 148),    // #6B5E94 violet
    cat_comms_chat: ColorF::rgb(194, 90, 71),       // #C25A47 coral
    cat_media_meeting: ColorF::rgb(138, 106, 78),   // #8A6A4E slate
    cat_uncategorized: ColorF::rgb(154, 150, 140),  // #9A968C muted
    swatch_rose: ColorF::rgb(184, 59, 102),         // #B83B66 rose
    swatch_teal: ColorF::rgb(28, 124, 125),         // #1C7C7D teal
    swatch_indigo: ColorF::rgb(63, 81, 154),        // #3F519A indigo
    pill_bg_top: ColorF::rgba(255, 255, 255, 0.95),
    pill_bg_bot: ColorF::rgba(246, 245, 240, 0.97),
    pill_bg_hover_top: ColorF::rgba(255, 255, 255, 0.99),
    pill_bg_hover_bot: ColorF::rgba(250, 249, 246, 0.99),
    pill_rim: ColorF::rgba(24, 25, 28, 0.12),
    pill_rim_hover: ColorF::rgba(27, 122, 94, 0.52),
    pill_rim_privacy: ColorF::rgba(184, 115, 20, 0.62),
    shadow_alpha: 0.42,
};

pub const THEME_OBSIDIAN: Theme = Theme {
    is_dark: true,
    caption_colorref: 0x00131110, // #101113
    bg: ColorF::rgb(16, 17, 19),
    surface: ColorF::rgb(23, 24, 28),
    surface_subtle: ColorF::rgb(19, 20, 23),
    hover: ColorF::rgb(33, 35, 41),
    tooltip_bg: ColorF::rgba(18, 19, 23, 0.97),
    border: ColorF::rgba(255, 255, 255, 0.08),
    grid: ColorF::rgba(255, 255, 255, 0.045),
    text: ColorF::rgb(236, 236, 239),
    sub: ColorF::rgb(152, 154, 162),
    muted: ColorF::rgb(151, 154, 165),
    accent: ColorF::rgb(63, 181, 142),
    accent_soft: ColorF::rgba(63, 181, 142, 0.14),
    amber: ColorF::rgb(224, 164, 75),
    amber_text: ColorF::rgb(224, 164, 75),
    amber_soft: ColorF::rgba(224, 164, 75, 0.15),
    danger: ColorF::rgb(223, 110, 98),
    danger_soft: ColorF::rgba(223, 110, 98, 0.15),
    cat_deep_focus: ColorF::rgb(63, 181, 142),      // #3FB58E emerald
    cat_engineering: ColorF::rgb(92, 151, 196),     // #5C97C4 steel
    cat_design_writing: ColorF::rgb(224, 164, 75),  // #E0A44B amber
    cat_research_web: ColorF::rgb(154, 141, 196),   // #9A8DC4 violet
    cat_comms_chat: ColorF::rgb(223, 122, 102),     // #DF7A66 coral
    cat_media_meeting: ColorF::rgb(179, 146, 116),  // #B39274 slate
    cat_uncategorized: ColorF::rgb(94, 96, 104),    // #5E6068 muted
    swatch_rose: ColorF::rgb(224, 108, 147),        // #E06C93 rose
    swatch_teal: ColorF::rgb(75, 182, 184),         // #4BB6B8 teal
    swatch_indigo: ColorF::rgb(123, 142, 219),      // #7B8EDB indigo
    pill_bg_top: ColorF::rgba(25, 26, 31, 0.94),
    pill_bg_bot: ColorF::rgba(17, 18, 21, 0.96),
    pill_bg_hover_top: ColorF::rgba(33, 35, 41, 0.97),
    pill_bg_hover_bot: ColorF::rgba(22, 23, 27, 0.98),
    pill_rim: ColorF::rgba(255, 255, 255, 0.11),
    pill_rim_hover: ColorF::rgba(63, 181, 142, 0.56),
    pill_rim_privacy: ColorF::rgba(224, 164, 75, 0.65),
    shadow_alpha: 1.00,
};

pub const fn theme_for(mode: ThemeMode) -> &'static Theme {
    match mode {
        ThemeMode::Paper => &THEME_PAPER,
        ThemeMode::Obsidian => &THEME_OBSIDIAN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daydial_core::card_svg::color_key_hex;
    use daydial_core::model::{FocusRole, CATEGORY_COLOR_KEYS};
    use daydial_core::rules::{create_custom_category, default_categories};

    fn color_to_hex(c: ColorF) -> String {
        format!(
            "#{:02X}{:02X}{:02X}",
            (c.r * 255.0).round() as u8,
            (c.g * 255.0).round() as u8,
            (c.b * 255.0).round() as u8
        )
    }

    #[test]
    fn wcag_aa_contrast_verified_for_both_themes() {
        for theme in [&THEME_PAPER, &THEME_OBSIDIAN] {
            let bg = theme.surface;
            assert!(
                theme.text.contrast_ratio(bg) >= 12.0,
                "primary text contrast too low"
            );
            assert!(
                theme.sub.contrast_ratio(bg) >= 4.5,
                "secondary text contrast < 4.5"
            );
            assert!(
                theme.accent.contrast_ratio(bg) >= 4.5,
                "accent emerald contrast < 4.5"
            );
            assert!(
                theme.amber_text.contrast_ratio(bg) >= 4.5,
                "amber_text contrast < 4.5"
            );
            assert!(
                theme.danger.contrast_ratio(bg) >= 4.5,
                "danger text contrast < 4.5"
            );
            // Verify every curated swatch pill has WCAG AA+ (>= 4.5:1) text contrast
            for key in CATEGORY_COLOR_KEYS.iter().copied().chain(std::iter::once("muted")) {
                let pill_bg = theme.palette_soft(key).over(bg);
                let fg = theme.palette_text(key);
                let ratio = fg.contrast_ratio(pill_bg);
                assert!(
                    ratio >= 4.5,
                    "swatch '{key}' (dark={}) pill text contrast {ratio:.2} < 4.5",
                    theme.is_dark
                );
            }
        }
    }

    #[test]
    fn palette_colors_match_card_svg_pixel_for_pixel() {
        for theme in [&THEME_PAPER, &THEME_OBSIDIAN] {
            for key in CATEGORY_COLOR_KEYS.iter().copied().chain(std::iter::once("muted")) {
                let expected = color_key_hex(key, theme.is_dark);
                let actual = color_to_hex(theme.palette_color(key));
                assert_eq!(
                    actual, expected,
                    "mismatch for swatch '{key}' dark={}",
                    theme.is_dark
                );
            }
        }
    }

    #[test]
    fn category_def_resolves_custom_and_builtin_swatches() {
        let mut rules = RulesConfig {
            categories: default_categories(),
            ..Default::default()
        };
        let study = create_custom_category(&mut rules, "学习", "teal", FocusRole::Deep);
        for mode in [ThemeMode::Paper, ThemeMode::Obsidian] {
            let t = theme_for(mode);
            assert_eq!(
                t.category_def_color(&rules, Category::Uncategorized, Some(&study.id)),
                t.palette_color("teal")
            );
            assert_eq!(
                t.category_def_color(&rules, Category::Engineering, None),
                t.palette_color("steel")
            );
            for cat in Category::ALL {
                let c = t.category_color(cat);
                assert!(c.a > 0.0);
            }
            for lvl in 0..=4 {
                let c = t.heatmap_level_color(lvl);
                assert!(c.a > 0.0);
            }
        }
    }
}
