//! Zero-side-channel deterministic Privacy Mode (`P`) redactor.
//!
//! Maps real project names to stable, clean aliases (`项目 A / B / C` in Chinese,
//! `Project Alpha / Beta / Gamma` in English), masks domains (`site-01`, `site-02`, ...),
//! completely hides window titles / file paths / hints, and preserves all focus timing,
//! categories, Focus Quality Scores, deep-focus windows, and 20-week heatmaps.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::model::{
    builtin_category_def_labels, ActivitySegment, CapsuleStatus, Category, DashboardSnapshot,
    DaySummary, FocusCardData, FocusFailure, LanguageMode, LiveCapsuleState, PeriodSummary,
    ProjectDossier, RhythmSummary, RuleSelector, RulesConfig,
};

/// Convenience alias for `Redactor`.
pub type PrivacyRedactor = Redactor;

const ENGLISH_PHONETIC: [&str; 24] = [
    "Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta", "Eta", "Theta", "Iota", "Kappa",
    "Lambda", "Mu", "Nu", "Xi", "Omicron", "Pi", "Rho", "Sigma", "Tau", "Upsilon", "Phi", "Chi",
    "Psi", "Omega",
];

/// Safe well-known desktop tool/app names that carry zero private project or URL information.
const SAFE_TOOL_SOURCES: [&str; 33] = [
    "vs code",
    "cursor",
    "windsurf",
    "zed",
    "antigravity",
    "visual studio",
    "intellij idea",
    "rustrover",
    "clion",
    "pycharm",
    "webstorm",
    "goland",
    "rider",
    "windows terminal",
    "终端",
    "powershell",
    "alacritty",
    "wezterm",
    "figma",
    "obsidian",
    "notion",
    "edge",
    "chrome",
    "firefox",
    "brave",
    "arc",
    "wechat",
    "微信",
    "feishu",
    "飞书",
    "dingtalk",
    "钉钉",
    "腾讯会议",
];

#[derive(Debug, Clone, Default)]
pub struct Redactor {
    enabled: bool,
    lang: LanguageMode,
    project_map: HashMap<String, String>,
    domain_map: HashMap<String, String>,
    category_index_map: HashMap<String, usize>,
    focus_group_index_map: HashMap<String, usize>,
    rule_index_map: HashMap<String, usize>,
    /// Lowercased canonical names and aliases of projects marked `sensitive == true`.
    sensitive_projects: HashSet<String>,
    /// Lowercased alias/name -> lowercased canonical sensitive key so aliases map identically.
    sensitive_alias_to_canon: HashMap<String, String>,
    /// Distinct lowercased canonical names of projects marked `sensitive == true`.
    sensitive_canonicals: HashSet<String>,
}

impl Redactor {
    pub fn new(enabled: bool, lang: LanguageMode) -> Self {
        Self {
            enabled,
            lang,
            project_map: HashMap::new(),
            domain_map: HashMap::new(),
            category_index_map: HashMap::new(),
            focus_group_index_map: HashMap::new(),
            rule_index_map: HashMap::new(),
            sensitive_projects: HashSet::new(),
            sensitive_alias_to_canon: HashMap::new(),
            sensitive_canonicals: HashSet::new(),
        }
    }

    fn focus_group_slot_index(&mut self, id: &str, name: &str) -> usize {
        let trimmed_id = id.trim();
        let key = if !trimmed_id.is_empty() {
            trimmed_id.to_lowercase()
        } else {
            format!("name:{}", name.trim().to_lowercase())
        };
        if let Some(&idx) = self.focus_group_index_map.get(&key) {
            return idx;
        }
        let idx = self.focus_group_index_map.len() + 1;
        self.focus_group_index_map.insert(key, idx);
        idx
    }

    /// Deterministically anonymize a `FocusGroup` display name (`组合 1` / `Group 1`) in Privacy Mode (`P`).
    pub fn focus_group_name(&mut self, id: &str, name: &str) -> String {
        if !self.enabled {
            return name.to_string();
        }
        let idx = self.focus_group_slot_index(id, name);
        if self.lang.is_en() {
            format!("Group {idx}")
        } else {
            format!("组合 {idx}")
        }
    }

    /// Deterministically anonymize a `FocusGroup` ID (`fg-1`, `fg-2`, ...) in Privacy Mode (`P`).
    pub fn focus_group_id(&mut self, id: &str) -> String {
        if !self.enabled {
            return id.to_string();
        }
        let idx = self.focus_group_slot_index(id, "");
        format!("fg-{idx}")
    }

    /// Deterministically anonymize any custom or unknown-factory `MatchRule.id` (`rule-1`, `rule-2`, ...)
    /// in Privacy Mode (`P`) so legacy path/username/title rule slugs never leak.
    pub fn rule_id(&mut self, raw_id: &str, builtin: bool) -> String {
        let trimmed = raw_id.trim();
        if !self.enabled {
            return raw_id.to_string();
        }
        if builtin && crate::rules::factory_builtin_rule_by_id(trimmed).is_some() {
            return raw_id.to_string();
        }
        let key = trimmed.to_lowercase();
        let idx = if let Some(&existing) = self.rule_index_map.get(&key) {
            existing
        } else {
            let next = self.rule_index_map.len() + 1;
            self.rule_index_map.insert(key, next);
            next
        };
        format!("rule-{idx}")
    }

    /// Scrub all 8 axes of a `RuleSelector` in place when Privacy Mode (`P`) is active.
    pub fn redact_selector_in_place(&mut self, sel: &mut RuleSelector) {
        if !self.enabled {
            return;
        }
        let redacted_token = match self.lang {
            LanguageMode::En => "<redacted>",
            LanguageMode::Auto | LanguageMode::Zh => "<已脱敏规则>",
        };
        let redacted_path = self.path("");
        if !sel.match_app.is_empty() {
            sel.match_app = vec![redacted_token.into()];
        }
        sel.match_domain = sel
            .match_domain
            .iter()
            .map(|d| self.force_domain(d))
            .collect();
        if !sel.match_title_contains.is_empty() {
            sel.match_title_contains = vec![redacted_token.into()];
        }
        if !sel.match_path.is_empty() {
            sel.match_path = vec![redacted_path.clone()];
        }
        if !sel.exclude_app.is_empty() {
            sel.exclude_app = vec![redacted_token.into()];
        }
        sel.exclude_domain = sel
            .exclude_domain
            .iter()
            .map(|d| self.force_domain(d))
            .collect();
        if !sel.exclude_title_contains.is_empty() {
            sel.exclude_title_contains = vec![redacted_token.into()];
        }
        if !sel.exclude_path.is_empty() {
            sel.exclude_path = vec![redacted_path];
        }
    }

    fn category_slot_index(&mut self, cat_id: &str) -> usize {
        let key = cat_id.trim().to_lowercase();
        if let Some(&idx) = self.category_index_map.get(&key) {
            return idx;
        }
        let idx = self.category_index_map.len() + 1;
        self.category_index_map.insert(key, idx);
        idx
    }

    /// Deterministically anonymize a non-builtin custom category ID slug (e.g. `cat-secret-client`
    /// -> `cat-1`) when Privacy Mode (`P`) is active, leaving built-in category IDs untouched.
    pub fn category_id(&mut self, raw_id: &str) -> String {
        let trimmed = raw_id.trim();
        if !self.enabled || trimmed.is_empty() || builtin_category_def_labels(trimmed).is_some() {
            return raw_id.to_string();
        }
        let idx = self.category_slot_index(trimmed);
        format!("cat-{idx}")
    }

    /// Deterministically anonymize a user-created or user-renamed category name when Privacy Mode
    /// (`P`) is active, while keeping unmodified built-in category labels readable.
    pub fn category_name(&mut self, cat: &crate::model::CategoryDef) -> String {
        let is_en = self.lang.is_en();
        if !self.enabled {
            return cat.display_name(is_en).to_string();
        }
        if cat.builtin {
            if let Some((zh, ..)) = builtin_category_def_labels(&cat.id) {
                if cat.name.trim() == zh {
                    return cat.display_name(is_en).to_string();
                }
            }
        }
        let idx = self.category_slot_index(&cat.id);
        if is_en {
            format!("Category {idx}")
        } else {
            format!("分类 {idx}")
        }
    }

    /// Compact variant of [`Self::category_name`] for chips/legend badges: keeps unmodified
    /// built-in short labels and anonymizes custom or renamed categories in Privacy Mode.
    pub fn category_short_name(&mut self, cat: &crate::model::CategoryDef) -> String {
        let is_en = self.lang.is_en();
        if !self.enabled {
            return cat.display_short_name(is_en).to_string();
        }
        if cat.builtin {
            if let Some((zh, ..)) = builtin_category_def_labels(&cat.id) {
                if cat.name.trim() == zh {
                    return cat.display_short_name(is_en).to_string();
                }
            }
        }
        self.category_name(cat)
    }

    /// Build an export redactor that enforces both global Privacy Mode (`global_privacy`)
    /// and per-project Sensitive Project Locks (`ProjectMeta.sensitive == true` + aliases).
    pub fn for_export(global_privacy: bool, lang: LanguageMode, rules: &RulesConfig) -> Self {
        let mut r = Self::new(global_privacy, lang);
        r.merge_sensitive_from_rules(rules);
        r
    }

    /// Merge all `sensitive == true` projects (and their aliases) from `rules` into this redactor.
    pub fn merge_sensitive_from_rules(&mut self, rules: &RulesConfig) {
        for meta in &rules.projects {
            if !meta.sensitive {
                continue;
            }
            let canon = meta.name.trim();
            if canon.is_empty() {
                continue;
            }
            let canon_lower = canon.to_lowercase();
            self.sensitive_canonicals.insert(canon_lower.clone());
            self.sensitive_projects.insert(canon_lower.clone());
            self.sensitive_alias_to_canon
                .insert(canon_lower.clone(), canon_lower.clone());

            for alias in &meta.aliases {
                let a = alias.trim();
                if !a.is_empty() {
                    let al = a.to_lowercase();
                    self.sensitive_projects.insert(al.clone());
                    self.sensitive_alias_to_canon
                        .insert(al, canon_lower.clone());
                }
            }
            for (map_canon, aliases) in &rules.project_aliases {
                if map_canon.trim().eq_ignore_ascii_case(canon) {
                    for alias in aliases {
                        let a = alias.trim();
                        if !a.is_empty() {
                            let al = a.to_lowercase();
                            self.sensitive_projects.insert(al.clone());
                            self.sensitive_alias_to_canon
                                .insert(al, canon_lower.clone());
                        }
                    }
                }
            }
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// True if either global Privacy Mode (`P`) is active OR at least one sensitive project
    /// lock is registered on this redactor.
    pub fn has_active_redaction(&self) -> bool {
        self.enabled || !self.sensitive_projects.is_empty()
    }

    /// Number of distinct `sensitive == true` projects registered on this redactor.
    pub fn sensitive_count(&self) -> usize {
        self.sensitive_canonicals.len()
    }

    /// True when project `raw` will be anonymized (either global Privacy Mode is ON
    /// or `raw` matches a configured `sensitive == true` project or one of its aliases).
    pub fn is_project_redacted(&self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.enabled || self.is_sensitive_project(trimmed)
    }

    #[inline]
    fn is_sensitive_project(&self, raw: &str) -> bool {
        if self.sensitive_projects.is_empty() {
            return false;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.sensitive_projects.contains(&trimmed.to_lowercase())
    }

    fn canonical_sensitive_key(&self, raw: &str) -> Option<String> {
        if self.sensitive_projects.is_empty() {
            return None;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let lower = trimmed.to_lowercase();
        if let Some(canon) = self.sensitive_alias_to_canon.get(&lower) {
            Some(canon.clone())
        } else if self.sensitive_projects.contains(&lower) {
            Some(lower)
        } else {
            None
        }
    }

    pub fn language(&self) -> LanguageMode {
        self.lang
    }

    /// Pre-seed project names in a canonical order (e.g., descending duration)
    /// so the #1 redacted project always maps to `项目 A` / `Project Alpha` across all surfaces.
    pub fn seed_projects<'a>(&mut self, names: impl IntoIterator<Item = &'a str>) {
        if !self.has_active_redaction() {
            return;
        }
        for name in names {
            let trimmed = name.trim();
            if !trimmed.is_empty() && (self.enabled || self.is_sensitive_project(trimmed)) {
                let _ = self.force_project(trimmed);
            }
        }
    }

    fn force_project(&mut self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let lower = trimmed.to_lowercase();
        let key = self
            .sensitive_alias_to_canon
            .get(&lower)
            .cloned()
            .unwrap_or(lower);
        if let Some(existing) = self.project_map.get(&key) {
            return existing.clone();
        }
        let idx = self.project_map.len();
        let alias = match self.lang {
            LanguageMode::En => {
                if let Some(word) = ENGLISH_PHONETIC.get(idx) {
                    format!("Project {word}")
                } else {
                    format!("Project #{}", idx + 1)
                }
            }
            LanguageMode::Auto | LanguageMode::Zh => {
                format!("项目 {}", zh_project_code(idx))
            }
        };
        self.project_map.insert(key, alias.clone());
        alias
    }

    fn force_domain(&mut self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let key = trimmed.to_lowercase();
        if let Some(existing) = self.domain_map.get(&key) {
            return existing.clone();
        }
        let idx = self.domain_map.len() + 1;
        let alias = format!("site-{idx:02}");
        self.domain_map.insert(key, alias.clone());
        alias
    }

    fn force_title(&self, category: Category) -> String {
        match self.lang {
            LanguageMode::En => format!("{} Session", category.label_en()),
            LanguageMode::Auto | LanguageMode::Zh => format!("{}（已脱敏）", category.label_zh()),
        }
    }

    fn force_note(&self, raw: &str) -> String {
        if raw.trim().is_empty() {
            return String::new();
        }
        match self.lang {
            LanguageMode::En => "[redacted note]".to_string(),
            LanguageMode::Auto | LanguageMode::Zh => "已脱敏备注".to_string(),
        }
    }

    fn force_app_display_name(&mut self, raw: &str, domain: Option<&str>) -> String {
        if let Some((left, right)) = raw.split_once(" · ") {
            let masked_site = match domain.filter(|d| !d.trim().is_empty()) {
                Some(d) => self.force_domain(d),
                None => self.force_domain(right),
            };
            return format!("{} · {}", left.trim(), masked_site);
        }
        if looks_like_path_or_url(raw) {
            return match self.lang {
                LanguageMode::En => "Browser".to_string(),
                LanguageMode::Auto | LanguageMode::Zh => "浏览器".to_string(),
            };
        }
        if let Some(dom) = domain.filter(|d| !d.trim().is_empty()) {
            if raw.to_lowercase().contains(&dom.to_lowercase()) {
                return self.force_domain(dom);
            }
        }
        raw.to_string()
    }

    fn force_source_chip(&mut self, raw: &str) -> String {
        let lower = raw.trim().to_lowercase();
        if SAFE_TOOL_SOURCES.iter().any(|s| *s == lower) {
            return raw.trim().to_string();
        }
        self.force_domain(raw)
    }

    /// Deterministically map a real project name to a clean alias when global Privacy Mode
    /// is enabled or when `raw` matches a locked sensitive project (or its alias).
    pub fn project(&mut self, raw: &str) -> String {
        if !self.is_project_redacted(raw) {
            return raw.to_string();
        }
        self.force_project(raw)
    }

    /// Deterministically map a domain/site name to `site-01`, `site-02`, ...
    pub fn domain(&mut self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        self.force_domain(raw)
    }

    /// Mask any window title to a category-only label (zero original characters survive).
    pub fn title(&self, raw: &str, category: Category) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        self.force_title(category)
    }

    /// Completely hide inline file/window/PR hints in Privacy Mode.
    pub fn hint(&self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        String::new()
    }

    /// Mask any manual segment note so zero original characters survive in Privacy Mode.
    pub fn note(&self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        self.force_note(raw)
    }

    /// Redact local filesystem paths / usernames.
    pub fn path(&self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        match self.lang {
            LanguageMode::En => "[path hidden]".to_string(),
            _ => "[路径已隐藏]".to_string(),
        }
    }

    /// Scrub an app display name so browser site suffixes (`"Edge · GitHub"`, `"Chrome · internal.corp"`)
    /// never leak private domains while desktop tool names (`"VS Code"`, `"Figma"`) remain legible.
    pub fn app_display_name(&mut self, raw: &str, domain: Option<&str>) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        self.force_app_display_name(raw, domain)
    }

    /// Scrub a project cross-app source chip (keeps desktop tool names like `VS Code` / `终端`,
    /// masks website/domain names like `GitHub` or `internal.corp.io`).
    pub fn source_chip(&mut self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        self.force_source_chip(raw)
    }

    /// Produce a redacted copy of an `ActivitySegment` (full redaction when global `P` is ON,
    /// or selective redaction when the segment belongs to a locked sensitive project).
    pub fn redact_segment(&mut self, seg: &ActivitySegment, category: Category) -> ActivitySegment {
        let mut out = seg.clone();
        if out.proj.as_deref().is_some_and(|p| p.trim().is_empty()) {
            out.proj = None;
        }
        if !self.has_active_redaction() {
            return out;
        }
        let should_mask = self.enabled
            || out
                .proj
                .as_deref()
                .is_some_and(|p| self.is_sensitive_project(p));
        if !should_mask {
            return out;
        }
        // Zero-leak path ID scrub on BOTH global `P` mode AND locked sensitive project exports!
        out.path_id = None;
        let orig_dom = seg.dom.clone();
        out.name = self.force_app_display_name(&seg.name, orig_dom.as_deref());
        out.title = self.force_title(category);
        out.proj = out.proj.as_deref().map(|p| self.force_project(p));
        out.dom = orig_dom.as_deref().map(|d| self.force_domain(d));
        if self.enabled {
            out.cat_id = out.cat_id.as_deref().map(|id| self.category_id(id));
        }
        out.note = seg
            .note
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .map(|n| self.force_note(n));
        out
    }

    fn redact_app_breakdown_in_place(&mut self, app: &mut crate::model::AppBreakdown) {
        if self.enabled {
            let mut next_usage: BTreeMap<String, (u32, u32)> = BTreeMap::new();
            for (name, (secs, sw)) in std::mem::take(&mut app.project_usage) {
                let mapped = self.force_project(&name);
                let slot = next_usage.entry(mapped).or_default();
                slot.0 = slot.0.saturating_add(secs);
                slot.1 = slot.1.saturating_add(sw);
            }
            app.project_usage = next_usage;
            let orig_dom = app.domain.clone();
            app.display_name = self.force_app_display_name(&app.display_name, orig_dom.as_deref());
            app.domain = orig_dom.as_deref().map(|d| self.force_domain(d));
            app.top_hint.clear();
            app.project = app.project.as_deref().map(|p| self.force_project(p));
            app.category_id = app.category_id.as_deref().map(|id| self.category_id(id));
            return;
        }

        let proj_is_sens = app
            .project
            .as_deref()
            .is_some_and(|p| self.is_sensitive_project(p));
        let mut touches_sensitive = proj_is_sens;
        let mut sensitive_secs = 0u32;
        let mut has_nonsensitive_usage = false;

        for (name, &(secs, _)) in &app.project_usage {
            if self.is_sensitive_project(name) {
                touches_sensitive = true;
                sensitive_secs = sensitive_secs.saturating_add(secs);
            } else if secs > 0 {
                has_nonsensitive_usage = true;
            }
        }
        if !touches_sensitive {
            return;
        }

        let all_sensitive = if !app.project_usage.is_empty() {
            !has_nonsensitive_usage && sensitive_secs >= app.total_secs
        } else {
            proj_is_sens
        };

        let mut next_usage: BTreeMap<String, (u32, u32)> = BTreeMap::new();
        for (name, (secs, sw)) in std::mem::take(&mut app.project_usage) {
            let mapped = if self.is_sensitive_project(&name) {
                self.force_project(&name)
            } else {
                name
            };
            let slot = next_usage.entry(mapped).or_default();
            slot.0 = slot.0.saturating_add(secs);
            slot.1 = slot.1.saturating_add(sw);
        }
        app.project_usage = next_usage;
        if let Some(p) = app.project.as_deref() {
            if self.is_sensitive_project(p) {
                app.project = Some(self.force_project(p));
            }
        }
        app.top_hint.clear();
        if all_sensitive {
            let orig_dom = app.domain.clone();
            app.display_name = self.force_app_display_name(&app.display_name, orig_dom.as_deref());
            app.domain = orig_dom.as_deref().map(|d| self.force_domain(d));
        }
    }

    /// Produce a zero-leak redacted copy of `DaySummary`, preserving all metrics,
    /// categories, durations, switch counts, hourly arrays, and deep-focus time windows.
    /// Supports both global Privacy Mode (`P`) and selective Sensitive Project Locks.
    pub fn redact_day_summary(&mut self, day: &DaySummary) -> DaySummary {
        if !self.has_active_redaction() {
            return day.clone();
        }
        // Seed in project rank order so #1 redacted project is always Project A / Alpha
        let names: Vec<&str> = day.projects.iter().map(|p| p.name.as_str()).collect();
        self.seed_projects(names);

        let mut out = day.clone();

        if self.enabled && !out.category_id_secs.is_empty() {
            let mut remapped: BTreeMap<String, u32> = BTreeMap::new();
            for (k, v) in std::mem::take(&mut out.category_id_secs) {
                let mapped = self.category_id(&k);
                *remapped.entry(mapped).or_insert(0) += v;
            }
            out.category_id_secs = remapped;
        }

        if let Some(ref mut longest) = out.longest_deep {
            longest.primary_project = longest
                .primary_project
                .as_deref()
                .map(|p| self.project(p));
        }

        for block in &mut out.deep_blocks {
            block.primary_project = block.primary_project.as_deref().map(|p| self.project(p));
        }

        for sess in &mut out.focus_sessions.sessions {
            sess.project = sess.project.as_deref().map(|p| self.project(p));
        }

        for tb in &mut out.timeline {
            let should_mask = self.enabled
                || tb
                    .project
                    .as_deref()
                    .is_some_and(|p| self.is_sensitive_project(p));
            if should_mask {
                let orig_dom = tb.domain.clone();
                tb.app_name = self.force_app_display_name(&tb.app_name, orig_dom.as_deref());
                tb.project = tb.project.as_deref().map(|p| self.force_project(p));
                tb.domain = orig_dom.as_deref().map(|d| self.force_domain(d));
                tb.title_sample = self.force_title(tb.category);
                if self.enabled {
                    tb.category_id = tb.category_id.as_deref().map(|id| self.category_id(id));
                }
                tb.note = tb
                    .note
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .map(|n| self.force_note(n));
            }
        }

        for proj in &mut out.projects {
            if self.enabled || self.is_sensitive_project(&proj.name) {
                proj.name = self.force_project(&proj.name);
                let mut scrubbed = Vec::with_capacity(proj.sources.len());
                for src in &proj.sources {
                    let s = self.force_source_chip(src);
                    if !scrubbed.contains(&s) {
                        scrubbed.push(s);
                    }
                }
                proj.sources = scrubbed;
                if self.enabled {
                    proj.category_id = proj.category_id.as_deref().map(|id| self.category_id(id));
                }
            }
        }

        for app in &mut out.apps {
            self.redact_app_breakdown_in_place(app);
        }

        if self.enabled {
            if let Some(ref mut diag) = out.near_deep_diagnostic {
                if let FocusFailure::GraceExpired {
                    ref mut breaker_app_name,
                    ref mut breaker_domain,
                    ..
                } = diag.failure
                {
                    let orig_dom = breaker_domain.clone();
                    if let Some(ref app_lbl) = breaker_app_name {
                        *breaker_app_name =
                            Some(self.force_app_display_name(app_lbl, orig_dom.as_deref()));
                    }
                    *breaker_domain = orig_dom.as_deref().map(|d| self.force_domain(d));
                }
            }
        }

        out
    }

    /// Produce a zero-leak redacted copy of `PeriodSummary` (`Week`, `Month`, or `Custom`),
    /// preserving all durations, bar counts, categories, and switch counts while anonymizing
    /// all projects/domains (global `P`) or locked sensitive projects selectively.
    pub fn redact_period_summary(&mut self, period: &PeriodSummary) -> PeriodSummary {
        if !self.has_active_redaction() {
            return period.clone();
        }
        let names: Vec<&str> = period.projects.iter().map(|p| p.name.as_str()).collect();
        self.seed_projects(names);

        let mut out = period.clone();

        if let Some(ref mut longest) = out.longest_deep_block {
            longest.primary_project = longest
                .primary_project
                .as_deref()
                .map(|p| self.project(p));
        }

        for proj in &mut out.projects {
            if self.enabled || self.is_sensitive_project(&proj.name) {
                proj.name = self.force_project(&proj.name);
                let mut scrubbed = Vec::with_capacity(proj.sources.len());
                for src in &proj.sources {
                    let s = self.force_source_chip(src);
                    if !scrubbed.contains(&s) {
                        scrubbed.push(s);
                    }
                }
                proj.sources = scrubbed;
                if self.enabled {
                    proj.category_id = proj.category_id.as_deref().map(|id| self.category_id(id));
                }
            }
        }

        for app in &mut out.apps {
            self.redact_app_breakdown_in_place(app);
        }

        out
    }

    /// Produce a zero-leak redacted copy of `RhythmSummary`.
    pub fn redact_rhythm_summary(&mut self, rhythm: &RhythmSummary) -> RhythmSummary {
        if !self.has_active_redaction() {
            return rhythm.clone();
        }
        let mut out = rhythm.clone();

        if let Some(ref mut pb) = out.personal_best {
            pb.top_projects = pb
                .top_projects
                .iter()
                .map(|(name, secs)| (self.project(name), *secs))
                .collect();
        }

        for day in &mut out.heatmap {
            day.top_projects = day
                .top_projects
                .iter()
                .map(|(name, secs)| (self.project(name), *secs))
                .collect();
        }

        out
    }

    /// Produce a zero-leak redacted copy of a single-project multi-day `ProjectDossier`.
    /// When global `P` is active OR the dossier belongs to a locked sensitive project,
    /// anonymizes `project_name`, masks browser site suffixes in `apps`, and redacts `recent_notes`.
    pub fn redact_project_dossier(&mut self, dossier: &ProjectDossier) -> ProjectDossier {
        if !self.has_active_redaction() {
            return dossier.clone();
        }
        if !self.enabled && !self.is_sensitive_project(&dossier.project_name) {
            return dossier.clone();
        }
        let mut out = dossier.clone();
        out.project_name = self.force_project(&dossier.project_name);
        for app in &mut out.apps {
            app.display_name = self.force_app_display_name(&app.display_name, None);
        }
        for n in &mut out.recent_notes {
            n.note = self.force_note(&n.note);
        }
        out
    }

    /// Redact a `FocusCardData` in place (zero clone of `timeline_blocks` / `deep_blocks`).
    /// Under global `P`, anonymizes all projects/titles/domains and sets `privacy_mode = true, redacted = true`.
    /// Under selective sensitive-project lock (`!enabled`), anonymizes ONLY locked sensitive projects
    /// and populates `sensitive_redacted_count` while keeping `privacy_mode = false`.
    pub(crate) fn redact_focus_card_in_place(&mut self, out: &mut FocusCardData) {
        if out.language == LanguageMode::Auto && self.lang != LanguageMode::Auto {
            out.language = self.lang;
        }
        if !self.has_active_redaction() || out.redacted {
            return;
        }
        // Seed projects in rank order before rewriting
        for i in 0..out.top_projects.len() {
            let trimmed = out.top_projects[i].0.trim();
            if !trimmed.is_empty() && (self.enabled || self.is_sensitive_project(trimmed)) {
                let raw = out.top_projects[i].0.clone();
                let _ = self.force_project(&raw);
            }
        }

        let mut distinct_sensitive: HashSet<String> = HashSet::new();

        if self.enabled {
            out.privacy_mode = true;
            out.redacted = true;

            for (name, _, _, _) in &mut out.top_projects {
                if let Some(canon) = self.canonical_sensitive_key(name) {
                    distinct_sensitive.insert(canon);
                }
                *name = self.force_project(name);
            }

            for block in &mut out.deep_blocks {
                if let Some(p) = block.primary_project.as_deref() {
                    if let Some(canon) = self.canonical_sensitive_key(p) {
                        distinct_sensitive.insert(canon);
                    }
                }
                block.primary_project = block.primary_project.as_deref().map(|p| self.force_project(p));
            }

            for tb in &mut out.timeline_blocks {
                if let Some(p) = tb.project.as_deref() {
                    if let Some(canon) = self.canonical_sensitive_key(p) {
                        distinct_sensitive.insert(canon);
                    }
                }
                let orig_dom = tb.domain.take();
                tb.app_name = self.force_app_display_name(&tb.app_name, orig_dom.as_deref());
                tb.project = tb.project.as_deref().map(|p| self.force_project(p));
                tb.domain = orig_dom.as_deref().map(|d| self.force_domain(d));
                tb.title_sample = self.force_title(tb.category);
                if self.enabled {
                    tb.category_id = tb.category_id.as_deref().map(|id| self.category_id(id));
                }
                tb.note = tb
                    .note
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .map(|n| self.force_note(n));
            }
            for cid in &mut out.top_project_category_ids {
                *cid = cid.as_deref().map(|id| self.category_id(id));
            }
            if !out.category_colors.is_empty() {
                let mut remapped: BTreeMap<String, String> = BTreeMap::new();
                for (k, v) in std::mem::take(&mut out.category_colors) {
                    remapped.insert(self.category_id(&k), v);
                }
                out.category_colors = remapped;
            }
        } else {
            out.privacy_mode = false;

            for (name, _, _, _) in &mut out.top_projects {
                if let Some(canon) = self.canonical_sensitive_key(name) {
                    distinct_sensitive.insert(canon);
                    *name = self.force_project(name);
                }
            }

            for block in &mut out.deep_blocks {
                if let Some(p) = block.primary_project.clone() {
                    if let Some(canon) = self.canonical_sensitive_key(&p) {
                        distinct_sensitive.insert(canon);
                        block.primary_project = Some(self.force_project(&p));
                    }
                }
            }

            for tb in &mut out.timeline_blocks {
                if let Some(p) = tb.project.clone() {
                    if let Some(canon) = self.canonical_sensitive_key(&p) {
                        distinct_sensitive.insert(canon);
                        let orig_dom = tb.domain.take();
                        tb.app_name = self.force_app_display_name(&tb.app_name, orig_dom.as_deref());
                        tb.project = Some(self.force_project(&p));
                        tb.domain = orig_dom.as_deref().map(|d| self.force_domain(d));
                        tb.title_sample = self.force_title(tb.category);
                        tb.note = tb
                            .note
                            .as_deref()
                            .filter(|n| !n.trim().is_empty())
                            .map(|n| self.force_note(n));
                    }
                }
            }
        }

        out.sensitive_redacted_count = out
            .sensitive_redacted_count
            .max(distinct_sensitive.len().min(u16::MAX as usize) as u16);
    }

    /// Produce a zero-leak redacted copy of `FocusCardData`.
    pub fn redact_focus_card(&mut self, card: &FocusCardData) -> FocusCardData {
        if !self.has_active_redaction() {
            return card.clone();
        }
        let mut out = card.clone();
        self.redact_focus_card_in_place(&mut out);
        out
    }

    /// Produce a zero-leak redacted copy of `LiveCapsuleState`.
    pub fn redact_capsule_state(&mut self, state: &LiveCapsuleState) -> LiveCapsuleState {
        let mut out = state.clone();
        if out.language == LanguageMode::Auto && self.lang != LanguageMode::Auto {
            out.language = self.lang;
        }
        if !self.enabled || state.redacted {
            return out;
        }
        out.privacy_mode = true;
        out.redacted = true;
        out.app_name = self.app_display_name(&state.app_name, None);
        if !matches!(
            state.status,
            CapsuleStatus::Idle
                | CapsuleStatus::Paused
                | CapsuleStatus::FocusTimer
                | CapsuleStatus::FocusBreak
                | CapsuleStatus::DistractionAlert
                | CapsuleStatus::StretchAlert
        ) {
            out.status = CapsuleStatus::PrivacyLocked;
        }
        if !matches!(state.status, CapsuleStatus::Idle | CapsuleStatus::Paused)
            && !state.label.trim().is_empty()
        {
            out.label = self.project(&state.label);
        }
        out
    }

    /// Produce a complete zero-leak redacted copy of `DashboardSnapshot` covering
    /// Today, Rhythm, Rules/Projects, LiveState, and DataDir display string.
    pub fn redact_snapshot(&mut self, snap: &DashboardSnapshot) -> DashboardSnapshot {
        if !self.has_active_redaction() {
            return snap.clone();
        }
        // Pre-seed in canonical Today project rank order first, then configured projects
        let today_names: Vec<&str> = snap.day.projects.iter().map(|p| p.name.as_str()).collect();
        self.seed_projects(today_names);
        let cfg_names: Vec<&str> = snap.rules.projects.iter().map(|p| p.name.as_str()).collect();
        self.seed_projects(cfg_names);

        let day = self.redact_day_summary(&snap.day);
        let rhythm = self.redact_rhythm_summary(&snap.rhythm);
        let period_week = snap
            .period_week
            .as_ref()
            .map(|p| self.redact_period_summary(p));
        let period_month = snap
            .period_month
            .as_ref()
            .map(|p| self.redact_period_summary(p));
        let period_custom = snap
            .period_custom
            .as_ref()
            .map(|p| self.redact_period_summary(p));
        let data_dir_display = self.path(&snap.data_dir_display);

        let mut config = snap.config.clone();
        if self.enabled {
            config.privacy_mode = true;
        }

        let live = snap.live.as_ref().map(|lv| {
            let mut out_lv = lv.clone();
            if let Some(ref seg) = lv.current_segment {
                let cat = seg.cat.unwrap_or(Category::Uncategorized);
                out_lv.current_segment = Some(self.redact_segment(seg, cat));
            }
            out_lv
        });

        let mut rules = crate::model::RulesConfig {
            v: snap.rules.v,
            categories: snap.rules.categories.clone(),
            rules: snap.rules.rules.clone(),
            focus_groups: snap.rules.focus_groups.clone(),
            projects: snap.rules.projects.clone(),
            project_aliases: BTreeMap::new(),
            ignore_apps: snap.rules.ignore_apps.clone(),
        };

        if self.enabled {
            for cat in &mut rules.categories {
                let is_unmodified_builtin = cat.builtin
                    && builtin_category_def_labels(&cat.id)
                        .is_some_and(|(zh, ..)| cat.name.trim() == zh);
                if !is_unmodified_builtin {
                    let masked = self.category_name(cat);
                    cat.name = masked.clone();
                    cat.short_name = masked;
                }
                cat.id = self.category_id(&cat.id);
            }
        }

        for proj in &mut rules.projects {
            if self.enabled || self.is_sensitive_project(&proj.name) {
                proj.name = self.force_project(&proj.name);
                proj.aliases.clear();
            }
            if self.enabled {
                proj.category_id = proj.category_id.as_deref().map(|id| self.category_id(id));
            }
        }

        for (canon, aliases) in &snap.rules.project_aliases {
            if self.enabled || self.is_sensitive_project(canon) {
                rules
                    .project_aliases
                    .insert(self.force_project(canon), Vec::new());
            } else {
                rules.project_aliases.insert(canon.clone(), aliases.clone());
            }
        }

        for rule in &mut rules.rules {
            let redact_rule_patterns = !rule.builtin
                || rule.has_path_clause()
                || crate::rules::is_builtin_rule_modified_from_factory(rule);
            if self.enabled {
                rule.id = self.rule_id(&rule.id, rule.builtin && !rule.has_path_clause());
                rule.category_id = rule.category_id.as_deref().map(|id| self.category_id(id));
            }
            if let Some(p) = rule.assign_project.clone() {
                if self.enabled || self.is_sensitive_project(&p) {
                    rule.assign_project = Some(self.force_project(&p));
                }
            }
            if self.enabled && redact_rule_patterns {
                let redacted_token = match self.lang {
                    LanguageMode::En => "<redacted>",
                    LanguageMode::Auto | LanguageMode::Zh => "<已脱敏规则>",
                };
                let redacted_path = self.path("");
                if !rule.match_app.is_empty() {
                    rule.match_app = vec![redacted_token.into()];
                }
                rule.match_domain = rule
                    .match_domain
                    .iter()
                    .map(|d| self.force_domain(d))
                    .collect();
                if !rule.match_title_contains.is_empty() {
                    rule.match_title_contains = vec![redacted_token.into()];
                }
                if !rule.match_path.is_empty() {
                    rule.match_path = vec![redacted_path.clone()];
                }
                if !rule.exclude_app.is_empty() {
                    rule.exclude_app = vec![redacted_token.into()];
                }
                rule.exclude_domain = rule
                    .exclude_domain
                    .iter()
                    .map(|d| self.force_domain(d))
                    .collect();
                if !rule.exclude_title_contains.is_empty() {
                    rule.exclude_title_contains = vec![redacted_token.into()];
                }
                if !rule.exclude_path.is_empty() {
                    rule.exclude_path = vec![redacted_path];
                }
            }
        }

        if self.enabled {
            for fg in &mut rules.focus_groups {
                let orig_id = fg.id.clone();
                fg.name = self.focus_group_name(&orig_id, &fg.name);
                fg.id = self.focus_group_id(&orig_id);
                for sel in &mut fg.members {
                    self.redact_selector_in_place(sel);
                }
            }
        }

        DashboardSnapshot {
            date: snap.date.clone(),
            day,
            rhythm,
            rules,
            config,
            live,
            is_demo: snap.is_demo,
            data_dir_display,
            period_week,
            period_month,
            period_custom,
            daemon_runtime: snap.daemon_runtime.clone(),
            app_paths: if self.enabled {
                BTreeMap::new()
            } else {
                snap.app_paths.clone()
            },
            app_path_dict: if self.enabled {
                BTreeMap::new()
            } else {
                snap.app_path_dict.clone()
            },
            detected_library_dirs: if self.enabled {
                Vec::new()
            } else {
                snap.detected_library_dirs.clone()
            },
        }
    }
}

fn zh_project_code(mut idx: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push((b'A' + (idx % 26) as u8) as char);
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

/// Detect whether a string is already a redacted project alias so defensive callers never double-map.
pub fn is_redacted_project_alias(s: &str) -> bool {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("项目 ") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_uppercase());
    }
    if let Some(rest) = t.strip_prefix("Project ") {
        if ENGLISH_PHONETIC.contains(&rest) {
            return true;
        }
        if let Some(num) = rest.strip_prefix('#') {
            return !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit());
        }
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_uppercase());
    }
    false
}

fn looks_like_path_or_url(s: &str) -> bool {
    s.contains(":\\")
        || s.contains("://")
        || s.starts_with('/')
        || s.starts_with("\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AppBreakdown, DeepFocusBlock, HeatmapDay, ProjectBreakdown, SegmentState, TimelineBlock,
    };

    #[test]
    fn deterministic_project_and_domain_mapping_en_and_zh() {
        let mut zh = Redactor::new(true, LanguageMode::Zh);
        assert_eq!(zh.project("secret-payroll"), "项目 A");
        assert_eq!(zh.project("SECRET-PAYROLL"), "项目 A");
        assert_eq!(zh.project("q4-acquisition"), "项目 B");
        assert_eq!(zh.domain("internal.acme.corp"), "site-01");
        assert_eq!(zh.domain("INTERNAL.ACME.CORP"), "site-01");
        assert_eq!(zh.domain("hr.acme.corp"), "site-02");
        assert!(is_redacted_project_alias("项目 A"));

        let mut en = Redactor::new(true, LanguageMode::En);
        assert_eq!(en.project("secret-payroll"), "Project Alpha");
        assert_eq!(en.project("q4-acquisition"), "Project Beta");
        assert_eq!(en.project("third-secret"), "Project Gamma");
        assert!(is_redacted_project_alias("Project Alpha"));

        // Over 26 projects never collides back to A
        let mut many = Redactor::new(true, LanguageMode::Zh);
        let mut seen = std::collections::HashSet::new();
        for i in 0..40 {
            let alias = many.project(&format!("proj-{i}"));
            assert!(seen.insert(alias));
        }
    }

    #[test]
    fn strict_zero_leak_audit_on_day_summary_and_rhythm() {
        let secrets = [
            "acme-secret-merger",
            "Q4-机密薪资核算",
            "salary-2026.xlsx",
            "ceo-confidential-memo",
            "internal.acme-corp.dev",
            "C:\\Users\\alice\\Documents\\TopSecret",
        ];

        let day = DaySummary {
            date: "2026-12-01".into(),
            active_secs: 7200,
            deep_focus_secs: 5400,
            focus_score: 86,
            longest_deep: Some(DeepFocusBlock {
                start_ts: 1000,
                end_ts: 6400,
                start_sod: 36000,
                end_sod: 41400,
                focus_secs: 5400,
                total_span_secs: 5400,
                primary_project: Some(secrets[0].into()),
                primary_category: Category::Engineering,
                interruption_count: 0,
            }),
            deep_blocks: vec![DeepFocusBlock {
                start_ts: 1000,
                end_ts: 6400,
                start_sod: 36000,
                end_sod: 41400,
                focus_secs: 5400,
                total_span_secs: 5400,
                primary_project: Some(secrets[0].into()),
                primary_category: Category::Engineering,
                interruption_count: 0,
            }],
            timeline: vec![TimelineBlock {
                start_sod: 36000,
                end_sod: 41400,
                start_unix: 1000,
                end_unix: 6400,
                duration_secs: 5400,
                category: Category::Engineering,
                category_id: Some("engineering".into()),
                state: SegmentState::Active,
                app_name: format!("Edge · {}", secrets[4]),
                app_exe: "msedge.exe".into(),
                project: Some(secrets[1].into()),
                domain: Some(secrets[4].into()),
                title_sample: format!("{} - {}", secrets[2], secrets[3]),
                note: Some(format!("Note about {}", secrets[3])),
                is_manual: false,
                is_deep_focus: true,
                is_distraction: false,
                switches_inside: 1,
            }],
            projects: vec![
                ProjectBreakdown {
                    name: secrets[0].into(),
                    category: Category::Engineering,
                    category_id: Some("engineering".into()),
                    total_secs: 5400,
                    deep_secs: 5400,
                    share_pct: 75,
                    switches: 2,
                    sources: vec!["VS Code".into(), secrets[4].into()],
                    sensitive: true,
                },
                ProjectBreakdown {
                    name: secrets[1].into(),
                    category: Category::DesignWriting,
                    category_id: Some("design_writing".into()),
                    total_secs: 1800,
                    deep_secs: 0,
                    share_pct: 25,
                    switches: 1,
                    sources: vec!["Obsidian".into()],
                    sensitive: true,
                },
            ],
            apps: vec![AppBreakdown {
                project_usage: Default::default(),
                app_exe: "msedge.exe".into(),
                display_name: format!("Edge · {}", secrets[4]),
                domain: Some(secrets[4].into()),
                category: Category::ResearchWeb,
                category_id: Some("research_web".into()),
                total_secs: 1800,
                avg_span_secs: 900,
                switches: 2,
                is_distraction: false,
                is_passive_media: false,
                top_hint: format!("{} / {}", secrets[2], secrets[5]),
                project: Some(secrets[0].into()),
            }],
            ..DaySummary::default()
        };

        let rhythm = RhythmSummary {
            anchor_date: "2026-12-01".into(),
            start_date: "2026-07-15".into(),
            heatmap: vec![HeatmapDay {
                date: "2026-12-01".into(),
                weekday_mon0: 1,
                active_secs: 7200,
                deep_focus_secs: 5400,
                longest_deep_secs: 5400,
                longest_deep_start_sod: 36000,
                longest_deep_end_sod: 41400,
                context_switches: 3,
                focus_score: 86,
                intensity_level: 2,
                top_projects: vec![(secrets[0].into(), 5400), (secrets[1].into(), 1800)],
                mini_ribbon: vec![],
            }],
            ..RhythmSummary::default()
        };

        let mut rules_cfg = crate::rules::default_rules_config();
        rules_cfg.rules.push(crate::model::MatchRule {
            id: "usr-priv-exclude".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["msedge.exe".into()],
            match_domain: vec![secrets[4].into()],
            match_title_contains: vec![secrets[2].into()],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![format!("excl.{}", secrets[4])],
            exclude_title_contains: vec![secrets[3].into()],
            exclude_path: vec![],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some(secrets[0].into()),
            mark_distraction: Some(false),
        });

        let snap = DashboardSnapshot {
            date: "2026-12-01".into(),
            day: day.clone(),
            rhythm,
            rules: rules_cfg,
            data_dir_display: secrets[5].into(),
            period_week: Some(PeriodSummary {
                scope: crate::model::PeriodScope::Week,
                start_date: "2026-11-30".into(),
                end_date: "2026-12-01".into(),
                days_count: 2,
                active_days: 1,
                active_secs: 7200,
                deep_focus_secs: 5400,
                away_secs: 0,
                context_switches: 3,
                focus_interruptions: 1,
                longest_deep_block: day.longest_deep.clone(),
                longest_deep_date: Some("2026-12-01".into()),
                daily_bars: Vec::new(),
                projects: day.projects.clone(),
                apps: day.apps.clone(),
                prev_period_deep_secs: None,
            }),
            app_paths: BTreeMap::from([("code.exe".into(), secrets[5].into())]),
            ..DashboardSnapshot::default()
        };

        let mut redactor = Redactor::new(true, LanguageMode::En);
        let redacted = redactor.redact_snapshot(&snap);

        // Verify metrics preserved intact!
        assert_eq!(redacted.day.active_secs, 7200);
        assert_eq!(redacted.day.deep_focus_secs, 5400);
        assert_eq!(redacted.day.focus_score, 86);
        assert_eq!(redacted.day.projects[0].name, "Project Alpha");
        assert_eq!(redacted.day.projects[1].name, "Project Beta");
        let red_week = redacted.period_week.as_ref().unwrap();
        assert_eq!(red_week.active_secs, 7200);
        assert_eq!(red_week.projects[0].name, "Project Alpha");
        assert!(redacted.app_paths.is_empty());

        // Serialize everything to JSON and audit that ZERO secret strings survive!
        let serialized = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            serde_json::to_string(&redacted.day).unwrap(),
            serde_json::to_string(&redacted.rhythm).unwrap(),
            serde_json::to_string(&redacted.rules).unwrap(),
            serde_json::to_string(&redacted.period_week).unwrap(),
            serde_json::to_string(&redacted.app_paths).unwrap(),
            redacted.data_dir_display
        )
        .to_lowercase();

        for secret in &secrets {
            assert!(
                !serialized.contains(&secret.to_lowercase()),
                "PRIVACY LEAK DETECTED: `{secret}` survived redaction!"
            );
        }
    }

    #[test]
    fn redact_snapshot_masks_custom_rule_app_and_exclude_app_regex_patterns() {
        let mut rules_cfg = crate::rules::default_rules_config();
        rules_cfg.rules.push(crate::model::MatchRule {
            id: "usr-app-re-priv".into(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: vec!["re:^SecretInternalCorp.*\\.exe$".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            match_path: vec![],
            exclude_app: vec!["ConfidentialHelper.exe".into(), "re:PrivateTool.*".into()],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("secret-atlas".into()),
            mark_distraction: Some(false),
        });

        let snap = DashboardSnapshot {
            date: "2026-12-01".into(),
            rules: rules_cfg,
            ..DashboardSnapshot::default()
        };

        let mut red_en = Redactor::new(true, LanguageMode::En);
        let out_en = red_en.redact_snapshot(&snap);
        let r_en = out_en
            .rules
            .rules
            .iter()
            .find(|r| !r.builtin)
            .expect("custom rule retained");
        assert_eq!(r_en.id, "rule-1");
        assert_eq!(r_en.match_app, vec!["<redacted>"]);
        assert_eq!(r_en.exclude_app, vec!["<redacted>"]);

        let serialized_en = serde_json::to_string(&out_en.rules).unwrap().to_lowercase();
        for leak in ["secretinternalcorp", "confidentialhelper", "privatetool", "secret-atlas"] {
            assert!(!serialized_en.contains(leak), "leaked `{leak}` in EN redacted rules");
        }

        let mut red_zh = Redactor::new(true, LanguageMode::Zh);
        let out_zh = red_zh.redact_snapshot(&snap);
        let r_zh = out_zh
            .rules
            .rules
            .iter()
            .find(|r| !r.builtin)
            .expect("custom rule retained");
        assert_eq!(r_zh.id, "rule-1");
        assert_eq!(r_zh.match_app, vec!["<已脱敏规则>"]);
        assert_eq!(r_zh.exclude_app, vec!["<已脱敏规则>"]);
        // Builtin rule app patterns remain untouched
        assert!(out_zh.rules.rules.iter().any(|r| r.builtin && !r.match_app.is_empty()));
    }

    #[test]
    fn real_projects_and_domains_matching_alias_format_still_redact_without_collision() {
        // Real project literally named "Project Alpha" must still be anonymized in Zh mode
        let mut zh = Redactor::new(true, LanguageMode::Zh);
        assert_eq!(zh.project("Project Alpha"), "项目 A");
        assert_eq!(zh.project("项目 A"), "项目 B");

        // In En mode, "secret-client" + real "Project Alpha" must never collide onto the same alias
        let mut en = Redactor::new(true, LanguageMode::En);
        let a = en.project("secret-client");
        let b = en.project("Project Alpha");
        assert_eq!(a, "Project Alpha");
        assert_eq!(b, "Project Beta");
        assert_ne!(a, b);

        // Real internal host literally named "site-01" must not collide with another domain
        let d1 = en.domain("internal.corp");
        let d2 = en.domain("site-01");
        assert_eq!(d1, "site-01");
        assert_eq!(d2, "site-02");
        assert_ne!(d1, d2);

        // FocusCardData redacted once stays idempotent on subsequent redact_focus_card & SVG render
        let mut card = FocusCardData {
            scope: crate::model::ReportScope::Daily,
            date_label: "2026-12-12".into(),
            privacy_mode: true,
            redacted: false,
            top_projects: vec![("Project Alpha".into(), Category::Engineering, 3600, 100)],
            top_project_category_ids: vec![Some("engineering".into())],
            ..FocusCardData::default()
        };
        let mut card_red = Redactor::new(true, LanguageMode::Zh);
        let once = card_red.redact_focus_card(&card);
        assert!(once.redacted);
        assert_eq!(once.top_projects[0].0, "项目 A");
        let mut en_again = Redactor::new(true, LanguageMode::En);
        let twice = en_again.redact_focus_card(&once);
        assert_eq!(twice.top_projects[0].0, "项目 A", "already-redacted card must not double-map");

        // Unredacted raw card passed directly to SVG with privacy_mode=true still redacts "Project Alpha"
        card.redacted = false;
        let svg = crate::card_svg::render_focus_card_svg(&card, crate::model::ThemeMode::Obsidian);
        assert!(svg.contains("项目 A"));
        assert!(!svg.contains("Project Alpha"));
    }

    #[test]
    fn selective_sensitive_project_lock_masks_only_sensitive_projects_when_global_p_off() {
        use crate::model::{
            FocusSessionRecord, FocusSessionSummary, ProjectDossierApp, ProjectDossierDay,
            ProjectDossierNote, ProjectMeta,
        };

        let mut rules = crate::rules::default_rules_config();
        rules.projects = vec![
            ProjectMeta {
                name: "secret-payroll".into(),
                category: Category::DesignWriting,
                category_id: Some("design_writing".into()),
                sensitive: true,
                aliases: vec!["payroll-v2".into()],
            },
            ProjectMeta {
                name: "open-daydial".into(),
                category: Category::Engineering,
                category_id: Some("engineering".into()),
                sensitive: false,
                aliases: vec![],
            },
        ];

        let mut redactor = Redactor::for_export(false, LanguageMode::Zh, &rules);
        assert!(!redactor.is_enabled());
        assert!(redactor.has_active_redaction());
        assert_eq!(redactor.sensitive_count(), 1);
        assert!(redactor.is_project_redacted("secret-payroll"));
        assert!(redactor.is_project_redacted("PAYROLL-V2"));
        assert!(!redactor.is_project_redacted("open-daydial"));

        // Canonical name and alias map to the exact same anonymized code
        assert_eq!(redactor.project("secret-payroll"), "项目 A");
        assert_eq!(redactor.project("payroll-v2"), "项目 A");
        assert_eq!(redactor.project("open-daydial"), "open-daydial");

        let day = DaySummary {
            date: "2026-12-12".into(),
            active_secs: 7200,
            deep_focus_secs: 3600,
            longest_deep: Some(DeepFocusBlock {
                start_ts: 1000,
                end_ts: 4600,
                start_sod: 36000,
                end_sod: 39600,
                focus_secs: 3600,
                total_span_secs: 3600,
                primary_project: Some("secret-payroll".into()),
                primary_category: Category::DesignWriting,
                interruption_count: 0,
            }),
            deep_blocks: vec![],
            focus_sessions: FocusSessionSummary {
                completed_rounds: 2,
                aborted_rounds: 0,
                total_planned_secs: 3000,
                total_actual_secs: 3000,
                total_distractions: 0,
                sessions: vec![
                    FocusSessionRecord {
                        id: "fs-1".into(),
                        start_unix: 1000,
                        end_unix: 2500,
                        planned_secs: 1500,
                        actual_secs: 1500,
                        distractions: 0,
                        completed: true,
                        project: Some("secret-payroll".into()),
                    },
                    FocusSessionRecord {
                        id: "fs-2".into(),
                        start_unix: 3000,
                        end_unix: 4500,
                        planned_secs: 1500,
                        actual_secs: 1500,
                        distractions: 0,
                        completed: true,
                        project: Some("open-daydial".into()),
                    },
                ],
            },
            timeline: vec![
                TimelineBlock {
                    start_sod: 36000,
                    end_sod: 39600,
                    start_unix: 1000,
                    end_unix: 4600,
                    duration_secs: 3600,
                    category: Category::DesignWriting,
                    category_id: Some("design_writing".into()),
                    state: SegmentState::Active,
                    app_name: "Edge · hr.secret.corp".into(),
                    app_exe: "msedge.exe".into(),
                    project: Some("secret-payroll".into()),
                    domain: Some("hr.secret.corp".into()),
                    title_sample: "Q4 Salary Sheet".into(),
                    note: Some("Executive review note".into()),
                    is_manual: false,
                    is_deep_focus: true,
                    is_distraction: false,
                    switches_inside: 0,
                },
                TimelineBlock {
                    start_sod: 40000,
                    end_sod: 43600,
                    start_unix: 5000,
                    end_unix: 8600,
                    duration_secs: 3600,
                    category: Category::Engineering,
                    category_id: Some("engineering".into()),
                    state: SegmentState::Active,
                    app_name: "VS Code".into(),
                    app_exe: "Code.exe".into(),
                    project: Some("open-daydial".into()),
                    domain: None,
                    title_sample: "main.rs - open-daydial".into(),
                    note: Some("Public refactor note".into()),
                    is_manual: false,
                    is_deep_focus: false,
                    is_distraction: false,
                    switches_inside: 0,
                },
            ],
            projects: vec![
                ProjectBreakdown {
                    name: "open-daydial".into(),
                    category: Category::Engineering,
                    category_id: Some("engineering".into()),
                    total_secs: 3600,
                    deep_secs: 0,
                    share_pct: 50,
                    switches: 1,
                    sources: vec!["VS Code".into(), "GitHub".into()],
                    sensitive: false,
                },
                ProjectBreakdown {
                    name: "secret-payroll".into(),
                    category: Category::DesignWriting,
                    category_id: Some("design_writing".into()),
                    total_secs: 3600,
                    deep_secs: 3600,
                    share_pct: 50,
                    switches: 1,
                    sources: vec!["VS Code".into(), "hr.secret.corp".into()],
                    sensitive: true,
                },
            ],
            apps: vec![
                AppBreakdown {
                    app_exe: "msedge.exe".into(),
                    display_name: "Edge · hr.secret.corp".into(),
                    domain: Some("hr.secret.corp".into()),
                    category: Category::DesignWriting,
                    category_id: Some("design_writing".into()),
                    total_secs: 3600,
                    avg_span_secs: 3600,
                    switches: 1,
                    is_distraction: false,
                    is_passive_media: false,
                    project_usage: BTreeMap::from([("secret-payroll".into(), (3600, 1))]),
                    top_hint: "Q4 Salary Sheet".into(),
                    project: Some("secret-payroll".into()),
                },
                AppBreakdown {
                    app_exe: "Code.exe".into(),
                    display_name: "VS Code".into(),
                    domain: None,
                    category: Category::Engineering,
                    category_id: Some("engineering".into()),
                    total_secs: 3600,
                    avg_span_secs: 3600,
                    switches: 1,
                    is_distraction: false,
                    is_passive_media: false,
                    project_usage: BTreeMap::from([("open-daydial".into(), (3600, 1))]),
                    top_hint: "main.rs".into(),
                    project: Some("open-daydial".into()),
                },
            ],
            ..DaySummary::default()
        };

        let mut r_day = Redactor::for_export(false, LanguageMode::Zh, &rules);
        let red_day = r_day.redact_day_summary(&day);
        assert_eq!(red_day.projects[0].name, "open-daydial");
        assert_eq!(red_day.projects[0].sources, vec!["VS Code", "GitHub"]);
        assert_eq!(red_day.projects[1].name, "项目 A");
        assert!(red_day.projects[1].sources.contains(&"VS Code".to_string()));
        assert!(!red_day.projects[1].sources.iter().any(|s| s.contains("hr.secret.corp")));
        assert_eq!(red_day.longest_deep.as_ref().unwrap().primary_project.as_deref(), Some("项目 A"));
        assert_eq!(red_day.focus_sessions.sessions[0].project.as_deref(), Some("项目 A"));
        assert_eq!(red_day.focus_sessions.sessions[1].project.as_deref(), Some("open-daydial"));
        // Sensitive timeline block masked, non-sensitive kept plaintext
        assert!(!red_day.timeline[0].title_sample.contains("Salary"));
        assert!(!red_day.timeline[0].app_name.contains("hr.secret.corp"));
        assert_eq!(red_day.timeline[0].note.as_deref(), Some("已脱敏备注"));
        assert_eq!(red_day.timeline[1].title_sample, "main.rs - open-daydial");
        assert_eq!(red_day.timeline[1].note.as_deref(), Some("Public refactor note"));
        // App 100% sensitive has domain/display_name/hint scrubbed; non-sensitive app preserved
        assert!(red_day.apps[0].top_hint.is_empty());
        assert!(!red_day.apps[0].display_name.contains("hr.secret.corp"));
        assert_eq!(red_day.apps[1].top_hint, "main.rs");

        // Dossier selective redaction
        let sens_dossier = ProjectDossier {
            project_name: "secret-payroll".into(),
            window_days: 14,
            start_date: "2026-11-29".into(),
            end_date: "2026-12-12".into(),
            total_secs: 3600,
            deep_secs: 3600,
            active_days: 1,
            avg_active_day_secs: 3600,
            sensitive: true,
            daily_series: vec![ProjectDossierDay {
                date: "2026-12-12".into(),
                total_secs: 3600,
                deep_secs: 3600,
            }],
            apps: vec![ProjectDossierApp {
                app_exe: "msedge.exe".into(),
                display_name: "Edge · hr.secret.corp".into(),
                total_secs: 3600,
                share_pct: 100,
            }],
            recent_notes: vec![ProjectDossierNote {
                date: "2026-12-12".into(),
                start_sod: 36000,
                end_sod: 39600,
                note: "Confidential payroll note".into(),
            }],
        };
        let red_dossier = r_day.redact_project_dossier(&sens_dossier);
        assert_eq!(red_dossier.project_name, "项目 A");
        assert!(!red_dossier.apps[0].display_name.contains("hr.secret.corp"));
        assert_eq!(red_dossier.recent_notes[0].note, "已脱敏备注");

        let pub_dossier = ProjectDossier {
            project_name: "open-daydial".into(),
            sensitive: false,
            ..sens_dossier.clone()
        };
        let pub_out = r_day.redact_project_dossier(&pub_dossier);
        assert_eq!(pub_out.project_name, "open-daydial");
        assert_eq!(pub_out.recent_notes[0].note, "Confidential payroll note");
    }

    #[test]
    fn privacy_mode_redacts_custom_and_renamed_categories_and_modified_builtin_rules() {
        let mut rules = crate::rules::default_rules_config();
        let custom_cat = crate::rules::create_custom_category(
            &mut rules,
            "客户隐私审计",
            "emerald",
            crate::model::FocusRole::Deep,
        );
        let ascii_secret_cat = crate::rules::create_custom_category(
            &mut rules,
            "Secret Client Alpha",
            "teal",
            crate::model::FocusRole::Deep,
        );
        assert!(
            ascii_secret_cat.id.contains("secret"),
            "ASCII custom category id carries slug: {}",
            ascii_secret_cat.id
        );
        crate::rules::update_category(
            &mut rules,
            "research_web",
            "机密竞品调研",
            "violet",
            crate::model::FocusRole::Neutral,
        );
        // Modify a built-in rule with a private internal domain
        let dev_rule = rules
            .rules
            .iter_mut()
            .find(|r| r.id == "builtin-web-code-forges")
            .expect("builtin-web-code-forges exists");
        dev_rule.match_domain.push("vault.secret-corp.internal".into());

        let mut day = DaySummary::default();
        day.date = "2026-12-13".into();
        day.category_id_secs
            .insert(ascii_secret_cat.id.clone(), 1800);
        day.projects.push(ProjectBreakdown {
            name: "Project X".into(),
            category: Category::Uncategorized,
            category_id: Some(ascii_secret_cat.id.clone()),
            total_secs: 1800,
            deep_secs: 1800,
            share_pct: 100,
            switches: 1,
            sources: vec!["VS Code".into()],
            sensitive: false,
        });
        day.apps.push(AppBreakdown {
            app_exe: "Code.exe".into(),
            display_name: "VS Code".into(),
            domain: None,
            category: Category::Uncategorized,
            category_id: Some(ascii_secret_cat.id.clone()),
            total_secs: 1800,
            avg_span_secs: 1800,
            switches: 1,
            is_distraction: false,
            is_passive_media: false,
            project_usage: BTreeMap::new(),
            top_hint: "secret.rs".into(),
            project: Some("Project X".into()),
        });
        day.timeline.push(TimelineBlock {
            start_sod: 36000,
            end_sod: 37800,
            start_unix: 1000,
            end_unix: 2800,
            duration_secs: 1800,
            category: Category::Uncategorized,
            category_id: Some(ascii_secret_cat.id.clone()),
            state: SegmentState::Active,
            app_name: "VS Code".into(),
            app_exe: "Code.exe".into(),
            project: Some("Project X".into()),
            domain: None,
            title_sample: "secret.rs".into(),
            note: None,
            is_manual: false,
            is_deep_focus: true,
            is_distraction: false,
            switches_inside: 0,
        });

        let snap = crate::model::DashboardSnapshot {
            date: day.date.clone(),
            day: day.clone(),
            rules: rules.clone(),
            ..Default::default()
        };

        // ZH Privacy Mode
        let mut r_zh = Redactor::new(true, LanguageMode::Zh);
        let unchanged = rules
            .categories
            .iter()
            .find(|c| c.id == "engineering")
            .unwrap();
        assert_eq!(r_zh.category_name(unchanged), "工程与代码");
        let masked_custom = r_zh.category_name(&custom_cat);
        assert!(masked_custom.starts_with("分类 "));
        assert!(!masked_custom.contains("客户隐私审计"));

        let red_snap = r_zh.redact_snapshot(&snap);
        assert!(
            !red_snap
                .rules
                .categories
                .iter()
                .any(|c| c.name.contains("客户隐私审计")
                    || c.name.contains("Secret Client")
                    || c.id.contains("secret")),
            "redacted snapshot categories leaked custom name or ASCII slug: {:?}",
            red_snap.rules.categories
        );
        assert!(
            !red_snap
                .day
                .category_id_secs
                .keys()
                .any(|k| k.contains("secret")),
            "redacted day category_id_secs leaked ASCII slug"
        );
        assert!(
            !red_snap.day.timeline[0]
                .category_id
                .as_deref()
                .unwrap_or("")
                .contains("secret"),
            "redacted timeline category_id leaked ASCII slug"
        );
        assert!(
            !red_snap.day.apps[0]
                .category_id
                .as_deref()
                .unwrap_or("")
                .contains("secret"),
            "redacted app category_id leaked ASCII slug"
        );
        let red_renamed = red_snap
            .rules
            .categories
            .iter()
            .find(|c| c.id == "research_web")
            .unwrap();
        assert!(!red_renamed.name.contains("机密竞品调研"));
        let red_dev = red_snap
            .rules
            .rules
            .iter()
            .find(|r| r.id == "builtin-web-code-forges")
            .unwrap();
        assert!(
            !red_dev
                .match_domain
                .iter()
                .any(|d| d.contains("secret-corp")),
            "modified built-in rule must be redacted in redact_snapshot"
        );

        // JSON & CSV exports + FocusCardData must also never leak ASCII custom category slugs
        let mut r_json = Redactor::new(true, LanguageMode::En);
        let json_out = crate::report::export_day_json(&day, &mut r_json);
        assert!(
            !json_out.to_lowercase().contains("secret"),
            "Privacy JSON export leaked custom category slug:\n{json_out}"
        );

        let seg = ActivitySegment {
            v: 1,
            s: 1000,
            e: 2800,
            app: "Code.exe".into(),
            name: "VS Code".into(),
            title: "secret.rs".into(),
            dom: None,
            cat: Some(Category::Uncategorized),
            cat_id: Some(ascii_secret_cat.id.clone()),
            proj: Some("Project X".into()),
            state: SegmentState::Active,
            note: None,
            manual: false,
            src: None,
            path_id: None,
        };
        let mut r_csv = Redactor::new(true, LanguageMode::En);
        let csv_out = crate::report::export_segments_csv(&[seg], &mut r_csv);
        assert!(
            !csv_out.to_lowercase().contains("secret"),
            "Privacy CSV export leaked custom category slug:\n{csv_out}"
        );

        let mut card = FocusCardData::default();
        card.timeline_blocks = day.timeline.clone();
        card.top_project_category_ids = vec![Some(ascii_secret_cat.id.clone())];
        card.category_colors
            .insert(ascii_secret_cat.id.clone(), "teal".into());
        let mut r_card = Redactor::new(true, LanguageMode::En);
        let red_card = r_card.redact_focus_card(&card);
        let mapped_id = red_card.top_project_category_ids[0]
            .as_deref()
            .expect("mapped category id");
        assert!(!mapped_id.contains("secret"));
        assert_eq!(
            red_card.category_colors.get(mapped_id).map(String::as_str),
            Some("teal"),
            "FocusCardData category_colors must stay keyed to redacted category_id"
        );
        assert!(!red_card.category_colors.keys().any(|k| k.contains("secret")));

        // EN Privacy Mode
        let mut r_en = Redactor::new(true, LanguageMode::En);
        assert_eq!(r_en.category_name(unchanged), "Coding");
        let masked_en = r_en.category_name(&custom_cat);
        assert!(masked_en.starts_with("Category "));
    }

    #[test]
    fn redactor_clears_path_id_and_scrubs_path_rules_focus_groups_and_diagnostics() {
        use crate::model::{
            AppPathDictEntry, FocusGroup, MatchRule, NearDeepStretch, PathId, ProjectMeta,
            RuleSelector,
        };

        let pid_secret = PathId::new(424_242).unwrap();
        let pid_public = PathId::new(999_111).unwrap();

        let mut rules_cfg = crate::rules::default_rules_config();
        rules_cfg.projects.push(ProjectMeta {
            name: "AcmeSecretDeal".into(),
            category: Category::Engineering,
            category_id: Some("engineering".into()),
            sensitive: true,
            aliases: vec!["acme-nda".into()],
        });
        rules_cfg.rules.push(MatchRule {
            id: "user-dir-acmesecretdeal-custom".into(),
            priority: 1200,
            enabled: true,
            builtin: false,
            match_app: vec!["python.exe".into()],
            match_path: vec![r"D:\Clients\AcmeSecretDeal\venv".into()],
            exclude_path: vec![r"D:\Clients\AcmeSecretDeal\tmp".into()],
            assign_category: Category::Engineering,
            category_id: Some("engineering".into()),
            assign_project: Some("AcmeSecretDeal".into()),
            mark_distraction: Some(false),
            ..MatchRule::default()
        });
        rules_cfg.focus_groups.push(FocusGroup {
            id: "fg-acmesecret-group".into(),
            name: "Acme 机密投研组".into(),
            enabled: true,
            members: vec![
                RuleSelector {
                    match_app: vec!["SecretTerminal.exe".into()],
                    match_path: vec![r"D:\Clients\AcmeSecretDeal\tools".into()],
                    ..RuleSelector::default()
                },
                RuleSelector {
                    match_domain: vec!["portal.acmesecret.internal".into()],
                    match_title_contains: vec!["AcmeConfidential".into()],
                    exclude_path: vec![r"D:\Clients\AcmeSecretDeal\public".into()],
                    ..RuleSelector::default()
                },
            ],
        });

        let secret_seg = ActivitySegment {
            v: 1,
            s: 1000,
            e: 2800,
            app: "python.exe".into(),
            name: "Python".into(),
            title: "valuation.py - AcmeSecretDeal".into(),
            proj: Some("AcmeSecretDeal".into()),
            dom: None,
            src: None,
            cat: Some(Category::Engineering),
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: Some(pid_secret),
        };
        let public_seg = ActivitySegment {
            proj: Some("OpenSourceDayDial".into()),
            title: "main.rs".into(),
            path_id: Some(pid_public),
            ..secret_seg.clone()
        };

        // 1. Selective Sensitive Project Lock (`P = false`): clears `path_id` on sensitive segment, keeps public `path_id`!
        let mut r_selective = Redactor::for_export(false, LanguageMode::Zh, &rules_cfg);
        assert_eq!(
            r_selective.redact_segment(&secret_seg, Category::Engineering).path_id,
            None,
            "sensitive project lock must strip path_id to prevent correlation"
        );
        assert_eq!(
            r_selective.redact_segment(&public_seg, Category::Engineering).path_id,
            Some(pid_public),
            "non-sensitive segment with global P=false keeps path_id"
        );

        // 2. Global Privacy Mode (`P = true`): strips `path_id` on ALL segments, scrubs `near_deep_diagnostic`,
        //    anonymizes `match_path`/`exclude_path`, `focus_groups`, custom `rule.id`s, `app_paths`, and `app_path_dict`!
        let mut day = DaySummary {
            date: "2026-12-15".into(),
            active_secs: 1800,
            near_deep_diagnostic: Some(NearDeepStretch {
                start_sod: 36_000,
                end_sod: 37_500,
                focus_secs: 1380,
                core_secs: 1380,
                span_secs: 1500,
                failure: FocusFailure::GraceExpired {
                    at_sod: 37_080,
                    break_secs: 120,
                    is_away: false,
                    breaker_app_name: Some("Chrome · portal.acmesecret.internal".into()),
                    breaker_domain: Some("portal.acmesecret.internal".into()),
                },
            }),
            ..DaySummary::default()
        };
        let snap = DashboardSnapshot {
            date: "2026-12-15".into(),
            day: day.clone(),
            rules: rules_cfg,
            live: Some( crate::model::LiveState {
                current_segment: Some(public_seg),
                ..Default::default()
            }),
            app_paths: BTreeMap::from([(
                "python.exe".into(),
                r"D:\Clients\AcmeSecretDeal\venv\Scripts\python.exe".into(),
            )]),
            app_path_dict: BTreeMap::from([(
                pid_secret,
                AppPathDictEntry {
                    exe: "python.exe".into(),
                    path: r"D:\Clients\AcmeSecretDeal\venv\Scripts\python.exe".into(),
                    real: Some(r"E:\PhysicalVault\AcmeSecretDeal\python.exe".into()),
                },
            )]),
            ..DashboardSnapshot::default()
        };

        let mut r_priv = Redactor::new(true, LanguageMode::Zh);
        let red_snap = r_priv.redact_snapshot(&snap);
        assert!(red_snap.app_paths.is_empty());
        assert!(red_snap.app_path_dict.is_empty());
        assert_eq!(
            red_snap.live.as_ref().unwrap().current_segment.as_ref().unwrap().path_id,
            None
        );
        assert_eq!(red_snap.rules.focus_groups[0].name, "组合 1");
        assert_eq!(red_snap.rules.focus_groups[0].id, "fg-1");

        let diag_str = format!("{:?}", red_snap.day.near_deep_diagnostic).to_lowercase();
        assert!(!diag_str.contains("acmesecret"));

        day.near_deep_diagnostic = None;
        let dumped = format!(
            "{}\n{}\n{}",
            serde_json::to_string(&red_snap.rules).unwrap(),
            serde_json::to_string(&red_snap.app_path_dict).unwrap(),
            serde_json::to_string(&red_snap.live).unwrap()
        )
        .to_lowercase();
        for secret in [
            "acmesecret",
            "acmeconfidential",
            "secretterminal",
            "physicalvault",
            "机密投研组",
        ] {
            assert!(
                !dumped.contains(secret),
                "PRIVACY LEAK in redact_snapshot: `{secret}` survived in:\n{dumped}"
            );
        }
    }
}
