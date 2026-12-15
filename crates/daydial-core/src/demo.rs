//! Deterministic SplitMix64 Universe-Showcase `--demo` dataset generator.
//!
//! Generates 140 days (20 weeks) of hyper-realistic software engineer / creator rhythm
//! anchored on `2026-12-01` (Tuesday) by default, never reading or writing `<data_dir>`.
//! Every Today metric, Deep Focus Block, Seismograph switch tick, 20-week Heatmap cell,
//! Chronotype curve, and 8-week trend flows through the real `RuleEngine` + `analytics` pipeline.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate};

use crate::analytics::{
    analyze_day, analyze_day_with_overrides, compute_range_summary, compute_rhythm_summary,
    deep_ratio_pct, effective_browser_domain, format_ymd, friendly_app_with_site,
    period_date_range, YmdBuf,
};
use crate::merger::local_day_start_unix;
use crate::model::{
    ActivitySegment, AfkState, AppBreakdown, AppConfig, AppPathDict, CapsuleStatus, Category,
    DailyCache, DailyCacheEntry, DashboardSnapshot, DayAnnotation, DaySummary, DeepFocusBlock,
    DomainSource, LanguageMode, LiveCapsuleState, LiveState, MatchRule, PeriodScope,
    PeriodSummary, ProjectBreakdown, ProjectDossier, ProjectDossierApp, ProjectDossierDay,
    ProjectDossierNote, ProjectMeta, RulesConfig, SearchHit, SegmentState, ThemeMode,
};
use crate::privacy::Redactor;
use crate::rules::{contains_ascii_ci_prelowered, default_rules_config, PathIndex, RuleEngine};
use crate::storage::prev_period_window;

pub const DEFAULT_DEMO_DATE: (i32, u32, u32) = (2026, 12, 1);

pub fn default_demo_date() -> NaiveDate {
    NaiveDate::from_ymd_opt(DEFAULT_DEMO_DATE.0, DEFAULT_DEMO_DATE.1, DEFAULT_DEMO_DATE.2)
        .expect("valid default demo date")
}

/// Zero-dependency deterministic SplitMix64 PRNG.
#[derive(Debug, Clone)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range_u32(&mut self, lo: u32, hi_inclusive: u32) -> u32 {
        if hi_inclusive <= lo {
            return lo;
        }
        let span = (hi_inclusive - lo) as u64 + 1;
        lo + (self.next_u64() % span) as u32
    }

    fn chance(&mut self, pct: u32) -> bool {
        (self.next_u64() % 100) < pct as u64
    }
}

/// Curated demo `RulesConfig` (built-in rulebook + realistic custom rules + 4 projects + aliases)
/// so View 3 (`项目与规则`) looks rich and authentic immediately in `--demo` mode.
pub fn build_demo_rules_config() -> RulesConfig {
    let mut cfg = default_rules_config();

    cfg.projects = vec![
        ProjectMeta {
            name: "daydial-rs".into(),
            category: Category::Engineering,
            category_id: Some("engineering".into()),
            sensitive: false,
            aliases: vec![
                "daydial-core".into(),
                "daydial-ui".into(),
                "daydial-collector".into(),
            ],
        },
        ProjectMeta {
            name: "Q4-架构设计".into(),
            category: Category::DesignWriting,
            category_id: Some("design_writing".into()),
            sensitive: true,
            aliases: vec!["q4-architecture-rfc".into(), "DayDial UI".into()],
        },
        ProjectMeta {
            name: "gauge".into(),
            category: Category::Engineering,
            category_id: Some("engineering".into()),
            sensitive: false,
            aliases: vec!["gauge-rs".into()],
        },
        ProjectMeta {
            name: "byteatlas".into(),
            category: Category::Engineering,
            category_id: Some("engineering".into()),
            sensitive: false,
            aliases: vec!["byte-atlas".into()],
        },
    ];

    cfg.project_aliases.insert(
        "daydial-rs".into(),
        vec![
            "daydial-core".into(),
            "daydial-ui".into(),
            "daydial-collector".into(),
        ],
    );
    cfg.project_aliases.insert(
        "Q4-架构设计".into(),
        vec!["q4-architecture-rfc".into(), "DayDial UI".into()],
    );
    cfg.project_aliases
        .insert("gauge".into(), vec!["gauge-rs".into()]);
    cfg.project_aliases
        .insert("byteatlas".into(), vec!["byte-atlas".into()]);

    cfg.rules.push(MatchRule {
        id: "user-demo-daydial-github".into(),
        priority: 1000,
        enabled: true,
        builtin: false,
        match_app: vec!["msedge.exe".into(), "chrome.exe".into()],
        match_domain: vec!["github.com".into()],
        match_title_contains: vec!["daydial-rs".into()],
        match_path: vec![],
        exclude_app: vec![],
        exclude_domain: vec![],
        exclude_title_contains: vec![],
        exclude_path: vec![],
        assign_category: Category::Engineering,
        category_id: Some("engineering".into()),
        assign_project: Some("daydial-rs".into()),
        mark_distraction: Some(false),
    });
    cfg.rules.push(MatchRule {
        id: "user-demo-bili-rustconf".into(),
        priority: 980,
        enabled: true,
        builtin: false,
        match_app: vec!["msedge.exe".into()],
        match_domain: vec!["bilibili.com".into()],
        match_title_contains: vec!["RustConf".into()],
        match_path: vec![],
        exclude_app: vec![],
        exclude_domain: vec![],
        exclude_title_contains: vec![],
        exclude_path: vec![],
        assign_category: Category::MediaMeeting,
        category_id: Some("media_meeting".into()),
        assign_project: Some("daydial-rs".into()),
        mark_distraction: Some(false),
    });
    cfg.rules.push(MatchRule {
        id: "user-demo-zhihu-distraction".into(),
        priority: 950,
        enabled: true,
        builtin: false,
        match_app: vec![],
        match_domain: vec!["zhihu.com".into()],
        match_title_contains: vec![],
        match_path: vec![],
        exclude_app: vec![],
        exclude_domain: vec![],
        exclude_title_contains: vec![],
        exclude_path: vec![],
        assign_category: Category::ResearchWeb,
        category_id: Some("research_web".into()),
        assign_project: None,
        mark_distraction: Some(true),
    });

    cfg
}

/// Build the compelling, believable Today (`anchor`) activity timeline:
/// - Morning 87m deep architecture sprint (`09:42–11:09`) on `daydial` (VS Code <-> Terminal <-> Docs)
/// - Midday code/docs flow on `gauge` & `byteatlas` (`11:22–12:12 · 50m`)
/// - Clean lunch lock-screen gap (`12:12–13:26`)
/// - Weekly sync meeting (`13:26–14:10 · 44m`, `Meeting` hatched block)
/// - Afternoon realistic WeChat/Feishu chat interrupt cluster (`14:10–14:48`)
/// - Afternoon 64m deep build block (`14:52–15:56`) on `Q4-架构设计` & `daydial`
/// - Passive tech talk (`16:08–16:28`, `PassiveMedia`)
/// - Ongoing active 47m sprint (`16:52–17:39`) matching live Focus Capsule + evening AFK gap
pub fn build_demo_today_segments(anchor: NaiveDate) -> Vec<ActivitySegment> {
    let d0 = local_day_start_unix(anchor);

    let at = |hh: i64, mm: i64| -> i64 { d0 + hh * 3600 + mm * 60 };
    let seg = |s: i64,
               e: i64,
               app: &str,
               name: &str,
               title: &str,
               proj: Option<&str>,
               dom: Option<&str>,
               state: SegmentState|
     -> ActivitySegment {
        ActivitySegment {
            v: 1,
            s,
            e,
            app: app.into(),
            name: name.into(),
            title: title.into(),
            proj: proj.map(Into::into),
            dom: dom.map(Into::into),
            src: dom.map(|_| DomainSource::Title),
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state,
            path_id: None,
        }
    };

    vec![
        // 08:42–09:16 (34m): Morning warmup & PR triage on daydial (Deep Focus Block #1)
        seg(
            at(8, 42),
            at(9, 0),
            "Code.exe",
            "VS Code",
            "lib.rs - daydial-rs - Visual Studio Code",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(9, 0),
            at(9, 10),
            "msedge.exe",
            "Edge",
            "Pull Request #42: Direct2D Software HwndRT - daydial-rs · GitHub",
            Some("daydial-rs"),
            Some("github.com"),
            SegmentState::Active,
        ),
        seg(
            at(9, 10),
            at(9, 16),
            "WindowsTerminal.exe",
            "Windows Terminal",
            "git status && cargo check — daydial-rs",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        // 09:16–09:24 (8m): Morning messages check
        seg(
            at(9, 16),
            at(9, 21),
            "WeChat.exe",
            "微信",
            "微信",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(9, 21),
            at(9, 24),
            "Feishu.exe",
            "飞书",
            "核心研发群 - 飞书",
            None,
            None,
            SegmentState::Active,
        ),
        // 09:24–09:38 (14m): Morning architecture notes
        seg(
            at(9, 24),
            at(9, 38),
            "Obsidian.exe",
            "Obsidian",
            "daydial-architecture.md - Q4-架构设计 - Obsidian",
            Some("Q4-架构设计"),
            None,
            SegmentState::Active,
        ),
        // 09:38–09:42 (4m): Quick coffee stretch
        seg(
            at(9, 38),
            at(9, 42),
            "__system__",
            "System",
            "",
            None,
            None,
            SegmentState::Idle,
        ),
        // === 09:42–11:09 (87m!): HERO MORNING DEEP ARCHITECTURE SPRINT on daydial ===
        // Intra-project tool hops (VS Code <-> Windows Terminal <-> Edge Learn/Docs.rs) stay ONE unbroken 87m block!
        seg(
            at(9, 42),
            at(10, 14),
            "Code.exe",
            "VS Code",
            "analytics.rs - daydial-rs - Visual Studio Code",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(10, 14),
            at(10, 25),
            "WindowsTerminal.exe",
            "Windows Terminal",
            "cargo test -p daydial-core — daydial-rs",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(10, 25),
            at(10, 36),
            "msedge.exe",
            "Edge",
            "ID2D1Factory::CreateWicBitmapRenderTarget - Microsoft Learn",
            Some("daydial-rs"),
            Some("learn.microsoft.com"),
            SegmentState::Active,
        ),
        seg(
            at(10, 36),
            at(10, 59),
            "Code.exe",
            "VS Code",
            "d2d.rs - daydial-rs - Visual Studio Code",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(10, 59),
            at(11, 9),
            "WindowsTerminal.exe",
            "Windows Terminal",
            "cargo build --release — daydial-rs",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        // 11:09–11:16 (7m): Post-sprint chat check + 6m coffee gap
        seg(
            at(11, 9),
            at(11, 13),
            "WeChat.exe",
            "微信",
            "微信",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(11, 13),
            at(11, 16),
            "Feishu.exe",
            "飞书",
            "设计评审讨论 - 飞书",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(11, 16),
            at(11, 22),
            "__system__",
            "System",
            "",
            None,
            None,
            SegmentState::Idle,
        ),
        // 11:22–12:12 (50m): Midday code & docs flow on gauge & byteatlas (Deep Focus Block #3)
        seg(
            at(11, 22),
            at(11, 44),
            "Code.exe",
            "VS Code",
            "pill.rs - gauge - Visual Studio Code",
            Some("gauge"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(11, 44),
            at(11, 52),
            "WindowsTerminal.exe",
            "Windows Terminal",
            "cargo test --release — gauge",
            Some("gauge"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(11, 52),
            at(12, 2),
            "msedge.exe",
            "Edge",
            "memchr::memchr_iter - Docs.rs",
            Some("byteatlas"),
            Some("docs.rs"),
            SegmentState::Active,
        ),
        seg(
            at(12, 2),
            at(12, 12),
            "Code.exe",
            "VS Code",
            "index_scan.rs - byteatlas - Visual Studio Code",
            Some("byteatlas"),
            None,
            SegmentState::Active,
        ),
        // 12:12–13:26 (74m): Clean Lunch Lock-Screen Gap
        seg(
            at(12, 12),
            at(13, 26),
            "__system__",
            "System",
            "",
            None,
            None,
            SegmentState::Locked,
        ),
        // 13:26–14:10 (44m): Weekly Architecture Sync Meeting (Audio/Meeting Guard)
        seg(
            at(13, 26),
            at(14, 10),
            "wemeetapp.exe",
            "腾讯会议",
            "周会同步 · Q4 桌面端性能里程碑",
            None,
            None,
            SegmentState::Meeting,
        ),
        // 14:10–14:48 (38m): Realistic Afternoon Chat & Context-Switch Cluster (Seismograph ticks!)
        seg(
            at(14, 10),
            at(14, 15),
            "WeChat.exe",
            "微信",
            "微信",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(14, 15),
            at(14, 19),
            "Figma.exe",
            "Figma",
            "DayDial Chronometer UI v2 — Q4-架构设计",
            Some("Q4-架构设计"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(14, 19),
            at(14, 23),
            "Feishu.exe",
            "飞书",
            "产品群 - 飞书",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(14, 23),
            at(14, 27),
            "msedge.exe",
            "Edge",
            "daydial-rs/issues · GitHub",
            Some("daydial-rs"),
            Some("github.com"),
            SegmentState::Active,
        ),
        seg(
            at(14, 27),
            at(14, 30),
            "WeChat.exe",
            "微信",
            "微信",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(14, 30),
            at(14, 34),
            "Obsidian.exe",
            "Obsidian",
            "meeting-notes.md - Q4-架构设计 - Obsidian",
            Some("Q4-架构设计"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(14, 34),
            at(14, 38),
            "Slack.exe",
            "Slack",
            "#desktop-perf - Slack",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(14, 38),
            at(14, 42),
            "msedge.exe",
            "Edge",
            "Rust Direct2D 字体抗锯齿实战 - 知乎",
            None,
            Some("zhihu.com"),
            SegmentState::Active,
        ),
        seg(
            at(14, 42),
            at(14, 45),
            "WeChat.exe",
            "微信",
            "微信",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(14, 45),
            at(14, 48),
            "Feishu.exe",
            "飞书",
            "发布清单确认 - 飞书",
            None,
            None,
            SegmentState::Active,
        ),
        // 14:48–14:52 (4m): Quick reset before afternoon sprint
        seg(
            at(14, 48),
            at(14, 52),
            "__system__",
            "System",
            "",
            None,
            None,
            SegmentState::Idle,
        ),
        // === 14:52–15:56 (64m!): AFTERNOON DEEP BUILD BLOCK ===
        seg(
            at(14, 52),
            at(15, 24),
            "Figma.exe",
            "Figma",
            "Shareable Focus Card 3:2 Layout — Q4-架构设计",
            Some("Q4-架构设计"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(15, 24),
            at(15, 38),
            "Obsidian.exe",
            "Obsidian",
            "design-tokens.md - Q4-架构设计 - Obsidian",
            Some("Q4-架构设计"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(15, 38),
            at(15, 56),
            "Code.exe",
            "VS Code",
            "card_svg.rs - daydial-rs - Visual Studio Code",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        // 15:56–16:08 (12m): Afternoon break
        seg(
            at(15, 56),
            at(16, 8),
            "__system__",
            "System",
            "",
            None,
            None,
            SegmentState::Idle,
        ),
        // 16:08–16:26 (18m): Passive Tech Talk (WASAPI Media Guard)
        seg(
            at(16, 8),
            at(16, 26),
            "msedge.exe",
            "Edge",
            "RustConf: Zero-Allocation Native Windows UI - 哔哩哔哩",
            Some("daydial-rs"),
            Some("bilibili.com"),
            SegmentState::PassiveMedia,
        ),
        // 16:26–16:46 (20m): byteatlas storage query benchmark
        seg(
            at(16, 26),
            at(16, 39),
            "Code.exe",
            "VS Code",
            "compact_store.rs - byteatlas - Visual Studio Code",
            Some("byteatlas"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(16, 39),
            at(16, 46),
            "WindowsTerminal.exe",
            "Windows Terminal",
            "cargo bench — byteatlas",
            Some("byteatlas"),
            None,
            SegmentState::Active,
        ),
        // 16:46–16:52 (6m): Brief chat wrap-up
        seg(
            at(16, 46),
            at(16, 49),
            "WeChat.exe",
            "微信",
            "微信",
            None,
            None,
            SegmentState::Active,
        ),
        seg(
            at(16, 49),
            at(16, 52),
            "Feishu.exe",
            "飞书",
            "研发群 - 飞书",
            None,
            None,
            SegmentState::Active,
        ),
        // === 16:52–17:39 (47m): ONGOING DEEP FOCUS SPRINT (matches Live Focus Capsule 47m!) ===
        seg(
            at(16, 52),
            at(17, 23),
            "Code.exe",
            "VS Code",
            "panel.rs - daydial-rs - Visual Studio Code",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        seg(
            at(17, 23),
            at(17, 39),
            "WindowsTerminal.exe",
            "Windows Terminal",
            "cargo test --workspace — daydial-rs",
            Some("daydial-rs"),
            None,
            SegmentState::Active,
        ),
        // 17:39–18:15 (36m): Clean evening AFK gap
        seg(
            at(17, 39),
            at(18, 15),
            "__system__",
            "System",
            "",
            None,
            None,
            SegmentState::Idle,
        ),
    ]
}

/// Build 139 deterministic historical `DailyCacheEntry` days (20 weeks ending at `anchor - 1`)
/// using fixed-seed SplitMix64 so the 20-week Heatmap, 24h Chronotype peak curve,
/// 12-day current streak, 19-day longest streak, and `anchor - 13` Personal Best day
/// (`2026-11-18 · 6h 15m · score 92 · 112m`) look extraordinary!
fn build_demo_historical_cache(anchor: NaiveDate, rules_hash: &str) -> DailyCache {
    let mut rng = SplitMix64::new(0x5452_4143_455F_4445);
    let mut days = BTreeMap::new();

    let project_pool = ["daydial-rs", "Q4-架构设计", "gauge", "byteatlas"];

    // Generate offsets 139 down to 1 (chronological order for deterministic RNG sequence)
    for offset in (1..=139i64).rev() {
        let d = anchor - Duration::days(offset);
        let ds = format_ymd(d);
        let wk = d.weekday().num_days_from_monday(); // 0=Mon..6=Sun
        let is_weekend = wk >= 5;

        // Special curated milestones aligned with docs/DESIGN.md:
        // - offset == 13 (2026-11-18 Wed when anchor=2026-12-01): Personal Best day!
        if offset == 13 {
            days.insert(ds, build_personal_best_entry());
            continue;
        }
        // - offset == 12: Rest day so current streak is cleanly 12 days (offset 11..=0)!
        if offset == 12 {
            days.insert(ds, DailyCacheEntry::default());
            continue;
        }

        // Guarantee an iconic 19-day longest streak in offsets 42..=60,
        // and the active 12-day streak in offsets 1..=11 (plus anchor = 12).
        let in_current_streak = offset <= 11;
        let in_best_streak = (42..=60).contains(&offset);
        let force_rest = offset == 41 || offset == 61;

        if force_rest {
            days.insert(ds, DailyCacheEntry::default());
            continue;
        }

        // Organic weekend rest (~45% quiet weekends when not inside a streak)
        if is_weekend && !in_current_streak && !in_best_streak && rng.chance(48) {
            // Either totally quiet L0 or light 30-70m reading/tinkering
            if rng.chance(60) {
                days.insert(ds, DailyCacheEntry::default());
                continue;
            }
        }

        // Slight upward focus progression over the 20 weeks (earlier weeks more fragmented)
        let week_progress = (140 - offset) as f64 / 140.0; // 0.0 -> 1.0

        let (active_mins, deep_ratio_pct, switches) = if in_current_streak {
            let act = if is_weekend {
                rng.range_u32(195, 290)
            } else {
                rng.range_u32(340, 465)
            };
            let deep_pct = rng.range_u32(58, 74);
            let sw = rng.range_u32(18, 36);
            (act, deep_pct, sw)
        } else if in_best_streak {
            let act = if is_weekend {
                rng.range_u32(190, 280)
            } else {
                rng.range_u32(350, 455)
            };
            let deep_pct = rng.range_u32(56, 72);
            let sw = rng.range_u32(20, 38);
            (act, deep_pct, sw)
        } else if is_weekend {
            let act = rng.range_u32(70, 210);
            let deep_pct = rng.range_u32(30, 58);
            let sw = rng.range_u32(8, 22);
            (act, deep_pct, sw)
        } else {
            // Regular weekday: Tue-Thu strongest, Mon/Fri slightly lighter
            let base_lo = if (1..=3).contains(&wk) { 310 } else { 260 };
            let base_hi = if (1..=3).contains(&wk) { 455 } else { 410 };
            let act = rng.range_u32(base_lo, base_hi);
            let deep_lo = (42.0 + week_progress * 14.0) as u32;
            let deep_hi = (66.0 + week_progress * 10.0) as u32;
            let deep_pct = rng.range_u32(deep_lo, deep_hi);
            let sw_hi = (56.0 - week_progress * 16.0) as u32;
            let sw = rng.range_u32(22, sw_hi.max(26));
            (act, deep_pct, sw)
        };

        let active_secs = active_mins * 60;
        let mut deep_focus_secs = ((active_secs as u64 * deep_ratio_pct as u64) / 100) as u32;
        if in_current_streak || in_best_streak {
            // Ensure >= 2h15m so streaks strictly satisfy >= 2h threshold
            deep_focus_secs = deep_focus_secs.max(8_100).min(active_secs.saturating_sub(1800));
        }
        // Keep Personal Best (22_500s) uniquely unbeaten!
        deep_focus_secs = deep_focus_secs.min(20_400);

        let distraction_secs = ((active_secs as u64 * rng.range_u32(6, 15) as u64) / 100) as u32;
        let meeting_secs = if is_weekend {
            0
        } else if rng.chance(65) {
            rng.range_u32(25, 65) * 60
        } else {
            0
        };
        let passive_media_secs = if rng.chance(45) {
            rng.range_u32(15, 35) * 60
        } else {
            0
        };
        let focus_work_secs = active_secs
            .saturating_sub(distraction_secs)
            .saturating_sub(meeting_secs)
            .max(deep_focus_secs);

        let longest_deep_mins = if deep_focus_secs >= 1500 {
            rng.range_u32(42, 96)
                .min((deep_focus_secs / 60).saturating_sub(5).max(25))
        } else {
            0
        };
        let longest_deep_secs = longest_deep_mins * 60;
        let start_min = rng.range_u32(9 * 60 + 5, 10 * 60 + 25);
        let longest_deep_start_sod = start_min * 60;
        let longest_deep_end_sod = (longest_deep_start_sod + longest_deep_secs).min(86_340);

        let avg_focus_span_secs = if deep_focus_secs >= 1500 {
            rng.range_u32(16, 36) * 60
        } else {
            rng.range_u32(8, 16) * 60
        };

        let (focus_score, _, _, _) = crate::analytics::compute_focus_score(
            active_secs,
            deep_focus_secs,
            avg_focus_span_secs,
            switches,
        );

        // Realistic 24h Chronotype distribution peaking 09:00–12:00 & 15:00–17:30
        let (hourly_active_secs, hourly_deep_secs) =
            synthesize_hourly_profile(active_secs, deep_focus_secs, is_weekend, &mut rng);

        // Category breakdown
        let mut category_secs = BTreeMap::new();
        let eng = (focus_work_secs as u64 * 58 / 100) as u32;
        let des = (focus_work_secs as u64 * 24 / 100) as u32;
        let res = focus_work_secs.saturating_sub(eng).saturating_sub(des);
        category_secs.insert(Category::Engineering, eng);
        category_secs.insert(Category::DesignWriting, des);
        category_secs.insert(Category::ResearchWeb, res);
        category_secs.insert(Category::CommsChat, distraction_secs);
        if meeting_secs + passive_media_secs > 0 {
            category_secs.insert(Category::MediaMeeting, meeting_secs + passive_media_secs);
        }

        // Top 3 projects rotated cleanly
        let p0 = project_pool[(offset as usize) % 2]; // alternate primary between daydial & Q4-架构设计
        let p1 = project_pool[1 - ((offset as usize) % 2)];
        let p2 = project_pool[2 + ((offset as usize) % 2)];
        let s0 = (active_secs as u64 * rng.range_u32(42, 56) as u64 / 100) as u32;
        let s1 = (active_secs as u64 * rng.range_u32(20, 30) as u64 / 100) as u32;
        let s2 = active_secs.saturating_sub(s0).saturating_sub(s1).min(s1);
        let top_projects = vec![(p0.into(), s0), (p1.into(), s1), (p2.into(), s2)];

        // Crisp mini ribbon silhouette for View 2 Day Spotlight
        let mini_ribbon = vec![
            (9 * 3600, 9 * 3600 + 25 * 60, Category::Engineering),
            (
                longest_deep_start_sod,
                longest_deep_end_sod,
                Category::Engineering,
            ),
            (11 * 3600 + 20 * 60, 12 * 3600 + 5 * 60, Category::ResearchWeb),
            (13 * 3600 + 30 * 60, 14 * 3600 + 15 * 60, Category::MediaMeeting),
            (14 * 3600 + 20 * 60, 14 * 3600 + 45 * 60, Category::CommsChat),
            (15 * 3600, 16 * 3600 + 15 * 60, Category::DesignWriting),
            (16 * 3600 + 30 * 60, 17 * 3600 + 35 * 60, Category::Engineering),
        ];

        days.insert(
            ds,
            DailyCacheEntry {
                file_len: 48_000,
                mtime_secs: 0,
                active_secs,
                focus_work_secs,
                deep_focus_secs,
                passive_media_secs,
                meeting_secs,
                distraction_secs,
                longest_deep_secs,
                longest_deep_start_sod,
                longest_deep_end_sod,
                context_switches: switches,
                avg_focus_span_secs,
                focus_score: focus_score.min(89), // keep PB 92 uniquely highest
                hourly_active_secs,
                hourly_deep_secs,
                category_secs,
                top_projects,
                mini_ribbon,
                period_detail: None,
            },
        );
    }

    DailyCache {
        v: 1,
        rules_hash: rules_hash.to_string(),
        days,
    }
}

/// Iconic Personal Best day (`2026-11-18` Wednesday in default demo):
/// `6h 15m` deep focus, score `92`, longest uninterrupted block `112m (09:20–11:12)`.
fn build_personal_best_entry() -> DailyCacheEntry {
    let mut ha = [0u32; 24];
    let mut hd = [0u32; 24];
    ha[8] = 1800;
    hd[8] = 1200;
    ha[9] = 3540;
    hd[9] = 3420;
    ha[10] = 3600;
    hd[10] = 3600;
    ha[11] = 3300;
    hd[11] = 3000;
    ha[12] = 600;
    hd[12] = 0;
    ha[13] = 1800;
    hd[13] = 1200;
    ha[14] = 3120;
    hd[14] = 2400;
    ha[15] = 3540;
    hd[15] = 3480;
    ha[16] = 3480;
    hd[16] = 3000;
    ha[17] = 2520;
    hd[17] = 1200;

    let mut category_secs = BTreeMap::new();
    category_secs.insert(Category::Engineering, 16_800);
    category_secs.insert(Category::DesignWriting, 5_700);
    category_secs.insert(Category::ResearchWeb, 2_400);
    category_secs.insert(Category::CommsChat, 1_200);
    category_secs.insert(Category::MediaMeeting, 1_200);

    DailyCacheEntry {
        file_len: 74_200,
        mtime_secs: 0,
        active_secs: 27_300,      // 7h 35m
        focus_work_secs: 24_900,
        deep_focus_secs: 22_500,  // 6h 15m!
        passive_media_secs: 600,
        meeting_secs: 1_200,
        distraction_secs: 1_200,
        longest_deep_secs: 6_720, // 112m!
        longest_deep_start_sod: 9 * 3600 + 20 * 60,
        longest_deep_end_sod: 11 * 3600 + 12 * 60,
        context_switches: 21,
        avg_focus_span_secs: 2_340,
        focus_score: 92,
        hourly_active_secs: ha,
        hourly_deep_secs: hd,
        category_secs,
        top_projects: vec![
            ("daydial-rs".into(), 14_400),
            ("gauge".into(), 7_500),
            ("Q4-架构设计".into(), 4_200),
        ],
        mini_ribbon: vec![
            (8 * 3600 + 30 * 60, 9 * 3600 + 10 * 60, Category::Engineering),
            (9 * 3600 + 20 * 60, 11 * 3600 + 12 * 60, Category::Engineering),
            (11 * 3600 + 20 * 60, 12 * 3600 + 10 * 60, Category::ResearchWeb),
            (13 * 3600 + 30 * 60, 14 * 3600 + 40 * 60, Category::DesignWriting),
            (15 * 3600, 16 * 3600 + 48 * 60, Category::Engineering),
            (17 * 3600, 17 * 3600 + 42 * 60, Category::DesignWriting),
        ],
        period_detail: None,
    }
}

fn synthesize_hourly_profile(
    active_secs: u32,
    deep_secs: u32,
    is_weekend: bool,
    rng: &mut SplitMix64,
) -> ([u32; 24], [u32; 24]) {
    // Chronotype weight template: golden morning peak (09–12), lunch dip (12–13),
    // afternoon flow peak (15–17), calm evenings, silent nights.
    const ACTIVE_WEIGHTS: [u32; 24] = [
        0, 0, 0, 0, 0, 0, 0, 0, 45, 92, 100, 88, 22, 58, 76, 94, 86, 62, 24, 10, 14, 8, 0, 0,
    ];
    const DEEP_WEIGHTS: [u32; 24] = [
        0, 0, 0, 0, 0, 0, 0, 0, 28, 95, 100, 90, 5, 20, 42, 84, 78, 45, 10, 0, 8, 0, 0, 0,
    ];

    let mut ha = [0u32; 24];
    let mut hd = [0u32; 24];

    let mut w_act = [0u32; 24];
    let mut w_deep = [0u32; 24];
    let mut sum_a = 0u64;
    let mut sum_d = 0u64;

    for h in 0..24 {
        if ACTIVE_WEIGHTS[h] == 0 {
            continue;
        }
        if is_weekend && (h < 10 || h > 17) {
            continue;
        }
        let jitter_a = rng.range_u32(82, 118);
        let jitter_d = rng.range_u32(80, 120);
        w_act[h] = ACTIVE_WEIGHTS[h] * jitter_a / 100;
        w_deep[h] = DEEP_WEIGHTS[h] * jitter_d / 100;
        sum_a += w_act[h] as u64;
        sum_d += w_deep[h] as u64;
    }

    if sum_a == 0 {
        return (ha, hd);
    }

    for h in 0..24 {
        let a = ((active_secs as u64 * w_act[h] as u64) / sum_a).min(3600) as u32;
        let d = if sum_d > 0 {
            ((deep_secs as u64 * w_deep[h] as u64) / sum_d).min(a as u64) as u32
        } else {
            0
        };
        ha[h] = a;
        hd[h] = d;
    }

    (ha, hd)
}

/// Synthesize a realistic `PeriodSummary` (`Week` or `Month`) for `--demo` mode
/// from `today` + `cache`, capped at `anchor`.
pub fn build_demo_period_summary(
    scope: PeriodScope,
    anchor: NaiveDate,
    today: &DaySummary,
    cache: &DailyCache,
    rules: &RuleEngine,
) -> PeriodSummary {
    build_demo_period_summary_capped(scope, anchor, anchor, today, cache, rules)
}

fn demo_prev_period_deep_secs(
    scope: PeriodScope,
    start_date: NaiveDate,
    end_date: NaiveDate,
    cache: &DailyCache,
) -> Option<u32> {
    let (ps, pe) = prev_period_window(scope, start_date, end_date)?;
    let mut deep_sum = 0u32;
    let mut active_days = 0u32;
    let mut cur = ps;
    while cur <= pe {
        if let Some(entry) = YmdBuf::from_date(cur)
            .and_then(|b| cache.days.get(b.as_str()))
            .or_else(|| cache.days.get(&format_ymd(cur)))
        {
            if entry.active_secs > 0 {
                active_days += 1;
                deep_sum = deep_sum.saturating_add(entry.deep_focus_secs);
            }
        }
        cur += Duration::days(1);
    }
    (active_days > 0).then_some(deep_sum)
}

/// Synthesize a realistic `PeriodSummary` (`Week` or `Month`) for `--demo` mode
/// capped at `cap_today` (supports navigating to earlier demo weeks/months).
pub fn build_demo_period_summary_capped(
    scope: PeriodScope,
    anchor: NaiveDate,
    cap_today: NaiveDate,
    today: &DaySummary,
    cache: &DailyCache,
    rules: &RuleEngine,
) -> PeriodSummary {
    let (start_date, end_date) = period_date_range(scope, anchor, cap_today);
    let mut day_summaries: BTreeMap<NaiveDate, DaySummary> = BTreeMap::new();

    let mut cur = start_date;
    while cur <= end_date {
        let ymd = YmdBuf::from_date(cur);
        let ds_fallback;
        let ds_ref: &str = match &ymd {
            Some(b) => b.as_str(),
            None => {
                ds_fallback = cur.format("%Y-%m-%d").to_string();
                &ds_fallback
            }
        };
        if ds_ref != today.date {
            if let Some(entry) = cache.days.get(ds_ref) {
                if entry.active_secs > 0 {
                    day_summaries.insert(cur, synthesize_day_summary_from_cache(cur, entry, rules));
                }
            }
        }
        cur += Duration::days(1);
    }

    let mut summary =
        crate::analytics::compute_period_summary_from_lookup(scope, anchor, cap_today, rules, |d| {
            if YmdBuf::from_date(d).is_some_and(|b| b.as_str() == today.date) {
                Some(crate::analytics::DayPeriodView::from_day(today))
            } else {
                day_summaries
                    .get(&d)
                    .map(crate::analytics::DayPeriodView::from_day)
            }
        });
    summary.prev_period_deep_secs = demo_prev_period_deep_secs(scope, start_date, end_date, cache);
    summary
}

fn build_demo_week_and_month_summaries(
    anchor: NaiveDate,
    today: &DaySummary,
    cache: &DailyCache,
    rules: &RuleEngine,
) -> (PeriodSummary, PeriodSummary) {
    let (ws, we) = period_date_range(PeriodScope::Week, anchor, anchor);
    let (ms, me) = period_date_range(PeriodScope::Month, anchor, anchor);
    let union_start = ws.min(ms);
    let union_end = we.max(me);

    let mut day_summaries: BTreeMap<NaiveDate, DaySummary> = BTreeMap::new();
    let mut cur = union_start;
    while cur <= union_end {
        let ymd = YmdBuf::from_date(cur);
        let ds_fallback;
        let ds_ref: &str = match &ymd {
            Some(b) => b.as_str(),
            None => {
                ds_fallback = cur.format("%Y-%m-%d").to_string();
                &ds_fallback
            }
        };
        if ds_ref != today.date {
            if let Some(entry) = cache.days.get(ds_ref) {
                if entry.active_secs > 0 {
                    day_summaries.insert(cur, synthesize_day_summary_from_cache(cur, entry, rules));
                }
            }
        }
        cur += Duration::days(1);
    }

    let lookup = |d: NaiveDate| {
        if YmdBuf::from_date(d).is_some_and(|b| b.as_str() == today.date) {
            Some(crate::analytics::DayPeriodView::from_day(today))
        } else {
            day_summaries
                .get(&d)
                .map(crate::analytics::DayPeriodView::from_day)
        }
    };
    let mut week = crate::analytics::compute_period_summary_from_lookup(
        PeriodScope::Week,
        anchor,
        anchor,
        rules,
        lookup,
    );
    let mut month = crate::analytics::compute_period_summary_from_lookup(
        PeriodScope::Month,
        anchor,
        anchor,
        rules,
        lookup,
    );
    week.prev_period_deep_secs = demo_prev_period_deep_secs(PeriodScope::Week, ws, we, cache);
    month.prev_period_deep_secs = demo_prev_period_deep_secs(PeriodScope::Month, ms, me, cache);
    (week, month)
}

fn synthesize_day_summary_from_cache(
    date: NaiveDate,
    entry: &DailyCacheEntry,
    rules: &RuleEngine,
) -> DaySummary {
    let ds = format_ymd(date);
    let d0 = local_day_start_unix(date);

    let longest_deep = if entry.longest_deep_secs > 0 {
        let primary_project = entry.top_projects.first().map(|(n, _)| n.clone());
        let primary_category = primary_project
            .as_deref()
            .and_then(|p| rules.project_meta(p))
            .map_or(Category::Engineering, |m| m.category);
        Some(DeepFocusBlock {
            start_ts: d0 + entry.longest_deep_start_sod as i64,
            end_ts: d0 + entry.longest_deep_end_sod as i64,
            start_sod: entry.longest_deep_start_sod,
            end_sod: entry.longest_deep_end_sod,
            focus_secs: entry.longest_deep_secs,
            total_span_secs: entry.longest_deep_secs,
            primary_project,
            primary_category,
            interruption_count: 0,
        })
    } else {
        None
    };

    let deep_ratio = if entry.active_secs > 0 {
        entry.deep_focus_secs as f64 / entry.active_secs as f64
    } else {
        0.0
    };

    let projects: Vec<ProjectBreakdown> = entry
        .top_projects
        .iter()
        .filter(|(_, s)| *s > 0)
        .map(|(name, secs)| {
            let secs = *secs;
            let meta = rules.project_meta(name);
            let category = meta.map_or(Category::Engineering, |m| m.category);
            let category_id = meta
                .and_then(|m| m.category_id.clone())
                .or_else(|| Some(category.builtin_id().to_string()));
            let sources = if category == Category::DesignWriting {
                vec!["Figma".into(), "Obsidian".into()]
            } else {
                vec!["VS Code".into(), "终端".into(), "GitHub".into()]
            };
            ProjectBreakdown {
                name: name.clone(),
                category,
                category_id,
                total_secs: secs,
                deep_secs: ((secs as f64 * deep_ratio).round() as u32).min(secs),
                share_pct: deep_ratio_pct(secs, entry.active_secs),
                switches: (entry.context_switches / 5).max(1),
                sources,
                sensitive: rules.is_project_sensitive(name),
            }
        })
        .collect();

    // App rows are derived from the same per-project durations as `projects`, so every
    // project's `project_usage` across apps sums exactly to its `total_secs` (dossier app
    // shares add up to 100%) and all app totals add up to at most `entry.active_secs`.
    // Engineering projects split VS Code 68% / Terminal 32%; design projects split
    // Obsidian 55% / Figma 45%; the unattributed remainder goes to Docs / chat / meetings
    // in proportion to their cached category seconds.
    const APP_CODE: usize = 0;
    const APP_TERM: usize = 1;
    const APP_OBSIDIAN: usize = 2;
    const APP_FIGMA: usize = 3;
    const APP_DOCS: usize = 4;
    const APP_CHAT: usize = 5;
    const APP_MEET: usize = 6;
    let app_specs: [(&str, &str, Option<&str>, bool); 7] = [
        ("Code.exe", "VS Code", None, false),
        ("WindowsTerminal.exe", "Windows Terminal", None, false),
        ("Obsidian.exe", "Obsidian", None, false),
        ("Figma.exe", "Figma", None, false),
        ("msedge.exe", "Edge · Docs.rs", Some("docs.rs"), false),
        ("WeChat.exe", "微信", None, false),
        ("wemeetapp.exe", "腾讯会议", None, true),
    ];
    let mut app_totals = [0u32; 7];
    let mut app_usage: [BTreeMap<String, u32>; 7] = Default::default();

    let mut attributed = 0u32;
    for p in &projects {
        let secs = p.total_secs.min(entry.active_secs.saturating_sub(attributed));
        if secs == 0 {
            continue;
        }
        attributed = attributed.saturating_add(secs);
        let (first, second, first_pct) = if p.category == Category::DesignWriting {
            (APP_OBSIDIAN, APP_FIGMA, 55u64)
        } else {
            (APP_CODE, APP_TERM, 68u64)
        };
        let first_secs = ((secs as u64 * first_pct) / 100) as u32;
        let second_secs = secs - first_secs;
        for (idx, part) in [(first, first_secs), (second, second_secs)] {
            if part == 0 {
                continue;
            }
            app_totals[idx] = app_totals[idx].saturating_add(part);
            *app_usage[idx].entry(p.name.clone()).or_insert(0) += part;
        }
    }

    let leftover = entry.active_secs.saturating_sub(attributed);
    let res_secs = entry.category_secs.get(&Category::ResearchWeb).copied().unwrap_or(0);
    let chat_secs = entry.category_secs.get(&Category::CommsChat).copied().unwrap_or(0);
    let media_secs = entry.category_secs.get(&Category::MediaMeeting).copied().unwrap_or(0);
    let weights = [(APP_DOCS, res_secs), (APP_CHAT, chat_secs), (APP_MEET, media_secs)];
    let weight_sum: u64 = weights.iter().map(|&(_, w)| w as u64).sum();
    if leftover > 0 && weight_sum > 0 {
        let mut remaining = leftover;
        let last_weighted = weights.iter().rposition(|&(_, w)| w > 0).unwrap_or(0);
        for (pos, &(idx, w)) in weights.iter().enumerate() {
            if w == 0 {
                continue;
            }
            let part = if pos == last_weighted {
                remaining
            } else {
                ((leftover as u64 * w as u64) / weight_sum) as u32
            };
            let part = part.min(remaining);
            app_totals[idx] = app_totals[idx].saturating_add(part);
            remaining -= part;
        }
    }

    let mut apps = Vec::new();
    for (idx, &(exe, display, dom, is_passive)) in app_specs.iter().enumerate() {
        let secs = app_totals[idx];
        if secs == 0 || rules.is_ignored_app(exe) {
            continue;
        }
        let dominant = app_usage[idx]
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(name, _)| name.clone());
        let probe = ActivitySegment {
            v: 1,
            s: d0,
            e: d0 + secs as i64,
            app: exe.into(),
            name: display.into(),
            title: display.into(),
            proj: dominant.clone(),
            dom: dom.map(Into::into),
            src: dom.map(|_| DomainSource::Title),
            cat: None,
            cat_id: None,
            note: None,
            manual: false,
            state: if is_passive {
                SegmentState::Meeting
            } else {
                SegmentState::Active
            },
            path_id: None,
        };
        let cls = rules.classify_borrowed(&probe);
        let switches = if cls.is_distraction { 4 } else { 2 };
        let project_usage: BTreeMap<String, (u32, u32)> = app_usage[idx]
            .iter()
            .map(|(name, &s)| (name.clone(), (s, switches)))
            .collect();
        apps.push(AppBreakdown {
            project_usage,
            app_exe: exe.into(),
            display_name: display.into(),
            domain: dom.map(Into::into),
            category: cls.category,
            category_id: Some(cls.category_id.to_string()),
            total_secs: secs,
            avg_span_secs: (secs / 3).max(120),
            switches,
            is_distraction: cls.is_distraction,
            is_passive_media: is_passive,
            top_hint: String::new(),
            project: dominant,
        });
    }
    apps.sort_unstable_by(|a, b| b.total_secs.cmp(&a.total_secs));

    DaySummary {
        date: ds,
        active_secs: entry.active_secs,
        focus_work_secs: entry.focus_work_secs,
        deep_focus_secs: entry.deep_focus_secs,
        away_secs: 4_500,
        passive_media_secs: entry.passive_media_secs,
        meeting_secs: entry.meeting_secs,
        distraction_secs: entry.distraction_secs,
        longest_deep: longest_deep.clone(),
        deep_blocks: longest_deep.into_iter().collect(),
        context_switches: entry.context_switches,
        focus_interruptions: if entry.distraction_secs > 0 {
            (entry.context_switches / 4).max(2)
        } else {
            0
        },
        avg_focus_span_secs: entry.avg_focus_span_secs,
        focus_score: entry.focus_score,
        category_secs: entry.category_secs.clone(),
        projects,
        apps,
        hourly_active_secs: entry.hourly_active_secs,
        hourly_deep_secs: entry.hourly_deep_secs,
        ..DaySummary::default()
    }
}

/// Build the complete deterministic `--demo` `DashboardSnapshot` anchored at `anchor`
/// (typically `default_demo_date()` = `2026-12-01`).
pub fn build_demo_snapshot(
    anchor: NaiveDate,
    theme: ThemeMode,
    privacy_mode: bool,
) -> DashboardSnapshot {
    build_demo_snapshot_with_rules(anchor, theme, privacy_mode, build_demo_rules_config())
}

/// Deterministic demo `AppPathDict` showcasing Steam (`steamapps\common`), Scoop (`scoop\apps`),
/// Squirrel (`app-124.5.0`), and a multi-app shared parent (`D:\Tools`) without touching disk.
pub fn build_demo_app_path_dict() -> AppPathDict {
    let mut dict = AppPathDict {
        v: 1,
        epoch: 1,
        salt: [0x4441_5944_4941_4c31, 0x4445_4d4f_5041_5448],
        entries: BTreeMap::new(),
    };
    for (exe, path) in [
        ("Code.exe", "D:\\Tools\\Microsoft VS Code\\Code.exe"),
        (
            "WindowsTerminal.exe",
            "D:\\Tools\\WindowsTerminal\\WindowsTerminal.exe",
        ),
        (
            "Obsidian.exe",
            "C:\\Users\\demo\\scoop\\apps\\obsidian\\current\\Obsidian.exe",
        ),
        (
            "Figma.exe",
            "C:\\Users\\demo\\AppData\\Local\\Figma\\app-124.5.0\\Figma.exe",
        ),
        (
            "Blender.exe",
            "D:\\SteamLibrary\\steamapps\\common\\Blender\\blender.exe",
        ),
        (
            "BlackMythWukong.exe",
            "D:\\SteamLibrary\\steamapps\\common\\BlackMythWukong\\b1\\Binaries\\Win64\\BlackMythWukong.exe",
        ),
    ] {
        let _ = dict.upsert_entry(exe, path, None);
    }
    dict
}

/// Deterministic demo detected local library directories for `--demo` (empty in `privacy_mode`).
pub fn build_demo_detected_library_dirs() -> Vec<String> {
    vec![
        "D:\\SteamLibrary\\steamapps\\common".into(),
        "D:\\Games".into(),
        "D:\\Tools".into(),
    ]
}

/// Build a `--demo` `DashboardSnapshot` evaluated against caller-supplied `RulesConfig`
/// so live rule/category edits in View 3 immediately reclassify demo segments without resetting.
pub fn build_demo_snapshot_with_rules(
    anchor: NaiveDate,
    theme: ThemeMode,
    privacy_mode: bool,
    rules: RulesConfig,
) -> DashboardSnapshot {
    let mut config = AppConfig::default();
    config.theme = theme;
    config.privacy_mode = privacy_mode;

    let demo_dict = build_demo_app_path_dict();
    let engine = RuleEngine::from_config_with_paths(
        rules.clone(),
        PathIndex::from_dict(&demo_dict),
        BTreeMap::new(),
    );

    let today_segments = build_demo_today_segments(anchor);
    let d0 = local_day_start_unix(anchor);
    let demo_annotations = vec![
        DayAnnotation::FocusSession {
            v: 1,
            id: "demo-fs-1".into(),
            s: d0 + 9 * 3600 + 42 * 60,
            e: d0 + 10 * 3600 + 27 * 60,
            planned_secs: 45 * 60,
            actual_secs: 45 * 60,
            distractions: 0,
            completed: true,
            project: Some("daydial-rs".into()),
        },
        DayAnnotation::FocusSession {
            v: 1,
            id: "demo-fs-2".into(),
            s: d0 + 14 * 3600 + 52 * 60,
            e: d0 + 15 * 3600 + 37 * 60,
            planned_secs: 45 * 60,
            actual_secs: 45 * 60,
            distractions: 1,
            completed: true,
            project: Some("Q4-架构设计".into()),
        },
    ];
    let mut day = analyze_day_with_overrides(
        anchor,
        &today_segments,
        &demo_annotations,
        &engine,
        &config.collector,
    );

    let cache = build_demo_historical_cache(anchor, engine.rules_hash());
    let prev_date = anchor - Duration::days(1);
    let prev_entry = YmdBuf::from_date(prev_date)
        .and_then(|b| cache.days.get(b.as_str()))
        .or_else(|| cache.days.get(&format_ymd(prev_date)));
    if let Some(prev_entry) = prev_entry {
        if prev_entry.active_secs > 0 {
            day.prev_day_delta_secs = Some(day.active_secs as i32 - prev_entry.active_secs as i32);
            day.prev_day_deep_secs = Some(prev_entry.deep_focus_secs);
        }
    }

    let rhythm = compute_rhythm_summary(anchor, &cache, &day, &config.collector);
    let (week_summary, month_summary) =
        build_demo_week_and_month_summaries(anchor, &day, &cache, &engine);
    let period_week = Some(week_summary);
    let period_month = Some(month_summary);

    let anchor_str = format_ymd(anchor);
    let live = LiveState {
        v: 1,
        pid: 4096,
        updated_at: d0 + 17 * 3600 + 39 * 60,
        date: anchor_str.clone(),
        afk_state: AfkState::Active,
        tracking_paused: false,
        current_segment: Some(ActivitySegment {
            v: 1,
            s: d0 + 16 * 3600 + 52 * 60,
            e: d0 + 17 * 3600 + 39 * 60,
            app: "Code.exe".into(),
            name: "VS Code".into(),
            title: "panel.rs - daydial-rs - Visual Studio Code".into(),
            proj: Some("daydial-rs".into()),
            dom: None,
            src: None,
            cat: Some(Category::Engineering),
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        }),
        current_focus_streak_secs: 47 * 60,
        today_active_secs: day.active_secs,
        today_deep_secs: day.deep_focus_secs,
        today_longest_deep_secs: day.longest_deep.as_ref().map_or(0, |b| b.focus_secs),
        today_switches: day.context_switches,
        today_focus_score: day.focus_score,
        recent_away_span: None,
    };

    DashboardSnapshot {
        date: anchor_str,
        day,
        rhythm,
        rules,
        config,
        live: Some(live),
        is_demo: true,
        data_dir_display: "%LOCALAPPDATA%\\DayDial (Demo)".to_string(),
        period_week,
        period_month,
        period_custom: None,
        daemon_runtime: None,
        app_paths: BTreeMap::new(),
        app_path_dict: if privacy_mode {
            BTreeMap::new()
        } else {
            demo_dict.entries
        },
        detected_library_dirs: if privacy_mode {
            Vec::new()
        } else {
            build_demo_detected_library_dirs()
        },
    }
}

/// Build an arbitrary inclusive date range `PeriodSummary` against the deterministic `--demo` dataset.
pub fn build_demo_range_summary(
    start_date: NaiveDate,
    end_date: NaiveDate,
    rules: &RulesConfig,
) -> PeriodSummary {
    let (s, e) = if start_date <= end_date {
        (start_date, end_date)
    } else {
        (end_date, start_date)
    };
    let engine = RuleEngine::from_config_with_paths(
        rules.clone(),
        PathIndex::from_dict(&build_demo_app_path_dict()),
        BTreeMap::new(),
    );
    let anchor = default_demo_date();
    let cfg = AppConfig::default().collector;
    let today_segs = build_demo_today_segments(anchor);
    let today_day = analyze_day(anchor, &today_segs, &engine, &cfg);
    let cache = build_demo_historical_cache(anchor, engine.rules_hash());

    let mut days = BTreeMap::new();
    let mut cur = s;
    while cur <= e {
        if cur == anchor {
            days.insert(cur, today_day.clone());
        } else if let Some(entry) = cache.days.get(&format_ymd(cur)) {
            days.insert(cur, synthesize_day_summary_from_cache(cur, entry, &engine));
        }
        cur += Duration::days(1);
    }
    let mut summary = compute_range_summary(s, e, &days, &engine);
    summary.prev_period_deep_secs = demo_prev_period_deep_secs(PeriodScope::Custom, s, e, &cache);
    summary
}

/// Build a deterministic multi-day `ProjectDossier` for `--demo` mode using default demo rules.
pub fn build_demo_project_dossier(
    project_name: &str,
    anchor: NaiveDate,
    window_days: u32,
) -> ProjectDossier {
    build_demo_project_dossier_with_rules(project_name, anchor, window_days, &build_demo_rules_config())
}

/// Build a deterministic multi-day `ProjectDossier` for `--demo` mode against caller-supplied `rules`.
pub fn build_demo_project_dossier_with_rules(
    project_name: &str,
    anchor: NaiveDate,
    window_days: u32,
    rules: &RulesConfig,
) -> ProjectDossier {
    let span = window_days.max(1);
    let start_date = anchor - Duration::days(span as i64 - 1);
    let engine = RuleEngine::from_config_with_paths(
        rules.clone(),
        PathIndex::from_dict(&build_demo_app_path_dict()),
        BTreeMap::new(),
    );
    let cfg = AppConfig::default().collector;
    let canon = {
        let r = engine.resolve_project_alias(project_name);
        if r.trim().is_empty() {
            project_name.trim().to_string()
        } else {
            r
        }
    };
    let mut dossier = ProjectDossier {
        project_name: canon.clone(),
        window_days: span,
        start_date: format_ymd(start_date),
        end_date: format_ymd(anchor),
        sensitive: engine.is_project_sensitive(&canon),
        ..ProjectDossier::default()
    };
    if canon.is_empty() {
        return dossier;
    }

    let today_segs = build_demo_today_segments(anchor);
    let today_day = analyze_day(anchor, &today_segs, &engine, &cfg);
    let cache = build_demo_historical_cache(anchor, engine.rules_hash());

    let matches_target = |raw: &str| -> bool {
        let t = raw.trim();
        !t.is_empty()
            && (t.eq_ignore_ascii_case(&canon)
                || engine
                    .resolve_project_alias_ref(t)
                    .eq_ignore_ascii_case(&canon))
    };

    let mut app_totals: HashMap<String, (String, String, u32)> = HashMap::new();
    let mut daily_series = Vec::with_capacity(span as usize);
    let mut total_secs = 0u32;
    let mut deep_secs = 0u32;
    let mut active_days = 0u32;

    let mut cur = start_date;
    while cur <= anchor {
        let ds = format_ymd(cur);
        let day_opt = if cur == anchor {
            Some(today_day.clone())
        } else {
            cache
                .days
                .get(&ds)
                .filter(|e| e.active_secs > 0)
                .map(|e| synthesize_day_summary_from_cache(cur, e, &engine))
        };
        let mut day_total = 0u32;
        let mut day_deep = 0u32;
        if let Some(day) = day_opt {
            for p in &day.projects {
                if matches_target(&p.name) {
                    day_total = day_total.saturating_add(p.total_secs);
                    day_deep = day_deep.saturating_add(p.deep_secs);
                }
            }
            if day_total > 0 {
                for a in &day.apps {
                    let mut psecs = 0u32;
                    if !a.project_usage.is_empty() {
                        for (pn, &(secs, _)) in &a.project_usage {
                            if matches_target(pn) {
                                psecs = psecs.saturating_add(secs);
                            }
                        }
                    } else if a.project.as_deref().is_some_and(&matches_target) {
                        psecs = a.total_secs;
                    }
                    if psecs == 0 {
                        continue;
                    }
                    let key = match a.domain.as_deref().filter(|d| !d.trim().is_empty()) {
                        Some(d) => format!("{}::{}", a.app_exe.to_ascii_lowercase(), d.to_ascii_lowercase()),
                        None => a.app_exe.to_ascii_lowercase(),
                    };
                    app_totals
                        .entry(key)
                        .and_modify(|(_, _, s)| *s = s.saturating_add(psecs))
                        .or_insert_with(|| (a.app_exe.clone(), a.display_name.clone(), psecs));
                }
            }
        }
        if day_total > 0 {
            active_days += 1;
            total_secs = total_secs.saturating_add(day_total);
            deep_secs = deep_secs.saturating_add(day_deep);
        }
        daily_series.push(ProjectDossierDay {
            date: ds,
            total_secs: day_total,
            deep_secs: day_deep,
        });
        cur += Duration::days(1);
    }

    let mut apps: Vec<ProjectDossierApp> = app_totals
        .into_values()
        .map(|(app_exe, display_name, secs)| ProjectDossierApp {
            app_exe,
            display_name,
            total_secs: secs,
            share_pct: deep_ratio_pct(secs, total_secs),
        })
        .collect();
    apps.sort_unstable_by(|a, b| {
        b.total_secs
            .cmp(&a.total_secs)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    apps.truncate(12);

    let recent_notes = if canon.eq_ignore_ascii_case("daydial-rs") {
        vec![
            ProjectDossierNote {
                date: format_ymd(anchor),
                start_sod: 9 * 3600 + 42 * 60,
                end_sod: 11 * 3600 + 9 * 60,
                note: "完成核心分析管线与专注冲刺持久化闭环".into(),
            },
            ProjectDossierNote {
                date: format_ymd(anchor - Duration::days(2)),
                start_sod: 15 * 3600,
                end_sod: 16 * 3600 + 15 * 60,
                note: "核验后台内存占用 2.3 MB 与零重型 DLL 门禁".into(),
            },
        ]
    } else if canon.eq_ignore_ascii_case("Q4-架构设计") {
        vec![ProjectDossierNote {
            date: format_ymd(anchor),
            start_sod: 14 * 3600 + 52 * 60,
            end_sod: 15 * 3600 + 38 * 60,
            note: "确认 3:2 分享卡与敏感项目锁导出规范".into(),
        }]
    } else if active_days > 0 {
        vec![ProjectDossierNote {
            date: format_ymd(anchor),
            start_sod: 11 * 3600 + 22 * 60,
            end_sod: 12 * 3600 + 12 * 60,
            note: format!("{canon} 核心模块性能基线回归通过"),
        }]
    } else {
        Vec::new()
    };

    dossier.total_secs = total_secs;
    dossier.deep_secs = deep_secs;
    dossier.active_days = active_days;
    dossier.avg_active_day_secs = if active_days > 0 {
        total_secs / active_days
    } else {
        0
    };
    dossier.daily_series = daily_series;
    dossier.apps = apps;
    dossier.recent_notes = recent_notes;
    dossier
}

/// Search across the deterministic `--demo` dataset (today's full timeline + historical cache days)
/// so GUI `Ctrl+F` search works seamlessly in `--demo` mode and respects Privacy Mode zero-leak.
pub fn search_demo_history(
    query: &str,
    anchor: NaiveDate,
    days: u32,
    rules: &RulesConfig,
    privacy: bool,
) -> Vec<SearchHit> {
    let q_trim = query.trim();
    if q_trim.is_empty() {
        return Vec::new();
    }
    let q_lower = q_trim.to_lowercase();
    let q_is_ascii = q_lower.is_ascii();
    let q_bytes = q_lower.as_bytes();
    let matches_q = |hay: &str| -> bool {
        if q_is_ascii {
            contains_ascii_ci_prelowered(hay.as_bytes(), q_bytes)
        } else {
            hay.to_lowercase().contains(&q_lower)
        }
    };

    let engine = RuleEngine::from_config_with_paths(
        rules.clone(),
        PathIndex::from_dict(&build_demo_app_path_dict()),
        BTreeMap::new(),
    );
    let mut redactor = Redactor::new(privacy, LanguageMode::Auto);
    if privacy {
        let cfg_projects: Vec<&str> = rules.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(cfg_projects);
    }

    let cutoff = if days == 0 {
        None
    } else {
        Some(anchor - Duration::days((days as i64).saturating_sub(1)))
    };

    let mut hits = Vec::new();
    let today_ds = format_ymd(anchor);
    for seg in build_demo_today_segments(anchor) {
        if seg.e <= seg.s || seg.state.is_away() || engine.is_ignored_app(&seg.app) {
            continue;
        }
        let cls = engine.classify_borrowed(&seg);
        if cls.category.is_idle() {
            continue;
        }
        let eff_dom = effective_browser_domain(&seg).map(str::to_string);
        let disp = friendly_app_with_site(&seg);
        let matched = matches_q(&seg.app)
            || matches_q(&seg.name)
            || matches_q(&seg.title)
            || seg.note.as_deref().is_some_and(matches_q)
            || cls.project.is_some_and(matches_q)
            || eff_dom.as_deref().is_some_and(matches_q)
            || matches_q(&disp)
            || matches_q(cls.category.label_zh())
            || matches_q(cls.category.label_en());
        if !matched {
            continue;
        }
        let duration_secs = seg.duration_secs();
        let proj = cls.project.map(str::to_string);
        let (out_display, out_domain, out_project, out_title, out_note) = if privacy {
            (
                redactor.app_display_name(&disp, eff_dom.as_deref()),
                eff_dom.as_deref().map(|d| redactor.domain(d)),
                proj.as_deref().map(|p| redactor.project(p)),
                redactor.title(&seg.title, cls.category),
                seg.note
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .map(|n| redactor.note(n)),
            )
        } else {
            (disp, eff_dom, proj, seg.title, seg.note)
        };
        hits.push(SearchHit {
            date: today_ds.clone(),
            start_unix: seg.s,
            end_unix: seg.e,
            duration_secs,
            app: seg.app,
            display_name: out_display,
            domain: out_domain,
            project: out_project,
            title: out_title,
            note: out_note,
            is_manual: seg.manual,
        });
    }

    let cache = build_demo_historical_cache(anchor, engine.rules_hash());
    for (ds, entry) in cache.days.iter().rev() {
        let Ok(d) = NaiveDate::parse_from_str(ds, "%Y-%m-%d") else {
            continue;
        };
        if d >= anchor || cutoff.is_some_and(|c| d < c) {
            continue;
        }
        let d0 = local_day_start_unix(d);
        for (idx, (proj_name, secs)) in entry.top_projects.iter().enumerate() {
            if *secs == 0 {
                continue;
            }
            let app_exe = if proj_name.contains("架构") {
                "Obsidian.exe"
            } else {
                "Code.exe"
            };
            let app_name = if proj_name.contains("架构") {
                "Obsidian"
            } else {
                "VS Code"
            };
            let title = format!("{proj_name} · 专注时段");
            let cat = rules
                .projects
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(proj_name))
                .map_or(Category::Engineering, |p| p.category);
            if !(matches_q(proj_name)
                || matches_q(app_name)
                || matches_q(app_exe)
                || matches_q(&title)
                || matches_q(cat.label_zh())
                || matches_q(cat.label_en()))
            {
                continue;
            }
            let s_unix = d0 + (9 * 3600 + (idx as i64) * 5400);
            let e_unix = s_unix + (*secs as i64).min(5400);
            let (out_proj, out_title) = if privacy {
                (Some(redactor.project(proj_name)), redactor.title(&title, cat))
            } else {
                (Some(proj_name.clone()), title)
            };
            hits.push(SearchHit {
                date: ds.clone(),
                start_unix: s_unix,
                end_unix: e_unix,
                duration_secs: (e_unix - s_unix) as u32,
                app: app_exe.into(),
                display_name: app_name.into(),
                domain: None,
                project: out_proj,
                title: out_title,
                note: None,
                is_manual: false,
            });
        }
    }

    hits.sort_unstable_by(|a, b| {
        b.end_unix
            .cmp(&a.end_unix)
            .then_with(|| b.start_unix.cmp(&a.start_unix))
    });
    hits
}

/// Build all 6 realistic `LiveCapsuleState` showcases for Shot 09 (`09-capsule-states-sheet.png`
/// in `docs/DESIGN.md`): Deep Focus, Shallow/Building, Meeting/Media Guard, Idle, Privacy Lock, Paused.
pub fn build_demo_capsule_states() -> Vec<LiveCapsuleState> {
    let snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
    let active = snap.day.active_secs;
    let deep = snap.day.deep_focus_secs;
    let longest = snap.day.longest_deep.as_ref().map_or(5220, |b| b.focus_secs);
    let switches = snap.day.context_switches;
    let score = snap.day.focus_score;

    vec![
        // 1. Deep Focus (>= 25m emerald pulse)
        LiveCapsuleState {
            status: CapsuleStatus::DeepFocus,
            label: "daydial-rs".into(),
            app_name: "VS Code".into(),
            category: Category::Engineering,
            streak_secs: 47 * 60,
            streak_start_hhmm: "16:52".into(),
            today_active_secs: active,
            today_deep_secs: deep,
            today_deep_goal_secs: 7_200,
            today_longest_deep_secs: longest,
            today_switches: switches,
            today_focus_score: score,
            ..Default::default()
        },
        // 2. Shallow / Building (< 25m chronograph amber dot)
        LiveCapsuleState {
            status: CapsuleStatus::Shallow,
            label: "Q4-架构设计".into(),
            app_name: "Figma".into(),
            category: Category::DesignWriting,
            streak_secs: 12 * 60,
            streak_start_hhmm: "14:52".into(),
            today_active_secs: active,
            today_deep_secs: deep,
            today_deep_goal_secs: 7_200,
            today_longest_deep_secs: longest,
            today_switches: switches,
            today_focus_score: score,
            ..Default::default()
        },
        // 3. Passive Media / Meeting Guard (steel blue hollow ring)
        LiveCapsuleState {
            status: CapsuleStatus::MeetingMedia,
            label: "腾讯会议".into(),
            app_name: "腾讯会议".into(),
            category: Category::MediaMeeting,
            streak_secs: 34 * 60,
            streak_start_hhmm: "13:26".into(),
            today_active_secs: active,
            today_deep_secs: deep,
            today_deep_goal_secs: 7_200,
            today_longest_deep_secs: longest,
            today_switches: switches,
            today_focus_score: score,
            ..Default::default()
        },
        // 4. Idle / AFK (quiet hollow stone ring)
        LiveCapsuleState {
            status: CapsuleStatus::Idle,
            label: "待机".into(),
            app_name: "System".into(),
            category: Category::IdleAfk,
            today_active_secs: active,
            today_deep_secs: deep,
            today_deep_goal_secs: 7_200,
            today_longest_deep_secs: longest,
            today_switches: switches,
            today_focus_score: score,
            ..Default::default()
        },
        // 5. Privacy Lock Active (P) — zero private project/title leak
        LiveCapsuleState {
            status: CapsuleStatus::PrivacyLocked,
            label: "项目 A".into(),
            app_name: "VS Code".into(),
            category: Category::Engineering,
            streak_secs: 47 * 60,
            streak_start_hhmm: "16:52".into(),
            today_active_secs: active,
            today_deep_secs: deep,
            today_deep_goal_secs: 7_200,
            today_longest_deep_secs: longest,
            today_switches: switches,
            today_focus_score: score,
            privacy_mode: true,
            redacted: true,
            ..Default::default()
        },
        // 6. Tracking Paused
        LiveCapsuleState {
            status: CapsuleStatus::Paused,
            label: "已暂停".into(),
            app_name: "DayDial".into(),
            category: Category::Uncategorized,
            today_active_secs: active,
            today_deep_secs: deep,
            today_deep_goal_secs: 7_200,
            today_longest_deep_secs: longest,
            today_switches: switches,
            today_focus_score: score,
            tracking_paused: true,
            ..Default::default()
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analytics::{build_focus_card_data, format_time_window};
    use crate::card_svg::render_focus_card_svg;
    use crate::model::{LanguageMode, ReportScope, ReportVerbosity};
    use crate::privacy::Redactor;
    use crate::report::generate_markdown_report;

    #[test]
    fn demo_dataset_is_deterministic_and_hits_all_showcase_invariants() {
        let anchor = default_demo_date();
        let s1 = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        let s2 = build_demo_snapshot(anchor, ThemeMode::Paper, false);

        // Bit-for-bit determinism
        assert_eq!(s1.day, s2.day);
        assert_eq!(s1.rhythm, s2.rhythm);
        assert!(s1.is_demo);

        // Compelling Today metrics
        assert!(s1.day.active_secs >= 6 * 3600);
        assert!(s1.day.deep_focus_secs >= 4 * 3600);
        assert!(s1.day.focus_score >= 78);
        assert!(s1.day.meeting_secs >= 40 * 60);
        assert!(s1.day.passive_media_secs >= 15 * 60);
        assert!(s1.day.away_secs >= 90 * 60);
        assert!(s1.day.intra_project_hops >= 5);
        assert!(s1.day.focus_interruptions >= 4);

        // Iconic morning 09:42–11:09 · 87m Deep Focus block on `daydial-rs`
        let best = s1.day.longest_deep.as_ref().expect("longest deep block");
        assert_eq!(best.focus_secs, 87 * 60);
        assert_eq!(format_time_window(best.start_sod, best.end_sod), "09:42–11:09");
        assert_eq!(best.primary_project.as_deref(), Some("daydial-rs"));

        // All 4 showcase projects present
        let proj_names: Vec<&str> = s1.day.projects.iter().map(|p| p.name.as_str()).collect();
        assert!(proj_names.contains(&"daydial-rs"));
        assert!(proj_names.contains(&"Q4-架构设计"));
        assert!(proj_names.contains(&"gauge"));
        assert!(proj_names.contains(&"byteatlas"));

        // 20-week Rhythm invariants
        assert_eq!(s1.rhythm.heatmap.len(), 140);
        assert_eq!(s1.rhythm.weekly_trends.len(), 8);
        assert_eq!(s1.rhythm.current_streak_days, 12);
        assert!(s1.rhythm.longest_streak_days >= 19);
        assert_eq!(s1.rhythm.golden_window_start_hour, 9);
        assert_eq!(s1.rhythm.golden_window_end_hour, 12);
        let pb = s1.rhythm.personal_best.as_ref().expect("personal best");
        assert_eq!(pb.date, "2026-11-18");
        assert_eq!(pb.deep_focus_secs, 22_500);
        assert_eq!(pb.focus_score, 92);

        // Period Week & Month demo rollups populated cleanly
        let week = s1.period_week.as_ref().expect("demo period_week");
        assert_eq!(week.scope, PeriodScope::Week);
        assert_eq!(week.daily_bars.len(), 7);
        assert_eq!(week.start_date, "2026-11-30");
        assert_eq!(week.end_date, "2026-12-01");
        assert_eq!(week.active_days, 2);
        assert!(week.active_secs > s1.day.active_secs);
        assert!(!week.projects.is_empty());
        assert!(!week.apps.is_empty());

        let month = s1.period_month.as_ref().expect("demo period_month");
        assert_eq!(month.scope, PeriodScope::Month);
        assert_eq!(month.daily_bars.len(), 31);
        assert_eq!(month.start_date, "2026-12-01");
        assert_eq!(month.end_date, "2026-12-01");
        assert_eq!(month.active_secs, s1.day.active_secs);

        // 6 Focus Capsule showcase states
        let capsules = build_demo_capsule_states();
        assert_eq!(capsules.len(), 6);
        assert_eq!(capsules[0].status, CapsuleStatus::DeepFocus);
        assert_eq!(capsules[4].status, CapsuleStatus::PrivacyLocked);
        assert!(capsules[4].privacy_mode);
    }

    #[test]
    fn demo_end_to_end_privacy_audit_across_snapshot_report_and_svg_card() {
        let snap = build_demo_snapshot(default_demo_date(), ThemeMode::Obsidian, true);

        let mut redactor = Redactor::new(true, LanguageMode::Zh);
        let red_snap = redactor.redact_snapshot(&snap);

        let mut r_md = Redactor::new(true, LanguageMode::Zh);
        let md_daily = generate_markdown_report(
            &snap.day,
            &snap.rhythm,
            ReportScope::Daily,
            ReportVerbosity::Detailed,
            &mut r_md,
            LanguageMode::Zh,
        );
        let md_weekly = generate_markdown_report(
            &snap.day,
            &snap.rhythm,
            ReportScope::Weekly,
            ReportVerbosity::Detailed,
            &mut r_md,
            LanguageMode::Zh,
        );

        let card_data = build_focus_card_data(&snap.day, &snap.rhythm, ReportScope::Daily, true);
        let svg_dark = render_focus_card_svg(&card_data, ThemeMode::Obsidian);

        let combined = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}",
            serde_json::to_string(&red_snap.day).unwrap(),
            serde_json::to_string(&red_snap.rhythm).unwrap(),
            serde_json::to_string(&red_snap.period_week).unwrap(),
            serde_json::to_string(&red_snap.period_month).unwrap(),
            md_daily,
            md_weekly,
            svg_dark,
        )
        .to_lowercase();

        for secret in [
            "daydial-rs",
            "q4-架构设计",
            "gauge",
            "byteatlas",
            "github.com",
            "learn.microsoft.com",
            "docs.rs",
            "bilibili.com",
            "zhihu.com",
            "analytics.rs",
            "card_svg.rs",
            "周会同步",
        ] {
            assert!(
                !combined.contains(secret),
                "DEMO PRIVACY AUDIT FAILED: `{secret}` leaked!"
            );
        }
    }

    #[test]
    fn demo_populates_focus_sessions_prev_deep_dossier_and_single_sensitive_lock() {
        let anchor = default_demo_date();
        let snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);

        // 2 completed focus rounds + prev_day_deep_secs + prev_period_deep_secs
        assert_eq!(snap.day.focus_sessions.completed_rounds, 2);
        assert_eq!(snap.day.focus_sessions.total_planned_secs, 90 * 60);
        assert!(snap.day.prev_day_deep_secs.is_some());
        assert!(snap.period_week.as_ref().unwrap().prev_period_deep_secs.is_some());

        // Exactly 1 project marked sensitive (`Q4-架构设计`) so non-P exports show selective lock
        let sensitive_projects: Vec<&str> = snap
            .rules
            .projects
            .iter()
            .filter(|p| p.sensitive)
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(sensitive_projects, vec!["Q4-架构设计"]);

        let card = crate::analytics::build_focus_card_data_with_rules(
            &snap.day,
            &snap.rhythm,
            &snap.rules,
            ReportScope::Daily,
            false,
        );
        assert!(!card.privacy_mode);
        assert_eq!(card.sensitive_redacted_count, 1);
        assert!(card.top_projects.iter().any(|(n, _, _, _)| n == "daydial-rs"));
        assert!(!card.top_projects.iter().any(|(n, _, _, _)| n.contains("架构设计")));

        // Demo project dossier works for both public and sensitive projects
        let dossier = build_demo_project_dossier("daydial-rs", anchor, 14);
        assert_eq!(dossier.project_name, "daydial-rs");
        assert_eq!(dossier.daily_series.len(), 14);
        assert!(dossier.total_secs > 0);
        assert!(dossier.active_days > 0);
        assert!(!dossier.apps.is_empty());
        assert!(!dossier.recent_notes.is_empty());

        let sens_dossier = build_demo_project_dossier("Q4-架构设计", anchor, 14);
        assert!(sens_dossier.sensitive);

        // App breakdown in a dossier must account for exactly the project's total time
        // (no 125% / 55% totals), and synthesized history days keep app totals <= active time.
        for d in [&dossier, &sens_dossier, &build_demo_project_dossier("gauge", anchor, 30)] {
            let app_sum: u32 = d.apps.iter().map(|a| a.total_secs).sum();
            assert_eq!(app_sum, d.total_secs, "{} app breakdown must sum to project total", d.project_name);
            let pct_sum: u32 = d.apps.iter().map(|a| u32::from(a.share_pct)).sum();
            assert!((98..=102).contains(&pct_sum), "{} share pct sum = {pct_sum}", d.project_name);
        }
        let week = snap.period_week.as_ref().unwrap();
        let week_app_sum: u32 = week.apps.iter().map(|a| a.total_secs).sum();
        assert!(week_app_sum <= week.active_secs, "week apps {week_app_sum} > active {}", week.active_secs);
        for p in &week.projects {
            let usage: u32 = week.apps.iter().map(|a| a.usage(Some(&p.name)).0).sum();
            assert_eq!(usage, p.total_secs, "week project `{}` app usage mismatch", p.name);
        }
        let mut r_sel = Redactor::for_export(false, LanguageMode::Zh, &snap.rules);
        let masked_dossier = r_sel.redact_project_dossier(&sens_dossier);
        assert_eq!(masked_dossier.project_name, "项目 A");
        assert!(masked_dossier.recent_notes.iter().all(|n| n.note == "已脱敏备注"));
    }
}
