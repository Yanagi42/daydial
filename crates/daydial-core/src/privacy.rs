//! Zero-side-channel deterministic Privacy Mode (`P`) redactor.
//!
//! Maps real project names to stable, clean aliases (`项目 A / B / C` in Chinese,
//! `Project Alpha / Beta / Gamma` in English), masks domains (`site-01`, `site-02`, ...),
//! completely hides window titles / file paths / hints, and preserves all focus timing,
//! categories, Focus Quality Scores, deep-focus windows, and 20-week heatmaps.

use std::collections::{BTreeMap, HashMap};

use crate::model::{
    ActivitySegment, CapsuleStatus, Category, DashboardSnapshot, DaySummary, FocusCardData,
    LanguageMode, LiveCapsuleState, PeriodSummary, RhythmSummary,
};

/// Convenience alias for `Redactor`.
pub type PrivacyRedactor = Redactor;

const ENGLISH_PHONETIC: [&str; 24] = [
    "Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta", "Eta", "Theta", "Iota", "Kappa",
    "Lambda", "Mu", "Nu", "Xi", "Omicron", "Pi", "Rho", "Sigma", "Tau", "Upsilon", "Phi", "Chi",
    "Psi", "Omega",
];

/// Safe well-known desktop tool/app names that carry zero private project or URL information.
const SAFE_TOOL_SOURCES: [&str; 32] = [
    "vs code",
    "cursor",
    "windsurf",
    "zed",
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
}

impl Redactor {
    pub fn new(enabled: bool, lang: LanguageMode) -> Self {
        Self {
            enabled,
            lang,
            project_map: HashMap::new(),
            domain_map: HashMap::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn language(&self) -> LanguageMode {
        self.lang
    }

    /// Pre-seed project names in a canonical order (e.g., descending duration)
    /// so the #1 project always maps to `项目 A` / `Project Alpha` across all surfaces.
    pub fn seed_projects<'a>(&mut self, names: impl IntoIterator<Item = &'a str>) {
        if !self.enabled {
            return;
        }
        for name in names {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !is_redacted_project_alias(trimmed) {
                let _ = self.project(trimmed);
            }
        }
    }

    /// Deterministically map a real project name to a clean alias.
    pub fn project(&mut self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if is_redacted_project_alias(trimmed) {
            return trimmed.to_string();
        }
        let key = trimmed.to_lowercase();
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

    /// Deterministically map a domain/site name to `site-01`, `site-02`, ...
    pub fn domain(&mut self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if is_redacted_domain_alias(trimmed) {
            return trimmed.to_string();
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

    /// Mask any window title to a category-only label (zero original characters survive).
    pub fn title(&self, raw: &str, category: Category) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        match self.lang {
            LanguageMode::En => format!("{} Session", category.label_en()),
            LanguageMode::Auto | LanguageMode::Zh => format!("{}（已脱敏）", category.label_zh()),
        }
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
        if raw.trim().is_empty() {
            return String::new();
        }
        match self.lang {
            LanguageMode::En => "[redacted note]".to_string(),
            LanguageMode::Auto | LanguageMode::Zh => "已脱敏备注".to_string(),
        }
    }

    /// Redact local filesystem paths / usernames.
    pub fn path(&self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        "~/.local/DayDial".to_string()
    }

    /// Scrub an app display name so browser site suffixes (`"Edge · GitHub"`, `"Chrome · internal.corp"`)
    /// never leak private domains while desktop tool names (`"VS Code"`, `"Figma"`) remain legible.
    pub fn app_display_name(&mut self, raw: &str, domain: Option<&str>) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        if let Some((left, right)) = raw.split_once(" · ") {
            let masked_site = match domain.filter(|d| !d.trim().is_empty()) {
                Some(d) => self.domain(d),
                None => self.domain(right),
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
                return self.domain(dom);
            }
        }
        raw.to_string()
    }

    /// Scrub a project cross-app source chip (keeps desktop tool names like `VS Code` / `终端`,
    /// masks website/domain names like `GitHub` or `internal.corp.io`).
    pub fn source_chip(&mut self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_string();
        }
        let lower = raw.trim().to_lowercase();
        if SAFE_TOOL_SOURCES.iter().any(|s| *s == lower) {
            return raw.trim().to_string();
        }
        self.domain(raw)
    }

    /// Produce a redacted copy of an `ActivitySegment`.
    pub fn redact_segment(&mut self, seg: &ActivitySegment, category: Category) -> ActivitySegment {
        if !self.enabled {
            return seg.clone();
        }
        let mut out = seg.clone();
        let orig_dom = seg.dom.clone();
        out.name = self.app_display_name(&seg.name, orig_dom.as_deref());
        out.title = self.title(&seg.title, category);
        out.proj = seg.proj.as_deref().map(|p| self.project(p));
        out.dom = orig_dom.as_deref().map(|d| self.domain(d));
        out.note = seg
            .note
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .map(|n| self.note(n));
        out
    }

    /// Produce a zero-leak redacted copy of `DaySummary`, preserving all metrics,
    /// categories, durations, switch counts, hourly arrays, and deep-focus time windows.
    pub fn redact_day_summary(&mut self, day: &DaySummary) -> DaySummary {
        if !self.enabled {
            return day.clone();
        }
        // Seed in project rank order so #1 project is always Project A / Alpha
        let names: Vec<&str> = day.projects.iter().map(|p| p.name.as_str()).collect();
        self.seed_projects(names);

        let mut out = day.clone();

        if let Some(ref mut longest) = out.longest_deep {
            longest.primary_project = longest
                .primary_project
                .as_deref()
                .map(|p| self.project(p));
        }

        for block in &mut out.deep_blocks {
            block.primary_project = block.primary_project.as_deref().map(|p| self.project(p));
        }

        for tb in &mut out.timeline {
            let orig_dom = tb.domain.clone();
            tb.app_name = self.app_display_name(&tb.app_name, orig_dom.as_deref());
            tb.project = tb.project.as_deref().map(|p| self.project(p));
            tb.domain = orig_dom.as_deref().map(|d| self.domain(d));
            tb.title_sample = self.title(&tb.title_sample, tb.category);
            tb.note = tb
                .note
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .map(|n| self.note(n));
        }

        for proj in &mut out.projects {
            proj.name = self.project(&proj.name);
            let mut scrubbed = Vec::with_capacity(proj.sources.len());
            for src in &proj.sources {
                let s = self.source_chip(src);
                if !scrubbed.contains(&s) {
                    scrubbed.push(s);
                }
            }
            proj.sources = scrubbed;
        }

        for app in &mut out.apps {
            let orig_dom = app.domain.clone();
            app.display_name = self.app_display_name(&app.display_name, orig_dom.as_deref());
            app.domain = orig_dom.as_deref().map(|d| self.domain(d));
            app.top_hint = self.hint(&app.top_hint);
            app.project = app.project.as_deref().map(|p| self.project(p));
        }

        out
    }

    /// Produce a zero-leak redacted copy of `PeriodSummary` (`Week` or `Month`), preserving
    /// all durations, bar counts, categories, and switch counts while anonymizing projects,
    /// domains, and hints.
    pub fn redact_period_summary(&mut self, period: &PeriodSummary) -> PeriodSummary {
        if !self.enabled {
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
            proj.name = self.project(&proj.name);
            let mut scrubbed = Vec::with_capacity(proj.sources.len());
            for src in &proj.sources {
                let s = self.source_chip(src);
                if !scrubbed.contains(&s) {
                    scrubbed.push(s);
                }
            }
            proj.sources = scrubbed;
        }

        for app in &mut out.apps {
            let orig_dom = app.domain.clone();
            app.display_name = self.app_display_name(&app.display_name, orig_dom.as_deref());
            app.domain = orig_dom.as_deref().map(|d| self.domain(d));
            app.top_hint = self.hint(&app.top_hint);
            app.project = app.project.as_deref().map(|p| self.project(p));
        }

        out
    }

    /// Produce a zero-leak redacted copy of `RhythmSummary`.
    pub fn redact_rhythm_summary(&mut self, rhythm: &RhythmSummary) -> RhythmSummary {
        if !self.enabled {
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

    /// Redact a `FocusCardData` in place (zero clone of `timeline_blocks` / `deep_blocks`).
    pub(crate) fn redact_focus_card_in_place(&mut self, out: &mut FocusCardData) {
        if !self.enabled {
            return;
        }
        // Seed projects in rank order before rewriting
        for i in 0..out.top_projects.len() {
            let trimmed = out.top_projects[i].0.trim();
            if !trimmed.is_empty() && !is_redacted_project_alias(trimmed) {
                let raw = out.top_projects[i].0.clone();
                let _ = self.project(&raw);
            }
        }

        out.privacy_mode = true;

        for (name, _, _, _) in &mut out.top_projects {
            *name = self.project(name);
        }

        for block in &mut out.deep_blocks {
            block.primary_project = block.primary_project.as_deref().map(|p| self.project(p));
        }

        for tb in &mut out.timeline_blocks {
            let orig_dom = tb.domain.take();
            tb.app_name = self.app_display_name(&tb.app_name, orig_dom.as_deref());
            tb.project = tb.project.as_deref().map(|p| self.project(p));
            tb.domain = orig_dom.as_deref().map(|d| self.domain(d));
            tb.title_sample = self.title(&tb.title_sample, tb.category);
            tb.note = tb
                .note
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .map(|n| self.note(n));
        }
    }

    /// Produce a zero-leak redacted copy of `FocusCardData`.
    pub fn redact_focus_card(&mut self, card: &FocusCardData) -> FocusCardData {
        if !self.enabled {
            return card.clone();
        }
        let mut out = card.clone();
        self.redact_focus_card_in_place(&mut out);
        out
    }

    /// Produce a zero-leak redacted copy of `LiveCapsuleState`.
    pub fn redact_capsule_state(&mut self, state: &LiveCapsuleState) -> LiveCapsuleState {
        if !self.enabled {
            return state.clone();
        }
        let mut out = state.clone();
        out.privacy_mode = true;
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
        if !self.enabled {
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
        let data_dir_display = self.path(&snap.data_dir_display);

        let mut config = snap.config.clone();
        config.privacy_mode = true;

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
            projects: snap.rules.projects.clone(),
            project_aliases: BTreeMap::new(),
            ignore_apps: snap.rules.ignore_apps.clone(),
        };

        for proj in &mut rules.projects {
            proj.name = self.project(&proj.name);
            proj.aliases.clear();
        }

        for (canon, _) in &snap.rules.project_aliases {
            rules.project_aliases.insert(self.project(canon), Vec::new());
        }

        for rule in &mut rules.rules {
            if let Some(p) = rule.assign_project.clone() {
                rule.assign_project = Some(self.project(&p));
            }
            if !rule.builtin {
                let redacted_token = match self.lang {
                    LanguageMode::En => "<redacted>",
                    LanguageMode::Auto | LanguageMode::Zh => "<已脱敏规则>",
                };
                if !rule.match_app.is_empty() {
                    rule.match_app = vec![redacted_token.into()];
                }
                rule.match_domain = rule
                    .match_domain
                    .iter()
                    .map(|d| self.domain(d))
                    .collect();
                if !rule.match_title_contains.is_empty() {
                    rule.match_title_contains = vec![redacted_token.into()];
                }
                if !rule.exclude_app.is_empty() {
                    rule.exclude_app = vec![redacted_token.into()];
                }
                rule.exclude_domain = rule
                    .exclude_domain
                    .iter()
                    .map(|d| self.domain(d))
                    .collect();
                if !rule.exclude_title_contains.is_empty() {
                    rule.exclude_title_contains = vec![redacted_token.into()];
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
            app_paths: BTreeMap::new(),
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

fn is_redacted_domain_alias(s: &str) -> bool {
    if let Some(rest) = s.trim().strip_prefix("site-") {
        return rest.len() >= 2 && rest.bytes().all(|b| b.is_ascii_digit());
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
            exclude_app: vec![],
            exclude_domain: vec![format!("excl.{}", secrets[4])],
            exclude_title_contains: vec![secrets[3].into()],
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
            exclude_app: vec!["ConfidentialHelper.exe".into(), "re:PrivateTool.*".into()],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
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
            .find(|r| r.id == "usr-app-re-priv")
            .expect("custom rule retained");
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
            .find(|r| r.id == "usr-app-re-priv")
            .expect("custom rule retained");
        assert_eq!(r_zh.match_app, vec!["<已脱敏规则>"]);
        assert_eq!(r_zh.exclude_app, vec!["<已脱敏规则>"]);
        // Builtin rule app patterns remain untouched
        assert!(out_zh.rules.rules.iter().any(|r| r.builtin && !r.match_app.is_empty()));
    }
}
