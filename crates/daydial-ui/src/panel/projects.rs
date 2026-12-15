//! View 3: Projects & Rules — Auto-detected Projects Gallery, Interactive Category & Distraction
//! Rules Table with inline Rule Editor Drawer, and Privacy / Opt-in Browser UIA Settings.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use daydial_core::model::{
    CapsuleDisplayMode, Category, CategoryDef, DashboardSnapshot, DomainSource, FocusRole,
    LanguageMode, MatchRule, ProjectMeta, RuleSelector, CATEGORY_COLOR_KEYS, UI_SCALE_MAX_PCT,
    UI_SCALE_MIN_PCT, UI_SCALE_STEP_PCT,
};
use daydial_core::privacy::Redactor;
use daydial_core::rules::{
    build_opaque_rule_id, clear_all_builtin_rules, count_compound_path_rules,
    count_matched_recorded_apps_for_rule, count_plain_folder_rules, create_custom_category,
    default_categories, delete_custom_category, describe_folder_rule_pattern,
    discover_folder_candidates, ensure_builtin_categories, factory_builtin_rule_by_id,
    has_deleted_or_modified_builtin_rules, is_builtin_rule_modified_from_factory,
    normalize_win_path_display, normalize_win_path_key, remove_ignored_app,
    reset_builtin_category, resolve_category, restore_default_builtin_rules,
    rule_effective_distraction, set_all_builtin_rules_enabled, set_builtin_category_hidden,
    split_selector_tokens, strip_regex_prefix, suggested_user_rule_priority, update_category,
    upsert_plain_folder_rule,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_text, fill_circle, fill_rect, fill_round_rect, hit_rect, pop_clip, push_clip, rect_f,
    stroke_circle, stroke_round_rect, D2DFactories, DashFonts,
};
pub(crate) use crate::panel::focus_groups::stage_candidate_for_selected_focus_group;
use crate::panel::focus_groups::{
    collect_observed_folder_chips, draw_focus_groups_subpage, handle_focus_group_click,
};
use crate::panel::PanelAction;
use crate::platform::FocusTimerIpcCmd;
use crate::theme::{palette_label, ColorF, Theme};
use crate::widgets::{
    draw_card, draw_folder_icon, draw_ghost_button, draw_h_divider, draw_inset_well,
    draw_lock_icon, draw_pill_badge, draw_primary_button, draw_scrollbar, draw_search_icon,
    draw_secondary_button, draw_segmented_control, draw_toggle_switch, draw_tooltip_card_measured,
    fmt_duration, tr, CategoryPickerState, CategoryPickerTarget, FolderPickTarget, HitId,
    HitRegistry, PanelUiState, ProjectPickerState, ProjectPickerTarget, ProjectsRightMode,
    SettingsCardMode, SettingsSubpage, TooltipLine,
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
    static FOLDER_CAND_PILL_RECTS: RefCell<HashMap<usize, D2D_RECT_F>> = RefCell::new(HashMap::new());
    static FOLDER_RULE_PILL_RECTS: RefCell<HashMap<usize, D2D_RECT_F>> = RefCell::new(HashMap::new());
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

#[cfg(test)]
fn format_rule_pattern(rule: &MatchRule, privacy_mode: bool, redactor: &mut Redactor) -> String {
    format_rule_pattern_lang(rule, privacy_mode, false, redactor)
}

fn rule_requires_privacy_redaction(rule: &MatchRule) -> bool {
    !rule.builtin || rule.has_path_clause() || is_builtin_rule_modified_from_factory(rule)
}

/// Compact head/tail Windows path abbreviation for rule rows & chips (hover tooltip shows full path).
pub(crate) fn abbreviate_win_path_for_row(raw: &str) -> String {
    if let Some(re_body) = strip_regex_prefix(raw) {
        return format!("re:{re_body}");
    }
    let disp = normalize_win_path_display(raw);
    if disp.chars().count() <= 24 {
        return disp;
    }
    if let Some(after_unc) = disp.strip_prefix("\\\\") {
        let parts: Vec<&str> = after_unc.split('\\').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 4 {
            return format!("\\\\{}\\{}\\…\\{}", parts[0], parts[1], parts[parts.len() - 1]);
        }
        return disp;
    }
    let parts: Vec<&str> = disp.split('\\').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 4 && parts[0].ends_with(':') {
        format!("{}\\{}\\…\\{}", parts[0], parts[1], parts[parts.len() - 1])
    } else if parts.len() >= 3 {
        format!("{}\\…\\{}", parts[0], parts[parts.len() - 1])
    } else {
        disp
    }
}

fn rule_matches_search_query(
    rule: &MatchRule,
    rules: &daydial_core::model::RulesConfig,
    query_lower: &str,
    privacy_mode: bool,
    is_en: bool,
    redactor: &mut Redactor,
) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let rdef = resolve_category(rules, rule.assign_category, rule.category_id.as_deref());
    if redactor
        .category_name(&rdef)
        .to_lowercase()
        .contains(query_lower)
        || redactor
            .category_short_name(&rdef)
            .to_lowercase()
            .contains(query_lower)
    {
        return true;
    }
    if let Some(proj) = rule.assign_project.as_deref().filter(|s| !s.is_empty()) {
        let proj_disp = if privacy_mode {
            redactor.project(proj)
        } else {
            proj.to_string()
        };
        if proj_disp.to_lowercase().contains(query_lower) {
            return true;
        }
    }
    let redact_rule = privacy_mode && rule_requires_privacy_redaction(rule);
    if redact_rule {
        return format_rule_pattern_lang(rule, true, is_en, redactor)
            .to_lowercase()
            .contains(query_lower);
    }
    rule.match_app
        .iter()
        .chain(rule.match_domain.iter())
        .chain(rule.match_title_contains.iter())
        .chain(rule.match_path.iter())
        .chain(rule.exclude_app.iter())
        .chain(rule.exclude_domain.iter())
        .chain(rule.exclude_title_contains.iter())
        .chain(rule.exclude_path.iter())
        .any(|item| item.to_lowercase().contains(query_lower))
}

fn build_rule_pattern_tooltip(
    rule: &MatchRule,
    privacy_mode: bool,
    is_en: bool,
    theme: &Theme,
    redactor: &mut Redactor,
) -> Vec<TooltipLine> {
    let redact_rule = privacy_mode && rule_requires_privacy_redaction(rule);
    let header = if !rule.builtin {
        tr(is_en, "自定义规则 · 点击编辑", "Custom Rule · Click to edit")
    } else if is_builtin_rule_modified_from_factory(rule) {
        tr(
            is_en,
            "内置默认规则（已修改）· 点击编辑",
            "Built-in Rule (Modified) · Click to edit",
        )
    } else {
        tr(is_en, "内置默认规则 · 点击编辑", "Built-in Rule · Click to edit")
    };
    let mut lines = vec![TooltipLine::title(header)];
    if redact_rule {
        let mut red_parts: Vec<String> = Vec::new();
        if !rule.match_path.is_empty() {
            red_parts.push(format!(
                "{}{}",
                tr(is_en, "目录：", "Folders: "),
                redactor.path("")
            ));
        }
        if !rule.match_domain.is_empty() {
            let doms: Vec<String> = rule.match_domain.iter().map(|d| redactor.domain(d)).collect();
            red_parts.push(format!("{}{}", tr(is_en, "域名：", "Domains: "), doms.join(", ")));
        }
        if !rule.match_app.is_empty() {
            red_parts.push(tr(is_en, "应用：<已脱敏规则>", "Apps: <redacted>").into());
        }
        if !rule.match_title_contains.is_empty() {
            red_parts.push(tr(is_en, "标题：<已脱敏规则>", "Titles: <redacted>").into());
        }
        if !rule.exclude_path.is_empty() {
            red_parts.push(format!(
                "{}{}",
                tr(is_en, "排除目录：", "Excluded folders: "),
                redactor.path("")
            ));
        }
        if !rule.exclude_app.is_empty()
            || !rule.exclude_domain.is_empty()
            || !rule.exclude_title_contains.is_empty()
        {
            red_parts.push(tr(is_en, "排除：<已脱敏规则>", "Excludes: <redacted>").into());
        }
        for p in red_parts {
            lines.push(TooltipLine::muted(p));
        }
        return lines;
    }
    if !rule.match_path.is_empty() {
        lines.push(TooltipLine::mono(
            format!(
                "{}{}",
                tr(is_en, "目录/路径：", "Folders/Paths: "),
                rule.match_path.join(", ")
            ),
            Some(theme.text),
        ));
    }
    if !rule.match_app.is_empty() {
        lines.push(TooltipLine::mono(
            format!(
                "{}{}",
                tr(is_en, "应用：", "Apps: "),
                rule.match_app.join(", ")
            ),
            Some(theme.text),
        ));
    }
    if !rule.match_domain.is_empty() {
        lines.push(TooltipLine::mono(
            format!(
                "{}{}",
                tr(is_en, "域名：", "Domains: "),
                rule.match_domain.join(", ")
            ),
            Some(theme.text),
        ));
    }
    if !rule.match_title_contains.is_empty() {
        lines.push(TooltipLine::mono(
            format!(
                "{}{}",
                tr(is_en, "标题：", "Titles: "),
                rule.match_title_contains.join(", ")
            ),
            Some(theme.text),
        ));
    }
    let mut ex_items: Vec<String> = Vec::new();
    for p in &rule.exclude_path {
        ex_items.push(format!("!dir:{p}"));
    }
    for a in &rule.exclude_app {
        ex_items.push(format!("!app:{a}"));
    }
    for d in &rule.exclude_domain {
        ex_items.push(format!("!dom:{d}"));
    }
    for t in &rule.exclude_title_contains {
        ex_items.push(format!("!{t}"));
    }
    if !ex_items.is_empty() {
        lines.push(TooltipLine::muted(format!(
            "{}{}",
            tr(is_en, "排除：", "Excludes: "),
            ex_items.join(", ")
        )));
    }
    lines
}

fn format_rule_pattern_lang(
    rule: &MatchRule,
    privacy_mode: bool,
    is_en: bool,
    redactor: &mut Redactor,
) -> String {
    let redact_rule = privacy_mode && rule_requires_privacy_redaction(rule);
    let base = if !rule.match_path.is_empty() {
        let extra = if rule.match_path.len() > 1 {
            format!(" +{}", rule.match_path.len() - 1)
        } else {
            String::new()
        };
        if redact_rule {
            format!("{} {}", tr(is_en, "目录", "Folder"), redactor.path(""))
        } else if !rule.match_app.is_empty() {
            let app_part = if rule.match_app[0].eq_ignore_ascii_case("@browser") {
                tr(is_en, "浏览器", "Browser").to_string()
            } else if rule.match_app.len() > 1 {
                format!("{} +{}", rule.match_app[0], rule.match_app.len() - 1)
            } else {
                rule.match_app[0].clone()
            };
            let norm_p = normalize_win_path_display(&rule.match_path[0]);
            let leaf = norm_p
                .rsplit('\\')
                .find(|s| !s.is_empty())
                .unwrap_or(norm_p.as_str());
            format!("{leaf}{extra} · {app_part}")
        } else {
            let first = &rule.match_path[0];
            let abbr = abbreviate_win_path_for_row(first);
            let is_file =
                strip_regex_prefix(first).is_none() && first.to_ascii_lowercase().ends_with(".exe");
            let kind_lbl = if is_file {
                tr(is_en, "路径", "Path")
            } else {
                tr(is_en, "目录", "Folder")
            };
            format!("{kind_lbl} {abbr}{extra}")
        }
    } else if !rule.match_domain.is_empty() {
        let first = &rule.match_domain[0];
        let shown = if redact_rule {
            redactor.domain(first)
        } else {
            first.clone()
        };
        if !rule.match_title_contains.is_empty() {
            let t = if redact_rule {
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
        } else if let Some(re_body) = strip_regex_prefix(first).filter(|_| !redact_rule) {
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
        if redact_rule {
            tr(is_en, "标题 <已脱敏关键词>", "title <redacted>").to_string()
        } else if let Some(re_body) = strip_regex_prefix(&rule.match_title_contains[0]) {
            if is_en {
                format!("regex /{re_body}/")
            } else {
                format!("正则 /{re_body}/")
            }
        } else if !rule.match_app.is_empty() {
            let app_disp = if rule.match_app[0].eq_ignore_ascii_case("@browser") {
                tr(is_en, "浏览器", "Browser")
            } else {
                rule.match_app[0].as_str()
            };
            format!("{app_disp} · \"{}\"", rule.match_title_contains[0])
        } else if is_en {
            format!("title \"{}\"", rule.match_title_contains[0])
        } else {
            format!("标题 \"{}\"", rule.match_title_contains[0])
        }
    } else if !rule.match_app.is_empty() {
        let first = &rule.match_app[0];
        if redact_rule {
            if strip_regex_prefix(first).is_some() {
                tr(is_en, "应用正则 <已脱敏>", "app re: <redacted>").to_string()
            } else {
                tr(is_en, "应用 <已脱敏>", "app <redacted>").to_string()
            }
        } else if first.eq_ignore_ascii_case("@browser") {
            tr(is_en, "所有浏览器", "Any browser").to_string()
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
        || !rule.exclude_title_contains.is_empty()
        || !rule.exclude_path.is_empty();
    if has_ex {
        if redact_rule {
            if !rule.exclude_path.is_empty() {
                format!("{} · {} {}", base, tr(is_en, "排除", "excl"), redactor.path(""))
            } else if is_en {
                format!("{base} · excl <redacted>")
            } else {
                format!("{base} · 排除 <已脱敏>")
            }
        } else if let Some(ex_path) = rule.exclude_path.first() {
            let abbr = abbreviate_win_path_for_row(ex_path);
            if is_en {
                format!("{base} · excl {abbr}")
            } else {
                format!("{base} · 排除 {abbr}")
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

fn rule_raw_pattern(rule: &MatchRule) -> String {
    let sel = RuleSelector::from(rule);
    if sel.is_empty() {
        rule.id.clone()
    } else {
        sel.format_editor_text()
    }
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

/// Delegates inline rule editor parsing to `daydial_core::rules::RuleSelector::parse_editor_text`
/// (shared identically between `MatchRule` drawer and `FocusGroup` advanced selector bar).
pub(crate) fn parse_rule_editor_input(raw: &str, is_en: bool) -> Result<RuleSelector, String> {
    RuleSelector::parse_editor_text(raw, is_en)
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

static BUILTIN_CAT_DEFAULTS: OnceLock<HashMap<String, CategoryDef>> = OnceLock::new();

fn builtin_cat_defaults() -> &'static HashMap<String, CategoryDef> {
    BUILTIN_CAT_DEFAULTS.get_or_init(|| {
        default_categories()
            .into_iter()
            .map(|c| (c.id.clone(), c))
            .collect()
    })
}

fn is_builtin_category_modified(
    cat: &CategoryDef,
    defaults: &HashMap<String, CategoryDef>,
) -> bool {
    let Some(orig) = defaults.get(&cat.id) else {
        return false;
    };
    cat.name != orig.name
        || cat.color_key != orig.color_key
        || cat.focus_role != orig.focus_role
        || cat.hidden != orig.hidden
}

fn visible_categories(snapshot: &DashboardSnapshot) -> Vec<CategoryDef> {
    let all = if snapshot.rules.categories.is_empty() {
        default_categories()
    } else {
        snapshot.rules.categories.clone()
    };
    let vis: Vec<CategoryDef> = all.iter().filter(|c| !c.hidden).cloned().collect();
    if vis.is_empty() {
        all
    } else {
        vis
    }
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

    // Dispatch View 3 subpage: Calm Preferences, full-width FocusGroups Studio, or RulesStudio.
    match ui.settings_subpage {
        SettingsSubpage::Main => {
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
        SettingsSubpage::FocusGroups => {
            draw_focus_groups_subpage(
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
        SettingsSubpage::RulesStudio => {}
    }

    let is_en = snapshot.config.language.is_en();
    // Advanced Studio Back Bar (`‹ 返回偏好设置` / `‹ Back to Settings`) + quick switch to `专注组合 ›`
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
    hits.push(back_r, HitId::SettingsSubpage(SettingsSubpage::Main));

    let fg_jump_w = if is_en { 126.0 } else { 104.0 };
    let fg_jump_r = rect_f(body.right - fg_jump_w, body.top, fg_jump_w, back_h);
    let fg_jump_hov = ui.is_hovered(&fg_jump_r);
    if fg_jump_hov {
        fill_round_rect(rt, fg_jump_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "专注组合 ›", "Focus Groups ›"),
        &fonts.ui_small_right,
        rect_f(fg_jump_r.left, fg_jump_r.top, fg_jump_w - 6.0, back_h),
        if fg_jump_hov { theme.accent } else { theme.sub },
    );
    hits.push(
        fg_jump_r,
        HitId::SettingsSubpage(SettingsSubpage::FocusGroups),
    );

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
            draw_tooltip_card_measured(
                factories,
                rt,
                fonts,
                theme,
                tip.anchor_x,
                tip.anchor_y,
                body,
                &tip.lines,
            );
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
        tr(is_en, "目录与分类规则 ›", "Folders & Rules ›"),
        &fonts.ui_small_right,
        rect_f(adv_r.left, adv_r.top, adv_w - 6.0, 24.0),
        if adv_hov { theme.accent } else { theme.sub },
    );
    hits.push(adv_r, HitId::SettingsSubpage(SettingsSubpage::RulesStudio));

    let fg_top_w = if is_en { 122.0 } else { 98.0 };
    let fg_top_r = rect_f(adv_r.left - 8.0 - fg_top_w, hy, fg_top_w, 24.0);
    let fg_top_hov = ui.is_hovered(&fg_top_r);
    if fg_top_hov {
        fill_round_rect(rt, fg_top_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "专注组合 ›", "Focus Groups ›"),
        &fonts.ui_small_right,
        rect_f(fg_top_r.left, fg_top_r.top, fg_top_w - 6.0, 24.0),
        if fg_top_hov { theme.accent } else { theme.sub },
    );
    hits.push(
        fg_top_r,
        HitId::SettingsSubpage(SettingsSubpage::FocusGroups),
    );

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

    let c1_off = 84.0_f32;
    let c1_h = 274.0_f32 + c1_off;
    let c2_h = 198.0_f32
        + if snapshot.config.hotkeys.enabled { 34.0 } else { 0.0 }
        + if hotkey_warn.is_some() { 28.0 } else { 0.0 };
    let c3_h = 136.0_f32;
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

    // Row 0.5: UI Scale (`100%` | `115%` | `125%`) — adapts text & layout on 2K / 100% displays
    let scale_y = c1.top + 52.0;
    draw_text(
        rt,
        tr(is_en, "界面缩放", "UI Scale"),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, scale_y + 2.0, lang_lbl_w, 20.0),
        theme.text,
    );
    let os_text_pct = crate::platform::windows_text_scale_pct();
    let is_auto_scale = snapshot.config.is_ui_scale_auto();
    let eff_scale_pct = snapshot.config.effective_ui_scale_pct(os_text_pct);
    let scale_seg_w = 144.0;
    let scale_r = rect_f(x0 + col_w - pad - scale_seg_w, scale_y, scale_seg_w, 24.0);
    let scale_desc = if is_auto_scale {
        if os_text_pct > 100 {
            if is_en {
                format!("Auto-aligned to OS DPI & {os_text_pct}% text size · Ctrl +/-")
            } else {
                format!("自动对齐系统标准（含系统文本 {os_text_pct}%）· Ctrl +/- 调节")
            }
        } else {
            tr(
                is_en,
                "自动对齐系统标准（跟随 DPI 与文本大小）· Ctrl +/- 调节",
                "Auto-aligned to OS DPI & text size · Ctrl +/- to zoom",
            )
            .to_string()
        }
    } else if is_en {
        format!("Manual {eff_scale_pct}% · Click value or Ctrl+0 for Auto")
    } else {
        format!("手动缩放 {eff_scale_pct}% · 点中间数值或按 Ctrl+0 恢复自动")
    };
    draw_text(
        rt,
        &scale_desc,
        &fonts.ui_micro,
        rect_f(
            x0 + pad + lang_lbl_w + 16.0,
            scale_y + 4.0,
            (scale_r.left - 12.0 - (x0 + pad + lang_lbl_w + 16.0)).max(60.0),
            16.0,
        ),
        theme.muted,
    );
    fill_round_rect(rt, scale_r, 6.0, theme.surface_subtle);
    stroke_round_rect(rt, scale_r, 6.0, theme.border, 0.85);

    let dec_r = rect_f(scale_r.left, scale_r.top, 30.0, 24.0);
    let mid_r = rect_f(scale_r.left + 30.0, scale_r.top, scale_seg_w - 60.0, 24.0);
    let inc_r = rect_f(scale_r.right - 30.0, scale_r.top, 30.0, 24.0);
    let can_dec = eff_scale_pct > UI_SCALE_MIN_PCT;
    let can_inc = eff_scale_pct < UI_SCALE_MAX_PCT;
    let dec_hov = can_dec && mouse_in_vp && ui.is_hovered(&dec_r);
    let mid_hov = !is_auto_scale && mouse_in_vp && ui.is_hovered(&mid_r);
    let inc_hov = can_inc && mouse_in_vp && ui.is_hovered(&inc_r);

    if dec_hov {
        fill_round_rect(
            rt,
            rect_f(dec_r.left + 1.0, dec_r.top + 1.0, dec_r.right - dec_r.left - 1.0, 22.0),
            5.0,
            theme.hover,
        );
    }
    if !is_auto_scale {
        fill_rect(
            rt,
            rect_f(mid_r.left, mid_r.top + 1.0, mid_r.right - mid_r.left, 22.0),
            if mid_hov {
                theme.accent.with_alpha(if theme.is_dark { 0.24 } else { 0.16 })
            } else {
                theme.accent_soft
            },
        );
    }
    if inc_hov {
        fill_round_rect(
            rt,
            rect_f(inc_r.left, inc_r.top + 1.0, inc_r.right - inc_r.left - 1.0, 22.0),
            5.0,
            theme.hover,
        );
    }
    fill_rect(rt, rect_f(mid_r.left, scale_r.top + 4.0, 1.0, 16.0), theme.grid);
    fill_rect(rt, rect_f(inc_r.left, scale_r.top + 4.0, 1.0, 16.0), theme.grid);

    draw_text(
        rt,
        "−",
        &fonts.ui_small_center,
        dec_r,
        if can_dec {
            theme.text
        } else {
            theme.muted.with_alpha(0.45)
        },
    );
    let mid_lbl = if is_auto_scale {
        if os_text_pct > 100 {
            if is_en {
                format!("Auto {os_text_pct}%")
            } else {
                format!("自动 {os_text_pct}%")
            }
        } else {
            tr(is_en, "自动", "Auto").to_string()
        }
    } else {
        format!("{eff_scale_pct}%")
    };
    draw_text(
        rt,
        &mid_lbl,
        &fonts.ui_small_center,
        mid_r,
        if is_auto_scale { theme.text } else { theme.accent },
    );
    draw_text(
        rt,
        "+",
        &fonts.ui_small_center,
        inc_r,
        if can_inc {
            theme.text
        } else {
            theme.muted.with_alpha(0.45)
        },
    );
    if can_dec {
        push_vp_hit(hits, dec_r, HitId::SettingsUiScaleStep(-(UI_SCALE_STEP_PCT as i8)));
    }
    if !is_auto_scale {
        push_vp_hit(hits, mid_r, HitId::SettingsUiScale(0));
    }
    if can_inc {
        push_vp_hit(hits, inc_r, HitId::SettingsUiScaleStep(UI_SCALE_STEP_PCT as i8));
    }
    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c1.top + 84.0, theme.grid);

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

    // --- Card 3: 专注组合、分类与匹配规则、已忽略应用 ---
    let c3 = rect_f(x0, y, col_w, c3_h);
    draw_card(rt, c3, 12.0, theme);

    // Row 1: Focus Groups (`专注组合`)
    let row_fg = rect_f(x0 + 8.0, c3.top + 6.0, col_w - 16.0, 38.0);
    if hov(&row_fg) {
        fill_round_rect(rt, row_fg, 7.0, theme.hover);
    }
    draw_text(
        rt,
        tr(
            is_en,
            "专注组合（跨工具切换保持连续专注）",
            "Focus Groups (Cross-tool focus continuity)",
        ),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, row_fg.top + 9.0, 340.0, 20.0),
        theme.text,
    );
    let enabled_fg_cnt = snapshot.rules.enabled_focus_group_count();
    let fg_summary = if snapshot.rules.focus_groups.is_empty() {
        tr(is_en, "未配置 · 点击新建 ›", "None · Create ›").to_string()
    } else if is_en {
        format!("{} active ›", enabled_fg_cnt)
    } else {
        format!("已启用 {} 组 ›", enabled_fg_cnt)
    };
    draw_text(
        rt,
        &fg_summary,
        &fonts.ui_small_right,
        rect_f(x0 + col_w - pad - 196.0, row_fg.top + 9.0, 196.0, 20.0),
        if hov(&row_fg) || enabled_fg_cnt > 0 {
            theme.accent
        } else {
            theme.sub
        },
    );
    push_vp_hit(
        hits,
        row_fg,
        HitId::SettingsSubpage(SettingsSubpage::FocusGroups),
    );

    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c3.top + 48.0, theme.grid);

    // Row 2: Folder Mapping, Categories & Match Rules (`目录归类、分类与匹配规则`)
    let row_a = rect_f(x0 + 8.0, c3.top + 52.0, col_w - 16.0, 36.0);
    if hov(&row_a) {
        fill_round_rect(rt, row_a, 7.0, theme.hover);
    }
    draw_text(
        rt,
        tr(
            is_en,
            "目录归类、分类与匹配规则（一键归类游戏库/目录）",
            "Folder Mapping, Categories & Match Rules",
        ),
        &fonts.ui_reg_semi,
        rect_f(x0 + pad, row_a.top + 8.0, 344.0, 20.0),
        theme.text,
    );
    let visible_cat_cnt = if snapshot.rules.categories.is_empty() {
        default_categories().len()
    } else {
        snapshot.rules.categories.iter().filter(|c| !c.hidden).count()
    };
    let folder_rule_cnt = count_plain_folder_rules(&snapshot.rules);
    let rule_summary = if folder_rule_cnt > 0 {
        if is_en {
            format!(
                "{} folders · {} rules · {} cats ›",
                folder_rule_cnt,
                snapshot.rules.rules.len(),
                visible_cat_cnt
            )
        } else {
            format!(
                "{} 个目录 · {} 条规则 · {} 分类 ›",
                folder_rule_cnt,
                snapshot.rules.rules.len(),
                visible_cat_cnt
            )
        }
    } else if is_en {
        format!(
            "1-click folders · {} rules · {} cats ›",
            snapshot.rules.rules.len(),
            visible_cat_cnt
        )
    } else {
        format!(
            "一键归类目录 · {} 条规则 · {} 分类 ›",
            snapshot.rules.rules.len(),
            visible_cat_cnt
        )
    };
    draw_text(
        rt,
        &rule_summary,
        &fonts.ui_small_right,
        rect_f(x0 + col_w - pad - 224.0, row_a.top + 8.0, 224.0, 20.0),
        if hov(&row_a) || folder_rule_cnt > 0 {
            theme.accent
        } else {
            theme.sub
        },
    );
    push_vp_hit(
        hits,
        row_a,
        HitId::SettingsSubpage(SettingsSubpage::RulesStudio),
    );

    draw_h_divider(rt, x0 + pad, x0 + col_w - pad, c3.top + 92.0, theme.grid);

    // Row 3: Ignored Apps chips directly accessible from main Preferences
    let ig_y = c3.top + 102.0;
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

        let cat_lbl = format!("{} ▾", redactor.category_short_name(&cat_def));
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

    // Header Left: Clean 3-way segmented switcher (`目录归类` | `规则列表` | `分类管理`)
    let cw = r.right - r.left;
    let mode_w = if is_en {
        if cw < 460.0 {
            210.0
        } else {
            228.0
        }
    } else if cw < 460.0 {
        204.0
    } else {
        219.0
    };
    let mode_r = rect_f(r.left + pad, r.top + 8.0, mode_w, 24.0);
    let mode_idx = match ui.projects_right_mode {
        ProjectsRightMode::Folders => 0,
        ProjectsRightMode::Rules => 1,
        ProjectsRightMode::Categories => 2,
    };
    let mode_segs = draw_segmented_control(
        rt,
        fonts,
        theme,
        mode_r,
        &[
            tr(is_en, "目录归类", "Folders"),
            tr(is_en, "规则列表", "Rules"),
            tr(is_en, "分类管理", "Categories"),
        ],
        mode_idx,
        ui.mouse_dip,
    );
    if mode_segs.len() == 3 {
        hits.push(
            mode_segs[0],
            HitId::ProjectsRightMode(ProjectsRightMode::Folders),
        );
        hits.push(
            mode_segs[1],
            HitId::ProjectsRightMode(ProjectsRightMode::Rules),
        );
        hits.push(
            mode_segs[2],
            HitId::ProjectsRightMode(ProjectsRightMode::Categories),
        );
    }

    // Header Right CTA (`+ 选文件夹…` in Folders; `+ 添加规则` in Rules; `+ 新建分类` in Categories)
    let add_w = match ui.projects_right_mode {
        ProjectsRightMode::Folders => {
            if is_en {
                108.0
            } else {
                94.0
            }
        }
        ProjectsRightMode::Rules => {
            if is_en {
                96.0
            } else {
                80.0
            }
        }
        ProjectsRightMode::Categories => {
            if is_en {
                104.0
            } else {
                80.0
            }
        }
    };
    let add_r = rect_f(r.right - pad - add_w, r.top + 8.0, add_w, 24.0);
    match ui.projects_right_mode {
        ProjectsRightMode::Folders => {
            let pick_hov = !ui.has_blocking_modal() && ui.is_hovered(&add_r);
            if privacy_mode {
                draw_secondary_button(
                    rt,
                    fonts,
                    theme,
                    add_r,
                    tr(is_en, "+ 选文件夹…", "+ Pick Folder…"),
                    false,
                );
            } else {
                draw_primary_button(
                    rt,
                    fonts,
                    theme,
                    add_r,
                    tr(is_en, "+ 选文件夹…", "+ Pick Folder…"),
                    pick_hov,
                );
            }
            hits.push(add_r, HitId::FoldersPickNew);

            draw_folders_mode_body(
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

            // Compact Rule Search / Filter button to the left of `+ 添加规则`
            let has_query = !ui.rule_search_query.trim().is_empty();
            let max_search_w = (add_r.left - 8.0 - (mode_r.right + 8.0)).max(0.0);
            if max_search_w >= 54.0 {
                let search_lbl = if has_query && !ui.rule_search_open {
                    let q_short: String = ui.rule_search_query.trim().chars().take(10).collect();
                    if ui.rule_search_query.trim().chars().count() > 10 {
                        format!("{q_short}…")
                    } else {
                        q_short
                    }
                } else {
                    tr(is_en, "筛选", "Filter").to_string()
                };
                let clear_slot = if has_query && !ui.rule_search_open { 16.0 } else { 0.0 };
                let desired_w = (factories.measure_text_width(&search_lbl, &fonts.ui_micro)
                    + 26.0
                    + clear_slot)
                    .clamp(54.0, max_search_w.min(138.0));
                let sr = rect_f(add_r.left - 6.0 - desired_w, r.top + 8.0, desired_w, 24.0);
                let sr_active = ui.rule_search_open || has_query;
                let sr_hov = ui.is_hovered(&sr);
                fill_round_rect(
                    rt,
                    sr,
                    6.0,
                    if sr_active {
                        theme.accent_soft
                    } else if sr_hov {
                        theme.hover
                    } else {
                        theme.surface_subtle
                    },
                );
                stroke_round_rect(
                    rt,
                    sr,
                    6.0,
                    if sr_active {
                        theme.accent.with_alpha(0.55)
                    } else if sr_hov {
                        theme.border
                    } else {
                        theme.grid
                    },
                    0.85,
                );
                let icon_col = if sr_active {
                    theme.accent
                } else if sr_hov {
                    theme.text
                } else {
                    theme.sub
                };
                draw_search_icon(factories, rt, sr.left + 12.0, sr.top + 12.0, icon_col);
                draw_text(
                    rt,
                    &search_lbl,
                    &fonts.ui_micro,
                    rect_f(
                        sr.left + 21.0,
                        sr.top,
                        (sr.right - sr.left - 24.0 - clear_slot).max(24.0),
                        24.0,
                    ),
                    icon_col,
                );
                hits.push(sr, HitId::RuleSearchToggle);
                if has_query && !ui.rule_search_open {
                    let clr_r = rect_f(sr.right - 19.0, sr.top + 2.0, 17.0, 20.0);
                    let clr_hov = ui.is_hovered(&clr_r);
                    draw_text(
                        rt,
                        "×",
                        &fonts.ui_small_center,
                        clr_r,
                        if clr_hov { theme.danger } else { theme.accent },
                    );
                    hits.push(clr_r, HitId::RuleSearchClear);
                }
            }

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
                privacy_mode,
                redactor,
                ui,
                hits,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_folders_mode_body(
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
    FOLDER_CAND_PILL_RECTS.with(|m| m.borrow_mut().clear());
    FOLDER_RULE_PILL_RECTS.with(|m| m.borrow_mut().clear());

    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let pad = 16.0;

    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, r.top + header_h, theme.border);

    // Concise plain-language explanation bar (zero `dir:"..."` code syntax!)
    let intro_y = r.top + header_h + 6.0;
    let intro_h = 22.0;
    let intro_txt = if privacy_mode {
        tr(
            is_en,
            "隐私模式已开启：本机软件库探测与真实路径已隐藏（按 P 解锁管理）",
            "Privacy Mode ON: local library discovery & folder paths hidden (press P to unlock)",
        )
    } else {
        tr(
            is_en,
            "按软件库或上级目录一键批量归类；单个软件可在「今日」随时单独改类覆盖",
            "Batch-classify app libraries or folders in 1 click; individual apps override anytime",
        )
    };
    draw_text(
        rt,
        intro_txt,
        &fonts.ui_micro,
        rect_f(r.left + pad, intro_y, cw - pad * 2.0, intro_h),
        if privacy_mode {
            theme.amber_text
        } else {
            theme.sub
        },
    );

    let list_top = intro_y + intro_h + 4.0;
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, list_top, theme.grid);

    let vp = rect_f(
        r.left + 8.0,
        list_top + 4.0,
        cw - 16.0,
        (r.bottom - list_top - 10.0).max(80.0),
    );
    let view_h = vp.bottom - vp.top;

    let candidates = if privacy_mode {
        Vec::new()
    } else {
        discover_folder_candidates(
            &snapshot.rules,
            &snapshot.app_path_dict,
            &snapshot.app_paths,
            &snapshot.detected_library_dirs,
        )
    };

    // Collect plain folder rules with their original index in `snapshot.rules.rules`
    let mut folder_rules: Vec<(usize, &MatchRule)> = snapshot
        .rules
        .rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule.is_plain_folder_rule())
        .collect();
    // Show newest / recently picked rules first so `+ 选文件夹…` lands right at the top
    folder_rules.reverse();

    let compound_cnt = count_compound_path_rules(&snapshot.rules);
    let games_def = resolve_category(&snapshot.rules, Category::Uncategorized, Some("games_play"));
    let games_short = redactor.category_short_name(&games_def);
    let games_full = redactor.category_name(&games_def);

    // Compute exact scrollable content height
    let sec_hdr_h = 26.0_f32;
    let cand_row_h = 48.0_f32;
    let mut total_h = 4.0_f32;
    if !candidates.is_empty() {
        total_h += sec_hdr_h + (candidates.len() as f32) * cand_row_h + 10.0;
    }
    total_h += sec_hdr_h;

    // Precompute active folder rule presentations & level chips
    let mut active_rows_meta: Vec<(
        usize,
        &MatchRule,
        daydial_core::rules::FolderRulePresentation,
        Vec<(String, String, String)>,
        usize,
        Vec<String>,
        f32,
    )> = Vec::with_capacity(folder_rules.len());

    for (orig_idx, rule) in folder_rules {
        let first_pat = rule.match_path.first().map(String::as_str).unwrap_or("");
        let pres = describe_folder_rule_pattern(first_pat);
        let mut chips: Vec<(String, String, String)> = Vec::new();
        if !privacy_mode {
            if let Some((ref rec_id, ref staged)) = ui.folders_recent_picked {
                if rec_id == &rule.id {
                    chips.extend(staged.iter().cloned());
                }
            }
            for alt in &pres.level_alternatives {
                let key = normalize_win_path_key(&alt.2);
                if !chips
                    .iter()
                    .any(|(_, _, p)| normalize_win_path_key(p) == key)
                {
                    chips.push(alt.clone());
                }
            }
        }
        let (matched_cnt, sample_apps) = if privacy_mode {
            (0, Vec::new())
        } else {
            count_matched_recorded_apps_for_rule(
                rule,
                &snapshot.rules,
                &snapshot.app_path_dict,
                &snapshot.app_paths,
            )
        };
        let rh = if chips.is_empty() { 50.0 } else { 72.0 };
        total_h += rh;
        active_rows_meta.push((orig_idx, rule, pres, chips, matched_cnt, sample_apps, rh));
    }
    if active_rows_meta.is_empty() {
        total_h += 54.0;
    }
    if compound_cnt > 0 {
        total_h += 30.0;
    }
    total_h += 6.0;

    let max_scroll = (total_h - view_h).max(0.0);
    ui.folders_scroll = ui.folders_scroll.clamp(0.0, max_scroll);
    let has_scroll = total_h > view_h + 1.0;
    let sb_pad = if has_scroll { 9.0 } else { 0.0 };
    let row_w = (vp.right - vp.left - sb_pad).max(200.0);
    let compact_row = row_w < 438.0;

    let mouse_in_vp = ui.cat_picker.is_none()
        && ui.proj_picker.is_none()
        && !ui.has_blocking_modal()
        && ui
            .mouse_dip
            .map(|(mx, my)| hit_rect(&vp, mx, my))
            .unwrap_or(false);

    let mut hover_tip: Option<(f32, f32, Vec<TooltipLine>)> = None;

    push_clip(rt, vp);
    let mut cy = vp.top + 2.0 - ui.folders_scroll;

    // ------------------------------------------------------------------------
    // Section 1: Detected Libraries & Multi-App Common Folders (`!privacy_mode`)
    // ------------------------------------------------------------------------
    if !candidates.is_empty() {
        if cy + sec_hdr_h > vp.top && cy < vp.bottom {
            let hdr_txt = if is_en {
                format!("Detected Libraries & Shared Folders ({})", candidates.len())
            } else {
                format!("智能识别的软件库与公共目录（{}）", candidates.len())
            };
            draw_text(
                rt,
                &hdr_txt,
                &fonts.ui_small,
                rect_f(vp.left + 8.0, cy + 3.0, row_w - 16.0, 20.0),
                theme.sub,
            );
        }
        cy += sec_hdr_h;

        for (c_idx, cand) in candidates.iter().enumerate() {
            let ry = cy;
            cy += cand_row_h;
            if ry + cand_row_h <= vp.top + 0.5 || ry >= vp.bottom - 0.5 {
                continue;
            }
            let rr = rect_f(vp.left + 4.0, ry, row_w - 8.0, cand_row_h - 3.0);
            let row_hov = mouse_in_vp && ui.is_hovered(&rr);
            fill_round_rect(
                rt,
                rr,
                6.0,
                if row_hov {
                    theme.hover
                } else {
                    theme.surface_subtle.with_alpha(if theme.is_dark { 0.65 } else { 0.55 })
                },
            );
            let row_vis_for_hit = ry + 4.0 >= vp.top && ry + cand_row_h - 4.0 <= vp.bottom;

            // Right 1-click CTA buttons
            let right_edge = rr.right - 8.0;
            let left_limit = if cand.is_game_library {
                let more_w = if compact_row {
                    24.0
                } else if is_en {
                    58.0
                } else {
                    52.0
                };
                let quick_lbl = if compact_row {
                    if is_en {
                        format!("→ {games_short}")
                    } else {
                        format!("归入「{games_short}」")
                    }
                } else if is_en {
                    format!("1-Click → {games_full}")
                } else {
                    format!("一键归入「{games_full}」")
                };
                let quick_w = (factories.measure_text_width(&quick_lbl, &fonts.ui_micro) + 16.0)
                    .clamp(78.0, if compact_row { 108.0 } else { 156.0 });

                let more_r = rect_f(right_edge - more_w, ry + 11.0, more_w, 23.0);
                let quick_r = rect_f(more_r.left - 4.0 - quick_w, ry + 11.0, quick_w, 23.0);
                let quick_hov = mouse_in_vp && ui.is_hovered(&quick_r);
                let more_hov = mouse_in_vp && ui.is_hovered(&more_r);

                let g_col = theme.palette_color(&games_def.color_key);
                let g_soft = theme.palette_soft(&games_def.color_key);
                let g_fg = theme.palette_text(&games_def.color_key);
                draw_pill_badge(
                    rt,
                    fonts,
                    quick_r,
                    &quick_lbl,
                    if quick_hov {
                        g_col.with_alpha(if theme.is_dark { 0.28 } else { 0.20 })
                    } else {
                        g_soft
                    },
                    g_fg,
                    Some(g_col.with_alpha(if quick_hov { 0.80 } else { 0.50 })),
                );
                draw_pill_badge(
                    rt,
                    fonts,
                    more_r,
                    if compact_row {
                        "▾"
                    } else {
                        tr(is_en, "其他 ▾", "Other ▾")
                    },
                    if more_hov { theme.hover } else { theme.surface },
                    if more_hov { theme.text } else { theme.sub },
                    Some(theme.border),
                );
                FOLDER_CAND_PILL_RECTS.with(|m| {
                    m.borrow_mut().insert(c_idx, more_r);
                });
                if row_vis_for_hit {
                    hits.push(
                        quick_r,
                        HitId::FolderCandidateQuickAssign {
                            pattern: cand.pattern.clone(),
                            friendly_name: cand.title(is_en).to_string(),
                            category_id: "games_play".into(),
                        },
                    );
                    hits.push(
                        more_r,
                        HitId::FolderCandidatePickCat {
                            index: c_idx,
                            pattern: cand.pattern.clone(),
                            friendly_name: cand.title(is_en).to_string(),
                        },
                    );
                }
                quick_r.left - 8.0
            } else {
                let assign_w = if is_en { 78.0 } else { 76.0 };
                let assign_r = rect_f(right_edge - assign_w, ry + 11.0, assign_w, 23.0);
                let assign_hov = mouse_in_vp && ui.is_hovered(&assign_r);
                draw_pill_badge(
                    rt,
                    fonts,
                    assign_r,
                    tr(is_en, "设为分类 ▾", "Assign ▾"),
                    if assign_hov {
                        theme.accent_soft
                    } else {
                        theme.surface
                    },
                    if assign_hov { theme.accent } else { theme.text },
                    Some(if assign_hov {
                        theme.accent.with_alpha(0.55)
                    } else {
                        theme.border
                    }),
                );
                FOLDER_CAND_PILL_RECTS.with(|m| {
                    m.borrow_mut().insert(c_idx, assign_r);
                });
                if row_vis_for_hit {
                    hits.push(
                        assign_r,
                        HitId::FolderCandidatePickCat {
                            index: c_idx,
                            pattern: cand.pattern.clone(),
                            friendly_name: cand.title(is_en).to_string(),
                        },
                    );
                }
                assign_r.left - 8.0
            };

            // Left Icon + Friendly Library Name + Coverage Subtitle
            let icon_col = if cand.is_game_library {
                theme.palette_color(&games_def.color_key)
            } else {
                theme.accent
            };
            draw_folder_icon(factories, rt, rr.left + 14.0, ry + 16.0, 4.8, icon_col);

            let text_x = rr.left + 25.0;
            let text_w = (left_limit - text_x).max(64.0);
            draw_text(
                rt,
                cand.title(is_en),
                &fonts.ui_reg_semi,
                rect_f(text_x, ry + 5.0, text_w, 19.0),
                theme.text,
            );

            let cov_str = if cand.matched_app_count > 0 {
                if is_en {
                    format!("{} · {} recorded apps", cand.path_hint(true), cand.matched_app_count)
                } else {
                    format!("{} · 涵盖 {} 款已记录软件", cand.path_hint(false), cand.matched_app_count)
                }
            } else if is_en {
                format!("{} · Detected on this PC", cand.path_hint(true))
            } else {
                format!("{} · 本机已安装", cand.path_hint(false))
            };
            draw_text(
                rt,
                &cov_str,
                &fonts.ui_micro,
                rect_f(text_x, ry + 24.0, text_w, 17.0),
                theme.muted,
            );

            if row_hov {
                let mut lines = vec![
                    TooltipLine::title(cand.title(is_en)),
                    TooltipLine::mono(cand.path_hint(is_en), Some(theme.text)),
                ];
                if !cand.sample_apps.is_empty() {
                    let apps_line = if is_en {
                        format!("Recorded apps: {}", cand.sample_apps.join(", "))
                    } else {
                        format!("已记录软件：{}", cand.sample_apps.join("、"))
                    };
                    lines.push(TooltipLine::muted(apps_line));
                }
                hover_tip = Some(((rr.left + left_limit) * 0.5, rr.top - 4.0, lines));
            }
        }
        cy += 8.0;
    }

    // ------------------------------------------------------------------------
    // Section 2: Active Folder Rules (`已生效的目录归类`)
    // ------------------------------------------------------------------------
    if cy + sec_hdr_h > vp.top && cy < vp.bottom {
        let hdr_txt = if is_en {
            format!("Active Folder Rules ({})", active_rows_meta.len())
        } else {
            format!("已生效的目录归类（{}）", active_rows_meta.len())
        };
        draw_text(
            rt,
            &hdr_txt,
            &fonts.ui_small,
            rect_f(vp.left + 8.0, cy + 3.0, row_w - 16.0, 20.0),
            theme.sub,
        );
    }
    cy += sec_hdr_h;

    if active_rows_meta.is_empty() {
        if cy + 50.0 > vp.top && cy < vp.bottom {
            let empty_msg = if privacy_mode {
                tr(
                    is_en,
                    "当前暂无已生效的目录归类（按 P 解锁后可浏览或一键归类软件库）",
                    "No active folder rules yet (press P to unlock & map folders)",
                )
            } else {
                tr(
                    is_en,
                    "点击上方识别到的软件库一键归类，或点右上角「+ 选文件夹…」选择任意目录",
                    "Click a detected library above for 1-click setup, or click '+ Pick Folder…'",
                )
            };
            draw_text(
                rt,
                empty_msg,
                &fonts.ui_small_center,
                rect_f(vp.left + 12.0, cy + 8.0, row_w - 24.0, 36.0),
                theme.muted,
            );
        }
        cy += 54.0;
    } else {
        for (orig_idx, rule, pres, chips, matched_cnt, sample_apps, rh) in &active_rows_meta {
            let ry = cy;
            cy += *rh;
            if ry + *rh <= vp.top + 0.5 || ry >= vp.bottom - 0.5 {
                continue;
            }
            let rr = rect_f(vp.left + 4.0, ry, row_w - 8.0, *rh - 2.0);
            let row_hov = mouse_in_vp && ui.is_hovered(&rr);
            if row_hov {
                fill_round_rect(rt, rr, 6.0, theme.hover);
            }
            if ry + *rh < vp.bottom - 1.0 {
                draw_h_divider(rt, rr.left + 4.0, rr.right - 4.0, ry + *rh - 1.0, theme.grid);
            }
            let row_vis_for_hit = ry + 4.0 >= vp.top && ry + *rh - 4.0 <= vp.bottom;

            let rdef = resolve_category(
                &snapshot.rules,
                rule.assign_category,
                rule.category_id.as_deref(),
            );
            let cat_col = theme.palette_color(&rdef.color_key);
            let cat_soft = theme.palette_soft(&rdef.color_key);
            let cat_fg = theme.palette_text(&rdef.color_key);

            // Right controls: `[分类 ▾]` + `[分心]` + `[删除]`
            let del_w = if is_en { 36.0 } else { 34.0 };
            let dist_w = if is_en { 52.0 } else { 40.0 };
            let cat_w = if compact_row { 78.0 } else { 92.0 };
            let ctrl_y = ry + 12.0;

            let del_r = rect_f(rr.right - 6.0 - del_w, ctrl_y, del_w, 22.0);
            let dist_r = rect_f(del_r.left - 4.0 - dist_w, ctrl_y, dist_w, 22.0);
            let cat_r = rect_f(dist_r.left - 5.0 - cat_w, ctrl_y, cat_w, 22.0);

            FOLDER_RULE_PILL_RECTS.with(|m| {
                m.borrow_mut().insert(*orig_idx, cat_r);
            });
            // Keep open CategoryPicker anchored cleanly to this row after `+ 选文件夹…`
            if let Some(ref mut active_picker) = ui.cat_picker {
                if let CategoryPickerTarget::Rule(ref target_rid) = active_picker.target {
                    if target_rid == &rule.id {
                        active_picker.anchor = cat_r;
                    }
                }
            }

            let cat_lbl = if compact_row {
                format!("{} ▾", redactor.category_short_name(&rdef))
            } else {
                format!("{} ▾", redactor.category_name(&rdef))
            };
            let cat_hov = mouse_in_vp && ui.is_hovered(&cat_r);
            draw_pill_badge(
                rt,
                fonts,
                cat_r,
                &cat_lbl,
                cat_soft,
                cat_fg,
                Some(cat_col.with_alpha(if cat_hov { 0.80 } else { 0.45 })),
            );

            let is_dist = rule_effective_distraction(&snapshot.rules, rule);
            let dist_hov = mouse_in_vp && ui.is_hovered(&dist_r);
            draw_pill_badge(
                rt,
                fonts,
                dist_r,
                tr(is_en, "分心", "Distract"),
                if is_dist {
                    theme.danger_soft
                } else if dist_hov {
                    theme.surface
                } else {
                    theme.surface_subtle
                },
                if is_dist {
                    theme.danger
                } else if dist_hov {
                    theme.text
                } else {
                    theme.muted
                },
                if is_dist {
                    Some(theme.danger.with_alpha(0.55))
                } else if dist_hov {
                    Some(theme.border)
                } else {
                    None
                },
            );

            let del_hov = mouse_in_vp && ui.is_hovered(&del_r);
            if del_hov {
                fill_round_rect(rt, del_r, 4.5, theme.danger_soft);
            }
            draw_text(
                rt,
                tr(is_en, "删除", "Del"),
                &fonts.ui_micro_center,
                del_r,
                if del_hov { theme.danger } else { theme.muted },
            );

            if row_vis_for_hit {
                hits.push(cat_r, HitId::FolderRuleCycleCat(*orig_idx));
                hits.push(dist_r, HitId::RuleToggleDistraction(*orig_idx));
                hits.push(del_r, HitId::RuleDelete(*orig_idx));
            }

            // Left: Folder icon + Friendly Name + Path / Matched App Count (masked in `P` mode!)
            draw_folder_icon(factories, rt, rr.left + 13.0, ry + 17.0, 4.7, cat_col);
            let text_x = rr.left + 24.0;
            let text_w = (cat_r.left - 8.0 - text_x).max(60.0);

            let title_disp = if privacy_mode {
                format!("{} {}", tr(is_en, "目录", "Folder"), redactor.path(""))
            } else {
                pres.title(is_en).to_string()
            };
            draw_text(
                rt,
                &title_disp,
                &fonts.ui_reg_semi,
                rect_f(text_x, ry + 5.0, text_w, 19.0),
                theme.text,
            );

            let sub_disp = if privacy_mode {
                tr(
                    is_en,
                    "已开启隐私保护 · 路径与匹配软件已隐藏",
                    "Privacy ON · path & matched apps hidden",
                )
                .to_string()
            } else {
                let path_abbr = abbreviate_win_path_for_row(pres.subtitle(is_en));
                if *matched_cnt > 0 {
                    if is_en {
                        format!("{path_abbr} · {matched_cnt} apps matched")
                    } else {
                        format!("{path_abbr} · 已匹配 {matched_cnt} 款软件")
                    }
                } else {
                    path_abbr
                }
            };
            draw_text(
                rt,
                &sub_disp,
                &fonts.ui_micro,
                rect_f(text_x, ry + 25.0, text_w, 17.0),
                theme.muted,
            );

            // Optional Level-Adjust Chips (`!privacy_mode`)
            if !chips.is_empty() {
                let mut chip_x = text_x;
                let chip_y = ry + 45.0;
                let max_chip_x = rr.right - 8.0;
                for (cz, ce, target_pat) in chips.iter().take(2) {
                    let clbl = if is_en { ce.as_str() } else { cz.as_str() };
                    let cw_chip = (factories.measure_text_width(clbl, &fonts.ui_micro) + 14.0)
                        .clamp(54.0, (max_chip_x - chip_x).max(54.0));
                    if chip_x + cw_chip > max_chip_x {
                        break;
                    }
                    let cr = rect_f(chip_x, chip_y, cw_chip, 19.0);
                    let ch_hov = mouse_in_vp && ui.is_hovered(&cr);
                    draw_pill_badge(
                        rt,
                        fonts,
                        cr,
                        clbl,
                        if ch_hov {
                            theme.accent_soft
                        } else {
                            theme.surface_subtle
                        },
                        if ch_hov { theme.accent } else { theme.sub },
                        Some(if ch_hov {
                            theme.accent.with_alpha(0.55)
                        } else {
                            theme.border
                        }),
                    );
                    if row_vis_for_hit {
                        hits.push(
                            cr,
                            HitId::FolderRuleSetPattern {
                                rule_id: rule.id.clone(),
                                new_pattern: target_pat.clone(),
                            },
                        );
                    }
                    chip_x += cw_chip + 5.0;
                }
            }

            if row_hov && !privacy_mode {
                let mut lines = vec![
                    TooltipLine::title(pres.title(is_en)),
                    TooltipLine::mono(pres.subtitle(is_en), Some(theme.text)),
                ];
                if !sample_apps.is_empty() {
                    let apps_line = if is_en {
                        format!("Matched apps: {}", sample_apps.join(", "))
                    } else {
                        format!("已匹配记录软件：{}", sample_apps.join("、"))
                    };
                    lines.push(TooltipLine::muted(apps_line));
                }
                hover_tip = Some(((rr.left + cat_r.left) * 0.5, rr.top - 4.0, lines));
            }
        }
    }

    // Subtle link to `规则列表` when compound multi-axis path rules exist
    if compound_cnt > 0 {
        let lr = rect_f(vp.left + 4.0, cy + 3.0, row_w - 8.0, 24.0);
        if cy + 28.0 > vp.top && cy < vp.bottom {
            let l_hov = mouse_in_vp && ui.is_hovered(&lr);
            if l_hov {
                fill_round_rect(rt, lr, 5.0, theme.hover);
            }
            let link_txt = if is_en {
                format!("+{compound_cnt} compound path+app rules in Rules tab ›")
            } else {
                format!("另有 {compound_cnt} 条复合路径条件（限定特定进程）位于「规则列表」 ›")
            };
            draw_text(
                rt,
                &link_txt,
                &fonts.ui_micro,
                rect_f(lr.left + 8.0, lr.top, row_w - 20.0, 24.0),
                if l_hov { theme.accent } else { theme.muted },
            );
            if lr.top >= vp.top && lr.bottom <= vp.bottom {
                hits.push(lr, HitId::ProjectsRightMode(ProjectsRightMode::Rules));
            }
        }
    }

    pop_clip(rt);

    if has_scroll {
        draw_scrollbar(
            rt,
            rect_f(vp.right - 5.0, vp.top, 5.0, view_h),
            total_h,
            view_h,
            ui.folders_scroll,
            theme,
        );
    }

    if ui.cat_picker.is_none() && ui.proj_picker.is_none() && !ui.has_blocking_modal() {
        if let Some((ax, ay, lines)) = hover_tip {
            draw_tooltip_card_measured(factories, rt, fonts, theme, ax, ay, r, &lines);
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
    let all_act = !ui.rule_custom_only
        && !ui.rule_distraction_only
        && ui.rule_cat_filter.is_none()
        && ui.rule_cat_id_filter.is_none();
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

    // "仅自定义 / Custom" chip — instant 1-click isolation of user rules from built-in defaults
    let cust_w = if is_en { 56.0 } else { 58.0 };
    if cx + cust_w <= max_cx {
        let cust_r = rect_f(cx, chip_y, cust_w, 20.0);
        let cust_act = ui.rule_custom_only;
        let cust_hov = ui.is_hovered(&cust_r);
        draw_pill_badge(
            rt,
            fonts,
            cust_r,
            tr(is_en, "仅自定义", "Custom"),
            if cust_act {
                theme.accent_soft
            } else if cust_hov {
                theme.hover
            } else {
                theme.surface_subtle
            },
            if cust_act {
                theme.accent
            } else if cust_hov {
                theme.text
            } else {
                theme.sub
            },
            if cust_act {
                Some(theme.accent.with_alpha(0.55))
            } else if cust_hov {
                Some(theme.border)
            } else {
                None
            },
        );
        hits.push(cust_r, HitId::RuleFilterCustomOnly);
        cx = cust_r.right + 4.0;
    }

    // Visible built-in (excluding uncategorized & hidden) + all user custom categories
    for def in cats.iter().filter(|c| {
        c.id != "uncategorized"
            && (!c.hidden
                || ui
                    .rule_cat_id_filter
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&c.id)))
    }) {
        let chip_text = if privacy_mode {
            let masked = redactor.category_name(def);
            if masked == def.display_name(is_en) {
                def.display_short_name(is_en).to_string()
            } else {
                masked
            }
        } else {
            def.display_short_name(is_en).to_string()
        };
        let w_chip = (factories.measure_text_width(&chip_text, &fonts.ui_micro) + 14.0).clamp(36.0, 74.0);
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
        draw_pill_badge(rt, fonts, cr, &chip_text, bg, fg, border);
        hits.push(cr, HitId::RuleFilterCatId(Some(def.id.clone())));
        cx += w_chip + 4.0;
    }

    let mut cur_y = chip_y + 26.0;
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, cur_y, theme.border);
    cur_y += 1.0;

    // Collapsible Inline Rule Search Bar (IME-compatible native Win32 EDIT)
    ui.rule_search_edit_rect = None;
    if ui.rule_search_open {
        let sbar = rect_f(r.left + 12.0, cur_y + 5.0, cw - 24.0, 24.0);
        fill_round_rect(rt, sbar, 5.5, theme.surface);
        stroke_round_rect(rt, sbar, 5.5, theme.accent.with_alpha(0.55), 1.0);
        draw_search_icon(factories, rt, sbar.left + 13.0, sbar.top + 12.0, theme.accent);
        let clr_r = rect_f(sbar.right - 24.0, sbar.top + 2.0, 20.0, 20.0);
        let clr_hov = ui.is_hovered(&clr_r);
        if clr_hov {
            fill_round_rect(rt, clr_r, 4.0, theme.hover);
        }
        draw_text(
            rt,
            "×",
            &fonts.ui_small_center,
            clr_r,
            if clr_hov { theme.text } else { theme.muted },
        );
        hits.push(clr_r, HitId::RuleSearchClear);
        ui.rule_search_edit_rect = Some(rect_f(
            sbar.left + 25.0,
            sbar.top + 2.0,
            (clr_r.left - 4.0 - (sbar.left + 25.0)).max(40.0),
            20.0,
        ));
        let s_disp = if ui.rule_search_query.trim().is_empty() {
            tr(
                is_en,
                "筛选规则：进程名 / 域名 / 分类 / 项目…",
                "Filter rules by app, domain, category, project…",
            )
        } else {
            ui.rule_search_query.as_str()
        };
        draw_text(
            rt,
            s_disp,
            &fonts.ui_small,
            rect_f(
                sbar.left + 26.0,
                sbar.top,
                (clr_r.left - 6.0 - (sbar.left + 26.0)).max(40.0),
                24.0,
            ),
            if ui.rule_search_query.trim().is_empty() {
                theme.muted
            } else {
                theme.text
            },
        );
        cur_y += 33.0;
    }

    // Collapsible Inline Rule Editor Drawer (strictly 84px height, with [目录…] & folder chips)
    let mut drawer_hover_tip: Option<(f32, f32, Vec<TooltipLine>)> = None;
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
        let compact_folder_btn = cw < 470.0;
        let folder_btn_w = if compact_folder_btn {
            28.0
        } else if is_en {
            66.0
        } else {
            56.0
        };
        let dist_r = rect_f(dr.right - 10.0 - dist_w, r1_y, dist_w, 24.0);
        let cat_r = rect_f(dist_r.left - 5.0 - cat_w, r1_y, cat_w, 24.0);
        let folder_r = rect_f(cat_r.left - 5.0 - folder_btn_w, r1_y, folder_btn_w, 24.0);
        let input_x = dr.left + 12.0 + m_lbl_w + 2.0;
        let input_w = (folder_r.left - 6.0 - input_x).max(84.0);
        let input_r = rect_f(input_x, r1_y, input_w, 24.0);

        fill_round_rect(rt, input_r, 5.0, theme.surface);
        stroke_round_rect(rt, input_r, 5.0, theme.accent.with_alpha(0.5), 1.0);
        // Inset native EDIT strictly inside the D2D rounded border while preserving full CJK line height.
        ui.rule_editor_edit_rect = Some(rect_f(
            input_r.left + 6.0,
            input_r.top + 2.0,
            (input_w - 12.0).max(40.0),
            20.0,
        ));

        let pat_disp = if ui.rule_editor_pattern.trim().is_empty() {
            tr(
                is_en,
                "进程 / 域名 / dir:目录 / 关键词",
                "App.exe / domain / dir:folder / keyword",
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

        // Compact `[目录…]` / `[Folder…]` native folder picker button (collapses to icon on narrow width)
        let folder_hov = !ui.has_blocking_modal() && ui.is_hovered(&folder_r);
        fill_round_rect(
            rt,
            folder_r,
            5.0,
            if privacy_mode {
                theme.surface_subtle
            } else if folder_hov {
                theme.hover
            } else {
                theme.surface
            },
        );
        stroke_round_rect(rt, folder_r, 5.0, theme.border, 1.0);
        let folder_col = if privacy_mode {
            theme.muted
        } else if folder_hov {
            theme.accent
        } else {
            theme.sub
        };
        if compact_folder_btn {
            draw_folder_icon(
                factories,
                rt,
                (folder_r.left + folder_r.right) * 0.5,
                r1_y + 12.0,
                4.8,
                folder_col,
            );
        } else {
            draw_folder_icon(
                factories,
                rt,
                folder_r.left + 11.0,
                r1_y + 12.0,
                4.3,
                folder_col,
            );
            draw_text(
                rt,
                tr(is_en, "目录…", "Folder…"),
                &fonts.ui_micro,
                rect_f(folder_r.left + 19.0, r1_y, folder_btn_w - 21.0, 24.0),
                if privacy_mode {
                    theme.muted
                } else if folder_hov {
                    theme.text
                } else {
                    theme.sub
                },
            );
        }
        if folder_hov {
            drawer_hover_tip = Some((
                (folder_r.left + folder_r.right) * 0.5,
                folder_r.top - 4.0,
                vec![TooltipLine::title(if privacy_mode {
                    tr(
                        is_en,
                        "隐私模式下已禁用目录浏览（按 P 解锁）",
                        "Folder picker locked in Privacy Mode (press P)",
                    )
                } else {
                    tr(
                        is_en,
                        "选择本地目录并追加 dir:\"…\" 条件",
                        "Pick a local folder to append dir:\"…\"",
                    )
                })],
            ));
        }
        hits.push(folder_r, HitId::RuleEditorPickFolder);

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
            &format!("{} ▾", redactor.category_name(&edef)),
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

        let hint_x = proj_pill_r.right + 8.0;
        let hint_w = cancel_r.left - 8.0 - hint_x;
        let folder_chips = if privacy_mode {
            Vec::new()
        } else {
            collect_observed_folder_chips(
                snapshot,
                &ui.rule_editor_pattern,
                &ui.rule_editor_folder_suggestions,
                2,
            )
        };
        if !folder_chips.is_empty() && hint_w >= 86.0 {
            let mut chip_x = hint_x;
            let chip_max_r = cancel_r.left - 6.0;
            for (short_lbl, tok, full_dir) in folder_chips {
                let chip_txt = format!("+ {short_lbl}");
                let cw_need = (factories.measure_text_width(&chip_txt, &fonts.ui_micro) + 25.0)
                    .clamp(56.0, 134.0);
                if chip_x + cw_need > chip_max_r {
                    break;
                }
                let chip_r = rect_f(chip_x, r2_y + 2.0, cw_need, 21.0);
                let chip_hov = !ui.has_blocking_modal() && ui.is_hovered(&chip_r);
                fill_round_rect(
                    rt,
                    chip_r,
                    5.0,
                    if chip_hov {
                        theme.accent_soft
                    } else {
                        theme.surface
                    },
                );
                stroke_round_rect(
                    rt,
                    chip_r,
                    5.0,
                    if chip_hov {
                        theme.accent.with_alpha(0.55)
                    } else {
                        theme.border
                    },
                    1.0,
                );
                draw_folder_icon(
                    factories,
                    rt,
                    chip_r.left + 10.0,
                    chip_r.top + 10.5,
                    3.6,
                    if chip_hov { theme.accent } else { theme.muted },
                );
                draw_text(
                    rt,
                    &chip_txt,
                    &fonts.ui_micro,
                    rect_f(chip_r.left + 18.0, chip_r.top, cw_need - 22.0, 21.0),
                    if chip_hov { theme.accent } else { theme.sub },
                );
                if chip_hov {
                    drawer_hover_tip = Some((
                        (chip_r.left + chip_r.right) * 0.5,
                        chip_r.top - 4.0,
                        vec![
                            TooltipLine::title(tr(
                                is_en,
                                "点击填入已观测目录",
                                "Click to append observed folder",
                            )),
                            TooltipLine::mono(full_dir, Some(theme.text)),
                        ],
                    ));
                }
                hits.push(chip_r, HitId::RuleEditorAppendSuggestion(tok));
                chip_x += cw_need + 5.0;
            }
        } else if hint_w >= 80.0 {
            draw_text(
                rt,
                if hint_w >= 210.0 {
                    tr(
                        is_en,
                        "支持 .exe / 域名 / dir:目录 / re:正则 / !排除",
                        "Supports .exe / domain / dir: / re:regex / !excl",
                    )
                } else {
                    tr(
                        is_en,
                        ".exe / 域名 / dir: / !排除",
                        ".exe / domain / dir: / !excl",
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
    let col_act = 64.0;
    let col_dist = 70.0;
    let col_proj = if table_w < 470.0 { 64.0 } else { 84.0 };
    let col_cat = if table_w < 470.0 { 84.0 } else { 102.0 };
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
        rect_f(x_pat + 18.0, cur_y, (col_pat - 18.0).max(60.0), th_h),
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

    // Filter & Group Rules: custom rules at top, followed by a collapsible Built-in Defaults section
    let search_q = ui.rule_search_query.trim().to_lowercase();
    let mut custom_rules: Vec<(usize, &MatchRule)> = Vec::new();
    let mut builtin_rules: Vec<(usize, &MatchRule)> = Vec::new();
    for (orig_idx, rule) in snapshot.rules.rules.iter().enumerate() {
        if ui.rule_custom_only && rule.builtin {
            continue;
        }
        if ui.rule_distraction_only && !rule_effective_distraction(&snapshot.rules, rule) {
            continue;
        }
        if let Some(ref cid) = ui.rule_cat_id_filter {
            let resolved = resolve_category(
                &snapshot.rules,
                rule.assign_category,
                rule.category_id.as_deref(),
            );
            if !resolved.id.eq_ignore_ascii_case(cid) {
                continue;
            }
        } else if let Some(c) = ui.rule_cat_filter {
            if rule.assign_category != c {
                continue;
            }
        }
        if !search_q.is_empty()
            && !rule_matches_search_query(
                rule,
                &snapshot.rules,
                &search_q,
                privacy_mode,
                is_en,
                redactor,
            )
        {
            continue;
        }
        if rule.builtin {
            builtin_rules.push((orig_idx, rule));
        } else {
            custom_rules.push((orig_idx, rule));
        }
    }
    custom_rules.sort_by(|a, b| {
        b.1.priority
            .cmp(&a.1.priority)
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    builtin_rules.sort_by(|a, b| {
        is_builtin_rule_modified_from_factory(b.1)
            .cmp(&is_builtin_rule_modified_from_factory(a.1))
            .then_with(|| b.1.priority.cmp(&a.1.priority))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });

    enum RuleListItem<'a> {
        Rule {
            orig_idx: usize,
            rule: &'a MatchRule,
        },
        BuiltinHeader {
            total_builtin: usize,
            enabled_builtin: usize,
            collapsed: bool,
        },
    }

    let mut display_items: Vec<RuleListItem<'_>> =
        Vec::with_capacity(custom_rules.len() + builtin_rules.len() + 1);
    for (orig_idx, rule) in custom_rules {
        display_items.push(RuleListItem::Rule { orig_idx, rule });
    }
    if !builtin_rules.is_empty() {
        let enabled_builtin = builtin_rules.iter().filter(|(_, r)| r.enabled).count();
        let collapsed = ui.builtin_rules_collapsed && search_q.is_empty();
        display_items.push(RuleListItem::BuiltinHeader {
            total_builtin: builtin_rules.len(),
            enabled_builtin,
            collapsed,
        });
        if !collapsed {
            for (orig_idx, rule) in builtin_rules {
                display_items.push(RuleListItem::Rule { orig_idx, rule });
            }
        }
    }

    let content_h = display_items.len() as f32 * row_h;
    let max_scroll = (content_h - view_h).max(0.0);
    ui.rules_scroll = ui.rules_scroll.clamp(0.0, max_scroll);

    let mouse_in_vp = ui
        .mouse_dip
        .map(|(mx, my)| hit_rect(&vp, mx, my))
        .unwrap_or(false);

    let mut rule_hover_tip: Option<(f32, f32, Vec<TooltipLine>)> = drawer_hover_tip;

    if display_items.is_empty() {
        draw_text(
            rt,
            if !search_q.is_empty() {
                tr(is_en, "没有匹配当前搜索关键词的规则", "No rules match your filter")
            } else if ui.rule_custom_only {
                tr(
                    is_en,
                    "还没有自定义规则，点击右上角「+ 添加规则」创建",
                    "No custom rules yet — click \"+ Add Rule\" above to create one",
                )
            } else {
                tr(is_en, "当前筛选条件下暂无规则", "No rules match the current filter")
            },
            &fonts.ui_small_center,
            vp,
            theme.muted,
        );
    } else {
        push_clip(rt, vp);
        for (vis_idx, item) in display_items.iter().enumerate() {
            let ry = vp.top + vis_idx as f32 * row_h - ui.rules_scroll;
            if ry + row_h <= vp.top + 0.5 || ry >= vp.bottom - 0.5 {
                continue;
            }
            let rr = rect_f(vp.left, ry, vp.right - vp.left - 8.0, row_h - 1.0);
            let row_visible_for_hit = ry + 4.0 >= vp.top && ry + row_h - 4.0 <= vp.bottom;

            let (orig_idx, rule) = match item {
                RuleListItem::BuiltinHeader {
                    total_builtin,
                    enabled_builtin,
                    collapsed,
                } => {
                    let bar = rect_f(rr.left + 2.0, ry + 5.0, (rr.right - rr.left - 4.0).max(80.0), row_h - 10.0);
                    let bar_h = bar.bottom - bar.top;
                    let clr_lbl = if ui.clear_builtin_rules_armed {
                        tr(is_en, "确认清空？", "Confirm Clear?")
                    } else {
                        tr(is_en, "清空内置", "Clear All")
                    };
                    let clr_w = (factories.measure_text_width(clr_lbl, &fonts.ui_micro) + 14.0)
                        .clamp(56.0, 96.0);
                    let clr_r = rect_f(bar.right - 6.0 - clr_w, bar.top + (bar_h - 19.0) * 0.5, clr_w, 19.0);

                    let next_enable = *enabled_builtin == 0;
                    let tog_lbl = if next_enable {
                        tr(is_en, "全部启用", "Enable All")
                    } else {
                        tr(is_en, "全部停用", "Disable All")
                    };
                    let tog_w = (factories.measure_text_width(tog_lbl, &fonts.ui_micro) + 14.0)
                        .clamp(56.0, 82.0);
                    let tog_r = rect_f(clr_r.left - 4.0 - tog_w, clr_r.top, tog_w, 19.0);

                    let clr_hov = mouse_in_vp && ui.is_hovered(&clr_r);
                    let tog_hov = mouse_in_vp && ui.is_hovered(&tog_r);
                    let bar_hov = mouse_in_vp && ui.is_hovered(&bar) && !clr_hov && !tog_hov;
                    fill_round_rect(
                        rt,
                        bar,
                        6.0,
                        if bar_hov {
                            theme.hover
                        } else {
                            theme.surface_subtle.with_alpha(0.72)
                        },
                    );
                    let arrow = if *collapsed { "▸" } else { "▾" };
                    let count_str = if enabled_builtin < total_builtin {
                        if is_en {
                            format!("{enabled_builtin}/{total_builtin} on")
                        } else {
                            format!("启用 {enabled_builtin}/{total_builtin}")
                        }
                    } else if is_en {
                        format!("{total_builtin}")
                    } else {
                        format!("{total_builtin} 条")
                    };
                    let title = if is_en {
                        format!("{arrow} Built-in Defaults ({count_str})")
                    } else {
                        format!("{arrow} 内置默认规则（{count_str}）")
                    };
                    draw_text(
                        rt,
                        &title,
                        &fonts.ui_small,
                        rect_f(bar.left + 10.0, bar.top, (tog_r.left - 8.0 - (bar.left + 10.0)).max(64.0), bar_h),
                        if bar_hov { theme.text } else { theme.sub },
                    );
                    if tog_hov {
                        fill_round_rect(rt, tog_r, 4.5, theme.hover);
                        stroke_round_rect(rt, tog_r, 4.5, theme.border, 0.75);
                    }
                    draw_text(
                        rt,
                        tog_lbl,
                        &fonts.ui_micro_center,
                        tog_r,
                        if tog_hov { theme.text } else { theme.sub },
                    );
                    if ui.clear_builtin_rules_armed {
                        fill_round_rect(rt, clr_r, 4.5, theme.danger_soft);
                        stroke_round_rect(rt, clr_r, 4.5, theme.danger.with_alpha(0.60), 0.8);
                    } else if clr_hov {
                        fill_round_rect(rt, clr_r, 4.5, theme.danger_soft);
                    }
                    draw_text(
                        rt,
                        clr_lbl,
                        &fonts.ui_micro_center,
                        clr_r,
                        if ui.clear_builtin_rules_armed || clr_hov {
                            theme.danger
                        } else {
                            theme.muted
                        },
                    );
                    if row_visible_for_hit {
                        hits.push(bar, HitId::RuleToggleBuiltinGroup);
                        hits.push(tog_r, HitId::RuleToggleAllBuiltinsEnabled(next_enable));
                        hits.push(clr_r, HitId::RuleClearAllBuiltins);
                    }
                    continue;
                }
                RuleListItem::Rule { orig_idx, rule } => (*orig_idx, *rule),
            };

            let is_hov = mouse_in_vp && ui.is_hovered(&rr);
            if is_hov {
                fill_round_rect(rt, rr, 5.0, theme.hover);
            }
            // Omit trailing hairline on the bottommost complete row touching the footer boundary
            if ry + row_h < vp.bottom - 1.0 {
                draw_h_divider(rt, rr.left + 4.0, rr.right - 4.0, ry + row_h - 1.0, theme.grid);
            }

            let text_y = ry + (row_h - 22.0) * 0.5;
            let pill_y = ry + (row_h - 21.0) * 0.5;

            // Col 1a: Per-rule Enable/Disable status dot (1-click toggle for custom OR built-in)
            let en_hit = rect_f(x_pat - 2.0, ry + (row_h - 20.0) * 0.5, 18.0, 20.0);
            let en_hov = mouse_in_vp && ui.is_hovered(&en_hit);
            let dot_cx = x_pat + 6.0;
            let dot_cy = ry + row_h * 0.5;
            if rule.enabled {
                if en_hov {
                    stroke_circle(rt, dot_cx, dot_cy, 6.5, theme.accent.with_alpha(0.45), 1.2);
                }
                fill_circle(rt, dot_cx, dot_cy, 4.2, theme.accent);
            } else {
                if en_hov {
                    fill_circle(rt, dot_cx, dot_cy, 4.5, theme.muted.with_alpha(0.28));
                }
                stroke_circle(rt, dot_cx, dot_cy, 4.2, theme.muted, 1.3);
            }
            if en_hov {
                rule_hover_tip = Some((
                    dot_cx,
                    ry - 6.0,
                    vec![TooltipLine::title(if rule.enabled {
                        tr(is_en, "已启用 · 点击停用此规则", "Active · Click to disable")
                    } else {
                        tr(is_en, "已停用 · 点击重新启用", "Disabled · Click to re-enable")
                    })],
                ));
            }
            if row_visible_for_hit {
                hits.push(en_hit, HitId::RuleToggleEnabled(orig_idx));
            }

            // Col 1b: Pattern + quiet status tag (`已禁用` or `自定义`) — clickable to edit
            let show_disabled_tag = !rule.enabled;
            let show_custom_tag = rule.enabled && !rule.builtin && col_pat >= 156.0;
            let tag_reserve = if show_disabled_tag || show_custom_tag {
                44.0
            } else {
                6.0
            };
            let pat_x = x_pat + 17.0;
            let pat_avail_w = (col_pat - 17.0).max(50.0);
            let has_path = rule.has_path_clause();
            let icon_pad = if has_path { 15.0 } else { 0.0 };
            let pat_text_w = (pat_avail_w - tag_reserve - icon_pad - 2.0).max(40.0);
            let pat_txt = format_rule_pattern_lang(rule, privacy_mode, is_en, redactor);
            let pat_hit = rect_f(pat_x, ry + 4.0, (pat_avail_w - 4.0).max(40.0), row_h - 8.0);
            let pat_hov = mouse_in_vp && ui.is_hovered(&pat_hit);
            if has_path {
                draw_folder_icon(
                    factories,
                    rt,
                    pat_x + 5.5,
                    ry + row_h * 0.5,
                    4.4,
                    if !rule.enabled {
                        theme.muted
                    } else if privacy_mode {
                        theme.amber_text
                    } else {
                        theme.accent
                    },
                );
            }
            draw_text(
                rt,
                &pat_txt,
                &fonts.mono_small,
                rect_f(pat_x + icon_pad, text_y, pat_text_w, 22.0),
                if rule.enabled { theme.text } else { theme.muted },
            );
            if pat_hov {
                let target_count = rule.match_app.len()
                    + rule.match_domain.len()
                    + rule.match_title_contains.len()
                    + rule.match_path.len();
                let has_excl = !rule.exclude_app.is_empty()
                    || !rule.exclude_domain.is_empty()
                    || !rule.exclude_title_contains.is_empty()
                    || !rule.exclude_path.is_empty();
                let clipped = factories.measure_text_width(&pat_txt, &fonts.mono_small)
                    > pat_text_w - 2.0;
                if has_path || target_count > 1 || has_excl || clipped {
                    let (mx, _) = ui.mouse_dip.unwrap_or((pat_x + pat_text_w * 0.5, ry));
                    let lines = build_rule_pattern_tooltip(
                        rule,
                        privacy_mode,
                        is_en,
                        theme,
                        redactor,
                    );
                    rule_hover_tip = Some((mx, ry - 6.0, lines));
                }
            }
            if show_disabled_tag {
                draw_text(
                    rt,
                    tr(is_en, "已禁用", "Off"),
                    &fonts.ui_micro_right,
                    rect_f(x_pat + col_pat - 44.0, text_y, 38.0, 22.0),
                    theme.muted,
                );
            } else if show_custom_tag {
                draw_text(
                    rt,
                    tr(is_en, "自定义", "Custom"),
                    &fonts.ui_micro_right,
                    rect_f(x_pat + col_pat - 44.0, text_y, 38.0, 22.0),
                    theme.muted,
                );
            }
            if row_visible_for_hit {
                hits.push(pat_hit, HitId::Custom(HIT_RULE_ROW_EDIT, orig_idx));
            }

            // Col 2: Clickable Category Pill (opens Floating Category Picker Popover!)
            let rdef = resolve_category(
                &snapshot.rules,
                rule.assign_category,
                rule.category_id.as_deref(),
            );
            let cat_col = theme.palette_color(&rdef.color_key);
            let cat_soft = theme.palette_soft(&rdef.color_key);
            let cat_fg = if rule.enabled {
                theme.palette_text(&rdef.color_key)
            } else {
                theme.muted
            };
            let cat_disp = if privacy_mode {
                redactor.category_name(&rdef)
            } else if col_cat < 96.0 {
                rdef.display_short_name(is_en).to_string()
            } else {
                rdef.display_name(is_en).to_string()
            };
            let cat_lbl = format!("{cat_disp} ▾");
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
                if !rule.enabled {
                    theme.surface_subtle
                } else if cat_hov || is_picker_open {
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
                    m.borrow_mut().insert(orig_idx, cat_r);
                });
                hits.push(cat_r, HitId::RuleCycleCat(orig_idx));
            }

            // Col 3: Assigned Project (strictly redacted in Privacy Mode!)
            let (proj_txt, proj_col) = match rule.assign_project.as_deref() {
                Some(p) if !p.is_empty() => (
                    redactor.project(p),
                    if !rule.enabled {
                        theme.muted
                    } else if privacy_mode {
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

            // Col 4: Distraction Pill ONLY when active (quiet `+ 分心` on hover when inactive)
            let is_dist = rule_effective_distraction(&snapshot.rules, rule);
            let dist_r = rect_f(x_dist, pill_y, col_dist - 8.0, 21.0);
            let dist_hov = mouse_in_vp && ui.is_hovered(&dist_r);
            if is_dist {
                draw_pill_badge(
                    rt,
                    fonts,
                    dist_r,
                    tr(is_en, "分心", "Distract"),
                    if rule.enabled {
                        theme.danger_soft
                    } else {
                        theme.surface_subtle
                    },
                    if rule.enabled { theme.danger } else { theme.muted },
                    Some(
                        if rule.enabled { theme.danger } else { theme.muted }
                            .with_alpha(if dist_hov { 0.85 } else { 0.45 }),
                    ),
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
                hits.push(dist_r, HitId::RuleToggleDistraction(orig_idx));
            }

            // Col 5: Actions — Delete for ALL rules (custom & built-in), plus Reset for modified built-ins
            let is_mod_builtin = rule.builtin && is_builtin_rule_modified_from_factory(rule);
            if is_mod_builtin {
                let rst_r = rect_f(x_act, pill_y, 38.0, 21.0);
                let del_r = rect_f(rst_r.right + 2.0, pill_y, 20.0, 21.0);
                let rst_hov = mouse_in_vp && ui.is_hovered(&rst_r);
                let del_hov = mouse_in_vp && ui.is_hovered(&del_r);
                if rst_hov {
                    fill_round_rect(rt, rst_r, 4.5, theme.surface_subtle);
                }
                draw_text(
                    rt,
                    tr(is_en, "还原", "Reset"),
                    &fonts.ui_micro_center,
                    rst_r,
                    if rst_hov { theme.text } else { theme.muted },
                );
                if del_hov {
                    fill_round_rect(rt, del_r, 4.5, theme.danger_soft);
                }
                draw_text(
                    rt,
                    "×",
                    &fonts.ui_small_center,
                    del_r,
                    if del_hov { theme.danger } else { theme.muted },
                );
                if row_visible_for_hit {
                    hits.push(rst_r, HitId::RuleDeleteOrReset(orig_idx));
                    hits.push(del_r, HitId::RuleDelete(orig_idx));
                }
            } else {
                let del_r = rect_f(x_act + 6.0, pill_y, col_act - 10.0, 21.0);
                let del_hov = mouse_in_vp && ui.is_hovered(&del_r);
                if del_hov {
                    fill_round_rect(rt, del_r, 4.5, theme.danger_soft);
                }
                let del_fg = if del_hov {
                    theme.danger
                } else if !rule.builtin {
                    theme.sub
                } else {
                    theme.muted
                };
                draw_text(
                    rt,
                    tr(is_en, "删除", "Delete"),
                    &fonts.ui_micro_center,
                    del_r,
                    del_fg,
                );
                if row_visible_for_hit {
                    hits.push(del_r, HitId::RuleDelete(orig_idx));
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

    if ui.cat_picker.is_none() && ui.proj_picker.is_none() && !ui.has_blocking_modal() {
        if let Some((ax, ay, lines)) = rule_hover_tip {
            draw_tooltip_card_measured(factories, rt, fonts, theme, ax, ay, r, &lines);
        }
    }

    // Quiet Bottom Status Bar (+ 2-click "Restore Built-ins" whenever built-in rules were modified/deleted)
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, status_y, theme.border);
    let total_cnt = snapshot.rules.rules.len();
    let custom_cnt = snapshot.rules.rules.iter().filter(|x| !x.builtin).count();
    let disabled_cnt = snapshot.rules.rules.iter().filter(|x| !x.enabled).count();
    let mut foot_txt = if custom_cnt > 0 {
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
    if disabled_cnt > 0 {
        if is_en {
            foot_txt.push_str(&format!(" · {disabled_cnt} off"));
        } else {
            foot_txt.push_str(&format!(" · 已禁用 {disabled_cnt} 条"));
        }
    }

    let can_restore = has_deleted_or_modified_builtin_rules(&snapshot.rules);
    let restore_reserve = if can_restore {
        let lbl = if ui.restore_builtin_rules_armed {
            tr(is_en, "确认恢复默认规则？", "Confirm Restore?")
        } else {
            tr(is_en, "恢复默认规则", "Restore Built-ins")
        };
        let rw = (factories.measure_text_width(lbl, &fonts.ui_micro) + 18.0).clamp(88.0, 142.0);
        let rr = rect_f(r.right - pad - rw, status_y + 4.0, rw, 20.0);
        let rhov = ui.is_hovered(&rr);
        if ui.restore_builtin_rules_armed {
            fill_round_rect(rt, rr, 4.5, theme.amber_soft);
            stroke_round_rect(rt, rr, 4.5, theme.amber.with_alpha(0.55), 0.8);
        } else if rhov {
            fill_round_rect(rt, rr, 4.5, theme.hover);
        }
        draw_text(
            rt,
            lbl,
            &fonts.ui_micro_center,
            rr,
            if ui.restore_builtin_rules_armed {
                theme.amber_text
            } else if rhov {
                theme.text
            } else {
                theme.sub
            },
        );
        hits.push(rr, HitId::RuleRestoreDefaults);
        rw + 10.0
    } else {
        0.0
    };
    draw_text(
        rt,
        &foot_txt,
        &fonts.ui_micro,
        rect_f(
            r.left + pad,
            status_y + 4.0,
            (cw - pad * 2.0 - restore_reserve).max(80.0),
            20.0,
        ),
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
    privacy_mode: bool,
    redactor: &mut Redactor,
    ui: &mut PanelUiState,
    hits: &mut HitRegistry,
) {
    let is_en = snapshot.config.language.is_en();
    let cw = r.right - r.left;
    let pad = 16.0;

    let mut cur_y = r.top + header_h;
    draw_h_divider(rt, r.left + 1.0, r.right - 1.0, cur_y, theme.border);
    cur_y += 1.0;

    let mut cats: Vec<CategoryDef> = if snapshot.rules.categories.is_empty() {
        default_categories()
    } else {
        snapshot.rules.categories.clone()
    };
    // Visible categories first (preserving user/default order), hidden built-ins cleanly at bottom
    cats.sort_by_key(|c| c.hidden);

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
        // Reuse shared native Win32 EDIT rect inset strictly inside the rounded D2D stroke.
        ui.rule_editor_edit_rect = Some(rect_f(
            input_r.left + 6.0,
            input_r.top + 2.0,
            (input_w - 12.0).max(40.0),
            20.0,
        ));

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

        let sw_start_x = dr.left + 54.0;
        let sw_step = if (dr.right - dr.left) < 460.0 {
            23.0
        } else {
            25.0
        };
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
    let col_act = 122.0;
    let col_refs = if table_w < 470.0 { 56.0 } else { 76.0 };
    let col_role = if table_w < 470.0 { 74.0 } else { 86.0 };
    let col_name = (table_w - col_role - col_refs - col_act - 8.0).max(128.0);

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

        // Col 1: 10px Color Dot + Category Name + quiet status badge (`已隐藏` or `自定义`)
        let dot_col = theme.palette_color(&cat.color_key);
        fill_circle(
            rt,
            x_name + 7.0,
            ry + row_h * 0.5,
            5.0,
            if cat.hidden { dot_col.with_alpha(0.35) } else { dot_col },
        );

        let show_tag = cat.hidden || !cat.builtin;
        let tag_reserve = if show_tag { 46.0 } else { 6.0 };
        let name_x = x_name + 19.0;
        let name_w = (x_name + col_name - tag_reserve - 4.0 - name_x).max(56.0);
        let cat_disp_name = if privacy_mode {
            redactor.category_name(cat)
        } else {
            cat.display_name(is_en).to_string()
        };
        draw_text(
            rt,
            &cat_disp_name,
            &fonts.ui_reg_semi,
            rect_f(name_x, text_y, name_w, 22.0),
            if cat.hidden { theme.muted } else { theme.text },
        );
        if cat.hidden {
            draw_text(
                rt,
                tr(is_en, "已隐藏", "Hidden"),
                &fonts.ui_micro_right,
                rect_f(x_name + col_name - 46.0, text_y, 40.0, 22.0),
                theme.muted,
            );
        } else if !cat.builtin {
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
        let (rbg, rfg, rbd) = if cat.hidden {
            (theme.surface_subtle, theme.muted, Some(theme.border))
        } else {
            focus_role_pill_style(cat.focus_role, role_hov, theme)
        };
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
        let refs_txt = if pcnt > 0 && col_refs >= 72.0 {
            if is_en {
                format!("{rcnt}r · {pcnt}p")
            } else {
                format!("{rcnt}条 · {pcnt}项")
            }
        } else if is_en {
            format!("{rcnt}r")
        } else {
            format!("{rcnt} 条")
        };
        draw_text(
            rt,
            &refs_txt,
            &fonts.mono_small,
            rect_f(x_refs, text_y, col_refs - 6.0, 22.0),
            if !cat.hidden && (rcnt > 0 || pcnt > 0) {
                theme.sub
            } else {
                theme.muted
            },
        );

        // Col 4: Edit + Hide/Show (built-in except uncategorized) or Delete (custom) + Reset (modified built-in)
        let edit_w = 36.0;
        let act2_w = 38.0;
        let act3_w = 38.0;
        let edit_r = rect_f(x_act + 1.0, pill_y, edit_w, 21.0);
        let act2_r = rect_f(edit_r.right + 3.0, pill_y, act2_w, 21.0);
        let act3_r = rect_f(act2_r.right + 3.0, pill_y, act3_w, 21.0);
        let edit_hov = mouse_in_vp && ui.is_hovered(&edit_r);
        let act2_hov = mouse_in_vp && ui.is_hovered(&act2_r);
        let act3_hov = mouse_in_vp && ui.is_hovered(&act3_r);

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

        if !cat.builtin {
            if act2_hov {
                fill_round_rect(rt, act2_r, 4.5, theme.danger_soft);
            }
            draw_text(
                rt,
                tr(is_en, "删除", "Delete"),
                &fonts.ui_micro_center,
                act2_r,
                if act2_hov { theme.danger } else { theme.sub },
            );
            if row_visible_for_hit {
                hits.push(act2_r, HitId::CategoryDelete(cat.id.clone()));
            }
        } else {
            let can_hide = !cat.id.eq_ignore_ascii_case("uncategorized");
            let is_mod = is_builtin_category_modified(cat, &default_cat_map);
            if can_hide {
                if act2_hov {
                    fill_round_rect(
                        rt,
                        act2_r,
                        4.5,
                        if cat.hidden {
                            theme.accent_soft
                        } else {
                            theme.surface_subtle
                        },
                    );
                }
                draw_text(
                    rt,
                    if cat.hidden {
                        tr(is_en, "显示", "Show")
                    } else {
                        tr(is_en, "隐藏", "Hide")
                    },
                    &fonts.ui_micro_center,
                    act2_r,
                    if cat.hidden {
                        if act2_hov { theme.accent } else { theme.sub }
                    } else if act2_hov {
                        theme.text
                    } else {
                        theme.muted
                    },
                );
                if row_visible_for_hit {
                    hits.push(act2_r, HitId::CategoryToggleHidden(cat.id.clone()));
                }
                if is_mod {
                    if act3_hov {
                        fill_round_rect(rt, act3_r, 4.5, theme.surface_subtle);
                    }
                    draw_text(
                        rt,
                        tr(is_en, "还原", "Reset"),
                        &fonts.ui_micro_center,
                        act3_r,
                        if act3_hov { theme.text } else { theme.muted },
                    );
                    if row_visible_for_hit {
                        hits.push(act3_r, HitId::CategoryReset(cat.id.clone()));
                    }
                }
            } else if is_mod {
                if act2_hov {
                    fill_round_rect(rt, act2_r, 4.5, theme.surface_subtle);
                }
                draw_text(
                    rt,
                    tr(is_en, "还原", "Reset"),
                    &fonts.ui_micro_center,
                    act2_r,
                    if act2_hov { theme.text } else { theme.muted },
                );
                if row_visible_for_hit {
                    hits.push(act2_r, HitId::CategoryReset(cat.id.clone()));
                }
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
    let visible_cnt = cats.iter().filter(|c| !c.hidden).count();
    let custom_cnt = cats.iter().filter(|c| !c.builtin).count();
    let hidden_cnt = cats.iter().filter(|c| c.hidden).count();
    let mut foot_txt = if is_en {
        format!("{visible_cnt} visible categories")
    } else {
        format!("{visible_cnt} 个可见分类")
    };
    if custom_cnt > 0 {
        if is_en {
            foot_txt.push_str(&format!(" · {custom_cnt} custom"));
        } else {
            foot_txt.push_str(&format!(" · 自定义 {custom_cnt} 个"));
        }
    }
    if hidden_cnt > 0 {
        if is_en {
            foot_txt.push_str(&format!(" · {hidden_cnt} hidden"));
        } else {
            foot_txt.push_str(&format!(" · 已隐藏 {hidden_cnt} 个"));
        }
    }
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
    let mut cat_redactor = Redactor::new(privacy_mode, snapshot.config.language);
    let cdef = resolve_category(&snapshot.rules, ui.proj_editor_cat, ui.proj_editor_cat_id.as_deref());
    let cat_r = rect_f(card.left + pad + cat_lbl_w + 4.0, y3, 114.0, 24.0);
    draw_pill_badge(
        rt,
        fonts,
        cat_r,
        &format!("{} ▾", cat_redactor.category_name(&cdef)),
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
    if !matches!(hit, HitId::RuleRestoreDefaults) {
        ui.restore_builtin_rules_armed = false;
    }
    if !matches!(hit, HitId::RuleClearAllBuiltins) {
        ui.clear_builtin_rules_armed = false;
    }
    match hit {
        HitId::SetLanguage(mode) => {
            let mut cfg = snapshot.config.clone();
            cfg.language = *mode;
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsUiScale(pct) => {
            let mut cfg = snapshot.config.clone();
            cfg.ui_scale_pct = if *pct == 0 {
                0
            } else {
                (*pct).clamp(UI_SCALE_MIN_PCT, UI_SCALE_MAX_PCT)
            };
            PanelAction::SaveConfig(cfg)
        }
        HitId::SettingsUiScaleStep(delta) => {
            let mut cfg = snapshot.config.clone();
            let next = cfg.stepped_ui_scale_pct(
                i16::from(*delta),
                crate::platform::windows_text_scale_pct(),
            );
            if next == cfg.ui_scale_pct {
                return PanelAction::None;
            }
            cfg.ui_scale_pct = next;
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
        HitId::SettingsSubpage(subpage) => {
            if ui.settings_subpage != *subpage {
                ui.settings_subpage = *subpage;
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
            let vis_cats = visible_categories(snapshot);
            if let Some(first_cat) = vis_cats.first() {
                ui.proj_editor_cat =
                    Category::from_builtin_id(&first_cat.id).unwrap_or(Category::Uncategorized);
                ui.proj_editor_cat_id = Some(first_cat.id.clone());
            } else {
                ui.proj_editor_cat = Category::Engineering;
                ui.proj_editor_cat_id = Some(Category::Engineering.builtin_id().to_string());
            }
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
            let cats = visible_categories(snapshot);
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
            if cat.is_none() {
                ui.rule_custom_only = false;
            }
            ui.rules_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::RuleFilterCatId(cat_id) => {
            ui.rule_cat_id_filter = cat_id.clone();
            ui.rule_cat_filter = cat_id.as_deref().and_then(Category::from_builtin_id);
            ui.rule_distraction_only = false;
            if cat_id.is_none() {
                ui.rule_custom_only = false;
            }
            ui.rules_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::RuleFilterCustomOnly => {
            ui.rule_custom_only = !ui.rule_custom_only;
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
        HitId::RuleToggleBuiltinGroup => {
            ui.builtin_rules_collapsed = !ui.builtin_rules_collapsed;
            ui.rules_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::RuleToggleAllBuiltinsEnabled(enable) => {
            let mut next_rules = snapshot.rules.clone();
            let changed = set_all_builtin_rules_enabled(&mut next_rules, *enable);
            if changed > 0 {
                ui.close_cat_picker();
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::Redraw
        }
        HitId::RuleClearAllBuiltins => {
            if !ui.clear_builtin_rules_armed {
                ui.clear_builtin_rules_armed = true;
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "再次点击「确认清空？」将清空全部内置规则（自定义规则保留，随时可恢复）",
                        "Click \"Confirm Clear?\" again to remove all built-in rules (custom rules kept; restorable anytime)",
                    )
                    .into(),
                );
            }
            ui.clear_builtin_rules_armed = false;
            let mut next_rules = snapshot.rules.clone();
            if let Some(ref eid) = ui.rule_editor_edit_id {
                if next_rules
                    .rules
                    .iter()
                    .any(|r| r.id == *eid && r.builtin)
                {
                    ui.close_inline_editors();
                }
            }
            let cleared = clear_all_builtin_rules(&mut next_rules);
            ui.close_cat_picker();
            if cleared > 0 {
                ui.rules_scroll = 0.0;
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::Redraw
        }
        HitId::RuleSearchToggle => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下暂不支持按规则文本筛选，请先按 P 关闭脱敏",
                        "Disable Redact Mode (P) to filter rules by text",
                    )
                    .into(),
                );
            }
            let next = !ui.rule_search_open;
            ui.close_cat_picker();
            ui.close_proj_picker();
            ui.rule_editor_open = false;
            ui.rule_editor_edit_id = None;
            ui.cat_editor_open = false;
            ui.cat_editor_id = None;
            ui.rule_editor_edit_rect = None;
            ui.rule_search_open = next;
            if !next {
                ui.rule_search_edit_rect = None;
            }
            PanelAction::Redraw
        }
        HitId::RuleSearchClear => {
            ui.rule_search_query.clear();
            ui.rule_search_open = false;
            ui.rule_search_edit_rect = None;
            ui.rules_scroll = 0.0;
            PanelAction::Redraw
        }
        HitId::RuleRestoreDefaults => {
            if !ui.restore_builtin_rules_armed {
                ui.restore_builtin_rules_armed = true;
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "再次点击确认恢复内置默认规则（保留你的自定义规则）",
                        "Click again to restore built-in rules (your custom rules stay intact)",
                    )
                    .into(),
                );
            }
            ui.restore_builtin_rules_armed = false;
            let mut next_rules = snapshot.rules.clone();
            let restored = restore_default_builtin_rules(&mut next_rules);
            if restored > 0 {
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::Redraw
        }
        HitId::ToggleRuleEditor => {
            let next = !ui.rule_editor_open;
            ui.bump_editor_generation();
            ui.close_cat_picker();
            ui.rule_search_open = false;
            ui.rule_search_edit_rect = None;
            ui.cat_editor_open = false;
            ui.cat_editor_id = None;
            ui.rule_editor_edit_id = None;
            ui.rule_editor_folder_suggestions.clear();
            ui.rule_editor_open = next;
            if next {
                ui.projects_right_mode = ProjectsRightMode::Rules;
                ui.rule_editor_pattern.clear();
                ui.rule_editor_project.clear();
                let vis_cats = visible_categories(snapshot);
                let cur_visible = ui.rule_editor_cat_id.as_deref().is_some_and(|cid| {
                    vis_cats.iter().any(|c| c.id.eq_ignore_ascii_case(cid))
                });
                if !cur_visible {
                    if let Some(first_cat) = vis_cats.first() {
                        ui.rule_editor_cat_id = Some(first_cat.id.clone());
                        ui.rule_editor_cat = Category::from_builtin_id(&first_cat.id)
                            .unwrap_or(Category::Uncategorized);
                        ui.rule_editor_distraction =
                            first_cat.focus_role == FocusRole::Distraction;
                    } else {
                        ui.rule_editor_cat_id =
                            Some(ui.rule_editor_cat.builtin_id().to_string());
                    }
                }
            } else {
                ui.rule_editor_pattern.clear();
                ui.rule_editor_project.clear();
                ui.rule_editor_edit_rect = None;
            }
            PanelAction::Redraw
        }
        HitId::Custom(HIT_RULE_ROW_EDIT, orig_idx) => {
            if let Some(rule) = snapshot.rules.rules.get(*orig_idx) {
                if privacy_mode && rule_requires_privacy_redaction(rule) {
                    return PanelAction::ShowToast(
                        tr(
                            is_en,
                            "隐私模式下不可编辑自定义或已修改规则，请先按 P 关闭脱敏",
                            "Disable Redact Mode (P) before editing custom or modified rules",
                        )
                        .into(),
                    );
                }
                ui.bump_editor_generation();
                ui.close_cat_picker();
                ui.rule_search_open = false;
                ui.rule_search_edit_rect = None;
                ui.cat_editor_open = false;
                ui.cat_editor_id = None;
                ui.projects_right_mode = ProjectsRightMode::Rules;
                ui.rule_editor_open = true;
                ui.rule_editor_folder_suggestions.clear();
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
            let cats = visible_categories(snapshot);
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
        HitId::RuleEditorPickFolder => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可浏览本地目录，请先按 P 解锁",
                        "Unlock Privacy Mode (P) before browsing local folders",
                    )
                    .into(),
                );
            }
            PanelAction::PickFolder(FolderPickTarget::RuleEditor)
        }
        HitId::RuleEditorAppendSuggestion(tok) => {
            if privacy_mode {
                return PanelAction::Redraw;
            }
            let cur = ui.rule_editor_pattern.trim();
            if cur.is_empty() {
                ui.rule_editor_pattern = tok.clone();
            } else if !split_selector_tokens(cur)
                .iter()
                .any(|t| t.eq_ignore_ascii_case(tok))
            {
                ui.rule_editor_pattern = format!("{cur} {tok}");
            }
            PanelAction::Redraw
        }
        HitId::RuleEditorCancel => {
            ui.bump_editor_generation();
            ui.rule_editor_open = false;
            ui.rule_editor_edit_id = None;
            ui.rule_editor_pattern.clear();
            ui.rule_editor_project.clear();
            ui.rule_editor_folder_suggestions.clear();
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
                        "请输入匹配条件（进程名 / 域名 / dir:目录 / 关键词）",
                        "Enter a match pattern (App.exe / domain.com / dir:folder / keyword)",
                    )
                    .into(),
                );
            }
            let parsed = match parse_rule_editor_input(&pat, is_en) {
                Ok(p) => p,
                Err(msg) => return PanelAction::ShowToast(msg),
            };
            let suggested_prio = suggested_user_rule_priority(parsed.as_selector_ref());
            // Preserve the edited rule's ID, builtin flag, enabled flag, and priority in place
            // so editing a built-in rule modifies it in place without duplicating it or re-enabling
            // a disabled rule behind the user's back.
            let existing_rule = ui
                .rule_editor_edit_id
                .as_deref()
                .and_then(|eid| snapshot.rules.rules.iter().find(|r| r.id == eid));
            let (id, builtin, priority, enabled) = match existing_rule {
                Some(orig) => {
                    let prio = if !orig.builtin && orig.priority == 1000 && suggested_prio > 1000 {
                        suggested_prio
                    } else {
                        orig.priority
                    };
                    (orig.id.clone(), orig.builtin, prio, orig.enabled)
                }
                None => {
                    let id = if parsed.has_path_clause() {
                        build_opaque_rule_id(&pat, &snapshot.rules.rules)
                    } else {
                        build_user_rule_id(&pat)
                    };
                    (id, false, suggested_prio, true)
                }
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
                enabled,
                builtin,
                match_app: parsed.match_app,
                match_domain: parsed.match_domain,
                match_title_contains: parsed.match_title_contains,
                match_path: parsed.match_path,
                exclude_app: parsed.exclude_app,
                exclude_domain: parsed.exclude_domain,
                exclude_title_contains: parsed.exclude_title_contains,
                exclude_path: parsed.exclude_path,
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
            ui.bump_editor_generation();
            ui.rule_editor_pattern.clear();
            ui.rule_editor_project.clear();
            ui.rule_editor_folder_suggestions.clear();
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
        HitId::RuleToggleEnabled(orig_idx) => {
            let mut next_rules = snapshot.rules.clone();
            if let Some(r) = next_rules.rules.get_mut(*orig_idx) {
                r.enabled = !r.enabled;
                ui.close_cat_picker();
                ui.close_inline_editors();
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::RuleToggleDistraction(orig_idx) => {
            let mut next_rules = snapshot.rules.clone();
            if let Some(r) = next_rules.rules.get_mut(*orig_idx) {
                let cur = rule_effective_distraction(&snapshot.rules, r);
                r.mark_distraction = Some(!cur);
                ui.close_cat_picker();
                ui.close_inline_editors();
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::RuleDelete(orig_idx) => {
            let mut next_rules = snapshot.rules.clone();
            if *orig_idx < next_rules.rules.len() {
                let removed = next_rules.rules.remove(*orig_idx);
                if ui.rule_editor_edit_id.as_deref() == Some(removed.id.as_str()) {
                    ui.close_inline_editors();
                }
                ui.close_cat_picker();
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::RuleDeleteOrReset(orig_idx) => {
            let mut next_rules = snapshot.rules.clone();
            if let Some(r) = next_rules.rules.get(*orig_idx).cloned() {
                if ui.rule_editor_edit_id.as_deref() == Some(r.id.as_str()) {
                    ui.close_inline_editors();
                }
                ui.close_cat_picker();
                if !r.builtin {
                    next_rules.rules.remove(*orig_idx);
                    return PanelAction::SaveRules(next_rules);
                } else if let Some(orig) = factory_builtin_rule_by_id(&r.id) {
                    next_rules.rules[*orig_idx] = orig;
                    return PanelAction::SaveRules(next_rules);
                } else {
                    next_rules.rules.remove(*orig_idx);
                    return PanelAction::SaveRules(next_rules);
                }
            }
            PanelAction::None
        }
        HitId::FoldersPickNew => {
            if privacy_mode {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "隐私模式下不可浏览本地目录，请先按 P 解锁",
                        "Unlock Privacy Mode (P) before browsing local folders",
                    )
                    .into(),
                );
            }
            ui.close_cat_picker();
            ui.close_inline_editors();
            ui.projects_right_mode = ProjectsRightMode::Folders;
            PanelAction::PickFolder(FolderPickTarget::DirectFolderRule)
        }
        HitId::FolderCandidateQuickAssign {
            pattern,
            friendly_name,
            category_id,
        } => {
            if privacy_mode {
                return PanelAction::None;
            }
            let mut next_rules = snapshot.rules.clone();
            ensure_builtin_categories(&mut next_rules);
            let fallback_cat =
                Category::from_builtin_id(category_id).unwrap_or(Category::Uncategorized);
            let resolved = resolve_category(&next_rules, fallback_cat, Some(category_id));
            upsert_plain_folder_rule(
                &mut next_rules,
                pattern,
                fallback_cat,
                Some(&resolved.id),
            );
            ui.close_cat_picker();
            ui.close_inline_editors();
            let _ = friendly_name;
            PanelAction::SaveRules(next_rules)
        }
        HitId::FolderCandidatePickCat {
            index,
            pattern,
            friendly_name,
        } => {
            if privacy_mode {
                return PanelAction::None;
            }
            let anchor = FOLDER_CAND_PILL_RECTS
                .with(|m| m.borrow().get(index).copied())
                .unwrap_or_else(|| rect_f(680.0, 180.0, 80.0, 22.0));
            ui.close_inline_editors();
            ui.cat_picker_scroll = 0.0;
            ui.cat_picker_scope_idx = 0;
            ui.cat_picker = Some(CategoryPickerState {
                target: CategoryPickerTarget::FolderPattern {
                    pattern: pattern.clone(),
                    friendly_name: friendly_name.clone(),
                },
                anchor,
                current_cat_id: "uncategorized".into(),
            });
            PanelAction::Redraw
        }
        HitId::FolderRuleCycleCat(orig_idx) => {
            let Some(rule) = snapshot.rules.rules.get(*orig_idx) else {
                return PanelAction::None;
            };
            let cur_def = resolve_category(
                &snapshot.rules,
                rule.assign_category,
                rule.category_id.as_deref(),
            );
            let anchor = FOLDER_RULE_PILL_RECTS
                .with(|m| m.borrow().get(orig_idx).copied())
                .unwrap_or_else(|| rect_f(680.0, 200.0, 90.0, 22.0));
            ui.close_inline_editors();
            ui.cat_picker_scroll = 0.0;
            ui.cat_picker_scope_idx = 0;
            ui.cat_picker = Some(CategoryPickerState {
                target: CategoryPickerTarget::Rule(rule.id.clone()),
                anchor,
                current_cat_id: cur_def.id,
            });
            PanelAction::Redraw
        }
        HitId::FolderRuleSetPattern {
            rule_id,
            new_pattern,
        } => {
            if privacy_mode {
                return PanelAction::None;
            }
            let mut next_rules = snapshot.rules.clone();
            if let Some(r) = next_rules.rules.iter_mut().find(|r| r.id == *rule_id) {
                r.match_path = vec![normalize_win_path_display(new_pattern)];
                ui.folders_recent_picked = None;
                ui.close_cat_picker();
                return PanelAction::SaveRules(next_rules);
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
                ui.rule_search_open = false;
                ui.rule_search_edit_rect = None;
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
            let default_cat_map = builtin_cat_defaults();
            if let Some(cat) = cats.into_iter().find(|c| c.id.eq_ignore_ascii_case(cat_id)) {
                if privacy_mode
                    && (!cat.builtin
                        || default_cat_map
                            .get(&cat.id)
                            .is_some_and(|orig| orig.name != cat.name))
                {
                    return PanelAction::ShowToast(
                        tr(
                            is_en,
                            "隐私模式下不可编辑自定义或已重命名的分类，请先按 P 关闭脱敏",
                            "Disable Redact Mode (P) before editing custom or renamed categories",
                        )
                        .into(),
                    );
                }
                ui.close_cat_picker();
                ui.rule_search_open = false;
                ui.rule_search_edit_rect = None;
                ui.rule_editor_open = false;
                ui.rule_editor_cat_id = None;
                ui.projects_right_mode = ProjectsRightMode::Categories;
                ui.cat_editor_open = true;
                ui.cat_editor_id = Some(cat.id.clone());
                ui.rule_editor_pattern = cat.display_name(is_en).to_string();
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
                // In English UI, if the user edited a built-in category's color/role without
                // changing its displayed English default name, keep the canonical sentinel name
                // so bilingual auto-translation continues to work cleanly.
                let effective_name = if is_en {
                    next_rules
                        .categories
                        .iter()
                        .find(|c| c.id.eq_ignore_ascii_case(&edit_id))
                        .and_then(|existing| {
                            if existing.builtin
                                && builtin_cat_defaults()
                                    .get(&existing.id)
                                    .is_some_and(|orig| orig.name == existing.name)
                                && name == existing.display_name(true)
                            {
                                Some(existing.name.clone())
                            } else {
                                None
                            }
                        })
                        .unwrap_or(name)
                } else {
                    name
                };
                update_category(
                    &mut next_rules,
                    &edit_id,
                    &effective_name,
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
        HitId::CategoryToggleHidden(cat_id) => {
            let mut next_rules = snapshot.rules.clone();
            ensure_builtin_categories(&mut next_rules);
            let cur_hidden = next_rules
                .categories
                .iter()
                .find(|c| c.id.eq_ignore_ascii_case(cat_id))
                .map(|c| c.hidden);
            if let Some(was_hidden) = cur_hidden {
                if set_builtin_category_hidden(&mut next_rules, cat_id, !was_hidden) {
                    if !was_hidden {
                        if ui
                            .rule_cat_id_filter
                            .as_deref()
                            .is_some_and(|cid| cid.eq_ignore_ascii_case(cat_id))
                        {
                            ui.rule_cat_id_filter = None;
                            ui.rule_cat_filter = None;
                        }
                    }
                    return PanelAction::SaveRules(next_rules);
                }
            }
            PanelAction::None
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
        other => handle_focus_group_click(other, snapshot, privacy_mode, ui),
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
                path_id: None,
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

        // Clicking a rule row opens drawer with domain prioritized first while preserving ALL clauses losslessly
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
        assert!(ui.rule_editor_pattern.starts_with("dom:github.com"));
        assert!(ui.rule_editor_pattern.contains("title:daydial-rs"));
        assert!(ui.rule_editor_pattern.contains("app:msedge.exe"));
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
        v_light.ui.settings_subpage = SettingsSubpage::RulesStudio;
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
        v_dark.ui.settings_subpage = SettingsSubpage::RulesStudio;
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
        v_min.ui.settings_subpage = SettingsSubpage::RulesStudio;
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
        v_pick.ui.settings_subpage = SettingsSubpage::RulesStudio;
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
                path_id: None,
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
                match_path: vec![],
                exclude_app: vec![],
                exclude_domain: vec![],
                exclude_title_contains: vec![],
                exclude_path: vec![],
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
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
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
            match_path: vec![],
            exclude_app: vec!["re:^obs.*".into()],
            exclude_domain: vec!["music.youtube.com".into()],
            exclude_title_contains: vec!["vlog".into(), "re:music|音乐".into()],
            exclude_path: vec![],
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
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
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
        v.ui.settings_subpage = SettingsSubpage::Main;
        v.ui.preferences_scroll = 140.0;
        let out_pref = std::env::temp_dir().join(format!("daydial_w2_pref_{}.png", std::process::id()));
        crate::d2d::render_offscreen_png(&factories, 840, 540, 96.0, &out_pref, |rt| {
            v.render_to_target(&factories, rt, &fonts, 840.0, 540.0, &snap);
        })
        .expect("render scrolled preferences at 840x540");
        let _ = std::fs::remove_file(&out_pref);

        v.ui.settings_subpage = SettingsSubpage::RulesStudio;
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
        v.ui.settings_subpage = SettingsSubpage::Main;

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

    #[test]
    fn issue1_and_issue2_ui_scale_lossless_rule_roundtrip_builtin_delete_restore_and_hide_categories() {
        use daydial_core::model::{DashboardTab, LanguageMode};
        use daydial_core::rules::default_builtin_rules;

        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let mut ui = PanelUiState::default();

        // 1. UI Scale stepper + Auto reset + Ctrl +/-/0 keyboard shortcuts
        snap.config.ui_scale_pct = 0;
        match handle_click(&HitId::SettingsUiScale(125), &snap, &mut ui) {
            PanelAction::SaveConfig(cfg) => {
                assert_eq!(cfg.ui_scale_pct, 125);
                snap.config = cfg;
            }
            other => panic!("expected SaveConfig(125), got {other:?}"),
        }
        match handle_click(&HitId::SettingsUiScaleStep(5), &snap, &mut ui) {
            PanelAction::SaveConfig(cfg) => {
                assert_eq!(cfg.ui_scale_pct, 130);
                snap.config = cfg;
            }
            other => panic!("expected SaveConfig(130) on +5 step, got {other:?}"),
        }
        match handle_click(&HitId::SettingsUiScale(0), &snap, &mut ui) {
            PanelAction::SaveConfig(cfg) => {
                assert_eq!(cfg.ui_scale_pct, 0);
                assert!(cfg.is_ui_scale_auto());
                snap.config = cfg;
            }
            other => panic!("expected SaveConfig(0) Auto reset, got {other:?}"),
        }
        // Verify Ctrl+Plus / Ctrl+Minus / Ctrl+0 hotkeys
        let mut kv = crate::panel::PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        snap.config.ui_scale_pct = 120;
        match kv.on_key_down(0xBB, true, &snap) {
            PanelAction::SaveConfig(cfg) => assert_eq!(cfg.ui_scale_pct, 125),
            other => panic!("expected Ctrl+Plus SaveConfig(125), got {other:?}"),
        }
        match kv.on_key_down(0xBD, true, &snap) {
            PanelAction::SaveConfig(cfg) => assert_eq!(cfg.ui_scale_pct, 115),
            other => panic!("expected Ctrl+Minus SaveConfig(115), got {other:?}"),
        }
        match kv.on_key_down(b'0' as u16, true, &snap) {
            PanelAction::SaveConfig(cfg) => assert_eq!(cfg.ui_scale_pct, 0),
            other => panic!("expected Ctrl+0 SaveConfig(0), got {other:?}"),
        }
        snap.config.ui_scale_pct = 125;

        // 2. Every single factory built-in rule (including spaced app names like `Code - Insiders.exe`
        //    and `Windows Terminal`) AND multi-clause rules round-trip losslessly through rule_raw_pattern
        //    and parse_rule_editor_input!
        for factory in default_builtin_rules() {
            let serialized = rule_raw_pattern(&factory);
            let parsed = parse_rule_editor_input(&serialized, false)
                .unwrap_or_else(|e| panic!("failed to parse `{serialized}` for {}: {e}", factory.id));
            assert_eq!(parsed.match_app, factory.match_app, "app mismatch for {}", factory.id);
            assert_eq!(parsed.match_domain, factory.match_domain, "domain mismatch for {}", factory.id);
            assert_eq!(
                parsed.match_title_contains, factory.match_title_contains,
                "title mismatch for {}",
                factory.id
            );
            assert_eq!(parsed.exclude_app, factory.exclude_app, "exclude_app mismatch for {}", factory.id);
            assert_eq!(
                parsed.exclude_domain, factory.exclude_domain,
                "exclude_domain mismatch for {}",
                factory.id
            );
            assert_eq!(
                parsed.exclude_title_contains, factory.exclude_title_contains,
                "exclude_title mismatch for {}",
                factory.id
            );
        }
        let multi_rule = snap
            .rules
            .rules
            .iter()
            .find(|r| r.id == "user-demo-daydial-github")
            .expect("multi-clause demo rule");
        let multi_raw = rule_raw_pattern(multi_rule);
        let multi_parsed = parse_rule_editor_input(&multi_raw, false).unwrap();
        assert_eq!(multi_parsed.match_app, multi_rule.match_app);
        assert_eq!(multi_parsed.match_domain, multi_rule.match_domain);
        assert_eq!(multi_parsed.match_title_contains, multi_rule.match_title_contains);

        // 3. Per-rule enable/disable preserves disabled state across distraction & editor saves
        let vscode_idx = snap
            .rules
            .rules
            .iter()
            .position(|r| r.id == "builtin-vscode")
            .expect("builtin-vscode present");
        match handle_click(&HitId::RuleToggleEnabled(vscode_idx), &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert!(!next.rules[vscode_idx].enabled);
                snap.rules = next;
            }
            other => panic!("expected SaveRules on toggle enabled, got {other:?}"),
        }
        match handle_click(&HitId::RuleToggleDistraction(vscode_idx), &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert!(
                    !next.rules[vscode_idx].enabled,
                    "toggling distraction must NOT silently re-enable a disabled rule"
                );
                snap.rules = next;
            }
            other => panic!("expected SaveRules on toggle distraction, got {other:?}"),
        }

        // 4. Privacy Mode redacts modified built-in rules AND blocks opening their editor
        let mut modified_builtin = snap.rules.rules[vscode_idx].clone();
        modified_builtin.match_app.push("SecretInternalIDE.exe".into());
        snap.rules.rules[vscode_idx] = modified_builtin;
        let mut r_priv = Redactor::new(true, LanguageMode::Zh);
        let masked_pat =
            format_rule_pattern_lang(&snap.rules.rules[vscode_idx], true, false, &mut r_priv);
        assert!(!masked_pat.contains("Code.exe") && !masked_pat.contains("SecretInternalIDE"));
        let edit_blocked = handle_click_with_privacy(
            &HitId::Custom(HIT_RULE_ROW_EDIT, vscode_idx),
            &snap,
            true,
            &mut ui,
        );
        assert!(matches!(edit_blocked, PanelAction::ShowToast(_)));
        assert!(!ui.rule_editor_open);

        // 5. Deleting a built-in rule works directly, and 2-click RuleRestoreDefaults restores it
        //    without deleting custom rules!
        let custom_before = snap.rules.rules.iter().filter(|r| !r.builtin).count();
        assert!(custom_before > 0);
        match handle_click(&HitId::RuleDelete(vscode_idx), &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert!(!next.rules.iter().any(|r| r.id == "builtin-vscode"));
                snap.rules = next;
            }
            other => panic!("expected SaveRules on RuleDelete, got {other:?}"),
        }
        assert!(has_deleted_or_modified_builtin_rules(&snap.rules));
        // Click 1 arms confirmation toast without mutating rules
        assert!(matches!(
            handle_click(&HitId::RuleRestoreDefaults, &snap, &mut ui),
            PanelAction::ShowToast(_)
        ));
        assert!(ui.restore_builtin_rules_armed);
        // Click 2 restores factory built-ins & preserves all custom rules
        match handle_click(&HitId::RuleRestoreDefaults, &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert!(next.rules.iter().any(|r| r.id == "builtin-vscode" && r.enabled));
                assert_eq!(
                    next.rules.iter().filter(|r| !r.builtin).count(),
                    custom_before,
                    "restoring built-in rules must never remove custom user rules"
                );
                snap.rules = next;
            }
            other => panic!("expected SaveRules on confirmed RuleRestoreDefaults, got {other:?}"),
        }
        assert!(!ui.restore_builtin_rules_armed);

        // 6. Custom-only filter & collapsible built-in section toggles cleanly
        assert_eq!(handle_click(&HitId::RuleFilterCustomOnly, &snap, &mut ui), PanelAction::Redraw);
        assert!(ui.rule_custom_only);
        assert_eq!(handle_click(&HitId::RuleFilterCatId(None), &snap, &mut ui), PanelAction::Redraw);
        assert!(!ui.rule_custom_only);
        assert_eq!(handle_click(&HitId::RuleToggleBuiltinGroup, &snap, &mut ui), PanelAction::Redraw);
        assert!(ui.builtin_rules_collapsed);

        // 7. Hiding a built-in category removes it from RuleEditorCycleCat & ProjectEditorCycleCat
        ui.rule_cat_id_filter = Some("engineering".into());
        match handle_click(&HitId::CategoryToggleHidden("engineering".into()), &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert!(next.categories.iter().find(|c| c.id == "engineering").unwrap().hidden);
                assert!(ui.rule_cat_id_filter.is_none());
                snap.rules = next;
            }
            other => panic!("expected SaveRules on hide category, got {other:?}"),
        }
        assert_eq!(
            handle_click(&HitId::CategoryToggleHidden("uncategorized".into()), &snap, &mut ui),
            PanelAction::None,
            "uncategorized fallback bucket cannot be hidden"
        );
        ui.rule_editor_cat_id = Some("design_writing".into());
        for _ in 0..10 {
            handle_click(&HitId::RuleEditorCycleCat, &snap, &mut ui);
            assert_ne!(
                ui.rule_editor_cat_id.as_deref(),
                Some("engineering"),
                "hidden built-in category must be skipped in RuleEditorCycleCat"
            );
        }

        // 8. Editing built-in category color in English UI keeps bilingual sentinel name intact
        snap.config.language = LanguageMode::En;
        assert_eq!(
            handle_click(&HitId::CategoryEditRow("design_writing".into()), &snap, &mut ui),
            PanelAction::Redraw
        );
        assert_eq!(ui.rule_editor_pattern, "Writing");
        handle_click(&HitId::CategoryEditorColor("emerald".into()), &snap, &mut ui);
        match handle_click(&HitId::CategoryEditorSave, &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                let c = next.categories.iter().find(|c| c.id == "design_writing").unwrap();
                assert_eq!(c.name, "设计与写作", "sentinel zh name preserved when only color changed in EN");
                assert_eq!(c.color_key, "emerald");
                snap.rules = next;
            }
            other => panic!("expected SaveRules, got {other:?}"),
        }

        // 8b. Title editor token round-trip for ambiguous prefixes (`!`, `app:`) and embedded quotes
        for special_title in [
            "!urgent inbox",
            "app:dashboard.exe",
            "say \"hello\" world",
        ] {
            let mut r = MatchRule {
                id: "user-special".into(),
                enabled: true,
                builtin: false,
                priority: 80,
                match_app: vec![],
                match_domain: vec![],
                match_title_contains: vec![special_title.into()],
                match_path: vec![],
                exclude_app: vec![],
                exclude_domain: vec![],
                exclude_title_contains: vec!["!skip me".into()],
                exclude_path: vec![],
                assign_category: Category::ResearchWeb,
                category_id: Some("research_web".into()),
                assign_project: None,
                mark_distraction: Some(false),
            };
            let formatted = rule_raw_pattern(&r);
            let parsed = parse_rule_editor_input(&formatted, true)
                .unwrap_or_else(|e| panic!("failed to round-trip `{special_title}` via `{formatted}`: {e}"));
            assert_eq!(parsed.match_title_contains, vec![special_title.to_string()]);
            assert_eq!(parsed.exclude_title_contains, vec!["!skip me".to_string()]);
            assert!(parsed.match_app.is_empty() && parsed.match_domain.is_empty());

            // Also verify single-clause (no exclusions)
            r.exclude_title_contains.clear();
            let formatted_single = rule_raw_pattern(&r);
            let parsed_single = parse_rule_editor_input(&formatted_single, true)
                .unwrap_or_else(|e| panic!("failed single-clause round-trip `{special_title}` via `{formatted_single}`: {e}"));
            assert_eq!(parsed_single.match_title_contains, vec![special_title.to_string()]);
            assert!(parsed_single.exclude_title_contains.is_empty());
        }

        // 8c. Batch built-in disable/enable/clear + rule search filter + privacy-safe tooltips
        match handle_click(&HitId::RuleToggleAllBuiltinsEnabled(false), &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert!(next.rules.iter().filter(|r| r.builtin).all(|r| !r.enabled));
                snap.rules = next;
            }
            other => panic!("expected SaveRules on batch disable, got {other:?}"),
        }
        match handle_click(&HitId::RuleToggleAllBuiltinsEnabled(true), &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert!(next.rules.iter().filter(|r| r.builtin).all(|r| r.enabled));
                snap.rules = next;
            }
            other => panic!("expected SaveRules on batch enable, got {other:?}"),
        }
        // 2-click Clear All Built-ins -> keeps custom rules -> Restore brings built-ins back
        let custom_before_clear = snap.rules.rules.iter().filter(|r| !r.builtin).count();
        assert!(matches!(
            handle_click(&HitId::RuleClearAllBuiltins, &snap, &mut ui),
            PanelAction::ShowToast(_)
        ));
        assert!(ui.clear_builtin_rules_armed);
        match handle_click(&HitId::RuleClearAllBuiltins, &snap, &mut ui) {
            PanelAction::SaveRules(next) => {
                assert!(next.rules.iter().all(|r| !r.builtin));
                assert_eq!(next.rules.len(), custom_before_clear);
                snap.rules = next;
            }
            other => panic!("expected SaveRules on confirmed clear, got {other:?}"),
        }
        assert!(!ui.clear_builtin_rules_armed);
        // Restore built-ins back for subsequent render smoke checks
        let _ = handle_click(&HitId::RuleRestoreDefaults, &snap, &mut ui);
        if let PanelAction::SaveRules(next) = handle_click(&HitId::RuleRestoreDefaults, &snap, &mut ui) {
            snap.rules = next;
        }

        // Rule search toggle, privacy guard, and privacy-safe tooltip & search matching
        assert!(matches!(
            handle_click_with_privacy(&HitId::RuleSearchToggle, &snap, true, &mut ui),
            PanelAction::ShowToast(_)
        ));
        assert!(!ui.rule_search_open);
        assert_eq!(
            handle_click_with_privacy(&HitId::RuleSearchToggle, &snap, false, &mut ui),
            PanelAction::Redraw
        );
        assert!(ui.rule_search_open);
        let secret_rule = MatchRule {
            id: "user-secret-rule".into(),
            enabled: true,
            builtin: false,
            priority: 95,
            match_app: vec!["SecretVault.exe".into(), "InternalApp.exe".into()],
            match_domain: vec!["vault.secret-corp.internal".into()],
            match_title_contains: vec!["TopSecretDoc".into()],
            match_path: vec![],
            exclude_app: vec!["Safe.exe".into()],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("ProjectX".into()),
            mark_distraction: Some(false),
        };
        let mut r_open = Redactor::new(false, LanguageMode::Zh);
        assert!(rule_matches_search_query(
            &secret_rule,
            &snap.rules,
            "secretvault",
            false,
            false,
            &mut r_open
        ));
        let mut r_priv = Redactor::new(true, LanguageMode::Zh);
        assert!(
            !rule_matches_search_query(
                &secret_rule,
                &snap.rules,
                "secretvault",
                true,
                false,
                &mut r_priv
            ),
            "Privacy Mode search must never match redacted custom rule app names"
        );
        let tip_priv = build_rule_pattern_tooltip(
            &secret_rule,
            true,
            false,
            crate::theme::theme_for(ThemeMode::Paper),
            &mut r_priv,
        );
        for line in &tip_priv {
            let lower = line.text.to_lowercase();
            assert!(!lower.contains("secretvault") && !lower.contains("secret-corp") && !lower.contains("topsecret"));
        }
        assert_eq!(handle_click(&HitId::RuleSearchClear, &snap, &mut ui), PanelAction::Redraw);
        assert!(!ui.rule_search_open && ui.rule_search_query.is_empty());

        // 9. Offscreen visual smoke render at 96 DPI (100%) and 120 DPI (125%) for Preferences,
        //    Rules (collapsed & expanded + search bar + batch header actions), and Categories (with hidden built-in)
        let factories = crate::d2d::D2DFactories::new().expect("d2d init");
        let fonts = crate::d2d::Fonts::new(&factories).expect("fonts init");
        let out = std::env::temp_dir().join(format!("daydial_issue12_{}.png", std::process::id()));
        snap.config.language = LanguageMode::Zh;
        let mut v = crate::panel::PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        v.ui.settings_subpage = SettingsSubpage::Main;
        crate::d2d::render_offscreen_png(&factories, 1300, 850, 120.0, &out, |rt| {
            v.render_to_target(&factories, rt, &fonts, 1040.0, 680.0, &snap);
        })
        .expect("render preferences at 125% scale");
        assert!(v.hits.find_rect(|h| matches!(h, HitId::SettingsUiScaleStep(-5))).is_some());
        assert!(v.hits.find_rect(|h| matches!(h, HitId::SettingsUiScale(0))).is_some());
        assert!(v.hits.find_rect(|h| matches!(h, HitId::SettingsUiScaleStep(5))).is_some());

        v.ui.settings_subpage = SettingsSubpage::RulesStudio;
        v.ui.projects_right_mode = ProjectsRightMode::Rules;
        v.ui.builtin_rules_collapsed = false;
        v.ui.rule_search_open = true;
        crate::d2d::render_offscreen_png(&factories, 1040, 680, 96.0, &out, |rt| {
            v.render_to_target(&factories, rt, &fonts, 1040.0, 680.0, &snap);
        })
        .expect("render rules with search bar & batch built-in header at 100% scale");
        assert!(v.hits.find_rect(|h| matches!(h, HitId::RuleFilterCustomOnly)).is_some());
        assert!(v.hits.find_rect(|h| matches!(h, HitId::RuleToggleBuiltinGroup)).is_some());
        assert!(v.hits.find_rect(|h| matches!(h, HitId::RuleToggleAllBuiltinsEnabled(_))).is_some());
        assert!(v.hits.find_rect(|h| matches!(h, HitId::RuleClearAllBuiltins)).is_some());
        assert!(v.hits.find_rect(|h| matches!(h, HitId::RuleSearchToggle)).is_some());
        assert!(v.hits.find_rect(|h| matches!(h, HitId::RuleSearchClear)).is_some());
        assert!(v.ui.rule_search_edit_rect.is_some());

        v.ui.projects_right_mode = ProjectsRightMode::Categories;
        crate::d2d::render_offscreen_png(&factories, 1040, 680, 96.0, &out, |rt| {
            v.render_to_target(&factories, rt, &fonts, 1040.0, 680.0, &snap);
        })
        .expect("render categories with hidden built-in");
        assert!(v.hits.find_rect(|h| matches!(h, HitId::CategoryToggleHidden(_))).is_some());
        let _ = std::fs::remove_file(&out);
    }
}
