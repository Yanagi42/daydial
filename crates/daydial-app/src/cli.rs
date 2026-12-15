//! Zero-clap synchronous CLI parser and formatters (`today`, `summary`, `report`, `status`,
//! `export`, `search`, `purge`, `doctor`) with pipe-aware `AttachConsole(ATTACH_PARENT_PROCESS)`
//! UTF-8 stdout handling.

use std::io::Write as _;
use std::path::PathBuf;

use chrono::{Duration, Local, NaiveDate, TimeZone, Timelike};
use daydial_core::analytics::{
    build_focus_card_data_with_rules_in_lang, build_period_card_in_lang, deep_ratio_pct,
    effective_segments, effective_segments_with_overrides,
};
use daydial_core::backup::create_backup_zip;
use daydial_core::card_svg::render_focus_card_svg;
use daydial_core::demo::{
    build_demo_range_summary, build_demo_rules_config, build_demo_snapshot,
    build_demo_today_segments, default_demo_date, search_demo_history,
};
use daydial_core::merger::local_day_start_unix;
use daydial_core::model::{
    ActivitySegment, Category, DashboardSnapshot, DashboardTab, DayAnnotation, DockAnchor,
    DomainSource, LanguageMode, LiveState, PeriodSummary, ReportScope, ReportVerbosity,
    RulesConfig, ThemeMode,
};
use daydial_core::privacy::Redactor;
use daydial_core::report::{
    export_day_json, export_period_json, export_segments_csv_with_rules, format_duration,
    generate_range_markdown_report, generate_snapshot_report, ReportStyle,
};
use daydial_core::rules::{resolve_category, RuleEngine};
use daydial_core::storage::{
    purge_app, purge_before_date, purge_date, search_history_in_range, DataDir,
    DataStore,
};
use daydial_ui::platform::{copy_text_to_clipboard, is_autostart_enabled, is_packaged_msix};

use crate::ipc::{
    is_daemon_running, is_panel_running, notify_daemon_data_purged, notify_daemon_rules_changed,
    notify_panel_data_updated,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportFormat {
    Json,
    Csv,
    Markdown,
    Svg,
    Png,
}

impl ExportFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "json" => Some(Self::Json),
            "csv" => Some(Self::Csv),
            "md" | "markdown" => Some(Self::Markdown),
            "svg" => Some(Self::Svg),
            "png" => Some(Self::Png),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Today,
    Summary { days: u32 },
    Report {
        scope: ReportScope,
        verbosity: ReportVerbosity,
        copy: bool,
        out: Option<PathBuf>,
    },
    Status,
    Export {
        format: ExportFormat,
        scope: ReportScope,
        out: Option<PathBuf>,
    },
    Search {
        query: String,
        days: u32,
    },
    Purge {
        app: Option<String>,
        date: Option<NaiveDate>,
        before_days: Option<u32>,
    },
    Log {
        title: String,
        from_hhmm: Option<String>,
        to_hhmm: Option<String>,
        mins: Option<u32>,
        category: Option<String>,
        project: Option<String>,
        note: Option<String>,
    },
    Annotate {
        from_hhmm: Option<String>,
        to_hhmm: Option<String>,
        category: Option<String>,
        project: Option<String>,
        note: Option<String>,
    },
    Backup {
        out: Option<PathBuf>,
    },
    Doctor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunMode {
    Daemon,
    Panel,
    Cli(CliCommand),
    SelfTest,
    SelfTestPanel,
    Capture,
    Help,
    Version,
}

#[derive(Debug, Clone)]
pub struct AppOptions {
    pub mode: RunMode,
    pub popover: bool,
    pub tab: DashboardTab,
    pub date: Option<NaiveDate>,
    pub since: Option<NaiveDate>,
    pub until: Option<NaiveDate>,
    pub lang: Option<LanguageMode>,
    pub offline_log: bool,
    pub offline_span: Option<(i64, i64)>,
    pub demo: bool,
    pub theme: Option<ThemeMode>,
    pub privacy: Option<bool>,
    pub dock: Option<DockAnchor>,
    pub top_auto_hide: Option<bool>,
    pub tray_hover: Option<bool>,
    pub compact_capsule: Option<bool>,
    pub show_capsule: Option<bool>,
    pub silent: bool,
    pub portable: bool,
    pub data_dir: Option<PathBuf>,
    pub capture_dir: Option<PathBuf>,
    pub capture_scale: f32,
    pub allow_multiple: bool,
    pub self_test_quick: bool,
    pub json: bool,
    pub no_ui: bool,
    pub invalid_argument: bool,
    pub purge_before: Option<NaiveDate>,
    pub confirm: bool,
    pub dry_run: bool,
}

impl Default for AppOptions {
    fn default() -> Self {
        Self {
            mode: RunMode::Daemon,
            popover: false,
            tab: DashboardTab::Today,
            date: None,
            since: None,
            until: None,
            lang: None,
            offline_log: false,
            offline_span: None,
            demo: false,
            theme: None,
            privacy: None,
            dock: None,
            top_auto_hide: None,
            tray_hover: None,
            compact_capsule: None,
            show_capsule: None,
            silent: false,
            portable: false,
            data_dir: None,
            capture_dir: None,
            capture_scale: 1.5,
            allow_multiple: false,
            self_test_quick: false,
            json: false,
            no_ui: false,
            invalid_argument: false,
            purge_before: None,
            confirm: false,
            dry_run: false,
        }
    }
}

pub fn parse_args() -> AppOptions {
    parse_args_from(std::env::args().skip(1))
}

pub fn parse_args_from<I, S>(iter: I) -> AppOptions
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut opts = AppOptions::default();
    let mut report_weekly = false;
    let mut report_verbosity = ReportVerbosity::Compact;
    let mut report_copy = false;
    let mut summary_days: u32 = 7;
    let mut days_explicit: Option<u32> = None;
    let mut export_format: Option<ExportFormat> = None;
    let mut export_out: Option<PathBuf> = None;
    let mut search_terms: Vec<String> = Vec::new();
    let mut log_title_terms: Vec<String> = Vec::new();
    let mut purge_app_arg: Option<String> = None;
    let mut purge_before_days: Option<u32> = None;
    let mut from_hhmm: Option<String> = None;
    let mut to_hhmm: Option<String> = None;
    let mut log_mins: Option<u32> = None;
    let mut cat_arg: Option<String> = None;
    let mut project_arg: Option<String> = None;
    let mut note_arg: Option<String> = None;
    let mut offline_from: Option<i64> = None;
    let mut offline_to: Option<i64> = None;
    let mut explicit_subcommand = false;

    let raw: Vec<String> = iter.into_iter().map(Into::into).collect();
    let mut args = raw.iter().cloned().peekable();
    while let Some(arg) = args.next() {
        let (flag, inline) = arg.split_once('=').map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        if matches!(flag, "--date" | "--since" | "--until" | "--before" | "--app" | "--days") {
            let value = inline.map(str::to_owned).or_else(|| {
                args.next_if(|next| !next.starts_with("--"))
            }).unwrap_or_default();
            let v = value.trim();
            let parsed_date = || NaiveDate::parse_from_str(v, "%Y-%m-%d").ok()
                .filter(|_| v.len() == 10);
            let valid = match flag {
                "--days" => v.parse::<u32>().ok().filter(|d| (1..=365).contains(d)).is_some_and(|d| {
                    summary_days = d;
                    days_explicit = Some(d);
                    true
                }),
                "--app" if !v.is_empty() => purge_app_arg.replace(v.to_owned()).is_none(),
                "--before" if purge_before_days.is_none() && opts.purge_before.is_none() => {
                    opts.purge_before = parsed_date();
                    purge_before_days = v.parse().ok().filter(|d| *d > 0 && *d <= 3_650_000);
                    opts.purge_before.is_some() || purge_before_days.is_some()
                }
                "--date" => parsed_date().is_some_and(|d| opts.date.replace(d).is_none()),
                "--since" => parsed_date().is_some_and(|d| opts.since.replace(d).is_none()),
                "--until" => parsed_date().is_some_and(|d| opts.until.replace(d).is_none()),
                _ => false,
            };
            opts.invalid_argument |= !valid;
            continue;
        }
        if let Some(v) = arg.strip_prefix("--tab=") {
            if let Some(t) = DashboardTab::from_cli_str(v) {
                opts.tab = t;
            }
            continue;
        }
        if let Some(v) = arg.strip_prefix("--dock=") {
            opts.dock = DockAnchor::from_cli_str(v);
            continue;
        }
        if let Some(v) = arg.strip_prefix("--lang=") {
            opts.lang = parse_lang_mode(v);
            continue;
        }
        if let Some(v) = arg.strip_prefix("--from=") {
            from_hhmm = Some(v.trim().to_string());
            continue;
        }
        if let Some(v) = arg.strip_prefix("--to=") {
            to_hhmm = Some(v.trim().to_string());
            continue;
        }
        if let Some(v) = arg.strip_prefix("--mins=") {
            if let Ok(m) = v.parse::<u32>() {
                log_mins = Some(m.clamp(1, 1440));
            }
            continue;
        }
        if let Some(v) = arg.strip_prefix("--cat=").or_else(|| arg.strip_prefix("--category=")) {
            if !v.trim().is_empty() {
                cat_arg = Some(v.trim().to_string());
            }
            continue;
        }
        if let Some(v) = arg.strip_prefix("--project=") {
            project_arg = Some(v.trim().to_string());
            continue;
        }
        if let Some(v) = arg.strip_prefix("--note=") {
            note_arg = Some(v.to_string());
            continue;
        }
        if let Some(v) = arg.strip_prefix("--offline-from=") {
            offline_from = v.parse::<i64>().ok();
            continue;
        }
        if let Some(v) = arg.strip_prefix("--offline-to=") {
            offline_to = v.parse::<i64>().ok();
            continue;
        }
        if let Some(v) = arg.strip_prefix("--data-dir=") {
            opts.data_dir = Some(PathBuf::from(v));
            continue;
        }
        if let Some(v) = arg.strip_prefix("--capture=")
            .or_else(|| arg.strip_prefix("--capture-dir="))
        {
            opts.mode = RunMode::Capture;
            opts.capture_dir = Some(PathBuf::from(v));
            continue;
        }
        if let Some(v) = arg.strip_prefix("--format=") {
            export_format = ExportFormat::parse(v);
            continue;
        }
        if let Some(v) = arg.strip_prefix("--out=") {
            export_out = Some(PathBuf::from(v));
            continue;
        }
        if let Some(v) = arg.strip_prefix("--svg=") {
            export_format = Some(ExportFormat::Svg);
            export_out = Some(PathBuf::from(v));
            continue;
        }
        if let Some(v) = arg.strip_prefix("--png=") {
            export_format = Some(ExportFormat::Png);
            export_out = Some(PathBuf::from(v));
            continue;
        }

        match arg.as_str() {
            "-h" | "--help" => {
                opts.mode = RunMode::Help;
                }
            "-V" | "--version" => {
                opts.mode = RunMode::Version;
                }
            "--panel" => {
                opts.mode = RunMode::Panel;
                }
            "--popover" => {
                opts.popover = true;
            }
            "--self-test" => {
                opts.mode = RunMode::SelfTest;
                }
            "--self-test-panel" => {
                opts.mode = RunMode::SelfTestPanel;
                }
            "--self-test-quick" => opts.self_test_quick = true,
            "--capture" | "--capture-dir" => {
                opts.mode = RunMode::Capture;
                    if let Some(dir) = args.next() {
                    opts.capture_dir = Some(PathBuf::from(dir));
                }
            }
            "--scale" => {
                if let Some(v) = args.next() {
                    if let Ok(s) = v.parse::<f32>() {
                        opts.capture_scale = s.clamp(1.0, 3.0);
                    }
                }
            }
            "--demo" => opts.demo = true,
            "--light" => opts.theme = Some(ThemeMode::Paper),
            "--dark" => opts.theme = Some(ThemeMode::Obsidian),
            "--privacy" | "--redact" => opts.privacy = Some(true),
            "--no-privacy" | "--no-redact" => opts.privacy = Some(false),
            "--portable" => opts.portable = true,
            "--allow-multiple" => opts.allow_multiple = true,
            "--json" => {
                opts.json = true;
                export_format = Some(ExportFormat::Json);
                if args.peek().is_some_and(|n| !n.starts_with('-')) {
                    if matches!(opts.mode, RunMode::Cli(CliCommand::Export { .. })) {
                        if let Some(p) = args.next() {
                            export_out = Some(PathBuf::from(p));
                        }
                    }
                }
            }
            "--no-ui" => opts.no_ui = true,
            "--silent" | "--background" | "--autostart" => opts.silent = true,
            "--capsule" => opts.show_capsule = Some(true),
            "--no-capsule" => opts.show_capsule = Some(false),
            "--mini" => opts.compact_capsule = Some(true),
            "--compact" => {
                opts.compact_capsule = Some(true);
                report_verbosity = ReportVerbosity::Compact;
            }
            "--detailed" => report_verbosity = ReportVerbosity::Detailed,
            "--weekly" | "--week" => {
                report_weekly = true;
                summary_days = 7;
            }
            "--daily" => report_weekly = false,
            "--confirm" => opts.confirm = true,
            "--dry-run" => opts.dry_run = true,
            "--copy" => report_copy = true,
            "--top-auto-hide" => opts.top_auto_hide = Some(true),
            "--no-top-auto-hide" => opts.top_auto_hide = Some(false),
            "--tray-hover" => opts.tray_hover = Some(true),
            "--no-tray-hover" => opts.tray_hover = Some(false),
            "--format" => {
                if let Some(v) = args.next() {
                    export_format = ExportFormat::parse(&v);
                }
            }
            "--svg" => {
                export_format = Some(ExportFormat::Svg);
                if args.peek().is_some_and(|n| !n.starts_with('-')) {
                    if let Some(p) = args.next() {
                        export_out = Some(PathBuf::from(p));
                    }
                }
            }
            "--png" => {
                export_format = Some(ExportFormat::Png);
                if args.peek().is_some_and(|n| !n.starts_with('-')) {
                    if let Some(p) = args.next() {
                        export_out = Some(PathBuf::from(p));
                    }
                }
            }
            "--md" => {
                export_format = Some(ExportFormat::Markdown);
                if args.peek().is_some_and(|n| !n.starts_with('-')) {
                    if let Some(p) = args.next() {
                        export_out = Some(PathBuf::from(p));
                    }
                }
            }
            "--csv" => {
                export_format = Some(ExportFormat::Csv);
                if args.peek().is_some_and(|n| !n.starts_with('-')) {
                    if let Some(p) = args.next() {
                        export_out = Some(PathBuf::from(p));
                    }
                }
            }
            "--out" | "-o" => {
                if let Some(p) = args.next() {
                    export_out = Some(PathBuf::from(p));
                }
            }
            "--data-dir" => {
                if let Some(dir) = args.next() {
                    opts.data_dir = Some(PathBuf::from(dir));
                }
            }
            "--tab" => {
                if let Some(t) = args.next() {
                    if let Some(parsed) = DashboardTab::from_cli_str(&t) {
                        opts.tab = parsed;
                    }
                }
            }
            "--dock" => {
                if let Some(d) = args.next() {
                    opts.dock = DockAnchor::from_cli_str(&d);
                }
            }
            "--lang" => {
                if let Some(v) = args.next() {
                    opts.lang = parse_lang_mode(&v);
                }
            }
            "--from" => {
                if let Some(v) = args.next() {
                    from_hhmm = Some(v.trim().to_string());
                }
            }
            "--to" => {
                if let Some(v) = args.next() {
                    to_hhmm = Some(v.trim().to_string());
                }
            }
            "--mins" => {
                if let Some(v) = args.next() {
                    if let Ok(m) = v.parse::<u32>() {
                        log_mins = Some(m.clamp(1, 1440));
                    }
                }
            }
            "--cat" | "--category" => {
                if let Some(v) = args.next() {
                    if !v.trim().is_empty() {
                        cat_arg = Some(v.trim().to_string());
                    }
                }
            }
            "--project" => {
                if let Some(v) = args.next() {
                    project_arg = Some(v.trim().to_string());
                }
            }
            "--note" => {
                if let Some(v) = args.next() {
                    note_arg = Some(v);
                }
            }
            "--offline-log" => opts.offline_log = true,
            "--offline-from" => {
                if let Some(v) = args.next() {
                    offline_from = v.parse::<i64>().ok();
                }
            }
            "--offline-to" => {
                if let Some(v) = args.next() {
                    offline_to = v.parse::<i64>().ok();
                }
            }
            "today" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Today);
                explicit_subcommand = true;
            }
            "summary" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Summary { days: summary_days });
                explicit_subcommand = true;
            }
            "report" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Report {
                    scope: ReportScope::Daily,
                    verbosity: ReportVerbosity::Compact,
                    copy: false,
                    out: None,
                });
                explicit_subcommand = true;
            }
            "status" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Status);
                explicit_subcommand = true;
            }
            "export" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Export {
                    format: ExportFormat::Json,
                    scope: ReportScope::Daily,
                    out: None,
                });
                explicit_subcommand = true;
            }
            "search" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Search {
                    query: String::new(),
                    days: 30,
                });
                explicit_subcommand = true;
            }
            "purge" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Purge {
                    app: None,
                    date: None,
                    before_days: None,
                });
                explicit_subcommand = true;
            }
            "log" | "add" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Log {
                    title: String::new(),
                    from_hhmm: None,
                    to_hhmm: None,
                    mins: None,
                    category: None,
                    project: None,
                    note: None,
                });
                explicit_subcommand = true;
            }
            "annotate" | "note" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Annotate {
                    from_hhmm: None,
                    to_hhmm: None,
                    category: None,
                    project: None,
                    note: None,
                });
                explicit_subcommand = true;
            }
            "backup" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Backup { out: None });
                explicit_subcommand = true;
            }
            "doctor" if !explicit_subcommand => {
                opts.mode = RunMode::Cli(CliCommand::Doctor);
                explicit_subcommand = true;
            }
            other => {
                if matches!(opts.mode, RunMode::Cli(CliCommand::Purge { .. })) {
                    opts.invalid_argument = true;
                }
                if !other.starts_with('-') {
                    if matches!(opts.mode, RunMode::Cli(CliCommand::Search { .. })) {
                        search_terms.push(other.to_string());
                    } else if matches!(opts.mode, RunMode::Cli(CliCommand::Log { .. })) {
                        log_title_terms.push(other.to_string());
                    } else if matches!(opts.mode, RunMode::Cli(CliCommand::Backup { .. }))
                        && export_out.is_none()
                    {
                        export_out = Some(PathBuf::from(other));
                    }
                }
            }
        }
    }

    if matches!(opts.mode, RunMode::Cli(CliCommand::Purge { .. })) {
        opts.invalid_argument |= !valid_purge_args(&raw);
    }

    // Apply trailing subcommand modifiers parsed after the subcommand verb.
    match &mut opts.mode {
        RunMode::Cli(CliCommand::Summary { days }) => {
            *days = summary_days;
        }
        RunMode::Cli(CliCommand::Report {
            scope,
            verbosity,
            copy,
            out,
        }) => {
            *scope = if report_weekly {
                ReportScope::Weekly
            } else {
                ReportScope::Daily
            };
            *verbosity = report_verbosity;
            *copy = report_copy;
            *out = export_out;
        }
        RunMode::Cli(CliCommand::Export { format, scope, out }) => {
            if let Some(f) = export_format {
                *format = f;
            }
            *scope = if report_weekly {
                ReportScope::Weekly
            } else {
                ReportScope::Daily
            };
            *out = export_out;
        }
        RunMode::Cli(CliCommand::Search { query, days }) => {
            *query = search_terms.join(" ");
            *days = days_explicit.unwrap_or(30);
        }
        RunMode::Cli(CliCommand::Purge {
            app,
            date,
            before_days,
        }) => {
            *app = purge_app_arg;
            *date = opts.date;
            *before_days = purge_before_days;
        }
        RunMode::Cli(CliCommand::Log {
            title,
            from_hhmm: f,
            to_hhmm: t,
            mins,
            category,
            project,
            note,
        }) => {
            *title = log_title_terms.join(" ");
            *f = from_hhmm;
            *t = to_hhmm;
            *mins = log_mins;
            *category = cat_arg;
            *project = project_arg;
            *note = note_arg;
        }
        RunMode::Cli(CliCommand::Annotate {
            from_hhmm: f,
            to_hhmm: t,
            category,
            project,
            note,
        }) => {
            *f = from_hhmm;
            *t = to_hhmm;
            *category = cat_arg;
            *project = project_arg;
            *note = note_arg;
        }
        RunMode::Cli(CliCommand::Backup { out }) => {
            *out = export_out;
        }
        _ => {}
    }
    if let (Some(s), Some(e)) = (offline_from, offline_to) {
        if e > s {
            opts.offline_span = Some((s, e));
        }
    }

    opts
}

// Reject unrelated flags before destructive actions, including flags consumed
// as values by the general CLI parser (e.g. "--format --dry-run").
fn valid_purge_args(raw: &[String]) -> bool {
    let mut args = raw.iter().map(String::as_str);
    let mut targets = 0;
    let mut dirs = 0;
    while let Some(arg) = args.next() {
        match arg {
            "purge" | "--dry-run" | "--confirm" | "--portable" | "--json"
            | "--privacy" | "--no-privacy" | "--redact" | "--no-redact"
            | "--demo" | "--allow-multiple" => continue,
            _ => {}
        }
        let (flag, value) = arg.split_once('=')
            .map_or_else(|| (arg, args.next().unwrap_or("")), |pair| pair);
        if value.trim().is_empty() || value.starts_with('-') {
            return false;
        }
        match flag {
            "--app" | "--before" | "--date" => targets += 1,
            "--data-dir" => dirs += 1,
            "--lang" if parse_lang_mode(value).is_some() => {}
            _ => return false,
        }
    }
    targets == 1 && dirs <= 1
}

fn parse_lang_mode(s: &str) -> Option<LanguageMode> {
    match s.trim().to_ascii_lowercase().as_str() {
        "zh" | "cn" | "zh-cn" => Some(LanguageMode::Zh),
        "en" | "en-us" => Some(LanguageMode::En),
        "auto" => Some(LanguageMode::Auto),
        _ => None,
    }
}

fn parse_hhmm_sod(s: &str) -> Option<u32> {
    let t = s.trim();
    let (hh, mm) = t.split_once(':')?;
    let h: u32 = hh.parse().ok()?;
    let m: u32 = mm.parse().ok()?;
    if h == 24 && m == 0 {
        return Some(86_400);
    }
    if h < 24 && m < 60 {
        Some(h * 3600 + m * 60)
    } else {
        None
    }
}

fn cli_anchor(opts: &AppOptions) -> NaiveDate {
    opts.date.unwrap_or_else(|| {
        if opts.demo { default_demo_date() } else { Local::now().date_naive() }
    })
}

fn resolve_cli_range(opts: &AppOptions) -> Option<(NaiveDate, NaiveDate)> {
    if opts.since.is_none() && opts.until.is_none() {
        return None;
    }
    let default_end = cli_anchor(opts);
    let until = opts.until.unwrap_or(default_end);
    let since = opts.since.unwrap_or_else(|| until - Duration::days(6));
    Some(if since <= until { (since, until) } else { (until, since) })
}

fn load_cli_range_summary(
    opts: &AppOptions,
    since: NaiveDate,
    until: NaiveDate,
) -> (PeriodSummary, bool, LanguageMode, RulesConfig) {
    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir);
    let cfg = store.load_config();
    let privacy = opts.privacy.unwrap_or(cfg.privacy_mode);
    let lang = opts.lang.unwrap_or(cfg.language);
    if opts.demo {
        let rules = build_demo_rules_config();
        let period = build_demo_range_summary(since, until, &rules);
        return (period, privacy, lang, rules);
    }
    let rules = store.load_rules();
    let engine = store.build_rule_engine(rules.clone());
    let period = store.load_range_summary(since, until, &engine, &cfg.collector);
    (period, privacy, lang, rules)
}

fn resolve_cli_category(rules: &RulesConfig, raw: &str) -> (Category, String) {
    let needle = raw.trim().to_ascii_lowercase();
    if let Some(def) = rules.categories.iter().find(|c| {
        c.id.eq_ignore_ascii_case(&needle)
            || c.name.eq_ignore_ascii_case(raw.trim())
            || c.short_name.eq_ignore_ascii_case(raw.trim())
    }) {
        let cat = Category::from_builtin_id(&def.id).unwrap_or(Category::Uncategorized);
        return (cat, def.id.clone());
    }
    let builtin = match needle.as_str() {
        "eng" | "code" | "dev" | "engineering" => Category::Engineering,
        "design" | "writing" | "docs" | "design_writing" => Category::DesignWriting,
        "research" | "web" | "study" | "reading" | "research_web" => Category::ResearchWeb,
        "chat" | "comms" | "call" | "comms_chat" => Category::CommsChat,
        "media" | "meeting" | "offline" | "media_meeting" => Category::MediaMeeting,
        "deep" | "focus" | "deep_focus" => Category::DeepFocus,
        _ => Category::Uncategorized,
    };
    (builtin, builtin.builtin_id().to_string())
}

/// Attaches to the parent console ONLY when stdout is not already redirected to a pipe/file,
/// ensuring both interactive PowerShell/cmd output and redirected pipes work cleanly.
pub fn attach_console_if_needed() {
    use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetConsoleOutputCP, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let redirected = GetStdHandle(STD_OUTPUT_HANDLE)
            .ok()
            .is_some_and(|h| !h.is_invalid() && GetFileType(h) != FILE_TYPE_UNKNOWN);
        if !redirected && AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
            let _ = SetConsoleOutputCP(65001);
        }
    }
}

pub fn fmt_duration(secs: u32) -> String {
    format_duration(secs)
}

pub fn fmt_sod_hhmm(sod: u32) -> String {
    let clamped = sod.min(86_399);
    format!("{:02}:{:02}", clamped / 3600, (clamped % 3600) / 60)
}

fn render_hourly_sparkline(hourly_active: &[u32; 24], hourly_deep: &[u32; 24]) -> String {
    const BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut s = String::with_capacity(64);
    for h in 0..24 {
        let secs = hourly_deep[h].max(hourly_active[h]);
        let idx = ((secs as f32 / 3600.0).clamp(0.0, 1.0) * 8.0).round() as usize;
        s.push(BLOCKS[idx.min(8)]);
    }
    s
}

fn load_cli_snapshot(opts: &AppOptions, include_rhythm: bool) -> (DashboardSnapshot, DataStore) {
    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir);
    let cfg = store.load_config();
    let theme = opts.theme.unwrap_or(cfg.theme);
    let privacy = opts.privacy.unwrap_or(cfg.privacy_mode);
    if opts.demo {
        let anchor = opts.date.unwrap_or_else(default_demo_date);
        return (build_demo_snapshot(anchor, theme, privacy), store);
    }
    let date = opts.date.unwrap_or_else(|| Local::now().date_naive());
    let mut snap = store.load_dashboard_snapshot(date, include_rhythm);
    if snap.live.as_ref().is_some_and(|lv| lv.date != snap.date) {
        snap.live = None;
    }
    snap.config.theme = theme;
    snap.config.privacy_mode = privacy;
    (snap, store)
}

fn print_help() {
    println!(
        "DayDial v{} — Windows 原生 Rust 极轻自动时间与专注计时器\n\
\n\
用法:\n\
  daydial.exe [选项]                   启动无感托盘后台记录并打开仪表盘（--silent 静默启动）\n\
  daydial.exe --panel [选项]           打开 Direct2D 四视图仪表盘（关闭即释放 100% 内存）\n\
  daydial.exe --demo                   直接打开带 20 周演示数据的仪表盘（零写入）\n\
  daydial.exe <子命令> [选项]          纯本地快速终端查询与导出（零界面，<40 ms）\n\
\n\
子命令:\n\
  today       查看今日活跃时长、深度专注占比、最长连续与项目/应用排行\n\
  summary     查看近 N 天或任意日期区间汇总（--days N | --since YYYY-MM-DD --until YYYY-MM-DD）\n\
  report      生成 Markdown 日报/周报/区间复盘（--weekly | --since/--until --lang zh|en --copy）\n\
  status      检查后台守护进程运行状态、当前连续专注与本地数据目录\n\
  export      导出 JSON / CSV / Markdown / 矢量 SVG / 高清 PNG 专注分享卡（支持 --since/--until）\n\
              例: daydial export --svg focus.svg --dark --privacy --demo\n\
  search      本地全文检索历史活动与备注（search <关键词> [--days 30 | --since/--until] [--privacy]）\n\
  log         追加离线活动补录（log <标题> --from 14:00 --to 14:45 [--cat media_meeting] [--project P]）\n\
  annotate    非破坏性覆写单段分类或添加备注（annotate --from 10:00 --to 10:30 --cat ... --note ...）\n\
  purge       预览清理（--app <exe> | --date YYYY-MM-DD | --before 天数或日期），加 --confirm 执行\n\
  backup      一键打包备份本地数据与配置为标准 ZIP（backup [--out <path.zip>]）\n\
  doctor      只读健康诊断（可执行体积、数据目录、守护状态、采集开关与零联网隔离）\n\
\n\
常用选项:\n\
  --demo                               使用内置确定性 20 周演示数据（绝不修改真实数据）\n\
  --silent, --background               仅静默启动系统托盘后台记录，不自动弹出仪表盘\n\
  --capsule / --no-capsule             强制显示或隐藏常驻桌面浮条（默认仅按需浮现）\n\
  --privacy, --redact                  开启零泄露脱敏模式（同步覆盖输出与导出）\n\
  --light / --dark                     浅色纸感 (Paper) / 深色工作室 (Obsidian) 主题\n\
  --tab <today|rhythm|projects|share>  打开面板时直达指定视图\n\
  --date <YYYY-MM-DD>                  查看或导出指定日期\n\
  --since / --until <YYYY-MM-DD>       任意起止日期区间汇总/报告/导出/检索\n\
  --lang <zh|en|auto>                  指定报告输出语言（默认随配置）\n\
  --dock <top-center|top-right|top-left|bottom-right|bottom-left>\n\
  --top-auto-hide / --tray-hover / --mini\n\
  --portable / --data-dir <目录>       便携目录或自定义本地数据目录\n\
  --json                               以机器可读 JSON 格式输出\n\
  --self-test --allow-multiple         运行双进程内存/DLL 隔离/延迟自检\n\
  --capture <目录> --demo              无头离屏 WIC+D2D 渲染全组视觉验测图\n\
  -h, --help / -V, --version           显示帮助或版本号",
        env!("CARGO_PKG_VERSION")
    );
}

pub fn run_cli(opts: &AppOptions) -> i32 {
    attach_console_if_needed();
    if opts.invalid_argument {
        eprintln!("daydial: invalid or duplicate argument. Use YYYY-MM-DD or --days 1..365.");
        return 2;
    }
    let code = match &opts.mode {
        RunMode::Version => {
            println!("daydial {}", env!("CARGO_PKG_VERSION"));
            0
        }
        RunMode::Help => {
            print_help();
            0
        }
        RunMode::Cli(CliCommand::Today) => run_today(opts),
        RunMode::Cli(CliCommand::Summary { days }) => run_summary(opts, *days),
        RunMode::Cli(CliCommand::Report {
            scope,
            verbosity,
            copy,
            out,
        }) => run_report(opts, *scope, *verbosity, *copy, out.as_ref()),
        RunMode::Cli(CliCommand::Status) => run_status(opts),
        RunMode::Cli(CliCommand::Export { format, scope, out }) => {
            run_export(opts, format.clone(), *scope, out.as_ref())
        }
        RunMode::Cli(CliCommand::Search { query, days }) => run_search(opts, query, *days),
        RunMode::Cli(CliCommand::Purge {
            app,
            date,
            before_days,
        }) => run_purge(opts, app.as_deref(), *date, *before_days),
        RunMode::Cli(CliCommand::Log {
            title,
            from_hhmm,
            to_hhmm,
            mins,
            category,
            project,
            note,
        }) => run_log(
            opts,
            title,
            from_hhmm.as_deref(),
            to_hhmm.as_deref(),
            *mins,
            category.as_deref(),
            project.as_deref(),
            note.as_deref(),
        ),
        RunMode::Cli(CliCommand::Annotate {
            from_hhmm,
            to_hhmm,
            category,
            project,
            note,
        }) => run_annotate(
            opts,
            from_hhmm.as_deref(),
            to_hhmm.as_deref(),
            category.as_deref(),
            project.as_deref(),
            note.as_deref(),
        ),
        RunMode::Cli(CliCommand::Backup { out }) => run_backup(opts, out.as_ref()),
        RunMode::Cli(CliCommand::Doctor) => run_doctor(opts),
        _ => 0,
    };
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    code
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecentDomainInfo {
    domain: String,
    source: DomainSource,
    is_live: bool,
}

fn find_recent_domain(
    live: Option<&LiveState>,
    segments: &[ActivitySegment],
) -> Option<RecentDomainInfo> {
    if let Some(seg) = live.and_then(|l| l.current_segment.as_ref()) {
        if let Some(dom) = seg.dom.as_deref().filter(|d| !d.trim().is_empty()) {
            if seg.src == Some(DomainSource::Uia) {
                return Some(RecentDomainInfo {
                    domain: dom.to_string(),
                    source: DomainSource::Uia,
                    is_live: true,
                });
            }
        }
    }
    for seg in segments.iter().rev() {
        if let Some(dom) = seg.dom.as_deref().filter(|d| !d.trim().is_empty()) {
            if seg.src == Some(DomainSource::Uia) {
                return Some(RecentDomainInfo {
                    domain: dom.to_string(),
                    source: DomainSource::Uia,
                    is_live: false,
                });
            }
        }
    }
    if let Some(seg) = live.and_then(|l| l.current_segment.as_ref()) {
        if let Some(dom) = seg.dom.as_deref().filter(|d| !d.trim().is_empty()) {
            return Some(RecentDomainInfo {
                domain: dom.to_string(),
                source: seg.src.unwrap_or(DomainSource::Title),
                is_live: true,
            });
        }
    }
    for seg in segments.iter().rev() {
        if let Some(dom) = seg.dom.as_deref().filter(|d| !d.trim().is_empty()) {
            return Some(RecentDomainInfo {
                domain: dom.to_string(),
                source: seg.src.unwrap_or(DomainSource::Title),
                is_live: false,
            });
        }
    }
    None
}

fn format_domain_line(info: &RecentDomainInfo, redactor: &mut Redactor) -> String {
    let dom = redactor.domain(&info.domain);
    match (info.source, info.is_live) {
        (DomainSource::Uia, true) => format!("地址栏域名 (UIA): {dom}"),
        (DomainSource::Uia, false) => format!("最近地址栏域名 (UIA): {dom}"),
        (DomainSource::Title, true) => format!("站点域名 (标题): {dom}"),
        (DomainSource::Title, false) => format!("最近站点域名 (标题): {dom}"),
    }
}

fn format_today_text(
    snap: &DashboardSnapshot,
    recent_domain: Option<&RecentDomainInfo>,
    redactor: &mut Redactor,
) -> String {
    use std::fmt::Write as _;

    let eff = if redactor.has_active_redaction() {
        redactor.redact_day_summary(&snap.day)
    } else {
        snap.day.clone()
    };
    let d = &eff;
    let privacy = snap.config.privacy_mode;
    let badges = format!(
        "{}{}",
        if snap.is_demo { " [DEMO]" } else { "" },
        if privacy {
            " [PRIVACY]"
        } else if redactor.has_active_redaction() {
            " [SENSITIVE LOCK]"
        } else {
            ""
        }
    );
    let deep_pct = deep_ratio_pct(d.deep_focus_secs, d.active_secs);
    let longest_str = match &d.longest_deep {
        Some(b) => format!(
            "{}–{} · {}",
            fmt_sod_hhmm(b.start_sod),
            fmt_sod_hhmm(b.end_sod),
            fmt_duration(b.focus_secs)
        ),
        None => "—".to_string(),
    };

    let mut out = String::with_capacity(512);
    let _ = writeln!(out, "DAYDIAL · {}{}", d.date, badges);
    let _ = writeln!(
        out,
        "  Active: {:<8} | Deep: {:<8} ({:>2}%) | Longest: {} | Switches: {} (distractions: {})",
        fmt_duration(d.active_secs),
        fmt_duration(d.deep_focus_secs),
        deep_pct,
        longest_str,
        d.context_switches,
        d.focus_interruptions
    );
    if d.focus_sessions.completed_rounds > 0 || d.focus_sessions.aborted_rounds > 0 {
        let early = if d.focus_sessions.aborted_rounds > 0 {
            format!(" ({} stopped early)", d.focus_sessions.aborted_rounds)
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "  Focus Sprints: {} completed{} | Planned: {} | Actual: {} | Distractions: {}",
            d.focus_sessions.completed_rounds,
            early,
            fmt_duration(d.focus_sessions.total_planned_secs),
            fmt_duration(d.focus_sessions.total_actual_secs),
            d.focus_sessions.total_distractions
        );
    }
    let _ = writeln!(
        out,
        "  Hours 00..23: [{}]",
        render_hourly_sparkline(&d.hourly_active_secs, &d.hourly_deep_secs)
    );
    if let Some(info) = recent_domain {
        let _ = writeln!(out, "  {}", format_domain_line(info, redactor));
    }

    let is_en = snap.config.language.is_en();

    if !d.projects.is_empty() {
        let _ = writeln!(out, "\n  Top Projects:");
        for (idx, p) in d.projects.iter().take(5).enumerate() {
            let raw_cat_id = snap
                .day
                .projects
                .get(idx)
                .and_then(|raw| raw.category_id.as_deref())
                .or(p.category_id.as_deref());
            let cat_def = resolve_category(&snap.rules, p.category, raw_cat_id);
            let cat_label = redactor.category_name(&cat_def);
            let _ = writeln!(
                out,
                "    - {:<20} {:>7} ({:>2}%)  deep {:>7}  [{}]",
                p.name,
                fmt_duration(p.total_secs),
                p.share_pct,
                fmt_duration(p.deep_secs),
                cat_label
            );
        }
    }

    if !d.apps.is_empty() {
        let _ = writeln!(out, "\n  Top Apps:");
        for (idx, a) in d.apps.iter().take(6).enumerate() {
            let raw_cat_id = snap
                .day
                .apps
                .get(idx)
                .and_then(|raw| raw.category_id.as_deref())
                .or(a.category_id.as_deref());
            let cat_def = resolve_category(&snap.rules, a.category, raw_cat_id);
            let cat_label = redactor.category_name(&cat_def);
            let tag = if a.is_distraction {
                if a.switches > 0 {
                    if is_en {
                        format!(" [Distraction ×{}]", a.switches)
                    } else {
                        format!(" [分心切入 ×{}]", a.switches)
                    }
                } else if is_en {
                    " [Distraction]".to_string()
                } else {
                    " [分心]".to_string()
                }
            } else if a.is_passive_media {
                if is_en {
                    " [Media/Meeting]".to_string()
                } else {
                    " [影音/会议]".to_string()
                }
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "    - {:<20} {:>7}  {}{}",
                a.display_name,
                fmt_duration(a.total_secs),
                cat_label,
                tag
            );
        }
    }
    out
}

fn resolve_live_with_annotations(
    live: Option<&LiveState>,
    date: NaiveDate,
    anns: &[DayAnnotation],
    engine: &RuleEngine,
) -> Option<LiveState> {
    let mut copy = live?.clone();
    if let Some(seg) = &copy.current_segment {
        let mut eff =
            effective_segments_with_overrides(date, std::slice::from_ref(seg), anns, engine);
        if let Some(first) = eff.pop() {
            copy.current_segment = Some(first);
        }
    }
    Some(copy)
}

fn redact_live_and_segments_for_domain_scan(
    live: Option<&LiveState>,
    segs: &[ActivitySegment],
    engine: &RuleEngine,
    redactor: &mut Redactor,
) -> (Option<LiveState>, Vec<ActivitySegment>) {
    if !redactor.has_active_redaction() {
        return (live.cloned(), segs.to_vec());
    }
    let clean_live = live.map(|l| {
        let mut copy = l.clone();
        if let Some(seg) = &mut copy.current_segment {
            let cls = engine.classify(seg);
            let mut resolved = seg.clone();
            resolved.proj = cls.project;
            *seg = redactor.redact_segment(&resolved, cls.category);
        }
        copy
    });
    let clean_segs = segs
        .iter()
        .map(|seg| {
            let cls = engine.classify(seg);
            let mut resolved = seg.clone();
            resolved.proj = cls.project;
            redactor.redact_segment(&resolved, cls.category)
        })
        .collect();
    (clean_live, clean_segs)
}

fn run_today(opts: &AppOptions) -> i32 {
    let (snap, store) = load_cli_snapshot(opts, false);
    let privacy = snap.config.privacy_mode;
    let lang = opts.lang.unwrap_or(snap.config.language);
    let mut redactor = Redactor::for_export(privacy, lang, &snap.rules);

    if opts.json {
        println!("{}", export_day_json(&snap.day, &mut redactor));
        return 0;
    }

    let date = opts.date.unwrap_or_else(|| {
        if opts.demo {
            default_demo_date()
        } else {
            Local::now().date_naive()
        }
    });
    let engine = if opts.demo {
        RuleEngine::from_config(snap.rules.clone())
    } else {
        store.build_rule_engine(snap.rules.clone())
    };
    let (segs, eff_live) = if opts.demo {
        (build_demo_today_segments(date), snap.live.clone())
    } else {
        let raw = store.read_day_with_live(date, snap.live.as_ref()).unwrap_or_default();
        let anns = store.read_day_annotations(date).unwrap_or_default();
        let eff_segs = effective_segments_with_overrides(date, &raw, &anns, &engine);
        let eff_live = resolve_live_with_annotations(snap.live.as_ref(), date, &anns, &engine);
        (eff_segs, eff_live)
    };
    let (scan_live, scan_segs) =
        redact_live_and_segments_for_domain_scan(eff_live.as_ref(), &segs, &engine, &mut redactor);
    let recent_domain = find_recent_domain(scan_live.as_ref(), &scan_segs);
    let body = format_today_text(&snap, recent_domain.as_ref(), &mut redactor);
    print!("{body}");
    0
}

fn run_summary(opts: &AppOptions, days: u32) -> i32 {
    let (since, until) = resolve_cli_range(opts).unwrap_or_else(|| {
        let end = cli_anchor(opts);
        (end - Duration::days(i64::from(days.max(1) - 1)), end)
    });
    let (period, privacy, lang, rules) = load_cli_range_summary(opts, since, until);
    let mut redactor = Redactor::for_export(privacy, lang, &rules);
    if opts.json {
        println!("{}", export_period_json(&period, &mut redactor));
        return 0;
    }
    let eff = if redactor.has_active_redaction() {
        redactor.redact_period_summary(&period)
    } else {
        period
    };
    let deep_pct = deep_ratio_pct(eff.deep_focus_secs, eff.active_secs);
    let avg_div = eff.active_days.max(1);
    println!(
        "DAYDIAL SUMMARY · {} – {} ({} active / {} days){}{}",
        eff.start_date,
        eff.end_date,
        eff.active_days,
        eff.days_count,
        if opts.demo { " [DEMO]" } else { "" },
        if privacy {
            " [PRIVACY]"
        } else if redactor.has_active_redaction() {
            " [SENSITIVE LOCK]"
        } else {
            ""
        }
    );
    println!(
        "  Active: {} (avg {}/day) | Deep: {} ({}%) | Switches: {} (interruptions: {})",
        fmt_duration(eff.active_secs),
        fmt_duration(eff.active_secs / avg_div),
        fmt_duration(eff.deep_focus_secs),
        deep_pct,
        eff.context_switches,
        eff.focus_interruptions
    );
    if let Some(best) = &eff.longest_deep_block {
        let d_lbl = eff.longest_deep_date.as_deref().unwrap_or(&eff.end_date);
        println!(
            "  Longest Deep: {} on {} ({}–{})",
            fmt_duration(best.focus_secs),
            d_lbl,
            fmt_sod_hhmm(best.start_sod),
            fmt_sod_hhmm(best.end_sod)
        );
    }
    if !eff.projects.is_empty() {
        println!("\n  Top Projects:");
        for p in eff.projects.iter().take(6) {
            println!(
                "    - {:<20} {:>7} ({:>2}%)  deep {:>7}",
                p.name,
                fmt_duration(p.total_secs),
                p.share_pct,
                fmt_duration(p.deep_secs)
            );
        }
    }
    0
}

fn run_report(
    opts: &AppOptions,
    scope: ReportScope,
    verbosity: ReportVerbosity,
    copy: bool,
    out: Option<&PathBuf>,
) -> i32 {
    let privacy;
    let md = if let Some((since, until)) = resolve_cli_range(opts) {
        let (period, private, lang, rules) = load_cli_range_summary(opts, since, until);
        privacy = private;
        let mut redactor = Redactor::for_export(privacy, lang, &rules);
        let style = ReportStyle::from(verbosity);
        generate_range_markdown_report(&period, style, &mut redactor, lang)
    } else {
        let (snap, _) = load_cli_snapshot(opts, matches!(scope, ReportScope::Weekly));
        let lang = opts.lang.unwrap_or(snap.config.language);
        let mut redactor = Redactor::for_export(snap.config.privacy_mode, lang, &snap.rules);
        privacy = snap.config.privacy_mode;
        generate_snapshot_report(&snap, scope, verbosity, &mut redactor, lang)
    };
    if let Some(path) = out {
        if let Err(e) = std::fs::write(path, &md) {
            eprintln!("daydial: failed to write {}: {e}", Redactor::new(privacy, LanguageMode::Auto).path(&path.to_string_lossy()));
            return 1;
        }
    }
    if copy {
        let ok = copy_text_to_clipboard(&md);
        if !ok {
            eprintln!("daydial: warning — failed to copy to Windows clipboard");
        }
    }
    print!("{md}");
    if !md.ends_with('\n') {
        println!();
    }
    0
}

fn run_status(opts: &AppOptions) -> i32 {
    let (snap, store) = load_cli_snapshot(opts, false);
    let daemon_running = is_daemon_running();
    let panel_running = is_panel_running();
    let live = snap.live.clone();
    let date = opts.date.unwrap_or_else(|| {
        if opts.demo {
            default_demo_date()
        } else {
            Local::now().date_naive()
        }
    });
    let engine = if opts.demo {
        RuleEngine::from_config(snap.rules.clone())
    } else {
        store.build_rule_engine(snap.rules.clone())
    };
    let (today_segs, live) = if opts.demo {
        (build_demo_today_segments(date), live)
    } else {
        let segs = store.read_day_with_live(date, snap.live.as_ref()).unwrap_or_default();
        let anns = store.read_day_annotations(date).unwrap_or_default();
        let eff_segs = effective_segments_with_overrides(date, &segs, &anns, &engine);
        let eff_live = resolve_live_with_annotations(live.as_ref(), date, &anns, &engine);
        (eff_segs, eff_live)
    };
    let privacy = snap.config.privacy_mode;
    let mut redactor = Redactor::for_export(privacy, snap.config.language, &snap.rules);
    let (scan_live, scan_segs) =
        redact_live_and_segments_for_domain_scan(live.as_ref(), &today_segs, &engine, &mut redactor);
    let recent_domain = find_recent_domain(scan_live.as_ref(), &scan_segs);

    if opts.json {
        let mut payload = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "daemon_running": daemon_running,
            "panel_running": panel_running,
            "is_demo": opts.demo,
            "data_dir": redactor.path(&store.dir().root.display().to_string()),
            "is_portable": store.dir().is_portable,
            "privacy_mode": privacy,
            "browser_uia_enabled": snap.config.collector.enable_browser_uia,
        });
        if let Some(info) = &recent_domain {
            payload["recent_domain"] = serde_json::json!({
                "domain": redactor.domain(&info.domain),
                "source": info.source,
                "is_live": info.is_live,
            });
        }
        if let Some(l) = &live {
            let mut l_clean = l.clone();
            if redactor.has_active_redaction() {
                if let Some(seg) = &mut l_clean.current_segment {
                    let cls = engine.classify(seg);
                    let mut resolved = seg.clone();
                    resolved.proj = cls.project;
                    *seg = redactor.redact_segment(&resolved, cls.category);
                }
            }
            payload["live"] = serde_json::to_value(l_clean).unwrap_or_default();
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }

    println!("DayDial v{}", env!("CARGO_PKG_VERSION"));
    println!(
        "  Daemon:      {} | Panel: {}",
        if daemon_running {
            "RUNNING (Local\\DayDialDaemonV1)"
        } else {
            "STOPPED"
        },
        if panel_running { "OPEN" } else { "CLOSED (0 MB)" }
    );
    println!(
        "  Data Dir:    {} ({})",
        redactor.path(&store.dir().root.display().to_string()),
        if store.dir().is_portable {
            "portable"
        } else {
            "local"
        }
    );
    println!(
        "  Privacy:     {} | Browser UIA: {}",
        if privacy { "ON" } else { "OFF" },
        if snap.config.collector.enable_browser_uia {
            "ON (opt-in)"
        } else {
            "OFF (zero-plugin default)"
        }
    );
    if let Some(info) = &recent_domain {
        println!("  Domain:      {}", format_domain_line(info, &mut redactor));
    } else if snap.config.collector.enable_browser_uia {
        println!("  Domain:      地址栏域名 (UIA): 暂未捕获（浏览器驻留 ≥2s 后自动识别主机名）");
    }
    if let Some(l) = &live {
        let cur = l
            .current_segment
            .as_ref()
            .map(|s| {
                let cls = engine.classify(s);
                let mut resolved = s.clone();
                resolved.proj = cls.project;
                let eff = if redactor.has_active_redaction() {
                    redactor.redact_segment(&resolved, cls.category)
                } else {
                    resolved
                };
                let lbl = eff
                    .proj
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| redactor.app_display_name(&eff.name, eff.dom.as_deref()));
                format!("{lbl} ({})", fmt_duration(l.current_focus_streak_secs))
            })
            .unwrap_or_else(|| "—".to_string());
        let deep_pct = deep_ratio_pct(l.today_deep_secs, l.today_active_secs);
        println!(
            "  Live State:  {:?}{} | Current: {} | Today: {} | Deep: {} ({}%)",
            l.afk_state,
            if l.tracking_paused { " [PAUSED]" } else { "" },
            cur,
            fmt_duration(l.today_active_secs),
            fmt_duration(l.today_deep_secs),
            deep_pct
        );
    }
    0
}

fn run_export(
    opts: &AppOptions,
    format: ExportFormat,
    scope: ReportScope,
    out: Option<&PathBuf>,
) -> i32 {
    let range = resolve_cli_range(opts);
    let (mut snap, store) = load_cli_snapshot(opts, scope == ReportScope::Weekly && range.is_none());
    let scope = if let Some((since, until)) = range {
        let (range_period, _, _, _) = load_cli_range_summary(opts, since, until);
        snap.period_custom = Some(range_period.clone());
        snap.period_week = Some(range_period);
        ReportScope::Custom
    } else {
        scope
    };
    let period = match scope {
        ReportScope::Custom => snap.period_custom.as_ref().or(snap.period_week.as_ref()),
        ReportScope::Weekly => snap.period_week.as_ref(),
        ReportScope::Daily => None,
    };
    let privacy = snap.config.privacy_mode;
    let theme = snap.config.theme;
    let lang = opts.lang.unwrap_or(snap.config.language);
    snap.config.language = lang;
    let mut redactor = Redactor::for_export(privacy, lang, &snap.rules);

    match format {
        ExportFormat::Json => {
            let content = match period {
                Some(p) => export_period_json(p, &mut redactor),
                None => export_day_json(&snap.day, &mut redactor),
            };
            write_or_print(out, content.as_bytes(), privacy)
        }
        ExportFormat::Csv => {
            let engine = if opts.demo {
                RuleEngine::from_config(snap.rules.clone())
            } else {
                store.build_rule_engine(snap.rules.clone())
            };
            let live = if opts.demo { None } else { store.load_live_state() };
            let anchor = cli_anchor(opts);
            let mut rows = Vec::new();
            let dates: Vec<_> = match period {
                Some(p) => p.daily_bars.iter()
                    .filter(|bar| bar.date <= p.end_date)
                    .filter_map(|bar| bar.date.parse::<NaiveDate>().ok().map(|d| (d, bar.active_secs)))
                    .collect(),
                None => vec![(anchor, snap.day.active_secs)],
            };
            for (date, active) in dates {
                if opts.demo {
                    let demo_day = if range.is_some() { default_demo_date() } else { anchor };
                    if date != demo_day {
                        // Demo history stores daily aggregates, not individual window events.
                        if active > 0 {
                            let s = local_day_start_unix(date) + 8 * 3600;
                            rows.push(ActivitySegment {
                                v: 1, s, e: s + i64::from(active),
                                app: "demo".into(), name: "Demo daily total".into(),
                                title: String::new(), proj: None, dom: None, src: None,
                                cat: None, cat_id: None, note: None, manual: false,
                                state: daydial_core::model::SegmentState::Active,
                                path_id: None,
                            });
                        }
                        continue;
                    }
                    let raw = build_demo_today_segments(date);
                    rows.extend(effective_segments(date, &raw, &engine));
                } else {
                    let raw = match store.read_day_with_live(date, live.as_ref()) {
                        Ok(raw) => raw,
                        Err(e) => {
                            eprintln!("daydial: cannot read activity for {date}: {e}");
                            return 1;
                        }
                    };
                    let anns = match store.read_day_annotations(date) {
                        Ok(anns) => anns,
                        Err(e) => {
                            eprintln!("daydial: cannot read annotations for {date}: {e}");
                            return 1;
                        }
                    };
                    rows.extend(effective_segments_with_overrides(date, &raw, &anns, &engine));
                }
            }
            let content = export_segments_csv_with_rules(&rows, &engine, &mut redactor);
            write_or_print(out, content.as_bytes(), privacy)
        }
        ExportFormat::Markdown => {
            let content = generate_snapshot_report(
                &snap, scope, ReportVerbosity::Detailed, &mut redactor, lang,
            );
            write_or_print(out, content.as_bytes(), privacy)
        }
        ExportFormat::Svg => {
            let card = match period {
                Some(p) => build_period_card_in_lang(p, &snap.rules, privacy, lang),
                None => build_focus_card_data_with_rules_in_lang(
                    &snap.day,
                    &snap.rhythm,
                    &snap.rules,
                    scope,
                    privacy,
                    lang,
                ),
            };
            let svg = render_focus_card_svg(&card, theme);
            write_or_print(out, svg.as_bytes(), privacy)
        }
        ExportFormat::Png => {
            let Some(path) = out else {
                eprintln!("daydial export --format png requires --out <path.png> (or --png <path.png>)");
                return 2;
            };
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            let com_ok = unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                )
                .is_ok()
            };
            let res = (|| -> windows::core::Result<()> {
                let factories = daydial_ui::d2d::D2DFactories::new()?;
                let fonts = daydial_ui::d2d::Fonts::new(&factories)?;
                fonts.prewarm(&factories)?;
                daydial_ui::PanelView::export_focus_card_png(
                    &factories,
                    &fonts,
                    &snap,
                    scope,
                    theme,
                    privacy,
                    path.clone(),
                )
            })();
            if com_ok {
                unsafe {
                    windows::Win32::System::Com::CoUninitialize();
                }
            }
            match res {
                Ok(()) => {
                    println!("Exported PNG Focus Card: {}", Redactor::new(privacy, LanguageMode::Auto).path(&path.to_string_lossy()));
                    0
                }
                Err(e) => {
                    eprintln!("daydial: PNG export failed: {e}");
                    1
                }
            }
        }
    }
}

fn fmt_unix_hhmm(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .earliest()
        .map(|dt| dt.format("%H:%M").to_string())
        .unwrap_or_else(|| "??:??".to_string())
}

fn run_search(opts: &AppOptions, query: &str, days: u32) -> i32 {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        let _ = writeln!(
            std::io::stderr(),
            "daydial search: missing <query> (usage: daydial search <keyword> [--days 30] [--privacy] [--json])"
        );
        return 2;
    }
    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir);
    let cfg = store.load_config();
    let rules = if opts.demo {
        build_demo_rules_config()
    } else {
        store.load_rules()
    };
    let privacy = opts.privacy.unwrap_or(cfg.privacy_mode);
    let end = cli_anchor(opts);
    let (since, until) = resolve_cli_range(opts)
        .unwrap_or_else(|| (end - Duration::days(i64::from(days.max(1) - 1)), end));
    let days = (until - since).num_days() as u32 + 1;
    let hits = if opts.demo {
        let anchor = default_demo_date();
        let lookback = (anchor - since).num_days().clamp(0, 140) as u32 + 1;
        search_demo_history(trimmed, anchor, lookback, &rules, privacy)
            .into_iter()
            .filter(|h| h.date.parse::<NaiveDate>().is_ok_and(|d| (since..=until).contains(&d)))
            .collect()
    } else {
        search_history_in_range(&store, trimmed, Some(since), Some(until), &rules, privacy)
    };

    if opts.json {
        let payload = serde_json::json!({
            "query": if privacy { "<redacted>" } else { trimmed },
            "days": days,
            "since": since.to_string(),
            "until": until.to_string(),
            "privacy_mode": privacy,
            "count": hits.len(),
            "hits": hits,
        });
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }

    let total_secs: u32 = hits.iter().map(|h| h.duration_secs).sum();
    let badge = if privacy { " [PRIVACY]" } else { "" };
    let q_disp = if privacy { "<redacted>" } else { trimmed };
    let _ = writeln!(
        std::io::stdout(),
        "DAYDIAL SEARCH · \"{q_disp}\" ({since} – {until}, {days}d){badge} — {} hits, total {}",
        hits.len(),
        fmt_duration(total_secs)
    );
    for h in hits.iter().take(40) {
        let proj = h
            .project
            .as_deref()
            .map(|p| format!(" [{p}]"))
            .unwrap_or_default();
        let dom = h
            .domain
            .as_deref()
            .map(|d| format!(" ({d})"))
            .unwrap_or_default();
        let title_part = if h.title.trim().is_empty() {
            String::new()
        } else {
            let clean: String = h.title.chars().take(60).collect();
            format!(" — {clean}")
        };
        let manual_tag = if h.is_manual { " [离线]" } else { "" };
        let note_part = h
            .note
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .map(|n| format!(" [备注: {n}]"))
            .unwrap_or_default();
        let _ = writeln!(
            std::io::stdout(),
            "  {} {}–{} {:>6}  {}{}{}{}{}{}",
            h.date,
            fmt_unix_hhmm(h.start_unix),
            fmt_unix_hhmm(h.end_unix),
            fmt_duration(h.duration_secs),
            h.display_name,
            manual_tag,
            dom,
            proj,
            title_part,
            note_part
        );
    }
    if hits.len() > 40 {
        let _ = writeln!(
            std::io::stdout(),
            "  ... and {} more hits (pass --json for full list)",
            hits.len() - 40
        );
    }
    0
}

#[allow(clippy::too_many_arguments)]
fn run_log(
    opts: &AppOptions,
    title: &str,
    from_hhmm: Option<&str>,
    to_hhmm: Option<&str>,
    mins: Option<u32>,
    category: Option<&str>,
    project: Option<&str>,
    note: Option<&str>,
) -> i32 {
    if opts.demo {
        let _ = writeln!(
            std::io::stderr(),
            "daydial log: cannot write offline activity in --demo mode (demo mode is read-only)"
        );
        return 2;
    }
    let clean_title = title.trim();
    if clean_title.is_empty() {
        let _ = writeln!(
            std::io::stderr(),
            "daydial log: missing <title> (usage: daydial log \"线下评审会\" --from 14:00 --to 14:45 [--cat media_meeting] [--project P] [--note ...])"
        );
        return 2;
    }

    let date = opts.date.unwrap_or_else(|| Local::now().date_naive());
    let d0 = local_day_start_unix(date);
    let now = Local::now();
    let now_sod = (now.hour() * 3600 + now.minute() * 60).min(86_400);

    let (start_sod, end_sod) = match (from_hhmm, to_hhmm, mins) {
        (Some(f), Some(t), _) => {
            let (Some(fs), Some(ts)) = (parse_hhmm_sod(f), parse_hhmm_sod(t)) else {
                let _ = writeln!(std::io::stderr(), "daydial log: invalid --from/--to HH:MM format");
                return 2;
            };
            (fs, ts)
        }
        (Some(f), None, m) => {
            let Some(fs) = parse_hhmm_sod(f) else {
                let _ = writeln!(std::io::stderr(), "daydial log: invalid --from HH:MM format");
                return 2;
            };
            let dur = m.unwrap_or(30).saturating_mul(60);
            (fs, (fs + dur).min(86_400))
        }
        (None, Some(t), m) => {
            let Some(ts) = parse_hhmm_sod(t) else {
                let _ = writeln!(std::io::stderr(), "daydial log: invalid --to HH:MM format");
                return 2;
            };
            let dur = m.unwrap_or(30).saturating_mul(60);
            (ts.saturating_sub(dur), ts)
        }
        (None, None, m) => {
            let dur = m.unwrap_or(30).saturating_mul(60);
            let e = now_sod.max(dur);
            (e.saturating_sub(dur), e)
        }
    };

    if end_sod <= start_sod {
        let _ = writeln!(std::io::stderr(), "daydial log: end time must be strictly after start time");
        return 2;
    }

    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir);
    let cfg = store.load_config();
    let rules = store.load_rules();
    let privacy = opts.privacy.unwrap_or(cfg.privacy_mode);
    let lang = opts.lang.unwrap_or(cfg.language);
    let (cat, cat_id) = category
        .map(|c| resolve_cli_category(&rules, c))
        .unwrap_or((Category::MediaMeeting, "media_meeting".to_string()));

    let start_unix = d0 + start_sod as i64;
    let end_unix = d0 + end_sod as i64;
    let now_ts = now.timestamp();
    let ann = DayAnnotation::OfflineActivity {
        v: 1,
        id: format!("off-{}-{start_unix}", now.timestamp_micros()),
        s: start_unix,
        e: end_unix,
        title: clean_title.to_string(),
        category: cat,
        category_id: Some(cat_id.clone()),
        project: project.map(str::trim).filter(|p| !p.is_empty()).map(str::to_string),
        note: note.map(str::trim).filter(|n| !n.is_empty()).map(str::to_string),
        created_at: now_ts,
    };

    if let Err(e) = store.append_day_annotation(date, &ann) {
        let _ = writeln!(std::io::stderr(), "daydial log: failed to append annotation: {e}");
        return 1;
    }
    let _ = notify_daemon_rules_changed();
    let _ = notify_panel_data_updated();

    let mut redactor = Redactor::new(privacy, lang);
    let shown_title = redactor.title(clean_title, cat);
    let shown_proj = project
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| redactor.project(p));

    if opts.json {
        let payload = serde_json::json!({
            "ok": true,
            "kind": "offline_activity",
            "date": date.format("%Y-%m-%d").to_string(),
            "from": fmt_sod_hhmm(start_sod),
            "to": fmt_sod_hhmm(end_sod),
            "duration_secs": end_sod - start_sod,
            "title": shown_title,
            "category_id": cat_id,
            "project": shown_proj,
            "privacy_mode": privacy,
        });
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
        );
    } else {
        let _ = writeln!(
            std::io::stdout(),
            "Logged offline activity: {} {}–{} ({}) [{}] {}",
            date.format("%Y-%m-%d"),
            fmt_sod_hhmm(start_sod),
            fmt_sod_hhmm(end_sod),
            fmt_duration(end_sod - start_sod),
            cat_id,
            shown_title
        );
    }
    0
}

fn run_annotate(
    opts: &AppOptions,
    from_hhmm: Option<&str>,
    to_hhmm: Option<&str>,
    category: Option<&str>,
    project: Option<&str>,
    note: Option<&str>,
) -> i32 {
    if opts.demo {
        let _ = writeln!(
            std::io::stderr(),
            "daydial annotate: cannot write segment annotations in --demo mode (demo mode is read-only)"
        );
        return 2;
    }
    let (Some(f), Some(t)) = (from_hhmm, to_hhmm) else {
        let _ = writeln!(
            std::io::stderr(),
            "daydial annotate: requires --from HH:MM --to HH:MM and at least one of --cat / --project / --note"
        );
        return 2;
    };
    if category.is_none() && project.is_none() && note.is_none() {
        let _ = writeln!(
            std::io::stderr(),
            "daydial annotate: specify at least one of --cat <id>, --project <name>, or --note <text>"
        );
        return 2;
    }
    let (Some(start_sod), Some(end_sod)) = (parse_hhmm_sod(f), parse_hhmm_sod(t)) else {
        let _ = writeln!(std::io::stderr(), "daydial annotate: invalid --from/--to HH:MM format");
        return 2;
    };
    if end_sod <= start_sod {
        let _ = writeln!(std::io::stderr(), "daydial annotate: --to must be strictly after --from");
        return 2;
    }

    let date = opts.date.unwrap_or_else(|| Local::now().date_naive());
    let d0 = local_day_start_unix(date);
    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir);
    let cfg = store.load_config();
    let rules = store.load_rules();
    let privacy = opts.privacy.unwrap_or(cfg.privacy_mode);
    let lang = opts.lang.unwrap_or(cfg.language);

    let (cat_opt, cat_id_opt) = match category {
        Some(c) => {
            let (cat, cid) = resolve_cli_category(&rules, c);
            (Some(cat), Some(cid))
        }
        None => (None, None),
    };

    let ann = DayAnnotation::SegmentOverride {
        v: 1,
        s: d0 + start_sod as i64,
        e: d0 + end_sod as i64,
        category: cat_opt,
        category_id: cat_id_opt.clone(),
        project: project.map(str::to_string),
        note: note.map(str::to_string),
        updated_at: Local::now().timestamp(),
    };
    if let Err(e) = store.append_day_annotation(date, &ann) {
        let _ = writeln!(std::io::stderr(), "daydial annotate: failed to append annotation: {e}");
        return 1;
    }
    let _ = notify_daemon_rules_changed();
    let _ = notify_panel_data_updated();

    let redactor = Redactor::new(privacy, lang);
    let shown_note = note.map(|n| redactor.note(n));
    if opts.json {
        let payload = serde_json::json!({
            "ok": true,
            "kind": "segment_override",
            "date": date.format("%Y-%m-%d").to_string(),
            "from": fmt_sod_hhmm(start_sod),
            "to": fmt_sod_hhmm(end_sod),
            "category_id": cat_id_opt,
            "note": shown_note,
            "privacy_mode": privacy,
        });
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
        );
    } else {
        let _ = writeln!(
            std::io::stdout(),
            "Annotated {} {}–{} (non-destructive overlay saved)",
            date.format("%Y-%m-%d"),
            fmt_sod_hhmm(start_sod),
            fmt_sod_hhmm(end_sod)
        );
    }
    0
}

fn preview_purge_affected_days(
    store: &DataStore,
    app: Option<&str>,
    date: Option<NaiveDate>,
    cutoff: Option<NaiveDate>,
) -> Result<std::collections::BTreeSet<NaiveDate>, String> {
    let mut affected = std::collections::BTreeSet::new();
    if let Some(live) = store.load_live_state() {
        affected.extend(daydial_core::storage::live_state_affected_dates(
            &live, app, date, cutoff,
        ));
    }
    for d in store.list_event_dates() {
        let matches = if let Some(exe) = app {
            let segs = store
                .read_day_segments(d)
                .map_err(|_| format!("daydial purge: cannot read events for {d}"))?;
            let anns = store
                .read_day_annotations(d)
                .map_err(|_| format!("daydial purge: cannot read annotations for {d}"))?;
            segs.iter().any(|s| s.app.trim().eq_ignore_ascii_case(exe))
                || (exe.eq_ignore_ascii_case("__offline__")
                    && anns.iter().any(|a| {
                        matches!(
                            a,
                            DayAnnotation::OfflineActivity { .. }
                                | DayAnnotation::UndoOffline { .. }
                        )
                    }))
        } else {
            date == Some(d) || cutoff.is_some_and(|c| d < c)
        };
        if matches {
            affected.insert(d);
        }
    }
    Ok(affected)
}

fn run_purge(
    opts: &AppOptions,
    app: Option<&str>,
    date: Option<NaiveDate>,
    before_days: Option<u32>,
) -> i32 {
    if opts.demo {
        let _ = writeln!(
            std::io::stderr(),
            "daydial purge: cannot delete local data in --demo mode (demo mode is read-only)"
        );
        return 2;
    }
    let cutoff = opts.purge_before.or_else(|| {
        before_days.and_then(|n| Local::now().date_naive().checked_sub_signed(Duration::days(n.into())))
    });
    if [app.is_some(), date.is_some(), cutoff.is_some()].into_iter().filter(|v| *v).count() != 1
        || opts.since.is_some() || opts.until.is_some() || opts.invalid_argument
        || (opts.confirm && opts.dry_run)
    {
        let _ = writeln!(
            std::io::stderr(),
            "daydial purge: specify exactly one target: --app <exe> | --date YYYY-MM-DD | --before <days or YYYY-MM-DD>"
        );
        return 2;
    }
    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir);

    let privacy = opts.privacy.unwrap_or_else(|| store.load_config().privacy_mode);
    if !opts.confirm {
        let affected = match preview_purge_affected_days(&store, app, date, cutoff) {
            Ok(days) => days,
            Err(msg) => {
                eprintln!("{msg}");
                return 1;
            }
        };
        let days = affected.len();
        if opts.json {
            println!("{}", serde_json::json!({"dry_run": true, "affected_days": days}));
        } else {
            println!("Preview: {days} affected days. No data deleted. Add --confirm to delete.");
        }
        return 0;
    }
    let mut summary = serde_json::Map::new();
    if let Some(d) = date {
        match purge_date(&store, d) {
            Ok(removed) => {
                summary.insert("date".into(), serde_json::json!(d.format("%Y-%m-%d").to_string()));
                summary.insert("date_segments_removed".into(), serde_json::json!(removed));
                if !opts.json {
                    let _ = writeln!(
                        std::io::stdout(),
                        "Purged date {}: {} segments removed",
                        d.format("%Y-%m-%d"),
                        removed
                    );
                }
            }
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "daydial purge --date failed: {e}");
                return 1;
            }
        }
    }
    if let Some(exe) = app {
        match purge_app(&store, exe) {
            Ok((files, removed)) => {
                let exe = if privacy { "[hidden]" } else { exe };
                summary.insert("app".into(), serde_json::json!(exe));
                summary.insert("app_files_modified".into(), serde_json::json!(files));
                summary.insert("app_segments_removed".into(), serde_json::json!(removed));
                if !opts.json {
                    let _ = writeln!(
                        std::io::stdout(),
                        "Purged app {}: {} segments removed across {} daily files",
                        exe, removed, files
                    );
                }
            }
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "daydial purge --app failed: {e}");
                return 1;
            }
        }
    }
    if let Some(cutoff) = cutoff {
        match purge_before_date(&store, cutoff) {
            Ok(files) => {
                summary.insert("before".into(), serde_json::json!(cutoff.to_string()));
                summary.insert("before_files_removed".into(), serde_json::json!(files));
                if !opts.json {
                    let _ = writeln!(
                        std::io::stdout(),
                        "Purged history before {}: {} days removed",
                        cutoff, files
                    );
                }
            }
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "daydial purge --before failed: {e}");
                return 1;
            }
        }
    }
    let _ = notify_daemon_data_purged();
    let _ = notify_panel_data_updated();
    if opts.json {
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&serde_json::Value::Object(summary))
                .unwrap_or_else(|_| "{}".into())
        );
    }
    0
}

fn run_doctor(opts: &AppOptions) -> i32 {
    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir.clone());
    let cfg = store.load_config();
    let rules = store.load_rules();
    let privacy = opts.privacy.unwrap_or(cfg.privacy_mode);
    let redactor = Redactor::new(privacy, cfg.language);

    let exe_path = std::env::current_exe().ok();
    let exe_bytes = exe_path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    let exe_mib = exe_bytes as f64 / (1024.0 * 1024.0);
    let exe_disp = exe_path
        .as_ref()
        .map(|p| redactor.path(&p.display().to_string()))
        .unwrap_or_else(|| "unknown".to_string());

    let dir_exists = dir.root.is_dir();
    let dir_writable = dir_exists
        && std::fs::metadata(&dir.root)
            .map(|m| !m.permissions().readonly())
            .unwrap_or(false);
    let dates = store.list_event_dates();
    let total_jsonl_bytes: u64 = dates
        .iter()
        .filter_map(|d| std::fs::metadata(dir.event_file_for(*d)).ok())
        .map(|m| m.len())
        .sum();
    let daemon_running = is_daemon_running();
    let panel_running = is_panel_running();
    let msix_packaged = is_packaged_msix();
    let autostart = is_autostart_enabled();
    let goal_hours = (cfg.collector.daily_deep_goal_secs as f64 / 3600.0 * 10.0).round() / 10.0;

    if opts.json {
        let payload = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "exe_path": exe_disp,
            "exe_bytes": exe_bytes,
            "data_dir": redactor.path(&dir.root.display().to_string()),
            "is_portable": dir.is_portable,
            "msix_packaged": msix_packaged,
            "data_dir_exists": dir_exists,
            "data_dir_writable": dir_writable,
            "daily_jsonl_files": dates.len(),
            "daily_jsonl_bytes": total_jsonl_bytes,
            "daemon_running": daemon_running,
            "panel_running": panel_running,
            "autostart": autostart,
            "enable_browser_uia": cfg.collector.enable_browser_uia,
            "record_window_titles": cfg.collector.record_window_titles,
            "daily_deep_goal_secs": cfg.collector.daily_deep_goal_secs,
            "ignore_apps_count": rules.ignore_apps.len(),
            "categories_count": rules.categories.len(),
            "rules_count": rules.rules.len(),
            "zero_network_local_only": true,
        });
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }

    let mut out = std::io::stdout();
    let _ = writeln!(out, "DAYDIAL DOCTOR · v{}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(out, "  Binary:       {} ({:.2} MiB)", exe_disp, exe_mib);
    let _ = writeln!(
        out,
        "  Data Dir:     {} ({}, exists={}, writable={})",
        redactor.path(&dir.root.display().to_string()),
        if dir.is_portable { "portable" } else { "local" },
        dir_exists,
        dir_writable
    );
    let _ = writeln!(
        out,
        "  History:      {} daily JSONL files ({:.1} KiB)",
        dates.len(),
        total_jsonl_bytes as f64 / 1024.0
    );
    let _ = writeln!(
        out,
        "  Processes:    Daemon {} | Panel {} | Autostart {}",
        if daemon_running { "RUNNING" } else { "STOPPED" },
        if panel_running { "OPEN" } else { "CLOSED (0 MB)" },
        if msix_packaged {
            "Windows Startup Apps (MSIX)"
        } else if autostart {
            "ON"
        } else {
            "OFF"
        }
    );
    let _ = writeln!(
        out,
        "  Collector:    Browser UIA {} | Record Titles {} | Deep Goal {:.1}h | Ignored Apps {}",
        if cfg.collector.enable_browser_uia { "ON" } else { "OFF" },
        if cfg.collector.record_window_titles { "ON" } else { "OFF (title-less)" },
        goal_hours,
        rules.ignore_apps.len()
    );
    let _ = writeln!(
        out,
        "  Isolation:    Pure local, zero network crates/DLLs; daemon loads 0 D2D/DWrite/WARP/WIC DLLs"
    );
    0
}

fn run_backup(opts: &AppOptions, out: Option<&PathBuf>) -> i32 {
    if opts.demo {
        let _ = writeln!(
            std::io::stderr(),
            "daydial backup: refused in --demo mode (no real data directory to back up)."
        );
        return 2;
    }
    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store = DataStore::new(dir);
    let cfg = store.load_config();
    let privacy = opts.privacy.unwrap_or(cfg.privacy_mode);
    let lang = opts.lang.unwrap_or(cfg.language);
    let dest = out.cloned().unwrap_or_else(|| {
        PathBuf::from(format!("daydial-backup-{}.zip", Local::now().date_naive()))
    });
    match create_backup_zip(&store, &dest) {
        Ok(stats) => {
            let disp = Redactor::new(privacy, lang).path(&dest.to_string_lossy());
            if opts.json {
                let payload = serde_json::json!({
                    "out": disp,
                    "file_count": stats.file_count,
                    "total_bytes": stats.total_bytes,
                    "event_days": stats.event_days,
                    "annotation_days": stats.annotation_days,
                    "privacy_mode": privacy,
                });
                let _ = writeln!(
                    std::io::stdout(),
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
                );
            } else {
                let _ = writeln!(
                    std::io::stdout(),
                    "Backup created: {} ({} files, {} bytes, {} event days, {} annotation days)",
                    disp,
                    stats.file_count,
                    stats.total_bytes,
                    stats.event_days,
                    stats.annotation_days
                );
            }
            0
        }
        Err(e) => {
            let disp = Redactor::new(privacy, lang).path(&dest.to_string_lossy());
            let _ = writeln!(std::io::stderr(), "daydial backup: failed to write {disp}: {e}");
            1
        }
    }
}

fn write_or_print(out: Option<&PathBuf>, bytes: &[u8], privacy: bool) -> i32 {
    if let Some(path) = out {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        if let Err(e) = std::fs::write(path, bytes) {
            let _ = writeln!(std::io::stderr(), "daydial: failed to write {}: {e}", Redactor::new(privacy, LanguageMode::Auto).path(&path.to_string_lossy()));
            return 1;
        }
        let _ = writeln!(std::io::stdout(), "Exported: {}", Redactor::new(privacy, LanguageMode::Auto).path(&path.to_string_lossy()));
        0
    } else {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(bytes);
        if !bytes.ends_with(b"\n") {
            let _ = out.write_all(b"\n");
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daydial_core::model::{FocusSessionRecord, ProjectMeta, SegmentState};
    use daydial_core::report::export_segments_csv;

    #[test]
    fn parse_cli_subcommands_and_flags() {
        let o = parse_args_from(["today", "--demo", "--privacy", "--json"]);
        assert_eq!(o.mode, RunMode::Cli(CliCommand::Today));
        assert!(o.demo && o.privacy == Some(true) && o.json);

        let o = parse_args_from(["report", "--weekly", "--detailed", "--privacy", "--copy"]);
        assert_eq!(
            o.mode,
            RunMode::Cli(CliCommand::Report {
                scope: ReportScope::Weekly,
                verbosity: ReportVerbosity::Detailed,
                copy: true,
                out: None,
            })
        );

        let o = parse_args_from(["export", "--svg", "out.svg", "--dark", "--privacy"]);
        assert_eq!(
            o.mode,
            RunMode::Cli(CliCommand::Export {
                format: ExportFormat::Svg,
                scope: ReportScope::Daily,
                out: Some(PathBuf::from("out.svg")),
            })
        );
        assert_eq!(o.theme, Some(ThemeMode::Obsidian));

        let o = parse_args_from(["--demo"]);
        assert_eq!(o.mode, RunMode::Daemon);
        assert!(o.demo);

        let o = parse_args_from(["--capture", "shots", "--demo", "--allow-multiple"]);
        assert_eq!(o.mode, RunMode::Capture);
        assert_eq!(o.capture_dir, Some(PathBuf::from("shots")));
        assert!(o.allow_multiple);
    }

    #[test]
    fn export_format_flags_never_swallow_subsequent_flags() {
        let o = parse_args_from(["export", "--demo", "--md", "--privacy", "--out", "foo.md"]);
        assert_eq!(
            o.mode,
            RunMode::Cli(CliCommand::Export {
                format: ExportFormat::Markdown,
                scope: ReportScope::Daily,
                out: Some(PathBuf::from("foo.md")),
            })
        );
        assert!(o.demo);
        assert_eq!(o.privacy, Some(true));

        let o = parse_args_from([
            "export",
            "--demo",
            "--svg",
            "--dark",
            "--privacy",
            "--out",
            "foo.svg",
        ]);
        assert_eq!(
            o.mode,
            RunMode::Cli(CliCommand::Export {
                format: ExportFormat::Svg,
                scope: ReportScope::Daily,
                out: Some(PathBuf::from("foo.svg")),
            })
        );
        assert_eq!(o.theme, Some(ThemeMode::Obsidian));
        assert_eq!(o.privacy, Some(true));

        let o = parse_args_from(["export", "--demo", "--json", "--privacy", "--out", "a.json"]);
        assert_eq!(
            o.mode,
            RunMode::Cli(CliCommand::Export {
                format: ExportFormat::Json,
                scope: ReportScope::Daily,
                out: Some(PathBuf::from("a.json")),
            })
        );
        assert_eq!(o.privacy, Some(true));

        // Both `--demo` and `--popover --demo` must start the resident tray daemon (not standalone Panel)
        let d1 = parse_args_from(["--demo"]);
        assert_eq!(d1.mode, RunMode::Daemon);
        assert!(d1.demo);
        let d2 = parse_args_from(["--popover", "--demo"]);
        assert_eq!(d2.mode, RunMode::Daemon);
        assert!(d2.popover && d2.demo);
        let p1 = parse_args_from(["--panel", "--popover", "--demo"]);
        assert_eq!(p1.mode, RunMode::Panel);
        assert!(p1.popover && p1.demo);
    }

    #[test]
    fn demo_csv_export_is_populated_and_zero_leak_under_privacy() {
        let segs = build_demo_today_segments(default_demo_date());
        assert!(segs.len() >= 10, "demo today segments should be populated");
        let mut r = Redactor::new(true, LanguageMode::Zh);
        let csv = export_segments_csv(&segs, &mut r);
        assert!(csv.lines().count() > 10);
        for secret in ["daydial-rs", "Q4-架构设计", "gauge", "byteatlas", "github.com", "bilibili.com"] {
            assert!(!csv.contains(secret), "CSV leaked secret '{secret}'");
        }
    }

    #[test]
    fn duration_and_sod_formatting() {
        assert_eq!(fmt_duration(0), "0m");
        assert_eq!(fmt_duration(30), "<1m");
        assert_eq!(fmt_duration(47 * 60), "47m");
        assert_eq!(fmt_duration(6810), "1h 54m");
        assert_eq!(fmt_duration(6 * 3600 + 5 * 60), "6h 05m");
        assert_eq!(fmt_sod_hhmm(10 * 3600 + 15 * 60), "10:15");
    }

    #[test]
    fn recent_domain_prefers_uia_and_redacts_under_privacy() {
        use daydial_core::model::{Category, SegmentState};

        let make_seg = |app: &str, dom: Option<&str>, src: Option<DomainSource>| ActivitySegment {
            v: 1,
            s: 1000,
            e: 1120,
            app: app.into(),
            name: app.into(),
            title: "page".into(),
            proj: None,
            dom: dom.map(Into::into),
            src,
            cat: Some(Category::ResearchWeb),
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };

        let segs = vec![
            make_seg("msedge.exe", Some("github.com"), Some(DomainSource::Title)),
            make_seg("msedge.exe", Some("rust-lang.org"), Some(DomainSource::Uia)),
            make_seg("WindowsTerminal.exe", None, None),
        ];
        // Live window is terminal (user switched to run `daydial status`), recent persisted UIA domain wins!
        let live_term = LiveState {
            current_segment: Some(make_seg("WindowsTerminal.exe", None, None)),
            ..LiveState::default()
        };
        let info = find_recent_domain(Some(&live_term), &segs).expect("recent UIA domain");
        assert_eq!(info.domain, "rust-lang.org");
        assert_eq!(info.source, DomainSource::Uia);
        assert!(!info.is_live);

        let mut plain = Redactor::new(false, LanguageMode::Zh);
        let plain_line = format_domain_line(&info, &mut plain);
        assert!(plain_line.contains("UIA") && plain_line.contains("rust-lang.org"));

        let mut priv_redactor = Redactor::new(true, LanguageMode::Zh);
        let priv_line = format_domain_line(&info, &mut priv_redactor);
        assert!(priv_line.contains("UIA"));
        assert!(!priv_line.contains("rust-lang.org"), "UIA domain leaked under --privacy: {priv_line}");

        // Live UIA domain takes top priority over persisted segments
        let live_browser = LiveState {
            current_segment: Some(make_seg("chrome.exe", Some("docs.rs"), Some(DomainSource::Uia))),
            ..LiveState::default()
        };
        let live_info = find_recent_domain(Some(&live_browser), &segs).expect("live UIA domain");
        assert_eq!(live_info.domain, "docs.rs");
        assert!(live_info.is_live);
    }

    #[test]
    fn invalid_dates_cannot_fall_back_to_today_or_another_target() {
        for flag in ["--date=bad", "--before=0", "--before=2026-02-30", "--days=0", "--date"] {
            assert!(parse_args_from(["purge", "--app=test", flag, "--confirm"]).invalid_argument);
        }
        for bad in ["--days", "--format", "--since", "--out", "--data-dir"] {
            assert!(parse_args_from(["purge", "--app", "test", bad, "--dry-run", "--confirm"]).invalid_argument);
        }
        assert!(parse_args_from(["purge", "--app", "test", "--days", "7", "--confirm"]).invalid_argument);
        let opts = parse_args_from(["purge", "--before", "2026-11-01", "--dry-run"]);
        assert_eq!(opts.purge_before, NaiveDate::from_ymd_opt(2026, 11, 1));
        assert!(opts.dry_run && !opts.confirm && !opts.invalid_argument);
    }

    #[test]
    fn parse_search_purge_and_doctor_subcommands() {
        let s = parse_args_from(["search", "rust-lang", "--days", "14", "--privacy", "--json"]);
        assert_eq!(
            s.mode,
            RunMode::Cli(CliCommand::Search {
                query: "rust-lang".into(),
                days: 14,
            })
        );
        assert_eq!(s.privacy, Some(true));
        assert!(s.json);

        let s_def = parse_args_from(["search", "daydial"]);
        assert_eq!(
            s_def.mode,
            RunMode::Cli(CliCommand::Search {
                query: "daydial".into(),
                days: 30,
            })
        );

        let p = parse_args_from([
            "purge",
            "--app",
            "wechat.exe",
            "--date",
            "2026-12-01",
            "--before",
            "90",
        ]);
        assert_eq!(
            p.mode,
            RunMode::Cli(CliCommand::Purge {
                app: Some("wechat.exe".into()),
                date: NaiveDate::from_ymd_opt(2026, 12, 1),
                before_days: Some(90),
            })
        );

        let d = parse_args_from(["doctor", "--json", "--privacy"]);
        assert_eq!(d.mode, RunMode::Cli(CliCommand::Doctor));
        assert!(d.json);
        assert_eq!(d.privacy, Some(true));
    }

    #[test]
    fn cli_search_purge_and_doctor_execute_cleanly_on_temp_store() {
        use daydial_core::model::{Category, SegmentState};

        let tmp = std::env::temp_dir().join(format!("daydial-app-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = DataStore::new(DataDir::resolve(Some(tmp.clone()), false));
        let today = Local::now().date_naive();
        let start = Local::now().timestamp() - 600;
        let seg = ActivitySegment {
            v: 1,
            s: start,
            e: start + 300,
            app: "secretapp.exe".into(),
            name: "SecretApp".into(),
            title: "confidential-roadmap.md".into(),
            proj: Some("secret-proj".into()),
            dom: None,
            src: None,
            cat: Some(Category::Engineering),
            cat_id: None,
            note: None,
            manual: false,
            state: SegmentState::Active,
            path_id: None,
        };
        store.append_segments(&[seg]).expect("seed segment");

        let mut opts = AppOptions::default();
        opts.data_dir = Some(tmp.clone());
        opts.privacy = Some(true);
        opts.json = true;

        assert_eq!(run_search(&opts, "confidential", 7), 0);
        assert_eq!(run_doctor(&opts), 0);
        assert_eq!(run_purge(&opts, Some("secretapp.exe"), None, None), 0);
        assert_eq!(store.read_day_segments(today).unwrap().len(), 1);
        opts.confirm = true;
        assert_eq!(run_purge(&opts, Some("secretapp.exe"), Some(today), None), 2);
        assert_eq!(store.read_day_segments(today).unwrap().len(), 1);
        assert_eq!(run_purge(&opts, Some("secretapp.exe"), None, None), 0);
        assert!(store.read_day_segments(today).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_since_until_range_log_and_annotate_work_end_to_end() {
        let tmp = std::env::temp_dir().join(format!("daydial-app-range-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);

        // 1. Parse --since / --until / --lang / log / annotate
        let r_opts = parse_args_from([
            "report",
            "--since",
            "2026-11-28",
            "--until",
            "2026-12-01",
            "--lang",
            "en",
            "--detailed",
            "--demo",
            "--privacy",
        ]);
        assert_eq!(r_opts.since, NaiveDate::from_ymd_opt(2026, 11, 28));
        assert_eq!(r_opts.until, NaiveDate::from_ymd_opt(2026, 12, 1));
        assert_eq!(r_opts.lang, Some(LanguageMode::En));

        let md_path = tmp.join("range-report.md");
        let mut r_out = r_opts.clone();
        r_out.mode = RunMode::Cli(CliCommand::Report {
            scope: ReportScope::Daily,
            verbosity: ReportVerbosity::Detailed,
            copy: false,
            out: Some(md_path.clone()),
        });
        std::fs::create_dir_all(&tmp).unwrap();
        assert_eq!(
            run_report(&r_out, ReportScope::Daily, ReportVerbosity::Detailed, false, Some(&md_path)),
            0
        );
        let md = std::fs::read_to_string(&md_path).unwrap();
        assert!(md.contains("Focus Range Report · 2026-11-28 – 2026-12-01 [Privacy Mode]"));
        assert!(!md.to_lowercase().contains("daydial-rs"));

        // 2. CLI `log` + `annotate` + `summary --since --until` on isolated temp dir
        let log_opts = parse_args_from([
            "log",
            "Client",
            "Architecture",
            "Review",
            "--date",
            "2026-12-01",
            "--from",
            "14:00",
            "--to",
            "14:45",
            "--cat",
            "media_meeting",
            "--project",
            "secret-proj",
            "--note",
            "secret-contract-note",
            "--data-dir",
            tmp.to_str().unwrap(),
            "--privacy",
            "--json",
        ]);
        match &log_opts.mode {
            RunMode::Cli(CliCommand::Log {
                title,
                from_hhmm,
                to_hhmm,
                mins,
                category,
                project,
                note,
            }) => {
                assert_eq!(title, "Client Architecture Review");
                assert_eq!(
                    run_log(
                        &log_opts,
                        title,
                        from_hhmm.as_deref(),
                        to_hhmm.as_deref(),
                        *mins,
                        category.as_deref(),
                        project.as_deref(),
                        note.as_deref()
                    ),
                    0
                );
            }
            other => panic!("expected Log, got {other:?}"),
        }

        let ann_opts = parse_args_from([
            "annotate",
            "--date",
            "2026-12-01",
            "--from",
            "14:00",
            "--to",
            "14:45",
            "--cat",
            "engineering",
            "--note",
            "updated-note",
            "--data-dir",
            tmp.to_str().unwrap(),
        ]);
        match &ann_opts.mode {
            RunMode::Cli(CliCommand::Annotate {
                from_hhmm,
                to_hhmm,
                category,
                project,
                note,
            }) => {
                assert_eq!(
                    run_annotate(
                        &ann_opts,
                        from_hhmm.as_deref(),
                        to_hhmm.as_deref(),
                        category.as_deref(),
                        project.as_deref(),
                        note.as_deref()
                    ),
                    0
                );
            }
            other => panic!("expected Annotate, got {other:?}"),
        }

        let store = DataStore::new(DataDir::resolve(Some(tmp.clone()), false));
        let d = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let eff = store.read_day_segments_effective(d).unwrap();
        assert_eq!(eff.len(), 1);
        assert!(eff[0].manual);
        assert_eq!(eff[0].cat_id.as_deref(), Some("engineering"));
        assert_eq!(eff[0].note.as_deref(), Some("updated-note"));

        // Export custom range JSON to file and verify metrics
        let json_path = tmp.join("range.json");
        let exp_opts = parse_args_from([
            "export",
            "--json",
            "--since",
            "2026-11-30",
            "--until",
            "2026-12-01",
            "--out",
            json_path.to_str().unwrap(),
            "--data-dir",
            tmp.to_str().unwrap(),
        ]);
        assert_eq!(
            run_export(&exp_opts, ExportFormat::Json, ReportScope::Daily, Some(&json_path)),
            0
        );
        let json_text = std::fs::read_to_string(&json_path).unwrap();
        assert!(json_text.contains("\"active_secs\": 2700"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_positional_args_do_not_collide_with_subcommand_keywords() {
        let log_opts = parse_args_from([
            "log",
            "Meeting",
            "note",
            "report",
            "status",
            "today",
            "--from",
            "10:00",
            "--to",
            "10:30",
        ]);
        assert_eq!(
            log_opts.mode,
            RunMode::Cli(CliCommand::Log {
                title: "Meeting note report status today".into(),
                from_hhmm: Some("10:00".into()),
                to_hhmm: Some("10:30".into()),
                mins: None,
                category: None,
                project: None,
                note: None,
            })
        );

        let search_opts = parse_args_from([
            "search",
            "status",
            "report",
            "note",
            "today",
            "--days",
            "14",
        ]);
        assert_eq!(
            search_opts.mode,
            RunMode::Cli(CliCommand::Search {
                query: "status report note today".into(),
                days: 14,
            })
        );

        // Leading flags before the subcommand still parse the subcommand cleanly
        let flagged_search = parse_args_from(["--demo", "search", "log", "doctor"]);
        assert!(flagged_search.demo);
        assert_eq!(
            flagged_search.mode,
            RunMode::Cli(CliCommand::Search {
                query: "log doctor".into(),
                days: 30,
            })
        );
    }

    #[test]
    fn cli_demo_mode_rejects_log_annotate_and_purge_without_touching_disk() {
        let tmp = std::env::temp_dir().join(format!("daydial-cli-demo-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = DataStore::new(DataDir::resolve(Some(tmp.clone()), false));
        let d = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let d0 = local_day_start_unix(d);
        store
            .append_segments(&[ActivitySegment {
                v: 1,
                s: d0 + 36_000,
                e: d0 + 37_200,
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "main.rs".into(),
                proj: Some("daydial".into()),
                dom: None,
                src: None,
                cat: Some(Category::Engineering),
                cat_id: None,
                note: None,
                manual: false,
                state: daydial_core::model::SegmentState::Active,
                path_id: None,
            }])
            .expect("seed segment");

        let mut opts = AppOptions::default();
        opts.demo = true;
        opts.date = Some(d);
        opts.data_dir = Some(tmp.clone());

        assert_ne!(
            run_log(
                &opts,
                "Offline Demo Meeting",
                Some("14:00"),
                Some("14:30"),
                None,
                Some("media_meeting"),
                None,
                None
            ),
            0
        );
        assert_ne!(
            run_annotate(
                &opts,
                Some("10:00"),
                Some("10:20"),
                Some("engineering"),
                None,
                Some("should not save")
            ),
            0
        );
        assert_ne!(run_purge(&opts, Some("Code.exe"), Some(d), Some(0)), 0);

        // Disk state must remain completely untouched
        assert!(
            !store.dir().annotation_file_for(d).exists(),
            "--demo must never create annotations file"
        );
        assert_eq!(
            store.read_day_segments(d).expect("read segments").len(),
            1,
            "--demo purge must never delete real segments"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn purge_preview_detects_live_only_and_cross_midnight_checkpoints() {
        let tmp = std::env::temp_dir().join(format!(
            "daydial-cli-purge-live-preview-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = DataStore::open(DataDir::resolve(Some(tmp.clone()), false));
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let d2_mid = local_day_start_unix(d2);

        // Live-only cross-midnight segment with NO events/*.jsonl files on disk
        store
            .save_live_state(&LiveState {
                date: "2026-12-11".into(),
                current_segment: Some(ActivitySegment {
                    v: 1,
                    s: d2_mid - 300,
                    e: d2_mid + 300,
                    app: "LiveOnly.exe".into(),
                    name: "LiveOnly".into(),
                    title: String::new(),
                    proj: None,
                    dom: None,
                    src: None,
                    cat: Some(Category::Engineering),
                    cat_id: None,
                    note: None,
                    manual: false,
                    state: daydial_core::model::SegmentState::Active,
                    path_id: None,
                }),
                today_active_secs: 300,
                ..LiveState::default()
            })
            .unwrap();

        // --before d2 must detect d1 from the cross-midnight live checkpoint even though live.date == d2
        let before_days = preview_purge_affected_days(&store, None, None, Some(d2)).unwrap();
        assert_eq!(before_days.len(), 1);
        assert!(before_days.contains(&d1));

        // --date d1 must also detect d1
        let date_days = preview_purge_affected_days(&store, None, Some(d1), None).unwrap();
        assert_eq!(date_days.len(), 1);
        assert!(date_days.contains(&d1));

        // --app LiveOnly.exe must detect both d1 and d2
        let app_days = preview_purge_affected_days(&store, Some("liveonly.exe"), None, None).unwrap();
        assert_eq!(app_days.len(), 2);
        assert!(app_days.contains(&d1) && app_days.contains(&d2));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_backup_subcommand_parses_creates_valid_zip_and_refuses_demo() {
        let parsed = parse_args_from(["backup", "--out", "my-backup.zip", "--json"]);
        assert_eq!(
            parsed.mode,
            RunMode::Cli(CliCommand::Backup {
                out: Some(PathBuf::from("my-backup.zip")),
            })
        );
        assert!(parsed.json);

        let parsed_pos = parse_args_from(["backup", "positional.zip"]);
        assert_eq!(
            parsed_pos.mode,
            RunMode::Cli(CliCommand::Backup {
                out: Some(PathBuf::from("positional.zip")),
            })
        );

        let tmp = std::env::temp_dir().join(format!("daydial-cli-backup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = DataStore::open(DataDir::resolve(Some(tmp.clone()), false));
        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(d);
        store
            .append_segments(&[ActivitySegment {
                v: 1,
                s: d0 + 36_000,
                e: d0 + 37_800,
                app: "Code.exe".into(),
                name: "VS Code".into(),
                title: "lib.rs - daydial".into(),
                proj: Some("daydial".into()),
                dom: None,
                src: None,
                cat: Some(Category::Engineering),
                cat_id: None,
                note: None,
                manual: false,
                state: SegmentState::Active,
                path_id: None,
            }])
            .unwrap();

        let zip_path = tmp.join("out").join("snapshot.zip");
        let mut demo_opts = AppOptions::default();
        demo_opts.demo = true;
        demo_opts.data_dir = Some(tmp.clone());
        assert_eq!(run_backup(&demo_opts, Some(&zip_path)), 2);
        assert!(!zip_path.exists());

        let mut real_opts = AppOptions::default();
        real_opts.data_dir = Some(tmp.clone());
        real_opts.json = true;
        assert_eq!(run_backup(&real_opts, Some(&zip_path)), 0);
        let bytes = std::fs::read(&zip_path).expect("backup zip readable");
        assert!(bytes.starts_with(b"PK\x03\x04"), "missing ZIP local header magic");
        assert!(bytes.len() >= 22);
        assert_eq!(&bytes[bytes.len() - 22..bytes.len() - 18], b"PK\x05\x06");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_sensitive_project_lock_masks_today_csv_report_and_shows_focus_sprints() {
        let tmp = std::env::temp_dir().join(format!(
            "daydial-cli-sensitive-lock-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = DataStore::open(DataDir::resolve(Some(tmp.clone()), false));
        let mut rules = RulesConfig::default();
        rules.projects.push(ProjectMeta {
            name: "SecretClientAlpha".into(),
            category: Category::Engineering,
            category_id: None,
            sensitive: true,
            aliases: vec!["client-alpha-secret".into()],
        });
        store.save_rules(&rules).unwrap();

        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(d);
        store
            .append_segments(&[
                ActivitySegment {
                    v: 1,
                    s: d0 + 36_000,
                    e: d0 + 37_800,
                    app: "Code.exe".into(),
                    name: "VS Code".into(),
                    title: "SecretContract.rs - client-alpha-secret - Visual Studio Code".into(),
                    proj: Some("client-alpha-secret".into()),
                    dom: Some("secret-portal.internal".into()),
                    src: None,
                    cat: Some(Category::Engineering),
                    cat_id: None,
                    note: None,
                    manual: false,
                    state: SegmentState::Active,
                    path_id: None,
                },
                ActivitySegment {
                    v: 1,
                    s: d0 + 38_000,
                    e: d0 + 39_800,
                    app: "Code.exe".into(),
                    name: "VS Code".into(),
                    title: "README.md - PublicOpenSource - Visual Studio Code".into(),
                    proj: Some("PublicOpenSource".into()),
                    dom: None,
                    src: None,
                    cat: Some(Category::Engineering),
                    cat_id: None,
                    note: None,
                    manual: false,
                    state: SegmentState::Active,
                    path_id: None,
                },
            ])
            .unwrap();
        store
            .append_focus_session(
                d,
                &FocusSessionRecord {
                    id: "fs-cli-1".into(),
                    start_unix: d0 + 38_000,
                    end_unix: d0 + 39_500,
                    planned_secs: 1500,
                    actual_secs: 1500,
                    distractions: 1,
                    completed: true,
                    project: Some("PublicOpenSource".into()),
                },
            )
            .unwrap();

        let mut opts = AppOptions::default();
        opts.data_dir = Some(tmp.clone());
        opts.date = Some(d);
        opts.privacy = Some(false);

        let (snap, _) = load_cli_snapshot(&opts, false);
        let mut redactor = Redactor::for_export(false, LanguageMode::Zh, &snap.rules);
        let today_text = format_today_text(&snap, None, &mut redactor);
        assert!(
            today_text.contains("Focus Sprints: 1 completed"),
            "today output should display completed focus sprints: {today_text}"
        );
        assert!(
            today_text.contains("PublicOpenSource"),
            "non-sensitive project should remain visible when global privacy is OFF"
        );
        assert!(
            !today_text.contains("SecretClientAlpha") && !today_text.contains("client-alpha-secret"),
            "sensitive project leaked in today output with global privacy OFF: {today_text}"
        );

        let csv_path = tmp.join("out.csv");
        assert_eq!(run_export(&opts, ExportFormat::Csv, ReportScope::Daily, Some(&csv_path)), 0);
        let csv = std::fs::read_to_string(&csv_path).unwrap();
        assert!(csv.contains("PublicOpenSource"));
        for secret in ["SecretClientAlpha", "client-alpha-secret", "SecretContract.rs", "secret-portal.internal"] {
            assert!(!csv.contains(secret), "CSV leaked sensitive token '{secret}': {csv}");
        }

        let md_path = tmp.join("out.md");
        assert_eq!(
            run_report(&opts, ReportScope::Daily, ReportVerbosity::Detailed, false, Some(&md_path)),
            0
        );
        let md = std::fs::read_to_string(&md_path).unwrap();
        assert!(md.contains("PublicOpenSource"));
        assert!(!md.contains("SecretClientAlpha") && !md.contains("client-alpha-secret"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_csv_export_honors_manual_sensitive_project_override_over_conflicting_rule() {
        use daydial_core::model::{MatchRule, ProjectMeta, SegmentState};
        use daydial_core::rules::default_rules_config;

        let tmp = std::env::temp_dir().join(format!(
            "daydial-cli-csv-override-test-{}-{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = DataStore::open(DataDir::resolve(Some(tmp.clone()), false));

        let mut rules = default_rules_config();
        rules.projects.push(ProjectMeta {
            name: "PublicRepo".into(),
            category: Category::Engineering,
            category_id: None,
            sensitive: false,
            aliases: vec!["public-repo".into()],
        });
        rules.projects.push(ProjectMeta {
            name: "StealthClient".into(),
            category: Category::Engineering,
            category_id: None,
            sensitive: true,
            aliases: vec!["stealth-nda".into()],
        });
        // Conflicting rule assigning all Code.exe windows to non-sensitive `PublicRepo`
        rules.rules.push(MatchRule {
            id: "usr-code-public-default".into(),
            priority: 400,
            enabled: true,
            builtin: false,
            match_app: vec!["Code.exe".into()],
            match_domain: vec![],
            match_title_contains: vec![],
            match_path: vec![],
            exclude_app: vec![],
            exclude_domain: vec![],
            exclude_title_contains: vec![],
            exclude_path: vec![],
            assign_category: Category::Engineering,
            category_id: None,
            assign_project: Some("PublicRepo".into()),
            mark_distraction: Some(false),
        });
        store.save_rules(&rules).unwrap();

        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let d0 = local_day_start_unix(d);
        store
            .append_segments(&[
                ActivitySegment {
                    v: 1,
                    s: d0 + 36_000,
                    e: d0 + 37_800,
                    app: "Code.exe".into(),
                    name: "VS Code".into(),
                    title: "StealthBidPricing.xlsx - PublicRepo - Visual Studio Code".into(),
                    proj: Some("PublicRepo".into()),
                    dom: Some("vault.stealth-client.internal".into()),
                    src: None,
                    cat: Some(Category::Engineering),
                    cat_id: None,
                    note: None,
                    manual: false,
                    state: SegmentState::Active,
                    path_id: None,
                },
                ActivitySegment {
                    v: 1,
                    s: d0 + 38_000,
                    e: d0 + 39_800,
                    app: "Code.exe".into(),
                    name: "VS Code".into(),
                    title: "main.rs - PublicRepo - Visual Studio Code".into(),
                    proj: Some("PublicRepo".into()),
                    dom: None,
                    src: None,
                    cat: Some(Category::Engineering),
                    cat_id: None,
                    note: None,
                    manual: false,
                    state: SegmentState::Active,
                    path_id: None,
                },
            ])
            .unwrap();

        // Manually reassign [10:00, 10:30) to sensitive project alias WITHOUT changing category
        store
            .append_day_annotation(
                d,
                &DayAnnotation::SegmentOverride {
                    v: 1,
                    s: d0 + 36_000,
                    e: d0 + 37_800,
                    category: None,
                    category_id: None,
                    project: Some("stealth-nda".into()),
                    note: Some("Confidential pricing breakdown".into()),
                    updated_at: d0 + 40_000,
                },
            )
            .unwrap();

        let mut opts = AppOptions::default();
        opts.data_dir = Some(tmp.clone());
        opts.date = Some(d);
        opts.privacy = Some(false);

        let csv_path = tmp.join("override.csv");
        assert_eq!(
            run_export(&opts, ExportFormat::Csv, ReportScope::Daily, Some(&csv_path)),
            0
        );
        let csv = std::fs::read_to_string(&csv_path).unwrap();
        assert!(
            csv.contains("PublicRepo") && csv.contains("main.rs - PublicRepo"),
            "unmodified public segment must stay readable:\n{csv}"
        );
        for secret in [
            "StealthClient",
            "stealth-nda",
            "StealthBidPricing",
            "vault.stealth-client.internal",
            "Confidential pricing breakdown",
        ] {
            assert!(
                !csv.to_lowercase().contains(&secret.to_lowercase()),
                "CLI CSV export leaked sensitive token `{secret}` when overridden over a rule:\n{csv}"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_today_english_and_privacy_localize_and_redact_categories() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let custom = daydial_core::rules::create_custom_category(
            &mut snap.rules,
            "私密课题",
            "emerald",
            daydial_core::model::FocusRole::Deep,
        );
        if let Some(p) = snap.day.projects.first_mut() {
            p.category_id = Some(custom.id.clone());
        }

        // English output uses localized built-in category labels & tags
        snap.config.language = LanguageMode::En;
        let mut r_en = Redactor::new(false, LanguageMode::En);
        let out_en = format_today_text(&snap, None, &mut r_en);
        assert!(
            out_en.contains("Coding") || out_en.contains("Research") || out_en.contains("Writing"),
            "expected English category labels in:\n{out_en}"
        );
        assert!(!out_en.contains("工程与代码"));
        assert!(!out_en.contains("[分心"));
        assert!(out_en.contains("私密课题"));

        // Privacy mode masks custom category names cleanly
        snap.config.privacy_mode = true;
        let mut r_priv = Redactor::new(true, LanguageMode::En);
        let out_priv = format_today_text(&snap, None, &mut r_priv);
        assert!(
            !out_priv.contains("私密课题"),
            "CLI today under privacy mode leaked custom category:\n{out_priv}"
        );
        assert!(out_priv.contains("Category "));
    }
}
