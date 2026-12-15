//! Standalone zero-dependency Swiss-Chronometer `720×480` (3:2) Shareable Focus Card SVG generator.
//!
//! Calibrated against `docs/DESIGN.md` Section 1.2, 1.3, 1.4, and 4.6 for both
//! Light (`Warm Paper & Ink`) and Dark (`Obsidian Studio`) palettes, with zero-leak
//! Privacy Mode (`P`) enforcement and well-formed XML escaping.

use std::f64::consts::PI;
use std::fmt::Write as _;

use crate::analytics::{deep_ratio_pct, format_hhmm};
use crate::model::{Category, FocusCardData, ReportScope, ThemeMode};
use crate::privacy::Redactor;
use crate::report::{format_duration, format_duration_badge};

struct CardPalette {
    bg: &'static str,
    surface: &'static str,
    well: &'static str,
    border: &'static str,
    grid: &'static str,
    text: &'static str,
    sub: &'static str,
    muted: &'static str,
    accent: &'static str,
    amber: &'static str,
    amber_text: &'static str,
    amber_soft: &'static str,
    hatch_stroke: &'static str,
    shadow_opacity: &'static str,
    is_dark: bool,
}

const PALETTE_PAPER: CardPalette = CardPalette {
    bg: "#F5F4F0",
    surface: "#FFFFFF",
    well: "#ECEAE3",
    border: "#E3E1DA",
    grid: "#EFECE5",
    text: "#18191C",
    sub: "#5E6068",
    muted: "#8C8D94",
    accent: "#1B7A5E",
    amber: "#B87314",
    amber_text: "#9C5E0B",
    amber_soft: "#F6ECDC",
    hatch_stroke: "rgba(255,255,255,0.38)",
    shadow_opacity: "0.08",
    is_dark: false,
};

const PALETTE_OBSIDIAN: CardPalette = CardPalette {
    bg: "#101113",
    surface: "#17181C",
    well: "#131417",
    border: "#282A30",
    grid: "#22242B",
    text: "#ECECEF",
    sub: "#989AA2",
    muted: "#62656E",
    accent: "#3FB58E",
    amber: "#E0A44B",
    amber_text: "#E0A44B",
    amber_soft: "#2D2518",
    hatch_stroke: "rgba(255,255,255,0.22)",
    shadow_opacity: "0.35",
    is_dark: true,
};

/// Map any of the 9 curated Swiss dual-theme swatch keys (plus `"muted"`)
/// to its calibrated Light (`Paper`) or Dark (`Obsidian`) hex color.
pub fn color_key_hex(color_key: &str, is_dark: bool) -> &'static str {
    match (color_key.trim().to_ascii_lowercase().as_str(), is_dark) {
        ("steel", false) => "#2B628C",
        ("steel", true) => "#5C97C4",
        ("amber", false) => "#BE7B16",
        ("amber", true) => "#E0A44B",
        ("violet", false) => "#6B5E94",
        ("violet", true) => "#9A8DC4",
        ("coral", false) => "#C25A47",
        ("coral", true) => "#DF7A66",
        ("slate", false) => "#8A6A4E",
        ("slate", true) => "#B39274",
        ("rose", false) => "#B83B66",
        ("rose", true) => "#E06C93",
        ("emerald", false) => "#1B7A5E",
        ("emerald", true) => "#3FB58E",
        ("teal", false) => "#1C7C7D",
        ("teal", true) => "#4BB6B8",
        ("indigo", false) => "#3F519A",
        ("indigo", true) => "#7B8EDB",
        ("muted", false) => "#9A968C",
        ("muted", true) => "#5E6068",
        (_, false) => "#9A968C",
        (_, true) => "#5E6068",
    }
}

fn category_hex(cat: Category, is_dark: bool) -> &'static str {
    match (cat, is_dark) {
        (Category::DeepFocus, d) => color_key_hex("emerald", d),
        (Category::Engineering, d) => color_key_hex("steel", d),
        (Category::DesignWriting, d) => color_key_hex("amber", d),
        (Category::ResearchWeb, d) => color_key_hex("violet", d),
        (Category::CommsChat, d) => color_key_hex("coral", d),
        (Category::MediaMeeting, d) => color_key_hex("slate", d),
        (Category::Uncategorized, d) => color_key_hex("muted", d),
        (Category::IdleAfk, false) => "#ECEAE3",
        (Category::IdleAfk, true) => "#131417",
    }
}

fn resolve_card_category_hex(
    card: &FocusCardData,
    cat: Category,
    cat_id: Option<&str>,
    is_dark: bool,
) -> &'static str {
    if let Some(id) = cat_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(key) = card.category_colors.get(id) {
            return color_key_hex(key, is_dark);
        }
    }
    if let Some(key) = card.category_colors.get(cat.builtin_id()) {
        return color_key_hex(key, is_dark);
    }
    category_hex(cat, is_dark)
}

/// Render a standalone, self-contained `720×480` (3:2) Swiss-Chronometer Focus Card SVG.
pub fn render_focus_card_svg(card: &FocusCardData, theme: ThemeMode) -> String {
    let p = if theme.is_light() {
        &PALETTE_PAPER
    } else {
        &PALETTE_OBSIDIAN
    };

    let is_en = card.language.is_en();

    // Defensive zero-leak enforcement if caller set `privacy_mode = true` on unredacted data
    let safe_projects: Vec<(String, Category, u32, u8)> = if card.privacy_mode && !card.redacted {
        let mut redactor = Redactor::new(true, card.language);
        card.top_projects
            .iter()
            .take(3)
            .map(|(name, cat, secs, pct)| (redactor.project(name), *cat, *secs, *pct))
            .collect()
    } else {
        card.top_projects.iter().take(3).cloned().collect()
    };

    let ui_font = "Segoe UI Variable Text, Segoe UI, Microsoft YaHei UI, sans-serif";
    let mono_font = "Cascadia Mono, Cascadia Code, Consolas, monospace";

    let mut svg = String::with_capacity(8192);

    let _ = write!(
        svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 720 480" width="720" height="480" role="img" aria-label="DayDial Focus Card">
  <defs>
    <clipPath id="card-clip">
      <rect x="16" y="16" width="688" height="448" rx="14"/>
    </clipPath>
    <clipPath id="ribbon-clip">
      <rect x="40" y="216" width="640" height="34" rx="6"/>
    </clipPath>
    <filter id="card-shadow" x="-5%" y="-5%" width="110%" height="114%">
      <feDropShadow dx="0" dy="4" stdDeviation="7" flood-color="#000000" flood-opacity="{shadow_opacity}"/>
    </filter>
    <pattern id="passive-hatch" width="6" height="6" patternTransform="rotate(45 0 0)" patternUnits="userSpaceOnUse">
      <line x1="0" y1="0" x2="0" y2="6" stroke="{hatch}" stroke-width="1.2"/>
    </pattern>
  </defs>
  <!-- Editorial Mat & Elevated Chronometer Card -->
  <rect x="0" y="0" width="720" height="480" rx="16" fill="{bg}"/>
  <rect x="16" y="16" width="688" height="448" rx="14" fill="{surface}" stroke="{border}" stroke-width="1" filter="url(#card-shadow)"/>
"##,
        shadow_opacity = p.shadow_opacity,
        hatch = p.hatch_stroke,
        bg = p.bg,
        surface = p.surface,
        border = p.border,
    );

    // Privacy Mode 3.5px Chronograph Amber top hairline (clipped to rounded card corners)
    if card.privacy_mode {
        let _ = writeln!(
            svg,
            r#"  <g clip-path="url(#card-clip)"><rect x="16" y="16" width="688" height="3.5" fill="{}"/></g>"#,
            p.amber
        );
    }

    // ------------------------------------------------------------------------
    // Header Row: DayDial Chronometer Mark + Wordmark + Scope + Date + Privacy Badge
    // ------------------------------------------------------------------------
    draw_brand_mark(&mut svg, 52.0, 48.0, p, card.privacy_mode);

    let scope_tag = match card.scope {
        ReportScope::Daily => "DAILY",
        ReportScope::Custom => "RANGE",
        ReportScope::Weekly if card.is_custom_range => "RANGE",
        ReportScope::Weekly => "WEEKLY",
    };
    let _ = write!(
        svg,
        r#"  <text x="72" y="53.5" fill="{text}" font-family="{ui}" font-size="16" font-weight="700" letter-spacing="1.4">DAYDIAL</text>
  <rect x="166" y="38" width="54" height="20" rx="10" fill="{well}" stroke="{border}" stroke-width="0.8"/>
  <text x="193" y="51.5" fill="{sub}" font-family="{mono}" font-size="9.5" font-weight="600" text-anchor="middle" letter-spacing="0.8">{scope}</text>
"#,
        text = p.text,
        ui = ui_font,
        well = p.well,
        border = p.border,
        sub = p.sub,
        mono = mono_font,
        scope = scope_tag,
    );

    let show_sensitive_badge = !card.privacy_mode && card.sensitive_redacted_count > 0;
    let date_x = if card.privacy_mode {
        564
    } else if show_sensitive_badge {
        526
    } else {
        678
    };
    let _ = writeln!(
        svg,
        r#"  <text x="{date_x}" y="52.5" fill="{sub}" font-family="{mono}" font-size="12" font-weight="500" text-anchor="end">{date}</text>"#,
        sub = p.sub,
        mono = mono_font,
        date = escape_xml(&card.date_label),
    );

    if card.privacy_mode {
        let priv_badge = if is_en { "REDACTED · P" } else { "已脱敏 · P" };
        let _ = write!(
            svg,
            r#"  <rect x="576" y="36" width="104" height="24" rx="12" fill="{amber_soft}" stroke="{amber}" stroke-width="1"/>
  <circle cx="590" cy="48" r="3" fill="{amber}"/>
  <text x="634" y="52" fill="{amber_text}" font-family="{ui}" font-size="10" font-weight="600" text-anchor="middle">{priv_badge}</text>
"#,
            amber_soft = p.amber_soft,
            amber = p.amber,
            amber_text = p.amber_text,
            ui = ui_font,
            priv_badge = priv_badge,
        );
    } else if show_sensitive_badge {
        let badge_txt = if is_en {
            format!("{} SENSITIVE MASKED", card.sensitive_redacted_count)
        } else {
            format!("已匿名 {} 个敏感项目", card.sensitive_redacted_count)
        };
        let _ = write!(
            svg,
            r#"  <rect x="536" y="36" width="144" height="24" rx="12" fill="{amber_soft}" stroke="{amber}" stroke-width="1"/>
  <circle cx="549" cy="48" r="3" fill="{amber}"/>
  <text x="613" y="52" fill="{amber_text}" font-family="{ui}" font-size="10" font-weight="600" text-anchor="middle">{badge}</text>
"#,
            amber_soft = p.amber_soft,
            amber = p.amber,
            amber_text = p.amber_text,
            ui = ui_font,
            badge = escape_xml(&badge_txt),
        );
    }

    let _ = writeln!(
        svg,
        r#"  <line x1="40" y1="74" x2="680" y2="74" stroke="{}" stroke-width="1"/>"#,
        p.border
    );

    // ------------------------------------------------------------------------
    // Hero Telemetry Row: Active Time | Longest Deep Block | Deep Ratio Ring
    // ------------------------------------------------------------------------
    let active_str = format_duration(card.active_secs);
    let deep_str = format_duration(card.deep_focus_secs);
    let deep_pct = if card.deep_pct == 0 && card.active_secs > 0 && card.deep_focus_secs > 0 {
        deep_ratio_pct(card.deep_focus_secs, card.active_secs)
    } else {
        card.deep_pct.min(100)
    };
    let longest_str = if card.longest_deep_secs > 0 {
        format_duration_badge(card.longest_deep_secs)
    } else {
        "—".to_string()
    };
    let longest_win = if card.longest_deep_window.trim().is_empty() {
        "—".to_string()
    } else {
        card.longest_deep_window.clone()
    };

    let active_sub = if !card.deep_blocks.is_empty() {
        if is_en {
            let n = card.deep_blocks.len();
            if n == 1 {
                "1 deep focus block".to_string()
            } else {
                format!("{n} deep focus blocks")
            }
        } else {
            format!("含 {} 段深度专注", card.deep_blocks.len())
        }
    } else if card.deep_focus_secs > 0 {
        if is_en {
            format!("Deep focus {deep_str}")
        } else {
            format!("深度专注 {deep_str}")
        }
    } else if is_en {
        "No 25m+ deep block yet".to_string()
    } else {
        "暂无达标深度块".to_string()
    };

    // Col 1: Active Time
    let col1_hdr = if is_en {
        "ACTIVE TIME"
    } else {
        "活跃时长 · ACTIVE TIME"
    };
    let _ = write!(
        svg,
        r#"  <text x="42" y="101" fill="{muted}" font-family="{ui}" font-size="10.5" font-weight="500">{col1_hdr}</text>
  <text x="42" y="137" fill="{text}" font-family="{mono}" font-size="31" font-weight="600">{active}</text>
  <text x="42" y="159" fill="{sub_col}" font-family="{ui}" font-size="12" font-weight="500">{active_sub}</text>
  <line x1="248" y1="92" x2="248" y2="164" stroke="{grid}" stroke-width="1"/>
"#,
        muted = p.muted,
        ui = ui_font,
        col1_hdr = col1_hdr,
        text = p.text,
        mono = mono_font,
        active = escape_xml(&active_str),
        sub_col = if card.deep_focus_secs > 0 { p.accent } else { p.sub },
        active_sub = escape_xml(&active_sub),
        grid = p.grid,
    );

    // Col 2: Longest Deep Block
    let longest_color = if card.longest_deep_secs > 0 {
        p.accent
    } else {
        p.text
    };
    let col2_hdr = if is_en {
        "LONGEST DEEP BLOCK"
    } else {
        "最长连续专注 · LONGEST DEEP"
    };
    let _ = write!(
        svg,
        r#"  <text x="270" y="101" fill="{muted}" font-family="{ui}" font-size="10.5" font-weight="500">{col2_hdr}</text>
  <text x="270" y="137" fill="{lcol}" font-family="{mono}" font-size="31" font-weight="600">{longest}</text>
  <text x="270" y="159" fill="{sub}" font-family="{mono}" font-size="12">{win}</text>
  <line x1="484" y1="92" x2="484" y2="164" stroke="{grid}" stroke-width="1"/>
"#,
        muted = p.muted,
        ui = ui_font,
        col2_hdr = col2_hdr,
        lcol = longest_color,
        mono = mono_font,
        longest = escape_xml(&longest_str),
        sub = p.sub,
        win = escape_xml(&longest_win),
        grid = p.grid,
    );

    // Col 3: Factual Deep Focus Ratio Radial Gauge (`deep_focus_secs / active_secs`)
    let r = 29.0_f64;
    let cx = 536.0_f64;
    let cy = 128.0_f64;
    let circ = 2.0 * PI * r;
    let frac = (deep_pct as f64) / 100.0;
    let dash_offset = circ * (1.0 - frac);
    let ring_col = if deep_pct > 0 { p.accent } else { p.muted };
    let ring_font_size = if deep_pct >= 100 { "16.5" } else { "18.5" };
    let deep_share_lbl = if is_en { "Deep Share" } else { "深度占比" };
    let sw_lbl = if is_en {
        format!("{} switches", card.context_switches)
    } else {
        format!("切换 {} 次", card.context_switches)
    };

    let _ = write!(
        svg,
        r#"  <circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="none" stroke="{grid}" stroke-width="5.5"/>
  <circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="none" stroke="{rcol}" stroke-width="5.5" stroke-linecap="round" stroke-dasharray="{circ:.2}" stroke-dashoffset="{off:.2}" transform="rotate(-90 {cx:.1} {cy:.1})"/>
  <text x="{cx:.1}" y="{pct_y:.1}" fill="{text}" font-family="{mono}" font-size="{rfsize}" font-weight="700" text-anchor="middle">{deep_pct}%</text>
  <text x="580" y="110" fill="{muted}" font-family="{ui}" font-size="10.5">{deep_share_lbl}</text>
  <text x="580" y="133" fill="{dcol}" font-family="{mono}" font-size="15" font-weight="600">{deep}</text>
  <text x="580" y="153" fill="{sub}" font-family="{mono}" font-size="11">{sw_lbl}</text>
"#,
        cx = cx,
        cy = cy,
        r = r,
        grid = p.grid,
        rcol = ring_col,
        circ = circ,
        off = dash_offset,
        pct_y = cy + 6.5,
        text = p.text,
        mono = mono_font,
        rfsize = ring_font_size,
        deep_pct = deep_pct,
        muted = p.muted,
        ui = ui_font,
        deep_share_lbl = deep_share_lbl,
        dcol = if card.deep_focus_secs > 0 { p.accent } else { p.text },
        deep = escape_xml(&deep_str),
        sub = p.sub,
        sw_lbl = escape_xml(&sw_lbl),
    );

    // ------------------------------------------------------------------------
    // Precision Horizontal Timeline Ribbon (x=40..680, y=184..274)
    // ------------------------------------------------------------------------
    draw_timeline_ribbon(&mut svg, card, p, mono_font, ui_font);

    // ------------------------------------------------------------------------
    // Top 3 Projects Horizontal Bar Chart (x=40..680, y=288..414)
    // ------------------------------------------------------------------------
    let proj_hdr = if is_en {
        "TOP PROJECTS"
    } else {
        "主要项目投入 · TOP PROJECTS"
    };
    let proj_meta = if is_en {
        format!("Deep {deep_pct}% · {} switches", card.context_switches)
    } else {
        format!("深度占比 {deep_pct}% · 切换 {} 次", card.context_switches)
    };
    let _ = write!(
        svg,
        r#"  <text x="40" y="302" fill="{sub}" font-family="{ui}" font-size="11" font-weight="600">{proj_hdr}</text>
  <text x="680" y="302" fill="{muted}" font-family="{mono}" font-size="10.5" text-anchor="end">{proj_meta}</text>
"#,
        sub = p.sub,
        ui = ui_font,
        proj_hdr = proj_hdr,
        muted = p.muted,
        mono = mono_font,
        proj_meta = escape_xml(&proj_meta),
    );

    if safe_projects.is_empty() {
        let empty_proj = if is_en {
            "No project attribution recorded"
        } else {
            "暂无项目归属记录"
        };
        let _ = writeln!(
            svg,
            r#"  <rect x="40" y="320" width="640" height="78" rx="8" fill="{well}" stroke="{border}" stroke-width="0.8"/>
  <text x="360" y="363" fill="{muted}" font-family="{ui}" font-size="12" text-anchor="middle">{empty_proj}</text>"#,
            well = p.well,
            border = p.border,
            muted = p.muted,
            ui = ui_font,
            empty_proj = empty_proj,
        );
    } else {
        let max_secs = safe_projects
            .iter()
            .map(|(_, _, s, _)| *s)
            .max()
            .unwrap_or(1)
            .max(1);

        for (idx, (name, cat, secs, share_pct)) in safe_projects.iter().enumerate() {
            let row_y = 320.0 + (idx as f64) * 32.0;
            let cat_id = card
                .top_project_category_ids
                .get(idx)
                .and_then(|o| o.as_deref());
            let cat_col = resolve_card_category_hex(card, *cat, cat_id, p.is_dark);
            let bar_track_x = 228.0_f64;
            let bar_track_w = 320.0_f64;
            let fill_w = ((*secs as f64 / max_secs as f64) * bar_track_w).clamp(8.0, bar_track_w);
            let label = truncate_chars(name, 18);

            let _ = write!(
                svg,
                r#"  <circle cx="46" cy="{dot_y:.1}" r="4" fill="{cat_col}"/>
  <text x="58" y="{txt_y:.1}" fill="{text}" font-family="{ui}" font-size="12.5" font-weight="600">{name}</text>
  <rect x="{bx:.1}" y="{by:.1}" width="{bw:.1}" height="9" rx="4.5" fill="{well}"/>
  <rect x="{bx:.1}" y="{by:.1}" width="{fw:.1}" height="9" rx="4.5" fill="{cat_col}"/>
  <text x="630" y="{txt_y:.1}" fill="{text}" font-family="{mono}" font-size="12" font-weight="600" text-anchor="end">{dur}</text>
  <text x="680" y="{txt_y:.1}" fill="{sub}" font-family="{mono}" font-size="11" text-anchor="end">{pct}%</text>
"#,
                dot_y = row_y + 7.5,
                cat_col = cat_col,
                txt_y = row_y + 11.5,
                text = p.text,
                ui = ui_font,
                name = escape_xml(&label),
                bx = bar_track_x,
                by = row_y + 3.0,
                bw = bar_track_w,
                well = p.well,
                fw = fill_w,
                mono = mono_font,
                dur = escape_xml(&format_duration(*secs)),
                sub = p.sub,
                pct = share_pct,
            );
        }
    }

    // ------------------------------------------------------------------------
    // Clean Swiss Colophon Footer (factual, zero marketing copy)
    // ------------------------------------------------------------------------
    let footer_dot = if card.privacy_mode || show_sensitive_badge {
        p.amber
    } else {
        p.accent
    };
    let footer_left = if is_en {
        format!(
            "DAYDIAL · Deep {deep_str} · {} switches",
            card.context_switches
        )
    } else {
        format!(
            "DAYDIAL · 深度 {deep_str} · 切换 {} 次",
            card.context_switches
        )
    };

    let _ = write!(
        svg,
        r#"  <line x1="40" y1="422" x2="680" y2="422" stroke="{border}" stroke-width="1"/>
  <circle cx="45" cy="441" r="3" fill="{fdot}"/>
  <text x="56" y="445" fill="{muted}" font-family="{mono}" font-size="11">{fleft}</text>
"#,
        border = p.border,
        fdot = footer_dot,
        muted = p.muted,
        mono = mono_font,
        fleft = escape_xml(&footer_left),
    );
    let footer_right = if card.privacy_mode {
        if is_en {
            "Redacted · GitHub · Yanagi42/daydial".to_string()
        } else {
            "已脱敏 · GitHub · Yanagi42/daydial".to_string()
        }
    } else if show_sensitive_badge {
        if is_en {
            format!(
                "{} sensitive masked · GitHub · Yanagi42/daydial",
                card.sensitive_redacted_count
            )
        } else {
            format!(
                "已匿名 {} 个敏感项目 · GitHub · Yanagi42/daydial",
                card.sensitive_redacted_count
            )
        }
    } else {
        "GitHub · Yanagi42/daydial".to_string()
    };
    let _ = writeln!(
        svg,
        r#"  <text x="680" y="445" fill="{muted}" font-family="{mono}" font-size="10.5" text-anchor="end">{fright}</text>"#,
        muted = p.muted,
        mono = mono_font,
        fright = escape_xml(&footer_right),
    );
    svg.push_str("</svg>\n");

    svg
}

fn draw_brand_mark(svg: &mut String, cx: f64, cy: f64, p: &CardPalette, privacy: bool) {
    let arc_col = if privacy { p.amber } else { "#1B7A5E" };
    let tip_col = if p.is_dark { "#E0A44B" } else { "#B87314" };

    // 235° clockwise arc starting at 12 o'clock (-90° -> +145°) with r = 5.7
    let r = 5.7_f64;
    let start_rad = -PI / 2.0;
    let end_rad = (-90.0 + 235.0_f64).to_radians();
    let x0 = cx + r * start_rad.cos();
    let y0 = cy + r * start_rad.sin();
    let x1 = cx + r * end_rad.cos();
    let y1 = cy + r * end_rad.sin();

    let _ = write!(
        svg,
        r##"  <circle cx="{cx:.1}" cy="{cy:.1}" r="11" fill="#18191C"/>"##
    );
    if p.is_dark {
        let _ = write!(
            svg,
            r##"  <circle cx="{cx:.1}" cy="{cy:.1}" r="10.6" fill="none" stroke="rgba(255,255,255,0.16)" stroke-width="0.9"/>"##
        );
    }
    let _ = write!(
        svg,
        r##"
  <circle cx="{cx:.1}" cy="{cy:.1}" r="8.4" fill="#F5F4F0"/>
  <line x1="{cx:.1}" y1="{t0:.1}" x2="{cx:.1}" y2="{t1:.1}" stroke="#18191C" stroke-width="1.2" stroke-linecap="round"/>
  <circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="none" stroke="#DCD9CF" stroke-width="2.0"/>
  <path d="M {x0:.2} {y0:.2} A {r:.2} {r:.2} 0 1 1 {x1:.2} {y1:.2}" fill="none" stroke="{arc_col}" stroke-width="2.2" stroke-linecap="round"/>
  <circle cx="{x1:.2}" cy="{y1:.2}" r="1.4" fill="{tip_col}"/>
  <circle cx="{cx:.1}" cy="{cy:.1}" r="1.6" fill="#18191C"/>
"##,
        t0 = cy - 7.3,
        t1 = cy - 5.5,
    );
}

fn draw_timeline_ribbon(
    svg: &mut String,
    card: &FocusCardData,
    p: &CardPalette,
    mono_font: &str,
    ui_font: &str,
) {
    let rx = 40.0_f64;
    let rw = 640.0_f64;
    let ry = 216.0_f64;
    let rh = 34.0_f64;

    if !card.period_bars.is_empty() {
        let bars = card.activity_columns();
        let peak = bars.iter().map(|b| b.1).max().unwrap_or(0).max(1) as f64;
        let step = rw / bars.len() as f64;
        // Draw dashed reference gridline behind bars so it never cuts across bar fills
        let mid_y = ry + rh * 0.5;
        let base_y = ry + rh;
        let _ = writeln!(
            svg,
            r#"  <line x1="{rx:.1}" y1="{mid_y:.1}" x2="{x2:.1}" y2="{mid_y:.1}" stroke="{grid}" stroke-width="1" stroke-dasharray="3 3"/>
  <line x1="{rx:.1}" y1="{base_y:.1}" x2="{x2:.1}" y2="{base_y:.1}" stroke="{border}" stroke-width="1"/>"#,
            x2 = rx + rw,
            grid = p.grid,
            border = p.border,
        );
        for (i, (date, active, deep)) in bars.iter().enumerate() {
            let mid = rx + (i as f64 + 0.5) * step;
            let width = (step * 0.78).clamp(3.0, 44.0);
            let left = mid - width * 0.5;
            for (value, color) in [(*active, p.grid), (*deep, p.accent)] {
                if value == 0 {
                    continue;
                }
                let h = (rh * value as f64 / peak).max(2.0);
                let y = ry + rh - h;
                let _ = writeln!(svg, r#"  <rect x="{left:.1}" y="{y:.1}" width="{width:.1}" height="{h:.1}" rx="2" fill="{color}"/>"#);
            }
            if i % bars.len().div_ceil(8) == 0 {
                let _ = writeln!(svg, r#"  <text x="{mid:.1}" y="266" fill="{}" font-family="{mono_font}" font-size="10" text-anchor="middle">{}</text>"#, p.muted, escape_xml(date));
            }
        }
        return;
    }

    let (start_h, end_h) = card.hour_window();
    let win_start = (start_h * 3600) as f64;
    let win_span = ((end_h - start_h).max(1) * 3600) as f64;

    let map_x = |sod: u32| -> f64 {
        let clamped = (sod as f64).clamp(win_start, win_start + win_span);
        rx + ((clamped - win_start) / win_span) * rw
    };

    // Overhead Deep Focus drafting brackets (y = 194..213)
    let mut last_label_right = -100.0_f64;
    for blk in &card.deep_blocks {
        let x0 = map_x(blk.start_sod);
        let x1 = map_x(blk.end_sod);
        if x1 - x0 < 6.0 {
            continue;
        }
        let mid = (x0 + x1) * 0.5;
        let _ = write!(
            svg,
            r#"  <path d="M {x0:.1} 212 L {x0:.1} 206 L {x1:.1} 206 L {x1:.1} 212" fill="none" stroke="{acc}" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>
"#,
            acc = p.accent,
        );
        let lbl = format_duration_badge(blk.focus_secs);
        let est_w = (lbl.len() as f64) * 6.5 + 10.0;
        if x1 - x0 >= 22.0 && mid - est_w * 0.5 > last_label_right + 4.0 {
            let _ = write!(
                svg,
                r#"  <rect x="{lx:.1}" y="196" width="{lw:.1}" height="14" rx="4" fill="{surface}"/>
  <text x="{mid:.1}" y="206.5" fill="{acc}" font-family="{mono}" font-size="9.5" font-weight="600" text-anchor="middle">{lbl}</text>
"#,
                lx = mid - est_w * 0.5,
                lw = est_w,
                surface = p.surface,
                acc = p.accent,
                mono = mono_font,
                lbl = escape_xml(&lbl),
            );
            last_label_right = mid + est_w * 0.5;
        }
    }

    // Track well
    let _ = writeln!(
        svg,
        r#"  <rect x="{rx:.1}" y="{ry:.1}" width="{rw:.1}" height="{rh:.1}" rx="6" fill="{well}" stroke="{border}" stroke-width="1"/>"#,
        well = p.well,
        border = p.border,
    );

    // Hourly gridlines + Activity blocks clipped cleanly to ribbon track
    let _ = writeln!(svg, r#"  <g clip-path="url(#ribbon-clip)">"#);
    for h in (start_h + 1)..end_h {
        let gx = map_x(h * 3600);
        let _ = writeln!(
            svg,
            r#"    <line x1="{gx:.1}" y1="{y0:.1}" x2="{gx:.1}" y2="{y1:.1}" stroke="{grid}" stroke-width="1"/>"#,
            y0 = ry + 1.0,
            y1 = ry + rh - 1.0,
            grid = p.grid,
        );
    }

    for tb in &card.timeline_blocks {
        let bx0 = map_x(tb.start_sod);
        let bx1 = map_x(tb.end_sod);
        let bw = (bx1 - bx0).max(2.0);
        if tb.state.is_away() || tb.category.is_idle() {
            if bw >= 8.0 {
                let _ = writeln!(
                    svg,
                    r#"    <line x1="{x0:.1}" y1="{ym:.1}" x2="{x1:.1}" y2="{ym:.1}" stroke="{muted}" stroke-opacity="0.38" stroke-width="1.2" stroke-dasharray="2.5 3.5"/>"#,
                    x0 = bx0 + 2.0,
                    x1 = bx1 - 2.0,
                    ym = ry + rh * 0.5,
                    muted = p.muted,
                );
            }
            continue;
        }
        let col = resolve_card_category_hex(card, tb.category, tb.category_id.as_deref(), p.is_dark);
        let _ = writeln!(
            svg,
            r#"    <rect x="{bx0:.1}" y="{by:.1}" width="{bw:.1}" height="26" rx="2.5" fill="{col}"/>"#,
            by = ry + 4.0,
        );
        if tb.state.is_passive_or_meeting() {
            let _ = writeln!(
                svg,
                r#"    <rect x="{bx0:.1}" y="{by:.1}" width="{bw:.1}" height="26" rx="2.5" fill="url(#passive-hatch)"/>"#,
                by = ry + 4.0,
            );
        }
        if tb.is_deep_focus {
            let _ = writeln!(
                svg,
                r#"    <rect x="{bx0:.1}" y="{by:.1}" width="{bw:.1}" height="3" rx="1" fill="{acc}"/>"#,
                by = ry + 4.0,
                acc = p.accent,
            );
        }
    }
    let _ = writeln!(svg, "  </g>");

    if !card.timeline_blocks.iter().any(|b| !b.state.is_away() && !b.category.is_idle()) {
        let empty_tl = if card.language.is_en() {
            "No timeline activity recorded"
        } else {
            "当日暂无时间轴记录"
        };
        let _ = writeln!(
            svg,
            r#"  <text x="360" y="237" fill="{muted}" font-family="{ui}" font-size="11" text-anchor="middle">{empty_tl}</text>"#,
            muted = p.muted,
            ui = ui_font,
            empty_tl = empty_tl,
        );
    }

    // Time axis ticks every 2 hours
    let step = if end_h - start_h > 14 { 3 } else { 2 };
    let mut h = start_h;
    while h <= end_h {
        let tx = map_x(h * 3600);
        let anchor = if h == start_h {
            "start"
        } else if h == end_h {
            "end"
        } else {
            "middle"
        };
        let label = if h == 24 {
            "24:00".to_string()
        } else {
            format_hhmm(h * 3600)
        };
        let _ = writeln!(
            svg,
            r#"  <text x="{tx:.1}" y="266" fill="{muted}" font-family="{mono}" font-size="10" text-anchor="{anchor}">{label}</text>"#,
            muted = p.muted,
            mono = mono_font,
        );
        h += step;
    }
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DeepFocusBlock, SegmentState, TimelineBlock};

    fn sample_card(privacy_mode: bool) -> FocusCardData {
        FocusCardData {
            scope: ReportScope::Daily,
            date_label: "2026-12-01 · 周二".into(),
            active_secs: 24_120,
            deep_focus_secs: 15_480,
            deep_pct: 64,
            longest_deep_secs: 5220,
            longest_deep_window: "09:42–11:09".into(),
            focus_score: 86,
            context_switches: 28,
            privacy_mode,
            sensitive_redacted_count: 0,
            redacted: false,
            period_bars: Vec::new(),
            is_custom_range: false,
            timeline_blocks: vec![
                TimelineBlock {
                    start_sod: 9 * 3600 + 42 * 60,
                    end_sod: 11 * 3600 + 9 * 60,
                    start_unix: 0,
                    end_unix: 5220,
                    duration_secs: 5220,
                    category: Category::Engineering,
                    category_id: Some("engineering".into()),
                    state: SegmentState::Active,
                    app_name: "VS Code".into(),
                    app_exe: "Code.exe".into(),
                    project: Some("secret-corp-x".into()),
                    domain: None,
                    title_sample: "TopSecretTitle & <XML>".into(),
                    note: None,
                    is_manual: false,
                    is_deep_focus: true,
                    is_distraction: false,
                    switches_inside: 0,
                },
                TimelineBlock {
                    start_sod: 13 * 3600 + 26 * 60,
                    end_sod: 14 * 3600 + 10 * 60,
                    start_unix: 13440,
                    end_unix: 16080,
                    duration_secs: 2640,
                    category: Category::MediaMeeting,
                    category_id: Some("media_meeting".into()),
                    state: SegmentState::Meeting,
                    app_name: "Tencent Meeting".into(),
                    app_exe: "wemeetapp.exe".into(),
                    project: None,
                    domain: None,
                    title_sample: "Secret Sync".into(),
                    note: None,
                    is_manual: false,
                    is_deep_focus: false,
                    is_distraction: false,
                    switches_inside: 0,
                },
            ],
            deep_blocks: vec![DeepFocusBlock {
                start_ts: 0,
                end_ts: 5220,
                start_sod: 9 * 3600 + 42 * 60,
                end_sod: 11 * 3600 + 9 * 60,
                focus_secs: 5220,
                total_span_secs: 5220,
                primary_project: Some("secret-corp-x".into()),
                primary_category: Category::Engineering,
                interruption_count: 0,
            }],
            top_projects: vec![
                ("secret & <A>".into(), Category::Engineering, 12_000, 50),
                ("secret-project-y".into(), Category::DesignWriting, 6_000, 25),
            ],
            top_project_category_ids: vec![
                Some("engineering".into()),
                Some("design_writing".into()),
            ],
            category_colors: std::collections::BTreeMap::new(),
            language: crate::model::LanguageMode::Auto,
        }
    }

    #[test]
    fn svg_card_renders_light_and_dark_well_formed_and_zero_leak_in_privacy_mode() {
        let light = render_focus_card_svg(&sample_card(false), ThemeMode::Paper);
        assert!(light.starts_with("<svg "));
        assert!(light.trim_end().ends_with("</svg>"));
        assert!(light.contains("viewBox=\"0 0 720 480\""));
        assert!(light.contains("#F5F4F0"));
        assert!(light.contains("#1B7A5E"));
        assert!(light.contains("09:42–11:09"));
        assert!(light.contains("87m"));
        assert!(light.contains("64%"));
        assert!(light.contains("深度占比"));
        assert!(light.contains("DAYDIAL · 深度 4h 18m · 切换 28 次"));
        assert!(light.contains("GitHub · Yanagi42/daydial"));
        // Zero marketing copy or subjective grade labels
        for banned in [
            "深度心流",
            "专注质量指数",
            "高度专注",
            "纯本地",
            "零联网",
            "Local Focus Telemetry",
        ] {
            assert!(!light.contains(banned), "Unexpected banned SVG copy: {banned}");
        }
        // XML escaping works on & and < and >
        assert!(light.contains("secret &amp; &lt;A&gt;"));
        // Window titles never leak even in non-privacy SVG card!
        assert!(!light.contains("TopSecretTitle"));
        // Balanced svg / defs / g tags
        assert_eq!(light.matches("<svg ").count(), 1);
        assert_eq!(light.matches("</svg>").count(), 1);
        assert_eq!(light.matches("<defs>").count(), light.matches("</defs>").count());
        assert_eq!(light.matches("<g ").count(), light.matches("</g>").count());

        let dark_priv = render_focus_card_svg(&sample_card(true), ThemeMode::Obsidian);
        assert!(dark_priv.contains("#101113"));
        assert!(dark_priv.contains("#3FB58E"));
        assert!(dark_priv.contains("已脱敏 · P"));
        assert!(dark_priv.contains("已脱敏 · GitHub · Yanagi42/daydial"));
        assert!(dark_priv.contains("64%"));
        assert!(dark_priv.contains("DAYDIAL · 深度 4h 18m · 切换 28 次"));
        assert!(!dark_priv.contains("纯本地"));
        assert!(dark_priv.contains("项目 A"));
        assert!(dark_priv.contains("项目 B"));
        assert!(!dark_priv.contains("secret &amp;"));
        assert!(!dark_priv.contains("secret-corp-x"));
        assert!(!dark_priv.contains("secret-project-y"));
        assert!(!dark_priv.contains("TopSecretTitle"));
    }

    #[test]
    fn svg_card_handles_empty_day_and_weekly_scope_cleanly() {
        let empty = FocusCardData {
            scope: ReportScope::Weekly,
            date_label: "近 7 日 · 11/25–12/01".into(),
            active_secs: 0,
            deep_focus_secs: 0,
            deep_pct: 0,
            longest_deep_secs: 0,
            longest_deep_window: "—".into(),
            focus_score: 0,
            context_switches: 0,
            privacy_mode: false,
            sensitive_redacted_count: 0,
            redacted: false,
            period_bars: Vec::new(),
            is_custom_range: false,
            timeline_blocks: Vec::new(),
            deep_blocks: Vec::new(),
            top_projects: Vec::new(),
            top_project_category_ids: Vec::new(),
            category_colors: std::collections::BTreeMap::new(),
            language: crate::model::LanguageMode::Auto,
        };
        let svg = render_focus_card_svg(&empty, ThemeMode::Paper);
        assert!(svg.contains("WEEKLY"));
        assert!(svg.contains("暂无项目归属记录"));
        assert!(svg.trim_end().ends_with("</svg>"));
    }

    #[test]
    fn svg_card_maps_all_8_custom_color_swatches_in_light_and_dark() {
        for key in crate::model::CATEGORY_COLOR_KEYS {
            let light_hex = color_key_hex(key, false);
            let dark_hex = color_key_hex(key, true);
            assert!(light_hex.starts_with('#') && light_hex.len() == 7);
            assert!(dark_hex.starts_with('#') && dark_hex.len() == 7);
            assert_ne!(light_hex, dark_hex);
        }

        let mut card = sample_card(false);
        card.timeline_blocks[0].category_id = Some("cat-study".into());
        card.top_project_category_ids = vec![Some("cat-study".into()), Some("cat-ml".into())];
        card.category_colors.insert("cat-study".into(), "teal".into());
        card.category_colors.insert("cat-ml".into(), "indigo".into());

        let svg_light = render_focus_card_svg(&card, ThemeMode::Paper);
        assert!(svg_light.contains("#1C7C7D")); // teal light
        assert!(svg_light.contains("#3F519A")); // indigo light

        let svg_dark = render_focus_card_svg(&card, ThemeMode::Obsidian);
        assert!(svg_dark.contains("#4BB6B8")); // teal dark
        assert!(svg_dark.contains("#7B8EDB")); // indigo dark
    }

    #[test]
    fn svg_card_renders_custom_range_bars_capped_width_behind_gridline_and_sensitive_badge() {
        let mut card = sample_card(false);
        card.scope = ReportScope::Custom;
        card.is_custom_range = true;
        card.sensitive_redacted_count = 2;
        card.top_projects = vec![
            ("项目 A".into(), Category::Engineering, 12_000, 50),
            ("open-tool".into(), Category::DesignWriting, 6_000, 25),
        ];
        card.period_bars = vec![
            crate::model::PeriodBar {
                date: "2026-12-11".into(),
                label: "12/11".into(),
                active_secs: 7200,
                deep_secs: 5400,
                distraction_secs: 300,
                is_today: false,
            },
            crate::model::PeriodBar {
                date: "2026-12-12".into(),
                label: "12/12".into(),
                active_secs: 10_800,
                deep_secs: 7200,
                distraction_secs: 600,
                is_today: true,
            },
        ];

        let svg = render_focus_card_svg(&card, ThemeMode::Paper);
        assert!(svg.contains(">RANGE<"));
        assert!(svg.contains("已匿名 2 个敏感项目"));
        assert!(!svg.contains("已脱敏 · P"));
        // Short 2-day bar width must be capped at 44.0 (not 249.6)
        assert!(svg.contains(r#"width="44.0""#));
        // Dashed midline emitted before bar rects so it sits behind bar fills
        let dash_pos = svg.find(r#"stroke-dasharray="3 3""#).expect("dashed midline");
        let bar_pos = svg.find(r#"width="44.0""#).expect("capped bar");
        assert!(dash_pos < bar_pos, "dashed midline must be drawn before bars");
    }

    #[test]
    fn bilingual_language_resolution_category_labels_and_english_svg_focus_card() {
        use crate::model::{CategoryDef, FocusRole, LanguageMode};
        use crate::privacy::Redactor;
        use crate::rules::default_categories;

        // 1. LanguageMode::is_en & resolve(os_is_en)
        assert!(LanguageMode::En.is_en());
        assert!(!LanguageMode::Zh.is_en());
        assert!(!LanguageMode::Auto.is_en(), "un-resolved Auto stays deterministic in unit tests");
        assert_eq!(LanguageMode::Auto.resolve(true), LanguageMode::En);
        assert_eq!(LanguageMode::Auto.resolve(false), LanguageMode::Zh);
        assert_eq!(LanguageMode::En.resolve(false), LanguageMode::En);
        assert_eq!(LanguageMode::Zh.resolve(true), LanguageMode::Zh);

        // 2. Built-in unmodified categories map cleanly to English while preserving custom/renamed ones
        let cats = default_categories();
        let eng = cats.iter().find(|c| c.id == "engineering").unwrap();
        assert_eq!(eng.display_name(false), "工程与代码");
        assert_eq!(eng.display_name(true), "Coding");
        assert_eq!(eng.display_short_name(true), "Code");

        let mut renamed_builtin = eng.clone();
        renamed_builtin.name = "Rust Core".into();
        renamed_builtin.short_name = "Rust".into();
        assert_eq!(renamed_builtin.display_name(true), "Rust Core");
        assert_eq!(renamed_builtin.display_short_name(true), "Rust");

        let custom_cat = CategoryDef {
            id: "cat-study".into(),
            name: "论文精读".into(),
            short_name: "论文".into(),
            color_key: "indigo".into(),
            focus_role: FocusRole::Deep,
            builtin: false,
            hidden: false,
        };
        assert_eq!(custom_cat.display_name(true), "论文精读");
        assert_eq!(custom_cat.display_short_name(true), "论文");

        // 3. English SVG Focus Card (normal + sensitive mask + global Privacy Mode)
        let mut card_en = sample_card(false);
        card_en.language = LanguageMode::En;
        card_en.date_label = "2026-12-01 · Tue".into();
        card_en.sensitive_redacted_count = 1;
        let svg_en = render_focus_card_svg(&card_en, ThemeMode::Paper);
        assert!(svg_en.contains("ACTIVE TIME"));
        assert!(svg_en.contains("LONGEST DEEP BLOCK"));
        assert!(svg_en.contains("Deep Share"));
        assert!(svg_en.contains("TOP PROJECTS"));
        assert!(svg_en.contains("1 SENSITIVE MASKED"));
        assert!(svg_en.contains("1 sensitive masked · GitHub · Yanagi42/daydial"));
        assert!(!svg_en.contains("活跃时长"));

        let mut redactor_en = Redactor::new(true, LanguageMode::En);
        let card_priv_en = redactor_en.redact_focus_card(&sample_card(false));
        assert_eq!(card_priv_en.language, LanguageMode::En);
        let svg_priv_en = render_focus_card_svg(&card_priv_en, ThemeMode::Obsidian);
        assert!(svg_priv_en.contains("REDACTED · P"));
        assert!(svg_priv_en.contains("Project Alpha"));
        assert!(svg_priv_en.contains("Redacted · GitHub · Yanagi42/daydial"));
        assert!(!svg_priv_en.contains("daydial-rs"));
    }
}
