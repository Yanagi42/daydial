//! Frozen core domain model, serialization schemas, configuration, rules,
//! analytics view models, and inter-crate DTOs for DayDial.
//!
//! Zero Win32 dependencies — shared identically by `daydial-core`, `daydial-collector`,
//! `daydial-ui`, and `daydial-app`.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

/// Opaque 53-bit salted local executable path identifier (`1..=(1<<53)-1`),
/// persisted as `"p"` in `events/*.jsonl` so raw logs and backups contain zero plaintext paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PathId(pub NonZeroU64);

impl PathId {
    /// Maximum 53-bit exact IEEE-754 / `jq` / JS integer (`9_007_199_254_740_991`).
    pub const MAX_RAW: u64 = (1u64 << 53) - 1;

    #[inline]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 || raw > Self::MAX_RAW {
            None
        } else {
            match NonZeroU64::new(raw) {
                Some(nz) => Some(Self(nz)),
                None => None,
            }
        }
    }

    #[inline]
    pub const fn from_hash64(hash: u64) -> Self {
        let masked = hash & Self::MAX_RAW;
        let raw = if masked == 0 { 1 } else { masked };
        // SAFETY / invariant: `raw` is in `1..=MAX_RAW`, strictly non-zero.
        match NonZeroU64::new(raw) {
            Some(nz) => Self(nz),
            None => unreachable!(),
        }
    }

    #[inline]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Dual-view local dictionary entry in `<data_dir>/cache/app_path_dict.json` (excluded from backups).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPathDictEntry {
    pub exe: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real: Option<String>,
}

/// Local salted executable path dictionary (`<data_dir>/cache/app_path_dict.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPathDict {
    pub v: u8,
    #[serde(default)]
    pub epoch: u64,
    pub salt: [u64; 2],
    #[serde(default)]
    pub entries: BTreeMap<PathId, AppPathDictEntry>,
}

impl Default for AppPathDict {
    fn default() -> Self {
        Self {
            v: 1,
            epoch: 0,
            salt: [0, 0],
            entries: BTreeMap::new(),
        }
    }
}

/// Compact 32-group membership bitmask (flat set of enabled `FocusGroup` slots `0..32`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct GroupMembership {
    pub members: u32,
}

impl GroupMembership {
    pub const NONE: Self = Self { members: 0 };

    #[inline]
    pub const fn new(members: u32) -> Self {
        Self { members }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.members == 0
    }
}

/// Canonical 7 active semantic categories + `IdleAfk` gap (aligned with `docs/DESIGN.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    DeepFocus,
    Engineering,
    DesignWriting,
    ResearchWeb,
    CommsChat,
    MediaMeeting,
    #[default]
    Uncategorized,
    IdleAfk,
}

impl Category {
    pub const ALL_ACTIVE: [Category; 7] = [
        Category::DeepFocus,
        Category::Engineering,
        Category::DesignWriting,
        Category::ResearchWeb,
        Category::CommsChat,
        Category::MediaMeeting,
        Category::Uncategorized,
    ];

    pub const ALL: [Category; 8] = [
        Category::DeepFocus,
        Category::Engineering,
        Category::DesignWriting,
        Category::ResearchWeb,
        Category::CommsChat,
        Category::MediaMeeting,
        Category::Uncategorized,
        Category::IdleAfk,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::DeepFocus => "deep_focus",
            Self::Engineering => "engineering",
            Self::DesignWriting => "design_writing",
            Self::ResearchWeb => "research_web",
            Self::CommsChat => "comms_chat",
            Self::MediaMeeting => "media_meeting",
            Self::Uncategorized => "uncategorized",
            Self::IdleAfk => "idle_afk",
        }
    }

    /// Canonical built-in category string ID (alias of `Category::id`).
    pub const fn builtin_id(self) -> &'static str {
        self.id()
    }

    /// Stable array index (`0..8`) for stack-allocated category counters.
    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::DeepFocus => 0,
            Self::Engineering => 1,
            Self::DesignWriting => 2,
            Self::ResearchWeb => 3,
            Self::CommsChat => 4,
            Self::MediaMeeting => 5,
            Self::Uncategorized => 6,
            Self::IdleAfk => 7,
        }
    }

    /// Strict parser returning `Some(Category)` only for known built-in IDs
    /// (returns `None` for custom category IDs such as `"cat-study"`).
    pub fn from_builtin_id(id: &str) -> Option<Self> {
        let t = id.trim();
        if t.eq_ignore_ascii_case("deep_focus") {
            Some(Self::DeepFocus)
        } else if t.eq_ignore_ascii_case("engineering") {
            Some(Self::Engineering)
        } else if t.eq_ignore_ascii_case("design_writing") {
            Some(Self::DesignWriting)
        } else if t.eq_ignore_ascii_case("research_web") {
            Some(Self::ResearchWeb)
        } else if t.eq_ignore_ascii_case("comms_chat") {
            Some(Self::CommsChat)
        } else if t.eq_ignore_ascii_case("media_meeting") {
            Some(Self::MediaMeeting)
        } else if t.eq_ignore_ascii_case("uncategorized") {
            Some(Self::Uncategorized)
        } else if t.eq_ignore_ascii_case("idle_afk") {
            Some(Self::IdleAfk)
        } else {
            None
        }
    }

    pub fn from_id(s: &str) -> Self {
        let t = s.trim();
        if t.eq_ignore_ascii_case("deep_focus")
            || t.eq_ignore_ascii_case("deepfocus")
            || t.eq_ignore_ascii_case("focus")
        {
            Self::DeepFocus
        } else if t.eq_ignore_ascii_case("engineering")
            || t.eq_ignore_ascii_case("coding")
            || t.eq_ignore_ascii_case("code")
            || t.eq_ignore_ascii_case("dev")
        {
            Self::Engineering
        } else if t.eq_ignore_ascii_case("design_writing")
            || t.eq_ignore_ascii_case("design")
            || t.eq_ignore_ascii_case("writing")
            || t.eq_ignore_ascii_case("docs")
        {
            Self::DesignWriting
        } else if t.eq_ignore_ascii_case("research_web")
            || t.eq_ignore_ascii_case("research")
            || t.eq_ignore_ascii_case("browser")
            || t.eq_ignore_ascii_case("web")
        {
            Self::ResearchWeb
        } else if t.eq_ignore_ascii_case("comms_chat")
            || t.eq_ignore_ascii_case("comms")
            || t.eq_ignore_ascii_case("chat")
            || t.eq_ignore_ascii_case("communication")
        {
            Self::CommsChat
        } else if t.eq_ignore_ascii_case("media_meeting")
            || t.eq_ignore_ascii_case("media")
            || t.eq_ignore_ascii_case("meeting")
            || t.eq_ignore_ascii_case("video")
        {
            Self::MediaMeeting
        } else if t.eq_ignore_ascii_case("idle_afk")
            || t.eq_ignore_ascii_case("idle")
            || t.eq_ignore_ascii_case("afk")
            || t.eq_ignore_ascii_case("locked")
        {
            Self::IdleAfk
        } else {
            Self::Uncategorized
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::DeepFocus => "深度专注",
            Self::Engineering => "工程与代码",
            Self::DesignWriting => "设计与写作",
            Self::ResearchWeb => "调研与浏览",
            Self::CommsChat => "沟通与消息",
            Self::MediaMeeting => "会议与影音",
            Self::Uncategorized => "未分类",
            Self::IdleAfk => "离开 / 锁屏",
        }
    }

    pub const fn short_zh(self) -> &'static str {
        match self {
            Self::DeepFocus => "深度",
            Self::Engineering => "工程",
            Self::DesignWriting => "设计",
            Self::ResearchWeb => "调研",
            Self::CommsChat => "沟通",
            Self::MediaMeeting => "会议",
            Self::Uncategorized => "其他",
            Self::IdleAfk => "离开",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::DeepFocus => "Deep Focus",
            Self::Engineering => "Engineering",
            Self::DesignWriting => "Design & Writing",
            Self::ResearchWeb => "Research & Web",
            Self::CommsChat => "Comms & Chat",
            Self::MediaMeeting => "Media & Meeting",
            Self::Uncategorized => "Uncategorized",
            Self::IdleAfk => "Idle / AFK",
        }
    }

    /// Concise English UI category label (`Coding`, `Writing`, `Research`, `Chat`, `Media & Meet`, `Other`).
    pub const fn ui_label_en(self) -> &'static str {
        match self {
            Self::DeepFocus => "Deep Focus",
            Self::Engineering => "Coding",
            Self::DesignWriting => "Writing",
            Self::ResearchWeb => "Research",
            Self::CommsChat => "Chat",
            Self::MediaMeeting => "Media & Meet",
            Self::Uncategorized => "Other",
            Self::IdleAfk => "Idle / AFK",
        }
    }

    /// Compact English badge/legend tag (`Deep`, `Code`, `Write`, `Web`, `Chat`, `Media`, `Other`, `Idle`).
    pub const fn short_en(self) -> &'static str {
        match self {
            Self::DeepFocus => "Deep",
            Self::Engineering => "Code",
            Self::DesignWriting => "Write",
            Self::ResearchWeb => "Web",
            Self::CommsChat => "Chat",
            Self::MediaMeeting => "Media",
            Self::Uncategorized => "Other",
            Self::IdleAfk => "Idle",
        }
    }

    #[inline]
    pub const fn ui_label(self, is_en: bool) -> &'static str {
        if is_en {
            self.ui_label_en()
        } else {
            self.label_zh()
        }
    }

    #[inline]
    pub const fn short_label(self, is_en: bool) -> &'static str {
        if is_en {
            self.short_en()
        } else {
            self.short_zh()
        }
    }

    /// True if this category counts toward focus work & deep-focus blocks.
    pub const fn is_focus(self) -> bool {
        matches!(
            self,
            Self::DeepFocus | Self::Engineering | Self::DesignWriting | Self::ResearchWeb
        )
    }

    /// Default distraction classification when no explicit rule override is set.
    pub const fn is_default_distraction(self) -> bool {
        matches!(self, Self::CommsChat)
    }

    pub const fn is_idle(self) -> bool {
        matches!(self, Self::IdleAfk)
    }

    /// Cycles across assignable active categories in View 3 quick-assign UI.
    pub const fn next_assignable(self) -> Self {
        match self {
            Self::Engineering => Self::DesignWriting,
            Self::DesignWriting => Self::ResearchWeb,
            Self::ResearchWeb => Self::CommsChat,
            Self::CommsChat => Self::MediaMeeting,
            Self::MediaMeeting => Self::DeepFocus,
            Self::DeepFocus => Self::Uncategorized,
            Self::Uncategorized | Self::IdleAfk => Self::Engineering,
        }
    }
}

/// Curated 9 Swiss dual-theme swatch keys for built-in and custom categories
/// (plus `"muted"` for `uncategorized`).
pub const CATEGORY_COLOR_KEYS: [&str; 9] = [
    "steel", "amber", "violet", "coral", "slate", "rose", "emerald", "teal", "indigo",
];

/// Focus scoring role of a category (controls Deep Focus eligibility vs distraction).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum FocusRole {
    /// Eligible for Deep Focus blocks (`>= deep_focus_min_secs`) and `deep_focus_secs`.
    Deep,
    /// Normal active time (neither deep-focus anchor nor distraction penalty).
    #[default]
    Neutral,
    /// Distraction / interruption (counts toward `distraction_secs` & `focus_interruptions`).
    Distraction,
}

impl FocusRole {
    pub const ALL: [FocusRole; 3] = [Self::Deep, Self::Neutral, Self::Distraction];

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Deep => "计入深度专注",
            Self::Neutral => "常规活跃",
            Self::Distraction => "计入分心打断",
        }
    }

    pub const fn short_zh(self) -> &'static str {
        match self {
            Self::Deep => "深度",
            Self::Neutral => "常规",
            Self::Distraction => "分心",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Deep => "Counts as Deep Focus",
            Self::Neutral => "Normal Active",
            Self::Distraction => "Distraction",
        }
    }

    pub const fn short_en(self) -> &'static str {
        match self {
            Self::Deep => "Deep",
            Self::Neutral => "Normal",
            Self::Distraction => "Distract",
        }
    }

    #[inline]
    pub const fn label(self, is_en: bool) -> &'static str {
        if is_en {
            self.label_en()
        } else {
            self.label_zh()
        }
    }

    #[inline]
    pub const fn short_label(self, is_en: bool) -> &'static str {
        if is_en {
            self.short_en()
        } else {
            self.short_zh()
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Deep => Self::Neutral,
            Self::Neutral => Self::Distraction,
            Self::Distraction => Self::Deep,
        }
    }
}

/// Editable built-in or user-created category definition (`rules.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryDef {
    pub id: String,
    pub name: String,
    pub short_name: String,
    pub color_key: String,
    #[serde(default)]
    pub focus_role: FocusRole,
    #[serde(default)]
    pub builtin: bool,
    /// When `true`, hides an unused built-in category from pickers, filter bars, and empty legends
    /// while keeping historical analytics and explicit rule lookups intact.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

/// Canonical factory labels `(label_zh, short_zh, ui_label_en, short_en)` for any built-in
/// `CategoryDef` ID (covering all [`Category`] enum IDs plus `"games_play"`).
pub fn builtin_category_def_labels(
    id: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    let t = id.trim();
    if t.eq_ignore_ascii_case("games_play") {
        return Some(("游戏与娱乐", "游戏", "Games & Play", "Games"));
    }
    Category::from_builtin_id(t).map(|cat| {
        (
            cat.label_zh(),
            cat.short_zh(),
            cat.ui_label_en(),
            cat.short_en(),
        )
    })
}

impl CategoryDef {
    /// Localized display name: translates unmodified built-in categories into idiomatic English
    /// when `is_en` is `true`, while preserving any user-customized category names.
    pub fn display_name(&self, is_en: bool) -> &str {
        if is_en && self.builtin {
            if let Some((zh, _, en, _)) = builtin_category_def_labels(&self.id) {
                if self.name.trim() == zh {
                    return en;
                }
            }
        }
        &self.name
    }

    /// Localized compact badge/legend label: translates unmodified built-in categories into
    /// idiomatic short English tags when `is_en` is `true`, preserving user customizations.
    pub fn display_short_name(&self, is_en: bool) -> &str {
        if is_en && self.builtin {
            if let Some((zh, short_zh, _, short_en)) = builtin_category_def_labels(&self.id) {
                if self.name.trim() == zh && self.short_name.trim() == short_zh {
                    return short_en;
                }
            }
        }
        &self.short_name
    }
}

/// Collector activity & AFK state recorded per segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SegmentState {
    #[default]
    Active,
    PassiveMedia,
    Meeting,
    Idle,
    Locked,
    Sleep,
}

impl SegmentState {
    pub const fn is_counted_active(self) -> bool {
        matches!(self, Self::Active | Self::PassiveMedia | Self::Meeting)
    }

    pub const fn is_away(self) -> bool {
        matches!(self, Self::Idle | Self::Locked | Self::Sleep)
    }

    pub const fn is_passive_or_meeting(self) -> bool {
        matches!(self, Self::PassiveMedia | Self::Meeting)
    }

    pub const fn as_snake_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::PassiveMedia => "passive_media",
            Self::Meeting => "meeting",
            Self::Idle => "idle",
            Self::Locked => "locked",
            Self::Sleep => "sleep",
        }
    }
}

/// High-level AFK state reported by the 3-signal AFK state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AfkState {
    #[default]
    Active,
    PassiveMedia,
    Idle,
    Locked,
}

/// Provenance of extracted browser domain/site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainSource {
    Title,
    Uia,
}

/// UI color theme (`Paper` = Light Warm Paper & Ink, `Obsidian` = Dark Amber-Emerald Studio).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Paper,
    Obsidian,
}

impl ThemeMode {
    pub const fn is_light(self) -> bool {
        matches!(self, Self::Paper)
    }

    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Obsidian)
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Paper => Self::Obsidian,
            Self::Obsidian => Self::Paper,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Paper => "paper",
            Self::Obsidian => "obsidian",
        }
    }
}

/// Screen dock preset for the floating resident Focus Capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DockAnchor {
    TopCenter,
    #[default]
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

impl DockAnchor {
    pub const ALL: [DockAnchor; 5] = [
        Self::TopCenter,
        Self::TopRight,
        Self::TopLeft,
        Self::BottomRight,
        Self::BottomLeft,
    ];

    pub const fn is_top(self) -> bool {
        matches!(self, Self::TopCenter | Self::TopRight | Self::TopLeft)
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "top-center" | "top_center" | "top" | "tc" => Some(Self::TopCenter),
            "top-right" | "top_right" | "tr" => Some(Self::TopRight),
            "top-left" | "top_left" | "tl" => Some(Self::TopLeft),
            "bottom-right" | "bottom_right" | "br" => Some(Self::BottomRight),
            "bottom-left" | "bottom_left" | "bl" => Some(Self::BottomLeft),
            _ => None,
        }
    }

    pub const fn menu_label_zh(self) -> &'static str {
        match self {
            Self::TopCenter => "顶部居中 (灵动岛)",
            Self::TopRight => "顶部右上 (避让窗口按钮)",
            Self::TopLeft => "顶部左上",
            Self::BottomRight => "右下角",
            Self::BottomLeft => "左下角",
        }
    }

    pub const fn menu_label_en(self) -> &'static str {
        match self {
            Self::TopCenter => "Top Center (Dynamic Island)",
            Self::TopRight => "Top Right (Avoid Window Controls)",
            Self::TopLeft => "Top Left",
            Self::BottomRight => "Bottom Right",
            Self::BottomLeft => "Bottom Left",
        }
    }

    #[inline]
    pub const fn menu_label(self, is_en: bool) -> &'static str {
        if is_en {
            self.menu_label_en()
        } else {
            self.menu_label_zh()
        }
    }
}

/// UI/Report language selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LanguageMode {
    #[default]
    Auto,
    Zh,
    En,
}

impl LanguageMode {
    /// Returns `true` when explicit English UI/report mode is active.
    ///
    /// `LanguageMode::Auto` resolves deterministically to `false` in pure model/test
    /// contexts; interactive Win32 hosts resolve `Auto` against the OS UI locale via
    /// [`LanguageMode::resolve`] at startup/reload.
    #[inline]
    pub const fn is_en(self) -> bool {
        matches!(self, Self::En)
    }

    /// Resolves `LanguageMode::Auto` against the detected OS UI language (`os_is_en`),
    /// preserving explicit `LanguageMode::Zh` and `LanguageMode::En`.
    #[inline]
    pub const fn resolve(self, os_is_en: bool) -> Self {
        match self {
            Self::Auto => {
                if os_is_en {
                    Self::En
                } else {
                    Self::Zh
                }
            }
            other => other,
        }
    }
}

/// Dashboard view tabs (`1`..`4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum DashboardTab {
    #[default]
    Today = 0,
    Rhythm = 1,
    Projects = 2,
    Share = 3,
}

impl DashboardTab {
    pub const ALL: [DashboardTab; 4] = [Self::Today, Self::Rhythm, Self::Projects, Self::Share];

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Rhythm,
            2 => Self::Projects,
            3 => Self::Share,
            _ => Self::Today,
        }
    }

    pub fn from_cli_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "today" | "1" => Some(Self::Today),
            "rhythm" | "heatmap" | "2" => Some(Self::Rhythm),
            "projects" | "rules" | "3" => Some(Self::Projects),
            "share" | "reports" | "report" | "4" => Some(Self::Share),
            _ => None,
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Today => "今日",
            Self::Rhythm => "节律",
            Self::Projects => "项目与规则",
            Self::Share => "报告与分享",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Today => "Activity",
            Self::Rhythm => "Rhythm",
            Self::Projects => "Settings",
            Self::Share => "Share",
        }
    }

    #[inline]
    pub const fn label(self, is_en: bool) -> &'static str {
        if is_en {
            self.label_en()
        } else {
            self.label_zh()
        }
    }
}

/// Raw activity observation pushed by `daydial-collector` into `daydial-core::merger::SessionMerger`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawWindowSample {
    pub ts_unix_secs: i64,
    pub monotonic_ms: u64,
    pub app_exe: String,
    pub app_name: String,
    pub title: String,
    pub project_hint: Option<String>,
    pub domain: Option<String>,
    pub domain_source: Option<DomainSource>,
    pub category_hint: Option<Category>,
    pub is_browser: bool,
    pub is_fullscreen: bool,
    pub is_media_or_meeting: bool,
    pub state: SegmentState,
}

/// Synthetic executable identifier for user-logged offline activities (`annotations/YYYY-MM-DD.jsonl`).
pub const OFFLINE_APP_EXE: &str = "__offline__";

fn is_false(v: &bool) -> bool {
    !*v
}

/// Persisted append-only daily event log line (`events/YYYY-MM-DD.jsonl`, Schema v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivitySegment {
    pub v: u8,
    pub s: i64,
    pub e: i64,
    pub app: String,
    pub name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proj: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dom: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src: Option<DomainSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cat: Option<Category>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub manual: bool,
    pub state: SegmentState,
    #[serde(default, rename = "p", skip_serializing_if = "Option::is_none")]
    pub path_id: Option<PathId>,
}

/// Append-only manual annotation journal entry stored in `<data_dir>/annotations/YYYY-MM-DD.jsonl`.
/// Raw collector logs in `events/YYYY-MM-DD.jsonl` remain strictly immutable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DayAnnotation {
    /// User-logged offline activity (offline meeting, phone call, paper reading, whiteboard).
    OfflineActivity {
        v: u8,
        id: String,
        s: i64,
        e: i64,
        title: String,
        category: Category,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        category_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        created_at: i64,
    },
    /// Restore the previous layer underneath the selected part of a manual entry.
    UndoOffline { v: u8, s: i64, e: i64, id: String },
    /// Non-destructive per-segment category override and/or text note (last-write-wins for `[s, e)`).
    SegmentOverride {
        v: u8,
        s: i64,
        e: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        category: Option<Category>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        category_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        updated_at: i64,
    },
    /// Persisted user-started focus countdown round (completed or >=60s early stop).
    /// Explicitly skipped by `apply_day_annotations` so active screen time is never double-counted.
    FocusSession {
        v: u8,
        id: String,
        s: i64,
        e: i64,
        planned_secs: u32,
        actual_secs: u32,
        distractions: u32,
        completed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
}

impl DayAnnotation {
    #[inline]
    pub fn span(&self) -> (i64, i64) {
        match self {
            Self::OfflineActivity { s, e, .. }
            | Self::UndoOffline { s, e, .. }
            | Self::SegmentOverride { s, e, .. }
            | Self::FocusSession { s, e, .. } => (*s, *e),
        }
    }
}

/// Individual focus countdown session extracted from `annotations/YYYY-MM-DD.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusSessionRecord {
    pub id: String,
    pub start_unix: i64,
    pub end_unix: i64,
    pub planned_secs: u32,
    pub actual_secs: u32,
    pub distractions: u32,
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// Aggregated daily focus sprint metrics attached to `DaySummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FocusSessionSummary {
    pub completed_rounds: u32,
    pub aborted_rounds: u32,
    pub total_planned_secs: u32,
    pub total_actual_secs: u32,
    pub total_distractions: u32,
    #[serde(default)]
    pub sessions: Vec<FocusSessionRecord>,
}

impl ActivitySegment {
    pub const SCHEMA_VERSION: u8 = 1;

    pub fn duration_secs(&self) -> u32 {
        self.e.saturating_sub(self.s).clamp(0, u32::MAX as i64) as u32
    }
}

/// Rule-evaluated segment ready for analytics & timeline rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifiedSegment {
    pub segment: ActivitySegment,
    pub category: Category,
    pub category_id: Option<String>,
    pub focus_role: FocusRole,
    pub project: Option<String>,
    pub is_distraction: bool,
    pub groups: GroupMembership,
}

/// Atomic live bridge written to `<data_dir>/live_state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveState {
    pub v: u8,
    pub pid: u32,
    pub updated_at: i64,
    pub date: String,
    pub afk_state: AfkState,
    pub tracking_paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_segment: Option<ActivitySegment>,
    pub current_focus_streak_secs: u32,
    pub today_active_secs: u32,
    pub today_deep_secs: u32,
    pub today_longest_deep_secs: u32,
    pub today_switches: u32,
    pub today_focus_score: u8,
    /// Optional recent AFK/lock span `(start_unix, end_unix)` returned from (>= 5 min)
    /// for non-intrusive optional offline-activity backfill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_away_span: Option<(i64, i64)>,
}

impl Default for LiveState {
    fn default() -> Self {
        Self {
            v: 1,
            pid: 0,
            updated_at: 0,
            date: String::new(),
            afk_state: AfkState::Active,
            tracking_paused: false,
            current_segment: None,
            current_focus_streak_secs: 0,
            today_active_secs: 0,
            today_deep_secs: 0,
            today_longest_deep_secs: 0,
            today_switches: 0,
            today_focus_score: 0,
            recent_away_span: None,
        }
    }
}

/// Live visual status of the resident/on-demand Focus Capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CapsuleStatus {
    DeepFocus,
    #[default]
    Shallow,
    MeetingMedia,
    Idle,
    PrivacyLocked,
    Paused,
    /// User-started focus countdown sprint (e.g. 25m / 45m / 60m).
    FocusTimer,
    /// Focus sprint completed or break countdown active.
    FocusBreak,
    /// Soft auto-surface nudge when distraction streak crosses configured threshold.
    DistractionAlert,
    /// Soft auto-surface nudge when continuous screen time crosses configured threshold.
    StretchAlert,
}

/// Primary display perspective when the user manually pins the floating capsule on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleDisplayMode {
    /// Quota-like daily deep-focus goal progress (`今日深度 1h 42m / 2h`).
    #[default]
    DailyGoal,
    /// Classic live activity streak (`daydial-rs | 47m`).
    CurrentActivity,
}

impl CapsuleDisplayMode {
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::DailyGoal => "目标进度",
            Self::CurrentActivity => "当前专注",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::DailyGoal => "Goal Progress",
            Self::CurrentActivity => "Current Streak",
        }
    }

    #[inline]
    pub const fn label(self, is_en: bool) -> &'static str {
        if is_en {
            self.label_en()
        } else {
            self.label_zh()
        }
    }
}

/// Active user-started countdown phase hosted by the floating Focus Pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FocusTimerPhase {
    #[default]
    Idle,
    /// Active countdown focus sprint (e.g. 25m / 45m / 60m).
    Focusing,
    /// Paused countdown retaining remaining seconds; can resume or stop.
    Paused,
    /// Countdown reached zero, waiting for user to start a break, extend, or dismiss.
    FocusDone,
    /// Rest / stretch break countdown (e.g. 5m).
    Breaking,
}

impl FocusTimerPhase {
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// Compact snapshot consumed by `daydial-ui::capsule` (zero Direct2D types).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveCapsuleState {
    pub status: CapsuleStatus,
    pub label: String,
    pub app_name: String,
    pub category: Category,
    pub streak_secs: u32,
    pub streak_start_hhmm: String,
    pub today_active_secs: u32,
    pub today_deep_secs: u32,
    pub today_deep_goal_secs: u32,
    pub deep_focus_min_secs: u32,
    pub today_longest_deep_secs: u32,
    pub today_switches: u32,
    pub today_focus_score: u8,
    pub is_distracting: bool,
    pub distraction_streak_secs: u32,
    pub continuous_screen_secs: u32,
    pub timer_phase: FocusTimerPhase,
    pub timer_remaining_secs: u32,
    pub timer_total_secs: u32,
    pub timer_distractions: u32,
    pub privacy_mode: bool,
    /// True once `Redactor::redact_capsule_state` has anonymized `label` and `app_name`.
    pub redacted: bool,
    pub tracking_paused: bool,
    pub panel_open: bool,
    pub recent_away_span: Option<(i64, i64)>,
    pub language: LanguageMode,
}

fn default_distraction_alert_mins() -> u32 {
    15
}

fn default_stretch_alert_mins() -> u32 {
    60
}

/// Floating Focus Capsule configuration (`config.json`).
///
/// Defaults to tray-only background tracking (`visible: false`) with smart on-demand
/// surfacing for active focus countdowns, distraction/stretch nudges, and temporary states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapsuleConfig {
    pub visible: bool,
    pub topmost: bool,
    pub dock_anchor: DockAnchor,
    pub top_auto_hide: bool,
    pub tray_hover_mode: bool,
    pub hide_on_fullscreen: bool,
    pub monitor_index: usize,
    pub custom_pos: Option<(i32, i32)>,
    pub compact: bool,
    #[serde(default)]
    pub display_mode: CapsuleDisplayMode,
    /// Auto-surface soft nudge after staying in distraction apps for N minutes (`0` = off).
    #[serde(default = "default_distraction_alert_mins")]
    pub auto_surface_distraction_mins: u32,
    /// Auto-surface stretch/eye-break nudge after N minutes continuous screen time (`0` = off).
    #[serde(default = "default_stretch_alert_mins")]
    pub auto_surface_stretch_mins: u32,
    /// Auto-surface indicator while tracking is paused or privacy lock (`P`) is active.
    #[serde(default = "default_true")]
    pub auto_surface_temp_states: bool,
}

impl Default for CapsuleConfig {
    fn default() -> Self {
        Self {
            visible: false,
            topmost: true,
            dock_anchor: DockAnchor::TopRight,
            top_auto_hide: false,
            tray_hover_mode: false,
            hide_on_fullscreen: true,
            monitor_index: 0,
            custom_pos: None,
            compact: false,
            display_mode: CapsuleDisplayMode::DailyGoal,
            auto_surface_distraction_mins: default_distraction_alert_mins(),
            auto_surface_stretch_mins: default_stretch_alert_mins(),
            auto_surface_temp_states: true,
        }
    }
}

/// Collector & focus analytics thresholds (`config.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollectorConfig {
    pub debounce_ms: u32,
    pub max_debounce_hold_ms: u32,
    pub merge_gap_secs: u32,
    pub min_segment_secs: u32,
    pub idle_soft_secs: u32,
    pub idle_timeout_secs: u32,
    pub media_afk_guard: bool,
    pub max_passive_media_secs: u32,
    pub audio_peak_threshold: f32,
    pub enable_browser_uia: bool,
    pub uia_dwell_ms: u32,
    pub deep_focus_min_secs: u32,
    pub deep_focus_grace_secs: u32,
    pub checkpoint_secs: u32,
    #[serde(default = "default_true")]
    pub record_window_titles: bool,
    #[serde(default = "default_daily_deep_goal_secs")]
    pub daily_deep_goal_secs: u32,
    /// Automatic log retention window in calendar days (`0` = never auto-purge; UI presets `0 | 90 | 180 | 365`).
    #[serde(default)]
    pub retention_days: u32,
}

fn default_daily_deep_goal_secs() -> u32 {
    7_200
}

impl Default for CollectorConfig {
    fn default() -> Self {
        Self {
            debounce_ms: 1500,
            max_debounce_hold_ms: 5000,
            merge_gap_secs: 3,
            min_segment_secs: 2,
            idle_soft_secs: 60,
            idle_timeout_secs: 300,
            media_afk_guard: true,
            max_passive_media_secs: 7200,
            audio_peak_threshold: 0.001,
            enable_browser_uia: false,
            uia_dwell_ms: 2000,
            deep_focus_min_secs: 1500, // 25m (aligned with DESIGN.md)
            deep_focus_grace_secs: 90,
            checkpoint_secs: 15,
            record_window_titles: true,
            daily_deep_goal_secs: default_daily_deep_goal_secs(), // 2h daily streak goal
            retention_days: 0,
        }
    }
}

fn default_hotkey_toggle_privacy() -> String {
    "Ctrl+Alt+P".to_string()
}

fn default_hotkey_quick_focus() -> String {
    "Ctrl+Alt+F".to_string()
}

fn default_hotkey_quick_focus_mins() -> u32 {
    25
}

/// Optional global Win32 hotkey configuration (`<data_dir>/config.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub enabled: bool,
    #[serde(default = "default_hotkey_toggle_privacy")]
    pub toggle_privacy: String,
    #[serde(default = "default_hotkey_quick_focus")]
    pub quick_focus: String,
    #[serde(default = "default_hotkey_quick_focus_mins")]
    pub quick_focus_mins: u32,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            toggle_privacy: default_hotkey_toggle_privacy(),
            quick_focus: default_hotkey_quick_focus(),
            quick_focus_mins: default_hotkey_quick_focus_mins(),
        }
    }
}

impl HotkeyConfig {
    /// Quick-focus duration clamped to `1..=180` minutes.
    #[inline]
    pub fn effective_quick_focus_mins(&self) -> u32 {
        self.quick_focus_mins.clamp(1, 180)
    }
}

/// Lock-free cross-process daemon runtime state written atomically to
/// `<data_dir>/daemon_runtime.json` on focus timer and hotkey transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DaemonRuntimeState {
    pub pid: u32,
    pub updated_at: i64,
    pub timer_phase: FocusTimerPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer_ends_at_unix: Option<i64>,
    pub timer_remaining_secs: u32,
    pub timer_total_secs: u32,
    pub timer_distractions: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey_warning: Option<String>,
}

/// Baseline visual multiplier aligning DayDial's panel DIP typography (`12.5` body / `11.25` small)
/// with native Windows 11 Fluent UI (`14.0` body / `12.6` caption) automatically at 100% OS DPI.
pub const PANEL_BASE_SCALE: f32 = 1.12;
pub const UI_SCALE_MIN_PCT: u16 = 80;
pub const UI_SCALE_MAX_PCT: u16 = 200;
pub const UI_SCALE_STEP_PCT: u16 = 5;

/// Top-level user configuration (`<data_dir>/config.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub v: u8,
    pub theme: ThemeMode,
    pub privacy_mode: bool,
    pub capsule: CapsuleConfig,
    pub collector: CollectorConfig,
    pub autostart: bool,
    pub language: LanguageMode,
    #[serde(default)]
    pub hotkeys: HotkeyConfig,
    /// Optional manual UI scale percentage relative to the auto-calibrated baseline:
    /// `0` = Auto (follows Windows per-monitor DPI + Accessibility Text Size automatically);
    /// `80..=200` = explicit user override (`Ctrl +` / `Ctrl -` / `Ctrl 0` or Preferences stepper).
    #[serde(default)]
    pub ui_scale_pct: u16,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            v: 1,
            theme: ThemeMode::Paper,
            privacy_mode: false,
            capsule: CapsuleConfig::default(),
            collector: CollectorConfig::default(),
            autostart: false,
            language: LanguageMode::Auto,
            hotkeys: HotkeyConfig::default(),
            ui_scale_pct: 0,
        }
    }
}

impl AppConfig {
    /// True when UI scaling follows OS DPI & Windows Accessibility Text Size automatically.
    #[inline]
    pub fn is_ui_scale_auto(&self) -> bool {
        self.ui_scale_pct == 0
    }

    /// Effective percentage (`80..=200`) before the panel baseline calibration:
    /// uses `os_text_scale_pct` (Windows Accessibility Text Size, clamped `100..=200`) in Auto
    /// mode, or the explicit manual percentage when overridden.
    #[inline]
    pub fn effective_ui_scale_pct(&self, os_text_scale_pct: u16) -> u16 {
        if self.ui_scale_pct == 0 {
            os_text_scale_pct.clamp(100, UI_SCALE_MAX_PCT)
        } else {
            self.ui_scale_pct.clamp(UI_SCALE_MIN_PCT, UI_SCALE_MAX_PCT)
        }
    }

    /// Relative scale multiplier (`0.80..=2.00`) before the panel baseline calibration.
    #[inline]
    pub fn effective_ui_scale_with_text_pct(&self, os_text_scale_pct: u16) -> f32 {
        self.effective_ui_scale_pct(os_text_scale_pct) as f32 / 100.0
    }

    /// Total main-panel DPI multiplier (`PANEL_BASE_SCALE * effective_ui_scale_with_text_pct`).
    #[inline]
    pub fn effective_panel_scale(&self, os_text_scale_pct: u16) -> f32 {
        PANEL_BASE_SCALE * self.effective_ui_scale_with_text_pct(os_text_scale_pct)
    }

    /// Floating-capsule DPI multiplier: keeps the top status pill sleek at 1.0× baseline while
    /// still scaling cleanly with Windows Text Size or manual overrides (clamped `0.80..=1.60`).
    #[inline]
    pub fn effective_capsule_scale(&self, os_text_scale_pct: u16) -> f32 {
        self.effective_ui_scale_with_text_pct(os_text_scale_pct)
            .clamp(0.80, 1.60)
    }

    /// Convenience relative multiplier assuming 100% OS text scale (`0.80..=2.00`).
    #[inline]
    pub fn effective_ui_scale(&self) -> f32 {
        self.effective_ui_scale_with_text_pct(100)
    }

    /// Computes the next `ui_scale_pct` when stepping by `delta` (e.g. `+5` / `-5`).
    /// Snaps cleanly to `UI_SCALE_STEP_PCT` multiples and returns `0` (`Auto`) when stepping
    /// lands back on `os_text_scale_pct`.
    pub fn stepped_ui_scale_pct(&self, delta: i16, os_text_scale_pct: u16) -> u16 {
        let os_pct = os_text_scale_pct.clamp(100, UI_SCALE_MAX_PCT);
        let cur = self.effective_ui_scale_pct(os_pct);
        let step = UI_SCALE_STEP_PCT;
        let next = if delta > 0 {
            let rem = cur % step;
            if rem != 0 {
                (cur + (step - rem)).min(UI_SCALE_MAX_PCT)
            } else {
                cur.saturating_add(delta as u16).min(UI_SCALE_MAX_PCT)
            }
        } else if delta < 0 {
            let rem = cur % step;
            if rem != 0 {
                (cur - rem).max(UI_SCALE_MIN_PCT)
            } else {
                cur.saturating_sub(delta.unsigned_abs())
                    .max(UI_SCALE_MIN_PCT)
            }
        } else {
            cur
        };
        if next == os_pct {
            0
        } else {
            next
        }
    }

    /// Reconciles the persisted `autostart` field with the authoritative OS startup
    /// registration state (e.g. Windows `HKCU\...\Run`). Returns `true` if `self.autostart`
    /// differed and was updated.
    pub fn reconcile_autostart(&mut self, os_enabled: bool) -> bool {
        if self.autostart != os_enabled {
            self.autostart = os_enabled;
            true
        } else {
            false
        }
    }
}

/// Maximum number of concurrently enabled `FocusGroup` entries mapped into `u32` bitmasks.
pub const MAX_ENABLED_FOCUS_GROUPS: usize = 32;

/// Zero-copy borrowed view over the 8 selector axes shared by `MatchRule` and `RuleSelector`.
#[derive(Debug, Clone, Copy)]
pub struct SelectorRef<'a> {
    pub match_app: &'a [String],
    pub match_domain: &'a [String],
    pub match_title_contains: &'a [String],
    pub match_path: &'a [String],
    pub exclude_app: &'a [String],
    pub exclude_domain: &'a [String],
    pub exclude_title_contains: &'a [String],
    pub exclude_path: &'a [String],
}

impl<'a> SelectorRef<'a> {
    #[inline]
    pub fn has_positive_clause(self) -> bool {
        !self.match_app.is_empty()
            || !self.match_domain.is_empty()
            || !self.match_title_contains.is_empty()
            || !self.match_path.is_empty()
    }

    #[inline]
    pub fn positive_axis_count(self) -> u8 {
        u8::from(!self.match_app.is_empty())
            + u8::from(!self.match_domain.is_empty())
            + u8::from(!self.match_title_contains.is_empty())
            + u8::from(!self.match_path.is_empty())
    }

    #[inline]
    pub fn has_any_exclusion(self) -> bool {
        !self.exclude_app.is_empty()
            || !self.exclude_domain.is_empty()
            || !self.exclude_title_contains.is_empty()
            || !self.exclude_path.is_empty()
    }

    #[inline]
    pub fn has_path_clause(self) -> bool {
        !self.match_path.is_empty() || !self.exclude_path.is_empty()
    }
}

/// Shared 8-axis selector primitive used by `FocusGroup` members and rule draft parsing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleSelector {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_app: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_domain: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_title_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_app: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_domain: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_title_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_path: Vec<String>,
}

impl RuleSelector {
    #[inline]
    pub fn as_selector_ref(&self) -> SelectorRef<'_> {
        SelectorRef {
            match_app: &self.match_app,
            match_domain: &self.match_domain,
            match_title_contains: &self.match_title_contains,
            match_path: &self.match_path,
            exclude_app: &self.exclude_app,
            exclude_domain: &self.exclude_domain,
            exclude_title_contains: &self.exclude_title_contains,
            exclude_path: &self.exclude_path,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        !self.as_selector_ref().has_positive_clause() && !self.as_selector_ref().has_any_exclusion()
    }

    #[inline]
    pub fn has_positive_clause(&self) -> bool {
        self.as_selector_ref().has_positive_clause()
    }

    #[inline]
    pub fn has_path_clause(&self) -> bool {
        self.as_selector_ref().has_path_clause()
    }
}

/// Flat cross-tool continuity group (`rules.json`): specifies which non-distracting tools
/// form one uninterrupted workflow without mutating categories, distraction flags, or projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FocusGroup {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub members: Vec<RuleSelector>,
}

impl<'de> Deserialize<'de> for FocusGroup {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct FocusGroupWire {
            id: String,
            name: String,
            #[serde(default = "default_true")]
            enabled: bool,
            #[serde(default)]
            members: Vec<RuleSelector>,
            #[serde(default)]
            anchors: Vec<RuleSelector>,
            #[serde(default)]
            companions: Vec<RuleSelector>,
        }

        let wire = FocusGroupWire::deserialize(deserializer)?;
        let mut members = Vec::with_capacity(
            wire.members.len() + wire.anchors.len() + wire.companions.len(),
        );
        for sel in wire
            .members
            .into_iter()
            .chain(wire.anchors)
            .chain(wire.companions)
        {
            if !sel.is_empty() && !members.contains(&sel) {
                members.push(sel);
            }
        }
        Ok(Self {
            id: wire.id,
            name: wire.name,
            enabled: wire.enabled,
            members,
        })
    }
}

impl FocusGroup {
    #[inline]
    pub fn has_path_clause(&self) -> bool {
        self.members.iter().any(RuleSelector::has_path_clause)
    }

    #[inline]
    pub fn member_count(&self) -> usize {
        self.members.len()
    }
}

/// Priority rule definition (`<data_dir>/rules.json`) supporting exact/glob matching,
/// component-wise directory/path matching, linear-time `re:...` regular expressions,
/// and optional `exclude_*` negation clauses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchRule {
    pub id: String,
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub match_app: Vec<String>,
    #[serde(default)]
    pub match_domain: Vec<String>,
    #[serde(default)]
    pub match_title_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_app: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_domain: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_title_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_path: Vec<String>,
    pub assign_category: Category,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assign_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_distraction: Option<bool>,
}

impl Default for MatchRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            priority: 1000,
            enabled: true,
            builtin: false,
            match_app: Vec::new(),
            match_domain: Vec::new(),
            match_title_contains: Vec::new(),
            match_path: Vec::new(),
            exclude_app: Vec::new(),
            exclude_domain: Vec::new(),
            exclude_title_contains: Vec::new(),
            exclude_path: Vec::new(),
            assign_category: Category::Uncategorized,
            category_id: None,
            assign_project: None,
            mark_distraction: None,
        }
    }
}

impl MatchRule {
    #[inline]
    pub fn as_selector_ref(&self) -> SelectorRef<'_> {
        SelectorRef {
            match_app: &self.match_app,
            match_domain: &self.match_domain,
            match_title_contains: &self.match_title_contains,
            match_path: &self.match_path,
            exclude_app: &self.exclude_app,
            exclude_domain: &self.exclude_domain,
            exclude_title_contains: &self.exclude_title_contains,
            exclude_path: &self.exclude_path,
        }
    }

    #[inline]
    pub fn has_path_clause(&self) -> bool {
        self.as_selector_ref().has_path_clause()
    }

    #[inline]
    pub fn has_any_exclusion(&self) -> bool {
        self.as_selector_ref().has_any_exclusion()
    }
}

impl From<&MatchRule> for RuleSelector {
    fn from(rule: &MatchRule) -> Self {
        Self {
            match_app: rule.match_app.clone(),
            match_domain: rule.match_domain.clone(),
            match_title_contains: rule.match_title_contains.clone(),
            match_path: rule.match_path.clone(),
            exclude_app: rule.exclude_app.clone(),
            exclude_domain: rule.exclude_domain.clone(),
            exclude_title_contains: rule.exclude_title_contains.clone(),
            exclude_path: rule.exclude_path.clone(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Project metadata & privacy sensitivity (`rules.json` / View 3A).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub name: String,
    pub category: Category,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_id: Option<String>,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// Full rule & project mapping file (`<data_dir>/rules.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RulesConfig {
    pub v: u8,
    #[serde(default)]
    pub categories: Vec<CategoryDef>,
    pub rules: Vec<MatchRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus_groups: Vec<FocusGroup>,
    pub projects: Vec<ProjectMeta>,
    pub project_aliases: BTreeMap<String, Vec<String>>,
    pub ignore_apps: Vec<String>,
}

impl Default for RulesConfig {
    fn default() -> Self {
        Self {
            v: 1,
            categories: Vec::new(),
            rules: Vec::new(),
            focus_groups: Vec::new(),
            projects: Vec::new(),
            project_aliases: BTreeMap::new(),
            ignore_apps: vec![
                "LockApp.exe".into(),
                "SearchHost.exe".into(),
                "ShellExperienceHost.exe".into(),
                "StartMenuExperienceHost.exe".into(),
                "ScreenClippingHost.exe".into(),
                "daydial.exe".into(),
                "trace.exe".into(),
            ],
        }
    }
}

impl RulesConfig {
    /// True if any rule or enabled focus group references `match_path` or `exclude_path`.
    pub fn has_path_selectors(&self) -> bool {
        self.rules.iter().any(MatchRule::has_path_clause)
            || self
                .focus_groups
                .iter()
                .filter(|g| g.enabled)
                .take(MAX_ENABLED_FOCUS_GROUPS)
                .any(FocusGroup::has_path_clause)
    }

    pub fn enabled_focus_group_count(&self) -> usize {
        self.focus_groups.iter().filter(|g| g.enabled).count()
    }
}

// ============================================================================
// Analytics, Cache & Dashboard View Models
// ============================================================================

/// Contiguous uninterrupted deep-focus span (`>= deep_focus_min_secs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeepFocusBlock {
    pub start_ts: i64,
    pub end_ts: i64,
    pub start_sod: u32, // seconds since local midnight [0..86400]
    pub end_sod: u32,
    pub focus_secs: u32,
    pub total_span_secs: u32,
    pub primary_project: Option<String>,
    pub primary_category: Category,
    pub interruption_count: u16,
}

/// Renderable block along View 1's Full-Day Precision Timeline Ribbon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineBlock {
    pub start_sod: u32,
    pub end_sod: u32,
    #[serde(default)]
    pub start_unix: i64,
    #[serde(default)]
    pub end_unix: i64,
    pub duration_secs: u32,
    pub category: Category,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_id: Option<String>,
    pub state: SegmentState,
    pub app_name: String,
    pub app_exe: String,
    pub project: Option<String>,
    pub domain: Option<String>,
    pub title_sample: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_manual: bool,
    pub is_deep_focus: bool,
    pub is_distraction: bool,
    pub switches_inside: u16,
}

/// Individual tick on View 1's Seismograph Switch Strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchTick {
    pub sod: u32,
    pub is_distraction: bool,
}

/// Cross-app aggregated project row for View 1 left card & View 3A.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectBreakdown {
    pub name: String,
    pub category: Category,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_id: Option<String>,
    pub total_secs: u32,
    pub deep_secs: u32,
    pub share_pct: u8,
    pub switches: u32,
    pub sources: Vec<String>, // e.g. ["VS Code", "终端", "GitHub"]
    pub sensitive: bool,
}

/// App & activity row for View 1 right card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppBreakdown {
    pub app_exe: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub category: Category,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_id: Option<String>,
    pub total_secs: u32,
    pub avg_span_secs: u32,
    pub switches: u32,
    pub is_distraction: bool,
    pub is_passive_media: bool,
    /// Project -> (counted seconds, switches into this app).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_usage: BTreeMap<String, (u32, u32)>,
    pub top_hint: String, // top title/domain/file hint (hidden in Privacy Mode)
    pub project: Option<String>,
}

impl AppBreakdown {
    pub fn usage(&self, project: Option<&str>) -> (u32, u32) {
        match project {
            Some(name) => self.project_usage.get(name).copied().unwrap_or_default(),
            None => (self.total_secs, self.switches),
        }
    }
}

/// Reason why a day's closest focus stretch fell short of qualifying as a `DeepFocusBlock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusFailure {
    /// Stretch ended without reaching `deep_focus_min_secs` (`in_progress_at_tail` is true when it is the latest active activity).
    BelowMinimum {
        in_progress_at_tail: bool,
    },
    /// Stretch met `deep_focus_min_secs`, but overall focus density fell below `85%`.
    LowDensity {
        density_pct: u8,
    },
    /// Stretch met `deep_focus_min_secs`, but core/anchor focus share fell below `50%`.
    InsufficientCore {
        core_secs: u32,
    },
    /// Stretch was cut short because away/lock or an active non-focus detour exceeded grace.
    GraceExpired {
        is_away: bool,
        at_sod: u32,
        break_secs: u32,
        breaker_app_name: Option<String>,
        breaker_domain: Option<String>,
    },
}

/// Derived diagnostic for View 1 (`Today`) when `deep_focus_secs == 0`, computed directly by
/// `daydial_core::continuity` (eliminating UI-side process/domain substring heuristics).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearDeepStretch {
    pub start_sod: u32,
    pub end_sod: u32,
    pub focus_secs: u32,
    pub core_secs: u32,
    pub span_secs: u32,
    pub failure: FocusFailure,
}

/// Complete single-day diagnostic summary (`View 1: Today`, CLI `today`, daily report).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DaySummary {
    pub date: String, // YYYY-MM-DD
    pub active_secs: u32,
    pub prev_day_delta_secs: Option<i32>,
    pub focus_work_secs: u32,
    pub deep_focus_secs: u32,
    pub away_secs: u32,
    pub passive_media_secs: u32,
    pub meeting_secs: u32,
    pub distraction_secs: u32,
    pub longest_deep: Option<DeepFocusBlock>,
    pub deep_blocks: Vec<DeepFocusBlock>,
    pub context_switches: u32,
    pub focus_interruptions: u32,
    pub intra_project_hops: u32,
    pub avg_focus_span_secs: u32,
    pub focus_score: u8,
    pub score_deep_share_pts: u8,
    pub score_span_pts: u8,
    pub score_calm_pts: u8,
    pub category_secs: BTreeMap<Category, u32>,
    #[serde(default)]
    pub category_id_secs: BTreeMap<String, u32>,
    pub timeline: Vec<TimelineBlock>,
    pub switch_ticks: Vec<SwitchTick>,
    pub projects: Vec<ProjectBreakdown>,
    pub apps: Vec<AppBreakdown>,
    pub hourly_active_secs: [u32; 24],
    pub hourly_deep_secs: [u32; 24],
    pub hourly_switches: [u16; 24],
    #[serde(default)]
    pub focus_sessions: FocusSessionSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_day_deep_secs: Option<u32>,
    #[serde(skip)]
    pub near_deep_diagnostic: Option<NearDeepStretch>,
}

/// Cached per-day breakdown fields required by `compute_period_summary` (`Week`/`Month`)
/// so warm dashboard loads perform zero past-day JSONL parses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DailyPeriodCache {
    pub away_secs: u32,
    pub focus_interruptions: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest_deep: Option<DeepFocusBlock>,
    #[serde(default)]
    pub projects: Vec<ProjectBreakdown>,
    #[serde(default)]
    pub apps: Vec<AppBreakdown>,
}

/// Compact per-day persisted cache row (`cache/daily_summaries.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DailyCacheEntry {
    pub file_len: u64,
    pub mtime_secs: i64,
    pub active_secs: u32,
    pub focus_work_secs: u32,
    pub deep_focus_secs: u32,
    pub passive_media_secs: u32,
    pub meeting_secs: u32,
    pub distraction_secs: u32,
    pub longest_deep_secs: u32,
    pub longest_deep_start_sod: u32,
    pub longest_deep_end_sod: u32,
    pub context_switches: u32,
    pub avg_focus_span_secs: u32,
    pub focus_score: u8,
    pub hourly_active_secs: [u32; 24],
    pub hourly_deep_secs: [u32; 24],
    pub category_secs: BTreeMap<Category, u32>,
    pub top_projects: Vec<(String, u32)>,
    /// Compact 24-bucket dominant category silhouette for View 2 Day Spotlight mini ribbon.
    #[serde(default)]
    pub mini_ribbon: Vec<(u32, u32, Category)>,
    /// Optional cached period-rollup breakdown (projects/apps/longest_deep/away/interruptions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_detail: Option<DailyPeriodCache>,
}

/// Full daily summary cache file (`cache/daily_summaries.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DailyCache {
    pub v: u8,
    pub rules_hash: String,
    pub days: BTreeMap<String, DailyCacheEntry>,
}

/// One day cell inside View 2's 20-week (140-day) Focus Intensity Heatmap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeatmapDay {
    pub date: String,
    pub weekday_mon0: u8, // 0 = Mon .. 6 = Sun
    pub active_secs: u32,
    pub deep_focus_secs: u32,
    pub longest_deep_secs: u32,
    pub longest_deep_start_sod: u32,
    pub longest_deep_end_sod: u32,
    pub context_switches: u32,
    pub focus_score: u8,
    pub intensity_level: u8, // 0..=4
    pub top_projects: Vec<(String, u32)>,
    pub mini_ribbon: Vec<(u32, u32, Category)>,
}

/// Average hourly focus distribution bucket (`0..24`) for View 2 Chronotype chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ChronotypeHour {
    pub hour: u8,
    pub avg_active_mins: u16,
    pub avg_deep_mins: u16,
    pub avg_switches_x10: u16, // fixed-point tenths (e.g. 21 = 2.1 switches)
}

/// One ISO-week stacked column in View 2's 8-week Deep vs Fragmentation chart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklyTrendPoint {
    pub iso_week_label: String, // e.g. "W48"
    pub date_range: String,     // e.g. "11/23–11/29"
    pub deep_secs: u32,
    pub normal_secs: u32,
    pub distraction_secs: u32,
    pub focus_score: u8,
    pub delta_score: Option<i8>,
}

/// Complete 20-week Rhythm & Chronotype rollup (`View 2: Rhythm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RhythmSummary {
    pub anchor_date: String,
    pub start_date: String,
    pub current_streak_days: u32,
    pub longest_streak_days: u32,
    pub personal_best: Option<HeatmapDay>,
    pub golden_window_start_hour: u8,
    pub golden_window_end_hour: u8,
    pub golden_window_focus_pct: u8,
    pub total_active_secs: u32,
    pub total_deep_secs: u32,
    pub avg_daily_active_secs: u32,
    pub heatmap: Vec<HeatmapDay>,
    pub chronotype: [ChronotypeHour; 24],
    pub weekly_trends: Vec<WeeklyTrendPoint>,
}

impl RhythmSummary {
    /// Calendar week through the heatmap anchor for callers without a full period.
    pub fn week_to_date(&self) -> &[HeatmapDay] {
        let count = self.heatmap.last().map_or(0, |d| usize::from(d.weekday_mon0.min(6)) + 1);
        &self.heatmap[self.heatmap.len().saturating_sub(count)..]
    }
}

impl Default for RhythmSummary {
    fn default() -> Self {
        Self {
            anchor_date: String::new(),
            start_date: String::new(),
            current_streak_days: 0,
            longest_streak_days: 0,
            personal_best: None,
            golden_window_start_hour: 9,
            golden_window_end_hour: 12,
            golden_window_focus_pct: 0,
            total_active_secs: 0,
            total_deep_secs: 0,
            avg_daily_active_secs: 0,
            heatmap: Vec::new(),
            chronotype: [ChronotypeHour::default(); 24],
            weekly_trends: Vec::new(),
        }
    }
}

/// Scope & verbosity for View 4 Reports & Share Cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReportScope {
    #[default]
    Daily,
    Weekly,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReportVerbosity {
    #[default]
    Compact,
    Detailed,
}

/// Unified render model for BOTH View 4 Direct2D/WIC Share Card AND `card_svg` SVG output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FocusCardData {
    pub scope: ReportScope,
    pub date_label: String, // e.g. "2026-12-01 · 周二"
    pub active_secs: u32,
    pub deep_focus_secs: u32,
    pub deep_pct: u8,
    pub longest_deep_secs: u32,
    pub longest_deep_window: String, // e.g. "10:15–11:42"
    pub focus_score: u8,
    pub context_switches: u32,
    pub privacy_mode: bool,
    /// Number of distinct `sensitive == true` projects automatically masked during export.
    pub sensitive_redacted_count: u16,
    /// True once `Redactor` has already anonymized this card's fields so defensive
    /// renderers never double-map already-redacted aliases while still redacting real
    /// projects whose names happen to look like aliases (e.g. `"Project Alpha"`).
    pub redacted: bool,
    pub timeline_blocks: Vec<TimelineBlock>,
    pub period_bars: Vec<PeriodBar>,
    pub is_custom_range: bool,
    pub deep_blocks: Vec<DeepFocusBlock>,
    pub top_projects: Vec<(String, Category, u32, u8)>, // (display_name, cat, secs, pct)
    /// Parallel `category_id` list matching `top_projects` (for custom category swatch lookup).
    pub top_project_category_ids: Vec<Option<String>>,
    /// Map of `category_id -> color_key` (e.g. `"cat-study" -> "teal"`) for rendering custom colors.
    pub category_colors: BTreeMap<String, String>,
    pub language: LanguageMode,
}

impl FocusCardData {
    pub fn hour_window(&self) -> (u32, u32) {
        self.timeline_blocks.iter()
            .filter(|b| !b.state.is_away() && !b.category.is_idle())
            .fold((8, 20), |(start, end), b| {
                (start.min(b.start_sod / 3600), end.max(b.end_sod.div_ceil(3600).min(24)))
            })
    }

    /// Limit long ranges to readable columns, preserving every day's contribution.
    pub fn activity_columns(&self) -> Vec<(&str, u64, u64)> {
        let group = self.period_bars.len().div_ceil(56).max(1);
        self.period_bars.chunks(group).map(|chunk| {
            let active = chunk.iter().map(|b| u64::from(b.active_secs)).sum();
            let deep = chunk.iter().map(|b| u64::from(b.deep_secs)).sum();
            (chunk[0].date.get(5..).unwrap_or(""), active, deep)
        }).collect()
    }
}

/// Aggregation window for View 1 (`日 | 周 | 月`) and arbitrary custom multi-day rollups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeriodScope {
    #[default]
    Day,
    Week,
    Month,
    Custom,
}

impl PeriodScope {
    pub const ALL: [PeriodScope; 3] = [Self::Day, Self::Week, Self::Month];
    pub const ALL_UI: [PeriodScope; 4] = [Self::Day, Self::Week, Self::Month, Self::Custom];

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Day => "日",
            Self::Week => "周",
            Self::Month => "月",
            Self::Custom => "区间",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Day => "Day",
            Self::Week => "Week",
            Self::Month => "Month",
            Self::Custom => "Range",
        }
    }

    #[inline]
    pub const fn label(self, is_en: bool) -> &'static str {
        if is_en {
            self.label_en()
        } else {
            self.label_zh()
        }
    }
}

/// One daily vertical bar inside a Week or Month aggregated rollup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeriodBar {
    pub date: String,
    pub label: String,
    pub active_secs: u32,
    pub deep_secs: u32,
    pub distraction_secs: u32,
    pub is_today: bool,
}

/// Aggregated multi-day summary (`Week` = calendar Mon–Sun, `Month` = calendar month).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PeriodSummary {
    pub scope: PeriodScope,
    pub start_date: String,
    pub end_date: String,
    pub days_count: u32,
    pub active_days: u32,
    pub active_secs: u32,
    pub deep_focus_secs: u32,
    pub away_secs: u32,
    pub context_switches: u32,
    pub focus_interruptions: u32,
    pub longest_deep_block: Option<DeepFocusBlock>,
    pub longest_deep_date: Option<String>,
    pub daily_bars: Vec<PeriodBar>,
    pub projects: Vec<ProjectBreakdown>,
    pub apps: Vec<AppBreakdown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_period_deep_secs: Option<u32>,
}

/// One daily point in a single-project multi-day dossier (`ProjectDossier`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProjectDossierDay {
    pub date: String,
    pub total_secs: u32,
    pub deep_secs: u32,
}

/// Application share entry in a single-project multi-day dossier (`ProjectDossier`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDossierApp {
    pub app_exe: String,
    pub display_name: String,
    pub total_secs: u32,
    pub share_pct: u8,
}

/// Recent manual segment/offline note attached to a project inside `ProjectDossier`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDossierNote {
    pub date: String,
    pub start_sod: u32,
    pub end_sod: u32,
    pub note: String,
}

/// Multi-day per-project investment dossier (trend, app share, and historical notes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProjectDossier {
    pub project_name: String,
    pub window_days: u32,
    pub start_date: String,
    pub end_date: String,
    pub total_secs: u32,
    pub deep_secs: u32,
    pub active_days: u32,
    pub avg_active_day_secs: u32,
    pub sensitive: bool,
    pub daily_series: Vec<ProjectDossierDay>,
    pub apps: Vec<ProjectDossierApp>,
    pub recent_notes: Vec<ProjectDossierNote>,
}

/// One-line factual daily/weekly review insight for the Today view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReviewInsight {
    pub headline: String,
    pub deep_delta_label: Option<String>,
    pub is_positive: bool,
}

/// Read-only dry-run impact preview before executing a destructive data purge.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PurgePreview {
    pub files: usize,
    pub segments: usize,
    pub total_secs: u32,
}

/// Summary metadata returned after creating a local backup ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BackupStats {
    pub file_count: usize,
    pub total_bytes: u64,
    pub event_days: usize,
    pub annotation_days: usize,
}

/// Single matching historical activity record returned by `storage::search_history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub date: String,
    pub start_unix: i64,
    pub end_unix: i64,
    pub duration_secs: u32,
    pub app: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_manual: bool,
}

/// Master snapshot passed into `daydial-ui::panel` and CLI renderers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DashboardSnapshot {
    pub date: String,
    pub day: DaySummary,
    pub rhythm: RhythmSummary,
    pub rules: RulesConfig,
    pub config: AppConfig,
    pub live: Option<LiveState>,
    pub is_demo: bool,
    pub data_dir_display: String,
    #[serde(default)]
    pub period_week: Option<PeriodSummary>,
    #[serde(default)]
    pub period_month: Option<PeriodSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_custom: Option<PeriodSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_runtime: Option<DaemonRuntimeState>,
    #[serde(default)]
    pub app_paths: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub app_path_dict: BTreeMap<PathId, AppPathDictEntry>,
    /// Panel-only read-only local library directories discovered at `--panel` launch (empty in daemon & `P` mode).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_library_dirs: Vec<String>,
}
