//! View 3: Projects & Rules — Auto-detected Projects Gallery, Interactive Category & Distraction
//! Rules Table with inline Rule Editor Drawer, and Privacy / Opt-in Browser UIA Settings.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use daydial_core::model::{
    CapsuleDisplayMode, Category, CategoryDef, DashboardSnapshot, DomainSource, FocusRole,
    LanguageMode, MatchRule, ProjectMeta, CATEGORY_COLOR_KEYS,
};
use daydial_core::privacy::Redactor;
use daydial_core::rules::{
    create_custom_category, default_builtin_rules, default_categories, delete_custom_category,
    ensure_builtin_categories, remove_ignored_app, reset_builtin_category, resolve_category,
    strip_regex_prefix, update_category, validate_rule_pattern,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_text, fill_circle, fill_rect, fill_round_rect, hit_rect, pop_clip, push_clip, rect_f,
    stroke_circle, stroke_round_rect, D2DFactories, DashFonts,
};
use crate::panel::PanelAction;
use crate::platform::FocusTimerIpcCmd;
use crate::theme::{palette_label, ColorF, Theme};
use crate::widgets::{
    draw_card, draw_ghost_button, draw_h_divider, draw_inset_well, draw_lock_icon, draw_pill_badge,
    draw_primary_button, draw_scrollbar, draw_secondary_button, draw_segmented_control,
    draw_toggle_switch, draw_tooltip_card, fmt_duration, tr, CategoryPickerState,
    CategoryPickerTarget, HitId, HitRegistry, PanelUiState, ProjectPickerState,
    ProjectPickerTarget, ProjectsRightMode, SettingsCardMode, TooltipLine,
};

const GUTTER: f32 = 12.0;
const HIT_RULE_ROW_EDIT: u32 = 301;
/// Concise Chinese reminder surfaced beside the local data directory entry in Preferences
/// because uninstalling a Microsoft Store (MSIX) app removes its redirected `LocalCache` folder.
pub(crate) const STORE_UNINSTALL_BACKUP_HINT_ZH: &str =
    "Microsoft Store 版卸载会清除应用沙箱目录，卸载前请先打包备份或导出";
pub(crate) const STORE_UNINSTALL_BACKUP_HINT_EN: &str =
    "Microsoft Store uninstall clears the app sandbox — export a ZIP backup first";

thread_local! {
    /// Cached screen rects of rendered category/project pills for exact Floating Picker anchoring.
    static PROJECT_PILL_RECTS: RefCell<HashMap<usize, D2D_RECT_F>> = RefCell::new(HashMap::new());
    static PROJECT_MERGE_RECTS: RefCell<HashMap<usize, D2D_RECT_F>> = RefCell::new(HashMap::new());
    static RULE_PILL_RECTS: RefCell<HashMap<usize, D2D_RECT_F>> = RefCell::new(HashMap::new());
    static RULE_PROJ_ANCHOR: RefCell<Option<D2D_RECT_F>> = const { RefCell::new(None) };
}

#[derive(Debug, Clone)]
struct ProjectViewRow {
    name: String,
    category: Category,
    category_id: Option<String>,
    sensitive: bool,
    recent_secs: u32,
    sources: Vec<String>,
}

fn make_seeded_redactor(snapshot: &DashboardSnapshot, privacy_mode: bool) -> Redactor {
    let mut redactor = Redactor::new(privacy_mode, snapshot.config.language);
    if privacy_mode {
        let day_names: Vec<&str> = snapshot.day.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(day_names);
        let cfg_names: Vec<&str> = snapshot
            .rules
            .projects
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        redactor.seed_projects(cfg_names);
    }
    redactor
}

/// Deterministic merged project list shared identically by `render` and `handle_click`.
fn collect_projects_view(snapshot: &DashboardSnapshot) -> Vec<ProjectViewRow> {
    let recent_days = if snapshot.rhythm.heatmap.len() >= 7 {
        &snapshot.rhythm.heatmap[snapshot.rhythm.heatmap.len() - 7..]
    } else {
        &snapshot.rhythm.heatmap[..]
    };

    let seven_day_secs = |name: &str| -> u32 {
        recent_days
            .iter()
            .flat_map(|d| d.top_projects.iter())
            .filter(|(p, _)| p.eq_ignore_ascii_case(name))
            .map(|(_, s)| *s)
            .sum()
    };

    let mut rows: Vec<ProjectViewRow> = Vec::new();

    for p in &snapshot.day.projects {
        let meta = snapshot
            .rules
            .projects
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(&p.name));
        let category = meta.map(|m| m.category).unwrap_or(p.category);
        let category_id = meta
            .and_then(|m| m.category_id.clone())
            .or_else(|| p.category_id.clone());
        let sensitive = meta.map(|m| m.sensitive).unwrap_or(p.sensitive);
        let recent = seven_day_secs(&p.name).max(p.total_secs);
        rows.push(ProjectViewRow {
            name: p.name.clone(),
            category,
            category_id,
            sensitive,
            recent_secs: recent,
            sources: p.sources.clone(),
        });
    }

    for m in &snapshot.rules.projects {
        if rows.iter().any(|r| r.name.eq_ignore_ascii_case(&m.name)) {
            continue;
        }
        let recent = seven_day_secs(&m.name);
        rows.push(ProjectViewRow {
            name: m.name.clone(),
            category: m.category,
            category_id: m.category_id.clone(),
            sensitive: m.sensitive,
            recent_secs: recent,
            sources: m.aliases.clone(),
        });
    }

    rows
}

fn rule_effective_distraction(rules: &daydial_core::model::RulesConfig, rule: &MatchRule) -> bool {
    rule.mark_distraction.unwrap_or_else(|| {
        resolve_category(rules, rule.assign_category, rule.category_id.as_deref()).focus_role
            == FocusRole::Distraction
    })
}

#[cfg(test)]
fn format_rule_pattern(rule: &MatchRule, privacy_mode: bool, redactor: &mut Redactor) -> String {
    format_rule_pattern_lang(rule, privacy_mode, false, redactor)
}

fn format_rule_pattern_lang(
    rule: &MatchRule,
    privacy_mode: bool,
    is_en: bool,
    redactor: &mut Redactor,
) -> String {
    let base = if !rule.match_domain.is_empty() {
        let first = &rule.match_domain[0];
        let shown = if privacy_mode && !rule.builtin {
            redactor.domain(first)
        } else {
            first.clone()
        };
        if !rule.match_title_contains.is_empty() {
            let t = if privacy_mode && !rule.builtin {
                tr(is_en, "<已脱敏>", "<redacted>").to_string()
            } else {
                rule.match_title_contains[0].clone()
            };
            format!("{shown} · {t}")
        } else if rule.match_domain.len() > 1 {
            if is_en {
                format!("domain {shown} +{}", rule.match_domain.len() - 1)
            } else {
                format!("域名 {shown} +{}", rule.match_domain.len() - 1)
            }
        } else if let Some(re_body) =
            strip_regex_prefix(first).filter(|_| !(privacy_mode && !rule.builtin))
        {
            if is_en {
                format!("domain re: {re_body}")
            } else {
                format!("域名正则 {re_body}")
            }
        } else if is_en {
            format!("domain {shown}")
        } else {
            format!("域名 {shown}")
        }
    } else if !rule.match_title_contains.is_empty() {
        if privacy_mode && !rule.builtin {
            tr(is_en, "标题 <已脱敏关键词>", "title <redacted>").to_string()
        } else if let Some(re_body) = strip_regex_prefix(&rule.match_title_contains[0]) {
            if is_en {
                format!("regex /{re_body}/")
            } else {
                format!("正则 /{re_body}/")
            }
        } else if is_en {
            format!("title \"{}\"", rule.match_title_contains[0])
        } else {
            format!("标题 \"{}\"", rule.match_title_contains[0])
        }
    } else if !rule.match_app.is_empty() {
        let first = &rule.match_app[0];
        if privacy_mode && !rule.builtin {
            if strip_regex_prefix(first).is_some() {
                tr(is_en, "应用正则 <已脱敏>", "app re: <redacted>").to_string()
            } else {
                tr(is_en, "应用 <已脱敏>", "app <redacted>").to_string()
            }
        } else if let Some(re_body) = strip_regex_prefix(first) {
            if is_en {
                format!("app re: /{re_body}/")
            } else {
                format!("应用正则 /{re_body}/")
            }
        } else if rule.match_app.len() > 1 {
            format!("{first} +{}", rule.match_app.len() - 1)
        } else {
            first.clone()
        }
    } else {
        rule.id.clone()
    };

    let has_ex = !rule.exclude_app.is_empty()
        || !rule.exclude_domain.is_empty()
        || !rule.exclude_title_contains.is_empty();
    if has_ex {
        if privacy_mode && !rule.builtin {
            if is_en {
                format!("{base} · excl <redacted>")
            } else {
                format!("{base} · 排除 <已脱敏>")
            }
        } else {
            let ex = rule
                .exclude_title_contains
                .first()
                .or_else(|| rule.exclude_domain.first())
                .or_else(|| rule.exclude_app.first())
                .map(String::as_str)
                .unwrap_or("");
            if is_en {
                format!("{base} · excl {ex}")
            } else {
                format!("{base} · 排除 {ex}")
            }
        }
    } else {
        base
    }
}

fn format_app_editor_token(a: &str, force_prefix: bool) -> String {
    let t = a.trim();
    if force_prefix
        || strip_regex_prefix(t).is_some()
        || !t.to_ascii_lowercase().ends_with(".exe")
        || t.contains(' ')
    {
        format!("app:{t}")
    } else {
        t.to_string()
    }
}

fn format_domain_editor_token(d: &str, force_prefix: bool) -> String {
    let t = d.trim();
    if force_prefix
        || strip_regex_prefix(t).is_some()
        || !t.contains('.')
        || t.contains(' ')
    {
        format!("dom:{t}")
    } else {
        t.to_string()
    }
}

fn format_title_editor_token(title: &str, force_prefix: bool) -> String {
    let t = title.trim();
    let lower = t.to_ascii_lowercase();
    let looks_like_app_or_dom = strip_regex_prefix(t).is_none()
        && (lower.ends_with(".exe") || (!t.contains(' ') && t.contains('.')));
    if force_prefix || looks_like_app_or_dom {
        format!("title:{t}")
    } else {
        t.to_string()
    }
}

fn has_explicit_target_prefix(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower.starts_with("app:")
        || lower.starts_with("dom:")
        || lower.starts_with("domain:")
        || lower.starts_with("title:")
}

fn rule_raw_pattern(rule: &MatchRule) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !rule.match_domain.is_empty() {
        let multi = rule.match_domain.len() > 1;
        for d in &rule.match_domain {
            parts.push(format_domain_editor_token(d, multi));
        }
    } else if !rule.match_title_contains.is_empty() {
        let multi = rule.match_title_contains.len() > 1;
        for t in &rule.match_title_contains {
            parts.push(format_title_editor_token(t, multi));
        }
    } else if !rule.match_app.is_empty() {
        let multi = rule.match_app.len() > 1;
        for a in &rule.match_app {
            parts.push(format_app_editor_token(a, multi));
        }
    } else {
        parts.push(rule.id.clone());
    }

    for a in &rule.exclude_app {
        parts.push(format!("!{}", format_app_editor_token(a, true)));
    }
    for d in &rule.exclude_domain {
        parts.push(format!("!{}", format_domain_editor_token(d, true)));
    }
    for t in &rule.exclude_title_contains {
        parts.push(format!("!{}", format_title_editor_token(t, false)));
    }

    parts.join(" ")
}

fn build_user_rule_id(pat: &str) -> String {
    let trimmed = pat.trim();
    let lower = trimmed.to_ascii_lowercase();
    let slug: String = lower
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(28)
        .collect();
    let simple_ascii = trimmed.is_ascii()
        && trimmed.len() <= 28
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if simple_ascii {
        format!("user-{slug}")
    } else {
        let mut h: u32 = 0x811c_9dc5;
        for b in lower.as_bytes() {
            h ^= u32::from(*b);
            h = h.wrapping_mul(0x0100_0193);
        }
        let clean_slug = slug.trim_matches('-');
        if clean_slug.is_empty() {
            format!("user-{h:08x}")
        } else {
            format!("user-{clean_slug}-{h:08x}")
        }
    }
}

#[derive(Debug, Default)]
struct ParsedRuleInput {
    match_app: Vec<String>,
    match_domain: Vec<String>,
    match_title_contains: Vec<String>,
    exclude_app: Vec<String>,
    exclude_domain: Vec<String>,
    exclude_title_contains: Vec<String>,
}

/// Parses inline rule editor syntax supporting:
/// - Explicit targets: `app:<pat>`, `dom:<pat>`, `title:<pat>` (including multiple prefixed clauses)
/// - Regex patterns: `re:<regex>` (default title regex) or `app:re:...` / `dom:re:...`
/// - Exclusions prefixed with `!` (e.g. `youtube.com !教程 !re:vlog|music`, `!app:msedge.exe`)
/// - Backward-compatible bare `.exe` (app), `a.b` (domain), and title keyword rules
fn parse_rule_editor_input(raw: &str, is_en: bool) -> Result<ParsedRuleInput, String> {
    let mut out = ParsedRuleInput::default();
    let mut main_tokens: Vec<&str> = Vec::new();
    let mut ex_tokens: Vec<&str> = Vec::new();

    for tok in raw.split_whitespace() {
        if let Some(ex) = tok.strip_prefix('!') {
            if !ex.is_empty() {
                ex_tokens.push(ex);
            }
        } else {
            main_tokens.push(tok);
        }
    }

    if main_tokens.is_empty() {
        return Err(tr(
            is_en,
            "请先输入主匹配条件，再附加 !排除项",
            "Enter a primary match pattern before !exclusion clauses",
        )
        .to_string());
    }

    let route_target = |tok: &str,
                        apps: &mut Vec<String>,
                        doms: &mut Vec<String>,
                        titles: &mut Vec<String>|
     -> Result<(), String> {
        let lower = tok.to_ascii_lowercase();
        let (bucket, val) = if lower.starts_with("app:") {
            (0u8, tok[4..].trim())
        } else if lower.starts_with("dom:") {
            (1u8, tok[4..].trim())
        } else if lower.starts_with("domain:") {
            (1u8, tok[7..].trim())
        } else if lower.starts_with("title:") {
            (2u8, tok[6..].trim())
        } else if strip_regex_prefix(tok).is_some() {
            (2u8, tok)
        } else if lower.ends_with(".exe") {
            (0u8, tok)
        } else if !tok.contains(' ') && tok.contains('.') {
            (1u8, tok)
        } else {
            (2u8, tok)
        };
        if val.is_empty() {
            return Err(if is_en {
                format!("Empty rule clause: {tok}")
            } else {
                format!("规则条件为空：{tok}")
            });
        }
        validate_rule_pattern(val).map_err(|e| {
            if is_en {
                format!("Invalid regex syntax: {e}")
            } else {
                format!("正则语法无效：{e}")
            }
        })?;
        match bucket {
            0 => apps.push(val.to_string()),
            1 => doms.push(val.to_string()),
            _ => titles.push(val.to_string()),
        }
        Ok(())
    };

    if main_tokens.len() > 1 && main_tokens.iter().all(|t| has_explicit_target_prefix(t)) {
        for tok in main_tokens {
            route_target(
                tok,
                &mut out.match_app,
                &mut out.match_domain,
                &mut out.match_title_contains,
            )?;
        }
    } else {
        let main = main_tokens.join(" ");
        route_target(
            main.trim(),
            &mut out.match_app,
            &mut out.match_domain,
            &mut out.match_title_contains,
        )?;
    }
    for ex in ex_tokens {
        route_target(
            ex,
            &mut out.exclude_app,
            &mut out.exclude_domain,
            &mut out.exclude_title_contains,
        )?;
    }

    Ok(out)
}

/// Finds the latest verifiable Browser UIA hostname (preferring explicit `DomainSource::Uia`
/// on `live.current_segment`, falling back to the latest recorded non-demo browser domain
/// in `day.timeline` after the user switches back to the DayDial panel to inspect).
fn find_recent_uia_domain(snapshot: &DashboardSnapshot) -> Option<String> {
    if let Some(seg) = snapshot
        .live
        .as_ref()
        .and_then(|l| l.current_segment.as_ref())
    {
        if seg.src == Some(DomainSource::Uia) {
            if let Some(dom) = seg.dom.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(dom.to_string());
            }
        }
    }
    if !snapshot.is_demo {
        for blk in snapshot.day.timeline.iter().rev() {
            if let Some(dom) = blk.domain.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(dom.to_string());
            }
        }
    }
    None
}

static BUILTIN_RULE_DEFAULTS: OnceLock<HashMap<String, MatchRule>> = OnceLock::new();
static BUILTIN_CAT_DEFAULTS: OnceLock<HashMap<String, CategoryDef>> = OnceLock::new();

fn builtin_rule_defaults() -> &'static HashMap<String, MatchRule> {
    BUILTIN_RULE_DEFAULTS.get_or_init(|| {
        default_builtin_rules()
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect()
    })
}

fn builtin_cat_defaults() -> &'static HashMap<String, CategoryDef> {
    BUILTIN_CAT_DEFAULTS.get_or_init(|| {
        default_categories()
            .into_iter()
            .map(|c| (c.id.clone(), c))
            .collect()
    })
}

fn is_builtin_rule_modified(rule: &MatchRule, defaults: &HashMap<String, MatchRule>) -> bool {
    let Some(orig) = defaults.get(&rule.id) else {
        return false;
    };
    rule.enabled != orig.enabled
        || rule.assign_category != orig.assign_category
        || rule.category_id != orig.category_id
        || rule.assign_project != orig.assign_project
        || rule.mark_distraction != orig.mark_distraction
        || rule.match_app != orig.match_app
        || rule.match_domain != orig.match_domain
        || rule.match_title_contains != orig.match_title_contains
        || rule.exclude_app != orig.exclude_app
        || rule.exclude_domain != orig.exclude_domain
        || rule.exclude_title_contains != orig.exclude_title_contains
}

fn is_builtin_category_modified(
    cat: &CategoryDef,
    defaults: &HashMap<String, CategoryDef>,
) -> bool {
    let Some(orig) = defaults.get(&cat.id) else {
        return false;
    };
    cat.name != orig.name || cat.color_key != orig.color_key || cat.focus_role != orig.focus_role
}

/// Builds the live Browser UIA verification caption & whether it should render in Alpine Emerald.
fn uia_status_caption(
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    redactor: &mut Redactor,
) -> (String, bool) {
    let is_en = snapshot.config.language.is_en();
    if !snapshot.config.collector.enable_browser_uia {
        return (
            tr(
                is_en,
                "仅提取主机名，不记录 URL 路径与参数",
                "Extracts hostname only — never records URL paths or query params",
            )
            .to_string(),
            false,
        );
    }
    if let Some(dom) = find_recent_uia_domain(snapshot) {
        let shown = if privacy_mode {
            redactor.domain(&dom)
        } else {
            dom
        };
        return (
            if is_en {
                format!("Latest detected host: {shown} (hostname only)")
            } else {
                format!("最近地址栏识别: {shown}（仅主机名）")
            },
            true,
        );
    }
    (
        tr(
            is_en,
            "切回浏览器停留 ≥2s 后显示识别到的主机名",
            "Focus a browser window for ≥2s to verify hostname detection",
        )
        .to_string(),
        false,
    )
}

struct HoverTooltip {
    anchor_x: f32,
    anchor_y: f32,
    lines: Vec<TooltipLine>,
}

fn is_builtin_ignored_app(exe: &str) -> bool {
    matches!(
        exe.trim().to_ascii_lowercase().as_str(),
        "" | "lockapp.exe"
            | "searchhost.exe"
            | "shellexperiencehost.exe"
            | "startmenuexperiencehost.exe"
            | "screenclippinghost.exe"
            | "trace.exe"
            | "daydial.exe"
    )
}

fn user_ignored_apps(snapshot: &DashboardSnapshot) -> Vec<String> {
    snapshot
        .rules
        .ignore_apps
        .iter()
        .filter(|a| !is_builtin_ignored_app(a))
        .cloned()
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    body: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let bw = (body.right - body.left).max(320.0);
    let bh = (body.bottom - body.top).max(260.0);

    let mut redactor = make_seeded_redactor(snapshot, privacy_mode);

    // Default calm Preferences landing view (clean centered single-column layout);
    // power users click into the full Rules / Categories / Projects Studio on demand.
    if !ui.settings_advanced_open {
        draw_calm_preferences(
            factories,
            rt,
            fonts,
            theme,
            body,
            snapshot,
            privacy_mode,
            &mut redactor,
            ui,
            hits,
        );
        return;
    }

    let is_en = snapshot.config.language.is_en();
    // Advanced Studio Back Bar (`‹ 返回偏好设置` / `‹ Back to Settings`)
    let back_h = 26.0;
    let back_w = if is_en { 132.0 } else { 118.0 };
    let back_r = rect_f(body.left, body.top, back_w, back_h);
    let back_hov = ui.is_hovered(&back_r);
    if back_hov {
        fill_round_rect(rt, back_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "‹ 返回偏好设置", "‹ Back to Settings"),
        &fonts.ui_small_center,
        back_r,
        if back_hov { theme.text } else { theme.sub },
    );
    hits.push(back_r, HitId::SettingsAdvancedMode(false));

    let studio_body = rect_f(
        body.left,
        body.top + back_h + 8.0,
        bw,
        (bh - back_h - 8.0).max(200.0),
    );
    let sbh = studio_body.bottom - studio_body.top;
    let ignored = user_ignored_apps(snapshot);
    let has_ignored = !ignored.is_empty();
    let left_w = (bw * 0.42).floor().clamp(340.0, 420.0);
    let right_w = (bw - left_w - GUTTER).max(320.0);
    let settings_h = match (sbh < 520.0, has_ignored) {
        (true, false) => 216.0,
        (true, true) => 240.0,
        (false, false) => 236.0,
        (false, true) => 260.0,
    };
    let proj_h = (sbh - settings_h - GUTTER).max(140.0);

    let proj_rect = rect_f(studio_body.left, studio_body.top, left_w, proj_h);
    let settings_rect = rect_f(studio_body.left, proj_rect.bottom + GUTTER, left_w, settings_h);
    let rules_rect = rect_f(studio_body.left + left_w + GUTTER, studio_body.top, right_w, sbh);
    // Persist dynamic split boundary so PanelView::on_wheel routes left/right scrolling accurately
    // across all window widths (840 DIP to 4K) instead of relying on a hardcoded pixel cutoff.
    ui.projects_split_x = proj_rect.right + GUTTER * 0.5;

    // Card 3A: Auto-Detected Projects Gallery
    let lock_tip = draw_projects_gallery(
        factories,
        rt,
        fonts,
        theme,
        proj_rect,
        snapshot,
        privacy_mode,
        &mut redactor,
        ui,
        hits,
    );

    // Card 3B: Collector & Data Hygiene Settings
    draw_privacy_settings_card(
        factories,
        rt,
        fonts,
        theme,
        settings_rect,
        snapshot,
        privacy_mode,
        &ignored,
        &mut redactor,
        ui,
        hits,
    );

    // Card 3C: Rules Studio & Custom Category Manager
    draw_rules_studio_card(
        factories,
        rt,
        fonts,
        theme,
        rules_rect,
        snapshot,
        privacy_mode,
        &mut redactor,
        ui,
        hits,
    );

    // Topmost padlock hover tooltip (suppressed while Floating Category Picker Popover is open)
    if ui.cat_picker.is_none() {
        if let Some(tip) = lock_tip {
            draw_tooltip_card(rt, fonts, theme, tip.anchor_x, tip.anchor_y, body, &tip.lines);
        }
    }
}

/// Serene scrollable centered single-column Preferences sheet covering all everyday controls:
/// Autostart, Collection & Privacy, Capsule & Global Hotkeys, Ignored Apps, Retention/Purge & ZIP Backup.
#[allow(clippy::too_many_arguments)]
fn draw_calm_preferences(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    body: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let bw = body.right - body.left;
    let col_w = (bw - 18.0).min(680.0).max(320.0);
    let x0 = body.left + ((bw - col_w) * 0.5).floor();
    let pad = 20.0;
    let toggle_w = 36.0;
    let toggle_h = 19.0;

    // Sticky top header bar (`偏好设置 / Settings` + `管理分类与规则 › / Categories & Rules ›`)
    let hy = body.top + 2.0;
    draw_text(
        rt,
        tr(is_en, "偏好设置", "Settings"),
        &fonts.ui_brand,
        rect_f(x0 + 2.0, hy, 140.0, 24.0),
        theme.text,
    );
    let adv_w = if is_en { 148.0 } else { 132.0 };
    let adv_r = rect_f(x0 + col_w - adv_w, hy, adv_w, 24.0);
    let adv_hov = ui.is_hovered(&adv_r);
    if adv_hov {
        fill_round_rect(rt, adv_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "管理分类与规则 ›", "Categories & Rules ›"),
        &fonts.ui_small_right,
        rect_f(adv_r.left, adv_r.top, adv_w - 6.0, 24.0),
        if adv_hov { theme.accent } else { theme.sub },
    );
    hits.push(adv_r, HitId::SettingsAdvancedMode(true));

    // Scrollable viewport below header
    let vp_top = hy + 30.0;
    let vp_h = (body.bottom - vp_top).max(160.0);
    let vp = rect_f(body.left, vp_top, bw, vp_h);
    let ignored_apps = user_ignored_apps(snapshot);
    let hotkey_warn = snapshot
        .daemon_runtime
        .as_ref()
        .and_then(|rt_st| rt_st.hotkey_warning.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let c1_off = 42.0_f32;
    let c1_h = 274.0_f32 + c1_off;
    let c2_h = 198.0_f32
        + if snapshot.config.hotkeys.enabled { 34.0 } else { 0.0 }
        + if hotkey_warn.is_some() { 28.0 } else { 0.0 };
    let c3_h = 92.0_f32;
    let c4_h = 204.0_f32;
    let foot_h = 58.0_f32;
    let total_content_h = c1_h + 12.0 + c2_h + 12.0 + c3_h + 12.0 + c4_h + 10.0 + foot_h + 12.0;
    let max_scroll = (total_content_h - vp_h).max(0.0);
    ui.preferences_scroll = ui.preferences_scroll.clamp(0.0, max_scroll);

    let push_vp_hit = |hits: &mut HitRegistry, r: D2D_RECT_F, id: HitId| {
        let clamped = D2D_RECT_F {
            left: r.left,
            top: r.top.max(vp.top),
            right: r.right,
            bottom: r.bottom.min(vp.bottom),
        };
        if clamped.bottom > clamped.top + 1.0 {
            hits.push(clamped, id);
        }
    };
    let mouse_in_vp = !ui.has_blocking_modal()
        && ui
            .mouse_dip
            .map(|(mx, my)| hit_rect(&vp, mx, my))
            .unwrap_or(false);
    let hov = |r: &D2D_RECT_F| mouse_in_vp && ui.is_hovered(r);

    push_clip(rt, vp);
    let mut y = vp.top + 2.0 - ui.preferences_scroll;

    // --- Card 1: 常规与采集 / General & Collection ---
    let c1 = rect_f(x0, y, col_w, c1_h);
    draw_card(rt, c1, 12.0, theme);

    // Row 0: UI Language (`中文` | `English`)
    let lang_y = c1.top + 10.0;
    let lang_lbl_w = if is_en { 88.0 } else { 80.0 };
    draw_text(
        rt,
        tr(is_en, "界面语言", "Language"),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, lang_y + 2.0, lang_lbl_w, 20.0),
        theme.text,
    );
    let lang_seg_w = 132.0;
    let lang_r = rect_f(x0 + col_w - pad - lang_seg_w, lang_y, lang_seg_w, 24.0);
    draw_text(
        rt,
        tr(
            is_en,
            "面板、托盘、浮条与报告语言",
            "UI, tray menu, floating pill & report language",
        ),
        &fonts.ui_micro,
        rect_f(
            x0 + pad + lang_lbl_w + 16.0,
            lang_y + 4.0,
            (lang_r.left - 12.0 - (x0 + pad + lang_lbl_w + 16.0)).max(60.0),
            16.0,
        ),
        theme.muted,
    );
    let lsegs = draw_segmented_control(
        rt,
        fonts,
        theme,
        lang_r,
        &["中文", "English"],
        usize::from(is_en),
        if mouse_in_vp { ui.mouse_dip } else { None },
    );
    if lsegs.len() == 2 {
        push_vp_hit(hits, lsegs[0], HitId::SetLanguage(LanguageMode::Zh));
        push_vp_hit(hits, lsegs[1], HitId::SetLanguage(LanguageMode::En));
    }
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c1.top + 42.0, theme.grid);

    // Row 1: Autostart
    let r0_y = c1.top + c1_off + 12.0;
    let is_msix = !snapshot.is_demo && crate::platform::is_packaged_msix();
    let r0_lbl_w = if is_en { 132.0 } else { 104.0 };
    draw_text(
        rt,
        tr(is_en, "开机自动启动", "Launch at Sign-in"),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, r0_y, r0_lbl_w, 18.0),
        theme.text,
    );
    if is_msix {
        let link_w = 110.0;
        let link_r = rect_f(x0 + col_w - pad - link_w, r0_y - 2.0, link_w, 22.0);
        draw_text(
            rt,
            tr(
                is_en,
                "商店版在 Windows「启动应用」中管理",
                "Managed in Windows Startup Apps",
            ),
            &fonts.ui_micro,
            rect_f(
                x0 + pad + r0_lbl_w + 8.0,
                r0_y + 1.0,
                (link_r.left - 8.0 - (x0 + pad + r0_lbl_w + 8.0)).max(80.0),
                16.0,
            ),
            theme.muted,
        );
        if hov(&link_r) {
            fill_round_rect(rt, link_r, 5.0, theme.hover);
        }
        draw_text(
            rt,
            tr(is_en, "前往启动设置 ›", "Startup Apps ›"),
            &fonts.ui_small_right,
            rect_f(link_r.left, link_r.top, link_w - 4.0, 22.0),
            if hov(&link_r) { theme.accent } else { theme.sub },
        );
        push_vp_hit(hits, link_r, HitId::SettingsToggleAutostart);
    } else {
        draw_text(
            rt,
            tr(
                is_en,
                "登录后静默驻留托盘，无需手动开启",
                "Silently runs in system tray after sign-in",
            ),
            &fonts.ui_micro,
            rect_f(
                x0 + pad + r0_lbl_w + 8.0,
                r0_y + 1.0,
                col_w - pad * 2.0 - r0_lbl_w - 58.0,
                16.0,
            ),
            theme.muted,
        );
        let sw0 = rect_f(x0 + col_w - pad - toggle_w, r0_y, toggle_w, toggle_h);
        draw_toggle_switch(rt, sw0, snapshot.config.autostart, hov(&sw0), theme);
        push_vp_hit(hits, sw0, HitId::SettingsToggleAutostart);
    }
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c1.top + c1_off + 42.0, theme.grid);

    // Row 2: Browser UIA Hostname
    let (uia_sub, uia_live) = uia_status_caption(snapshot, privacy_mode, redactor);
    let r1_y = c1.top + c1_off + 50.0;
    draw_text(
        rt,
        tr(is_en, "浏览器站点域名识别", "Browser Site Split (Hostname Only)"),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, r1_y, 290.0, 18.0),
        theme.text,
    );
    draw_text(
        rt,
        &uia_sub,
        &fonts.ui_micro,
        rect_f(x0 + pad, r1_y + 18.0, col_w - pad * 2.0 - 52.0, 14.0),
        if uia_live { theme.accent } else { theme.muted },
    );
    let sw1 = rect_f(x0 + col_w - pad - toggle_w, r1_y + 6.0, toggle_w, toggle_h);
    draw_toggle_switch(rt, sw1, snapshot.config.collector.enable_browser_uia, hov(&sw1), theme);
    push_vp_hit(hits, sw1, HitId::ToggleBrowserUia);
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c1.top + c1_off + 90.0, theme.grid);

    // Row 3: Record Window Titles
    let r2_y = c1.top + c1_off + 100.0;
    let r2_lbl_w = if is_en { 150.0 } else { 100.0 };
    draw_text(
        rt,
        tr(is_en, "记录窗口标题", "Record Window Titles"),
        &fonts.ui_reg,
        rect_f(x0 + pad, r2_y, r2_lbl_w, 20.0),
        theme.text,
    );
    draw_text(
        rt,
        tr(
            is_en,
            "关闭后仅在内存识别项目，落盘自动置空",
            "When off, titles stay in RAM only and are blank on disk",
        ),
        &fonts.ui_micro,
        rect_f(
            x0 + pad + r2_lbl_w + 6.0,
            r2_y + 2.0,
            col_w - pad * 2.0 - r2_lbl_w - 56.0,
            16.0,
        ),
        theme.muted,
    );
    let sw2 = rect_f(x0 + col_w - pad - toggle_w, r2_y + 1.0, toggle_w, toggle_h);
    draw_toggle_switch(rt, sw2, snapshot.config.collector.record_window_titles, hov(&sw2), theme);
    push_vp_hit(hits, sw2, HitId::SettingsToggleRecordTitles);
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c1.top + c1_off + 132.0, theme.grid);

    // Row 4: Media / Meeting AFK Guard
    let r3_y = c1.top + c1_off + 142.0;
    draw_text(
        rt,
        tr(is_en, "影音与会议防误判离开", "Media & Meeting AFK Guard"),
        &fonts.ui_reg,
        rect_f(x0 + pad, r3_y, 280.0, 20.0),
        theme.text,
    );
    let sw3 = rect_f(x0 + col_w - pad - toggle_w, r3_y + 1.0, toggle_w, toggle_h);
    draw_toggle_switch(rt, sw3, snapshot.config.collector.media_afk_guard, hov(&sw3), theme);
    push_vp_hit(hits, sw3, HitId::ToggleMediaAfkGuard);
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c1.top + c1_off + 174.0, theme.grid);

    // Row 5: Daily Deep Goal (left) + AFK Timeout (right)
    let r4_y = c1.top + c1_off + 186.0;
    let r4_lbl_w = if is_en { 108.0 } else { 92.0 };
    draw_text(
        rt,
        tr(is_en, "每日深度目标", "Daily Deep Goal"),
        &fonts.ui_reg,
        rect_f(x0 + pad, r4_y, r4_lbl_w, 24.0),
        theme.text,
    );
    let goal_idx = match snapshot.config.collector.daily_deep_goal_secs {
        0..=5400 => 0,
        5401..=9000 => 1,
        _ => 2,
    };
    let goal_r = rect_f(x0 + pad + r4_lbl_w + 4.0, r4_y, 126.0, 24.0);
    let gsegs = draw_segmented_control(
        rt,
        fonts,
        theme,
        goal_r,
        &["1h", "2h", "3h"],
        goal_idx,
        if mouse_in_vp { ui.mouse_dip } else { None },
    );
    if gsegs.len() == 3 {
        push_vp_hit(hits, gsegs[0], HitId::SettingsDeepGoal(3600));
        push_vp_hit(hits, gsegs[1], HitId::SettingsDeepGoal(7200));
        push_vp_hit(hits, gsegs[2], HitId::SettingsDeepGoal(10800));
    }

    let afk_lbl_w = if is_en { 84.0 } else { 64.0 };
    let afk_lbl_x = x0 + col_w - pad - 126.0 - afk_lbl_w - 4.0;
    draw_text(
        rt,
        tr(is_en, "离开超时", "Idle Timeout"),
        &fonts.ui_reg,
        rect_f(afk_lbl_x, r4_y, afk_lbl_w, 24.0),
        theme.text,
    );
    let afk_idx = match snapshot.config.collector.idle_timeout_secs {
        0..=239 => 0,
        240..=449 => 1,
        _ => 2,
    };
    let afk_r = rect_f(x0 + col_w - pad - 126.0, r4_y, 126.0, 24.0);
    let asegs = draw_segmented_control(
        rt,
        fonts,
        theme,
        afk_r,
        &["3m", "5m", "10m"],
        afk_idx,
        if mouse_in_vp { ui.mouse_dip } else { None },
    );
    if asegs.len() == 3 {
        push_vp_hit(hits, asegs[0], HitId::SetAfkTimeout(180));
        push_vp_hit(hits, asegs[1], HitId::SetAfkTimeout(300));
        push_vp_hit(hits, asegs[2], HitId::SetAfkTimeout(600));
    }
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c1.top + c1_off + 222.0, theme.grid);

    // Row 6: Deep Focus Min Duration (left) + Switch Grace Period (right)
    let r5_y = c1.top + c1_off + 234.0;
    draw_text(
        rt,
        tr(is_en, "深度达标门槛", "Min Deep Block"),
        &fonts.ui_reg,
        rect_f(x0 + pad, r5_y, r4_lbl_w, 24.0),
        theme.text,
    );
    let min_idx = match snapshot.config.collector.deep_focus_min_secs {
        0..=1049 => 0,
        1050..=1349 => 1,
        _ => 2,
    };
    let min_r = rect_f(x0 + pad + r4_lbl_w + 4.0, r5_y, 126.0, 24.0);
    let msegs = draw_segmented_control(
        rt,
        fonts,
        theme,
        min_r,
        &["15m", "20m", "25m"],
        min_idx,
        if mouse_in_vp { ui.mouse_dip } else { None },
    );
    if msegs.len() == 3 {
        push_vp_hit(hits, msegs[0], HitId::SettingsDeepMinSecs(900));
        push_vp_hit(hits, msegs[1], HitId::SettingsDeepMinSecs(1200));
        push_vp_hit(hits, msegs[2], HitId::SettingsDeepMinSecs(1500));
    }

    let gr_lbl_w = if is_en { 88.0 } else { 64.0 };
    let gr_lbl_x = x0 + col_w - pad - 126.0 - gr_lbl_w - 4.0;
    draw_text(
        rt,
        tr(is_en, "切屏宽限", "Switch Grace"),
        &fonts.ui_reg,
        rect_f(gr_lbl_x, r5_y, gr_lbl_w, 24.0),
        theme.text,
    );
    let gr_idx = match snapshot.config.collector.deep_focus_grace_secs {
        0..=134 => 0,
        135..=239 => 1,
        _ => 2,
    };
    let gr_r = rect_f(x0 + col_w - pad - 126.0, r5_y, 126.0, 24.0);
    let grsegs = draw_segmented_control(
        rt,
        fonts,
        theme,
        gr_r,
        &["90s", "3m", "5m"],
        gr_idx,
        if mouse_in_vp { ui.mouse_dip } else { None },
    );
    if grsegs.len() == 3 {
        push_vp_hit(hits, grsegs[0], HitId::SettingsDeepGraceSecs(90));
        push_vp_hit(hits, grsegs[1], HitId::SettingsDeepGraceSecs(180));
        push_vp_hit(hits, grsegs[2], HitId::SettingsDeepGraceSecs(300));
    }

    y = c1.bottom + 12.0;

    // --- Card 2: 桌面浮条与全局快捷键 / Floating Pill & Global Hotkeys ---
    let c2 = rect_f(x0, y, col_w, c2_h);
    draw_card(rt, c2, 12.0, theme);

    let cap = &snapshot.config.capsule;
    let f1_y = c2.top + 14.0;
    draw_text(
        rt,
        tr(is_en, "常驻桌面浮条", "Floating Focus Pill"),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, f1_y, 180.0, 18.0),
        theme.text,
    );
    draw_text(
        rt,
        tr(
            is_en,
            "关闭时保持桌面清净，仅专注计时与软提醒时自动露头",
            "When off, stays hidden except during focus sprints & gentle nudges",
        ),
        &fonts.ui_micro,
        rect_f(x0 + pad, f1_y + 18.0, col_w - pad * 2.0 - 52.0, 14.0),
        theme.muted,
    );
    let sw_cap = rect_f(x0 + col_w - pad - toggle_w, f1_y + 6.0, toggle_w, toggle_h);
    draw_toggle_switch(rt, sw_cap, cap.visible, hov(&sw_cap), theme);
    push_vp_hit(hits, sw_cap, HitId::SettingsToggleCapsuleVisible);
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c2.top + 54.0, theme.grid);

    let f2_y = c2.top + 66.0;
    let dist_lbl_w = if is_en { 96.0 } else { 68.0 };
    draw_text(
        rt,
        tr(is_en, "分心提醒", "Distract Nudge"),
        &fonts.ui_reg,
        rect_f(x0 + pad, f2_y, dist_lbl_w, 24.0),
        theme.text,
    );
    let dist_idx = match cap.auto_surface_distraction_mins {
        0 => 0,
        1..=20 => 1,
        _ => 2,
    };
    let d_r = rect_f(x0 + pad + dist_lbl_w + 4.0, f2_y, 132.0, 24.0);
    let off_lbl = tr(is_en, "关", "Off");
    let dsegs = draw_segmented_control(
        rt,
        fonts,
        theme,
        d_r,
        &[off_lbl, "15m", "25m"],
        dist_idx,
        if mouse_in_vp { ui.mouse_dip } else { None },
    );
    if dsegs.len() == 3 {
        push_vp_hit(hits, dsegs[0], HitId::SettingsDistractionNudge(0));
        push_vp_hit(hits, dsegs[1], HitId::SettingsDistractionNudge(15));
        push_vp_hit(hits, dsegs[2], HitId::SettingsDistractionNudge(25));
    }

    let str_lbl_w = if is_en { 92.0 } else { 64.0 };
    let str_lbl_x = x0 + col_w - pad - 132.0 - str_lbl_w - 4.0;
    draw_text(
        rt,
        tr(is_en, "久坐护眼", "Stretch Nudge"),
        &fonts.ui_reg,
        rect_f(str_lbl_x, f2_y, str_lbl_w, 24.0),
        theme.text,
    );
    let str_idx = match cap.auto_surface_stretch_mins {
        0 => 0,
        1..=75 => 1,
        _ => 2,
    };
    let s_r = rect_f(x0 + col_w - pad - 132.0, f2_y, 132.0, 24.0);
    let ssegs = draw_segmented_control(
        rt,
        fonts,
        theme,
        s_r,
        &[off_lbl, "60m", "90m"],
        str_idx,
        if mouse_in_vp { ui.mouse_dip } else { None },
    );
    if ssegs.len() == 3 {
        push_vp_hit(hits, ssegs[0], HitId::SettingsStretchNudge(0));
        push_vp_hit(hits, ssegs[1], HitId::SettingsStretchNudge(60));
        push_vp_hit(hits, ssegs[2], HitId::SettingsStretchNudge(90));
    }
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c2.top + 102.0, theme.grid);

    let f3_y = c2.top + 114.0;
    draw_text(
        rt,
        tr(
            is_en,
            "暂停或脱敏时自动露头提示",
            "Auto-show pill while paused or redacted",
        ),
        &fonts.ui_reg,
        rect_f(x0 + pad, f3_y, 320.0, 20.0),
        theme.text,
    );
    let sw_tmp = rect_f(x0 + col_w - pad - toggle_w, f3_y + 1.0, toggle_w, toggle_h);
    draw_toggle_switch(rt, sw_tmp, cap.auto_surface_temp_states, hov(&sw_tmp), theme);
    push_vp_hit(hits, sw_tmp, HitId::SettingsToggleTempSurface);
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c2.top + 146.0, theme.grid);

    // Row 4: Global Hotkeys toggle + specs + live conflict warning banner
    let hk = &snapshot.config.hotkeys;
    let f4_y = c2.top + 156.0;
    let hk_lbl_w = if is_en { 104.0 } else { 92.0 };
    draw_text(
        rt,
        tr(is_en, "全局快捷键", "Global Hotkeys"),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, f4_y, hk_lbl_w, 18.0),
        theme.text,
    );
    draw_text(
        rt,
        tr(
            is_en,
            "任意应用前台一键开关脱敏或启停专注（不钩取普通按键）",
            "Toggle redaction or focus sprint from any app (zero keystroke hooks)",
        ),
        &fonts.ui_micro,
        rect_f(
            x0 + pad + hk_lbl_w + 4.0,
            f4_y + 1.0,
            col_w - pad * 2.0 - hk_lbl_w - 56.0,
            16.0,
        ),
        theme.muted,
    );
    let sw_hk = rect_f(x0 + col_w - pad - toggle_w, f4_y, toggle_w, toggle_h);
    draw_toggle_switch(rt, sw_hk, hk.enabled, hov(&sw_hk), theme);
    push_vp_hit(hits, sw_hk, HitId::SettingsToggleHotkeys);

    let mut hk_y = f4_y + 28.0;
    if hk.enabled {
        let p_lbl = if is_en {
            format!("Redact: {} ▾", hk.toggle_privacy)
        } else {
            format!("脱敏: {} ▾", hk.toggle_privacy)
        };
        let p_w = (factories.measure_text_width(&p_lbl, &fonts.mono_small) + 16.0).clamp(112.0, 178.0);
        let p_r = rect_f(x0 + pad, hk_y, p_w, 22.0);
        draw_pill_badge(
            rt,
            fonts,
            p_r,
            &p_lbl,
            if hov(&p_r) { theme.hover } else { theme.surface_subtle },
            theme.text,
            Some(theme.border),
        );
        push_vp_hit(hits, p_r, HitId::SettingsCycleHotkeyPrivacy);

        let f_lbl = if is_en {
            format!("Focus: {} ▾", hk.quick_focus)
        } else {
            format!("专注: {} ▾", hk.quick_focus)
        };
        let f_w = (factories.measure_text_width(&f_lbl, &fonts.mono_small) + 16.0).clamp(112.0, 178.0);
        let f_r = rect_f(p_r.right + 8.0, hk_y, f_w, 22.0);
        draw_pill_badge(
            rt,
            fonts,
            f_r,
            &f_lbl,
            if hov(&f_r) { theme.hover } else { theme.surface_subtle },
            theme.text,
            Some(theme.border),
        );
        push_vp_hit(hits, f_r, HitId::SettingsCycleHotkeyFocus);

        let mins_r = rect_f(x0 + col_w - pad - 126.0, hk_y, 126.0, 22.0);
        let m_idx = match hk.quick_focus_mins {
            0..=35 => 0,
            36..=52 => 1,
            _ => 2,
        };
        let msegs = draw_segmented_control(
            rt,
            fonts,
            theme,
            mins_r,
            &["25m", "45m", "60m"],
            m_idx,
            if mouse_in_vp { ui.mouse_dip } else { None },
        );
        if msegs.len() == 3 {
            push_vp_hit(hits, msegs[0], HitId::SettingsHotkeyFocusMins(25));
            push_vp_hit(hits, msegs[1], HitId::SettingsHotkeyFocusMins(45));
            push_vp_hit(hits, msegs[2], HitId::SettingsHotkeyFocusMins(60));
        }
        hk_y += 30.0;
    }
    if let Some(warn) = hotkey_warn {
        let wr = rect_f(x0 + pad, hk_y, col_w - pad * 2.0, 22.0);
        fill_round_rect(rt, wr, 5.0, theme.amber_soft);
        stroke_round_rect(rt, wr, 5.0, theme.amber.with_alpha(0.45), 0.8);
        let warn_txt = if is_en {
            format!("Hotkey conflict: {warn}")
        } else {
            format!("快捷键冲突：{warn}")
        };
        draw_text(
            rt,
            &warn_txt,
            &fonts.ui_micro,
            rect_f(wr.left + 8.0, wr.top, wr.right - wr.left - 16.0, 22.0),
            theme.amber_text,
        );
    }

    y = c2.bottom + 12.0;

    // --- Card 3: 规则、分类与忽略应用 / Categories, Rules & Ignored Apps ---
    let c3 = rect_f(x0, y, col_w, c3_h);
    draw_card(rt, c3, 12.0, theme);

    let row_a = rect_f(x0 + 8.0, c3.top + 6.0, col_w - 16.0, 38.0);
    if hov(&row_a) {
        fill_round_rect(rt, row_a, 7.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "自定义分类、归类规则与项目", "Custom Categories, Rules & Projects"),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, row_a.top + 9.0, 290.0, 20.0),
        theme.text,
    );
    let rule_summary = if is_en {
        format!(
            "{} rules · {} categories ›",
            snapshot.rules.rules.len(),
            snapshot.rules.categories.len().max(6)
        )
    } else {
        format!(
            "{} 条规则 · {} 个分类 ›",
            snapshot.rules.rules.len(),
            snapshot.rules.categories.len().max(6)
        )
    };
    draw_text(
        rt,
        &rule_summary,
        &fonts.ui_small_right,
        rect_f(x0 + col_w - pad - 196.0, row_a.top + 9.0, 196.0, 20.0),
        if hov(&row_a) { theme.accent } else { theme.sub },
    );
    push_vp_hit(hits, row_a, HitId::SettingsAdvancedMode(true));

    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c3.top + 48.0, theme.grid);

    // Row 2: Ignored Apps chips directly accessible from main Preferences
    let ig_y = c3.top + 58.0;
    let ig_lbl_w = if is_en { 90.0 } else { 78.0 };
    draw_text(
        rt,
        tr(is_en, "已忽略应用", "Ignored Apps"),
        &fonts.ui_reg,
        rect_f(x0 + pad, ig_y, ig_lbl_w, 22.0),
        theme.text,
    );
    let ig_x = x0 + pad + ig_lbl_w + 4.0;
    if ignored_apps.is_empty() {
        draw_text(
            rt,
            tr(
                is_en,
                "暂无（可在「今日」应用分类下拉菜单中一键忽略）",
                "None (ignore any app from its category menu in Activity)",
            ),
            &fonts.ui_micro,
            rect_f(ig_x, ig_y + 2.0, col_w - pad - ig_lbl_w - 24.0, 18.0),
            theme.muted,
        );
    } else {
        let mut cx = ig_x;
        let max_x = x0 + col_w - pad;
        let mut shown = 0usize;
        let offset = ui.ignored_offset % ignored_apps.len().max(1);
        for exe in ignored_apps.iter().cycle().skip(offset).take(ignored_apps.len()) {
            let short = exe
                .strip_suffix(".exe")
                .or_else(|| exe.strip_suffix(".EXE"))
                .unwrap_or(exe);
            let disp = if privacy_mode {
                if is_en {
                    format!("App-{} ×", (shown + offset) % ignored_apps.len() + 1)
                } else {
                    format!("应用-{} ×", (shown + offset) % ignored_apps.len() + 1)
                }
            } else {
                format!("{short} ×")
            };
            let w_chip = (factories.measure_text_width(&disp, &fonts.ui_micro) + 14.0).clamp(48.0, 128.0);
            let remaining = ignored_apps.len().saturating_sub(shown + 1);
            let reserve_more = if remaining > 0 { 62.0 } else { 0.0 };
            if cx + w_chip + reserve_more > max_x && shown > 0 {
                let more = rect_f(cx, ig_y, max_x - cx, 22.0);
                draw_text(
                    rt,
                    tr(is_en, "下一组 ›", "Next ›"),
                    &fonts.ui_micro_center,
                    more,
                    theme.accent,
                );
                push_vp_hit(hits, more, HitId::SettingsNextIgnored((offset + shown) % ignored_apps.len()));
                break;
            }
            let cr = rect_f(cx, ig_y + 1.0, w_chip.min(max_x - cx), 20.0);
            let c_hov = hov(&cr);
            draw_pill_badge(
                rt,
                fonts,
                cr,
                &disp,
                if c_hov { theme.danger_soft } else { theme.surface_subtle },
                if c_hov { theme.danger } else { theme.sub },
                Some(if c_hov { theme.danger.with_alpha(0.55) } else { theme.border }),
            );
            push_vp_hit(hits, cr, HitId::SettingsRemoveIgnoredApp(exe.clone()));
            cx += w_chip + 6.0;
            shown += 1;
        }
    }

    y = c3.bottom + 12.0;

    // --- Card 4: 数据管理、保留期与本地备份 / Data Hygiene, Retention & Local Backup ---
    let c4 = rect_f(x0, y, col_w, c4_h);
    draw_card(rt, c4, 12.0, theme);

    // Row 1: Auto Retention Policy (`永不 | 90天 | 180天 | 365天`) + Preview Purge button
    let d1_y = c4.top + 14.0;
    draw_text(
        rt,
        tr(is_en, "自动保留期", "Auto-Purge Logs"),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, d1_y, 124.0, 24.0),
        theme.text,
    );
    let ret_days = snapshot.config.collector.retention_days;
    let ret_idx = match ret_days {
        0 => 0,
        1..=120 => 1,
        121..=240 => 2,
        _ => 3,
    };
    let ret_seg_w = 216.0;
    let ret_btn_w = if ret_days > 0 { 84.0 } else { 0.0 };
    let ret_r = rect_f(
        x0 + col_w - pad - ret_btn_w - if ret_days > 0 { 8.0 } else { 0.0 } - ret_seg_w,
        d1_y,
        ret_seg_w,
        24.0,
    );
    let rsegs = draw_segmented_control(
        rt,
        fonts,
        theme,
        ret_r,
        &[
            tr(is_en, "永不", "Never"),
            tr(is_en, "90天", "90d"),
            tr(is_en, "180天", "180d"),
            tr(is_en, "365天", "365d"),
        ],
        ret_idx,
        if mouse_in_vp { ui.mouse_dip } else { None },
    );
    if rsegs.len() == 4 {
        push_vp_hit(hits, rsegs[0], HitId::SettingsRetentionDays(0));
        push_vp_hit(hits, rsegs[1], HitId::SettingsRetentionDays(90));
        push_vp_hit(hits, rsegs[2], HitId::SettingsRetentionDays(180));
        push_vp_hit(hits, rsegs[3], HitId::SettingsRetentionDays(365));
    }
    if ret_days > 0 {
        let pr = rect_f(x0 + col_w - pad - ret_btn_w, d1_y, ret_btn_w, 24.0);
        draw_secondary_button(rt, fonts, theme, pr, tr(is_en, "预览清理", "Preview"), hov(&pr));
        push_vp_hit(hits, pr, HitId::OpenRetentionPurgePreview);
    }
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c4.top + 48.0, theme.grid);

    // Row 2: Per-App History Purge
    let d2_y = c4.top + 56.0;
    draw_text(
        rt,
        tr(is_en, "按应用清理历史数据", "Purge History by App"),
        &fonts.ui_reg,
        rect_f(x0 + pad, d2_y, 200.0, 20.0),
        theme.text,
    );
    draw_text(
        rt,
        tr(
            is_en,
            "预览受影响天数与时长后再二次确认删除",
            "Preview affected days & hours before permanent deletion",
        ),
        &fonts.ui_micro,
        rect_f(x0 + pad, d2_y + 19.0, col_w - pad * 2.0 - 120.0, 14.0),
        theme.muted,
    );
    let purge_btn = rect_f(x0 + col_w - pad - 104.0, d2_y + 4.0, 104.0, 26.0);
    draw_secondary_button(
        rt,
        fonts,
        theme,
        purge_btn,
        tr(is_en, "选择应用清理", "Purge App…"),
        hov(&purge_btn),
    );
    push_vp_hit(hits, purge_btn, HitId::OpenAppPurgeModal);
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c4.top + 96.0, theme.grid);

    // Row 3: One-Click Local ZIP Backup
    let d3_y = c4.top + 104.0;
    draw_text(
        rt,
        tr(is_en, "一键打包本地备份", "Export Local Backup"),
        &fonts.ui_reg,
        rect_f(x0 + pad, d3_y, 200.0, 20.0),
        theme.text,
    );
    draw_text(
        rt,
        tr(
            is_en,
            "打包配置、规则、历史事件与离线补录为本地 .zip（不联网）",
            "Bundle config, rules, events & offline logs into a local .zip",
        ),
        &fonts.ui_micro,
        rect_f(x0 + pad, d3_y + 19.0, col_w - pad * 2.0 - 124.0, 14.0),
        theme.muted,
    );
    let bak_btn = rect_f(x0 + col_w - pad - 108.0, d3_y + 4.0, 108.0, 26.0);
    draw_primary_button(
        rt,
        fonts,
        theme,
        bak_btn,
        tr(is_en, "备份数据 (.zip)", "Export ZIP"),
        hov(&bak_btn),
    );
    push_vp_hit(hits, bak_btn, HitId::BackupLocalData);
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c4.top + 144.0, theme.grid);

    // Row 4: Local Data Directory + Store uninstall hint
    let row_b = rect_f(x0 + 8.0, c4.top + 148.0, col_w - 16.0, 50.0);
    if hov(&row_b) {
        fill_round_rect(rt, row_b, 7.0, theme.hover);
    }
    let dir_lbl_w = if is_en { 120.0 } else { 104.0 };
    draw_text(
        rt,
        tr(is_en, "本地数据目录", "Local Data Folder"),
        &fonts.ui_reg,
        rect_f(x0 + pad, row_b.top + 6.0, dir_lbl_w, 18.0),
        theme.text,
    );
    let dir_txt = redactor.path(&snapshot.data_dir_display);
    draw_text(
        rt,
        &dir_txt,
        &fonts.mono_small,
        rect_f(
            x0 + pad + dir_lbl_w,
            row_b.top + 7.0,
            col_w - pad * 2.0 - dir_lbl_w - 104.0,
            17.0,
        ),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, STORE_UNINSTALL_BACKUP_HINT_ZH, STORE_UNINSTALL_BACKUP_HINT_EN),
        &fonts.ui_micro,
        rect_f(x0 + pad, row_b.top + 27.0, col_w - pad * 2.0 - 102.0, 16.0),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, "打开目录 ›", "Open Folder ›"),
        &fonts.ui_small_right,
        rect_f(x0 + col_w - pad - 96.0, row_b.top + 15.0, 96.0, 20.0),
        if hov(&row_b) { theme.accent } else { theme.sub },
    );
    push_vp_hit(hits, row_b, HitId::OpenDataDir);

    // --- Subtle Star Funnel Pill + Quiet Open-Source Colophon Footer ---
    let foot_y = c4.bottom + 10.0;
    let star_r = rect_f(x0, foot_y, col_w, 28.0);
    let star_hov = hov(&star_r);
    fill_round_rect(
        rt,
        star_r,
        8.0,
        if star_hov {
            theme.accent_soft
        } else {
            theme.surface_subtle
        },
    );
    stroke_round_rect(
        rt,
        star_r,
        8.0,
        if star_hov {
            theme.accent.with_alpha(0.50)
        } else {
            theme.border.with_alpha(0.75)
        },
        0.85,
    );
    draw_text(
        rt,
        tr(
            is_en,
            "★ 免费纯本地开源 · 觉得好用欢迎去 GitHub 点星支持 ›",
            "★ Free & local-only open source · Star DayDial on GitHub ›",
        ),
        &fonts.ui_small_center,
        star_r,
        if star_hov { theme.accent } else { theme.sub },
    );
    push_vp_hit(hits, star_r, HitId::OpenGithubRepo);

    let meta_y = star_r.bottom + 6.0;
    let issues_w = if is_en { 80.0 } else { 72.0 };
    let issues_r = rect_f(x0 + col_w - issues_w, meta_y, issues_w, 22.0);
    let meta_w = (issues_r.left - 12.0 - (x0 + 4.0)).max(140.0);
    let meta_txt = if is_en {
        format!(
            "DayDial v{} · MIT License · 100% Local & Zero Network",
            env!("CARGO_PKG_VERSION")
        )
    } else {
        format!("DayDial v{} · MIT 开源 · 本地零联网", env!("CARGO_PKG_VERSION"))
    };
    draw_text(
        rt,
        &meta_txt,
        &fonts.ui_micro,
        rect_f(x0 + 4.0, meta_y + 3.0, meta_w, 16.0),
        theme.muted,
    );

    if hov(&issues_r) {
        fill_round_rect(rt, issues_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "问题反馈 ›", "Feedback ›"),
        &fonts.ui_small_right,
        rect_f(issues_r.left, issues_r.top, issues_w - 4.0, 22.0),
        if hov(&issues_r) { theme.accent } else { theme.sub },
    );
    push_vp_hit(hits, issues_r, HitId::OpenGithubIssues);

    pop_clip(rt);

    if max_scroll > 1.0 {
        draw_scrollbar(
            rt,
            rect_f(body.right - 6.0, vp.top + 2.0, 5.0, vp_h - 4.0),
            total_content_h,
            vp_h,
            ui.preferences_scroll,
            theme,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_projects_gallery(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) -> Option<HoverTooltip> {
    draw_card(rt, r, 10.0, theme);
    PROJECT_PILL_RECTS.with(|m| m.borrow_mut().clear());
    PROJECT_MERGE_RECTS.with(|m| m.borrow_mut().clear());

    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let header_h = 38.0;
    let rows = collect_projects_view(snapshot);

    draw_text(
        rt,
        tr(is_en, "已识别项目", "Detected Projects"),
        &fonts.ui_section,
        rect_f(r.left + 16.0, r.top + 8.0, 150.0, 22.0),
        theme.text,
    );

    let add_w = 56.0;
    let add_r = rect_f(r.right - 12.0 - add_w, r.top + 8.0, add_w, 22.0);
    draw_ghost_button(
        rt,
        fonts,
        theme,
        add_r,
        tr(is_en, "+ 新建", "+ New"),
        ui.proj_editor_open,
        ui.is_hovered(&add_r),
    );
    hits.push(add_r, HitId::AddProject);

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    // Quantize viewport height to an exact integer count of complete rows so at 840×540
    // the 3rd project row is NEVER sliced in half or stripped of clickable hit rects.
    let raw_h = (r.bottom - r.top - header_h - 10.0).max(52.0);
    let row_h = 54.0_f32;
    let vis_rows = (raw_h / row_h).floor().max(1.0);
    let fitted_h = (vis_rows * row_h).min(raw_h);
    let vp_top = (r.top + header_h + 5.0 + (raw_h - fitted_h) * 0.5).floor();
    let vp = rect_f(r.left + 8.0, vp_top, cw - 16.0, fitted_h);
    let view_h = vp.bottom - vp.top;

    if rows.is_empty() {
        draw_text(
            rt,
            tr(
                is_en,
                "使用编辑器或设计工具后将自动聚合跨应用项目，或点击「+ 新建」手动创建",
                "Projects auto-aggregate from editors & tools, or click '+ New' to create one",
            ),
            &fonts.ui_small_center,
            vp,
            theme.muted,
        );
        return None;
    }

    let content_h = rows.len() as f32 * row_h;
    let max_scroll = (content_h - view_h).max(0.0);
    ui.project_list_scroll = ui.project_list_scroll.clamp(0.0, max_scroll);

    let sb_pad = if content_h > view_h + 1.0 { 9.0 } else { 0.0 };
    let row_w = (vp.right - vp.left - sb_pad).max(160.0);
    let mouse_in_vp = ui.cat_picker.is_none()
        && ui.proj_picker.is_none()
        && !ui.has_blocking_modal()
        && ui
            .mouse_dip
            .map(|(mx, my)| hit_rect(&vp, mx, my))
            .unwrap_or(false);

    let mut lock_tip: Option<HoverTooltip> = None;

    push_clip(rt, vp);
    for (idx, row) in rows.iter().enumerate() {
        let ry = vp.top + idx as f32 * row_h - ui.project_list_scroll;
        if ry + row_h <= vp.top + 0.5 || ry >= vp.bottom - 0.5 {
            continue;
        }
        let rr = rect_f(vp.left, ry, row_w, row_h - 4.0);
        let is_hov = mouse_in_vp && ui.is_hovered(&rr);
        if is_hov {
            fill_round_rect(rt, rr, 6.0, theme.hover);
        }

        let cat_def = resolve_category(
            &snapshot.rules,
            row.category,
            row.category_id.as_deref(),
        );
        let cat_col = theme.palette_color(&cat_def.color_key);
        let cat_soft = theme.palette_soft(&cat_def.color_key);
        let cat_fg = theme.palette_text(&cat_def.color_key);
        fill_round_rect(rt, rect_f(rr.left + 8.0, rr.top + 11.5, 7.0, 7.0), 2.0, cat_col);

        // Right-aligned fixed controls on Line 1: [Lock] <- [7d Dur] <- [Cat Pill]
        // Sensitive lock reflects ONLY `row.sensitive` (never conflated with global `privacy_mode`!).
        let lock_w = 24.0;
        let lock_r = rect_f(rr.right - 6.0 - lock_w, rr.top + 6.0, lock_w, 20.0);
        let lock_hov = mouse_in_vp && ui.is_hovered(&lock_r);
        let lock_active = row.sensitive;
        if lock_active {
            fill_round_rect(rt, lock_r, 4.5, theme.amber_soft);
            stroke_round_rect(rt, lock_r, 4.5, theme.amber.with_alpha(0.55), 0.9);
        } else if lock_hov {
            fill_round_rect(rt, lock_r, 4.5, theme.surface_subtle);
            stroke_round_rect(rt, lock_r, 4.5, theme.border, 0.8);
        }
        draw_lock_icon(
            factories,
            rt,
            lock_r.left + lock_w * 0.5,
            lock_r.top + 10.5,
            0.85,
            if lock_active {
                theme.amber_text
            } else if lock_hov {
                theme.text
            } else {
                theme.muted
            },
        );
        let clamp_hit = |r_in: D2D_RECT_F| -> Option<D2D_RECT_F> {
            let c = D2D_RECT_F {
                left: r_in.left,
                top: r_in.top.max(vp.top),
                right: r_in.right,
                bottom: r_in.bottom.min(vp.bottom),
            };
            (c.bottom > c.top + 2.0).then_some(c)
        };
        if let Some(lh) = clamp_hit(lock_r) {
            hits.push(lh, HitId::ProjectToggleSensitive(idx));
            if lock_hov {
                let tip_txt = if row.sensitive {
                    tr(
                        is_en,
                        "敏感项目 · 即使未开全局脱敏，导出分享卡/日报/数据时也会自动匿名（点击取消）",
                        "Sensitive project · Auto-masked on card/report/data exports even when global Redact is off (click to unlock)",
                    )
                } else {
                    tr(
                        is_en,
                        "点击锁定为敏感项目（即使未开全局脱敏，导出分享卡/日报/数据时也会自动匿名）",
                        "Lock as sensitive project (auto-masked on all card/report/data exports)",
                    )
                };
                lock_tip = Some(HoverTooltip {
                    anchor_x: lock_r.left,
                    anchor_y: lock_r.bottom + 6.0,
                    lines: vec![TooltipLine::muted(tip_txt)],
                });
            }
        }

        let dur_w = 50.0;
        let dur_x = lock_r.left - 4.0 - dur_w;
        draw_text(
            rt,
            &fmt_duration(row.recent_secs),
            &fonts.mono_small_right,
            rect_f(dur_x, rr.top + 6.0, dur_w, 20.0),
            theme.sub,
        );

        let cat_lbl = format!("{} ▾", cat_def.display_short_name(is_en));
        let cat_w = (factories.measure_text_width(&cat_lbl, &fonts.ui_micro) + 14.0)
            .clamp(46.0, 76.0);
        let cat_r = rect_f(dur_x - 4.0 - cat_w, rr.top + 7.0, cat_w, 18.0);
        let is_picker_open = matches!(
            &ui.cat_picker,
            Some(CategoryPickerState {
                target: CategoryPickerTarget::Project(p),
                ..
            }) if p.eq_ignore_ascii_case(&row.name)
        );
        let cat_hov = mouse_in_vp && ui.is_hovered(&cat_r);
        draw_pill_badge(
            rt,
            fonts,
            cat_r,
            &cat_lbl,
            if cat_hov || is_picker_open {
                cat_col.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
            } else {
                cat_soft
            },
            cat_fg,
            if is_picker_open {
                Some(theme.accent)
            } else if cat_hov {
                Some(cat_col.with_alpha(0.6))
            } else {
                None
            },
        );
        PROJECT_PILL_RECTS.with(|m| {
            m.borrow_mut().insert(idx, cat_r);
        });
        if let Some(ch) = clamp_hit(cat_r) {
            hits.push(ch, HitId::ProjectCycleCat(idx));
        }

        // Line 1 Left: Project Name (strictly redacted to alias when Privacy Mode ON!)
        let disp_name = redactor.project(&row.name);
        let name_x = rr.left + 21.0;
        let name_w = (cat_r.left - 6.0 - name_x).max(40.0);
        draw_text(
            rt,
            &disp_name,
            &fonts.ui_reg_semi,
            rect_f(name_x, rr.top + 6.0, name_w, 20.0),
            if privacy_mode {
                theme.amber_text
            } else {
                theme.text
            },
        );

        // Line 2 Right: Compact Action Links (`档案` · `编辑` · `合并 ▾`)
        let act_y = rr.top + 28.0;
        let merge_w = if is_en { 48.0 } else { 44.0 };
        let edit_w = 30.0;
        let dos_w = if is_en { 44.0 } else { 30.0 };
        let merge_r = rect_f(rr.right - 6.0 - merge_w, act_y, merge_w, 17.0);
        let edit_r = rect_f(merge_r.left - 3.0 - edit_w, act_y, edit_w, 17.0);
        let dos_r = rect_f(edit_r.left - 3.0 - dos_w, act_y, dos_w, 17.0);

        let draw_mini = |r_btn: D2D_RECT_F, txt: &str| {
            let h = mouse_in_vp && ui.is_hovered(&r_btn);
            if h {
                fill_round_rect(rt, r_btn, 4.0, theme.accent_soft);
            }
            draw_text(
                rt,
                txt,
                &fonts.ui_micro_center,
                r_btn,
                if h { theme.accent } else { theme.muted },
            );
        };
        draw_mini(dos_r, tr(is_en, "档案", "Dossier"));
        draw_mini(edit_r, tr(is_en, "编辑", "Edit"));
        draw_mini(merge_r, tr(is_en, "合并▾", "Merge▾"));
        PROJECT_MERGE_RECTS.with(|m| {
            m.borrow_mut().insert(idx, merge_r);
        });
        if let Some(dh) = clamp_hit(dos_r) {
            hits.push(dh, HitId::OpenProjectDossier(row.name.clone()));
        }
        if let Some(eh) = clamp_hit(edit_r) {
            hits.push(eh, HitId::ProjectEdit(idx));
        }
        if let Some(mh) = clamp_hit(merge_r) {
            hits.push(mh, HitId::ProjectMergeStart(idx));
        }

        // Line 2 Left: Contributing cross-app sources or sensitive-export notice
        let mut scrubbed_sources: Vec<String> = Vec::new();
        for src in &row.sources {
            let s = redactor.source_chip(src);
            if !s.is_empty() && !scrubbed_sources.contains(&s) {
                scrubbed_sources.push(s);
            }
        }
        let meta_line = if privacy_mode {
            if scrubbed_sources.is_empty() {
                tr(is_en, "隐私脱敏已生效", "Redaction active").to_string()
            } else {
                scrubbed_sources.join(" · ")
            }
        } else if row.sensitive {
            if scrubbed_sources.is_empty() {
                tr(is_en, "敏感 · 导出自动匿名", "Sensitive · Auto-masked").to_string()
            } else if is_en {
                format!("Auto-masked · {}", scrubbed_sources.join(" · "))
            } else {
                format!("导出匿名 · {}", scrubbed_sources.join(" · "))
            }
        } else if scrubbed_sources.is_empty() {
            "—".to_string()
        } else {
            scrubbed_sources.join(" · ")
        };
        draw_text(
            rt,
            &meta_line,
            &fonts.ui_micro,
            rect_f(name_x, rr.top + 29.0, (dos_r.left - 6.0 - name_x).max(40.0), 15.0),
            if row.sensitive && !privacy_mode { theme.amber_text } else { theme.muted },
        );
    }
    pop_clip(rt);

    draw_scrollbar(
        rt,
        rect_f(vp.right - 5.0, vp.top, 5.0, view_h),
        content_h,
        view_h,
        ui.project_list_scroll,
        theme,
    );

    lock_tip
}

#[allow(clippy::too_many_arguments)]
fn draw_privacy_settings_card(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ignored_apps: &[String],
    redactor: &mut Redactor,
    ui: &PanelUiState,
    hits: &mut HitRegistry,
) {
    draw_card(rt, r, 10.0, theme);

    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let pad = 16.0;
    let header_h = 34.0;
    let footer_h = 28.0;

    // Header: Clean 2-way segmented switcher (`采集设置` | `浮条与提醒`)
    let tab_w = if is_en { 184.0 } else { 162.0 };
    let tab_r = rect_f(r.left + pad, r.top + 6.0, tab_w, 22.0);
    let tab_idx = match ui.settings_card_mode {
        SettingsCardMode::Collector => 0,
        SettingsCardMode::Capsule => 1,
    };
    let tab_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        tab_r,
        &[
            tr(is_en, "采集设置", "Collection"),
            tr(is_en, "浮条与提醒", "Pill & Nudges"),
        ],
        tab_idx,
        ui.mouse_dip,
    );
    if tab_segs.len() == 2 {
        hits.push(tab_segs[0], HitId::SettingsCardMode(SettingsCardMode::Collector));
        hits.push(tab_segs[1], HitId::SettingsCardMode(SettingsCardMode::Capsule));
    }
    let pill_badge = if snapshot.config.capsule.visible {
        tr(is_en, "常驻开启", "Always On")
    } else {
        tr(is_en, "仅托盘", "Tray Only")
    };
    draw_text(
        rt,
        pill_badge,
        &fonts.ui_micro_right,
        rect_f(tab_r.right + 8.0, r.top + 8.0, (r.right - pad - (tab_r.right + 8.0)).max(40.0), 18.0),
        theme.muted,
    );
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    let sw_w = 36.0;
    let sw_h = 18.0;
    let sw_x = r.right - pad - sw_w;
    let left_w = (sw_x - 10.0 - (r.left + pad)).max(120.0);
    let foot_top = r.bottom - footer_h;

    if ui.settings_card_mode == SettingsCardMode::Capsule {
        let cap = &snapshot.config.capsule;
        let cap_w = (cw - pad * 2.0).max(160.0);
        let h1 = 33.0;
        let h2 = 21.0;
        let h3 = 21.0;
        let h4 = 21.0;
        let h5 = 20.0;
        let sum_h = h1 + h2 + h3 + h4 + h5;
        let interior_h = (foot_top - (r.top + header_h)).max(sum_h + 12.0);
        let outer_pad = if interior_h - sum_h >= 40.0 { 9.0 } else { 6.0 };
        let row_gap = ((interior_h - sum_h - outer_pad * 2.0) / 4.0).max(4.0);

        // Row 1: Resident Floating Pill toggle (default OFF)
        let r1_y = (r.top + header_h + outer_pad).floor();
        draw_text(
            rt,
            tr(is_en, "常驻桌面浮条", "Floating Focus Pill"),
            &fonts.ui_reg_semi,
            rect_f(r.left + pad, r1_y, left_w, 18.0),
            theme.text,
        );
        let vis_r = rect_f(sw_x, r1_y, sw_w, sw_h);
        draw_toggle_switch(rt, vis_r, cap.visible, ui.is_hovered(&vis_r), theme);
        hits.push(vis_r, HitId::SettingsToggleCapsuleVisible);
        draw_text(
            rt,
            tr(
                is_en,
                "默认仅驻留托盘，计时与提醒时自动露头",
                "Tray-only at rest; surfaces for focus sprints & nudges",
            ),
            &fonts.ui_micro,
            rect_f(r.left + pad, r1_y + 18.0, cap_w, 15.0),
            theme.muted,
        );
        draw_h_divider(
            rt,
            r.left + pad,
            r.right - pad,
            r1_y + h1 + row_gap * 0.5,
            theme.grid,
        );

        // Row 2: Pinned Capsule Display Mode (`目标进度` | `当前专注`)
        let r2_y = (r1_y + h1 + row_gap).floor();
        let mode_w = if is_en { 148.0 } else { 136.0 };
        draw_text(
            rt,
            tr(is_en, "常驻显示视角", "Pill Display"),
            &fonts.ui_small,
            rect_f(r.left + pad, r2_y + 1.0, (cw - pad * 2.0 - mode_w - 8.0).max(80.0), 19.0),
            theme.text,
        );
        let mode_idx = match cap.display_mode {
            CapsuleDisplayMode::DailyGoal => 0,
            CapsuleDisplayMode::CurrentActivity => 1,
        };
        let mode_r = rect_f(r.right - pad - mode_w, r2_y, mode_w, 21.0);
        let mode_segs = draw_segmented_control(
            rt,
            fonts,
            theme,
            mode_r,
            &[
                tr(is_en, "目标进度", "Daily Goal"),
                tr(is_en, "当前专注", "Current App"),
            ],
            mode_idx,
            ui.mouse_dip,
        );
        if mode_segs.len() == 2 {
            hits.push(
                mode_segs[0],
                HitId::SettingsCapsuleDisplayMode(CapsuleDisplayMode::DailyGoal),
            );
            hits.push(
                mode_segs[1],
                HitId::SettingsCapsuleDisplayMode(CapsuleDisplayMode::CurrentActivity),
            );
        }
        draw_h_divider(
            rt,
            r.left + pad,
            r.right - pad,
            r2_y + h2 + row_gap * 0.5,
            theme.grid,
        );

        // Row 3: Distraction Auto-Surface Nudge (`关 | 15m | 25m`)
        let r3_y = (r2_y + h2 + row_gap).floor();
        let seg_w = 116.0;
        let off_lbl = tr(is_en, "关", "Off");
        draw_text(
            rt,
            tr(is_en, "分心超时提醒", "Distraction Nudge"),
            &fonts.ui_small,
            rect_f(r.left + pad, r3_y + 1.0, (cw - pad * 2.0 - seg_w - 8.0).max(80.0), 19.0),
            theme.text,
        );
        let d_idx = if cap.auto_surface_distraction_mins == 0 {
            0
        } else if cap.auto_surface_distraction_mins <= 15 {
            1
        } else {
            2
        };
        let d_r = rect_f(r.right - pad - seg_w, r3_y, seg_w, 21.0);
        let d_segs = draw_segmented_control(
            rt,
            fonts,
            theme,
            d_r,
            &[off_lbl, "15m", "25m"],
            d_idx,
            ui.mouse_dip,
        );
        if d_segs.len() == 3 {
            hits.push(d_segs[0], HitId::SettingsDistractionNudge(0));
            hits.push(d_segs[1], HitId::SettingsDistractionNudge(15));
            hits.push(d_segs[2], HitId::SettingsDistractionNudge(25));
        }
        draw_h_divider(
            rt,
            r.left + pad,
            r.right - pad,
            r3_y + h3 + row_gap * 0.5,
            theme.grid,
        );

        // Row 4: Continuous Screen Stretch Nudge (`关 | 60m | 90m`)
        let r4_y = (r3_y + h3 + row_gap).floor();
        draw_text(
            rt,
            tr(is_en, "久坐用屏提醒", "Stretch Nudge"),
            &fonts.ui_small,
            rect_f(r.left + pad, r4_y + 1.0, (cw - pad * 2.0 - seg_w - 8.0).max(80.0), 19.0),
            theme.text,
        );
        let s_idx = if cap.auto_surface_stretch_mins == 0 {
            0
        } else if cap.auto_surface_stretch_mins <= 60 {
            1
        } else {
            2
        };
        let s_r = rect_f(r.right - pad - seg_w, r4_y, seg_w, 21.0);
        let s_segs = draw_segmented_control(
            rt,
            fonts,
            theme,
            s_r,
            &[off_lbl, "60m", "90m"],
            s_idx,
            ui.mouse_dip,
        );
        if s_segs.len() == 3 {
            hits.push(s_segs[0], HitId::SettingsStretchNudge(0));
            hits.push(s_segs[1], HitId::SettingsStretchNudge(60));
            hits.push(s_segs[2], HitId::SettingsStretchNudge(90));
        }
        draw_h_divider(
            rt,
            r.left + pad,
            r.right - pad,
            r4_y + h4 + row_gap * 0.5,
            theme.grid,
        );

        // Row 5: Auto-Surface on Pause / Privacy Lock toggle
        let r5_y = (r4_y + h4 + row_gap).floor();
        draw_text(
            rt,
            tr(is_en, "暂停 / 脱敏时自动露头", "Show while paused / redacted"),
            &fonts.ui_small,
            rect_f(r.left + pad, r5_y, left_w, 20.0),
            theme.text,
        );
        let tmp_r = rect_f(sw_x, r5_y + 1.0, sw_w, sw_h);
        draw_toggle_switch(rt, tmp_r, cap.auto_surface_temp_states, ui.is_hovered(&tmp_r), theme);
        hits.push(tmp_r, HitId::SettingsToggleTempSurface);

        // Footer: Quick Focus Sprint Launchers + Open Data Dir
        draw_h_divider(rt, r.left + 1.0, r.right - 1.0, foot_top, theme.border);
        let open_w = if is_en { 72.0 } else { 62.0 };
        let open_r = rect_f(r.right - pad - open_w, foot_top + 3.0, open_w, 22.0);
        let open_hov = ui.is_hovered(&open_r);
        if open_hov {
            fill_round_rect(rt, open_r, 4.0, theme.accent_soft);
        }
        draw_text(
            rt,
            tr(is_en, "打开目录 ›", "Open Dir ›"),
            &fonts.ui_small_center,
            open_r,
            if open_hov { theme.accent } else { theme.sub },
        );
        hits.push(open_r, HitId::OpenDataDir);

        let b_w = if is_en { 74.0 } else { 68.0 };
        let b1 = rect_f(r.left + pad, foot_top + 4.0, b_w, 20.0);
        let b1_hov = ui.is_hovered(&b1);
        draw_pill_badge(
            rt,
            fonts,
            b1,
            tr(is_en, "25m 专注", "25m Focus"),
            if b1_hov { theme.accent } else { theme.accent_soft },
            if b1_hov { theme.surface } else { theme.accent },
            Some(theme.accent.with_alpha(0.45)),
        );
        hits.push(b1, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(25)));

        let b2 = rect_f(b1.right + 6.0, foot_top + 4.0, b_w, 20.0);
        let b2_hov = ui.is_hovered(&b2);
        draw_pill_badge(
            rt,
            fonts,
            b2,
            tr(is_en, "45m 专注", "45m Focus"),
            if b2_hov { theme.hover } else { theme.surface_subtle },
            if b2_hov { theme.text } else { theme.sub },
            Some(theme.border),
        );
        hits.push(b2, HitId::FocusTimerCmd(FocusTimerIpcCmd::StartFocus(45)));
        return;
    }

    // Measure live Browser UIA status caption dynamically so every row shares an equal vertical rhythm
    let (uia_caption, uia_verified) = uia_status_caption(snapshot, privacy_mode, redactor);
    let cap_w = (cw - pad * 2.0).max(160.0);
    let cap_h = if factories.measure_text_width(&uia_caption, &fonts.ui_micro) <= cap_w - 2.0 {
        14.0
    } else {
        26.0
    };

    let has_ignored = !ignored_apps.is_empty();
    let h1 = 19.0 + cap_h;
    let h2 = 20.0;
    let h3 = 20.0;
    let h4 = 21.0;
    let h5 = 21.0;
    let h6 = if has_ignored { 21.0 } else { 0.0 };
    let sum_h = h1 + h2 + h3 + h4 + h5 + h6;
    let num_gaps = if has_ignored { 5.0 } else { 4.0 };
    let interior_h = (foot_top - (r.top + header_h)).max(sum_h + 12.0);
    let outer_pad = if interior_h - sum_h >= 44.0 { 10.0 } else { 7.0 };
    let row_gap = ((interior_h - sum_h - outer_pad * 2.0) / num_gaps).max(4.0);

    // Row 1: Opt-in Browser UIA Domain Reader
    let r1_y = (r.top + header_h + outer_pad).floor();
    draw_text(
        rt,
        tr(is_en, "浏览器地址栏域名识别", "Browser Hostname Split"),
        &fonts.ui_reg_semi,
        rect_f(r.left + pad, r1_y, left_w, 18.0),
        theme.text,
    );
    let uia_on = snapshot.config.collector.enable_browser_uia;
    let uia_sw_r = rect_f(sw_x, r1_y, sw_w, sw_h);
    draw_toggle_switch(rt, uia_sw_r, uia_on, ui.is_hovered(&uia_sw_r), theme);
    hits.push(uia_sw_r, HitId::ToggleBrowserUia);

    draw_text(
        rt,
        &uia_caption,
        &fonts.ui_micro_wrap,
        rect_f(r.left + pad, r1_y + 19.0, cap_w, cap_h + 2.0),
        if uia_verified {
            theme.accent
        } else {
            theme.muted
        },
    );

    draw_h_divider(
        rt,
        r.left + pad,
        r.right - pad,
        r1_y + h1 + row_gap * 0.5,
        theme.grid,
    );

    // Row 2: Record Window Titles toggle (optional title-less privacy hygiene!)
    let r2_y = (r1_y + h1 + row_gap).floor();
    let rec_lbl_w = if is_en { 130.0 } else { 82.0 };
    draw_text(
        rt,
        tr(is_en, "记录窗口标题", "Record Window Titles"),
        &fonts.ui_small,
        rect_f(r.left + pad, r2_y, rec_lbl_w, 20.0),
        theme.text,
    );
    let rec_titles = snapshot.config.collector.record_window_titles;
    if !rec_titles && left_w >= rec_lbl_w + 74.0 {
        draw_text(
            rt,
            tr(is_en, "关闭时仅记应用名", "App names only"),
            &fonts.ui_micro,
            rect_f(
                r.left + pad + rec_lbl_w + 4.0,
                r2_y + 1.0,
                (left_w - rec_lbl_w - 4.0).max(60.0),
                18.0,
            ),
            theme.muted,
        );
    }
    let rec_sw_r = rect_f(sw_x, r2_y + 1.0, sw_w, sw_h);
    draw_toggle_switch(rt, rec_sw_r, rec_titles, ui.is_hovered(&rec_sw_r), theme);
    hits.push(rec_sw_r, HitId::SettingsToggleRecordTitles);

    draw_h_divider(
        rt,
        r.left + pad,
        r.right - pad,
        r2_y + h2 + row_gap * 0.5,
        theme.grid,
    );

    // Row 3: Media & Meeting AFK Guard
    let r3_y = (r2_y + h2 + row_gap).floor();
    draw_text(
        rt,
        tr(is_en, "影音与会议防误判离开", "Media & Meeting AFK Guard"),
        &fonts.ui_small,
        rect_f(r.left + pad, r3_y, left_w, 20.0),
        theme.text,
    );
    let afk_guard_r = rect_f(sw_x, r3_y + 1.0, sw_w, sw_h);
    draw_toggle_switch(
        rt,
        afk_guard_r,
        snapshot.config.collector.media_afk_guard,
        ui.is_hovered(&afk_guard_r),
        theme,
    );
    hits.push(afk_guard_r, HitId::ToggleMediaAfkGuard);

    draw_h_divider(
        rt,
        r.left + pad,
        r.right - pad,
        r3_y + h3 + row_gap * 0.5,
        theme.grid,
    );

    // Row 4: Configurable Daily Deep-Focus Streak Goal (`1h | 2h | 3h`)
    let r4_y = (r3_y + h3 + row_gap).floor();
    let seg_w = 112.0;
    draw_text(
        rt,
        tr(is_en, "每日深度目标", "Daily Deep Goal"),
        &fonts.ui_small,
        rect_f(
            r.left + pad,
            r4_y + 1.0,
            (cw - pad * 2.0 - seg_w - 8.0).max(80.0),
            19.0,
        ),
        theme.text,
    );
    let goal_secs = snapshot.config.collector.daily_deep_goal_secs;
    let active_goal_idx = if goal_secs <= 3_600 {
        0
    } else if goal_secs <= 7_200 {
        1
    } else {
        2
    };
    let goal_r = rect_f(r.right - pad - seg_w, r4_y, seg_w, 21.0);
    let goal_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        goal_r,
        &["1h", "2h", "3h"],
        active_goal_idx,
        ui.mouse_dip,
    );
    if goal_segs.len() == 3 {
        hits.push(goal_segs[0], HitId::SettingsDeepGoal(3_600));
        hits.push(goal_segs[1], HitId::SettingsDeepGoal(7_200));
        hits.push(goal_segs[2], HitId::SettingsDeepGoal(10_800));
    }

    draw_h_divider(
        rt,
        r.left + pad,
        r.right - pad,
        r4_y + h4 + row_gap * 0.5,
        theme.grid,
    );

    // Row 5: AFK Idle Timeout Segmented Control
    let r5_y = (r4_y + h4 + row_gap).floor();
    draw_text(
        rt,
        tr(is_en, "离开超时", "Idle Timeout"),
        &fonts.ui_small,
        rect_f(
            r.left + pad,
            r5_y + 1.0,
            (cw - pad * 2.0 - seg_w - 8.0).max(80.0),
            19.0,
        ),
        theme.text,
    );
    let afk_secs = snapshot.config.collector.idle_timeout_secs;
    let active_timeout_idx = if afk_secs <= 180 {
        0
    } else if afk_secs <= 300 {
        1
    } else {
        2
    };
    let timeout_r = rect_f(r.right - pad - seg_w, r5_y, seg_w, 21.0);
    let segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        timeout_r,
        &["3m", "5m", "10m"],
        active_timeout_idx,
        ui.mouse_dip,
    );
    if segs.len() == 3 {
        hits.push(segs[0], HitId::SetAfkTimeout(180));
        hits.push(segs[1], HitId::SetAfkTimeout(300));
        hits.push(segs[2], HitId::SetAfkTimeout(600));
    }

    // Row 6 (conditional): Removable User-Ignored App Chips (`已忽略: <app> ×`)
    if has_ignored {
        draw_h_divider(
            rt,
            r.left + pad,
            r.right - pad,
            r5_y + h5 + row_gap * 0.5,
            theme.grid,
        );
        let r6_y = (r5_y + h5 + row_gap).floor();
        let ig_w = if is_en { 50.0 } else { 42.0 };
        draw_text(
            rt,
            tr(is_en, "已忽略", "Ignored"),
            &fonts.ui_micro,
            rect_f(r.left + pad, r6_y + 2.0, ig_w, 17.0),
            theme.muted,
        );
        let mut cx = r.left + pad + ig_w + 2.0;
        let max_x = r.right - pad;
        let mut shown = 0usize;
        let offset = ui.ignored_offset % ignored_apps.len().max(1);
        for exe in ignored_apps.iter().cycle().skip(offset).take(ignored_apps.len()) {
            let short = exe
                .strip_suffix(".exe")
                .or_else(|| exe.strip_suffix(".EXE"))
                .unwrap_or(exe);
            let disp = if privacy_mode {
                if is_en {
                    format!("App-{} ×", (shown + offset) % ignored_apps.len() + 1)
                } else {
                    format!("应用-{} ×", (shown + offset) % ignored_apps.len() + 1)
                }
            } else {
                format!("{short} ×")
            };
            let w_chip = (factories.measure_text_width(&disp, &fonts.ui_micro) + 12.0).clamp(44.0, 112.0);
            let remaining = ignored_apps.len().saturating_sub(shown + 1);
            let reserve_more = if remaining > 0 { 62.0 } else { 0.0 };
            if cx + w_chip + reserve_more > max_x && shown > 0 {
                let more = rect_f(cx, r6_y, max_x - cx, 22.0);
                draw_text(
                    rt,
                    tr(is_en, "下一组 ›", "Next ›"),
                    &fonts.ui_micro_center,
                    more,
                    theme.accent,
                );
                hits.push(more, HitId::SettingsNextIgnored((offset + shown) % ignored_apps.len()));
                break;
            }
            let cr = rect_f(cx, r6_y + 1.0, w_chip.min(max_x - cx), 19.0);
            let hov = ui.is_hovered(&cr);
            draw_pill_badge(
                rt,
                fonts,
                cr,
                &disp,
                if hov { theme.danger_soft } else { theme.surface_subtle },
                if hov { theme.danger } else { theme.sub },
                Some(if hov { theme.danger.with_alpha(0.55) } else { theme.border }),
            );
            hits.push(cr, HitId::SettingsRemoveIgnoredApp(exe.clone()));
            cx += w_chip + 5.0;
            shown += 1;
        }
    }

    // Quiet Bottom Data Dir Footer
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, foot_top, theme.border);
    let dir_shown = redactor.path(&snapshot.data_dir_display);
    let open_w = if is_en { 72.0 } else { 62.0 };
    let open_r = rect_f(r.right - pad - open_w, foot_top + 3.0, open_w, 22.0);
    let open_hov = ui.is_hovered(&open_r);
    if open_hov {
        fill_round_rect(rt, open_r, 4.0, theme.accent_soft);
    }
    draw_text(
        rt,
        tr(is_en, "打开目录 ›", "Open Dir ›"),
        &fonts.ui_small_center,
        open_r,
        if open_hov { theme.accent } else { theme.sub },
    );
    hits.push(open_r, HitId::OpenDataDir);

    draw_text(
        rt,
        &dir_shown,
        &fonts.mono_small,
        rect_f(
            r.left + pad,
            foot_top + 4.0,
            (open_r.left - 8.0 - (r.left + pad)).max(80.0),
            20.0,
        ),
        theme.muted,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_rules_studio_card(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    draw_card(rt, r, 10.0, theme);

    let is_en = snapshot.config.language.is_en();
    let pad = 16.0;
    let header_h = 40.0;

    // Header Left: Clean 2-way segmented switcher (`规则列表` | `分类管理`)
    let mode_w = if is_en { 156.0 } else { 148.0 };
    let mode_r = rect_f(r.left + pad, r.top + 8.0, mode_w, 24.0);
    let mode_idx = match ui.projects_right_mode {
        ProjectsRightMode::Rules => 0,
        ProjectsRightMode::Categories => 1,
    };
    let mode_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        mode_r,
        &[
            tr(is_en, "规则列表", "Rules"),
            tr(is_en, "分类管理", "Categories"),
        ],
        mode_idx,
        ui.mouse_dip,
    );
    if mode_segs.len() == 2 {
        hits.push(mode_segs[0], HitId::ProjectsRightMode(ProjectsRightMode::Rules));
        hits.push(
            mode_segs[1],
            HitId::ProjectsRightMode(ProjectsRightMode::Categories),
        );
    }

    // Header Right CTA (`+ 添加规则` in Rules mode; `+ 新建分类` in Categories mode)
    let add_w = if is_en { 104.0 } else { 80.0 };
    let add_r = rect_f(r.right - pad - add_w, r.top + 8.0, add_w, 24.0);
    match ui.projects_right_mode {
        ProjectsRightMode::Rules => {
            draw_ghost_button(
                rt,
                fonts,
                theme,
                add_r,
                if ui.rule_editor_open {
                    tr(is_en, "收起编辑", "Collapse")
                } else {
                    tr(is_en, "+ 添加规则", "+ Add Rule")
                },
                ui.rule_editor_open,
                ui.is_hovered(&add_r),
            );
            hits.push(add_r, HitId::ToggleRuleEditor);

            draw_rules_mode_body(
                factories,
                rt,
                fonts,
                theme,
                r,
                header_h,
                snapshot,
                privacy_mode,
                redactor,
                ui,
                hits,
            );
        }
        ProjectsRightMode::Categories => {
            draw_ghost_button(
                rt,
                fonts,
                theme,
                add_r,
                if ui.cat_editor_open {
                    tr(is_en, "收起编辑", "Collapse")
                } else {
                    tr(is_en, "+ 新建分类", "+ New Category")
                },
                ui.cat_editor_open,
                ui.is_hovered(&add_r),
            );
            hits.push(add_r, HitId::CategoryAddNew);

            draw_categories_mode_body(
                rt,
                fonts,
                theme,
                r,
                header_h,
                snapshot,
                ui,
                hits,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_rules_mode_body(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    header_h: f32,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    RULE_PILL_RECTS.with(|m| m.borrow_mut().clear());
    RULE_PROJ_ANCHOR.with(|a| *a.borrow_mut() = None);
    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let pad = 16.0;

    // Dynamic Filter Chip Row (`全部` + built-in & custom categories + right-pinned `分心`)
    let chip_y = r.top + header_h + 2.0;
    let dist_w = if is_en { 56.0 } else { 42.0 };
    let dist_r = rect_f(r.right - pad - dist_w, chip_y, dist_w, 20.0);
    let dist_act = ui.rule_distraction_only;
    let dist_hov = ui.is_hovered(&dist_r);
    draw_pill_badge(
        rt,
        fonts,
        dist_r,
        tr(is_en, "分心", "Distract"),
        if dist_act {
            theme.danger_soft
        } else if dist_hov {
            theme.hover
        } else {
            theme.surface_subtle
        },
        if dist_act {
            theme.danger
        } else if dist_hov {
            theme.text
        } else {
            theme.sub
        },
        if dist_act {
            Some(theme.danger.with_alpha(0.55))
        } else if dist_hov {
            Some(theme.border)
        } else {
            None
        },
    );
    hits.push(dist_r, HitId::RuleFilterDistraction);

    let mut cx = r.left + pad;
    let max_cx = dist_r.left - 6.0;
    let cats: Vec<CategoryDef> = if snapshot.rules.categories.is_empty() {
        default_categories()
    } else {
        snapshot.rules.categories.clone()
    };

    // "全部 / All" chip
    let all_r = rect_f(cx, chip_y, 38.0, 20.0);
    let all_act = !ui.rule_distraction_only && ui.rule_cat_filter.is_none() && ui.rule_cat_id_filter.is_none();
    let all_hov = ui.is_hovered(&all_r);
    draw_pill_badge(
        rt,
        fonts,
        all_r,
        tr(is_en, "全部", "All"),
        if all_act { theme.accent_soft } else if all_hov { theme.hover } else { theme.surface_subtle },
        if all_act { theme.accent } else if all_hov { theme.text } else { theme.sub },
        if all_act { Some(theme.accent.with_alpha(0.55)) } else if all_hov { Some(theme.border) } else { None },
    );
    hits.push(all_r, HitId::RuleFilterCatId(None));
    cx = all_r.right + 4.0;

    // Built-in (excluding uncategorized) + all user custom categories
    for def in cats.iter().filter(|c| c.id != "uncategorized") {
        let short_lbl = def.display_short_name(is_en);
        let w_chip = (factories.measure_text_width(short_lbl, &fonts.ui_micro) + 14.0).clamp(36.0, 72.0);
        if cx + w_chip > max_cx {
            break;
        }
        let cr = rect_f(cx, chip_y, w_chip, 20.0);
        let is_act = !ui.rule_distraction_only
            && (ui.rule_cat_id_filter.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&def.id))
                || (ui.rule_cat_id_filter.is_none()
                    && ui.rule_cat_filter.is_some_and(|c| c.builtin_id() == def.id)));
        let is_hov = ui.is_hovered(&cr);
        let col = theme.palette_color(&def.color_key);
        let (bg, fg, border) = if is_act {
            (
                theme.palette_soft(&def.color_key),
                theme.palette_text(&def.color_key),
                Some(col.with_alpha(0.55)),
            )
        } else if is_hov {
            (theme.hover, theme.text, Some(theme.border))
        } else {
            (theme.surface_subtle, theme.sub, None)
        };
        draw_pill_badge(rt, fonts, cr, short_lbl, bg, fg, border);
        hits.push(cr, HitId::RuleFilterCatId(Some(def.id.clone())));
        cx += w_chip + 4.0;
    }

    let mut cur_y = chip_y + 26.0;
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, cur_y, theme.border);
    cur_y += 1.0;

    // Collapsible Inline Rule Editor Drawer
    if ui.rule_editor_open {
        let drawer_h = 84.0;
        let dr = rect_f(r.left + 12.0, cur_y + 7.0, cw - 24.0, drawer_h - 10.0);
        draw_inset_well(rt, dr, 7.0, theme);
        fill_round_rect(
            rt,
            rect_f(dr.left + 1.0, dr.top + 6.0, 3.0, dr.bottom - dr.top - 12.0),
            1.5,
            theme.accent,
        );

        let r1_y = dr.top + 8.0;
        let m_lbl_w = if is_en { 38.0 } else { 32.0 };
        draw_text(
            rt,
            tr(is_en, "匹配", "Match"),
            &fonts.ui_micro,
            rect_f(dr.left + 12.0, r1_y, m_lbl_w, 24.0),
            theme.muted,
        );

        let dist_w = if is_en { 72.0 } else { 64.0 };
        let cat_w = 96.0;
        let dist_r = rect_f(dr.right - 10.0 - dist_w, r1_y, dist_w, 24.0);
        let cat_r = rect_f(dist_r.left - 6.0 - cat_w, r1_y, cat_w, 24.0);
        let input_x = dr.left + 12.0 + m_lbl_w + 2.0;
        let input_w = (cat_r.left - 8.0 - input_x).max(90.0);
        let input_r = rect_f(input_x, r1_y, input_w, 24.0);

        fill_round_rect(rt, input_r, 5.0, theme.surface);
        stroke_round_rect(rt, input_r, 5.0, theme.accent.with_alpha(0.5), 1.0);
        ui.rule_editor_edit_rect = Some(input_r);

        let pat_disp = if ui.rule_editor_pattern.trim().is_empty() {
            tr(
                is_en,
                "输入进程名 / 域名 / 关键词 (如 Code.exe)",
                "App.exe / domain.com / keyword",
            )
        } else {
            ui.rule_editor_pattern.as_str()
        };
        draw_text(
            rt,
            pat_disp,
            &fonts.mono_small,
            rect_f(input_r.left + 8.0, input_r.top, input_w - 14.0, 24.0),
            if ui.rule_editor_pattern.trim().is_empty() {
                theme.muted
            } else {
                theme.text
            },
        );

        // Category cycle button in editor (cycles across ALL built-in & custom categories!)
        let edef = resolve_category(
            &snapshot.rules,
            ui.rule_editor_cat,
            ui.rule_editor_cat_id.as_deref(),
        );
        let ecat_col = theme.palette_color(&edef.color_key);
        let ecat_soft = theme.palette_soft(&edef.color_key);
        let ecat_fg = theme.palette_text(&edef.color_key);
        draw_pill_badge(
            rt,
            fonts,
            cat_r,
            &format!("{} ▾", edef.display_name(is_en)),
            ecat_soft,
            ecat_fg,
            Some(ecat_col.with_alpha(0.55)),
        );
        hits.push(cat_r, HitId::RuleEditorCycleCat);

        // Distraction toggle in editor
        let (d_bg, d_fg, d_bd) = if ui.rule_editor_distraction {
            (
                theme.danger_soft,
                theme.danger,
                Some(theme.danger.with_alpha(0.6)),
            )
        } else {
            (theme.surface, theme.sub, Some(theme.border))
        };
        draw_pill_badge(
            rt,
            fonts,
            dist_r,
            if ui.rule_editor_distraction {
                tr(is_en, "分心打断", "Distraction")
            } else {
                tr(is_en, "正常专注", "Normal")
            },
            d_bg,
            d_fg,
            d_bd,
        );
        hits.push(dist_r, HitId::RuleEditorToggleDistraction);

        // Drawer Row 2: Project Binding selector + short hint + Cancel / Save CTA
        let r2_y = dr.top + 40.0;
        let save_w = 82.0;
        let cancel_w = 56.0;
        let save_r = rect_f(dr.right - 10.0 - save_w, r2_y, save_w, 25.0);
        let cancel_r = rect_f(save_r.left - 6.0 - cancel_w, r2_y, cancel_w, 25.0);

        draw_text(
            rt,
            tr(is_en, "项目", "Project"),
            &fonts.ui_micro,
            rect_f(dr.left + 12.0, r2_y + 1.0, m_lbl_w, 23.0),
            theme.muted,
        );
        let proj_pill_w = if cw < 500.0 { 104.0 } else { 120.0 };
        let proj_pill_r = rect_f(input_x, r2_y + 1.0, proj_pill_w, 23.0);
        let proj_hov = ui.is_hovered(&proj_pill_r);
        let has_proj = !ui.rule_editor_project.trim().is_empty();
        let proj_disp = if has_proj {
            format!("{} ▾", redactor.project(ui.rule_editor_project.trim()))
        } else {
            tr(is_en, "自动提取 ▾", "Auto-detect ▾").to_string()
        };
        draw_pill_badge(
            rt,
            fonts,
            proj_pill_r,
            &proj_disp,
            if has_proj {
                theme.accent_soft
            } else if proj_hov {
                theme.hover
            } else {
                theme.surface
            },
            if has_proj {
                if privacy_mode {
                    theme.amber_text
                } else {
                    theme.accent
                }
            } else if proj_hov {
                theme.text
            } else {
                theme.sub
            },
            Some(if has_proj {
                theme.accent.with_alpha(0.50)
            } else {
                theme.border
            }),
        );
        RULE_PROJ_ANCHOR.with(|a| *a.borrow_mut() = Some(proj_pill_r));
        hits.push(proj_pill_r, HitId::RuleEditorCycleProject);

        let hint_x = proj_pill_r.right + 10.0;
        let hint_w = cancel_r.left - 8.0 - hint_x;
        if hint_w >= 80.0 {
            draw_text(
                rt,
                if hint_w >= 210.0 {
                    tr(
                        is_en,
                        "支持 .exe / 域名 / 标题 / re:正则 / !排除",
                        "Supports .exe / domain / title / re:regex / !excl",
                    )
                } else {
                    tr(
                        is_en,
                        ".exe / 域名 / re:正则 / !排除",
                        ".exe / domain / re: / !excl",
                    )
                },
                &fonts.ui_micro,
                rect_f(hint_x, r2_y + 1.0, hint_w, 23.0),
                theme.muted,
            );
        }
        draw_secondary_button(
            rt,
            fonts,
            theme,
            cancel_r,
            tr(is_en, "取消", "Cancel"),
            ui.is_hovered(&cancel_r),
        );
        draw_primary_button(
            rt,
            fonts,
            theme,
            save_r,
            tr(is_en, "保存规则", "Save Rule"),
            ui.is_hovered(&save_r),
        );
        hits.push(cancel_r, HitId::RuleEditorCancel);
        hits.push(save_r, HitId::RuleEditorSave);

        cur_y += drawer_h + 2.0;
        draw_h_divider(rt, r.left + 1.0, r.right - 1.0, cur_y, theme.border);
        cur_y += 1.0;
    } else if !ui.cat_editor_open {
        ui.rule_editor_edit_rect = None;
    }

    // Table Column Layout (responsive for 1040 down to 880)
    let table_x = r.left + 12.0;
    let table_w = (cw - 24.0).max(260.0);
    let col_act = 48.0;
    let col_dist = 74.0;
    let col_proj = if table_w < 470.0 { 70.0 } else { 90.0 };
    let col_cat = if table_w < 470.0 { 88.0 } else { 108.0 };
    let col_pat = (table_w - col_cat - col_proj - col_dist - col_act - 8.0).max(110.0);

    let x_pat = table_x + 4.0;
    let x_cat = x_pat + col_pat;
    let x_proj = x_cat + col_cat;
    let x_dist = x_proj + col_proj;
    let x_act = x_dist + col_dist;

    // Table Column Header Row
    let th_h = 26.0;
    fill_round_rect(
        rt,
        rect_f(r.left + 1.0, cur_y, cw - 2.0, th_h),
        0.0,
        theme.surface_subtle.with_alpha(0.65),
    );
    draw_text(
        rt,
        tr(is_en, "匹配条件", "Pattern"),
        &fonts.ui_micro,
        rect_f(x_pat, cur_y, col_pat, th_h),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, "所属分类", "Category"),
        &fonts.ui_micro,
        rect_f(x_cat, cur_y, col_cat, th_h),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, "关联项目", "Project"),
        &fonts.ui_micro,
        rect_f(x_proj, cur_y, col_proj, th_h),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, "分心标记", "Distract"),
        &fonts.ui_micro,
        rect_f(x_dist, cur_y, col_dist, th_h),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, "操作", "Action"),
        &fonts.ui_micro_center,
        rect_f(x_act, cur_y, col_act, th_h),
        theme.muted,
    );
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, cur_y + th_h, theme.border);

    let status_h = 28.0;
    let status_y = r.bottom - status_h;
    let raw_top = cur_y + th_h + 2.0;
    let raw_h = (status_y - raw_top - 2.0).max(40.0);

    // Quantize row_h + viewport height to an exact integer count of complete rows so the bottom
    // visible row is NEVER horizontally sliced above the footer divider at any height/drawer state.
    let vis_rows = (raw_h / 37.5).floor().max(1.0);
    let row_h = (raw_h / vis_rows).floor().clamp(36.0, 42.0);
    let fitted_h = (vis_rows * row_h).min(raw_h);
    let vp_top = (raw_top + (raw_h - fitted_h) * 0.5).floor();
    let vp = rect_f(r.left + 8.0, vp_top, cw - 16.0, fitted_h);
    let view_h = vp.bottom - vp.top;

    // Filter & Sort Rules (custom rules first, then built-ins by priority descending)
    let mut visible_rules: Vec<(usize, &MatchRule)> = snapshot
        .rules
        .rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| {
            if ui.rule_distraction_only {
                return rule_effective_distraction(&snapshot.rules, rule);
            }
            if let Some(ref cid) = ui.rule_cat_id_filter {
                let resolved = resolve_category(
                    &snapshot.rules,
                    rule.assign_category,
                    rule.category_id.as_deref(),
                );
                return resolved.id.eq_ignore_ascii_case(cid);
            }
            if let Some(c) = ui.rule_cat_filter {
                return rule.assign_category == c;
            }
            true
        })
        .collect();
    visible_rules.sort_by(|a, b| {
        a.1.builtin
            .cmp(&b.1.builtin)
            .then_with(|| b.1.priority.cmp(&a.1.priority))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });

    let content_h = visible_rules.len() as f32 * row_h;
    let max_scroll = (content_h - view_h).max(0.0);
    ui.rules_scroll = ui.rules_scroll.clamp(0.0, max_scroll);

    let mouse_in_vp = ui
        .mouse_dip
        .map(|(mx, my)| hit_rect(&vp, mx, my))
        .unwrap_or(false);

    if visible_rules.is_empty() {
        draw_text(
            rt,
            tr(is_en, "当前筛选条件下暂无规则", "No rules match the current filter"),
            &fonts.ui_small_center,
            vp,
            theme.muted,
        );
    } else {
        let builtin_defaults = builtin_rule_defaults();

        push_clip(rt, vp);
        for (vis_idx, (orig_idx, rule)) in visible_rules.iter().enumerate() {
            let ry = vp.top + vis_idx as f32 * row_h - ui.rules_scroll;
            if ry + row_h <= vp.top + 0.5 || ry >= vp.bottom - 0.5 {
                continue;
            }
            let rr = rect_f(vp.left, ry, vp.right - vp.left - 8.0, row_h - 1.0);
            let is_hov = mouse_in_vp && ui.is_hovered(&rr);
            if is_hov {
                fill_round_rect(rt, rr, 5.0, theme.hover);
            }
            // Omit trailing hairline on the bottommost complete row touching the footer boundary
            if ry + row_h < vp.bottom - 1.0 {
                draw_h_divider(rt, rr.left + 4.0, rr.right - 4.0, ry + row_h - 1.0, theme.grid);
            }

            let row_visible_for_hit = ry + 4.0 >= vp.top && ry + row_h - 4.0 <= vp.bottom;
            let text_y = ry + (row_h - 22.0) * 0.5;
            let pill_y = ry + (row_h - 21.0) * 0.5;

            // Col 1: Pattern + quiet unboxed `自定义 / Custom` label on custom rules ONLY (clickable to edit!)
            let tag_reserve = if rule.builtin { 6.0 } else { 46.0 };
            let pat_txt = format_rule_pattern_lang(rule, privacy_mode, is_en, redactor);
            let pat_hit = rect_f(x_pat, ry + 4.0, col_pat - 6.0, row_h - 8.0);
            draw_text(
                rt,
                &pat_txt,
                &fonts.mono_small,
                rect_f(x_pat, text_y, (col_pat - tag_reserve - 4.0).max(50.0), 22.0),
                if rule.enabled { theme.text } else { theme.muted },
            );
            if !rule.builtin {
                draw_text(
                    rt,
                    tr(is_en, "自定义", "Custom"),
                    &fonts.ui_micro_right,
                    rect_f(x_pat + col_pat - 46.0, text_y, 40.0, 22.0),
                    theme.muted,
                );
            }
            if row_visible_for_hit {
                hits.push(pat_hit, HitId::Custom(HIT_RULE_ROW_EDIT, *orig_idx));
            }

            // Col 2: Clickable Category Pill (opens Floating Category Picker Popover!)
            let rdef = resolve_category(
                &snapshot.rules,
                rule.assign_category,
                rule.category_id.as_deref(),
            );
            let cat_col = theme.palette_color(&rdef.color_key);
            let cat_soft = theme.palette_soft(&rdef.color_key);
            let cat_fg = theme.palette_text(&rdef.color_key);
            let cat_lbl = if col_cat < 98.0 {
                format!("{} ▾", rdef.display_short_name(is_en))
            } else {
                format!("{} ▾", rdef.display_name(is_en))
            };
            let cat_r = rect_f(x_cat, pill_y, col_cat - 8.0, 21.0);
            let is_picker_open = matches!(
                &ui.cat_picker,
                Some(CategoryPickerState {
                    target: CategoryPickerTarget::Rule(rid),
                    ..
                }) if rid == &rule.id
            );
            let cat_hov = mouse_in_vp && ui.is_hovered(&cat_r);
            draw_pill_badge(
                rt,
                fonts,
                cat_r,
                &cat_lbl,
                if cat_hov || is_picker_open {
                    cat_col.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
                } else {
                    cat_soft
                },
                cat_fg,
                if is_picker_open {
                    Some(theme.accent)
                } else if cat_hov {
                    Some(cat_col.with_alpha(0.6))
                } else {
                    None
                },
            );
            if row_visible_for_hit {
                RULE_PILL_RECTS.with(|m| {
                    m.borrow_mut().insert(*orig_idx, cat_r);
                });
                hits.push(cat_r, HitId::RuleCycleCat(*orig_idx));
            }

            // Col 3: Assigned Project (strictly redacted in Privacy Mode!)
            let (proj_txt, proj_col) = match rule.assign_project.as_deref() {
                Some(p) if !p.is_empty() => (
                    redactor.project(p),
                    if privacy_mode {
                        theme.amber_text
                    } else {
                        theme.text
                    },
                ),
                _ => ("—".to_string(), theme.muted),
            };
            draw_text(
                rt,
                &proj_txt,
                &fonts.ui_small,
                rect_f(x_proj, text_y, col_proj - 6.0, 22.0),
                proj_col,
            );

            // Col 4: Distraction Pill ONLY when active (quiet `+ 分心` on hover when inactive — zero `[正常]` spam!)
            let is_dist = rule_effective_distraction(&snapshot.rules, rule);
            let dist_r = rect_f(x_dist, pill_y, col_dist - 8.0, 21.0);
            let dist_hov = mouse_in_vp && ui.is_hovered(&dist_r);
            if is_dist {
                draw_pill_badge(
                    rt,
                    fonts,
                    dist_r,
                    tr(is_en, "分心", "Distract"),
                    theme.danger_soft,
                    theme.danger,
                    Some(theme.danger.with_alpha(if dist_hov { 0.85 } else { 0.50 })),
                );
            } else if is_hov || dist_hov {
                if dist_hov {
                    fill_round_rect(rt, dist_r, 4.5, theme.surface_subtle);
                }
                draw_text(
                    rt,
                    tr(is_en, "+ 分心", "+ Distract"),
                    &fonts.ui_micro_center,
                    dist_r,
                    if dist_hov { theme.text } else { theme.muted },
                );
            }
            if row_visible_for_hit {
                hits.push(dist_r, HitId::RuleToggleDistraction(*orig_idx));
            }

            // Col 5: Delete (custom) or Reset (ONLY when built-in rule was actually modified!)
            let show_act = !rule.builtin || is_builtin_rule_modified(rule, &builtin_defaults);
            if show_act {
                let act_r = rect_f(x_act, pill_y, col_act - 4.0, 21.0);
                let act_hov = mouse_in_vp && ui.is_hovered(&act_r);
                if act_hov {
                    fill_round_rect(
                        rt,
                        act_r,
                        4.5,
                        if rule.builtin {
                            theme.surface_subtle
                        } else {
                            theme.danger_soft
                        },
                    );
                }
                let act_fg: ColorF = if rule.builtin {
                    if act_hov { theme.text } else { theme.muted }
                } else if act_hov {
                    theme.danger
                } else {
                    theme.sub
                };
                draw_text(
                    rt,
                    if rule.builtin {
                        tr(is_en, "还原", "Reset")
                    } else {
                        tr(is_en, "删除", "Delete")
                    },
                    &fonts.ui_micro_center,
                    act_r,
                    act_fg,
                );
                if row_visible_for_hit {
                    hits.push(act_r, HitId::RuleDeleteOrReset(*orig_idx));
                }
            }
        }
        pop_clip(rt);

        draw_scrollbar(
            rt,
            rect_f(vp.right - 5.0, vp.top, 5.0, view_h),
            content_h,
            view_h,
            ui.rules_scroll,
            theme,
        );
    }

    // Quiet Bottom Status Bar
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, status_y, theme.border);
    let total_cnt = snapshot.rules.rules.len();
    let custom_cnt = snapshot.rules.rules.iter().filter(|x| !x.builtin).count();
    let foot_txt = if custom_cnt > 0 {
        if is_en {
            format!("{total_cnt} rules · {custom_cnt} custom")
        } else {
            format!("{total_cnt} 条规则 · 自定义 {custom_cnt} 条")
        }
    } else if is_en {
        format!("{total_cnt} rules")
    } else {
        format!("{total_cnt} 条规则")
    };
    draw_text(
        rt,
        &foot_txt,
        &fonts.ui_micro,
        rect_f(r.left + pad, status_y + 4.0, cw - pad * 2.0, 20.0),
        theme.muted,
    );
}

fn focus_role_pill_style(role: FocusRole, hovered: bool, theme: &Theme) -> (ColorF, ColorF, Option<ColorF>) {
    match role {
        FocusRole::Deep => (
            if hovered {
                theme.accent.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
            } else {
                theme.accent_soft
            },
            theme.accent,
            Some(theme.accent.with_alpha(if hovered { 0.85 } else { 0.50 })),
        ),
        FocusRole::Neutral => (
            if hovered {
                theme.hover
            } else {
                theme.surface_subtle
            },
            if hovered { theme.text } else { theme.sub },
            Some(theme.border),
        ),
        FocusRole::Distraction => (
            if hovered {
                theme.danger.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
            } else {
                theme.danger_soft
            },
            theme.danger,
            Some(theme.danger.with_alpha(if hovered { 0.85 } else { 0.55 })),
        ),
    }
}

fn category_rule_ref_count(snapshot: &DashboardSnapshot, cat: &CategoryDef) -> (usize, usize) {
    let rules_cnt = snapshot
        .rules
        .rules
        .iter()
        .filter(|rule| {
            resolve_category(&snapshot.rules, rule.assign_category, rule.category_id.as_deref())
                .id
                .eq_ignore_ascii_case(&cat.id)
        })
        .count();
    let proj_cnt = snapshot
        .rules
        .projects
        .iter()
        .filter(|proj| {
            resolve_category(&snapshot.rules, proj.category, proj.category_id.as_deref())
                .id
                .eq_ignore_ascii_case(&cat.id)
        })
        .count();
    (rules_cnt, proj_cnt)
}

#[allow(clippy::too_many_arguments)]
fn draw_categories_mode_body(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    r: D2D_RECT_F,
    header_h: f32,
    snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let pad = 16.0;

    let mut cur_y = r.top + header_h;
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, cur_y, theme.border);
    cur_y += 1.0;

    let cats: Vec<CategoryDef> = if snapshot.rules.categories.is_empty() {
        default_categories()
    } else {
        snapshot.rules.categories.clone()
    };

    // Collapsible Inline Category Editor Drawer (create custom OR edit any built-in/custom category)
    if ui.cat_editor_open {
        let drawer_h = 114.0;
        let dr = rect_f(r.left + 12.0, cur_y + 7.0, cw - 24.0, drawer_h - 10.0);
        let dr_w = dr.right - dr.left;
        draw_inset_well(rt, dr, 7.0, theme);

        // Left vertical accent rail reflects the live selected color swatch!
        let rail_col = theme.palette_color(&ui.cat_editor_color);
        fill_round_rect(
            rt,
            rect_f(dr.left + 1.0, dr.top + 6.0, 3.0, dr.bottom - dr.top - 12.0),
            1.5,
            rail_col,
        );

        // Row 1: Name Input + 3-way FocusRole segmented switcher
        let r1_y = dr.top + 8.0;
        let n_lbl_w = if is_en { 36.0 } else { 30.0 };
        draw_text(
            rt,
            tr(is_en, "名称", "Name"),
            &fonts.ui_micro,
            rect_f(dr.left + 12.0, r1_y, n_lbl_w, 24.0),
            theme.muted,
        );

        let role_w = if dr_w < 468.0 { 192.0 } else { 210.0 };
        let role_r = rect_f(dr.right - 10.0 - role_w, r1_y, role_w, 24.0);
        let role_idx = match ui.cat_editor_role {
            FocusRole::Deep => 0,
            FocusRole::Neutral => 1,
            FocusRole::Distraction => 2,
        };
        let role_segs = draw_segmented_control(
            rt,
            fonts,
            theme,
            role_r,
            &[
                tr(is_en, "深度专注", "Deep"),
                tr(is_en, "常规活跃", "Neutral"),
                tr(is_en, "分心打断", "Distract"),
            ],
            role_idx,
            ui.mouse_dip,
        );
        if role_segs.len() == 3 {
            hits.push(role_segs[0], HitId::CategoryEditorRole(FocusRole::Deep));
            hits.push(role_segs[1], HitId::CategoryEditorRole(FocusRole::Neutral));
            hits.push(
                role_segs[2],
                HitId::CategoryEditorRole(FocusRole::Distraction),
            );
        }

        let input_x = dr.left + 12.0 + n_lbl_w + 2.0;
        let input_w = (role_r.left - 8.0 - input_x).max(96.0);
        let input_r = rect_f(input_x, r1_y, input_w, 24.0);
        fill_round_rect(rt, input_r, 5.0, theme.surface);
        stroke_round_rect(rt, input_r, 5.0, theme.accent.with_alpha(0.55), 1.0);
        // Reuse shared native Win32 EDIT rect so panel_host overlays seamless IME text entry!
        ui.rule_editor_edit_rect = Some(input_r);

        let name_disp = if ui.rule_editor_pattern.trim().is_empty() {
            tr(
                is_en,
                "输入分类名称，如：学习、论文、摸鱼",
                "Category name, e.g. Study, Paper, Break",
            )
        } else {
            ui.rule_editor_pattern.as_str()
        };
        draw_text(
            rt,
            name_disp,
            &fonts.ui_small,
            rect_f(input_r.left + 8.0, input_r.top, input_w - 14.0, 24.0),
            if ui.rule_editor_pattern.trim().is_empty() {
                theme.muted
            } else {
                theme.text
            },
        );

        // Row 2: 8 Swiss Color Swatches + Live Swatch Label + Edit Mode Tag
        let r2_y = dr.top + 40.0;
        draw_text(
            rt,
            tr(is_en, "色标", "Color"),
            &fonts.ui_micro,
            rect_f(dr.left + 12.0, r2_y, n_lbl_w, 24.0),
            theme.muted,
        );

        let sw_start_x = dr.left + 56.0;
        let sw_step = 26.0;
        let sw_cy = r2_y + 12.0;
        for (i, key) in CATEGORY_COLOR_KEYS.iter().enumerate() {
            let cx = sw_start_x + i as f32 * sw_step;
            let sw_hit = rect_f(cx - 11.0, sw_cy - 11.0, 22.0, 22.0);
            let is_sel = ui.cat_editor_color.eq_ignore_ascii_case(key);
            let is_hov = ui.is_hovered(&sw_hit);
            let col = theme.palette_color(key);
            if is_sel {
                stroke_circle(rt, cx, sw_cy, 10.0, theme.text, 1.6);
                fill_circle(rt, cx, sw_cy, 7.0, col);
            } else {
                if is_hov {
                    stroke_circle(rt, cx, sw_cy, 10.0, theme.sub.with_alpha(0.65), 1.1);
                }
                fill_circle(rt, cx, sw_cy, 7.5, col);
            }
            hits.push(sw_hit, HitId::CategoryEditorColor((*key).to_string()));
        }

        let meta_x = sw_start_x + CATEGORY_COLOR_KEYS.len() as f32 * sw_step + 4.0;
        let mode_tag = if let Some(ref eid) = ui.cat_editor_id {
            let is_builtin = cats
                .iter()
                .find(|c| c.id.eq_ignore_ascii_case(eid))
                .map(|c| c.builtin)
                .unwrap_or(false);
            if is_builtin {
                tr(is_en, "编辑内置", "Edit Built-in")
            } else {
                tr(is_en, "编辑自定义", "Edit Custom")
            }
        } else {
            tr(is_en, "新建自定义", "New Custom")
        };
        let mode_tag_w = if is_en { 78.0 } else { 66.0 };
        let mode_tag_r = rect_f(dr.right - 10.0 - mode_tag_w, r2_y + 3.0, mode_tag_w, 18.0);
        draw_pill_badge(
            rt,
            fonts,
            mode_tag_r,
            mode_tag,
            theme.palette_soft(&ui.cat_editor_color),
            theme.palette_text(&ui.cat_editor_color),
            Some(rail_col.with_alpha(0.45)),
        );
        let lbl_avail = mode_tag_r.left - 8.0 - meta_x;
        if lbl_avail >= 48.0 {
            let sw_lbl = if is_en {
                format!("Hue: {}", palette_label(&ui.cat_editor_color, true))
            } else {
                format!("色系: {}", palette_label(&ui.cat_editor_color, false))
            };
            draw_text(
                rt,
                &sw_lbl,
                &fonts.ui_micro,
                rect_f(meta_x, r2_y, lbl_avail, 24.0),
                theme.sub,
            );
        }

        // Row 3: FocusRole Explanation Micro-Hint + Cancel / Save CTA
        let r3_y = dr.top + 71.0;
        let save_w = if is_en { 92.0 } else { 80.0 };
        let cancel_w = 56.0;
        let save_r = rect_f(dr.right - 10.0 - save_w, r3_y, save_w, 25.0);
        let cancel_r = rect_f(save_r.left - 6.0 - cancel_w, r3_y, cancel_w, 25.0);

        let role_hint = match ui.cat_editor_role {
            FocusRole::Deep => tr(
                is_en,
                "深度专注：计入深度专注时长、占比与连续专注段",
                "Deep Focus: counts toward deep focus hours, share & streaks",
            ),
            FocusRole::Neutral => tr(
                is_en,
                "常规活跃：计入活跃时长，不触发分心打断计数",
                "Neutral: counts toward active time without triggering distraction counts",
            ),
            FocusRole::Distraction => tr(
                is_en,
                "分心打断：计入分心打断统计并标红提示",
                "Distraction: counts as context-switch distraction with coral highlight",
            ),
        };
        draw_text(
            rt,
            role_hint,
            &fonts.ui_micro,
            rect_f(
                dr.left + 12.0,
                r3_y,
                (cancel_r.left - 10.0 - (dr.left + 12.0)).max(80.0),
                24.0,
            ),
            theme.muted,
        );
        draw_secondary_button(
            rt,
            fonts,
            theme,
            cancel_r,
            tr(is_en, "取消", "Cancel"),
            ui.is_hovered(&cancel_r),
        );
        draw_primary_button(
            rt,
            fonts,
            theme,
            save_r,
            tr(is_en, "保存分类", "Save Category"),
            ui.is_hovered(&save_r),
        );
        hits.push(cancel_r, HitId::CategoryEditorCancel);
        hits.push(save_r, HitId::CategoryEditorSave);

        cur_y += drawer_h + 2.0;
        draw_h_divider(rt, r.left + 1.0, r.right - 1.0, cur_y, theme.border);
        cur_y += 1.0;
    } else if !ui.rule_editor_open {
        ui.rule_editor_edit_rect = None;
    }

    // Categories Table Column Layout (responsive 1040 -> 880)
    let table_x = r.left + 12.0;
    let table_w = (cw - 24.0).max(260.0);
    let col_act = 88.0;
    let col_refs = if table_w < 470.0 { 62.0 } else { 82.0 };
    let col_role = if table_w < 470.0 { 82.0 } else { 90.0 };
    let col_name = (table_w - col_role - col_refs - col_act - 8.0).max(140.0);

    let x_name = table_x + 4.0;
    let x_role = x_name + col_name;
    let x_refs = x_role + col_role;
    let x_act = x_refs + col_refs;

    // Table Header Row
    let th_h = 26.0;
    fill_round_rect(
        rt,
        rect_f(r.left + 1.0, cur_y, cw - 2.0, th_h),
        0.0,
        theme.surface_subtle.with_alpha(0.65),
    );
    draw_text(
        rt,
        tr(is_en, "分类名称", "Category"),
        &fonts.ui_micro,
        rect_f(x_name, cur_y, col_name, th_h),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, "专注属性", "Focus Role"),
        &fonts.ui_micro,
        rect_f(x_role, cur_y, col_role, th_h),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, "关联规则", "Rules"),
        &fonts.ui_micro,
        rect_f(x_refs, cur_y, col_refs, th_h),
        theme.muted,
    );
    draw_text(
        rt,
        tr(is_en, "操作", "Action"),
        &fonts.ui_micro_center,
        rect_f(x_act, cur_y, col_act, th_h),
        theme.muted,
    );
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, cur_y + th_h, theme.border);

    let status_h = 28.0;
    let status_y = r.bottom - status_h;
    let raw_top = cur_y + th_h + 2.0;
    let raw_h = (status_y - raw_top - 2.0).max(40.0);

    // Exact integer row fitting so bottom row is NEVER half-sliced above status bar
    let vis_rows = (raw_h / 39.0).floor().max(1.0);
    let row_h = (raw_h / vis_rows).floor().clamp(37.0, 44.0);
    let fitted_h = (vis_rows * row_h).min(raw_h);
    let vp_top = (raw_top + (raw_h - fitted_h) * 0.5).floor();
    let vp = rect_f(r.left + 8.0, vp_top, cw - 16.0, fitted_h);
    let view_h = vp.bottom - vp.top;

    let content_h = cats.len() as f32 * row_h;
    let max_scroll = (content_h - view_h).max(0.0);
    ui.categories_scroll = ui.categories_scroll.clamp(0.0, max_scroll);

    let mouse_in_vp = ui
        .mouse_dip
        .map(|(mx, my)| hit_rect(&vp, mx, my))
        .unwrap_or(false);

    let default_cat_map = builtin_cat_defaults();

    push_clip(rt, vp);
    for (vis_idx, cat) in cats.iter().enumerate() {
        let ry = vp.top + vis_idx as f32 * row_h - ui.categories_scroll;
        if ry + row_h <= vp.top + 0.5 || ry >= vp.bottom - 0.5 {
            continue;
        }
        let rr = rect_f(vp.left, ry, vp.right - vp.left - 8.0, row_h - 1.0);
        let is_editing = ui.cat_editor_open
            && ui
                .cat_editor_id
                .as_deref()
                .is_some_and(|eid| eid.eq_ignore_ascii_case(&cat.id));
        let is_hov = mouse_in_vp && ui.is_hovered(&rr);
        if is_editing {
            fill_round_rect(rt, rr, 5.0, theme.accent_soft);
            fill_round_rect(
                rt,
                rect_f(rr.left + 1.0, rr.top + 6.0, 2.5, rr.bottom - rr.top - 12.0),
                1.25,
                theme.accent,
            );
        } else if is_hov {
            fill_round_rect(rt, rr, 5.0, theme.hover);
        }
        if ry + row_h < vp.bottom - 1.0 {
            draw_h_divider(rt, rr.left + 4.0, rr.right - 4.0, ry + row_h - 1.0, theme.grid);
        }

        let row_visible_for_hit = ry + 4.0 >= vp.top && ry + row_h - 4.0 <= vp.bottom;
        let text_y = ry + (row_h - 22.0) * 0.5;
        let pill_y = ry + (row_h - 21.0) * 0.5;

        // Col 1: 10px Color Dot + Category Name + quiet unboxed `自定义` label on custom categories only
        let dot_col = theme.palette_color(&cat.color_key);
        fill_circle(rt, x_name + 7.0, ry + row_h * 0.5, 5.0, dot_col);

        let tag_reserve = if cat.builtin { 6.0 } else { 46.0 };
        let name_x = x_name + 19.0;
        let name_w = (x_name + col_name - tag_reserve - 4.0 - name_x).max(60.0);
        draw_text(
            rt,
            cat.display_name(is_en),
            &fonts.ui_reg_semi,
            rect_f(name_x, text_y, name_w, 22.0),
            theme.text,
        );
        if !cat.builtin {
            draw_text(
                rt,
                tr(is_en, "自定义", "Custom"),
                &fonts.ui_micro_right,
                rect_f(x_name + col_name - 46.0, text_y, 40.0, 22.0),
                theme.muted,
            );
        }
        if row_visible_for_hit {
            let name_hit = rect_f(x_name, ry + 4.0, col_name - 6.0, row_h - 8.0);
            hits.push(name_hit, HitId::CategoryEditRow(cat.id.clone()));
        }

        // Col 2: Interactive FocusRole Pill (1-click cycle Deep -> Neutral -> Distraction)
        let role_r = rect_f(x_role, pill_y, col_role - 8.0, 21.0);
        let role_hov = mouse_in_vp && ui.is_hovered(&role_r);
        let (rbg, rfg, rbd) = focus_role_pill_style(cat.focus_role, role_hov, theme);
        draw_pill_badge(
            rt,
            fonts,
            role_r,
            if is_en {
                cat.focus_role.short_label(true)
            } else {
                cat.focus_role.label_zh()
            },
            rbg,
            rfg,
            rbd,
        );
        if row_visible_for_hit {
            hits.push(role_r, HitId::CategoryCycleRole(cat.id.clone()));
        }

        // Col 3: Associated Rules & Projects Count
        let (rcnt, pcnt) = category_rule_ref_count(snapshot, cat);
        let refs_txt = if pcnt > 0 && col_refs >= 76.0 {
            if is_en {
                format!("{rcnt}r · {pcnt}p")
            } else {
                format!("{rcnt}条 · {pcnt}项")
            }
        } else if is_en {
            format!("{rcnt} rules")
        } else {
            format!("{rcnt} 条")
        };
        draw_text(
            rt,
            &refs_txt,
            &fonts.mono_small,
            rect_f(x_refs, text_y, col_refs - 6.0, 22.0),
            if rcnt > 0 || pcnt > 0 {
                theme.sub
            } else {
                theme.muted
            },
        );

        // Col 4: Edit + Delete (custom) / Reset (ONLY when built-in category was modified!)
        let btn_w = 40.0;
        let edit_r = rect_f(x_act + 2.0, pill_y, btn_w, 21.0);
        let act2_r = rect_f(edit_r.right + 4.0, pill_y, btn_w, 21.0);
        let edit_hov = mouse_in_vp && ui.is_hovered(&edit_r);
        let act2_hov = mouse_in_vp && ui.is_hovered(&act2_r);

        if edit_hov || is_editing {
            fill_round_rect(
                rt,
                edit_r,
                4.5,
                if is_editing {
                    theme.accent_soft
                } else {
                    theme.surface_subtle
                },
            );
        }
        draw_text(
            rt,
            tr(is_en, "编辑", "Edit"),
            &fonts.ui_micro_center,
            edit_r,
            if is_editing {
                theme.accent
            } else if edit_hov {
                theme.text
            } else {
                theme.sub
            },
        );
        if row_visible_for_hit {
            hits.push(edit_r, HitId::CategoryEditRow(cat.id.clone()));
        }

        let show_act2 = !cat.builtin || is_builtin_category_modified(cat, &default_cat_map);
        if show_act2 {
            if act2_hov {
                fill_round_rect(
                    rt,
                    act2_r,
                    4.5,
                    if cat.builtin {
                        theme.surface_subtle
                    } else {
                        theme.danger_soft
                    },
                );
            }
            let act2_fg: ColorF = if cat.builtin {
                if act2_hov { theme.text } else { theme.muted }
            } else if act2_hov {
                theme.danger
            } else {
                theme.sub
            };
            draw_text(
                rt,
                if cat.builtin {
                    tr(is_en, "还原", "Reset")
                } else {
                    tr(is_en, "删除", "Delete")
                },
                &fonts.ui_micro_center,
                act2_r,
                act2_fg,
            );
            if row_visible_for_hit {
                hits.push(
                    act2_r,
                    if cat.builtin {
                        HitId::CategoryReset(cat.id.clone())
                    } else {
                        HitId::CategoryDelete(cat.id.clone())
                    },
                );
            }
        }
    }
    pop_clip(rt);

    draw_scrollbar(
        rt,
        rect_f(vp.right - 5.0, vp.top, 5.0, view_h),
        content_h,
        view_h,
        ui.categories_scroll,
        theme,
    );

    // Quiet Bottom Status Bar
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, status_y, theme.border);
    let custom_cnt = cats.iter().filter(|c| !c.builtin).count();
    let foot_txt = if custom_cnt > 0 {
        if is_en {
            format!("{} categories · {custom_cnt} custom", cats.len())
        } else {
            format!("{} 个分类 · 自定义 {custom_cnt} 个", cats.len())
        }
    } else if is_en {
        format!("{} categories", cats.len())
    } else {
        format!("{} 个分类", cats.len())
    };
    draw_text(
        rt,
        &foot_txt,
        &fonts.ui_micro,
        rect_f(r.left + pad, status_y + 4.0, cw - pad * 2.0, 20.0),
        theme.muted,
    );
}

/// Modal dialog for creating or editing a project (name, comma-separated aliases, category, sensitive lock).
#[allow(clippy::too_many_arguments)]
pub fn render_project_editor_modal(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    width_dip: f32,
    height_dip: f32,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let scrim = ColorF::rgba(0, 0, 0, if theme.is_dark { 0.52 } else { 0.24 });
    fill_rect(rt, rect_f(0.0, 0.0, width_dip, height_dip), scrim);

    let card_w = (width_dip - 64.0).clamp(396.0, 456.0);
    let card_h = 266.0;
    let cx = ((width_dip - card_w) * 0.5).floor();
    let cy = ((height_dip - card_h) * 0.42).max(40.0).floor();
    let card = rect_f(cx, cy, card_w, card_h);
    ui.proj_editor_card_bounds = Some(card);

    fill_round_rect(
        rt,
        rect_f(cx + 3.0, cy + 8.0, card_w, card_h),
        12.0,
        ColorF::rgba(0, 0, 0, 0.34 * theme.shadow_alpha),
    );
    fill_round_rect(rt, card, 12.0, theme.surface);
    stroke_round_rect(rt, card, 12.0, theme.border, 1.0);

    let pad = 18.0;
    let is_edit = ui.proj_editor_orig_name.is_some();
    draw_text(
        rt,
        if is_edit {
            tr(is_en, "编辑项目", "Edit Project")
        } else {
            tr(is_en, "新建项目", "New Project")
        },
        &fonts.ui_section,
        rect_f(card.left + pad, card.top + 14.0, 160.0, 22.0),
        theme.text,
    );
    let close_r = rect_f(card.right - pad - 24.0, card.top + 13.0, 24.0, 24.0);
    if ui.is_hovered(&close_r) {
        fill_round_rect(rt, close_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        "×",
        &fonts.ui_section,
        rect_f(close_r.left + 6.0, close_r.top + 1.0, 14.0, 20.0),
        theme.sub,
    );
    hits.push(close_r, HitId::ProjectEditorCancel);

    if privacy_mode {
        ui.proj_editor_name_rect = None;
        ui.proj_editor_aliases_rect = None;
        draw_text(
            rt,
            tr(
                is_en,
                "隐私模式下不可创建或编辑项目元数据，请先按 P 关闭脱敏。",
                "Disable Redact Mode (P) before creating or editing project metadata.",
            ),
            &fonts.ui_small_center,
            rect_f(card.left + pad, card.top + 88.0, card_w - pad * 2.0, 48.0),
            theme.amber_text,
        );
        let btn_r = rect_f(card.right - pad - 76.0, card.bottom - 38.0, 76.0, 28.0);
        draw_secondary_button(
            rt,
            fonts,
            theme,
            btn_r,
            tr(is_en, "关闭", "Close"),
            ui.is_hovered(&btn_r),
        );
        hits.push(btn_r, HitId::ProjectEditorCancel);
        return;
    }

    // Row 1: Project Name
    let y1 = card.top + 48.0;
    draw_text(
        rt,
        tr(is_en, "项目名称", "Project Name"),
        &fonts.ui_micro,
        rect_f(card.left + pad, y1, 140.0, 16.0),
        theme.muted,
    );
    let name_box = rect_f(card.left + pad, y1 + 18.0, card_w - pad * 2.0, 30.0);
    draw_inset_well(rt, name_box, 6.0, theme);
    stroke_round_rect(
        rt,
        name_box,
        6.0,
        if ui.proj_editor_focus == 0 {
            theme.accent.with_alpha(0.65)
        } else {
            theme.border
        },
        1.0,
    );
    let name_edit_r = rect_f(name_box.left + 8.0, name_box.top + 4.0, name_box.right - name_box.left - 16.0, 22.0);
    ui.proj_editor_name_rect = Some(name_edit_r);
    if ui.proj_editor_name.trim().is_empty() {
        draw_text(
            rt,
            tr(is_en, "例如：daydial-rs / 毕业论文", "e.g. daydial-rs / Thesis"),
            &fonts.ui_small,
            name_edit_r,
            theme.muted,
        );
    } else {
        draw_text(rt, &ui.proj_editor_name, &fonts.ui_reg, name_edit_r, theme.text);
    }
    hits.push(name_box, HitId::ProjectEditorFocus(0));

    // Row 2: Aliases (comma-separated)
    let y2 = y1 + 56.0;
    draw_text(
        rt,
        tr(
            is_en,
            "归并别名（逗号分隔，自动归入此项目）",
            "Aliases (comma-separated, auto-merged into this project)",
        ),
        &fonts.ui_micro,
        rect_f(card.left + pad, y2, card_w - pad * 2.0, 16.0),
        theme.muted,
    );
    let alias_box = rect_f(card.left + pad, y2 + 18.0, card_w - pad * 2.0, 30.0);
    draw_inset_well(rt, alias_box, 6.0, theme);
    stroke_round_rect(
        rt,
        alias_box,
        6.0,
        if ui.proj_editor_focus == 1 {
            theme.accent.with_alpha(0.65)
        } else {
            theme.border
        },
        1.0,
    );
    let alias_edit_r = rect_f(alias_box.left + 8.0, alias_box.top + 4.0, alias_box.right - alias_box.left - 16.0, 22.0);
    ui.proj_editor_aliases_rect = Some(alias_edit_r);
    if ui.proj_editor_aliases.trim().is_empty() {
        draw_text(
            rt,
            tr(is_en, "可选，例如：daydial, daydial-web", "Optional, e.g. daydial, daydial-web"),
            &fonts.ui_small,
            alias_edit_r,
            theme.muted,
        );
    } else {
        draw_text(rt, &ui.proj_editor_aliases, &fonts.mono_small, alias_edit_r, theme.text);
    }
    hits.push(alias_box, HitId::ProjectEditorFocus(1));

    // Row 3: Category + Sensitive Project Lock
    let y3 = y2 + 60.0;
    let cat_lbl_w = if is_en { 48.0 } else { 32.0 };
    draw_text(
        rt,
        tr(is_en, "分类", "Category"),
        &fonts.ui_micro,
        rect_f(card.left + pad, y3 + 3.0, cat_lbl_w, 20.0),
        theme.muted,
    );
    let cdef = resolve_category(&snapshot.rules, ui.proj_editor_cat, ui.proj_editor_cat_id.as_deref());
    let cat_r = rect_f(card.left + pad + cat_lbl_w + 4.0, y3, 114.0, 24.0);
    draw_pill_badge(
        rt,
        fonts,
        cat_r,
        &format!("{} ▾", cdef.display_name(is_en)),
        theme.palette_soft(&cdef.color_key),
        theme.palette_text(&cdef.color_key),
        Some(theme.palette_color(&cdef.color_key).with_alpha(0.50)),
    );
    hits.push(cat_r, HitId::ProjectEditorCycleCat);

    let sens_sw_r = rect_f(card.right - pad - 36.0, y3 + 3.0, 36.0, 18.0);
    draw_text(
        rt,
        tr(is_en, "敏感项目（导出自动匿名）", "Sensitive (auto-mask exports)"),
        &fonts.ui_micro_right,
        rect_f(cat_r.right + 8.0, y3 + 3.0, (sens_sw_r.left - 8.0 - (cat_r.right + 8.0)).max(80.0), 18.0),
        if ui.proj_editor_sensitive { theme.amber_text } else { theme.sub },
    );
    draw_toggle_switch(rt, sens_sw_r, ui.proj_editor_sensitive, ui.is_hovered(&sens_sw_r), theme);
    hits.push(sens_sw_r, HitId::ProjectEditorToggleSensitive);

    draw_h_divider(rt, card.left + 1.0, card.right - 1.0, card.bottom - 50.0, theme.border);
    let save_w = if is_en { 102.0 } else { 92.0 };
    let save_r = rect_f(card.right - pad - save_w, card.bottom - 38.0, save_w, 28.0);
    let cancel_r = rect_f(save_r.left - 8.0 - 64.0, card.bottom - 38.0, 64.0, 28.0);
    draw_secondary_button(
        rt,
        fonts,
        theme,
        cancel_r,
        tr(is_en, "取消", "Cancel"),
        ui.is_hovered(&cancel_r),
    );
    draw_primary_button(
        rt,
        fonts,
        theme,
        save_r,
        tr(is_en, "保存项目", "Save Project"),
        ui.is_hovered(&save_r),
    );
    hits.push(cancel_r, HitId::ProjectEditorCancel);
    hits.push(save_r, HitId::ProjectEditorSave);
}

/// Modal dialog for dry-run preview & two-step confirmed purge (per-app OR retention window).
#[allow(clippy::too_many_arguments)]
pub fn render_purge_modal(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    width_dip: f32,
    height_dip: f32,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let scrim = ColorF::rgba(0, 0, 0, if theme.is_dark { 0.54 } else { 0.24 });
    fill_rect(rt, rect_f(0.0, 0.0, width_dip, height_dip), scrim);

    let is_retention = ui.purge_retention_days.is_some();
    let card_w = (width_dip - 64.0).clamp(430.0, 500.0);
    let card_h = if is_retention || privacy_mode { 224.0 } else { 360.0 };
    let cx = ((width_dip - card_w) * 0.5).floor();
    let cy = ((height_dip - card_h) * 0.45).max(36.0).floor();
    let card = rect_f(cx, cy, card_w, card_h);
    ui.purge_modal_card_bounds = Some(card);

    fill_round_rect(
        rt,
        rect_f(cx + 3.0, cy + 8.0, card_w, card_h),
        12.0,
        ColorF::rgba(0, 0, 0, 0.34 * theme.shadow_alpha),
    );
    fill_round_rect(rt, card, 12.0, theme.surface);
    stroke_round_rect(rt, card, 12.0, theme.border, 1.0);

    let pad = 18.0;
    let title = if is_retention {
        tr(is_en, "按保留期清理历史数据", "Purge Logs by Retention Window")
    } else {
        tr(is_en, "按应用清理历史数据", "Purge History by App")
    };
    draw_text(rt, title, &fonts.ui_section, rect_f(card.left + pad, card.top + 14.0, 280.0, 22.0), theme.text);
    let close_r = rect_f(card.right - pad - 24.0, card.top + 13.0, 24.0, 24.0);
    if ui.is_hovered(&close_r) {
        fill_round_rect(rt, close_r, 6.0, theme.hover);
    }
    draw_text(rt, "×", &fonts.ui_section, rect_f(close_r.left + 6.0, close_r.top + 1.0, 14.0, 20.0), theme.sub);
    hits.push(close_r, HitId::PurgeClose);
    draw_h_divider(rt, card.left + 1.0, card.right - 1.0, card.top + 44.0, theme.border);

    if privacy_mode {
        draw_text(
            rt,
            tr(
                is_en,
                "隐私模式下已隐藏历史应用与清理入口，请先按 P 关闭脱敏。",
                "Recorded apps & purge tools are hidden while Redact Mode is active (press P).",
            ),
            &fonts.ui_small_center,
            rect_f(card.left + pad, card.top + 78.0, card_w - pad * 2.0, 48.0),
            theme.amber_text,
        );
        let close_btn = rect_f(card.right - pad - 76.0, card.bottom - 38.0, 76.0, 28.0);
        draw_secondary_button(
            rt,
            fonts,
            theme,
            close_btn,
            tr(is_en, "关闭", "Close"),
            ui.is_hovered(&close_btn),
        );
        hits.push(close_btn, HitId::PurgeClose);
        return;
    }

    let mut preview_y = card.top + 56.0;
    if !is_retention {
        draw_text(
            rt,
            tr(
                is_en,
                "选择要彻底清理历史记录的应用（展示近 30 天已记录进程）：",
                "Select an app to permanently remove from local history (last 30 days):",
            ),
            &fonts.ui_micro,
            rect_f(card.left + pad, preview_y, card_w - pad * 2.0, 16.0),
            theme.muted,
        );
        let list_vp = rect_f(card.left + pad, preview_y + 20.0, card_w - pad * 2.0, 134.0);
        draw_inset_well(rt, list_vp, 7.0, theme);
        if ui.recorded_apps.is_empty() {
            draw_text(
                rt,
                tr(is_en, "暂无可清理的已记录应用", "No recorded apps found"),
                &fonts.ui_small_center,
                list_vp,
                theme.muted,
            );
        } else {
            let row_h = 26.0;
            let content_h = ui.recorded_apps.len() as f32 * row_h;
            let view_h = list_vp.bottom - list_vp.top;
            ui.purge_modal_scroll = ui.purge_modal_scroll.clamp(0.0, (content_h - view_h).max(0.0));
            let mouse_in = ui.mouse_dip.map(|(mx, my)| hit_rect(&list_vp, mx, my)).unwrap_or(false);
            push_clip(rt, list_vp);
            for (idx, (exe, disp_name, secs)) in ui.recorded_apps.iter().enumerate() {
                let ry = list_vp.top + idx as f32 * row_h - ui.purge_modal_scroll;
                if ry + row_h < list_vp.top || ry > list_vp.bottom {
                    continue;
                }
                let rr = rect_f(list_vp.left + 4.0, ry + 1.0, list_vp.right - list_vp.left - 14.0, row_h - 2.0);
                let is_sel = ui
                    .purge_selected_app
                    .as_ref()
                    .is_some_and(|(t, _)| t.eq_ignore_ascii_case(exe));
                let is_hov = mouse_in && ui.is_hovered(&rr);
                if is_sel {
                    fill_round_rect(rt, rr, 5.0, theme.danger_soft);
                    stroke_round_rect(rt, rr, 5.0, theme.danger.with_alpha(0.50), 0.8);
                } else if is_hov {
                    fill_round_rect(rt, rr, 5.0, theme.hover);
                }
                let lbl = if disp_name.is_empty() || disp_name.eq_ignore_ascii_case(exe) {
                    exe.clone()
                } else {
                    format!("{disp_name} ({exe})")
                };
                draw_text(
                    rt,
                    &lbl,
                    &fonts.mono_small,
                    rect_f(rr.left + 8.0, rr.top, rr.right - rr.left - 80.0, rr.bottom - rr.top),
                    if is_sel { theme.danger } else { theme.text },
                );
                draw_text(
                    rt,
                    &fmt_duration(*secs),
                    &fonts.mono_small_right,
                    rect_f(rr.right - 72.0, rr.top, 64.0, rr.bottom - rr.top),
                    theme.muted,
                );
                let clamped = D2D_RECT_F {
                    left: rr.left,
                    top: rr.top.max(list_vp.top),
                    right: rr.right,
                    bottom: rr.bottom.min(list_vp.bottom),
                };
                if clamped.bottom > clamped.top + 2.0 {
                    hits.push(clamped, HitId::PurgeSelectApp(idx));
                }
            }
            pop_clip(rt);
            draw_scrollbar(
                rt,
                rect_f(list_vp.right - 5.0, list_vp.top + 2.0, 5.0, view_h - 4.0),
                content_h,
                view_h,
                ui.purge_modal_scroll,
                theme,
            );
        }
        preview_y = list_vp.bottom + 12.0;
    }

    // Impact Preview Box
    let box_r = rect_f(card.left + pad, preview_y, card_w - pad * 2.0, 68.0);
    let can_confirm = ui
        .purge_preview
        .as_ref()
        .is_some_and(|p| p.files > 0 || p.segments > 0);
    fill_round_rect(
        rt,
        box_r,
        7.0,
        if can_confirm { theme.danger_soft } else { theme.surface_subtle },
    );
    stroke_round_rect(
        rt,
        box_r,
        7.0,
        if can_confirm { theme.danger.with_alpha(0.45) } else { theme.border },
        0.9,
    );

    let (line_a, line_b) = if let Some(ref pv) = ui.purge_preview {
        if pv.files == 0 && pv.segments == 0 {
            (
                tr(is_en, "未发现匹配的待清理记录", "No matching records found to purge")
                    .to_string(),
                tr(is_en, "无需执行删除操作", "No files will be modified").to_string(),
            )
        } else if is_retention {
            if is_en {
                (
                    format!(
                        "Will delete {} files ({} segments) older than {} days",
                        pv.files, pv.segments, snapshot.config.collector.retention_days
                    ),
                    format!(
                        "Covers {} total · Irreversible — consider exporting a ZIP backup first",
                        fmt_duration(pv.total_secs)
                    ),
                )
            } else {
                (
                    format!(
                        "将删除超过 {} 天的 {} 个历史文件（{} 条记录）",
                        snapshot.config.collector.retention_days, pv.files, pv.segments
                    ),
                    format!(
                        "涉及累计时长 {} · 此操作不可撤销，建议先执行 ZIP 备份",
                        fmt_duration(pv.total_secs)
                    ),
                )
            }
        } else {
            let app_lbl = ui
                .purge_selected_app
                .as_ref()
                .map(|(exe, disp)| if disp.is_empty() { exe.as_str() } else { disp.as_str() })
                .unwrap_or("");
            if is_en {
                (
                    format!(
                        "Will permanently purge {} segments of '{}' across {} files",
                        pv.segments, app_lbl, pv.files
                    ),
                    format!(
                        "Covers {} total · Irreversible — consider exporting a ZIP backup first",
                        fmt_duration(pv.total_secs)
                    ),
                )
            } else {
                (
                    format!("将从 {} 个文件中永久清除「{}」的 {} 条记录", pv.files, app_lbl, pv.segments),
                    format!(
                        "涉及累计时长 {} · 此操作不可撤销，建议先执行 ZIP 备份",
                        fmt_duration(pv.total_secs)
                    ),
                )
            }
        }
    } else if is_retention {
        if is_en {
            (
                format!(
                    "Scanning logs older than {} days…",
                    snapshot.config.collector.retention_days
                ),
                "You can confirm deletion once the dry-run completes".to_string(),
            )
        } else {
            (
                format!("正在统计超过 {} 天的历史记录…", snapshot.config.collector.retention_days),
                "统计完成后可确认执行清理".to_string(),
            )
        }
    } else {
        (
            tr(
                is_en,
                "请在上方列表点选一个应用查看清理影响范围",
                "Select an app above to preview affected days & segments",
            )
            .to_string(),
            tr(
                is_en,
                "系统会先执行只读预览，确认后再改写本地事件文件",
                "Runs a read-only dry-run first before rewriting local JSONL files",
            )
            .to_string(),
        )
    };
    draw_text(
        rt,
        &line_a,
        &fonts.ui_reg_semi,
        rect_f(box_r.left + 12.0, box_r.top + 12.0, box_r.right - box_r.left - 24.0, 20.0),
        if can_confirm { theme.danger } else { theme.text },
    );
    draw_text(
        rt,
        &line_b,
        &fonts.ui_micro,
        rect_f(box_r.left + 12.0, box_r.top + 36.0, box_r.right - box_r.left - 24.0, 18.0),
        theme.sub,
    );

    draw_h_divider(rt, card.left + 1.0, card.right - 1.0, card.bottom - 50.0, theme.border);
    let confirm_w = if is_en { 124.0 } else { 112.0 };
    let confirm_r = rect_f(card.right - pad - confirm_w, card.bottom - 38.0, confirm_w, 28.0);
    let cancel_r = rect_f(confirm_r.left - 8.0 - 64.0, card.bottom - 38.0, 64.0, 28.0);
    draw_secondary_button(
        rt,
        fonts,
        theme,
        cancel_r,
        tr(is_en, "取消", "Cancel"),
        ui.is_hovered(&cancel_r),
    );
    hits.push(cancel_r, HitId::PurgeClose);

    let confirm_lbl = tr(is_en, "确认永久清理", "Purge Permanently");
    if can_confirm {
        let hov = ui.is_hovered(&confirm_r);
        fill_round_rect(
            rt,
            confirm_r,
            7.0,
            if hov { theme.danger } else { theme.danger.with_alpha(0.88) },
        );
        draw_text(rt, confirm_lbl, &fonts.ui_small_center, confirm_r, ColorF::rgb(255, 255, 255));
        hits.push(confirm_r, HitId::PurgeConfirm);
    } else {
        fill_round_rect(rt, confirm_r, 7.0, theme.surface_subtle);
        stroke_round_rect(rt, confirm_r, 7.0, theme.border, 0.8);
        draw_text(rt, confirm_lbl, &fonts.ui_small_center, confirm_r, theme.muted);
    }
}

fn pick_next_custom_color(snapshot: &DashboardSnapshot) -> String {
    // Prefer fresh accent swatches (emerald / teal / indigo) before cycling built-in hues
    let preferred = [
        "emerald", "teal", "indigo", "amber", "violet", "steel", "coral", "slate",
    ];
    for key in preferred {
        let used = snapshot
            .rules
            .categories
            .iter()
            .any(|c| c.color_key.eq_ignore_ascii_case(key));
        if !used {
            return key.to_string();
        }
    }
    "emerald".to_string()
}

pub fn handle_click(
    hit: &HitId,
    snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
) -> PanelAction {
    handle_click_with_privacy(hit, snapshot, snapshot.config.privacy_mode, ui)
}

pub fn handle_click_with_privacy(
    hit: &HitId,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
) -> PanelAction {
    let is_en = snapshot.config.language.is_en();
    match hit {
        HitId::SetLanguage(mode) => {
            let mut cfg = snapshot.config.clone();
            cfg.language = *mode;
            PanelAction::SaveConfig(cfg)
        }
        HitId::ToggleLanguage => {
            let mut cfg = snapshot.config.clone();
            cfg.language = if cfg.language.is_en() {
                LanguageMode::Zh
            } else {
                LanguageMode::En
            };
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsAdvancedMode(open) => {
            if ui.settings_advanced_open != *open {
                ui.settings_advanced_open = *open;
                ui.close_cat_picker();
                ui.close_inline_editors();
            }
            PanelAction::Redraw
        }
        HitId::ProjectsRightMode(mode) => {
            if ui.projects_right_mode != *mode {
                ui.projects_right_mode = *mode;
                ui.close_cat_picker();
                ui.close_inline_editors();
            }
            PanelAction::Redraw
        }
        HitId::AddProject => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可新建项目，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) before creating a project",
                    )
                    .into(),
                );
            }
            ui.close_cat_picker();
            ui.close_proj_picker();
            ui.close_inline_editors();
            ui.proj_editor_open = true;
            ui.proj_editor_orig_name = None;
            ui.proj_editor_name.clear();
            ui.proj_editor_aliases.clear();
            ui.proj_editor_cat = Category::Engineering;
            ui.proj_editor_cat_id = Some(Category::Engineering.builtin_id().to_string());
            ui.proj_editor_sensitive = false;
            ui.proj_editor_focus = 0;
            PanelAction::Redraw
        }
        HitId::ProjectEdit(idx) => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可编辑项目，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) before editing a project",
                    )
                    .into(),
                );
            }
            let rows = collect_projects_view(snapshot);
            let Some(row) = rows.get(*idx) else {
                return PanelAction::None;
            };
            let mut existing_aliases: Vec<String> = snapshot
                .rules
                .projects
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(&row.name))
                .map(|m| m.aliases.clone())
                .unwrap_or_default();
            for (k, vals) in &snapshot.rules.project_aliases {
                if k.trim().eq_ignore_ascii_case(&row.name) {
                    for v in vals {
                        let vt = v.trim();
                        if !vt.is_empty() && !existing_aliases.iter().any(|x| x.eq_ignore_ascii_case(vt)) {
                            existing_aliases.push(vt.to_string());
                        }
                    }
                }
            }
            let cur_def = resolve_category(&snapshot.rules, row.category, row.category_id.as_deref());
            ui.close_cat_picker();
            ui.close_proj_picker();
            ui.close_inline_editors();
            ui.proj_editor_open = true;
            ui.proj_editor_orig_name = Some(row.name.clone());
            ui.proj_editor_name = row.name.clone();
            ui.proj_editor_aliases = existing_aliases.join(", ");
            ui.proj_editor_cat = Category::from_builtin_id(&cur_def.id).unwrap_or(row.category);
            ui.proj_editor_cat_id = Some(cur_def.id);
            ui.proj_editor_sensitive = row.sensitive;
            ui.proj_editor_focus = 0;
            PanelAction::Redraw
        }
        HitId::ProjectMergeStart(idx) => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可合并项目，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) before merging projects",
                    )
                    .into(),
                );
            }
            let rows = collect_projects_view(snapshot);
            let Some(row) = rows.get(*idx) else {
                return PanelAction::None;
            };
            let anchor = PROJECT_MERGE_RECTS
                .with(|m| m.borrow().get(idx).copied())
                .unwrap_or_else(|| rect_f(320.0, 180.0, 48.0, 18.0));
            ui.close_cat_picker();
            ui.close_inline_editors();
            ui.proj_picker_scroll = 0.0;
            ui.proj_picker_new_text.clear();
            ui.proj_picker = Some(ProjectPickerState {
                target: ProjectPickerTarget::MergeSource(row.name.clone()),
                anchor,
                current_project: String::new(),
            });
            PanelAction::Redraw
        }
        HitId::ProjectEditorFocus(field) => {
            ui.proj_editor_focus = *field;
            PanelAction::Redraw
        }
        HitId::ProjectEditorCycleCat => {
            let cats = if snapshot.rules.categories.is_empty() {
                default_categories()
            } else {
                snapshot.rules.categories.clone()
            };
            if cats.is_empty() {
                ui.proj_editor_cat = ui.proj_editor_cat.next_assignable();
                ui.proj_editor_cat_id = Some(ui.proj_editor_cat.builtin_id().to_string());
            } else {
                let cur_id = ui
                    .proj_editor_cat_id
                    .as_deref()
                    .unwrap_or_else(|| ui.proj_editor_cat.builtin_id());
                let cur_idx = cats.iter().position(|c| c.id.eq_ignore_ascii_case(cur_id)).unwrap_or(0);
                let next = &cats[(cur_idx + 1) % cats.len()];
                ui.proj_editor_cat_id = Some(next.id.clone());
                ui.proj_editor_cat = Category::from_builtin_id(&next.id).unwrap_or(Category::Uncategorized);
            }
            PanelAction::Redraw
        }
        HitId::ProjectEditorToggleSensitive => {
            ui.proj_editor_sensitive = !ui.proj_editor_sensitive;
            PanelAction::Redraw
        }
        HitId::ProjectEditorCancel => {
            ui.close_proj_editor();
            PanelAction::Redraw
        }
        HitId::ProjectEditorSave => {
            if privacy_mode {
                ui.close_proj_editor();
                return PanelAction::Redraw;
            }
            let name = ui.proj_editor_name.trim().to_string();
            if name.is_empty() {
                return PanelAction::ShowToast(
                    tr(is_en, "请输入项目名称", "Please enter a project name").into(),
                );
            }
            let mut aliases: Vec<String> = Vec::new();
            for part in ui.proj_editor_aliases.split([',', '，', ';', '；']) {
                let t = part.trim();
                if !t.is_empty()
                    && !t.eq_ignore_ascii_case(&name)
                    && !aliases.iter().any(|x| x.eq_ignore_ascii_case(t))
                {
                    aliases.push(t.to_string());
                }
            }
            let cdef = resolve_category(&snapshot.rules, ui.proj_editor_cat, ui.proj_editor_cat_id.as_deref());
            let category = Category::from_builtin_id(&cdef.id).unwrap_or(ui.proj_editor_cat);
            let sensitive = ui.proj_editor_sensitive;
            let orig_name = ui.proj_editor_orig_name.clone();
            ui.close_proj_editor();
            PanelAction::UpsertProject {
                orig_name,
                name,
                category,
                category_id: Some(cdef.id),
                sensitive,
                aliases,
            }
        }
        HitId::OpenProjectDossier(project) => {
            ui.close_cat_picker();
            ui.close_proj_picker();
            ui.dossier_open = true;
            ui.dossier_project = project.clone();
            ui.dossier_scroll = 0.0;
            PanelAction::OpenProjectDossier {
                project: project.clone(),
                window_days: ui.dossier_window_days,
            }
        }
        HitId::ProjectCycleCat(idx) => {
            let rows = collect_projects_view(snapshot);
            let Some(row) = rows.get(*idx) else {
                return PanelAction::None;
            };
            let cur_def = resolve_category(
                &snapshot.rules,
                row.category,
                row.category_id.as_deref(),
            );
            let anchor = PROJECT_PILL_RECTS
                .with(|m| m.borrow().get(idx).copied())
                .unwrap_or_else(|| rect_f(280.0, 140.0, 72.0, 20.0));
            ui.close_inline_editors();
            ui.cat_picker = Some(CategoryPickerState {
                target: CategoryPickerTarget::Project(row.name.clone()),
                anchor,
                current_cat_id: cur_def.id,
            });
            PanelAction::Redraw
        }
        HitId::ProjectToggleSensitive(idx) => {
            let rows = collect_projects_view(snapshot);
            let Some(row) = rows.get(*idx) else {
                return PanelAction::None;
            };
            let mut next_rules = snapshot.rules.clone();
            if let Some(meta) = next_rules
                .projects
                .iter_mut()
                .find(|m| m.name.eq_ignore_ascii_case(&row.name))
            {
                meta.sensitive = !meta.sensitive;
            } else {
                next_rules.projects.push(ProjectMeta {
                    name: row.name.clone(),
                    category: row.category,
                    category_id: row.category_id.clone(),
                    sensitive: !row.sensitive,
                    aliases: Vec::new(),
                });
            }
            ui.close_cat_picker();
            ui.close_inline_editors();
            PanelAction::SaveRules(next_rules)
        }
        HitId::ToggleBrowserUia => {
            let mut cfg = snapshot.config.clone();
            cfg.collector.enable_browser_uia = !cfg.collector.enable_browser_uia;
            PanelAction::SaveConfig(cfg)
        }
        HitId::ToggleMediaAfkGuard => {
            let mut cfg = snapshot.config.clone();
            cfg.collector.media_afk_guard = !cfg.collector.media_afk_guard;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SetAfkTimeout(secs) => {
            let mut cfg = snapshot.config.clone();
            cfg.collector.idle_timeout_secs = *secs;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsDeepGoal(secs) => {
            let mut cfg = snapshot.config.clone();
            cfg.collector.daily_deep_goal_secs = (*secs).max(600);
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsDeepMinSecs(secs) => {
            let mut cfg = snapshot.config.clone();
            cfg.collector.deep_focus_min_secs = (*secs).clamp(300, 7200);
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsDeepGraceSecs(secs) => {
            let mut cfg = snapshot.config.clone();
            cfg.collector.deep_focus_grace_secs = (*secs).clamp(15, 1800);
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsToggleRecordTitles => {
            let mut cfg = snapshot.config.clone();
            cfg.collector.record_window_titles = !cfg.collector.record_window_titles;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsCardMode(mode) => {
            ui.settings_card_mode = *mode;
            PanelAction::Redraw
        }
        HitId::SettingsToggleCapsuleVisible => {
            let mut cfg = snapshot.config.clone();
            cfg.capsule.visible = !cfg.capsule.visible;
            if cfg.capsule.visible {
                cfg.capsule.tray_hover_mode = false;
            }
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsCapsuleDisplayMode(mode) => {
            let mut cfg = snapshot.config.clone();
            cfg.capsule.display_mode = *mode;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsDistractionNudge(mins) => {
            let mut cfg = snapshot.config.clone();
            cfg.capsule.auto_surface_distraction_mins = *mins;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsStretchNudge(mins) => {
            let mut cfg = snapshot.config.clone();
            cfg.capsule.auto_surface_stretch_mins = *mins;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsToggleTempSurface => {
            let mut cfg = snapshot.config.clone();
            cfg.capsule.auto_surface_temp_states = !cfg.capsule.auto_surface_temp_states;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsToggleAutostart => PanelAction::SetAutostart(!snapshot.config.autostart),
        HitId::SettingsRetentionDays(days) => {
            let mut cfg = snapshot.config.clone();
            cfg.collector.retention_days = *days;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsToggleHotkeys => {
            let mut cfg = snapshot.config.clone();
            cfg.hotkeys.enabled = !cfg.hotkeys.enabled;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsCycleHotkeyPrivacy => {
            const PRESETS: [&str; 3] = ["Ctrl+Alt+P", "Ctrl+Shift+P", "Alt+Shift+P"];
            let mut cfg = snapshot.config.clone();
            let cur = cfg.hotkeys.toggle_privacy.trim();
            let idx = PRESETS.iter().position(|p| p.eq_ignore_ascii_case(cur)).unwrap_or(0);
            let next = PRESETS[(idx + 1) % PRESETS.len()];
            if crate::platform::parse_hotkey_spec(next).is_some() {
                cfg.hotkeys.toggle_privacy = next.to_string();
            }
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsCycleHotkeyFocus => {
            const PRESETS: [&str; 3] = ["Ctrl+Alt+F", "Ctrl+Shift+F", "Alt+Shift+F"];
            let mut cfg = snapshot.config.clone();
            let cur = cfg.hotkeys.quick_focus.trim();
            let idx = PRESETS.iter().position(|p| p.eq_ignore_ascii_case(cur)).unwrap_or(0);
            let next = PRESETS[(idx + 1) % PRESETS.len()];
            if crate::platform::parse_hotkey_spec(next).is_some() {
                cfg.hotkeys.quick_focus = next.to_string();
            }
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsHotkeyFocusMins(mins) => {
            let mut cfg = snapshot.config.clone();
            cfg.hotkeys.quick_focus_mins = (*mins).clamp(1, 180);
            PanelAction::SaveConfig(cfg)
        }
        HitId::OpenRetentionPurgePreview => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可执行历史数据清理，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) before purging historical logs",
                    )
                    .into(),
                );
            }
            let days = snapshot.config.collector.retention_days;
            if days == 0 {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "请先选择 90 / 180 / 365 天保留期",
                        "Select a 90d / 180d / 365d retention window first",
                    )
                    .into(),
                );
            }
            ui.close_cat_picker();
            ui.close_proj_picker();
            ui.purge_modal_open = true;
            ui.purge_retention_days = Some(days);
            ui.purge_selected_app = None;
            ui.purge_preview = None;
            ui.purge_confirmed_step = false;
            PanelAction::PreviewPurgeRetention(days)
        }
        HitId::OpenAppPurgeModal => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可查看或清理历史应用数据，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) before viewing or purging app history",
                    )
                    .into(),
                );
            }
            ui.close_cat_picker();
            ui.close_proj_picker();
            ui.purge_modal_open = true;
            ui.purge_retention_days = None;
            ui.purge_selected_app = None;
            ui.purge_preview = None;
            ui.purge_modal_scroll = 0.0;
            ui.purge_confirmed_step = false;
            PanelAction::Redraw
        }
        HitId::PurgeSelectApp(idx) => {
            if let Some((exe, disp, _)) = ui.recorded_apps.get(*idx).cloned() {
                ui.purge_selected_app = Some((exe.clone(), disp));
                ui.purge_preview = None;
                ui.purge_confirmed_step = false;
                return PanelAction::PreviewPurgeApp(exe);
            }
            PanelAction::None
        }
        HitId::PurgeConfirm => {
            if privacy_mode {
                ui.close_purge_modal();
                return PanelAction::Redraw;
            }
            let ret_days = ui.purge_retention_days;
            let app = ui.purge_selected_app.clone().map(|(exe, _)| exe);
            ui.close_purge_modal();
            if let Some(days) = ret_days {
                if days > 0 {
                    return PanelAction::ConfirmPurgeRetention(days);
                }
                PanelAction::Redraw
            } else if let Some(exe) = app {
                PanelAction::ConfirmPurgeApp(exe)
            } else {
                PanelAction::Redraw
            }
        }
        HitId::PurgeClose => {
            ui.close_purge_modal();
            PanelAction::Redraw
        }
        HitId::BackupLocalData => PanelAction::BackupLocalData,
        HitId::FocusTimerCmd(cmd) => PanelAction::FocusTimerCmd(*cmd),
        HitId::SettingsNextIgnored(offset) => {
            ui.ignored_offset = *offset;
            PanelAction::Redraw
        }
        HitId::SettingsRemoveIgnoredApp(exe) => {
            let mut next_rules = snapshot.rules.clone();
            if remove_ignored_app(&mut next_rules, exe) {
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::OpenDataDir => PanelAction::OpenDataDir,
        HitId::OpenGithubRepo => PanelAction::OpenGithubRepo,
        HitId::OpenGithubIssues => PanelAction::OpenGithubIssues,
        HitId::RuleFilterCat(cat) => {
            ui.rule_cat_filter = *cat;
            ui.rule_cat_id_filter = cat.map(|c| c.builtin_id().to_string());
            ui.rule_distraction_only = false;
            ui.rules_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::RuleFilterCatId(cat_id) => {
            ui.rule_cat_id_filter = cat_id.clone();
            ui.rule_cat_filter = cat_id.as_deref().and_then(Category::from_builtin_id);
            ui.rule_distraction_only = false;
            ui.rules_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::RuleFilterDistraction => {
            ui.rule_distraction_only = !ui.rule_distraction_only;
            if ui.rule_distraction_only {
                ui.rule_cat_filter = None;
                ui.rule_cat_id_filter = None;
            }
            ui.rules_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::ToggleRuleEditor => {
            let next = !ui.rule_editor_open;
            ui.close_cat_picker();
            ui.cat_editor_open = false;
            ui.cat_editor_id = None;
            ui.rule_editor_edit_id = None;
            ui.rule_editor_open = next;
            if next {
                if ui.rule_editor_cat_id.is_none() {
                    ui.rule_editor_cat_id = Some(ui.rule_editor_cat.builtin_id().to_string());
                }
            } else {
                ui.rule_editor_edit_rect = None;
            }
            PanelAction::Redraw
        }
        HitId::Custom(HIT_RULE_ROW_EDIT, orig_idx) => {
            if let Some(rule) = snapshot.rules.rules.get(*orig_idx) {
                if privacy_mode && !rule.builtin {
                    return PanelAction::ShowToast(
                        tr(
                            is_en,
                            "隐私模式下不可编辑自定义规则，请先按 P 关闭脱敏",
                            "Disable Redact Mode (P) before editing custom rules",
                        )
                        .into(),
                    );
                }
                ui.close_cat_picker();
                ui.cat_editor_open = false;
                ui.cat_editor_id = None;
                ui.projects_right_mode = ProjectsRightMode::Rules;
                ui.rule_editor_open = true;
                ui.rule_editor_edit_id = Some(rule.id.clone());
                ui.rule_editor_pattern = rule_raw_pattern(rule);
                let rdef = resolve_category(
                    &snapshot.rules,
                    rule.assign_category,
                    rule.category_id.as_deref(),
                );
                ui.rule_editor_cat =
                    Category::from_builtin_id(&rdef.id).unwrap_or(rule.assign_category);
                ui.rule_editor_cat_id = Some(rdef.id);
                ui.rule_editor_distraction = rule_effective_distraction(&snapshot.rules, rule);
                ui.rule_editor_project = rule.assign_project.clone().unwrap_or_default();
                return PanelAction::Redraw;
            }
            PanelAction::None
        }
        HitId::RuleEditorCycleCat => {
            let cats = if snapshot.rules.categories.is_empty() {
                default_categories()
            } else {
                snapshot.rules.categories.clone()
            };
            if cats.is_empty() {
                ui.rule_editor_cat = ui.rule_editor_cat.next_assignable();
                ui.rule_editor_cat_id = Some(ui.rule_editor_cat.builtin_id().to_string());
            } else {
                let cur_id = ui
                    .rule_editor_cat_id
                    .as_deref()
                    .unwrap_or_else(|| ui.rule_editor_cat.builtin_id());
                let cur_idx = cats
                    .iter()
                    .position(|c| c.id.eq_ignore_ascii_case(cur_id))
                    .unwrap_or(0);
                let next = &cats[(cur_idx + 1) % cats.len()];
                ui.rule_editor_cat_id = Some(next.id.clone());
                ui.rule_editor_cat =
                    Category::from_builtin_id(&next.id).unwrap_or(Category::Uncategorized);
                ui.rule_editor_distraction = next.focus_role == FocusRole::Distraction;
            }
            PanelAction::Redraw
        }
        HitId::RuleEditorCycleProject => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可关联项目，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) before linking a project",
                    )
                    .into(),
                );
            }
            let anchor = RULE_PROJ_ANCHOR
                .with(|a| *a.borrow())
                .unwrap_or_else(|| rect_f(520.0, 220.0, 120.0, 24.0));
            ui.close_cat_picker();
            ui.proj_picker_scroll = 0.0;
            ui.proj_picker_new_text.clear();
            ui.proj_picker = Some(ProjectPickerState {
                target: ProjectPickerTarget::RuleEditor,
                anchor,
                current_project: ui.rule_editor_project.clone(),
            });
            PanelAction::Redraw
        }
        HitId::RuleEditorToggleDistraction => {
            ui.rule_editor_distraction = !ui.rule_editor_distraction;
            PanelAction::Redraw
        }
        HitId::RuleEditorCancel => {
            ui.rule_editor_open = false;
            ui.rule_editor_edit_id = None;
            ui.rule_editor_cat_id = None;
            ui.rule_editor_edit_rect = None;
            ui.close_proj_picker();
            PanelAction::Redraw
        }
        HitId::RuleEditorSave => {
            let pat = ui.rule_editor_pattern.trim().to_string();
            if pat.is_empty() {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "请输入匹配条件（进程名 / 域名 / 关键词）",
                        "Enter a match pattern (App.exe / domain.com / keyword)",
                    )
                    .into(),
                );
            }
            let parsed = match parse_rule_editor_input(&pat, is_en) {
                Ok(p) => p,
                Err(msg) => return PanelAction::ShowToast(msg),
            };
            // Preserve the edited rule's ID, builtin flag, and priority in place (including built-in
            // rules!) so editing a built-in rule modifies it in place and exposes its "还原" action
            // instead of spawning a duplicate `user-*` rule.
            let existing_rule = ui
                .rule_editor_edit_id
                .as_deref()
                .and_then(|eid| snapshot.rules.rules.iter().find(|r| r.id == eid));
            let (id, builtin, priority) = match existing_rule {
                Some(orig) => (orig.id.clone(), orig.builtin, orig.priority),
                None => (build_user_rule_id(&pat), false, 1000),
            };
            let edef = resolve_category(
                &snapshot.rules,
                ui.rule_editor_cat,
                ui.rule_editor_cat_id.as_deref(),
            );
            let assign_cat = Category::from_builtin_id(&edef.id).unwrap_or(ui.rule_editor_cat);
            let new_rule = MatchRule {
                id: id.clone(),
                priority,
                enabled: true,
                builtin,
                match_app: parsed.match_app,
                match_domain: parsed.match_domain,
                match_title_contains: parsed.match_title_contains,
                exclude_app: parsed.exclude_app,
                exclude_domain: parsed.exclude_domain,
                exclude_title_contains: parsed.exclude_title_contains,
                assign_category: assign_cat,
                category_id: Some(edef.id),
                assign_project: if ui.rule_editor_project.trim().is_empty() {
                    None
                } else {
                    Some(ui.rule_editor_project.trim().to_string())
                },
                mark_distraction: Some(ui.rule_editor_distraction),
            };
            let mut next_rules = snapshot.rules.clone();
            ensure_builtin_categories(&mut next_rules);
            if let Some(slot) = next_rules.rules.iter_mut().find(|r| r.id == id) {
                *slot = new_rule;
            } else {
                next_rules.rules.push(new_rule);
            }
            ui.rule_editor_pattern.clear();
            ui.rule_editor_project.clear();
            ui.rule_editor_edit_id = None;
            ui.rule_editor_cat_id = None;
            ui.rule_editor_open = false;
            ui.rule_editor_edit_rect = None;
            ui.close_proj_picker();
            PanelAction::SaveRules(next_rules)
        }
        HitId::RuleCycleCat(orig_idx) => {
            let Some(rule) = snapshot.rules.rules.get(*orig_idx) else {
                return PanelAction::None;
            };
            let cur_def = resolve_category(
                &snapshot.rules,
                rule.assign_category,
                rule.category_id.as_deref(),
            );
            let anchor = RULE_PILL_RECTS
                .with(|m| m.borrow().get(orig_idx).copied())
                .unwrap_or_else(|| rect_f(680.0, 200.0, 96.0, 21.0));
            ui.close_inline_editors();
            ui.cat_picker = Some(CategoryPickerState {
                target: CategoryPickerTarget::Rule(rule.id.clone()),
                anchor,
                current_cat_id: cur_def.id,
            });
            PanelAction::Redraw
        }
        HitId::RuleToggleDistraction(orig_idx) => {
            let mut next_rules = snapshot.rules.clone();
            if let Some(r) = next_rules.rules.get_mut(*orig_idx) {
                r.enabled = true;
                let cur = rule_effective_distraction(&snapshot.rules, r);
                r.mark_distraction = Some(!cur);
                ui.close_cat_picker();
                ui.close_inline_editors();
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::RuleDeleteOrReset(orig_idx) => {
            let mut next_rules = snapshot.rules.clone();
            if let Some(r) = next_rules.rules.get(*orig_idx).cloned() {
                if !r.builtin {
                    next_rules.rules.remove(*orig_idx);
                    return PanelAction::SaveRules(next_rules);
                } else if let Some(orig) = default_builtin_rules().into_iter().find(|d| d.id == r.id)
                {
                    next_rules.rules[*orig_idx] = orig;
                    return PanelAction::SaveRules(next_rules);
                }
            }
            PanelAction::None
        }
        HitId::CategoryAddNew => {
            if ui.cat_editor_open && ui.cat_editor_id.is_none() {
                ui.cat_editor_open = false;
                ui.rule_editor_pattern.clear();
                ui.rule_editor_edit_rect = None;
            } else {
                ui.close_cat_picker();
                ui.rule_editor_open = false;
                ui.rule_editor_cat_id = None;
                ui.projects_right_mode = ProjectsRightMode::Categories;
                ui.cat_editor_open = true;
                ui.cat_editor_id = None;
                ui.rule_editor_pattern.clear();
                ui.cat_editor_color = pick_next_custom_color(snapshot);
                ui.cat_editor_role = FocusRole::Deep;
            }
            PanelAction::Redraw
        }
        HitId::CategoryEditRow(cat_id) => {
            let cats = if snapshot.rules.categories.is_empty() {
                default_categories()
            } else {
                snapshot.rules.categories.clone()
            };
            if let Some(cat) = cats.into_iter().find(|c| c.id.eq_ignore_ascii_case(cat_id)) {
                ui.close_cat_picker();
                ui.rule_editor_open = false;
                ui.rule_editor_cat_id = None;
                ui.projects_right_mode = ProjectsRightMode::Categories;
                ui.cat_editor_open = true;
                ui.cat_editor_id = Some(cat.id);
                ui.rule_editor_pattern = cat.name;
                ui.cat_editor_color = cat.color_key;
                ui.cat_editor_role = cat.focus_role;
                return PanelAction::Redraw;
            }
            PanelAction::None
        }
        HitId::CategoryEditorColor(color_key) => {
            ui.cat_editor_color = color_key.clone();
            PanelAction::Redraw
        }
        HitId::CategoryEditorRole(role) => {
            ui.cat_editor_role = *role;
            PanelAction::Redraw
        }
        HitId::CategoryEditorCancel => {
            ui.cat_editor_open = false;
            ui.cat_editor_id = None;
            ui.rule_editor_pattern.clear();
            ui.rule_editor_edit_rect = None;
            PanelAction::Redraw
        }
        HitId::CategoryEditorSave => {
            let name = ui.rule_editor_pattern.trim().to_string();
            if name.is_empty() {
                return PanelAction::ShowToast(
                    tr(is_en, "请输入分类名称", "Please enter a category name").into(),
                );
            }
            let mut next_rules = snapshot.rules.clone();
            ensure_builtin_categories(&mut next_rules);
            if let Some(edit_id) = ui.cat_editor_id.clone() {
                update_category(
                    &mut next_rules,
                    &edit_id,
                    &name,
                    &ui.cat_editor_color,
                    ui.cat_editor_role,
                );
            } else {
                create_custom_category(
                    &mut next_rules,
                    &name,
                    &ui.cat_editor_color,
                    ui.cat_editor_role,
                );
            }
            ui.cat_editor_open = false;
            ui.cat_editor_id = None;
            ui.rule_editor_pattern.clear();
            ui.rule_editor_edit_rect = None;
            PanelAction::SaveRules(next_rules)
        }
        HitId::CategoryCycleRole(cat_id) => {
            let mut next_rules = snapshot.rules.clone();
            ensure_builtin_categories(&mut next_rules);
            let existing = next_rules
                .categories
                .iter()
                .find(|c| c.id.eq_ignore_ascii_case(cat_id))
                .cloned();
            if let Some(cat) = existing {
                let next_role = cat.focus_role.next();
                update_category(
                    &mut next_rules,
                    &cat.id,
                    &cat.name,
                    &cat.color_key,
                    next_role,
                );
                if ui
                    .cat_editor_id
                    .as_deref()
                    .is_some_and(|eid| eid.eq_ignore_ascii_case(&cat.id))
                {
                    ui.cat_editor_role = next_role;
                }
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::CategoryDelete(cat_id) => {
            let mut next_rules = snapshot.rules.clone();
            ensure_builtin_categories(&mut next_rules);
            if delete_custom_category(&mut next_rules, cat_id) {
                if ui
                    .cat_editor_id
                    .as_deref()
                    .is_some_and(|eid| eid.eq_ignore_ascii_case(cat_id))
                {
                    ui.cat_editor_open = false;
                    ui.cat_editor_id = None;
                    ui.rule_editor_pattern.clear();
                    ui.rule_editor_edit_rect = None;
                }
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::CategoryReset(cat_id) => {
            let mut next_rules = snapshot.rules.clone();
            ensure_builtin_categories(&mut next_rules);
            if reset_builtin_category(&mut next_rules, cat_id) {
                if ui
                    .cat_editor_id
                    .as_deref()
                    .is_some_and(|eid| eid.eq_ignore_ascii_case(cat_id))
                {
                    ui.cat_editor_open = false;
                    ui.cat_editor_id = None;
                    ui.rule_editor_pattern.clear();
                    ui.rule_editor_edit_rect = None;
                }
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        _ => PanelAction::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daydial_core::demo::{build_demo_snapshot, default_demo_date};
    use daydial_core::model::{ActivitySegment, LiveState, SegmentState, ThemeMode};

    #[test]
    fn uia_status_caption_covers_off_waiting_live_and_privacy_redaction() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        snap.is_demo = false;
        snap.day.timeline.clear();
        snap.live = None;

        // 1. OFF by default
        snap.config.collector.enable_browser_uia = false;
        let mut r_off = Redactor::new(false, snap.config.language);
        let (cap_off, verified_off) = uia_status_caption(&snap, false, &mut r_off);
        assert!(!verified_off);
        assert!(cap_off.contains("仅提取主机名"));

        // 2. ON, waiting for first browser dwell
        snap.config.collector.enable_browser_uia = true;
        let mut r_wait = Redactor::new(false, snap.config.language);
        let (cap_wait, verified_wait) = uia_status_caption(&snap, false, &mut r_wait);
        assert!(!verified_wait);
        assert!(cap_wait.contains("切回浏览器停留"));

        // 3. ON, live DomainSource::Uia detected (visible when P OFF, redacted when P ON)
        snap.live = Some(LiveState {
            current_segment: Some(ActivitySegment {
                v: 1,
                s: 100,
                e: 130,
                app: "chrome.exe".into(),
                name: "Chrome".into(),
                title: "Rust Programming Language".into(),
                proj: None,
                dom: Some("rust-lang.org".into()),
                src: Some(DomainSource::Uia),
                cat: Some(Category::ResearchWeb),
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            }),
            ..LiveState::default()
        });
        let mut r_live = Redactor::new(false, snap.config.language);
        let (cap_live, verified_live) = uia_status_caption(&snap, false, &mut r_live);
        assert!(verified_live);
        assert!(cap_live.contains("rust-lang.org"));
        assert!(cap_live.contains("仅主机名"));

        let mut r_priv = Redactor::new(true, snap.config.language);
        let (cap_priv, verified_priv) = uia_status_caption(&snap, true, &mut r_priv);
        assert!(verified_priv);
        assert!(!cap_priv.contains("rust-lang.org"), "UIA domain leaked under Privacy Mode");
        assert!(cap_priv.contains("site-01"));
    }

    #[test]
    fn project_and_rule_category_clicks_open_picker_and_clear_stale_editor_state() {
        let snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let mut ui = PanelUiState::default();
        ui.rule_editor_open = true;

        // Clicking a project category pill opens the unified Floating Category Picker & clears editor
        let act = handle_click(&HitId::ProjectCycleCat(0), &snap, &mut ui);
        assert_eq!(act, PanelAction::Redraw);
        assert!(!ui.rule_editor_open);
        let first_name = collect_projects_view(&snap)[0].name.clone();
        match ui.cat_picker.as_ref() {
            Some(picker) => {
                assert_eq!(picker.target, CategoryPickerTarget::Project(first_name));
                assert!(!picker.current_cat_id.is_empty());
            }
            None => panic!("expected cat_picker to open on ProjectCycleCat"),
        }

        // Clicking a rule row opens drawer with domain prioritized over browser exe & closes picker
        let github_rule_idx = snap
            .rules
            .rules
            .iter()
            .position(|r| r.id == "user-demo-daydial-github")
            .expect("demo github rule");
        let open_act = handle_click(&HitId::Custom(HIT_RULE_ROW_EDIT, github_rule_idx), &snap, &mut ui);
        assert_eq!(open_act, PanelAction::Redraw);
        assert!(ui.rule_editor_open);
        assert!(ui.cat_picker.is_none());
        assert_eq!(ui.rule_editor_pattern, "github.com");
        assert!(ui.rule_editor_cat_id.is_some());

        // Clicking RuleCycleCat opens the Floating Category Picker & clears stale editor state
        let cycle_act = handle_click(&HitId::RuleCycleCat(github_rule_idx), &snap, &mut ui);
        assert_eq!(cycle_act, PanelAction::Redraw);
        assert!(!ui.rule_editor_open);
        match ui.cat_picker.as_ref() {
            Some(picker) => {
                assert_eq!(
                    picker.target,
                    CategoryPickerTarget::Rule("user-demo-daydial-github".to_string())
                );
            }
            None => panic!("expected cat_picker to open on RuleCycleCat"),
        }
    }

    #[test]
    fn category_manager_crud_lifecycle_and_rule_editor_custom_cycle() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let mut ui = PanelUiState::default();

        // 1. Switch to Categories mode & open inline Category Editor
        assert_eq!(
            handle_click(&HitId::ProjectsRightMode(ProjectsRightMode::Categories), &snap, &mut ui),
            PanelAction::Redraw
        );
        assert_eq!(ui.projects_right_mode, ProjectsRightMode::Categories);
        assert_eq!(handle_click(&HitId::CategoryAddNew, &snap, &mut ui), PanelAction::Redraw);
        assert!(ui.cat_editor_open);
        assert!(ui.cat_editor_id.is_none());

        // 2. Create a custom category ("学习", emerald, Deep)
        ui.rule_editor_pattern = "学习".into();
        handle_click(&HitId::CategoryEditorColor("emerald".into()), &snap, &mut ui);
        handle_click(&HitId::CategoryEditorRole(FocusRole::Deep), &snap, &mut ui);
        let custom_id = match handle_click(&HitId::CategoryEditorSave, &snap, &mut ui) {
            PanelAction::SaveRules(rules) => {
                let created = rules
                    .categories
                    .iter()
                    .find(|c| c.name == "学习")
                    .expect("custom category saved");
                assert_eq!(created.color_key, "emerald");
                assert_eq!(created.focus_role, FocusRole::Deep);
                assert!(!created.builtin);
                let id = created.id.clone();
                snap.rules = rules;
                id
            }
            other => panic!("expected SaveRules on CategoryEditorSave, got {other:?}"),
        };
        assert!(!ui.cat_editor_open);

        // 3. Cycle FocusRole on custom category (Deep -> Neutral)
        match handle_click(&HitId::CategoryCycleRole(custom_id.clone()), &snap, &mut ui) {
            PanelAction::SaveRules(rules) => {
                let updated = rules
                    .categories
                    .iter()
                    .find(|c| c.id == custom_id)
                    .expect("custom category present");
                assert_eq!(updated.focus_role, FocusRole::Neutral);
                snap.rules = rules;
            }
            other => panic!("expected SaveRules on CategoryCycleRole, got {other:?}"),
        }

        // 4. Edit built-in category ("research_web") & then reset it back to factory defaults
        assert_eq!(
            handle_click(&HitId::CategoryEditRow("research_web".into()), &snap, &mut ui),
            PanelAction::Redraw
        );
        assert!(ui.cat_editor_open);
        assert_eq!(ui.cat_editor_id.as_deref(), Some("research_web"));
        ui.rule_editor_pattern = "文献调研".into();
        handle_click(&HitId::CategoryEditorColor("indigo".into()), &snap, &mut ui);
        match handle_click(&HitId::CategoryEditorSave, &snap, &mut ui) {
            PanelAction::SaveRules(rules) => {
                let edited = rules
                    .categories
                    .iter()
                    .find(|c| c.id == "research_web")
                    .expect("builtin category present");
                assert_eq!(edited.name, "文献调研");
                assert_eq!(edited.color_key, "indigo");
                snap.rules = rules;
            }
            other => panic!("expected SaveRules on builtin edit, got {other:?}"),
        }
        match handle_click(&HitId::CategoryReset("research_web".into()), &snap, &mut ui) {
            PanelAction::SaveRules(rules) => {
                let reset = rules
                    .categories
                    .iter()
                    .find(|c| c.id == "research_web")
                    .expect("builtin category present");
                assert_eq!(reset.name, "调研与浏览");
                assert_eq!(reset.color_key, "violet");
                snap.rules = rules;
            }
            other => panic!("expected SaveRules on CategoryReset, got {other:?}"),
        }

        // 5. Rule Editor cycles through custom categories cleanly
        ui.rule_editor_open = true;
        ui.rule_editor_cat_id = Some("engineering".into());
        let mut saw_custom = false;
        for _ in 0..snap.rules.categories.len() + 2 {
            handle_click(&HitId::RuleEditorCycleCat, &snap, &mut ui);
            if ui.rule_editor_cat_id.as_deref() == Some(custom_id.as_str()) {
                saw_custom = true;
                break;
            }
        }
        assert!(saw_custom, "RuleEditorCycleCat should reach custom category");

        // 6. Delete custom category
        match handle_click(&HitId::CategoryDelete(custom_id.clone()), &snap, &mut ui) {
            PanelAction::SaveRules(rules) => {
                assert!(
                    !rules.categories.iter().any(|c| c.id == custom_id),
                    "deleted custom category must be removed"
                );
            }
            other => panic!("expected SaveRules on CategoryDelete, got {other:?}"),
        }
    }

    #[test]
    fn categories_manager_and_drawer_render_cleanly_light_dark_and_880() {
        let factories = crate::d2d::D2DFactories::new().expect("d2d init");
        let fonts = crate::d2d::Fonts::new(&factories).expect("fonts init");
        let mut snap_light = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let study = create_custom_category(&mut snap_light.rules, "学习与阅读", "emerald", FocusRole::Deep);
        let _break_cat =
            create_custom_category(&mut snap_light.rules, "摸鱼刷视频", "coral", FocusRole::Distraction);
        if let Some(r) = snap_light.rules.rules.first_mut() {
            r.category_id = Some(study.id.clone());
        }
        let mut snap_dark = snap_light.clone();
        snap_dark.config.theme = ThemeMode::Obsidian;

        let save_shot = |view: &mut crate::panel::PanelView,
                         snap: &DashboardSnapshot,
                         w: f32,
                         h: f32,
                         dpi: f32,
                         file: &str| {
            let scale = dpi / 96.0;
            let (out_path, keep) = match std::env::var("DAYDIAL_AUDIT_DIR") {
                Ok(dir) if !dir.trim().is_empty() => (std::path::PathBuf::from(dir).join(file), true),
                _ => (
                    std::env::temp_dir().join(format!("daydial_cat_{}_{file}", std::process::id())),
                    false,
                ),
            };
            crate::d2d::render_offscreen_png(
                &factories,
                (w * scale).round() as u32,
                (h * scale).round() as u32,
                dpi,
                &out_path,
                |rt| {
                    view.render_to_target(&factories, rt, &fonts, w, h, snap);
                },
            )
            .expect("render category manager shot");
            let bytes = std::fs::read(&out_path).expect("read png");
            assert!(bytes.len() > 2048);
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            if !keep {
                let _ = std::fs::remove_file(&out_path);
            }
        };

        // Light 1040x680: Categories mode with inline create drawer open
        let mut v_light = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Paper,
            false,
        );
        v_light.ui.projects_right_mode = ProjectsRightMode::Categories;
        v_light.ui.cat_editor_open = true;
        v_light.ui.rule_editor_pattern = "论文与复习".into();
        v_light.ui.cat_editor_color = "teal".into();
        v_light.ui.cat_editor_role = FocusRole::Deep;
        save_shot(&mut v_light, &snap_light, 1040.0, 680.0, 144.0, "v3-cats-light.png");

        // Dark 1040x680: Categories mode editing custom category
        let mut v_dark = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Obsidian,
            false,
        );
        v_dark.ui.projects_right_mode = ProjectsRightMode::Categories;
        v_dark.ui.cat_editor_open = true;
        v_dark.ui.cat_editor_id = Some(study.id.clone());
        v_dark.ui.rule_editor_pattern = study.name.clone();
        v_dark.ui.cat_editor_color = study.color_key.clone();
        v_dark.ui.cat_editor_role = study.focus_role;
        save_shot(&mut v_dark, &snap_dark, 1040.0, 680.0, 144.0, "v3-cats-dark.png");

        // Responsive 880x580: Categories mode with drawer open
        let mut v_min = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Paper,
            false,
        );
        v_min.ui.projects_right_mode = ProjectsRightMode::Categories;
        v_min.ui.cat_editor_open = true;
        v_min.ui.rule_editor_pattern = "考研数学".into();
        v_min.ui.cat_editor_color = "indigo".into();
        v_min.ui.cat_editor_role = FocusRole::Deep;
        save_shot(&mut v_min, &snap_light, 880.0, 580.0, 96.0, "min-880-cats.png");

        // Light 1040x680: Rules mode with Floating Category Picker Popover open over a rule pill
        let mut v_pick = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Paper,
            false,
        );
        save_shot(&mut v_pick, &snap_light, 1040.0, 680.0, 144.0, "v3-rules-pre.png");
        let _ = handle_click(&HitId::RuleCycleCat(0), &snap_light, &mut v_pick.ui);
        assert!(v_pick.ui.cat_picker.is_some());
        save_shot(&mut v_pick, &snap_light, 1040.0, 680.0, 144.0, "v3-rules-picker.png");
    }

    #[test]
    fn projects_view_renders_live_uia_verified_banner_cleanly() {
        let factories = crate::d2d::D2DFactories::new().expect("d2d init");
        let fonts = crate::d2d::Fonts::new(&factories).expect("fonts init");
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        snap.config.collector.enable_browser_uia = true;
        snap.live = Some(LiveState {
            current_segment: Some(ActivitySegment {
                v: 1,
                s: 100,
                e: 130,
                app: "chrome.exe".into(),
                name: "Chrome".into(),
                title: "Rust Programming Language".into(),
                proj: None,
                dom: Some("rust-lang.org".into()),
                src: Some(DomainSource::Uia),
                cat: Some(Category::ResearchWeb),
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
            }),
            ..LiveState::default()
        });

        let mut view = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Paper,
            false,
        );
        let (out_path, keep) = match std::env::var("DAYDIAL_AUDIT_DIR") {
            Ok(dir) if !dir.trim().is_empty() => (std::path::PathBuf::from(dir).join("v3-uia-live.png"), true),
            _ => (
                std::env::temp_dir().join(format!("daydial_v3_uia_{}.png", std::process::id())),
                false,
            ),
        };
        crate::d2d::render_offscreen_png(&factories, 1560, 1020, 144.0, &out_path, |rt| {
            view.render_to_target(&factories, rt, &fonts, 1040.0, 680.0, &snap);
        })
        .expect("render View 3 UIA live shot");
        let bytes = std::fs::read(&out_path).expect("read png");
        assert!(bytes.len() > 2048);
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        if !keep {
            let _ = std::fs::remove_file(&out_path);
        }
    }

    #[test]
    fn settings_hygiene_and_rule_project_binding_work_and_render_cleanly() {
        let factories = crate::d2d::D2DFactories::new().expect("d2d init");
        let fonts = crate::d2d::Fonts::new(&factories).expect("fonts init");
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        snap.rules.ignore_apps.push("WeChat.exe".into());
        snap.rules.ignore_apps.push("Steam.exe".into());

        let mut ui = PanelUiState::default();

        // 1. SettingsToggleRecordTitles
        match handle_click(&HitId::SettingsToggleRecordTitles, &snap, &mut ui) {
            PanelAction::SaveConfig(cfg) => {
                assert!(!cfg.collector.record_window_titles);
                snap.config = cfg;
            }
            other => panic!("expected SaveConfig, got {other:?}"),
        }

        // 2. SettingsDeepGoal (3h = 10_800s)
        match handle_click(&HitId::SettingsDeepGoal(10_800), &snap, &mut ui) {
            PanelAction::SaveConfig(cfg) => {
                assert_eq!(cfg.collector.daily_deep_goal_secs, 10_800);
                snap.config = cfg;
            }
            other => panic!("expected SaveConfig, got {other:?}"),
        }

        // 3. SettingsRemoveIgnoredApp
        match handle_click(&HitId::SettingsRemoveIgnoredApp("Steam.exe".into()), &snap, &mut ui) {
            PanelAction::SaveRules(rules) => {
                assert!(!rules.ignore_apps.iter().any(|a| a.eq_ignore_ascii_case("Steam.exe")));
                assert!(rules.ignore_apps.iter().any(|a| a.eq_ignore_ascii_case("WeChat.exe")));
            }
            other => panic!("expected SaveRules, got {other:?}"),
        }

        // 4. RuleEditorCycleProject opens ProjectPickerPopover and saves assign_project
        ui.rule_editor_open = true;
        ui.rule_editor_pattern = "acme-tracker.dev".into();
        assert!(ui.rule_editor_project.is_empty());
        assert_eq!(handle_click(&HitId::RuleEditorCycleProject, &snap, &mut ui), PanelAction::Redraw);
        assert!(matches!(
            ui.proj_picker.as_ref().map(|p| &p.target),
            Some(ProjectPickerTarget::RuleEditor)
        ));
        let bound_proj = snap.day.projects[0].name.clone();
        ui.rule_editor_project = bound_proj.clone();
        ui.close_proj_picker();
        match handle_click(&HitId::RuleEditorSave, &snap, &mut ui) {
            PanelAction::SaveRules(rules) => {
                let saved = rules
                    .rules
                    .iter()
                    .find(|r| r.id == "user-acme-tracker-dev")
                    .expect("saved custom rule");
                assert_eq!(saved.assign_project.as_deref(), Some(bound_proj.as_str()));
            }
            other => panic!("expected SaveRules, got {other:?}"),
        }

        // 5. Render View 3 with ignored apps, 3h goal, record_window_titles=false, and Rule Editor open
        let save_shot = |view: &mut crate::panel::PanelView,
                         s: &DashboardSnapshot,
                         w: f32,
                         h: f32,
                         dpi: f32,
                         file: &str| {
            let scale = dpi / 96.0;
            let (out_path, keep) = match std::env::var("DAYDIAL_AUDIT_DIR") {
                Ok(dir) if !dir.trim().is_empty() => (std::path::PathBuf::from(dir).join(file), true),
                _ => (
                    std::env::temp_dir().join(format!("daydial_hyg_{}_{file}", std::process::id())),
                    false,
                ),
            };
            crate::d2d::render_offscreen_png(
                &factories,
                (w * scale).round() as u32,
                (h * scale).round() as u32,
                dpi,
                &out_path,
                |rt| {
                    view.render_to_target(&factories, rt, &fonts, w, h, s);
                },
            )
            .expect("render hygiene shot");
            let bytes = std::fs::read(&out_path).expect("read png");
            assert!(bytes.len() > 2048);
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            if !keep {
                let _ = std::fs::remove_file(&out_path);
            }
        };

        let mut v3l = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Paper,
            false,
        );
        v3l.ui.rule_editor_open = true;
        v3l.ui.rule_editor_pattern = "linear.app".into();
        v3l.ui.rule_editor_project = bound_proj.clone();
        save_shot(&mut v3l, &snap, 1040.0, 680.0, 144.0, "v3-hygiene-light.png");

        let mut snap_dark = snap.clone();
        snap_dark.config.theme = ThemeMode::Obsidian;
        let mut v3d = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Obsidian,
            false,
        );
        v3d.ui.rule_editor_open = true;
        v3d.ui.rule_editor_pattern = "linear.app".into();
        v3d.ui.rule_editor_project = bound_proj.clone();
        save_shot(&mut v3d, &snap_dark, 1040.0, 680.0, 144.0, "v3-hygiene-dark.png");

        let mut v3min = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Paper,
            false,
        );
        v3min.ui.rule_editor_open = true;
        v3min.ui.rule_editor_pattern = "linear.app".into();
        v3min.ui.rule_editor_project = bound_proj;
        save_shot(&mut v3min, &snap, 880.0, 580.0, 96.0, "min-880-hygiene.png");

        // 6. Also render Rhythm Light with 3h dynamic daily goal subtitle!
        let mut v2g = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Rhythm,
            ThemeMode::Paper,
            false,
        );
        save_shot(&mut v2g, &snap, 1040.0, 680.0, 144.0, "v2-goal-3h.png");
    }

    #[test]
    fn format_rule_pattern_handles_leading_ascii_and_cjk_space_regex_without_panic() {
        let mut r_plain = Redactor::new(false, daydial_core::model::LanguageMode::Zh);
        let mut r_priv = Redactor::new(true, daydial_core::model::LanguageMode::Zh);

        for raw in ["  re:docs\\.rust-lang\\.org", " \u{3000}re:中文域名\\.example", "\u{3000}RE:foo\\.bar"] {
            let rule = MatchRule {
                id: "usr-space-re".into(),
                priority: 1000,
                enabled: true,
                builtin: false,
                match_app: vec![],
                match_domain: vec![raw.into()],
                match_title_contains: vec![],
                exclude_app: vec![],
                exclude_domain: vec![],
                exclude_title_contains: vec![],
                assign_category: Category::ResearchWeb,
                category_id: Some("research_web".into()),
                assign_project: None,
                mark_distraction: Some(false),
            };
            let shown = format_rule_pattern(&rule, false, &mut r_plain);
            assert!(shown.starts_with("域名正则 "), "unexpected format: {shown}");
            assert!(!shown.contains("re:") && !shown.contains("RE:"));

            let redacted = format_rule_pattern(&rule, true, &mut r_priv);
            assert!(!redacted.contains("rust-lang") && !redacted.contains("中文域名"));
        }

        // Custom app regex rule is redacted in Privacy Mode
        let app_re_rule = MatchRule {
            id: "usr-app-re".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["re:^SecretClient.*\\.exe$".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: None,
            mark_distraction: Some(false),
        };
        let app_priv = format_rule_pattern(&app_re_rule, true, &mut r_priv);
        assert_eq!(app_priv, "应用正则 <已脱敏>");
        assert!(!app_priv.contains("SecretClient"));
    }

    #[test]
    fn rule_editor_cjk_ids_roundtrip_exclusions_and_privacy_edit_guard() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let mut ui = PanelUiState::default();

        // 1. Equal-length CJK / CJK-regex rules get distinct deterministic IDs and do not overwrite each other
        for pat in ["论文", "音乐", r"re:第\d+章", r"re:第\d+节"] {
            ui.rule_editor_open = true;
            ui.rule_editor_edit_id = None;
            ui.rule_editor_pattern = pat.into();
            match handle_click(&HitId::RuleEditorSave, &snap, &mut ui) {
                PanelAction::SaveRules(next) => snap.rules = next,
                other => panic!("expected SaveRules for `{pat}`, got {other:?}"),
            }
        }
        assert!(snap.rules.rules.iter().any(|r| r.match_title_contains == vec!["论文"]));
        assert!(snap.rules.rules.iter().any(|r| r.match_title_contains == vec!["音乐"]));
        assert!(snap.rules.rules.iter().any(|r| r.match_title_contains == vec![r"re:第\d+章"]));
        assert!(snap.rules.rules.iter().any(|r| r.match_title_contains == vec![r"re:第\d+节"]));

        // 2. Round-trip edit preserves dom:/app: prefixes, multi-conditions, all exclude_* clauses, and original ID
        let complex = MatchRule {
            id: "usr-complex-custom".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec![],
            match_domain: vec!["re:(^|\\.)youtu(be\\.com|\\.be)$".into(), "bilibili.com".into()],
            match_title_contains: vec![],
            exclude_app: vec!["re:^obs.*".into()],
            exclude_domain: vec!["music.youtube.com".into()],
            exclude_title_contains: vec!["vlog".into(), "re:music|音乐".into()],
            assign_category: Category::ResearchWeb,
            category_id: Some("research_web".into()),
            assign_project: Some("self-study".into()),
            mark_distraction: Some(false),
        };
        snap.rules.rules.push(complex.clone());
        let idx = snap.rules.rules.len() - 1;

        // 3. Privacy Mode blocks editing custom rule and never loads plaintext into editor
        let blocked = handle_click_with_privacy(&HitId::Custom(HIT_RULE_ROW_EDIT, idx), &snap, true, &mut ui);
        assert!(matches!(blocked, PanelAction::ShowToast(ref m) if m.contains("隐私模式")));
        assert!(!ui.rule_editor_open);
        assert!(ui.rule_editor_pattern.is_empty());

        // 4. Normal mode loads complete pattern with prefixes & exclusions, and saving preserves original ID
        assert_eq!(
            handle_click_with_privacy(&HitId::Custom(HIT_RULE_ROW_EDIT, idx), &snap, false, &mut ui),
            PanelAction::Redraw
        );
        assert!(ui.rule_editor_open);
        assert_eq!(ui.rule_editor_edit_id.as_deref(), Some("usr-complex-custom"));
        assert!(ui.rule_editor_pattern.contains("dom:re:(^|\\.)youtu(be\\.com|\\.be)$"));
        assert!(ui.rule_editor_pattern.contains("dom:bilibili.com"));
        assert!(ui.rule_editor_pattern.contains("!app:re:^obs.*"));
        assert!(ui.rule_editor_pattern.contains("!dom:music.youtube.com"));
        assert!(ui.rule_editor_pattern.contains("!vlog"));
        assert!(ui.rule_editor_pattern.contains("!re:music|音乐"));

        match handle_click_with_privacy(&HitId::RuleEditorSave, &snap, false, &mut ui) {
            PanelAction::SaveRules(next) => {
                let updated = next
                    .rules
                    .iter()
                    .find(|r| r.id == "usr-complex-custom")
                    .expect("original custom rule ID preserved on save");
                assert_eq!(updated.match_domain, complex.match_domain);
                assert_eq!(updated.exclude_app, complex.exclude_app);
                assert_eq!(updated.exclude_domain, complex.exclude_domain);
                assert_eq!(updated.exclude_title_contains, complex.exclude_title_contains);
            }
            other => panic!("expected SaveRules, got {other:?}"),
        }
    }

    #[test]
    fn format_rule_pattern_handles_leading_unicode_whitespace_regex_without_panicking() {
        let rule = MatchRule {
            id: "custom_re_dom".into(),
            enabled: true,
            builtin: false,
            match_app: vec![],
            match_domain: vec![" \u{3000}re:foo\\.example\\.com".into()],
            match_title_contains: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("secret-proj".into()),
            mark_distraction: None,
            priority: 10,
        };
        let lang = daydial_core::model::AppConfig::default().language;
        let mut r_plain = Redactor::new(false, lang);
        assert_eq!(
            format_rule_pattern(&rule, false, &mut r_plain),
            "域名正则 foo\\.example\\.com"
        );

        let mut r_priv = Redactor::new(true, lang);
        let redacted = format_rule_pattern(&rule, true, &mut r_priv);
        assert!(!redacted.contains("example"));
        assert!(!redacted.contains("foo"));
    }

    #[test]
    fn store_uninstall_backup_hint_is_concise_chinese_and_redaction_safe() {
        let hint = STORE_UNINSTALL_BACKUP_HINT_ZH;
        assert!(hint.contains("Microsoft Store"));
        assert!(hint.contains("卸载"));
        assert!(hint.contains("备份") && hint.contains("导出"));
        assert!(
            hint.chars().count() <= 48,
            "hint must fit cleanly on a single Preferences sub-caption line"
        );
        // Never embeds any user-specific path or username
        assert!(!hint.contains("C:\\"));
        assert!(!hint.contains("Users"));
    }

    #[test]
    fn preferences_open_source_links_dispatch_to_shell_actions() {
        let snap = DashboardSnapshot::default();
        let mut ui = PanelUiState::default();
        assert_eq!(
            handle_click_with_privacy(&HitId::OpenGithubRepo, &snap, false, &mut ui),
            PanelAction::OpenGithubRepo
        );
        assert_eq!(
            handle_click_with_privacy(&HitId::OpenGithubIssues, &snap, true, &mut ui),
            PanelAction::OpenGithubIssues
        );
    }

    #[test]
    fn wave2_builtin_rule_edit_in_place_empty_toast_project_crud_and_settings() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let mut ui = PanelUiState::default();

        // 1. Empty Rule / Category input shows validation toast & keeps drawer open
        ui.rule_editor_open = true;
        ui.rule_editor_pattern.clear();
        assert!(matches!(
            handle_click(&HitId::RuleEditorSave, &snap, &mut ui),
            PanelAction::ShowToast(_)
        ));
        assert!(ui.rule_editor_open, "empty rule save must keep drawer open");

        ui.cat_editor_open = true;
        ui.rule_editor_pattern.clear();
        assert!(matches!(
            handle_click(&HitId::CategoryEditorSave, &snap, &mut ui),
            PanelAction::ShowToast(_)
        ));
        assert!(ui.cat_editor_open, "empty category save must keep drawer open");
        ui.close_inline_editors();

        // 2. Editing a built-in rule updates it IN PLACE (no duplicate user-* rule!)
        let builtin_idx = snap
            .rules
            .rules
            .iter()
            .position(|r| r.builtin)
            .expect("has builtin rule");
        let builtin_id = snap.rules.rules[builtin_idx].id.clone();
        let orig_len = snap.rules.rules.len();
        assert_eq!(
            handle_click(&HitId::Custom(HIT_RULE_ROW_EDIT, builtin_idx), &snap, &mut ui),
            PanelAction::Redraw
        );
        ui.rule_editor_distraction = !ui.rule_editor_distraction;
        match handle_click(&HitId::RuleEditorSave, &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert_eq!(next.rules.len(), orig_len, "editing built-in rule must not duplicate it");
                let edited = next.rules.iter().find(|r| r.id == builtin_id).expect("builtin id kept");
                assert!(edited.builtin, "builtin flag must stay true so 还原 works");
                snap.rules = next;
            }
            other => panic!("expected SaveRules, got {other:?}"),
        }

        // 3. AddProject opens real Project Editor Modal (not dead example.exe rule editor)
        assert_eq!(handle_click(&HitId::AddProject, &snap, &mut ui), PanelAction::Redraw);
        assert!(ui.proj_editor_open);
        assert!(!ui.rule_editor_open);
        assert!(matches!(
            handle_click(&HitId::ProjectEditorSave, &snap, &mut ui),
            PanelAction::ShowToast(_)
        ));
        ui.proj_editor_name = "alpha-app".into();
        ui.proj_editor_aliases = "alpha-old, alpha_v1".into();
        ui.proj_editor_sensitive = true;
        match handle_click(&HitId::ProjectEditorSave, &snap, &mut ui) {
            PanelAction::UpsertProject {
                orig_name,
                name,
                sensitive,
                aliases,
                ..
            } => {
                assert!(orig_name.is_none());
                assert_eq!(name, "alpha-app");
                assert!(sensitive);
                assert_eq!(aliases, vec!["alpha-old", "alpha_v1"]);
            }
            other => panic!("expected UpsertProject, got {other:?}"),
        }

        // Editing an existing project and renaming it preserves `orig_name` for migration (#20.3)
        assert_eq!(handle_click(&HitId::ProjectEdit(0), &snap, &mut ui), PanelAction::Redraw);
        assert!(ui.proj_editor_open);
        let expected_orig = ui.proj_editor_orig_name.clone().expect("orig_name populated");
        ui.proj_editor_name = "daydial-renamed".into();
        match handle_click(&HitId::ProjectEditorSave, &snap, &mut ui) {
            PanelAction::UpsertProject {
                orig_name,
                name,
                ..
            } => {
                assert_eq!(orig_name.as_deref(), Some(expected_orig.as_str()));
                assert_eq!(name, "daydial-renamed");
            }
            other => panic!("expected UpsertProject with orig_name, got {other:?}"),
        }

        // 4. Autostart, Retention, Hotkeys, Backup, Purge modal actions
        assert!(matches!(
            handle_click(&HitId::SettingsToggleAutostart, &snap, &mut ui),
            PanelAction::SetAutostart(_)
        ));
        assert!(matches!(
            handle_click(&HitId::SettingsRetentionDays(180), &snap, &mut ui),
            PanelAction::SaveConfig(c) if c.collector.retention_days == 180
        ));
        assert!(matches!(
            handle_click(&HitId::SettingsToggleHotkeys, &snap, &mut ui),
            PanelAction::SaveConfig(c) if c.hotkeys.enabled
        ));
        assert_eq!(
            handle_click(&HitId::BackupLocalData, &snap, &mut ui),
            PanelAction::BackupLocalData
        );

        // 5. Render scrollable Preferences & 840x540 Advanced Studio cleanly
        let factories = crate::d2d::D2DFactories::new().expect("d2d init");
        let fonts = crate::d2d::Fonts::new(&factories).expect("fonts init");
        let mut v = crate::panel::PanelView::new(
            daydial_core::model::DashboardTab::Projects,
            ThemeMode::Paper,
            false,
        );
        v.ui.settings_advanced_open = false;
        v.ui.preferences_scroll = 140.0;
        let out_pref = std::env::temp_dir().join(format!("daydial_w2_pref_{}.png", std::process::id()));
        crate::d2d::render_offscreen_png(&factories, 840, 540, 96.0, &out_pref, |rt| {
            v.render_to_target(&factories, rt, &fonts, 840.0, 540.0, &snap);
        })
        .expect("render scrolled preferences at 840x540");
        let _ = std::fs::remove_file(&out_pref);

        v.ui.settings_advanced_open = true;
        let out_adv = std::env::temp_dir().join(format!("daydial_w2_adv_{}.png", std::process::id()));
        crate::d2d::render_offscreen_png(&factories, 840, 540, 96.0, &out_adv, |rt| {
            v.render_to_target(&factories, rt, &fonts, 840.0, 540.0, &snap);
        })
        .expect("render advanced studio at 840x540");
        let _ = std::fs::remove_file(&out_adv);
        assert!(v.ui.projects_split_x > 300.0 && v.ui.projects_split_x < 500.0);
    }

    #[test]
    fn bilingual_language_toggle_and_github_star_footer_pill_click_end_to_end() {
        use daydial_core::model::{DashboardTab, LanguageMode};

        let factories = crate::d2d::D2DFactories::new().expect("d2d init");
        let fonts = crate::d2d::Fonts::new(&factories).expect("fonts init");
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let mut v = crate::panel::PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        v.ui.settings_advanced_open = false;

        let out = std::env::temp_dir().join(format!("daydial_lang_star_{}.png", std::process::id()));

        // 1. Render top of Calm Preferences in Chinese -> click "English" in Card 1 Language row
        v.ui.preferences_scroll = 0.0;
        crate::d2d::render_offscreen_png(&factories, 1040, 680, 96.0, &out, |rt| {
            v.render_to_target(&factories, rt, &fonts, 1040.0, 680.0, &snap);
        })
        .expect("render calm preferences top (zh)");

        let en_rect = v
            .hits
            .find_rect(|h| matches!(h, HitId::SetLanguage(LanguageMode::En)))
            .expect("Card 1 Language [中文 | English] segmented control must register SetLanguage(En)");
        let click_en = v.on_click(
            (en_rect.left + en_rect.right) * 0.5,
            (en_rect.top + en_rect.bottom) * 0.5,
            &snap,
        );
        match click_en {
            PanelAction::SaveConfig(cfg) => {
                assert_eq!(cfg.language, LanguageMode::En);
                assert!(v.is_en, "PanelView.is_en must flip immediately on click");
                snap.config = cfg;
            }
            other => panic!("expected SaveConfig(LanguageMode::En), got {other:?}"),
        }

        // 2. Render top chrome in English -> click top-nav `EN / 中` toggle pill (`HitId::ToggleLanguage`)
        crate::d2d::render_offscreen_png(&factories, 1040, 680, 96.0, &out, |rt| {
            v.render_to_target(&factories, rt, &fonts, 1040.0, 680.0, &snap);
        })
        .expect("render calm preferences top (en)");
        let nav_lang_rect = v
            .hits
            .find_rect(|h| matches!(h, HitId::ToggleLanguage))
            .expect("Top chrome must expose ToggleLanguage button");
        match v.on_click(
            (nav_lang_rect.left + nav_lang_rect.right) * 0.5,
            (nav_lang_rect.top + nav_lang_rect.bottom) * 0.5,
            &snap,
        ) {
            PanelAction::SaveConfig(cfg) => {
                assert_eq!(cfg.language, LanguageMode::Zh);
                assert!(!v.is_en);
                snap.config = cfg;
            }
            other => panic!("expected SaveConfig(LanguageMode::Zh) from ToggleLanguage, got {other:?}"),
        }

        // 3. Scroll to bottom of Calm Preferences in BOTH Zh and En -> verify subtle Star Funnel Pill
        //    (`HitId::OpenGithubRepo`) is visible in hit registry and dispatches `PanelAction::OpenGithubRepo`!
        for lang in [LanguageMode::Zh, LanguageMode::En] {
            snap.config.language = lang;
            v.is_en = lang.is_en();
            v.ui.preferences_scroll = 9_999.0;
            crate::d2d::render_offscreen_png(&factories, 1040, 680, 96.0, &out, |rt| {
                v.render_to_target(&factories, rt, &fonts, 1040.0, 680.0, &snap);
            })
            .expect("render calm preferences bottom footer");

            let star_rect = v
                .hits
                .find_rect(|h| matches!(h, HitId::OpenGithubRepo))
                .unwrap_or_else(|| {
                    panic!("Preferences footer must expose OpenGithubRepo star pill in {lang:?}")
                });
            let act = v.on_click(
                (star_rect.left + star_rect.right) * 0.5,
                (star_rect.top + star_rect.bottom) * 0.5,
                &snap,
            );
            assert_eq!(
                act,
                PanelAction::OpenGithubRepo,
                "clicking GitHub Star footer pill in {lang:?} must emit PanelAction::OpenGithubRepo"
            );
        }

        let _ = std::fs::remove_file(&out);
    }
}
