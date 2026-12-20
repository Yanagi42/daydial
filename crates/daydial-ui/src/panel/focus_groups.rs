//! View 3 Full-Width Subpage: Focus Groups Studio (`SettingsSubpage::FocusGroups`)
//! plus shared observed-folder suggestion helpers for the 84px Rules Studio drawer.
//!
//! Enforces DayDial's clean single-source-of-truth boundary:
//! - `Category` / `MatchRule` solely determines each app/site's `FocusRole` (`Deep`/`Neutral`/`Distraction`).
//! - `FocusGroup` is a flat list of non-distracting tools whose hops stay uninterrupted without
//!   mutating global categories, distraction flags, or project attribution.
//! - Clicking a distracting app/site NEVER silently writes global exemption rules; it guides the
//!   user to adjust the item's category in `Rules & Categories` first.
//! - Every path, group name, domain, and title routes through `Redactor` in Privacy Mode (`P`).

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use chrono::NaiveDate;
use daydial_core::analytics::analyze_day;
use daydial_core::demo::{build_demo_today_segments, default_demo_date};
use daydial_core::model::{
    ActivitySegment, Category, CategoryDef, DashboardSnapshot, DomainSource, FocusGroup,
    FocusRole, MatchRule, RuleSelector, RulesConfig, SegmentState, MAX_ENABLED_FOCUS_GROUPS,
};
use daydial_core::privacy::Redactor;
use daydial_core::rules::{
    build_focus_group_id, ensure_builtin_categories, fold_install_folder_for_rule,
    is_browser_exe_ci, is_builtin_rule_modified_from_factory, is_system_os_directory,
    normalize_domain, normalize_win_path_key, remove_focus_group, set_focus_group_enabled,
    split_selector_tokens, upsert_focus_group, RuleEngine,
};
use daydial_core::storage::build_rule_engine_from_snapshot;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;

use crate::d2d::{
    draw_text, fill_circle, fill_round_rect, hit_rect, pop_clip, push_clip, rect_f,
    stroke_round_rect, D2DFactories, DashFonts,
};
use crate::panel::projects::abbreviate_win_path_for_row;
use crate::panel::PanelAction;
use crate::theme::Theme;
use crate::widgets::{
    build_app_or_site_selector_text, draw_back_to_settings_button, draw_card, draw_folder_icon,
    draw_folder_picker_button, draw_h_divider, draw_inset_well, draw_pill_badge,
    draw_primary_button, draw_scrollbar, draw_secondary_button, draw_toggle_switch,
    draw_tooltip_card_near_rect, fmt_duration, is_sentinel_app_exe,
    known_non_system_folders_for_exe, tr, FolderPickTarget, HitId, HitRegistry, PanelUiState,
    SettingsSubpage, TooltipLine,
};

const GUTTER: f32 = 12.0;

#[derive(Clone, PartialEq, Eq)]
struct FocusGroupsCacheKey {
    fingerprint: u64,
    date: String,
    selected_group_id: Option<String>,
    draft_input: String,
    privacy_mode: bool,
    is_en: bool,
    baseline: Option<(String, u32, u32)>,
}

#[derive(Clone)]
struct FocusGroupsCacheValue {
    preview: (u32, u32, u32, u32),
    member_roles: Vec<Option<FocusRole>>,
    quick_chips: Vec<RecentQuickChip>,
}

thread_local! {
    /// Caches expensive per-frame `RuleEngine` builds, member role probes, quick-pick chips,
    /// and today `analyze_day` previews so 60Hz mouse-hover redraws stay zero-cost.
    static FOCUS_GROUPS_RENDER_CACHE: RefCell<Option<(FocusGroupsCacheKey, FocusGroupsCacheValue)>> =
        const { RefCell::new(None) };
}

fn fingerprint_focus_groups_inputs(snapshot: &DashboardSnapshot, ui: &PanelUiState) -> u64 {
    let mut h = DefaultHasher::new();
    snapshot.date.hash(&mut h);
    snapshot.is_demo.hash(&mut h);
    snapshot.day.active_secs.hash(&mut h);
    snapshot.day.deep_focus_secs.hash(&mut h);
    snapshot.day.context_switches.hash(&mut h);
    snapshot.day.timeline.len().hash(&mut h);
    if let Some(last) = snapshot.day.timeline.last() {
        last.start_unix.hash(&mut h);
        last.end_unix.hash(&mut h);
        last.app_exe.hash(&mut h);
    }
    snapshot.day.apps.len().hash(&mut h);
    for a in snapshot.day.apps.iter().take(16) {
        a.app_exe.hash(&mut h);
        a.domain.hash(&mut h);
        a.total_secs.hash(&mut h);
        a.is_distraction.hash(&mut h);
    }
    snapshot
        .period_week
        .as_ref()
        .map(|p| p.apps.len())
        .hash(&mut h);
    snapshot.app_path_dict.len().hash(&mut h);
    snapshot.app_paths.len().hash(&mut h);
    snapshot.config.collector.record_window_titles.hash(&mut h);
    snapshot.config.collector.deep_focus_min_secs.hash(&mut h);
    snapshot.config.collector.deep_focus_grace_secs.hash(&mut h);

    snapshot.rules.categories.len().hash(&mut h);
    for c in &snapshot.rules.categories {
        c.id.hash(&mut h);
        (c.focus_role as u8).hash(&mut h);
        c.hidden.hash(&mut h);
    }
    snapshot.rules.rules.len().hash(&mut h);
    for r in &snapshot.rules.rules {
        r.id.hash(&mut h);
        r.enabled.hash(&mut h);
        r.priority.hash(&mut h);
        (r.assign_category as u8).hash(&mut h);
        r.category_id.hash(&mut h);
        r.mark_distraction.hash(&mut h);
        r.match_app.hash(&mut h);
        r.match_domain.hash(&mut h);
        r.match_path.hash(&mut h);
        r.exclude_path.hash(&mut h);
        r.match_title_contains.hash(&mut h);
    }
    snapshot.rules.focus_groups.len().hash(&mut h);
    for g in &snapshot.rules.focus_groups {
        g.id.hash(&mut h);
        g.enabled.hash(&mut h);
        g.members.len().hash(&mut h);
        for m in &g.members {
            m.format_editor_text().hash(&mut h);
        }
    }
    ui.focus_group_selector_open.hash(&mut h);
    ui.selected_focus_group_id.hash(&mut h);
    h.finish()
}

/// Collects up to `limit` deduplicated `(short_label, dir_token, full_folded_dir)` folder chips
/// for the 84px Rule Editor drawer and FocusGroups quick-pick palette.
pub(crate) fn collect_observed_folder_chips(
    snapshot: &DashboardSnapshot,
    current_pattern: &str,
    limit: usize,
) -> Vec<(String, String, String)> {
    let mut existing_path_keys: Vec<String> = Vec::new();
    for tok in split_selector_tokens(current_pattern) {
        if let Ok(sel) = RuleSelector::parse_editor_text(&tok, false) {
            for p in sel.match_path.iter().chain(sel.exclude_path.iter()) {
                let k = normalize_win_path_key(p);
                if !k.is_empty() && !existing_path_keys.contains(&k) {
                    existing_path_keys.push(k);
                }
            }
        }
    }

    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut push_folded = |folded: String| {
        if out.len() >= limit || folded.trim().is_empty() || is_system_os_directory(&folded) {
            return;
        }
        let key = normalize_win_path_key(&folded);
        if key.is_empty() || existing_path_keys.contains(&key) {
            return;
        }
        existing_path_keys.push(key);
        let leaf_raw = folded
            .rsplit('\\')
            .find(|s| !s.is_empty())
            .unwrap_or(folded.as_str());
        let short_lbl: String = if leaf_raw.chars().count() > 15 {
            let mut s: String = leaf_raw.chars().take(14).collect();
            s.push('…');
            s
        } else {
            leaf_raw.to_string()
        };
        let tok = RuleSelector {
            match_path: vec![folded.clone()],
            ..RuleSelector::default()
        }
        .format_editor_text();
        out.push((short_lbl, tok, folded));
    };

    for app in &snapshot.day.apps {
        for f in known_non_system_folders_for_exe(snapshot, &app.app_exe) {
            push_folded(f);
        }
    }
    for entry in snapshot.app_path_dict.values() {
        if !is_system_os_directory(&entry.path) {
            if let Some(f) = fold_install_folder_for_rule(&entry.path) {
                push_folded(f);
            }
        }
    }
    for path in snapshot.app_paths.values() {
        if !is_system_os_directory(path) {
            if let Some(f) = fold_install_folder_for_rule(path) {
                push_folded(f);
            }
        }
    }
    out
}

fn has_observed_distraction_entry(
    snapshot: &DashboardSnapshot,
    raw_app_exe: &str,
    probe_exe: &str,
    clean_dom: Option<&str>,
) -> bool {
    let trimmed_raw = raw_app_exe.trim();
    let is_virtual_browser =
        trimmed_raw.eq_ignore_ascii_case("@browser") || trimmed_raw.is_empty();
    let is_browser_target = is_virtual_browser || is_browser_exe_ci(probe_exe);
    let norm_dom = clean_dom.map(normalize_domain);

    let observed = snapshot
        .day
        .apps
        .iter()
        .chain(snapshot.period_week.iter().flat_map(|p| p.apps.iter()));
    for app in observed {
        if !app.is_distraction {
            continue;
        }
        match &norm_dom {
            Some(nd) => {
                let app_matches = if is_virtual_browser {
                    is_browser_exe_ci(&app.app_exe)
                        || app.app_exe.trim().eq_ignore_ascii_case("@browser")
                } else {
                    app.app_exe.trim().eq_ignore_ascii_case(probe_exe)
                        || (is_browser_target && is_browser_exe_ci(&app.app_exe))
                };
                let dom_matches = app
                    .domain
                    .as_deref()
                    .is_some_and(|d| !d.trim().is_empty() && normalize_domain(d) == *nd);
                if app_matches && dom_matches {
                    return true;
                }
            }
            None => {
                let no_dom = app.domain.as_deref().is_none_or(|d| d.trim().is_empty());
                let app_matches = if is_virtual_browser {
                    is_browser_exe_ci(&app.app_exe)
                        || app.app_exe.trim().eq_ignore_ascii_case("@browser")
                } else {
                    app.app_exe.trim().eq_ignore_ascii_case(probe_exe)
                };
                if no_dom && app_matches {
                    return true;
                }
            }
        }
    }
    false
}

fn is_exempted_by_explicit_non_distracting_rule(
    snapshot: &DashboardSnapshot,
    seg: &ActivitySegment,
) -> bool {
    const UNMATCHED_PROBE_CAT: &str = "__unmatched_probe__";
    let mut explicit_cfg = snapshot.rules.clone();
    ensure_builtin_categories(&mut explicit_cfg);
    explicit_cfg
        .rules
        .retain(|r| r.enabled && (!r.builtin || is_builtin_rule_modified_from_factory(r)));
    if explicit_cfg.rules.is_empty() {
        return false;
    }
    explicit_cfg.projects.clear();
    explicit_cfg.project_aliases.clear();
    explicit_cfg.categories.push(CategoryDef {
        id: UNMATCHED_PROBE_CAT.to_string(),
        name: UNMATCHED_PROBE_CAT.to_string(),
        short_name: UNMATCHED_PROBE_CAT.to_string(),
        color_key: "rose".to_string(),
        focus_role: FocusRole::Distraction,
        builtin: false,
        hidden: true,
    });
    explicit_cfg.rules.push(MatchRule {
        id: "__probe_unmatched_sentinel__".to_string(),
        priority: i32::MIN,
        enabled: true,
        builtin: true,
        match_app: vec![seg.app.clone()],
        assign_category: Category::CommsChat,
        category_id: Some(UNMATCHED_PROBE_CAT.to_string()),
        mark_distraction: Some(true),
        ..MatchRule::default()
    });
    let explicit_engine = build_rule_engine_from_snapshot(snapshot, explicit_cfg);
    let cls = explicit_engine.classify_meta(seg);
    cls.category_id.as_deref() != Some(UNMATCHED_PROBE_CAT) && !cls.is_distraction
}

fn probe_candidate_classification_with_engine(
    snapshot: &DashboardSnapshot,
    engine: &RuleEngine,
    app_exe: &str,
    domain: Option<&str>,
    display_name: &str,
) -> (FocusRole, bool) {
    let trimmed_exe = app_exe.trim();
    let clean_dom = domain.map(str::trim).filter(|s| !s.is_empty());
    let probe_exe = if trimmed_exe.eq_ignore_ascii_case("@browser")
        || (clean_dom.is_some() && trimmed_exe.is_empty())
    {
        "msedge.exe"
    } else {
        trimmed_exe
    };
    let label = if display_name.trim().is_empty() {
        clean_dom.unwrap_or(probe_exe)
    } else {
        display_name.trim()
    };

    let seg = ActivitySegment {
        v: 1,
        s: 100,
        e: 160,
        app: probe_exe.to_string(),
        name: label.to_string(),
        title: label.to_string(),
        proj: None,
        dom: clean_dom.map(str::to_string),
        src: clean_dom.map(|_| DomainSource::Title),
        cat: None,
        cat_id: None,
        note: None,
        manual: false,
        state: SegmentState::Active,
        path_id: None,
    };
    let cls = engine.classify_meta(&seg);
    if cls.is_distraction {
        return (cls.focus_role, true);
    }

    if clean_dom.is_none() && !probe_exe.is_empty() && snapshot.app_path_dict.len() >= 2 {
        let matching_pids: Vec<_> = snapshot
            .app_path_dict
            .iter()
            .filter(|(_, entry)| entry.exe.trim().eq_ignore_ascii_case(probe_exe))
            .map(|(&pid, _)| pid)
            .collect();
        if matching_pids.len() >= 2
            && matching_pids.into_iter().all(|pid| {
                let mut by_pid = seg.clone();
                by_pid.path_id = Some(pid);
                engine.classify_meta(&by_pid).is_distraction
            })
        {
            return (FocusRole::Distraction, true);
        }
    }

    if has_observed_distraction_entry(snapshot, app_exe, probe_exe, clean_dom)
        && !is_exempted_by_explicit_non_distracting_rule(snapshot, &seg)
    {
        return (FocusRole::Distraction, true);
    }

    (cls.focus_role, false)
}

fn probe_candidate_classification(
    snapshot: &DashboardSnapshot,
    app_exe: &str,
    domain: Option<&str>,
    display_name: &str,
) -> (FocusRole, bool) {
    let engine = build_rule_engine_from_snapshot(snapshot, snapshot.rules.clone());
    probe_candidate_classification_with_engine(snapshot, &engine, app_exe, domain, display_name)
}

pub(crate) fn distraction_blocked_toast(label: &str, is_en: bool) -> String {
    if is_en {
        format!(
            "\"{label}\" is marked as Distraction (Focus Groups never change categories). Update it in Rules & Categories first."
        )
    } else {
        format!(
            "「{label}」当前为分心项，专注组合不会改变分心状态；请先点右上角「分类与规则」改为常规或深度后再加入"
        )
    }
}

fn selectors_match_ci(a: &RuleSelector, b: &RuleSelector) -> bool {
    *a == *b || a.format_editor_text().to_lowercase() == b.format_editor_text().to_lowercase()
}

fn group_contains_selector(group: &FocusGroup, cand: &RuleSelector) -> bool {
    group.members.iter().any(|s| selectors_match_ci(s, cand))
}

fn probe_member_role(
    snapshot: &DashboardSnapshot,
    engine: &RuleEngine,
    sel: &RuleSelector,
) -> Option<FocusRole> {
    if sel.has_path_clause() || sel.as_selector_ref().has_any_exclusion() {
        return None;
    }
    if !sel.match_domain.is_empty() {
        let dom = sel.match_domain[0].as_str();
        let title_hint = sel
            .match_title_contains
            .first()
            .map(String::as_str)
            .unwrap_or(dom);
        let (role, is_dist) = probe_candidate_classification_with_engine(
            snapshot,
            engine,
            "@browser",
            Some(dom),
            title_hint,
        );
        return Some(if is_dist {
            FocusRole::Distraction
        } else {
            role
        });
    }
    if let Some(app) = sel.match_app.first() {
        if !app.eq_ignore_ascii_case("@browser") {
            let title_hint = sel
                .match_title_contains
                .first()
                .map(String::as_str)
                .unwrap_or(app.as_str());
            let (role, is_dist) =
                probe_candidate_classification_with_engine(snapshot, engine, app, None, title_hint);
            return Some(if is_dist {
                FocusRole::Distraction
            } else {
                role
            });
        }
    }
    None
}

fn check_single_target_distraction(
    snapshot: &DashboardSnapshot,
    sel: &RuleSelector,
) -> Option<String> {
    if !sel.match_path.is_empty()
        || !sel.match_title_contains.is_empty()
        || sel.as_selector_ref().has_any_exclusion()
    {
        return None;
    }
    if sel.match_app.len() == 1 && sel.match_domain.is_empty() {
        let exe = &sel.match_app[0];
        let (_, is_dist) = probe_candidate_classification(snapshot, exe, None, exe);
        if is_dist {
            return Some(friendly_exe_short_name(exe).to_string());
        }
    } else if sel.match_domain.len() == 1
        && (sel.match_app.is_empty()
            || (sel.match_app.len() == 1
                && (sel.match_app[0].eq_ignore_ascii_case("@browser")
                    || is_browser_exe_ci(&sel.match_app[0]))))
    {
        let dom = &sel.match_domain[0];
        let target_exe = sel
            .match_app
            .first()
            .map(String::as_str)
            .unwrap_or("@browser");
        let (_, is_dist) = probe_candidate_classification(snapshot, target_exe, Some(dom), dom);
        if is_dist {
            return Some(dom.clone());
        }
    }
    None
}

#[derive(Debug)]
pub(crate) enum CandidateStageOutcome {
    NoSelectedGroup,
    BlockedDistraction {
        label: String,
    },
    AlreadyMember {
        group_name: String,
    },
    Committed {
        next_rules: RulesConfig,
        group_name: String,
    },
}

/// Evaluates and adds a candidate app/site to the selected `FocusGroup` when invoked from
/// Today/Popover `加入专注组合 ›` or a `FocusGroups` quick-pick chip:
/// - If classified as Distraction -> returns `BlockedDistraction` without mutating any rules.
/// - Otherwise -> appends directly to the selected group's flat `members` list in 1 click.
pub(crate) fn stage_candidate_for_selected_focus_group(
    app_exe: &str,
    domain: Option<&str>,
    display_name: &str,
    sel_text: &str,
    snapshot: &DashboardSnapshot,
    ui: &mut PanelUiState,
) -> CandidateStageOutcome {
    let is_en = snapshot.config.language.is_en();
    let clean_dom = domain.map(str::trim).filter(|s| !s.is_empty());
    let (_, is_dist) = probe_candidate_classification(snapshot, app_exe, clean_dom, display_name);
    if is_dist {
        let label = if display_name.trim().is_empty() {
            clean_dom
                .unwrap_or_else(|| friendly_exe_short_name(app_exe))
                .to_string()
        } else {
            display_name.trim().to_string()
        };
        ui.focus_group_selector_open = false;
        ui.focus_group_selector_edit_rect = None;
        return CandidateStageOutcome::BlockedDistraction { label };
    }

    let Some(gid) = ui.selected_focus_group_id.clone() else {
        return CandidateStageOutcome::NoSelectedGroup;
    };
    let Some(group) = snapshot.rules.focus_groups.iter().find(|g| g.id == gid) else {
        return CandidateStageOutcome::NoSelectedGroup;
    };
    let Ok(sel) = RuleSelector::parse_editor_text(sel_text, is_en) else {
        return CandidateStageOutcome::NoSelectedGroup;
    };
    let group_name = group.name.clone();
    ui.focus_group_selector_open = false;
    ui.focus_group_selector_edit_rect = None;
    ui.focus_group_detail_scroll = 0.0;

    if group_contains_selector(group, &sel) {
        return CandidateStageOutcome::AlreadyMember { group_name };
    }

    let mut next_rules = snapshot.rules.clone();
    if let Some(g) = next_rules.focus_groups.iter_mut().find(|g| g.id == gid) {
        g.members.push(sel);
    }
    CandidateStageOutcome::Committed {
        next_rules,
        group_name,
    }
}

fn friendly_exe_short_name(exe: &str) -> &str {
    let t = exe.trim();
    if t.eq_ignore_ascii_case("Code.exe") {
        return "VS Code";
    }
    if t.eq_ignore_ascii_case("WINWORD.EXE") {
        return "Word";
    }
    if t.eq_ignore_ascii_case("wps.exe") {
        return "WPS";
    }
    if t.eq_ignore_ascii_case("WindowsTerminal.exe") {
        return "Terminal";
    }
    if t.eq_ignore_ascii_case("msedge.exe") {
        return "Edge";
    }
    if t.eq_ignore_ascii_case("chrome.exe") {
        return "Chrome";
    }
    t.strip_suffix(".exe")
        .or_else(|| t.strip_suffix(".EXE"))
        .unwrap_or(t)
}

fn format_selector_chip_label(
    sel: &RuleSelector,
    privacy_mode: bool,
    is_en: bool,
    redactor: &mut Redactor,
) -> String {
    if privacy_mode {
        if sel.has_path_clause() {
            return format!("{} {}", tr(is_en, "目录", "Folder"), redactor.path(""));
        }
        if !sel.match_domain.is_empty() {
            let d = redactor.domain(&sel.match_domain[0]);
            if sel
                .match_app
                .first()
                .is_some_and(|a| a.eq_ignore_ascii_case("@browser"))
            {
                return format!("{} · {d}", tr(is_en, "浏览器", "Web"));
            }
            return d;
        }
        return tr(is_en, "<已脱敏成员>", "<redacted>").to_string();
    }

    let is_any_browser = sel
        .match_app
        .first()
        .is_some_and(|a| a.eq_ignore_ascii_case("@browser"));

    if !sel.match_path.is_empty() {
        let abbr = abbreviate_win_path_for_row(&sel.match_path[0]);
        if !sel.match_app.is_empty() && !is_any_browser {
            return format!(
                "{} · {}",
                friendly_exe_short_name(&sel.match_app[0]),
                abbr
            );
        }
        return format!("{} {abbr}", tr(is_en, "目录", "Dir"));
    }
    if is_any_browser && !sel.match_domain.is_empty() {
        let extra = if sel.match_domain.len() > 1 {
            format!(" +{}", sel.match_domain.len() - 1)
        } else {
            String::new()
        };
        return format!("{} · {}{extra}", tr(is_en, "网页", "Web"), sel.match_domain[0]);
    }
    if is_any_browser && !sel.match_title_contains.is_empty() {
        return format!(
            "{} · \"{}\"",
            tr(is_en, "网页", "Web"),
            sel.match_title_contains[0]
        );
    }
    if !sel.match_app.is_empty() && !sel.match_title_contains.is_empty() {
        return format!(
            "{} · \"{}\"",
            friendly_exe_short_name(&sel.match_app[0]),
            sel.match_title_contains[0]
        );
    }
    if !sel.match_domain.is_empty() {
        return sel.match_domain[0].clone();
    }
    if !sel.match_app.is_empty() {
        if is_any_browser {
            return tr(is_en, "所有浏览器", "Any Browser").to_string();
        }
        let first = friendly_exe_short_name(&sel.match_app[0]);
        if sel.match_app.len() > 1 {
            return format!("{first} +{}", sel.match_app.len() - 1);
        }
        return first.to_string();
    }
    if !sel.match_title_contains.is_empty() {
        return format!("\"{}\"", sel.match_title_contains[0]);
    }
    sel.format_editor_text()
}

#[derive(Debug, Clone)]
enum RecentQuickChip {
    AppOrSite {
        label: String,
        tooltip: String,
        app_exe: String,
        domain: Option<String>,
        display_name: String,
        is_distraction: bool,
    },
    Selector {
        label: String,
        tooltip: String,
        selector_text: String,
        is_folder: bool,
    },
}

fn extract_honest_browser_title_keyword(raw_title: &str) -> Option<String> {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip trailing browser suffix (` - Microsoft Edge`, ` - Google Chrome`, ` — Mozilla Firefox`)
    let mut body = trimmed;
    for suffix in [
        " - Microsoft​ Edge",
        " - Microsoft Edge",
        " - Google Chrome",
        " — Mozilla Firefox",
        " - Brave",
        " - Arc",
    ] {
        if let Some(stripped) = body.strip_suffix(suffix) {
            body = stripped.trim();
            break;
        }
    }
    // Prefer stable trailing site/brand segment after ` - ` or ` · ` or ` | `
    for sep in [" - ", " · ", " | ", " — "] {
        if let Some((_, tail)) = body.rsplit_once(sep) {
            let clean = tail.trim();
            let cnt = clean.chars().count();
            if (2..=18).contains(&cnt) {
                return Some(clean.to_string());
            }
        }
    }
    let cnt = body.chars().count();
    if (2..=18).contains(&cnt) {
        Some(body.to_string())
    } else {
        None
    }
}

fn collect_recent_quick_chips(
    snapshot: &DashboardSnapshot,
    engine: &RuleEngine,
    group: &FocusGroup,
    is_en: bool,
) -> Vec<RecentQuickChip> {
    let mut chips: Vec<RecentQuickChip> = Vec::new();
    let mut seen_selectors: Vec<String> = Vec::new();

    let mut already_in_group_or_seen = |sel: &RuleSelector| -> bool {
        let key = sel.format_editor_text().to_lowercase();
        if key.is_empty() || group_contains_selector(group, sel) || seen_selectors.contains(&key) {
            true
        } else {
            seen_selectors.push(key);
            false
        }
    };

    // 1. Recent Desktop Apps & Domain-known Web Sites from Today (and Week fallback)
    let app_sources = snapshot.day.apps.iter().chain(
        snapshot
            .period_week
            .iter()
            .flat_map(|p| p.apps.iter())
            .take(8),
    );
    for app in app_sources {
        if chips.len() >= 10 {
            break;
        }
        let exe = app.app_exe.trim();
        if is_sentinel_app_exe(exe) {
            continue;
        }
        if let Some(ref dom) = app.domain.as_ref().filter(|d| !d.trim().is_empty()) {
            let dom_clean = dom.trim();
            let sel = RuleSelector {
                match_app: vec!["@browser".to_string()],
                match_domain: vec![dom_clean.to_string()],
                ..RuleSelector::default()
            };
            if already_in_group_or_seen(&sel) {
                continue;
            }
            let sel_txt = sel.format_editor_text();
            let mins = (app.total_secs / 60).max(1);
            let (_, is_dist) = probe_candidate_classification_with_engine(
                snapshot,
                engine,
                "@browser",
                Some(dom_clean),
                dom_clean,
            );
            chips.push(RecentQuickChip::AppOrSite {
                label: format!("+ {} {dom_clean}", tr(is_en, "网页", "Web")),
                tooltip: if is_en {
                    format!("{sel_txt} · {mins}m observed")
                } else {
                    format!("{sel_txt} · 今日 {mins}m")
                },
                app_exe: "@browser".to_string(),
                domain: Some(dom_clean.to_string()),
                display_name: dom_clean.to_string(),
                is_distraction: is_dist,
            });
        } else if !is_browser_exe_ci(exe) {
            let sel = RuleSelector {
                match_app: vec![exe.to_string()],
                ..RuleSelector::default()
            };
            if already_in_group_or_seen(&sel) {
                continue;
            }
            let sel_txt = sel.format_editor_text();
            let disp = if app.display_name.trim().is_empty() {
                friendly_exe_short_name(exe).to_string()
            } else {
                app.display_name.clone()
            };
            let (_, is_dist) =
                probe_candidate_classification_with_engine(snapshot, engine, exe, None, &disp);
            chips.push(RecentQuickChip::AppOrSite {
                label: format!("+ {disp}"),
                tooltip: format!("{sel_txt} ({exe})"),
                app_exe: exe.to_string(),
                domain: None,
                display_name: disp,
                is_distraction: is_dist,
            });
        }
    }

    // 2. Honest Browser Title Selectors when `domain == None` (Browser UIA OFF) and titles are recorded
    if snapshot.config.collector.record_window_titles {
        let mut title_secs: Vec<(String, u32)> = Vec::new();
        for blk in &snapshot.day.timeline {
            if is_browser_exe_ci(&blk.app_exe) && blk.domain.is_none() && !blk.is_distraction {
                if let Some(kw) = extract_honest_browser_title_keyword(&blk.title_sample) {
                    if let Some(slot) = title_secs
                        .iter_mut()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&kw))
                    {
                        slot.1 = slot.1.saturating_add(blk.duration_secs);
                    } else {
                        title_secs.push((kw, blk.duration_secs));
                    }
                }
            }
        }
        title_secs.sort_by(|a, b| b.1.cmp(&a.1));
        for (kw, secs) in title_secs.into_iter().take(2) {
            if chips.len() >= 12 {
                break;
            }
            let sel = RuleSelector {
                match_app: vec!["@browser".to_string()],
                match_title_contains: vec![kw.clone()],
                ..RuleSelector::default()
            };
            if already_in_group_or_seen(&sel) {
                continue;
            }
            let mins = (secs / 60).max(1);
            let sel_txt = sel.format_editor_text();
            chips.push(RecentQuickChip::Selector {
                label: if is_en {
                    format!("+ Web \"{kw}\" · {mins}m")
                } else {
                    format!("+ 网页「{kw}」· {mins}m")
                },
                tooltip: sel_txt.clone(),
                selector_text: sel_txt,
                is_folder: false,
            });
        }
    }

    // 3. Smart-Folded Observed Non-System Tool Folders (`dir:...`)
    for (short_lbl, tok, full_dir) in collect_observed_folder_chips(snapshot, "", 3) {
        if chips.len() >= 14 {
            break;
        }
        if let Ok(sel) = RuleSelector::parse_editor_text(&tok, is_en) {
            if already_in_group_or_seen(&sel) {
                continue;
            }
            chips.push(RecentQuickChip::Selector {
                label: format!("+ {short_lbl}"),
                tooltip: format!("{tok}\n{full_dir}"),
                selector_text: tok,
                is_folder: true,
            });
        }
    }

    // Keep immediately addable tools ahead of muted distraction chips for cleaner visual scan.
    chips.sort_by_key(|c| matches!(c, RecentQuickChip::AppOrSite { is_distraction: true, .. }));
    chips
}

fn timeline_to_preview_segments(snapshot: &DashboardSnapshot) -> Vec<ActivitySegment> {
    let mut exe_unique_pid: std::collections::HashMap<String, Option<daydial_core::model::PathId>> =
        std::collections::HashMap::new();
    for (&pid, entry) in &snapshot.app_path_dict {
        let key = entry.exe.trim().to_ascii_lowercase();
        exe_unique_pid
            .entry(key)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(pid));
    }
    snapshot
        .day
        .timeline
        .iter()
        .filter(|b| b.end_unix > b.start_unix || b.end_sod > b.start_sod)
        .map(|b| {
            let (s, e) = if b.end_unix > b.start_unix {
                (b.start_unix, b.end_unix)
            } else {
                (i64::from(b.start_sod), i64::from(b.end_sod))
            };
            let path_id = exe_unique_pid
                .get(&b.app_exe.trim().to_ascii_lowercase())
                .copied()
                .flatten();
            ActivitySegment {
                v: 1,
                s,
                e,
                app: b.app_exe.clone(),
                name: b.app_name.clone(),
                title: b.title_sample.clone(),
                proj: b.project.clone(),
                dom: b.domain.clone(),
                src: b.domain.as_ref().map(|_| DomainSource::Title),
                cat: if b.is_manual { Some(b.category) } else { None },
                cat_id: if b.is_manual {
                    b.category_id.clone()
                } else {
                    None
                },
                note: b.note.clone(),
                manual: b.is_manual,
                state: b.state,
                path_id,
            }
        })
        .collect()
}

/// Computes `(before_deep_secs, after_deep_secs, before_switches, after_switches)` comparing
/// baseline (`focus_groups = []`) vs active `focus_groups` (+ any valid unsaved draft selector
/// currently typed into `focus_group_selector_input`).
fn compute_focus_group_today_preview(
    snapshot: &DashboardSnapshot,
    ui: &PanelUiState,
    is_en: bool,
) -> (u32, u32, u32, u32) {
    let anchor = NaiveDate::parse_from_str(&snapshot.date, "%Y-%m-%d")
        .unwrap_or_else(|_| default_demo_date());

    let draft_sel = if ui.focus_group_selector_open && !ui.focus_group_selector_input.trim().is_empty()
    {
        RuleSelector::parse_editor_text(ui.focus_group_selector_input.trim(), is_en).ok()
    } else {
        None
    };

    let build_engine_for =
        |rules_cfg: RulesConfig| -> RuleEngine { build_rule_engine_from_snapshot(snapshot, rules_cfg) };

    if snapshot.is_demo {
        let segs = build_demo_today_segments(anchor);
        let mut base_cfg = snapshot.rules.clone();
        base_cfg.focus_groups.clear();
        let base_day = analyze_day(
            anchor,
            &segs,
            &build_engine_for(base_cfg),
            &snapshot.config.collector,
        );

        let mut eff_cfg = snapshot.rules.clone();
        if let (Some(sel), Some(gid)) = (draft_sel, ui.selected_focus_group_id.as_deref()) {
            if let Some(g) = eff_cfg.focus_groups.iter_mut().find(|g| g.id == gid) {
                g.members.push(sel);
            }
        }
        let after_day = analyze_day(
            anchor,
            &segs,
            &build_engine_for(eff_cfg),
            &snapshot.config.collector,
        );
        return (
            base_day.deep_focus_secs,
            after_day.deep_focus_secs,
            base_day.context_switches,
            after_day.context_switches,
        );
    }

    let segs_lazy;
    let (base_deep, base_sw) = match &ui.focus_group_today_baseline {
        Some((d, bd, bs)) if d == &snapshot.date => (*bd, *bs),
        _ => {
            if snapshot.rules.focus_groups.is_empty() {
                (snapshot.day.deep_focus_secs, snapshot.day.context_switches)
            } else {
                segs_lazy = timeline_to_preview_segments(snapshot);
                let mut base_cfg = snapshot.rules.clone();
                base_cfg.focus_groups.clear();
                let base_day = analyze_day(
                    anchor,
                    &segs_lazy,
                    &build_engine_for(base_cfg),
                    &snapshot.config.collector,
                );
                (base_day.deep_focus_secs, base_day.context_switches)
            }
        }
    };

    let (after_deep, after_sw) = if let (Some(sel), Some(gid)) =
        (draft_sel, ui.selected_focus_group_id.as_deref())
    {
        let preview_segs = timeline_to_preview_segments(snapshot);
        let mut eff_cfg = snapshot.rules.clone();
        if let Some(g) = eff_cfg.focus_groups.iter_mut().find(|g| g.id == gid) {
            g.members.push(sel);
        }
        let after_day = analyze_day(
            anchor,
            &preview_segs,
            &build_engine_for(eff_cfg),
            &snapshot.config.collector,
        );
        (after_day.deep_focus_secs, after_day.context_switches)
    } else {
        (snapshot.day.deep_focus_secs, snapshot.day.context_switches)
    };

    (base_deep, after_deep, base_sw, after_sw)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_focus_groups_subpage(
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
    let bw = (body.right - body.left).max(320.0);
    let bh = (body.bottom - body.top).max(260.0);
    let mut hover_tip: Option<(D2D_RECT_F, Vec<TooltipLine>)> = None;

    // Auto-select first group when selection is empty or stale
    if !snapshot.rules.focus_groups.is_empty() {
        let valid = ui
            .selected_focus_group_id
            .as_deref()
            .is_some_and(|id| snapshot.rules.focus_groups.iter().any(|g| g.id == id));
        if !valid {
            ui.selected_focus_group_id = snapshot.rules.focus_groups.first().map(|g| g.id.clone());
        }
    } else {
        ui.selected_focus_group_id = None;
    }

    if privacy_mode {
        ui.focus_group_name_open = false;
        ui.focus_group_name_edit_rect = None;
        ui.focus_group_selector_open = false;
        ui.focus_group_selector_edit_rect = None;
    }

    // 1. Top Back & Subpage Header Bar (`26 DIP`)
    let back_h = 26.0;
    let back_w = if is_en { 132.0 } else { 118.0 };
    let back_r = rect_f(body.left, body.top, back_w, back_h);
    draw_back_to_settings_button(rt, fonts, theme, body.left, body.top, back_h, is_en, ui, hits);

    let new_w = if is_en { 108.0 } else { 96.0 };
    let new_r = rect_f(body.right - new_w, body.top, new_w, back_h);
    draw_primary_button(
        rt,
        fonts,
        theme,
        new_r,
        tr(is_en, "+ 新建组合", "+ New Group"),
        !privacy_mode && ui.is_hovered(&new_r),
    );
    hits.push(new_r, HitId::FocusGroupCreateNew);

    let rules_jump_w = if is_en { 126.0 } else { 104.0 };
    let rules_jump_r = rect_f(new_r.left - 8.0 - rules_jump_w, body.top, rules_jump_w, back_h);
    let rules_jump_hov = ui.is_hovered(&rules_jump_r);
    if rules_jump_hov {
        fill_round_rect(rt, rules_jump_r, 6.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "分类与规则 ›", "Rules & Categories ›"),
        &fonts.ui_small_center,
        rules_jump_r,
        if rules_jump_hov { theme.accent } else { theme.sub },
    );
    hits.push(
        rules_jump_r,
        HitId::SettingsSubpage(SettingsSubpage::RulesStudio),
    );

    let title_x = back_r.right + 12.0;
    let title_avail = (rules_jump_r.left - 8.0 - title_x).max(80.0);
    draw_text(
        rt,
        if title_avail >= 330.0 {
            tr(
                is_en,
                "专注组合 · 跨工具来回切换仍计入同一段连续专注",
                "Focus Groups · Cross-tool hops count as one uninterrupted focus flow",
            )
        } else {
            tr(is_en, "专注组合", "Focus Groups")
        },
        &fonts.ui_reg_semi,
        rect_f(title_x, body.top + 2.0, title_avail, 22.0),
        theme.text,
    );

    // 2. Bottom Full-Width Live Today Preview & Boundary Strip (`30 DIP`)
    let strip_h = 30.0;
    let strip_y = body.bottom - strip_h;
    let strip_r = rect_f(body.left, strip_y, bw, strip_h);
    draw_inset_well(rt, strip_r, 8.0, theme);

    // Cache expensive `RuleEngine` + `analyze_day` + quick-pick probes across 60Hz hover redraws.
    let selected_group = ui
        .selected_focus_group_id
        .as_deref()
        .and_then(|id| snapshot.rules.focus_groups.iter().find(|g| g.id == id))
        .cloned();
    let cache_key = FocusGroupsCacheKey {
        fingerprint: fingerprint_focus_groups_inputs(snapshot, ui),
        date: snapshot.date.clone(),
        selected_group_id: ui.selected_focus_group_id.clone(),
        draft_input: if ui.focus_group_selector_open {
            ui.focus_group_selector_input.trim().to_string()
        } else {
            String::new()
        },
        privacy_mode,
        is_en,
        baseline: ui.focus_group_today_baseline.clone(),
    };
    let cached = FOCUS_GROUPS_RENDER_CACHE.with(|cell| {
        if let Some((ref k, ref v)) = *cell.borrow() {
            if *k == cache_key {
                return v.clone();
            }
        }
        let preview = compute_focus_group_today_preview(snapshot, ui, is_en);
        let (member_roles, quick_chips) = if let Some(ref group) = selected_group {
            let role_engine = build_rule_engine_from_snapshot(snapshot, snapshot.rules.clone());
            let roles = group
                .members
                .iter()
                .map(|sel| probe_member_role(snapshot, &role_engine, sel))
                .collect();
            let chips = if privacy_mode {
                Vec::new()
            } else {
                collect_recent_quick_chips(snapshot, &role_engine, group, is_en)
            };
            (roles, chips)
        } else {
            (Vec::new(), Vec::new())
        };
        let val = FocusGroupsCacheValue {
            preview,
            member_roles,
            quick_chips,
        };
        *cell.borrow_mut() = Some((cache_key, val.clone()));
        val
    });
    let (base_deep, after_deep, base_sw, after_sw) = cached.preview;
    let improved = after_deep > base_deep || after_sw < base_sw;
    fill_circle(
        rt,
        strip_r.left + 14.0,
        strip_y + strip_h * 0.5,
        3.5,
        if improved { theme.accent } else { theme.muted },
    );
    let preview_txt = if is_en {
        format!(
            "Today preview: Deep {} → {} · Switches {} → {} · Distractions unchanged",
            fmt_duration(base_deep),
            fmt_duration(after_deep),
            base_sw,
            after_sw
        )
    } else {
        format!(
            "今日预览: 深度专注 {} → {} · 切换 {} → {} · 分心时长不变",
            fmt_duration(base_deep),
            fmt_duration(after_deep),
            base_sw,
            after_sw
        )
    };

    let jump_proj_w = if is_en { 126.0 } else { 104.0 };
    let jump_proj_r = rect_f(
        strip_r.right - 8.0 - jump_proj_w,
        strip_y + 4.0,
        jump_proj_w,
        22.0,
    );
    let jump_proj_hov = ui.is_hovered(&jump_proj_r);
    if jump_proj_hov {
        fill_round_rect(rt, jump_proj_r, 5.0, theme.hover);
    }
    draw_text(
        rt,
        tr(is_en, "设置项目规则 ›", "Set Project Rules ›"),
        &fonts.ui_micro_right,
        rect_f(jump_proj_r.left, jump_proj_r.top, jump_proj_w - 6.0, 22.0),
        if jump_proj_hov { theme.accent } else { theme.sub },
    );
    hits.push(
        jump_proj_r,
        HitId::SettingsSubpage(SettingsSubpage::RulesStudio),
    );

    let note_w = if bw >= 880.0 {
        if is_en { 248.0 } else { 226.0 }
    } else {
        0.0
    };
    if note_w > 0.0 {
        draw_text(
            rt,
            tr(
                is_en,
                "仅影响连续专注与切换，不改项目或敏感项目锁定",
                "Continuity only · project & lock rules untouched",
            ),
            &fonts.ui_micro_right,
            rect_f(jump_proj_r.left - note_w - 4.0, strip_y + 4.0, note_w, 22.0),
            theme.muted,
        );
    }
    let prev_avail_w = (jump_proj_r.left - note_w - 12.0 - (strip_r.left + 24.0)).max(160.0);
    draw_text(
        rt,
        &preview_txt,
        &fonts.ui_small,
        rect_f(strip_r.left + 24.0, strip_y + 4.0, prev_avail_w, 22.0),
        if improved { theme.accent } else { theme.text },
    );

    // 3. Two-Column Studio Body (`left_rect` + `right_rect`)
    let studio_top = body.top + back_h + 8.0;
    let studio_h = (bh - back_h - 8.0 - strip_h - 8.0).max(180.0);
    let left_w = (bw * 0.30).floor().clamp(228.0, 276.0);
    let right_w = (bw - left_w - GUTTER).max(460.0);
    let left_rect = rect_f(body.left, studio_top, left_w, studio_h);
    let right_rect = rect_f(body.left + left_w + GUTTER, studio_top, right_w, studio_h);
    ui.projects_split_x = left_rect.right + GUTTER * 0.5;

    // --- Left Column: Full-Height Group List (`我的组合`) ---
    draw_card(rt, left_rect, 12.0, theme);
    draw_text(
        rt,
        tr(is_en, "我的组合", "My Groups"),
        &fonts.ui_reg_semi,
        rect_f(left_rect.left + 14.0, left_rect.top + 8.0, 110.0, 20.0),
        theme.text,
    );
    let enabled_cnt = snapshot.rules.enabled_focus_group_count();
    let cnt_lbl = if is_en {
        format!("{enabled_cnt}/{MAX_ENABLED_FOCUS_GROUPS} active")
    } else {
        format!("已启用 {enabled_cnt}/{MAX_ENABLED_FOCUS_GROUPS}")
    };
    draw_text(
        rt,
        &cnt_lbl,
        &fonts.ui_micro_right,
        rect_f(left_rect.right - 114.0, left_rect.top + 9.0, 100.0, 18.0),
        if enabled_cnt > 0 {
            theme.accent
        } else {
            theme.muted
        },
    );
    draw_h_divider(
        rt,
        left_rect.left + 1.0,
        left_rect.right - 1.0,
        left_rect.top + 35.0,
        theme.border,
    );

    // Group List Scrollable Viewport (full remaining card height)
    let list_vp = rect_f(
        left_rect.left + 4.0,
        left_rect.top + 38.0,
        left_w - 8.0,
        (left_rect.bottom - 8.0 - (left_rect.top + 38.0)).max(36.0),
    );
    let list_view_h = list_vp.bottom - list_vp.top;
    if snapshot.rules.focus_groups.is_empty() {
        draw_text(
            rt,
            tr(
                is_en,
                "暂未创建专注组合\n点击「+ 新建组合」开始",
                "No Focus Groups yet\nClick '+ New Group' to start",
            ),
            &fonts.ui_small_center,
            list_vp,
            theme.muted,
        );
    } else {
        let row_h = 42.0;
        let content_h = snapshot.rules.focus_groups.len() as f32 * row_h;
        let max_scroll = (content_h - list_view_h).max(0.0);
        ui.focus_group_list_scroll = ui.focus_group_list_scroll.clamp(0.0, max_scroll);
        let mouse_in_list = !ui.has_blocking_modal()
            && ui
                .mouse_dip
                .map(|(mx, my)| hit_rect(&list_vp, mx, my))
                .unwrap_or(false);

        push_clip(rt, list_vp);
        for (idx, g) in snapshot.rules.focus_groups.iter().enumerate() {
            let ry = list_vp.top + idx as f32 * row_h - ui.focus_group_list_scroll;
            if ry + row_h <= list_vp.top + 0.5 || ry >= list_vp.bottom - 0.5 {
                continue;
            }
            let rr = rect_f(list_vp.left + 4.0, ry + 1.0, left_w - 18.0, row_h - 2.0);
            let is_sel = ui.selected_focus_group_id.as_deref() == Some(g.id.as_str());
            let row_hov = mouse_in_list && ui.is_hovered(&rr);
            if is_sel {
                fill_round_rect(rt, rr, 7.0, theme.accent_soft);
                fill_round_rect(
                    rt,
                    rect_f(rr.left + 1.0, rr.top + 7.0, 3.0, row_h - 16.0),
                    1.5,
                    theme.accent,
                );
            } else if row_hov {
                fill_round_rect(rt, rr, 7.0, theme.hover);
            }

            let del_r = rect_f(rr.right - 22.0, ry + 11.0, 18.0, 20.0);
            let del_hov = mouse_in_list && !privacy_mode && ui.is_hovered(&del_r);
            let sw_r = rect_f(del_r.left - 36.0, ry + 12.5, 32.0, 17.0);
            let sw_hov = mouse_in_list && ui.is_hovered(&sw_r);

            let g_disp = redactor.focus_group_name(&g.id, &g.name);
            let txt_w = (sw_r.left - 6.0 - (rr.left + 10.0)).max(60.0);
            draw_text(
                rt,
                &g_disp,
                &fonts.ui_small,
                rect_f(rr.left + 10.0, ry + 4.0, txt_w, 18.0),
                if g.enabled { theme.text } else { theme.muted },
            );
            let sub_meta = if g.members.is_empty() {
                tr(is_en, "暂未添加工具", "No tools yet").to_string()
            } else if is_en {
                let n = g.members.len();
                if n == 1 {
                    "1 tool".to_string()
                } else {
                    format!("{n} tools")
                }
            } else {
                format!("{} 个工具", g.members.len())
            };
            draw_text(
                rt,
                &sub_meta,
                &fonts.ui_micro,
                rect_f(rr.left + 10.0, ry + 21.0, txt_w, 16.0),
                theme.muted,
            );

            draw_toggle_switch(rt, sw_r, g.enabled, sw_hov, theme);
            if del_hov {
                fill_round_rect(rt, del_r, 4.0, theme.danger_soft);
            }
            draw_text(
                rt,
                "×",
                &fonts.ui_small_center,
                del_r,
                if privacy_mode {
                    theme.muted.with_alpha(0.35)
                } else if del_hov {
                    theme.danger
                } else {
                    theme.muted
                },
            );

            if ry + 4.0 >= list_vp.top && ry + row_h - 4.0 <= list_vp.bottom {
                let body_hit = rect_f(rr.left, rr.top, (sw_r.left - rr.left - 2.0).max(40.0), row_h - 2.0);
                hits.push(body_hit, HitId::FocusGroupSelect(g.id.clone()));
                hits.push(sw_r, HitId::FocusGroupToggleEnabled(g.id.clone()));
                hits.push(del_r, HitId::FocusGroupDelete(g.id.clone()));
            }
        }
        pop_clip(rt);
        if content_h > list_view_h + 1.0 {
            draw_scrollbar(
                rt,
                rect_f(left_rect.right - 6.0, list_vp.top, 4.0, list_view_h),
                content_h,
                list_view_h,
                ui.focus_group_list_scroll,
                theme,
            );
        }
    }

    // --- Right Column: Selected Focus Group Detail Studio (or Empty Onboarding) ---
    draw_card(rt, right_rect, 12.0, theme);

    let Some(group) = selected_group else {
        ui.focus_group_name_edit_rect = None;
        ui.focus_group_selector_edit_rect = None;
        let pad_x = right_rect.left + 32.0;
        let inner_w = (right_w - 64.0).max(200.0);
        let cy = right_rect.top + (studio_h * 0.28).clamp(42.0, 112.0);
        draw_text(
            rt,
            tr(
                is_en,
                "按你的真实工作流自由组合工具",
                "Group Tools Around Your Real Workflow",
            ),
            &fonts.ui_brand,
            rect_f(pad_x, cy, inner_w, 26.0),
            theme.text,
        );
        draw_text(
            rt,
            tr(
                is_en,
                "新建组合后，点击下方最近使用的应用、网页或目录即可加入；同组内的非分心工具来回切换，不会打断当前深度专注，也不计入上下文切换。",
                "Create a group and pick recent apps, sites, or folders below — switching between non-distracting tools in the same group keeps Deep Focus unbroken.",
            ),
            &fonts.ui_small,
            rect_f(pad_x, cy + 32.0, inner_w, 42.0),
            theme.sub,
        );
        let cta_w = if is_en { 148.0 } else { 132.0 };
        let cta_r = rect_f(pad_x, cy + 84.0, cta_w, 28.0);
        draw_primary_button(
            rt,
            fonts,
            theme,
            cta_r,
            tr(is_en, "+ 新建专注组合", "+ New Focus Group"),
            !privacy_mode && ui.is_hovered(&cta_r),
        );
        hits.push(cta_r, HitId::FocusGroupCreateNew);
        return;
    };

    // Right Column Top Header (`40 DIP` — unclipped so `FocusGroupName` Win32 EDIT is never clipped)
    let rhdr_y = right_rect.top + 8.0;
    if ui.focus_group_name_open && !privacy_mode {
        let name_in_w = 216.0_f32.min((right_w - 180.0).max(120.0));
        let name_in_r = rect_f(right_rect.left + 14.0, rhdr_y, name_in_w, 24.0);
        fill_round_rect(rt, name_in_r, 5.0, theme.surface);
        stroke_round_rect(rt, name_in_r, 5.0, theme.accent.with_alpha(0.6), 1.0);
        ui.focus_group_name_edit_rect = Some(rect_f(
            name_in_r.left + 6.0,
            name_in_r.top + 2.0,
            name_in_w - 12.0,
            20.0,
        ));
        draw_text(
            rt,
            if ui.focus_group_name_input.trim().is_empty() {
                tr(is_en, "输入组合名称…", "Group name…")
            } else {
                ui.focus_group_name_input.as_str()
            },
            &fonts.ui_small,
            rect_f(name_in_r.left + 8.0, name_in_r.top, name_in_w - 14.0, 24.0),
            if ui.focus_group_name_input.trim().is_empty() {
                theme.muted
            } else {
                theme.text
            },
        );
        let sv_r = rect_f(name_in_r.right + 6.0, rhdr_y, 52.0, 24.0);
        let cn_r = rect_f(sv_r.right + 5.0, rhdr_y, 52.0, 24.0);
        draw_primary_button(
            rt,
            fonts,
            theme,
            sv_r,
            tr(is_en, "保存", "Save"),
            ui.is_hovered(&sv_r),
        );
        draw_secondary_button(
            rt,
            fonts,
            theme,
            cn_r,
            tr(is_en, "取消", "Cancel"),
            ui.is_hovered(&cn_r),
        );
        hits.push(sv_r, HitId::FocusGroupRenameSave);
        hits.push(cn_r, HitId::FocusGroupRenameCancel);
    } else {
        ui.focus_group_name_edit_rect = None;
        let g_title = redactor.focus_group_name(&group.id, &group.name);
        let title_w = (factories.measure_text_width(&g_title, &fonts.ui_brand) + 8.0)
            .clamp(60.0, (right_w - 230.0).max(90.0));
        draw_text(
            rt,
            &g_title,
            &fonts.ui_brand,
            rect_f(right_rect.left + 16.0, rhdr_y, title_w, 24.0),
            theme.text,
        );
        if !privacy_mode {
            let ren_w = if is_en { 62.0 } else { 52.0 };
            let ren_r = rect_f(right_rect.left + 16.0 + title_w + 6.0, rhdr_y + 2.0, ren_w, 20.0);
            let ren_hov = ui.is_hovered(&ren_r);
            fill_round_rect(
                rt,
                ren_r,
                5.0,
                if ren_hov {
                    theme.hover
                } else {
                    theme.surface_subtle
                },
            );
            draw_text(
                rt,
                tr(is_en, "重命名", "Rename"),
                &fonts.ui_micro_center,
                ren_r,
                if ren_hov { theme.text } else { theme.sub },
            );
            hits.push(ren_r, HitId::FocusGroupStartRename);
        }
    }

    let badge_w = if is_en { 126.0 } else { 118.0 };
    let badge_r = rect_f(right_rect.right - 14.0 - badge_w, rhdr_y + 2.0, badge_w, 20.0);
    draw_pill_badge(
        rt,
        fonts,
        badge_r,
        if group.enabled {
            tr(is_en, "● 已启用连续专注", "● Continuity Active")
        } else {
            tr(is_en, "○ 已停用", "○ Disabled")
        },
        if group.enabled {
            theme.accent_soft
        } else {
            theme.surface_subtle
        },
        if group.enabled {
            theme.accent
        } else {
            theme.muted
        },
        None,
    );
    hits.push(badge_r, HitId::FocusGroupToggleEnabled(group.id.clone()));

    draw_h_divider(
        rt,
        right_rect.left + 1.0,
        right_rect.right - 1.0,
        right_rect.top + 40.0,
        theme.border,
    );

    // Right Column Bottom Pinned Advanced Selector Bar (`42 DIP` — unclipped for Win32 EDIT)
    let adv_h = 42.0;
    let adv_top = right_rect.bottom - adv_h;
    draw_h_divider(
        rt,
        right_rect.left + 1.0,
        right_rect.right - 1.0,
        adv_top,
        theme.border,
    );
    let adv_y = adv_top + 9.0;
    let fbtn_w = if right_w < 460.0 {
        28.0
    } else if is_en {
        66.0
    } else {
        56.0
    };
    let fbtn_r = rect_f(right_rect.left + 14.0, adv_y, fbtn_w, 24.0);
    let fbtn_hov = !privacy_mode && ui.is_hovered(&fbtn_r);
    draw_folder_picker_button(
        factories,
        rt,
        fonts,
        theme,
        fbtn_r,
        fbtn_w <= 30.0,
        privacy_mode,
        fbtn_hov,
        is_en,
        theme.surface_subtle,
    );
    hits.push(fbtn_r, HitId::FocusGroupPickFolder);

    let add_btn_w = if is_en { 66.0 } else { 62.0 };
    let add_btn_r = rect_f(right_rect.right - 14.0 - add_btn_w, adv_y, add_btn_w, 24.0);
    draw_primary_button(
        rt,
        fonts,
        theme,
        add_btn_r,
        tr(is_en, "+ 添加", "+ Add"),
        !privacy_mode && ui.is_hovered(&add_btn_r),
    );
    hits.push(add_btn_r, HitId::FocusGroupSelectorAdd);

    let sel_in_x = fbtn_r.right + 6.0;
    let sel_in_w = (add_btn_r.left - 6.0 - sel_in_x).max(90.0);
    let sel_in_r = rect_f(sel_in_x, adv_y, sel_in_w, 24.0);
    fill_round_rect(rt, sel_in_r, 5.0, theme.surface);
    stroke_round_rect(
        rt,
        sel_in_r,
        5.0,
        if ui.focus_group_selector_open && !privacy_mode {
            theme.accent.with_alpha(0.6)
        } else {
            theme.border
        },
        1.0,
    );
    if ui.focus_group_selector_open && !privacy_mode {
        ui.focus_group_selector_edit_rect = Some(rect_f(
            sel_in_r.left + 6.0,
            sel_in_r.top + 2.0,
            sel_in_w - 12.0,
            20.0,
        ));
    } else {
        ui.focus_group_selector_edit_rect = None;
        hits.push(sel_in_r, HitId::FocusGroupSelectorFocus);
    }
    let sel_placeholder = if privacy_mode {
        tr(
            is_en,
            "隐私模式下已锁定选择器输入(按 P 解锁)",
            "Selector input locked in Privacy Mode (press P)",
        )
    } else if ui.focus_group_selector_input.trim().is_empty() {
        tr(
            is_en,
            "高级选择器: app:@browser dom:arxiv.org 或 dir:\"D:\\Work\"",
            "Selector: app:@browser dom:arxiv.org or dir:\"D:\\Work\"",
        )
    } else {
        ui.focus_group_selector_input.as_str()
    };
    draw_text(
        rt,
        sel_placeholder,
        &fonts.mono_small,
        rect_f(sel_in_r.left + 8.0, adv_y, sel_in_w - 14.0, 24.0),
        if privacy_mode || ui.focus_group_selector_input.trim().is_empty() {
            theme.muted
        } else {
            theme.text
        },
    );

    // Right Column Scrollable Middle Viewport (Selected Members + Distraction Helper + Quick Pick)
    let detail_vp = rect_f(
        right_rect.left + 4.0,
        right_rect.top + 43.0,
        right_w - 8.0,
        (adv_top - 3.0 - (right_rect.top + 43.0)).max(60.0),
    );
    let pad_l = right_rect.left + 16.0;
    let max_x = right_rect.right - 18.0;
    let mouse_in_detail = !ui.has_blocking_modal()
        && ui
            .mouse_dip
            .map(|(mx, my)| hit_rect(&detail_vp, mx, my))
            .unwrap_or(false);

    push_clip(rt, detail_vp);
    let mut cur_y = detail_vp.top + 6.0 - ui.focus_group_detail_scroll;

    // Section A: Selected Members (`已选成员`)
    draw_text(
        rt,
        tr(
            is_en,
            "已选成员 · 同组内非分心工具互相切换不断连(工具是否计入深度或分心，统一由「分类与规则」决定)",
            "Members · Non-distracting hops stay continuous (Deep vs Distraction is governed by Rules & Categories)",
        ),
        &fonts.ui_micro,
        rect_f(pad_l, cur_y, max_x - pad_l, 18.0),
        theme.muted,
    );
    cur_y += 22.0;

    let mut cx = pad_l;
    let chip_h = 24.0;
    let member_roles = &cached.member_roles;
    if group.members.is_empty() {
        draw_text(
            rt,
            tr(
                is_en,
                "尚未添加成员，点击下方最近使用的工具即可一键加入",
                "No tools added yet — click any recent tool below to add in 1 click",
            ),
            &fonts.ui_small,
            rect_f(pad_l, cur_y, max_x - pad_l, chip_h),
            theme.muted,
        );
    }
    for (idx, sel) in group.members.iter().enumerate() {
        let m_role = member_roles.get(idx).copied().flatten();
        let is_deep = m_role == Some(FocusRole::Deep);
        let is_dist = m_role == Some(FocusRole::Distraction);
        let base_lbl = format_selector_chip_label(sel, privacy_mode, is_en, redactor);
        let full_lbl = if is_dist {
            format!("{base_lbl} · {}", tr(is_en, "分心", "Distract"))
        } else {
            base_lbl
        };
        let has_folder = sel.has_path_clause();
        let folder_pad = if has_folder { 15.0 } else { 0.0 };
        let text_w = factories.measure_text_width(&full_lbl, &fonts.ui_micro);
        let cw_chip = (text_w + folder_pad + 30.0).clamp(64.0, (max_x - pad_l).max(120.0));
        if cx + cw_chip > max_x && cx > pad_l + 1.0 {
            cx = pad_l;
            cur_y += chip_h + 6.0;
        }
        let chip_r = rect_f(cx, cur_y, cw_chip, chip_h);
        let del_hit = rect_f(chip_r.right - 20.0, cur_y, 20.0, chip_h);
        let chip_hov = mouse_in_detail && ui.is_hovered(&chip_r);
        let del_hov = mouse_in_detail && !privacy_mode && ui.is_hovered(&del_hit);

        fill_round_rect(
            rt,
            chip_r,
            6.0,
            if is_dist {
                theme.surface_subtle
            } else if is_deep {
                theme.accent_soft
            } else if chip_hov {
                theme.hover
            } else {
                theme.surface_subtle
            },
        );
        stroke_round_rect(
            rt,
            chip_r,
            6.0,
            if is_dist {
                theme.amber_text.with_alpha(0.55)
            } else if is_deep {
                theme.accent.with_alpha(0.50)
            } else {
                theme.border
            },
            1.0,
        );
        if has_folder {
            draw_folder_icon(
                factories,
                rt,
                chip_r.left + 12.0,
                cur_y + chip_h * 0.5,
                3.8,
                if is_deep { theme.accent } else { theme.sub },
            );
        }
        draw_text(
            rt,
            &full_lbl,
            &fonts.ui_micro,
            rect_f(
                chip_r.left + 9.0 + folder_pad,
                cur_y,
                (cw_chip - 29.0 - folder_pad).max(24.0),
                chip_h,
            ),
            if is_dist {
                theme.amber_text
            } else if is_deep {
                theme.accent
            } else {
                theme.text
            },
        );
        draw_text(
            rt,
            "×",
            &fonts.ui_micro_center,
            del_hit,
            if privacy_mode {
                theme.muted.with_alpha(0.35)
            } else if del_hov {
                theme.danger
            } else {
                theme.muted
            },
        );
        if chip_hov {
            let tip_sel = if privacy_mode {
                let mut scrubbed = sel.clone();
                redactor.redact_selector_in_place(&mut scrubbed);
                scrubbed.format_editor_text()
            } else {
                sel.format_editor_text()
            };
            let role_note = match m_role {
                Some(FocusRole::Deep) => tr(
                    is_en,
                    "深度分类 · 可开启并延续深度专注(点 × 移出组合)",
                    "Deep category · Starts & sustains Deep Focus (click × to remove)",
                ),
                Some(FocusRole::Neutral) => tr(
                    is_en,
                    "常规分类 · 组内切换可延续当前深度专注(点 × 移出组合)",
                    "Normal category · Sustains active Deep Focus (click × to remove)",
                ),
                Some(FocusRole::Distraction) => tr(
                    is_en,
                    "当前分类为分心 · 组合不会取消分心，请先在「分类与规则」调整",
                    "Currently Distraction · Never rescued by group; adjust in Rules & Categories",
                ),
                None => tr(
                    is_en,
                    "组合成员 · 按匹配到的实际分类决定深度或延续(点 × 移出)",
                    "Group member · Deep vs Normal follows matched category (click × to remove)",
                ),
            };
            hover_tip = Some((
                chip_r,
                vec![
                    TooltipLine::title(role_note),
                    TooltipLine::mono(tip_sel, Some(theme.text)),
                ],
            ));
        }
        let chip_hit = D2D_RECT_F {
            left: chip_r.left.max(detail_vp.left),
            top: chip_r.top.max(detail_vp.top),
            right: chip_r.right.min(detail_vp.right),
            bottom: chip_r.bottom.min(detail_vp.bottom),
        };
        if chip_hit.right > chip_hit.left && chip_hit.bottom > chip_hit.top {
            hits.push(chip_hit, HitId::FocusGroupMemberChip(idx));
        }
        if cur_y + 2.0 >= detail_vp.top && cur_y + chip_h - 2.0 <= detail_vp.bottom {
            hits.push(del_hit, HitId::FocusGroupRemoveMember(idx));
        }
        cx += cw_chip + 6.0;
    }
    cur_y += chip_h + 10.0;

    // Clear, honest hint when a non-empty group contains zero Deep-classified tools
    let all_known_non_deep = !member_roles.is_empty()
        && member_roles.iter().all(|r| r.is_some())
        && !member_roles.iter().any(|r| *r == Some(FocusRole::Deep));
    if all_known_non_deep {
        draw_text(
            rt,
            tr(
                is_en,
                "提示: 当前成员均非「深度」分类，可在已有深度专注时延续计时；需至少包含 1 个「深度」分类工具才会开启深度专注。",
                "Note: No member is in a Deep category yet — they sustain focus, but at least 1 Deep tool is needed to start Deep Focus.",
            ),
            &fonts.ui_micro,
            rect_f(pad_l, cur_y, max_x - pad_l, 30.0),
            theme.amber_text,
        );
        cur_y += 32.0;
    }
    cur_y += 2.0;

    draw_h_divider(rt, pad_l, max_x, cur_y, theme.grid);
    cur_y += 8.0;

    // Section B: Quick Pick from Recent Activity (`从最近使用一键勾选`)
    draw_text(
        rt,
        tr(
            is_en,
            "从最近使用一键勾选(应用 · 网页域名/标题 · 已观测安装目录)",
            "Quick Pick from Recent (Apps · Web domains/titles · Observed tool folders)",
        ),
        &fonts.ui_micro,
        rect_f(pad_l, cur_y, max_x - pad_l, 18.0),
        theme.muted,
    );
    cur_y += 22.0;

    if privacy_mode {
        draw_text(
            rt,
            tr(
                is_en,
                "隐私模式已隐藏最近窗口标题与本地安装目录建议(按 P 解锁后可一键勾选)",
                "Recent window titles & local folders hidden in Privacy Mode (press P to unlock)",
            ),
            &fonts.ui_small,
            rect_f(pad_l, cur_y, max_x - pad_l, 24.0),
            theme.muted,
        );
        cur_y += 28.0;
    } else {
        if !snapshot.config.collector.record_window_titles
            && !snapshot.config.collector.enable_browser_uia
        {
            draw_text(
                rt,
                tr(
                    is_en,
                    "提示: 当前已关闭窗口标题记录与浏览器域名提取，网页无法按站点区分",
                    "Tip: Window titles & Browser UIA are both OFF — web tabs cannot be distinguished by site",
                ),
                &fonts.ui_micro,
                rect_f(pad_l, cur_y, max_x - pad_l, 18.0),
                theme.amber_text,
            );
            cur_y += 20.0;
        }

        let quick_chips = cached.quick_chips;
        if quick_chips.is_empty() {
            draw_text(
                rt,
                tr(
                    is_en,
                    "近期常用工具均已在当前组合中，也可通过底部高级选择器或 [目录…] 添加",
                    "All recent tools are already in this group — use the selector bar below to add more",
                ),
                &fonts.ui_small,
                rect_f(pad_l, cur_y, max_x - pad_l, 22.0),
                theme.muted,
            );
            cur_y += 26.0;
        } else {
            let mut qx = pad_l;
            let qh = 23.0;
            for qc in quick_chips {
                let (lbl, tip, is_dist, is_folder) = match &qc {
                    RecentQuickChip::AppOrSite {
                        label,
                        tooltip,
                        is_distraction,
                        ..
                    } => (
                        if *is_distraction {
                            let bare = label.strip_prefix("+ ").unwrap_or(label);
                            format!("{bare} · {}", tr(is_en, "分心", "Distract"))
                        } else {
                            label.clone()
                        },
                        tooltip.clone(),
                        *is_distraction,
                        false,
                    ),
                    RecentQuickChip::Selector {
                        label,
                        tooltip,
                        is_folder,
                        ..
                    } => (label.clone(), tooltip.clone(), false, *is_folder),
                };
                let fpad = if is_folder { 15.0 } else { 0.0 };
                let qw = (factories.measure_text_width(&lbl, &fonts.ui_micro) + fpad + 20.0)
                    .clamp(58.0, (max_x - pad_l).max(120.0));
                if qx + qw > max_x && qx > pad_l + 1.0 {
                    qx = pad_l;
                    cur_y += qh + 6.0;
                }
                let qr = rect_f(qx, cur_y, qw, qh);
                let qhov = mouse_in_detail && ui.is_hovered(&qr);
                fill_round_rect(
                    rt,
                    qr,
                    5.5,
                    if is_dist {
                        theme.surface_subtle
                    } else if qhov {
                        theme.accent_soft
                    } else {
                        theme.surface
                    },
                );
                stroke_round_rect(
                    rt,
                    qr,
                    5.5,
                    if is_dist {
                        theme.grid
                    } else if qhov {
                        theme.accent.with_alpha(0.55)
                    } else {
                        theme.border
                    },
                    1.0,
                );
                if is_folder {
                    draw_folder_icon(
                        factories,
                        rt,
                        qr.left + 11.5,
                        cur_y + qh * 0.5,
                        3.6,
                        if qhov { theme.accent } else { theme.muted },
                    );
                }
                draw_text(
                    rt,
                    &lbl,
                    &fonts.ui_micro,
                    rect_f(qr.left + 9.0 + fpad, cur_y, qw - 15.0 - fpad, qh),
                    if is_dist {
                        theme.muted
                    } else if qhov {
                        theme.accent
                    } else {
                        theme.sub
                    },
                );
                if qhov {
                    let tip_lines = if is_dist {
                        vec![
                            TooltipLine::title(tr(
                                is_en,
                                "当前为分心项 · 请先在右上角「分类与规则」改为常规或深度",
                                "Distraction · Change category in Rules & Categories before adding",
                            )),
                            TooltipLine::mono(tip, Some(theme.muted)),
                        ]
                    } else {
                        vec![TooltipLine::mono(tip, Some(theme.text))]
                    };
                    hover_tip = Some((qr, tip_lines));
                }
                if cur_y + 2.0 >= detail_vp.top && cur_y + qh - 2.0 <= detail_vp.bottom {
                    match qc {
                        RecentQuickChip::AppOrSite {
                            app_exe,
                            domain,
                            display_name,
                            ..
                        } => {
                            hits.push(
                                qr,
                                HitId::FocusGroupQuickAddApp {
                                    app_exe,
                                    domain,
                                    display_name,
                                },
                            );
                        }
                        RecentQuickChip::Selector { selector_text, .. } => {
                            hits.push(qr, HitId::FocusGroupQuickAddSelector(selector_text));
                        }
                    }
                }
                qx += qw + 6.0;
            }
            cur_y += qh + 10.0;
        }
    }

    pop_clip(rt);

    let detail_view_h = detail_vp.bottom - detail_vp.top;
    let detail_content_h =
        (cur_y + ui.focus_group_detail_scroll - detail_vp.top).max(detail_view_h);
    let max_detail_scroll = (detail_content_h - detail_view_h).max(0.0);
    ui.focus_group_detail_scroll = ui.focus_group_detail_scroll.clamp(0.0, max_detail_scroll);
    if detail_content_h > detail_view_h + 1.0 {
        draw_scrollbar(
            rt,
            rect_f(right_rect.right - 6.0, detail_vp.top, 4.0, detail_view_h),
            detail_content_h,
            detail_view_h,
            ui.focus_group_detail_scroll,
            theme,
        );
    }

    if ui.cat_picker.is_none() && ui.proj_picker.is_none() && !ui.has_blocking_modal() {
        if let Some((anchor_r, lines)) = hover_tip {
            draw_tooltip_card_near_rect(factories, rt, fonts, theme, anchor_r, body, &lines);
        }
    }
}

/// Handles all `HitId::FocusGroup*` interactions inside `SettingsSubpage::FocusGroups`.
pub(crate) fn handle_focus_group_click(
    hit: &HitId,
    snapshot: &DashboardSnapshot,
    privacy_mode: bool,
    ui: &mut PanelUiState,
) -> PanelAction {
    let is_en = snapshot.config.language.is_en();

    let privacy_guard_msg = || {
        PanelAction::ShowToast(
            tr(
                is_en,
                "隐私模式下不可修改专注组合成员，请先按 P 解锁",
                "Unlock Privacy Mode (P) before editing Focus Groups",
            )
            .into(),
        )
    };

    match hit {
        HitId::FocusGroupSelect(gid) => {
            if ui.selected_focus_group_id.as_deref() != Some(gid.as_str()) {
                ui.bump_editor_generation();
                ui.selected_focus_group_id = Some(gid.clone());
                ui.focus_group_detail_scroll = 0.0;
                ui.focus_group_name_open = false;
                ui.focus_group_name_edit_rect = None;
                ui.focus_group_selector_open = false;
                ui.focus_group_selector_edit_rect = None;
            }
            PanelAction::Redraw
        }
        HitId::FocusGroupToggleEnabled(gid) => {
            let mut next_rules = snapshot.rules.clone();
            let cur_en = next_rules
                .focus_groups
                .iter()
                .find(|g| g.id == *gid)
                .is_some_and(|g| g.enabled);
            match set_focus_group_enabled(&mut next_rules, gid, !cur_en) {
                Ok(true) => PanelAction::SaveRules(next_rules),
                Ok(false) => PanelAction::Redraw,
                Err(_) => PanelAction::ShowToast(
                    tr(
                        is_en,
                        "最多同时启用 32 个专注组合，请先停用其他组合",
                        "Up to 32 Focus Groups can be enabled at once",
                    )
                    .into(),
                ),
            }
        }
        HitId::FocusGroupDelete(gid) => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            let mut next_rules = snapshot.rules.clone();
            if remove_focus_group(&mut next_rules, gid) {
                ui.bump_editor_generation();
                if ui.selected_focus_group_id.as_deref() == Some(gid.as_str()) {
                    ui.selected_focus_group_id =
                        next_rules.focus_groups.first().map(|g| g.id.clone());
                }
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::FocusGroupCreateNew => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            let base = tr(is_en, "自定义组合", "Custom Group");
            let mut name = base.to_string();
            let mut n = snapshot.rules.focus_groups.len() + 1;
            while snapshot
                .rules
                .focus_groups
                .iter()
                .any(|g| g.name.trim().eq_ignore_ascii_case(&name))
            {
                name = format!("{base} {n}");
                n += 1;
            }
            let id = build_focus_group_id(&format!("new:{name}:{n}"), &snapshot.rules.focus_groups);

            let mut members: Vec<RuleSelector> = Vec::new();
            let staged_raw = ui.focus_group_selector_input.trim().to_string();
            if !staged_raw.is_empty() {
                if let Ok(sel) = RuleSelector::parse_editor_text(&staged_raw, is_en) {
                    ui.focus_group_selector_input.clear();
                    if check_single_target_distraction(snapshot, &sel).is_none() {
                        members.push(sel);
                    }
                }
            }

            let enabled = snapshot.rules.enabled_focus_group_count() < MAX_ENABLED_FOCUS_GROUPS;
            let group = FocusGroup {
                id: id.clone(),
                name: name.clone(),
                enabled,
                members,
            };
            let mut next_rules = snapshot.rules.clone();
            if upsert_focus_group(&mut next_rules, group).is_err() {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "最多同时启用 32 个专注组合",
                        "Maximum 32 enabled Focus Groups reached",
                    )
                    .into(),
                );
            }
            ui.bump_editor_generation();
            ui.selected_focus_group_id = Some(id);
            ui.focus_group_detail_scroll = 0.0;
            ui.focus_group_name_open = true;
            ui.focus_group_name_input = name;
            ui.focus_group_selector_open = false;
            ui.focus_group_selector_edit_rect = None;
            PanelAction::SaveRules(next_rules)
        }
        HitId::FocusGroupStartRename => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            if let Some(g) = ui
                .selected_focus_group_id
                .as_deref()
                .and_then(|id| snapshot.rules.focus_groups.iter().find(|g| g.id == id))
            {
                ui.bump_editor_generation();
                ui.focus_group_selector_open = false;
                ui.focus_group_selector_edit_rect = None;
                ui.focus_group_name_open = true;
                ui.focus_group_name_input = g.name.clone();
                return PanelAction::Redraw;
            }
            PanelAction::None
        }
        HitId::FocusGroupRenameCancel => {
            ui.bump_editor_generation();
            ui.focus_group_name_open = false;
            ui.focus_group_name_input.clear();
            ui.focus_group_name_edit_rect = None;
            PanelAction::Redraw
        }
        HitId::FocusGroupRenameSave => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            let clean = ui.focus_group_name_input.trim().to_string();
            if clean.is_empty() {
                return PanelAction::ShowToast(
                    tr(is_en, "专注组合名称不能为空", "Group name cannot be empty").into(),
                );
            }
            let Some(gid) = ui.selected_focus_group_id.clone() else {
                return PanelAction::None;
            };
            let mut next_rules = snapshot.rules.clone();
            if let Some(g) = next_rules.focus_groups.iter_mut().find(|g| g.id == gid) {
                g.name = clean.chars().take(32).collect();
                ui.bump_editor_generation();
                ui.focus_group_name_open = false;
                ui.focus_group_name_input.clear();
                ui.focus_group_name_edit_rect = None;
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::FocusGroupRemoveMember(index) => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            let Some(gid) = ui.selected_focus_group_id.clone() else {
                return PanelAction::None;
            };
            let mut next_rules = snapshot.rules.clone();
            let Some(g) = next_rules.focus_groups.iter_mut().find(|g| g.id == gid) else {
                return PanelAction::None;
            };
            if *index < g.members.len() {
                g.members.remove(*index);
                return PanelAction::SaveRules(next_rules);
            }
            PanelAction::None
        }
        HitId::FocusGroupQuickAddApp {
            app_exe,
            domain,
            display_name,
        } => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            let sel_text = build_app_or_site_selector_text(app_exe, domain.as_deref());
            match stage_candidate_for_selected_focus_group(
                app_exe,
                domain.as_deref(),
                display_name,
                &sel_text,
                snapshot,
                ui,
            ) {
                CandidateStageOutcome::Committed { next_rules, .. } => {
                    PanelAction::SaveRules(next_rules)
                }
                CandidateStageOutcome::BlockedDistraction { label } => {
                    PanelAction::ShowToast(distraction_blocked_toast(&label, is_en))
                }
                CandidateStageOutcome::AlreadyMember { .. } => PanelAction::Redraw,
                CandidateStageOutcome::NoSelectedGroup => PanelAction::None,
            }
        }
        HitId::FocusGroupQuickAddSelector(sel_text) => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            let Ok(sel) = RuleSelector::parse_editor_text(sel_text, is_en) else {
                return PanelAction::None;
            };
            let Some(gid) = ui.selected_focus_group_id.clone() else {
                return PanelAction::None;
            };
            if let Some(label) = check_single_target_distraction(snapshot, &sel) {
                return PanelAction::ShowToast(distraction_blocked_toast(&label, is_en));
            }
            let mut next_rules = snapshot.rules.clone();
            let Some(g) = next_rules.focus_groups.iter_mut().find(|g| g.id == gid) else {
                return PanelAction::None;
            };
            if group_contains_selector(g, &sel) {
                return PanelAction::Redraw;
            }
            g.members.push(sel);
            PanelAction::SaveRules(next_rules)
        }
        HitId::FocusGroupSelectorFocus => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            ui.bump_editor_generation();
            ui.focus_group_name_open = false;
            ui.focus_group_name_edit_rect = None;
            ui.focus_group_selector_open = true;
            PanelAction::Redraw
        }
        HitId::FocusGroupPickFolder => {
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
            PanelAction::PickFolder(FolderPickTarget::FocusGroupSelector)
        }
        HitId::FocusGroupSelectorAdd => {
            if privacy_mode {
                return privacy_guard_msg();
            }
            let raw = ui.focus_group_selector_input.trim().to_string();
            if raw.is_empty() {
                ui.bump_editor_generation();
                ui.focus_group_selector_open = true;
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "请输入选择器(如 app:@browser dom:arxiv.org 或 dir:\"D:\\Work\")",
                        "Enter a selector (e.g. app:@browser dom:arxiv.org or dir:\"D:\\Work\")",
                    )
                    .into(),
                );
            }
            let sel = match RuleSelector::parse_editor_text(&raw, is_en) {
                Ok(s) => s,
                Err(msg) => return PanelAction::ShowToast(msg),
            };
            let Some(gid) = ui.selected_focus_group_id.clone() else {
                return PanelAction::ShowToast(
                    tr(
                        is_en,
                        "请先选择或创建一个专注组合",
                        "Select or create a Focus Group first",
                    )
                    .into(),
                );
            };

            if let Some(label) = check_single_target_distraction(snapshot, &sel) {
                ui.focus_group_selector_input.clear();
                ui.focus_group_selector_open = false;
                ui.focus_group_selector_edit_rect = None;
                return PanelAction::ShowToast(distraction_blocked_toast(&label, is_en));
            }

            let mut next_rules = snapshot.rules.clone();
            let Some(g) = next_rules.focus_groups.iter_mut().find(|g| g.id == gid) else {
                return PanelAction::None;
            };
            if !group_contains_selector(g, &sel) {
                g.members.push(sel);
            }
            ui.bump_editor_generation();
            ui.focus_group_selector_input.clear();
            ui.focus_group_selector_open = false;
            ui.focus_group_selector_edit_rect = None;
            PanelAction::SaveRules(next_rules)
        }
        _ => PanelAction::None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use daydial_core::demo::{build_demo_snapshot, default_demo_date};
    use daydial_core::model::{
        AppPathDictEntry, DashboardTab, LanguageMode, PathId, ThemeMode, MAX_ENABLED_FOCUS_GROUPS,
    };

    use super::*;
    use crate::d2d::{D2DFactories, Fonts};
    use crate::panel::test_support::render_panel_shot;
    use crate::panel::{projects, PanelMode, PanelView};
    use crate::widgets::{CategoryPickerState, CategoryPickerTarget};

    #[test]
    fn selector_lexer_folder_draft_opaque_ids_and_dedup_folder_pick_end_to_end() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);

        // 1. Compound `dir:"..."` + `.exe` + UNC + `!dir:` round-trip -> priority 1200 & opaque ID
        let mut ui = PanelUiState::default();
        ui.settings_subpage = SettingsSubpage::RulesStudio;
        ui.rule_editor_open = true;
        ui.rule_editor_pattern =
            r#"dir:"C:\Users\secret_alice\My Projects\" python.exe !dir:"\\nas\Share\Temp""#
                .into();
        let act = projects::handle_click_with_privacy(&HitId::RuleEditorSave, &snap, false, &mut ui);
        let saved_rule = match act {
            PanelAction::SaveRules(next) => {
                snap.rules = next;
                snap.rules
                    .rules
                    .iter()
                    .find(|r| r.id.starts_with("user-rule-"))
                    .expect("opaque user-rule-<fnv32> created")
                    .clone()
            }
            other => panic!("expected SaveRules, got {other:?}"),
        };
        assert_eq!(saved_rule.priority, 1200, "compound app+dir rule gets priority 1200");
        assert!(
            !saved_rule.id.to_lowercase().contains("secret_alice")
                && !saved_rule.id.to_lowercase().contains("projects")
                && !saved_rule.id.to_lowercase().contains("nas"),
            "opaque rule ID must never leak username or path: {}",
            saved_rule.id
        );
        assert_eq!(saved_rule.match_app, vec!["python.exe"]);
        assert_eq!(
            saved_rule.match_path,
            vec![r"C:\Users\secret_alice\My Projects"]
        );
        assert_eq!(saved_rule.exclude_path, vec![r"\\nas\Share\Temp"]);

        // 2. Single-path Scoop folding & multi-path observed folder chip detection (isolate from demo dict)
        let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        snap.app_path_dict.clear();
        snap.app_paths.insert(
            "obsidian.exe".into(),
            r"C:\Users\secret_alice\scoop\apps\obsidian\current\Obsidian.exe".into(),
        );
        assert_eq!(
            known_non_system_folders_for_exe(&snap, "Obsidian.exe"),
            vec![r"C:\Users\secret_alice\scoop\apps\obsidian".to_string()]
        );

        // Multi-path (`>= 2` paths) produces 2 distinct folded folders & observed suggestion chips
        snap.app_path_dict.insert(
            PathId::new(101).unwrap(),
            AppPathDictEntry {
                exe: "python.exe".into(),
                path: r"D:\Work\proj-a\.venv\Scripts\python.exe".into(),
                real: None,
            },
        );
        snap.app_path_dict.insert(
            PathId::new(102).unwrap(),
            AppPathDictEntry {
                exe: "python.exe".into(),
                path: r"D:\Side\game-bot\venv\Scripts\python.exe".into(),
                real: None,
            },
        );
        assert_eq!(known_non_system_folders_for_exe(&snap, "python.exe").len(), 2);
        let chips = collect_observed_folder_chips(&snap, "", 4);
        assert!(chips.len() >= 2, "expected >= 2 observed folder chips, got {chips:?}");

        view.ui.settings_subpage = SettingsSubpage::RulesStudio;
        view.ui.rule_editor_open = true;
        view.ui.rule_editor_pattern = "python.exe".into();

        // `append_picked_folder` deduplicates case-insensitively and folds Squirrel/Electron `app-1.2.3`
        assert!(view.append_picked_folder(
            FolderPickTarget::RuleEditor,
            Path::new(r"C:\Users\alice\AppData\Local\Discord\app-1.0.9015"),
        ));
        assert!(view
            .ui
            .rule_editor_pattern
            .contains(r"dir:C:\Users\alice\AppData\Local\Discord"));
        assert!(
            !view.append_picked_folder(
                FolderPickTarget::RuleEditor,
                Path::new(r"c:\users\alice\appdata\local\discord"),
            ),
            "case-insensitive duplicate folder pick must be ignored"
        );

        // Turning ON Privacy Mode (`P`) closes sensitive editors, clears plaintext drafts, and bumps `editor_generation`
        let gen_before = view.ui.editor_generation;
        let _ = view.on_key_down(b'P' as u16, false, &snap);
        // Note: while rule_editor_open is true, single-key P is guarded in `on_key_down` (typed into EDIT),
        // whereas global hotkey / Top Chrome TogglePrivacy button calls `close_sensitive_editors`:
        view.privacy_mode = true;
        view.ui.close_sensitive_editors();
        assert!(view.ui.editor_generation > gen_before);
        assert!(!view.ui.rule_editor_open);
        assert!(view.ui.rule_editor_pattern.is_empty());
        assert!(
            !view.append_picked_folder(FolderPickTarget::RuleEditor, Path::new(r"D:\Secret")),
            "append_picked_folder must reject paths while privacy_mode is true"
        );
    }

    #[test]
    fn focus_groups_flat_members_no_implicit_exemption_cap_and_privacy_smoke() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        assert!(
            snap.rules.focus_groups.is_empty(),
            "focus_groups defaults to empty Vec (no hardcoded templates)"
        );

        let mut ui = PanelUiState::default();
        ui.settings_subpage = SettingsSubpage::FocusGroups;

        // 1. `+ 新建组合` (`FocusGroupCreateNew`) creates an opaque `fg-<hex>` ID with empty flat `members`
        match handle_focus_group_click(&HitId::FocusGroupCreateNew, &snap, false, &mut ui) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected SaveRules on FocusGroupCreateNew, got {other:?}"),
        }
        assert_eq!(snap.rules.focus_groups.len(), 1);
        let gid = snap.rules.focus_groups[0].id.clone();
        assert!(gid.starts_with("fg-") && !gid.contains("自定义"));
        assert!(
            snap.rules.focus_groups[0].members.is_empty(),
            "new FocusGroup must start clean and empty without hardcoded Code.exe"
        );

        // Add 3 flat non-distracting tools via 1-click quick-add (no anchor/companion role distinction)
        for (exe, dom, disp) in [
            ("Obsidian.exe", None, "Obsidian"),
            ("WINWORD.EXE", None, "Word"),
            ("@browser", Some("arxiv.org"), "arxiv.org"),
        ] {
            match handle_focus_group_click(
                &HitId::FocusGroupQuickAddApp {
                    app_exe: exe.into(),
                    domain: dom.map(Into::into),
                    display_name: disp.into(),
                },
                &snap,
                false,
                &mut ui,
            ) {
                PanelAction::SaveRules(next) => snap.rules = next,
                other => panic!("expected 1-click SaveRules on quick-add, got {other:?}"),
            }
        }
        assert_eq!(snap.rules.focus_groups[0].members.len(), 3);

        // 2. Clicking a distracting app (`Feishu.exe` or `bilibili.com`) shows calm guidance toast
        //    and NEVER mutates global `rules.rules` or adds a member!
        let rules_before = snap.rules.rules.clone();
        let members_before = snap.rules.focus_groups[0].members.len();
        for (exe, dom, disp) in [
            ("Feishu.exe", None, "飞书"),
            ("@browser", Some("bilibili.com"), "bilibili.com"),
        ] {
            let act = handle_focus_group_click(
                &HitId::FocusGroupQuickAddApp {
                    app_exe: exe.into(),
                    domain: dom.map(Into::into),
                    display_name: disp.into(),
                },
                &snap,
                false,
                &mut ui,
            );
            assert!(
                matches!(act, PanelAction::ShowToast(_)),
                "clicking distracting {disp} must show guidance toast without mutating rules, got {act:?}"
            );
        }
        assert_eq!(
            snap.rules.rules, rules_before,
            "FocusGroup UI must NEVER implicitly mutate global MatchRules"
        );
        assert_eq!(
            snap.rules.focus_groups[0].members.len(),
            members_before,
            "distracting items must never be added into FocusGroup members"
        );

        // 3. Removing members works cleanly down to empty without artificial anchor locks
        match handle_focus_group_click(&HitId::FocusGroupRemoveMember(0), &snap, false, &mut ui) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected SaveRules on member remove, got {other:?}"),
        }
        assert_eq!(snap.rules.focus_groups[0].members.len(), 2);

        // 4. Enforce 32 enabled groups cap cleanly
        while snap.rules.focus_groups.len() < MAX_ENABLED_FOCUS_GROUPS {
            let idx = snap.rules.focus_groups.len() + 1;
            snap.rules.focus_groups.push(FocusGroup {
                id: format!("fg-cap-{idx:02x}"),
                name: format!("Group {idx}"),
                enabled: true,
                members: vec![RuleSelector {
                    match_app: vec!["Code.exe".into()],
                    ..RuleSelector::default()
                }],
            });
        }
        snap.rules.focus_groups.push(FocusGroup {
            id: "fg-cap-33".into(),
            name: "Group 33".into(),
            enabled: false,
            members: vec![RuleSelector {
                match_app: vec!["Code.exe".into()],
                ..RuleSelector::default()
            }],
        });
        assert!(matches!(
            handle_focus_group_click(
                &HitId::FocusGroupToggleEnabled("fg-cap-33".into()),
                &snap,
                false,
                &mut ui,
            ),
            PanelAction::ShowToast(_)
        ));

        // 5. Category Picker contextual entries (`CatPickerFolderRule` & `CatPickerAddToFocusGroup`) from Popover mode
        snap.rules.focus_groups.truncate(2);
        snap.app_paths.insert(
            "code.exe".into(),
            r"D:\Tools\Microsoft VS Code\Code.exe".into(),
        );
        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");
        let mut pop_view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        pop_view.set_mode(PanelMode::Popover);
        pop_view.ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::TodayApp {
                app_exe: "Code.exe".into(),
                domain: None,
                display_name: "VS Code".into(),
            },
            anchor: rect_f(220.0, 180.0, 64.0, 20.0),
            current_cat_id: "engineering".into(),
        });
        render_panel_shot(&factories, &fonts, &mut pop_view, &snap, 440.0, 520.0, 96.0, "fg-pop.png");
        assert!(pop_view
            .hits
            .has_hit(|h| matches!(h, HitId::CatPickerSetScope(_))));
        assert!(pop_view
            .hits
            .has_hit(|h| matches!(h, HitId::CatPickerManageFolders)));
        assert!(pop_view
            .hits
            .has_hit(|h| matches!(h, HitId::CatPickerAddToFocusGroup)));

        // Offscreen render smoke across Empty Onboarding, Light, Dark, 840x540, English, and Privacy Mode (`P`)
        {
            let mut empty_s = snap.clone();
            empty_s.rules.focus_groups.clear();
            let mut v_empty = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
            v_empty.ui.settings_subpage = SettingsSubpage::FocusGroups;
            render_panel_shot(&factories, &fonts, &mut v_empty, &empty_s, 1040.0, 680.0, 96.0, "fg-empty.png");
            assert!(v_empty
                .hits
                .has_hit(|h| matches!(h, HitId::FocusGroupCreateNew)));
        }
        for (theme, priv_mode, lang, w, h) in [
            (ThemeMode::Paper, false, LanguageMode::Zh, 1040.0, 680.0),
            (ThemeMode::Obsidian, false, LanguageMode::Zh, 1040.0, 680.0),
            (ThemeMode::Paper, false, LanguageMode::En, 840.0, 540.0),
            (ThemeMode::Obsidian, true, LanguageMode::Zh, 1040.0, 680.0),
        ] {
            let mut s = snap.clone();
            s.config.language = lang;
            let mut v = PanelView::new(DashboardTab::Projects, theme, priv_mode);
            v.ui.settings_subpage = SettingsSubpage::FocusGroups;
            render_panel_shot(&factories, &fonts, &mut v, &s, w, h, 96.0, "fg-smoke.png");
        }
    }

    #[test]
    fn focus_groups_folder_and_browser_distraction_guard_plus_one_click_draft_commit() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        ensure_builtin_categories(&mut snap.rules);

        // Empty `focus_groups` onboarding: `open_focus_group_draft` prefills bottom input ONLY when no group exists yet,
        // and clicking `+ 新建组合` (`FocusGroupCreateNew`) carries that staged tool into flat `members`!
        let mut empty_view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        let empty_act = empty_view.open_focus_group_draft("Apifox.exe", None, "Apifox", &snap);
        assert!(matches!(empty_act, PanelAction::OpenFocusGroupDraft { .. }));
        assert_eq!(empty_view.active_tab, DashboardTab::Projects);
        assert_eq!(empty_view.ui.settings_subpage, SettingsSubpage::FocusGroups);
        assert!(empty_view.ui.focus_group_selector_open);
        assert_eq!(empty_view.ui.focus_group_selector_input, "Apifox.exe");

        // Create initial FocusGroup from `empty_view.ui` -> automatically adopts `Apifox.exe`
        let mut ui = empty_view.ui;
        match handle_focus_group_click(&HitId::FocusGroupCreateNew, &snap, false, &mut ui) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected SaveRules on FocusGroupCreateNew, got {other:?}"),
        }
        let gid = snap.rules.focus_groups[0].id.clone();
        ui.selected_focus_group_id = Some(gid.clone());
        assert_eq!(
            snap.rules.focus_groups[0].members,
            vec![RuleSelector {
                match_app: vec!["Apifox.exe".into()],
                ..RuleSelector::default()
            }]
        );

        // (a) Folder-only distraction (`D:\SteamLibrary\steamapps\common` -> `games_play`, priority 1000):
        //     Clicking quick-pick chip OR manual selector rejects with guidance toast and NEVER mutates rules!
        snap.rules.rules.push(MatchRule {
            id: "user-rule-steam-folder".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_path: vec![r"D:\SteamLibrary\steamapps\common".into()],
            assign_category: Category::Uncategorized,
            category_id: Some("games_play".into()),
            mark_distraction: Some(true),
            ..MatchRule::default()
        });
        snap.app_path_dict.insert(
            PathId::new(901).unwrap(),
            AppPathDictEntry {
                exe: "eldenring.exe".into(),
                path: r"D:\SteamLibrary\steamapps\common\ELDEN RING\Game\eldenring.exe".into(),
                real: None,
            },
        );
        snap.app_paths.insert(
            "balatro.exe".into(),
            r"D:\SteamLibrary\steamapps\common\Balatro\Balatro.exe".into(),
        );

        let rules_snapshot_before = snap.rules.rules.clone();
        ui.focus_group_selector_open = false;
        ui.focus_group_selector_input.clear();
        assert!(matches!(
            handle_focus_group_click(
                &HitId::FocusGroupQuickAddApp {
                    app_exe: "eldenring.exe".into(),
                    domain: None,
                    display_name: "ELDEN RING".into(),
                },
                &snap,
                false,
                &mut ui,
            ),
            PanelAction::ShowToast(_)
        ));
        assert!(
            !ui.focus_group_selector_open && ui.focus_group_selector_input.is_empty(),
            "clicking a quick-pick chip must NOT stuff focus_group_selector_input"
        );

        // Manual bottom `+ 添加` (`FocusGroupSelectorAdd`) on folder-distracting app also rejects cleanly
        ui.focus_group_selector_open = true;
        ui.focus_group_selector_input = "Balatro.exe".into();
        assert!(matches!(
            handle_focus_group_click(&HitId::FocusGroupSelectorAdd, &snap, false, &mut ui),
            PanelAction::ShowToast(_)
        ));
        assert!(ui.focus_group_selector_input.is_empty());
        assert_eq!(snap.rules.rules, rules_snapshot_before);

        // (b) Clicking a `@browser` distracting domain chip rejects cleanly without mutating rules
        snap.rules.rules.push(MatchRule {
            id: "user-rule-browser-weibo".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_app: vec!["@browser".into()],
            match_domain: vec!["weibo.com".into()],
            assign_category: Category::CommsChat,
            category_id: Some("comms_chat".into()),
            mark_distraction: Some(true),
            ..MatchRule::default()
        });
        let rules_after_weibo = snap.rules.rules.clone();
        assert!(matches!(
            handle_focus_group_click(
                &HitId::FocusGroupQuickAddApp {
                    app_exe: "@browser".into(),
                    domain: Some("weibo.com".into()),
                    display_name: "weibo.com".into(),
                },
                &snap,
                false,
                &mut ui,
            ),
            PanelAction::ShowToast(_)
        ));
        assert_eq!(snap.rules.rules, rules_after_weibo);

        // Observed distraction in `day.apps` also blocks without mutating rules
        snap.day.apps.push(daydial_core::model::AppBreakdown {
            app_exe: "msedge.exe".into(),
            display_name: "Edge · video.example.com".into(),
            domain: Some("video.example.com".into()),
            category: Category::MediaMeeting,
            category_id: Some("games_play".into()),
            total_secs: 900,
            avg_span_secs: 300,
            switches: 3,
            is_distraction: true,
            is_passive_media: false,
            top_hint: String::new(),
            project: None,
            project_usage: Default::default(),
        });
        assert!(matches!(
            handle_focus_group_click(
                &HitId::FocusGroupQuickAddApp {
                    app_exe: "@browser".into(),
                    domain: Some("video.example.com".into()),
                    display_name: "video.example.com".into(),
                },
                &snap,
                false,
                &mut ui,
            ),
            PanelAction::ShowToast(_)
        ));

        // End-to-end P0 regression: attempting to add Bilibili to an empty FocusGroup through the UI
        // NEVER lets 30m of Bilibili earn Deep Focus in `analyze_day`!
        let date = default_demo_date();
        let d0 = date.and_hms_opt(10, 0, 0).unwrap().and_utc().timestamp();
        let bili_only = vec![ActivitySegment {
            v: 1,
            s: d0,
            e: d0 + 1_800,
            app: "msedge.exe".into(),
            name: "Edge".into(),
            title: "番剧 - 哔哩哔哩".into(),
            proj: None,
            dom: Some("bilibili.com".into()),
            src: Some(DomainSource::Title),
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        }];
        let eng = build_rule_engine_from_snapshot(&snap, snap.rules.clone());
        let summary = analyze_day(date, &bili_only, &eng, &snap.config.collector);
        assert_eq!(summary.deep_focus_secs, 0);
        assert_eq!(summary.distraction_secs, 1_800);

        // Non-distracting quick-pick `FocusGroupQuickAddApp` commits directly in 1 click!
        match handle_focus_group_click(
            &HitId::FocusGroupQuickAddApp {
                app_exe: "SumatraPDF.exe".into(),
                domain: None,
                display_name: "SumatraPDF".into(),
            },
            &snap,
            false,
            &mut ui,
        ) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected 1-click SaveRules for non-distracting quick-add chip, got {other:?}"),
        }
        assert!(ui.focus_group_selector_input.is_empty());
        assert!(group_contains_selector(
            &snap.rules.focus_groups[0],
            &RuleSelector {
                match_app: vec!["SumatraPDF.exe".into()],
                ..RuleSelector::default()
            }
        ));

        // (c) `open_focus_group_draft` on a non-distracting app with an existing group commits in 1 click!
        let mut view = PanelView::new(DashboardTab::Today, ThemeMode::Paper, false);
        view.ui.selected_focus_group_id = Some(gid.clone());
        match view.open_focus_group_draft("Zotero.exe", None, "Zotero", &snap) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected 1-click SaveRules from open_focus_group_draft, got {other:?}"),
        }
        assert_eq!(view.active_tab, DashboardTab::Projects);
        assert_eq!(view.ui.settings_subpage, SettingsSubpage::FocusGroups);
        assert!(!view.ui.focus_group_selector_open);
        assert!(view.ui.focus_group_selector_input.is_empty());
        assert!(view.toast_text.is_some(), "1-click add must show confirmation toast");
        assert!(group_contains_selector(
            &snap.rules.focus_groups[0],
            &RuleSelector {
                match_app: vec!["Zotero.exe".into()],
                ..RuleSelector::default()
            }
        ));
    }

    #[test]
    fn issue_4_chill_with_you_steam_folder_end_to_end_workflow() {
        use daydial_core::merger::local_day_start_unix;
        use daydial_core::rules::quick_assign_app_category;

        let date = default_demo_date();
        let mut snap = build_demo_snapshot(date, ThemeMode::Paper, false);
        snap.is_demo = false;
        ensure_builtin_categories(&mut snap.rules);
        snap.rules.focus_groups.clear();

        let chill_pid = PathId::new(777).expect("non-zero path id");
        let chill_path = r"D:\SteamLibrary\steamapps\common\ChillWithYou\ChillWithYou.exe";
        snap.app_path_dict.insert(
            chill_pid,
            AppPathDictEntry {
                exe: "ChillWithYou.exe".into(),
                path: chill_path.into(),
                real: None,
            },
        );
        snap.app_paths
            .insert("chillwithyou.exe".into(), chill_path.into());

        // Priority-1000 Steam folder rule classifies ChillWithYou.exe as `games_play` (Distraction).
        snap.rules.rules.push(MatchRule {
            id: "user-steam-library-games".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_path: vec![r"D:\SteamLibrary\steamapps\common".into()],
            assign_category: Category::Uncategorized,
            category_id: Some("games_play".into()),
            mark_distraction: Some(true),
            ..MatchRule::default()
        });

        let mut ui = PanelUiState::default();
        ui.settings_subpage = SettingsSubpage::FocusGroups;

        // Create Focus Group and add WINWORD.EXE (Deep Focus anchor).
        match handle_focus_group_click(&HitId::FocusGroupCreateNew, &snap, false, &mut ui) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected SaveRules on FocusGroupCreateNew, got {other:?}"),
        }
        let gid = snap.rules.focus_groups[0].id.clone();
        ui.selected_focus_group_id = Some(gid.clone());

        match handle_focus_group_click(
            &HitId::FocusGroupQuickAddApp {
                app_exe: "WINWORD.EXE".into(),
                domain: None,
                display_name: "Word".into(),
            },
            &snap,
            false,
            &mut ui,
        ) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected SaveRules adding Word, got {other:?}"),
        }
        assert_eq!(snap.rules.focus_groups[0].members.len(), 1);

        // 1. Attempting to add ChillWithYou.exe via quick-pick OR manual selector is REJECTED
        //    with zero rule pollution.
        let rules_before_reject = snap.rules.rules.clone();
        let quick_reject = handle_focus_group_click(
            &HitId::FocusGroupQuickAddApp {
                app_exe: "ChillWithYou.exe".into(),
                domain: None,
                display_name: "ChillWithYou".into(),
            },
            &snap,
            false,
            &mut ui,
        );
        assert!(
            matches!(quick_reject, PanelAction::ShowToast(_)),
            "distracting ChillWithYou must be rejected by quick-add, got {quick_reject:?}"
        );

        ui.focus_group_selector_open = true;
        ui.focus_group_selector_input = "ChillWithYou.exe".into();
        let manual_reject =
            handle_focus_group_click(&HitId::FocusGroupSelectorAdd, &snap, false, &mut ui);
        assert!(
            matches!(manual_reject, PanelAction::ShowToast(_)),
            "distracting ChillWithYou must be rejected by manual add, got {manual_reject:?}"
        );
        assert_eq!(
            snap.rules.rules, rules_before_reject,
            "rejected FocusGroup additions must leave global rules untouched (0 pollution)"
        );
        assert_eq!(
            snap.rules.focus_groups[0].members.len(),
            1,
            "rejected distraction must never be inserted into FocusGroup members"
        );

        // 2. User explicitly reassigns ChillWithYou.exe to regular/neutral via `quick_assign_app_category`,
        //    then 1-click adds it to the Focus Group.
        quick_assign_app_category(
            &mut snap.rules,
            "ChillWithYou.exe",
            None,
            Category::Uncategorized,
            Some("uncategorized"),
        );
        let chill_rule = snap
            .rules
            .rules
            .iter()
            .find(|r| r.is_plain_app_rule("ChillWithYou.exe"))
            .expect("explicit regular rule for ChillWithYou.exe must exist")
            .clone();
        assert_eq!(chill_rule.priority, 1100);
        assert_eq!(chill_rule.category_id.as_deref(), Some("uncategorized"));
        assert_eq!(chill_rule.mark_distraction, Some(false));

        match handle_focus_group_click(
            &HitId::FocusGroupQuickAddApp {
                app_exe: "ChillWithYou.exe".into(),
                domain: None,
                display_name: "ChillWithYou".into(),
            },
            &snap,
            false,
            &mut ui,
        ) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected 1-click SaveRules after recategorizing ChillWithYou, got {other:?}"),
        }
        assert_eq!(snap.rules.focus_groups[0].members.len(), 2);

        // 3. `analyze_day` verification:
        //    - Standalone 60m ChillWithYou -> 0m deep focus (Neutral member never earns solo deep focus)
        //    - 20m Word + 8m ChillWithYou + 15m Word -> 43m (2580s) deep focus & 0 context switches
        let d0 = local_day_start_unix(date) + 9 * 3_600;
        let mk_seg = |s: i64, e: i64, app: &str, name: &str, title: &str, path_id: Option<PathId>| {
            ActivitySegment {
                v: 1,
                s,
                e,
                app: app.into(),
                name: name.into(),
                title: title.into(),
                proj: None,
                dom: None,
                src: None,
                cat: None,
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
                path_id,
            }
        };

        let eng_with_group = build_rule_engine_from_snapshot(&snap, snap.rules.clone());
        let solo_segs = vec![mk_seg(
            d0,
            d0 + 3_600,
            "ChillWithYou.exe",
            "ChillWithYou",
            "Chill With You",
            Some(chill_pid),
        )];
        let solo_day = analyze_day(date, &solo_segs, &eng_with_group, &snap.config.collector);
        assert_eq!(
            solo_day.deep_focus_secs, 0,
            "standalone 60m neutral FocusGroup member must yield 0 deep focus"
        );
        assert_eq!(solo_day.distraction_secs, 0);

        let mixed_segs = vec![
            mk_seg(d0, d0 + 1_200, "WINWORD.EXE", "Word", "Thesis.docx - Word", None),
            mk_seg(
                d0 + 1_200,
                d0 + 1_680,
                "ChillWithYou.exe",
                "ChillWithYou",
                "Chill With You",
                Some(chill_pid),
            ),
            mk_seg(
                d0 + 1_680,
                d0 + 2_580,
                "WINWORD.EXE",
                "Word",
                "Thesis.docx - Word",
                None,
            ),
        ];
        let mixed_day = analyze_day(date, &mixed_segs, &eng_with_group, &snap.config.collector);
        assert_eq!(
            mixed_day.deep_focus_secs, 2_580,
            "20m Word + 8m ChillWithYou + 15m Word in same FocusGroup must yield 43m (2580s) deep focus"
        );
        assert_eq!(
            mixed_day.context_switches, 0,
            "FocusGroup members must bridge hops with 0 context switches"
        );
        assert_eq!(mixed_day.distraction_secs, 0);

        // 4. Deleting the Focus Group preserves ChillWithYou's regular rule while clearing groups.
        match handle_focus_group_click(&HitId::FocusGroupDelete(gid), &snap, false, &mut ui) {
            PanelAction::SaveRules(next) => snap.rules = next,
            other => panic!("expected SaveRules on FocusGroupDelete, got {other:?}"),
        }
        assert!(
            snap.rules.focus_groups.is_empty(),
            "deleting the only FocusGroup must leave focus_groups empty"
        );
        assert!(
            snap.rules.rules.iter().any(|r| *r == chill_rule),
            "deleting a FocusGroup must preserve ChillWithYou's explicit regular rule"
        );

        let eng_no_group = build_rule_engine_from_snapshot(&snap, snap.rules.clone());
        let after_del_day = analyze_day(date, &mixed_segs, &eng_no_group, &snap.config.collector);
        assert!(
            after_del_day.context_switches > 0 && after_del_day.deep_focus_secs < 2_580,
            "after deleting the FocusGroup, 8m Neutral gap must break the 43m bridge (got deep={}s, switches={})",
            after_del_day.deep_focus_secs,
            after_del_day.context_switches
        );
    }

    #[test]
    fn focus_groups_render_cache_invalidates_on_group_draft_and_rule_changes() {
        use daydial_core::merger::local_day_start_unix;
        use daydial_core::model::{AppBreakdown, TimelineBlock};
        use daydial_core::rules::quick_assign_app_category;

        let date = default_demo_date();
        let d0 = local_day_start_unix(date) + 9 * 3_600;
        let chill_pid = PathId::new(888).expect("non-zero path id");
        let chill_path = r"D:\SteamLibrary\steamapps\common\ChillWithYou\ChillWithYou.exe";

        let mut snap = build_demo_snapshot(date, ThemeMode::Paper, false);
        snap.is_demo = false;
        ensure_builtin_categories(&mut snap.rules);
        snap.app_path_dict.clear();
        snap.app_paths.clear();
        snap.app_path_dict.insert(
            chill_pid,
            AppPathDictEntry {
                exe: "ChillWithYou.exe".into(),
                path: chill_path.into(),
                real: None,
            },
        );
        snap.app_paths
            .insert("chillwithyou.exe".into(), chill_path.into());

        // Steam folder rule initially marks ChillWithYou.exe as Distraction.
        snap.rules.rules.push(MatchRule {
            id: "user-steam-cache-test".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_path: vec![r"D:\SteamLibrary\steamapps\common".into()],
            assign_category: Category::Uncategorized,
            category_id: Some("games_play".into()),
            mark_distraction: Some(true),
            ..MatchRule::default()
        });

        // Two distinct Focus Groups so switching selection changes cached roles & preview.
        snap.rules.focus_groups = vec![
            FocusGroup {
                id: "fg-writing".into(),
                name: "Writing".into(),
                enabled: true,
                members: vec![RuleSelector {
                    match_app: vec!["WINWORD.EXE".into()],
                    ..RuleSelector::default()
                }],
            },
            FocusGroup {
                id: "fg-coding".into(),
                name: "Coding".into(),
                enabled: true,
                members: vec![
                    RuleSelector {
                        match_app: vec!["Code.exe".into()],
                        ..RuleSelector::default()
                    },
                    RuleSelector {
                        match_app: vec!["WindowsTerminal.exe".into()],
                        ..RuleSelector::default()
                    },
                ],
            },
        ];

        // Minimal timeline: 20m Word + 8m ChillWithYou + 15m Word.
        snap.day.timeline = vec![
            TimelineBlock {
                start_sod: 9 * 3_600,
                end_sod: 9 * 3_600 + 1_200,
                start_unix: d0,
                end_unix: d0 + 1_200,
                duration_secs: 1_200,
                category: Category::DesignWriting,
                category_id: Some("design_writing".into()),
                app_exe: "WINWORD.EXE".into(),
                app_name: "Word".into(),
                project: None,
                domain: None,
                title_sample: "Draft.docx - Word".into(),
                note: None,
                is_manual: false,
                is_deep_focus: true,
                is_distraction: false,
                switches_inside: 0,
                state: SegmentState::Active,
            },
            TimelineBlock {
                start_sod: 9 * 3_600 + 1_200,
                end_sod: 9 * 3_600 + 1_680,
                start_unix: d0 + 1_200,
                end_unix: d0 + 1_680,
                duration_secs: 480,
                category: Category::Uncategorized,
                category_id: Some("games_play".into()),
                app_exe: "ChillWithYou.exe".into(),
                app_name: "ChillWithYou".into(),
                project: None,
                domain: None,
                title_sample: "Chill With You".into(),
                note: None,
                is_manual: false,
                is_deep_focus: false,
                is_distraction: true,
                switches_inside: 0,
                state: SegmentState::Active,
            },
            TimelineBlock {
                start_sod: 9 * 3_600 + 1_680,
                end_sod: 9 * 3_600 + 2_580,
                start_unix: d0 + 1_680,
                end_unix: d0 + 2_580,
                duration_secs: 900,
                category: Category::DesignWriting,
                category_id: Some("design_writing".into()),
                app_exe: "WINWORD.EXE".into(),
                app_name: "Word".into(),
                project: None,
                domain: None,
                title_sample: "Draft.docx - Word".into(),
                note: None,
                is_manual: false,
                is_deep_focus: true,
                is_distraction: false,
                switches_inside: 0,
                state: SegmentState::Active,
            },
        ];
        snap.day.apps = vec![
            AppBreakdown {
                app_exe: "WINWORD.EXE".into(),
                display_name: "Word".into(),
                domain: None,
                category: Category::DesignWriting,
                category_id: Some("design_writing".into()),
                total_secs: 2_100,
                avg_span_secs: 1_050,
                switches: 1,
                is_distraction: false,
                is_passive_media: false,
                top_hint: String::new(),
                project: None,
                project_usage: Default::default(),
            },
            AppBreakdown {
                app_exe: "ChillWithYou.exe".into(),
                display_name: "ChillWithYou".into(),
                domain: None,
                category: Category::Uncategorized,
                category_id: Some("games_play".into()),
                total_secs: 480,
                avg_span_secs: 480,
                switches: 1,
                is_distraction: true,
                is_passive_media: false,
                top_hint: String::new(),
                project: None,
                project_usage: Default::default(),
            },
        ];
        snap.day.deep_focus_secs = 1_200;
        snap.day.context_switches = 2;

        let factories = D2DFactories::new().expect("d2d init");
        let fonts = Fonts::new(&factories).expect("fonts init");
        let mut view = PanelView::new(DashboardTab::Projects, ThemeMode::Paper, false);
        view.ui.settings_subpage = SettingsSubpage::FocusGroups;
        view.ui.selected_focus_group_id = Some("fg-writing".into());
        view.ui.focus_group_today_baseline = Some((snap.date.clone(), 1_200, 2));

        let read_cache = || {
            FOCUS_GROUPS_RENDER_CACHE.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .expect("FOCUS_GROUPS_RENDER_CACHE must be populated after render")
            })
        };
        let chill_chip_distraction = |chips: &[RecentQuickChip]| -> bool {
            chips
                .iter()
                .find_map(|c| match c {
                    RecentQuickChip::AppOrSite {
                        app_exe,
                        is_distraction,
                        ..
                    } if app_exe.eq_ignore_ascii_case("ChillWithYou.exe") => Some(*is_distraction),
                    _ => None,
                })
                .expect("ChillWithYou quick chip must be present")
        };

        // 1. Initial render: ChillWithYou chip is distracting; fg-writing has 1 member, no bridge.
        render_panel_shot(&factories, &fonts, &mut view, &snap, 1040.0, 680.0, 96.0, "fg-cache-1.png");
        let (k1, v1) = read_cache();
        assert_eq!(k1.selected_group_id.as_deref(), Some("fg-writing"));
        assert_eq!(v1.member_roles.len(), 1);
        assert_eq!(v1.preview, (1_200, 1_200, 2, 2));
        assert!(
            chill_chip_distraction(&v1.quick_chips),
            "initial render must probe ChillWithYou as distracting"
        );

        // 2. Modifying rules (recategorizing ChillWithYou to regular/neutral) immediately invalidates cache.
        quick_assign_app_category(
            &mut snap.rules,
            "ChillWithYou.exe",
            None,
            Category::Uncategorized,
            Some("uncategorized"),
        );
        snap.day.apps[1].is_distraction = false;
        snap.day.apps[1].category_id = Some("uncategorized".into());
        render_panel_shot(&factories, &fonts, &mut view, &snap, 1040.0, 680.0, 96.0, "fg-cache-2.png");
        let (k2, v2) = read_cache();
        assert_ne!(
            k2.fingerprint, k1.fingerprint,
            "adding/changing a MatchRule must change cache fingerprint"
        );
        assert!(
            !chill_chip_distraction(&v2.quick_chips),
            "cache must immediately reflect ChillWithYou becoming non-distracting"
        );

        // 3. Modifying draft selector input immediately invalidates cache and updates live preview.
        view.ui.focus_group_selector_open = true;
        view.ui.focus_group_selector_input = "ChillWithYou.exe".into();
        render_panel_shot(&factories, &fonts, &mut view, &snap, 1040.0, 680.0, 96.0, "fg-cache-3.png");
        let (k3, v3) = read_cache();
        assert_eq!(k3.draft_input, "ChillWithYou.exe");
        assert_eq!(
            v3.preview,
            (1_200, 2_580, 2, 0),
            "drafting ChillWithYou into fg-writing must immediately recompute preview to 43m / 0 switches"
        );

        // 4. Switching selected Focus Group immediately invalidates cache (members & preview update).
        view.ui.focus_group_selector_open = false;
        view.ui.focus_group_selector_input.clear();
        view.ui.selected_focus_group_id = Some("fg-coding".into());
        render_panel_shot(&factories, &fonts, &mut view, &snap, 1040.0, 680.0, 96.0, "fg-cache-4.png");
        let (k4, v4) = read_cache();
        assert_eq!(k4.selected_group_id.as_deref(), Some("fg-coding"));
        assert_eq!(
            v4.member_roles,
            vec![Some(FocusRole::Deep), Some(FocusRole::Deep)],
            "switching to fg-coding must recompute cached member_roles (both Deep)"
        );
        assert_eq!(v4.preview, (1_200, 1_200, 2, 2));

        // 5. Modifying a category's `focus_role` immediately invalidates cache & updates member_roles.
        let eng_cat = snap
            .rules
            .categories
            .iter_mut()
            .find(|c| c.id == "engineering")
            .expect("engineering builtin category");
        eng_cat.focus_role = FocusRole::Neutral;
        render_panel_shot(&factories, &fonts, &mut view, &snap, 1040.0, 680.0, 96.0, "fg-cache-5.png");
        let (k5, v5) = read_cache();
        assert_ne!(
            k5.fingerprint, k4.fingerprint,
            "mutating a CategoryDef focus_role must invalidate cache fingerprint"
        );
        assert_eq!(
            v5.member_roles,
            vec![Some(FocusRole::Neutral), Some(FocusRole::Neutral)],
            "cache must immediately reflect category focus_role flip from Deep to Neutral"
        );
    }
}
