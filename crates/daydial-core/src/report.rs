//! Crisp Daily & Weekly Markdown standup report generator (`Compact`, `Standard`, `Detailed`)
//! and privacy-aware CSV / JSON exporters.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::analytics::{format_hhmm, format_time_window};
use crate::model::{
    ActivitySegment, Category, DaySummary, HeatmapDay, LanguageMode, PeriodSummary, ReportScope,
    ReportVerbosity, RhythmSummary,
};
use crate::privacy::Redactor;

/// Three standup report detail tiers (`Compact` / `Standard` / `Detailed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReportStyle {
    Compact,
    #[default]
    Standard,
    Detailed,
}

impl From<ReportVerbosity> for ReportStyle {
    fn from(v: ReportVerbosity) -> Self {
        match v {
            ReportVerbosity::Compact => Self::Compact,
            ReportVerbosity::Detailed => Self::Detailed,
        }
    }
}

/// Format duration following `docs/DESIGN.md` Section 2.3 (`6h 42m`, `1h 05m`, `47m`, `<1m`).
pub fn format_duration(secs: u32) -> String {
    if secs == 0 {
        return "0m".to_string();
    }
    if secs < 60 {
        return "<1m".to_string();
    }
    let total_mins = (secs + 30) / 60;
    let h = total_mins / 60;
    let m = total_mins % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m")
    }
}

/// Compact badge duration (`87m` under 100m, `1h 42m` at >= 100m).
pub fn format_duration_badge(secs: u32) -> String {
    if secs < 60 {
        return "<1m".to_string();
    }
    let total_mins = (secs + 30) / 60;
    if total_mins < 100 {
        format!("{total_mins}m")
    } else {
        format!("{}h {:02}m", total_mins / 60, total_mins % 60)
    }
}

/// Human-readable Chinese Focus Quality grade (`docs/DESIGN.md` View 1 Col 4).
pub fn focus_grade_zh(score: u8) -> &'static str {
    match score {
        80..=100 => "高度专注",
        65..=79 => "稳健推进",
        45..=64 => "轻度碎片",
        _ => "频繁打断",
    }
}

/// Localize built-in Chinese tool/source display labels for English Markdown reports
/// without altering internal stored models or Chinese report output.
fn localize_label_en(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim();
    match trimmed {
        "终端" => Cow::Borrowed("Terminal"),
        "离线活动" => Cow::Borrowed("Offline Activity"),
        _ => {
            if let Some(rest) = trimmed.strip_prefix("终端 · ") {
                Cow::Owned(format!("Terminal · {rest}"))
            } else {
                Cow::Borrowed(raw)
            }
        }
    }
}

/// Human-readable English Focus Quality grade.
pub fn focus_grade_en(score: u8) -> &'static str {
    match score {
        80..=100 => "Deep Flow",
        65..=79 => "Steady Focus",
        45..=64 => "Mild Fragmentation",
        _ => "High Fragmentation",
    }
}

/// Generate a paste-ready Markdown Daily or Weekly standup report.
/// Strictly respects `redactor` whenever Privacy Mode (`P`) is enabled.
pub fn generate_markdown_report(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    scope: ReportScope,
    verbosity: ReportVerbosity,
    redactor: &mut Redactor,
    lang: LanguageMode,
) -> String {
    generate_markdown_report_styled(day, rhythm, scope, verbosity.into(), redactor, lang)
}

/// Generate a Markdown standup report with explicit `ReportStyle` (`Compact`, `Standard`, `Detailed`).
pub fn generate_markdown_report_styled(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    scope: ReportScope,
    style: ReportStyle,
    redactor: &mut Redactor,
    lang: LanguageMode,
) -> String {
    let privacy = redactor.is_enabled();
    if privacy {
        // Seed redactor in project rank order so aliases match Dashboard / SVG Card identically
        let seed_names: Vec<&str> = day.projects.iter().map(|p| p.name.as_str()).collect();
        redactor.seed_projects(seed_names);
    }

    let effective_day: Cow<'_, DaySummary> = if privacy {
        Cow::Owned(redactor.redact_day_summary(day))
    } else {
        Cow::Borrowed(day)
    };

    let is_en = matches!(lang, LanguageMode::En);
    match scope {
        ReportScope::Daily => {
            if is_en {
                render_daily_en(&effective_day, style, privacy)
            } else {
                render_daily_zh(&effective_day, style, privacy)
            }
        }
        ReportScope::Weekly => {
            // Only redact/clone RhythmSummary when actually generating a Weekly report!
            let effective_rhythm: Cow<'_, RhythmSummary> = if privacy {
                Cow::Owned(redactor.redact_rhythm_summary(rhythm))
            } else {
                Cow::Borrowed(rhythm)
            };
            if is_en {
                render_weekly_en(&effective_day, &effective_rhythm, style, privacy)
            } else {
                render_weekly_zh(&effective_day, &effective_rhythm, style, privacy)
            }
        }
    }
}

fn render_daily_zh(day: &DaySummary, style: ReportStyle, privacy: bool) -> String {
    let mut out = String::with_capacity(1024);
    let badge = if privacy { " [已脱敏]" } else { "" };
    out.push_str(&format!("## {} 专注日报{badge}\n\n", day.date));

    if day.active_secs == 0 {
        out.push_str("- 今日暂无活动记录。\n");
        return out;
    }

    let deep_pct = pct(day.deep_focus_secs, day.active_secs);
    let avg_mins = day.avg_focus_span_secs as f64 / 60.0;

    out.push_str(&format!(
        "- 活跃时长：{} · 深度专注 {}（{}%）\n",
        format_duration(day.active_secs),
        format_duration(day.deep_focus_secs),
        deep_pct
    ));

    if let Some(ref best) = day.longest_deep {
        let win = format_time_window(best.start_sod, best.end_sod);
        let proj_tail = match best.primary_project.as_deref() {
            Some(p) if !p.is_empty() => format!("（{p}）"),
            _ => String::new(),
        };
        out.push_str(&format!(
            "- 最长连续：{win} · {}{proj_tail}\n",
            format_duration_badge(best.focus_secs)
        ));
    } else {
        out.push_str("- 最长连续：暂无达标深度专注块\n");
    }

    out.push_str(&format!(
        "- 切屏节奏：切换 {} 次（分心 {} 次）· 平均专注 {:.1}m\n",
        day.context_switches,
        day.focus_interruptions,
        avg_mins
    ));

    // Top 3 Projects
    if !day.projects.is_empty() {
        out.push_str("\n### 主要项目投入\n");
        let limit = match style {
            ReportStyle::Compact => 3,
            ReportStyle::Standard => 4,
            ReportStyle::Detailed => 6,
        };
        for p in day.projects.iter().take(limit) {
            out.push_str(&format!(
                "- **{}**：{}（深度 {} · {}%）\n",
                p.name,
                format_duration(p.total_secs),
                format_duration(p.deep_secs),
                p.share_pct
            ));
        }
    }

    // Standard & Detailed: Deep Focus Blocks
    if matches!(style, ReportStyle::Standard | ReportStyle::Detailed) && !day.deep_blocks.is_empty()
    {
        out.push_str("\n### 深度专注区块\n");
        for b in &day.deep_blocks {
            let win = format_time_window(b.start_sod, b.end_sod);
            let proj = b
                .primary_project
                .as_deref()
                .unwrap_or(b.primary_category.label_zh());
            out.push_str(&format!(
                "- `{win}` · **{}** · {}（{}）\n",
                format_duration_badge(b.focus_secs),
                proj,
                b.primary_category.label_zh()
            ));
        }
    }

    // Standard & Detailed: Fragmentation insight
    if matches!(style, ReportStyle::Standard | ReportStyle::Detailed) {
        out.push_str("\n### 碎片化与节奏洞察\n");
        out.push_str(&format!(
            "- 有效切换 {} 次（其中专注被打断 {} 次，分心消耗 {}）；同项目工具协作切换 {} 次已自动豁免。\n",
            day.context_switches,
            day.focus_interruptions,
            format_duration(day.distraction_secs),
            day.intra_project_hops
        ));
        if day.meeting_secs > 0 || day.passive_media_secs > 0 {
            out.push_str(&format!(
                "- 会议与影音防护：会议 {} · 影音学习 {} · 离开/锁屏 {}。\n",
                format_duration(day.meeting_secs),
                format_duration(day.passive_media_secs),
                format_duration(day.away_secs)
            ));
        }
        out.push_str(&format!("- 节奏建议：{}\n", fragmentation_insight_zh(day)));
    }

    // Detailed: Category & Top App Breakdown
    if matches!(style, ReportStyle::Detailed) {
        let mut cats: Vec<(Category, u32)> = day
            .category_secs
            .iter()
            .filter(|(c, secs)| !c.is_idle() && **secs > 0)
            .map(|(&c, &s)| (c, s))
            .collect();
        cats.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if !cats.is_empty() {
            out.push_str("\n### 分类时间分布\n");
            for (c, secs) in cats {
                out.push_str(&format!(
                    "- {}：{}（{}%）\n",
                    c.label_zh(),
                    format_duration(secs),
                    pct(secs, day.active_secs)
                ));
            }
        }
        if !day.apps.is_empty() {
            out.push_str("\n### 高频应用（Top 5）\n");
            for app in day.apps.iter().take(5) {
                let tag = if app.is_distraction {
                    if app.switches > 0 {
                        format!(" · 分心切入 ×{}", app.switches)
                    } else {
                        " · 分心".to_string()
                    }
                } else if app.is_passive_media {
                    " · 会议/影音".to_string()
                } else {
                    String::new()
                };
                out.push_str(&format!(
                    "- {}：{}{tag}\n",
                    app.display_name,
                    format_duration(app.total_secs)
                ));
            }
        }
    }

    out
}

fn render_daily_en(day: &DaySummary, style: ReportStyle, privacy: bool) -> String {
    let mut out = String::with_capacity(1024);
    let badge = if privacy { " [Privacy Mode]" } else { "" };
    out.push_str(&format!("## {} Daily Focus Report{badge}\n\n", day.date));

    if day.active_secs == 0 {
        out.push_str("- No tracked activity recorded for this day.\n");
        return out;
    }

    let deep_pct = pct(day.deep_focus_secs, day.active_secs);
    let avg_mins = day.avg_focus_span_secs as f64 / 60.0;

    out.push_str(&format!(
        "- **Active Time**: {} · Deep Focus {} ({}%)\n",
        format_duration(day.active_secs),
        format_duration(day.deep_focus_secs),
        deep_pct
    ));

    if let Some(ref best) = day.longest_deep {
        let win = format_time_window(best.start_sod, best.end_sod);
        let proj_tail = match best.primary_project.as_deref() {
            Some(p) if !p.is_empty() => format!(" ({p})"),
            _ => String::new(),
        };
        out.push_str(&format!(
            "- **Longest Deep Block**: {win} · {}{proj_tail}\n",
            format_duration_badge(best.focus_secs)
        ));
    } else {
        out.push_str("- **Longest Deep Block**: None\n");
    }

    out.push_str(&format!(
        "- **Focus Cadence**: {} switches ({} distractions) · {:.1}m avg focus span\n",
        day.context_switches,
        day.focus_interruptions,
        avg_mins
    ));

    if !day.projects.is_empty() {
        out.push_str("\n### Top Projects\n");
        let limit = match style {
            ReportStyle::Compact => 3,
            ReportStyle::Standard => 4,
            ReportStyle::Detailed => 6,
        };
        for p in day.projects.iter().take(limit) {
            out.push_str(&format!(
                "- **{}**: {} (Deep {} · {}%)\n",
                p.name,
                format_duration(p.total_secs),
                format_duration(p.deep_secs),
                p.share_pct
            ));
        }
    }

    if matches!(style, ReportStyle::Standard | ReportStyle::Detailed) && !day.deep_blocks.is_empty()
    {
        out.push_str("\n### Deep Focus Blocks\n");
        for b in &day.deep_blocks {
            let win = format_time_window(b.start_sod, b.end_sod);
            let proj = b
                .primary_project
                .as_deref()
                .unwrap_or(b.primary_category.label_en());
            out.push_str(&format!(
                "- `{win}` · **{}** · {} ({})\n",
                format_duration_badge(b.focus_secs),
                proj,
                b.primary_category.label_en()
            ));
        }
    }

    if matches!(style, ReportStyle::Standard | ReportStyle::Detailed) {
        out.push_str("\n### Fragmentation & Flow Insight\n");
        out.push_str(&format!(
            "- {} context switches ({} focus interruptions, {} distraction time); {} intra-project tool hops exempted.\n",
            day.context_switches,
            day.focus_interruptions,
            format_duration(day.distraction_secs),
            day.intra_project_hops
        ));
        out.push_str(&format!("- Insight: {}\n", fragmentation_insight_en(day)));
    }

    if matches!(style, ReportStyle::Detailed) && !day.apps.is_empty() {
        out.push_str("\n### Top Applications\n");
        for app in day.apps.iter().take(5) {
            out.push_str(&format!(
                "- {}: {} ({})\n",
                localize_label_en(&app.display_name),
                format_duration(app.total_secs),
                app.category.label_en()
            ));
        }
    }

    out
}

fn render_weekly_zh(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    style: ReportStyle,
    privacy: bool,
) -> String {
    let recent = recent_seven_days(rhythm);
    if recent.is_empty() {
        return render_daily_zh(day, style, privacy);
    }

    let badge = if privacy { " [已脱敏]" } else { "" };
    let first = &recent[0].date;
    let last = &recent[recent.len() - 1].date;
    let agg = aggregate_week(&recent);

    let mut out = String::with_capacity(1024);
    out.push_str(&format!("## {first} – {last} 专注周报{badge}\n\n"));
    out.push_str(&format!(
        "- 本周活跃：{} · 深度专注 {}（{}% · 活跃 {} 天）\n",
        format_duration(agg.active_secs),
        format_duration(agg.deep_secs),
        pct(agg.deep_secs, agg.active_secs),
        agg.active_days
    ));
    if let Some((ref d_str, secs, s_sod, e_sod)) = agg.best_block {
        out.push_str(&format!(
            "- 最长单次专注：{d_str} {} · {}\n",
            format_time_window(s_sod, e_sod),
            format_duration_badge(secs)
        ));
    }
    out.push_str(&format!(
        "- 节奏统计：连续达标 {} 天 · 日均切换 {} 次 · 黄金时段 {:02}:00–{:02}:00\n",
        rhythm.current_streak_days,
        agg.avg_daily_switches,
        rhythm.golden_window_start_hour,
        rhythm.golden_window_end_hour
    ));

    if !agg.top_projects.is_empty() {
        out.push_str("\n### 本周主要项目投入\n");
        for (name, secs) in agg.top_projects.iter().take(3) {
            out.push_str(&format!(
                "- **{name}**：{}（{}%）\n",
                format_duration(*secs),
                pct(*secs, agg.active_secs)
            ));
        }
    }

    if matches!(style, ReportStyle::Standard | ReportStyle::Detailed) {
        out.push_str("\n### 每日节奏明细\n");
        for d in &recent {
            if d.active_secs == 0 {
                out.push_str(&format!("- `{}`：休整日\n", d.date));
            } else {
                out.push_str(&format!(
                    "- `{}`：活跃 {} · 深度 {}（{}%）· 切换 {} 次\n",
                    d.date,
                    format_duration(d.active_secs),
                    format_duration(d.deep_focus_secs),
                    pct(d.deep_focus_secs, d.active_secs),
                    d.context_switches
                ));
            }
        }
    }

    out
}

fn render_weekly_en(
    day: &DaySummary,
    rhythm: &RhythmSummary,
    style: ReportStyle,
    privacy: bool,
) -> String {
    let recent = recent_seven_days(rhythm);
    if recent.is_empty() {
        return render_daily_en(day, style, privacy);
    }

    let badge = if privacy { " [Privacy Mode]" } else { "" };
    let first = &recent[0].date;
    let last = &recent[recent.len() - 1].date;
    let agg = aggregate_week(&recent);

    let mut out = String::with_capacity(1024);
    out.push_str(&format!("## {first} – {last} Weekly Focus Report{badge}\n\n"));
    out.push_str(&format!(
        "- **Total Active**: {} · Deep Focus {} ({}% across {} active days)\n",
        format_duration(agg.active_secs),
        format_duration(agg.deep_secs),
        pct(agg.deep_secs, agg.active_secs),
        agg.active_days
    ));
    if let Some((ref d_str, secs, s_sod, e_sod)) = agg.best_block {
        out.push_str(&format!(
            "- **Longest Deep Block**: {d_str} {} · {}\n",
            format_time_window(s_sod, e_sod),
            format_duration_badge(secs)
        ));
    }
    out.push_str(&format!(
        "- **Focus Cadence**: {}d streak · {} avg switches/day · Peak window {:02}:00–{:02}:00\n",
        rhythm.current_streak_days,
        agg.avg_daily_switches,
        rhythm.golden_window_start_hour,
        rhythm.golden_window_end_hour
    ));

    if !agg.top_projects.is_empty() {
        out.push_str("\n### Top Projects\n");
        for (name, secs) in agg.top_projects.iter().take(3) {
            out.push_str(&format!(
                "- **{name}**: {} ({}%)\n",
                format_duration(*secs),
                pct(*secs, agg.active_secs)
            ));
        }
    }

    if matches!(style, ReportStyle::Standard | ReportStyle::Detailed) {
        out.push_str("\n### Daily Breakdown\n");
        for d in &recent {
            if d.active_secs == 0 {
                out.push_str(&format!("- `{}`: Rest day\n", d.date));
            } else {
                out.push_str(&format!(
                    "- `{}`: Active {} · Deep {} ({}%) · {} switches\n",
                    d.date,
                    format_duration(d.active_secs),
                    format_duration(d.deep_focus_secs),
                    pct(d.deep_focus_secs, d.active_secs),
                    d.context_switches
                ));
            }
        }
    }

    out
}

struct WeekAggregate {
    active_secs: u32,
    deep_secs: u32,
    active_days: usize,
    avg_daily_switches: u32,
    best_block: Option<(String, u32, u32, u32)>,
    top_projects: Vec<(String, u32)>,
}

fn recent_seven_days(rhythm: &RhythmSummary) -> Vec<&HeatmapDay> {
    if rhythm.heatmap.len() >= 7 {
        rhythm.heatmap[rhythm.heatmap.len() - 7..].iter().collect()
    } else {
        rhythm.heatmap.iter().collect()
    }
}

fn aggregate_week(days: &[&HeatmapDay]) -> WeekAggregate {
    let mut active_secs: u32 = 0;
    let mut deep_secs: u32 = 0;
    let mut active_days = 0usize;
    let mut total_switches: u32 = 0;
    let mut best_block: Option<(String, u32, u32, u32)> = None;
    let mut proj_map: BTreeMap<String, u32> = BTreeMap::new();

    for d in days {
        active_secs = active_secs.saturating_add(d.active_secs);
        deep_secs = deep_secs.saturating_add(d.deep_focus_secs);
        if d.active_secs > 0 {
            active_days += 1;
            total_switches = total_switches.saturating_add(d.context_switches);
        }
        if d.longest_deep_secs > 0 {
            let replace = best_block
                .as_ref()
                .is_none_or(|b| d.longest_deep_secs >= b.1);
            if replace {
                best_block = Some((
                    d.date.clone(),
                    d.longest_deep_secs,
                    d.longest_deep_start_sod,
                    d.longest_deep_end_sod,
                ));
            }
        }
        for (p, s) in &d.top_projects {
            *proj_map.entry(p.clone()).or_insert(0) += *s;
        }
    }

    let mut top_projects: Vec<(String, u32)> = proj_map.into_iter().collect();
    top_projects.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let avg_daily_switches = if active_days > 0 {
        (total_switches + (active_days as u32) / 2) / (active_days as u32)
    } else {
        0
    };

    WeekAggregate {
        active_secs,
        deep_secs,
        active_days,
        avg_daily_switches,
        best_block,
        top_projects,
    }
}

fn fragmentation_insight_zh(day: &DaySummary) -> String {
    let deep_pct = pct(day.deep_focus_secs, day.active_secs);
    let peak_switch_hour = day
        .hourly_switches
        .iter()
        .enumerate()
        .max_by_key(|&(_, &cnt)| cnt)
        .filter(|&(_, &cnt)| cnt >= 4)
        .map(|(h, cnt)| (h as u32, *cnt));

    if deep_pct >= 55 && day.focus_interruptions <= 8 {
        if let Some((h, cnt)) = peak_switch_hour {
            format!(
                "整体深度专注节奏稳健，仅 {:02}:00–{:02}:00 出现短暂集中切换（{cnt} 次），适合将消息集中处理。",
                h,
                (h + 1).min(24)
            )
        } else {
            "全天保持良好连续专注节奏，分心打断较少。".to_string()
        }
    } else if let Some((h, cnt)) = peak_switch_hour {
        format!(
            "{:02}:00–{:02}:00 为碎片切换高峰（{cnt} 次），建议将该时段设为集中回复窗口以保护上午/下午深度块。",
            h,
            (h + 1).min(24)
        )
    } else if day.deep_blocks.is_empty() {
        "今日尚未形成 ≥ 25 分钟连续深度专注块，建议开启免打扰完成至少一段完整工作流。".to_string()
    } else {
        format!(
            "已完成 {} 段深度专注（最长 {}），减少即时聊天切入可进一步延长连续专注时长。",
            day.deep_blocks.len(),
            day.longest_deep
                .as_ref()
                .map_or_else(|| "0m".into(), |b| format_duration_badge(b.focus_secs))
        )
    }
}

fn fragmentation_insight_en(day: &DaySummary) -> String {
    let deep_pct = pct(day.deep_focus_secs, day.active_secs);
    let peak_switch_hour = day
        .hourly_switches
        .iter()
        .enumerate()
        .max_by_key(|&(_, &cnt)| cnt)
        .filter(|&(_, &cnt)| cnt >= 4)
        .map(|(h, cnt)| (h as u32, *cnt));

    if deep_pct >= 55 && day.focus_interruptions <= 8 {
        if let Some((h, cnt)) = peak_switch_hour {
            format!(
                "Steady deep-focus cadence overall; context switching clustered around {} ({cnt} switches).",
                format_hhmm(h * 3600)
            )
        } else {
            "Sustained deep-focus rhythm with minimal interruptions throughout the day.".to_string()
        }
    } else if let Some((h, cnt)) = peak_switch_hour {
        format!(
            "Peak fragmentation occurred around {}–{} ({cnt} switches); batching chat replies can protect deep blocks.",
            format_hhmm(h * 3600),
            format_hhmm(((h + 1) * 3600).min(86_399))
        )
    } else {
        "Aim for uninterrupted 25m+ deep work blocks by batching messaging checks.".to_string()
    }
}

fn pct(part: u32, total: u32) -> u8 {
    if total == 0 {
        return 0;
    }
    ((part as u64 * 100 + total as u64 / 2) / total as u64).min(100) as u8
}

/// Export raw segments as RFC 4180 CSV, strictly respecting Privacy Mode (`redactor`).
pub fn export_segments_csv(segments: &[ActivitySegment], redactor: &mut Redactor) -> String {
    let mut out = String::with_capacity(segments.len() * 128 + 112);
    out.push_str(
        "start_unix,end_unix,duration_secs,app,name,category,project,domain,state,title,note,manual\n",
    );
    let privacy = redactor.is_enabled();
    for seg in segments {
        let cat = seg.cat.unwrap_or(Category::Uncategorized);
        let eff: Cow<'_, ActivitySegment> = if privacy {
            Cow::Owned(redactor.redact_segment(seg, cat))
        } else {
            Cow::Borrowed(seg)
        };
        let _ = write!(out, "{},{},{},", eff.s, eff.e, eff.duration_secs());
        push_csv_escaped(&mut out, &eff.app);
        out.push(',');
        push_csv_escaped(&mut out, &eff.name);
        out.push(',');
        push_csv_escaped(&mut out, eff.cat_id.as_deref().unwrap_or_else(|| cat.id()));
        out.push(',');
        push_csv_escaped(&mut out, eff.proj.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_escaped(&mut out, eff.dom.as_deref().unwrap_or(""));
        out.push(',');
        push_csv_escaped(&mut out, eff.state.as_snake_str());
        out.push(',');
        push_csv_escaped(&mut out, &eff.title);
        out.push(',');
        push_csv_escaped(&mut out, eff.note.as_deref().unwrap_or(""));
        out.push(',');
        out.push_str(if eff.manual { "true" } else { "false" });
        out.push('\n');
    }
    out
}

#[inline]
fn push_csv_escaped(out: &mut String, field: &str) {
    if field.as_bytes().iter().any(|&b| matches!(b, b',' | b'"' | b'\n' | b'\r')) {
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

/// Export `DaySummary` as formatted JSON, applying `redactor` first when Privacy Mode is ON.
pub fn export_day_json(day: &DaySummary, redactor: &mut Redactor) -> String {
    if redactor.is_enabled() {
        let redacted = redactor.redact_day_summary(day);
        serde_json::to_string_pretty(&redacted).unwrap_or_else(|_| "{}".into())
    } else {
        serde_json::to_string_pretty(day).unwrap_or_else(|_| "{}".into())
    }
}

/// Export `PeriodSummary` (Week / Month / Custom range) as formatted JSON, strictly respecting Privacy Mode.
pub fn export_period_json(period: &PeriodSummary, redactor: &mut Redactor) -> String {
    if redactor.is_enabled() {
        let redacted = redactor.redact_period_summary(period);
        serde_json::to_string_pretty(&redacted).unwrap_or_else(|_| "{}".into())
    } else {
        serde_json::to_string_pretty(period).unwrap_or_else(|_| "{}".into())
    }
}

/// Generate a Markdown focus report for an arbitrary inclusive date range (`PeriodSummary`).
/// Strictly respects `redactor` whenever Privacy Mode is enabled.
pub fn generate_range_markdown_report(
    period: &PeriodSummary,
    style: ReportStyle,
    redactor: &mut Redactor,
    lang: LanguageMode,
) -> String {
    let eff: Cow<'_, PeriodSummary> = if redactor.is_enabled() {
        Cow::Owned(redactor.redact_period_summary(period))
    } else {
        Cow::Borrowed(period)
    };
    let is_en = matches!(lang, LanguageMode::En);
    let priv_tag = if redactor.is_enabled() {
        if is_en {
            " [Privacy Mode]"
        } else {
            " [隐私脱敏]"
        }
    } else {
        ""
    };

    let mut out = String::with_capacity(1024);
    let deep_pct = pct(eff.deep_focus_secs, eff.active_secs);
    let avg_active = if eff.active_days > 0 {
        eff.active_secs / eff.active_days
    } else {
        0
    };
    let avg_deep = if eff.active_days > 0 {
        eff.deep_focus_secs / eff.active_days
    } else {
        0
    };

    if is_en {
        let _ = writeln!(
            out,
            "# Focus Range Report · {} – {}{priv_tag}\n",
            eff.start_date, eff.end_date
        );
        if eff.active_secs == 0 {
            let _ = writeln!(out, "No tracked activity recorded in this date range.");
            return out;
        }
        let _ = writeln!(
            out,
            "- **Span**: {} active / {} total days · **Active**: {} (avg {}/day) · **Deep Focus**: {} ({deep_pct}%, avg {}/day)",
            eff.active_days,
            eff.days_count,
            format_duration(eff.active_secs),
            format_duration(avg_active),
            format_duration(eff.deep_focus_secs),
            format_duration(avg_deep),
        );
        if let Some(ref best) = eff.longest_deep_block {
            let date_lbl = eff.longest_deep_date.as_deref().unwrap_or(&eff.end_date);
            let win = format_time_window(best.start_sod, best.end_sod);
            let proj_part = best
                .primary_project
                .as_deref()
                .map(|p| format!(" ({p})"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "- **Longest Deep Block**: {} on {date_lbl} ({win}){proj_part} · **Switches**: {} ({} interruptions)",
                format_duration_badge(best.focus_secs),
                eff.context_switches,
                eff.focus_interruptions
            );
        } else {
            let _ = writeln!(
                out,
                "- **Context Switches**: {} ({} interruptions)",
                eff.context_switches, eff.focus_interruptions
            );
        }
        if !eff.projects.is_empty() {
            let limit = match style {
                ReportStyle::Compact => 4,
                ReportStyle::Standard => 6,
                ReportStyle::Detailed => 10,
            };
            let _ = writeln!(out, "\n## Projects\n");
            for p in eff.projects.iter().take(limit) {
                let srcs = if p.sources.is_empty() {
                    String::new()
                } else {
                    let mapped: Vec<Cow<'_, str>> =
                        p.sources.iter().map(|s| localize_label_en(s)).collect();
                    format!(" · {}", mapped.join(" / "))
                };
                let _ = writeln!(
                    out,
                    "- **{}** — {} ({}%, Deep {}){srcs}",
                    p.name,
                    format_duration(p.total_secs),
                    p.share_pct,
                    format_duration(p.deep_secs),
                );
            }
        }
        if style != ReportStyle::Compact && !eff.daily_bars.is_empty() {
            let _ = writeln!(out, "\n## Daily Breakdown\n");
            let _ = writeln!(out, "| Date | Active | Deep Focus | Distraction |");
            let _ = writeln!(out, "|---|---:|---:|---:|");
            for bar in &eff.daily_bars {
                if bar.active_secs == 0 && eff.daily_bars.len() > 14 {
                    continue;
                }
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} |",
                    bar.date,
                    format_duration(bar.active_secs),
                    format_duration(bar.deep_secs),
                    format_duration(bar.distraction_secs),
                );
            }
        }
        if style == ReportStyle::Detailed && !eff.apps.is_empty() {
            let _ = writeln!(out, "\n## Top Apps & Sites\n");
            for a in eff.apps.iter().take(8) {
                let _ = writeln!(
                    out,
                    "- **{}** — {} ({}, {} switches)",
                    localize_label_en(&a.display_name),
                    format_duration(a.total_secs),
                    a.category.label_en(),
                    a.switches
                );
            }
        }
    } else {
        let _ = writeln!(
            out,
            "# 专注区间复盘 · {} – {}{priv_tag}\n",
            eff.start_date, eff.end_date
        );
        if eff.active_secs == 0 {
            let _ = writeln!(out, "该日期区间暂无活动记录。");
            return out;
        }
        let _ = writeln!(
            out,
            "- **区间概览**：活跃 {} / {} 天 · **总活跃**：{}（日均 {}）· **深度专注**：{}（{deep_pct}%，日均 {}）",
            eff.active_days,
            eff.days_count,
            format_duration(eff.active_secs),
            format_duration(avg_active),
            format_duration(eff.deep_focus_secs),
            format_duration(avg_deep),
        );
        if let Some(ref best) = eff.longest_deep_block {
            let date_lbl = eff.longest_deep_date.as_deref().unwrap_or(&eff.end_date);
            let win = format_time_window(best.start_sod, best.end_sod);
            let proj_part = best
                .primary_project
                .as_deref()
                .map(|p| format!("（{p}）"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "- **最长连续深度块**：{}（{date_lbl} {win}）{proj_part} · **上下文切换**：{} 次（分心打断 {} 次）",
                format_duration_badge(best.focus_secs),
                eff.context_switches,
                eff.focus_interruptions
            );
        } else {
            let _ = writeln!(
                out,
                "- **上下文切换**：{} 次（分心打断 {} 次）",
                eff.context_switches, eff.focus_interruptions
            );
        }
        if !eff.projects.is_empty() {
            let limit = match style {
                ReportStyle::Compact => 4,
                ReportStyle::Standard => 6,
                ReportStyle::Detailed => 10,
            };
            let _ = writeln!(out, "\n## 项目投入\n");
            for p in eff.projects.iter().take(limit) {
                let srcs = if p.sources.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", p.sources.join(" / "))
                };
                let _ = writeln!(
                    out,
                    "- **{}** — {}（占 {}%，深度 {}）{srcs}",
                    p.name,
                    format_duration(p.total_secs),
                    p.share_pct,
                    format_duration(p.deep_secs),
                );
            }
        }
        if style != ReportStyle::Compact && !eff.daily_bars.is_empty() {
            let _ = writeln!(out, "\n## 逐日明细\n");
            let _ = writeln!(out, "| 日期 | 活跃时长 | 深度专注 | 分心时长 |");
            let _ = writeln!(out, "|---|---:|---:|---:|");
            for bar in &eff.daily_bars {
                if bar.active_secs == 0 && eff.daily_bars.len() > 14 {
                    continue;
                }
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} |",
                    bar.date,
                    format_duration(bar.active_secs),
                    format_duration(bar.deep_secs),
                    format_duration(bar.distraction_secs),
                );
            }
        }
        if style == ReportStyle::Detailed && !eff.apps.is_empty() {
            let _ = writeln!(out, "\n## 高频应用与站点\n");
            for a in eff.apps.iter().take(8) {
                let _ = writeln!(
                    out,
                    "- **{}** — {}（{}，切换 {} 次）",
                    a.display_name,
                    format_duration(a.total_secs),
                    a.category.label_zh(),
                    a.switches
                );
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AppBreakdown, DeepFocusBlock, ProjectBreakdown, SegmentState};

    fn sample_day() -> DaySummary {
        DaySummary {
            date: "2026-12-01".into(),
            active_secs: 24_120,     // 6h 42m
            deep_focus_secs: 15_480, // 4h 18m
            distraction_secs: 1_680,
            context_switches: 28,
            focus_interruptions: 7,
            intra_project_hops: 9,
            avg_focus_span_secs: 1_440,
            focus_score: 86,
            longest_deep: Some(DeepFocusBlock {
                start_ts: 0,
                end_ts: 5220,
                start_sod: 9 * 3600 + 42 * 60,
                end_sod: 11 * 3600 + 9 * 60,
                focus_secs: 5220,
                total_span_secs: 5220,
                primary_project: Some("secret-atlas".into()),
                primary_category: Category::Engineering,
                interruption_count: 0,
            }),
            deep_blocks: vec![DeepFocusBlock {
                start_ts: 0,
                end_ts: 5220,
                start_sod: 9 * 3600 + 42 * 60,
                end_sod: 11 * 3600 + 9 * 60,
                focus_secs: 5220,
                total_span_secs: 5220,
                primary_project: Some("secret-atlas".into()),
                primary_category: Category::Engineering,
                interruption_count: 0,
            }],
            projects: vec![
                ProjectBreakdown {
                    name: "secret-atlas".into(),
                    category: Category::Engineering,
                    category_id: Some("engineering".into()),
                    total_secs: 12_000,
                    deep_secs: 9_600,
                    share_pct: 50,
                    switches: 5,
                    sources: vec!["VS Code".into()],
                    sensitive: true,
                },
                ProjectBreakdown {
                    name: "confidential-roadmap".into(),
                    category: Category::DesignWriting,
                    category_id: Some("design_writing".into()),
                    total_secs: 6_000,
                    deep_secs: 4_200,
                    share_pct: 25,
                    switches: 3,
                    sources: vec!["Obsidian".into()],
                    sensitive: true,
                },
            ],
            apps: vec![AppBreakdown {
                app_exe: "msedge.exe".into(),
                display_name: "Edge · internal.secret.dev".into(),
                domain: Some("internal.secret.dev".into()),
                category: Category::ResearchWeb,
                category_id: Some("research_web".into()),
                total_secs: 3_600,
                avg_span_secs: 900,
                switches: 4,
                is_distraction: false,
                is_passive_media: false,
                top_hint: "secret-payroll.xlsx".into(),
                project: Some("secret-atlas".into()),
            }],
            ..DaySummary::default()
        }
    }

    #[test]
    fn daily_markdown_report_renders_exact_window_and_respects_privacy_zero_leak() {
        let day = sample_day();
        let rhythm = RhythmSummary::default();

        // Normal mode includes real project name & exact 09:42–11:09 · 87m window
        let mut r_off = Redactor::new(false, LanguageMode::Zh);
        let md_open = generate_markdown_report_styled(
            &day,
            &rhythm,
            ReportScope::Daily,
            ReportStyle::Detailed,
            &mut r_off,
            LanguageMode::Zh,
        );
        assert!(md_open.contains("09:42–11:09 · 87m"));
        assert!(md_open.contains("secret-atlas"));
        assert!(md_open.contains("6h 42m"));

        // Privacy mode leaks ZERO real project names, domains, or hints!
        let mut r_on = Redactor::new(true, LanguageMode::Zh);
        let md_priv = generate_markdown_report_styled(
            &day,
            &rhythm,
            ReportScope::Daily,
            ReportStyle::Detailed,
            &mut r_on,
            LanguageMode::Zh,
        );
        assert!(md_priv.contains("09:42–11:09 · 87m"));
        assert!(md_priv.contains("项目 A"));
        assert!(md_priv.contains("项目 B"));
        for secret in ["secret-atlas", "confidential-roadmap", "internal.secret.dev", "secret-payroll"] {
            assert!(!md_priv.to_lowercase().contains(secret), "Leaked {secret} in Markdown!");
        }

        // JSON & CSV exports also strictly leak zero secrets!
        let mut r_json = Redactor::new(true, LanguageMode::En);
        let json_out = export_day_json(&day, &mut r_json);
        assert!(!json_out.to_lowercase().contains("secret-atlas"));
        assert!(!json_out.to_lowercase().contains("internal.secret.dev"));
        assert!(!json_out.to_lowercase().contains("secret-payroll"));

        let mut r_csv = Redactor::new(true, LanguageMode::En);
        let csv_out = export_segments_csv(
            &[ActivitySegment {
                v: 1,
                s: 1000,
                e: 2000,
                app: "msedge.exe".into(),
                name: "Edge · internal.secret.dev".into(),
                title: "secret-payroll.xlsx, Q4 \"Confidential\"".into(),
                proj: Some("secret-atlas".into()),
                dom: Some("internal.secret.dev".into()),
                src: None,
                cat: Some(Category::ResearchWeb),
                cat_id: None,
                note: Some("secret-board-note".into()),
                manual: false,
                state: SegmentState::Active,
            }],
            &mut r_csv,
        );
        assert!(!csv_out.to_lowercase().contains("secret-atlas"));
        assert!(!csv_out.to_lowercase().contains("internal.secret.dev"));
        assert!(!csv_out.to_lowercase().contains("secret-payroll"));
        assert!(!csv_out.to_lowercase().contains("secret-board-note"));
        assert!(csv_out.contains("Project Alpha"));
        assert!(csv_out.contains("site-01"));
        assert!(csv_out.contains("[redacted note]"));
    }

    #[test]
    fn weekly_markdown_report_zh_and_en_and_empty_day() {
        let day = sample_day();
        let rhythm = RhythmSummary {
            anchor_date: "2026-12-01".into(),
            start_date: "2026-07-15".into(),
            current_streak_days: 7,
            golden_window_start_hour: 9,
            golden_window_end_hour: 12,
            heatmap: vec![
                HeatmapDay {
                    date: "2026-11-30".into(),
                    weekday_mon0: 0,
                    active_secs: 21_600,
                    deep_focus_secs: 14_400,
                    longest_deep_secs: 4_800,
                    longest_deep_start_sod: 9 * 3600,
                    longest_deep_end_sod: 10 * 3600 + 20 * 60,
                    context_switches: 20,
                    focus_score: 84,
                    intensity_level: 3,
                    top_projects: vec![("secret-atlas".into(), 12_000)],
                    mini_ribbon: vec![],
                },
                HeatmapDay {
                    date: "2026-12-01".into(),
                    weekday_mon0: 1,
                    active_secs: 24_120,
                    deep_focus_secs: 15_480,
                    longest_deep_secs: 5_220,
                    longest_deep_start_sod: 9 * 3600 + 42 * 60,
                    longest_deep_end_sod: 11 * 3600 + 9 * 60,
                    context_switches: 28,
                    focus_score: 86,
                    intensity_level: 3,
                    top_projects: vec![("secret-atlas".into(), 14_000)],
                    mini_ribbon: vec![],
                },
            ],
            ..RhythmSummary::default()
        };

        let mut r_en = Redactor::new(true, LanguageMode::En);
        let weekly_en = generate_markdown_report_styled(
            &day,
            &rhythm,
            ReportScope::Weekly,
            ReportStyle::Standard,
            &mut r_en,
            LanguageMode::En,
        );
        assert!(weekly_en.contains("Weekly Focus Report [Privacy Mode]"));
        assert!(weekly_en.contains("Project Alpha"));
        assert!(weekly_en.contains("09:42–11:09 · 87m"));
        assert!(!weekly_en.contains("secret-atlas"));

        let mut r_empty = Redactor::new(false, LanguageMode::Zh);
        let empty_md = generate_markdown_report(
            &DaySummary {
                date: "2026-12-02".into(),
                ..DaySummary::default()
            },
            &RhythmSummary::default(),
            ReportScope::Daily,
            ReportVerbosity::Compact,
            &mut r_empty,
            LanguageMode::Zh,
        );
        assert!(empty_md.contains("今日暂无活动记录"));
    }

    #[test]
    fn markdown_reports_are_ad_free_and_factual_across_daily_weekly_zh_en() {
        let day = sample_day();
        let rhythm = RhythmSummary {
            anchor_date: "2026-12-01".into(),
            start_date: "2026-07-15".into(),
            current_streak_days: 5,
            golden_window_start_hour: 9,
            golden_window_end_hour: 12,
            heatmap: vec![HeatmapDay {
                date: "2026-12-01".into(),
                weekday_mon0: 1,
                active_secs: 24_120,
                deep_focus_secs: 15_480,
                longest_deep_secs: 5_220,
                longest_deep_start_sod: 9 * 3600 + 42 * 60,
                longest_deep_end_sod: 11 * 3600 + 9 * 60,
                context_switches: 28,
                focus_score: 86,
                intensity_level: 3,
                top_projects: vec![("secret-atlas".into(), 14_000)],
                mini_ribbon: vec![],
            }],
            ..RhythmSummary::default()
        };

        let banned_phrases = [
            "纯本地生成",
            "零联网",
            "Generated locally",
            "100% offline",
            "专注诊断：质量",
            "专注质量均分",
            "质量分",
            "Focus Quality",
            "Score ",
        ];

        for (scope, lang, privacy) in [
            (ReportScope::Daily, LanguageMode::Zh, false),
            (ReportScope::Daily, LanguageMode::Zh, true),
            (ReportScope::Daily, LanguageMode::En, false),
            (ReportScope::Daily, LanguageMode::En, true),
            (ReportScope::Weekly, LanguageMode::Zh, false),
            (ReportScope::Weekly, LanguageMode::En, false),
        ] {
            let mut redactor = Redactor::new(privacy, lang);
            let md = generate_markdown_report_styled(
                &day,
                &rhythm,
                scope,
                ReportStyle::Detailed,
                &mut redactor,
                lang,
            );
            for banned in banned_phrases {
                assert!(
                    !md.contains(banned),
                    "Report ({scope:?}, {lang:?}, privacy={privacy}) leaked banned phrase `{banned}`:\n{md}"
                );
            }
            if matches!(lang, LanguageMode::Zh) {
                assert!(md.contains("深度专注"));
                assert!(md.contains("64%"));
            } else {
                assert!(md.contains("Deep Focus"));
                assert!(md.contains("64%"));
            }
        }

        // Empty day must also be ad-free
        let mut r_empty = Redactor::new(false, LanguageMode::Zh);
        let empty_zh = generate_markdown_report_styled(
            &DaySummary {
                date: "2026-12-02".into(),
                ..DaySummary::default()
            },
            &RhythmSummary::default(),
            ReportScope::Daily,
            ReportStyle::Standard,
            &mut r_empty,
            LanguageMode::Zh,
        );
        assert!(!empty_zh.contains("纯本地生成"));

        let mut r_empty_en = Redactor::new(false, LanguageMode::En);
        let empty_en = generate_markdown_report_styled(
            &DaySummary {
                date: "2026-12-02".into(),
                ..DaySummary::default()
            },
            &RhythmSummary::default(),
            ReportScope::Daily,
            ReportStyle::Standard,
            &mut r_empty_en,
            LanguageMode::En,
        );
        assert!(!empty_en.contains("Generated locally"));
    }

    #[test]
    fn range_markdown_report_renders_zh_en_and_redacts_secrets() {
        let day = sample_day();
        let period = PeriodSummary {
            scope: crate::model::PeriodScope::Custom,
            start_date: "2026-11-28".into(),
            end_date: "2026-12-01".into(),
            days_count: 4,
            active_days: 2,
            active_secs: 40_000,
            deep_focus_secs: 28_000,
            away_secs: 3_600,
            context_switches: 44,
            focus_interruptions: 9,
            longest_deep_block: day.longest_deep.clone(),
            longest_deep_date: Some("2026-12-01".into()),
            daily_bars: vec![crate::model::PeriodBar {
                date: "2026-12-01".into(),
                label: "12/01".into(),
                active_secs: 24_120,
                deep_secs: 15_480,
                distraction_secs: 1_680,
                is_today: true,
            }],
            projects: day.projects.clone(),
            apps: day.apps.clone(),
        };

        let mut r_zh = Redactor::new(false, LanguageMode::Zh);
        let md_zh = generate_range_markdown_report(
            &period,
            ReportStyle::Detailed,
            &mut r_zh,
            LanguageMode::Zh,
        );
        assert!(md_zh.contains("2026-11-28 – 2026-12-01"));
        assert!(md_zh.contains("secret-atlas"));

        let mut r_en_priv = Redactor::new(true, LanguageMode::En);
        let md_en = generate_range_markdown_report(
            &period,
            ReportStyle::Detailed,
            &mut r_en_priv,
            LanguageMode::En,
        );
        assert!(md_en.contains("Focus Range Report · 2026-11-28 – 2026-12-01 [Privacy Mode]"));
        assert!(md_en.contains("Project Alpha"));
        for secret in ["secret-atlas", "confidential-roadmap", "internal.secret.dev"] {
            assert!(!md_en.to_lowercase().contains(secret), "Leaked {secret}");
        }
    }

    #[test]
    fn english_reports_localize_terminal_label_without_affecting_zh() {
        let mut day = sample_day();
        day.projects[0].sources = vec!["VS Code".into(), "终端".into()];
        day.apps.push(AppBreakdown {
            app_exe: "WindowsTerminal.exe".into(),
            display_name: "终端".into(),
            domain: None,
            category: Category::Engineering,
            category_id: Some("engineering".into()),
            total_secs: 2_400,
            avg_span_secs: 600,
            switches: 3,
            is_distraction: false,
            is_passive_media: false,
            top_hint: String::new(),
            project: Some("secret-atlas".into()),
        });

        let period = PeriodSummary {
            scope: crate::model::PeriodScope::Custom,
            start_date: "2026-11-30".into(),
            end_date: "2026-12-01".into(),
            days_count: 2,
            active_days: 1,
            active_secs: day.active_secs,
            deep_focus_secs: day.deep_focus_secs,
            away_secs: 0,
            context_switches: day.context_switches,
            focus_interruptions: day.focus_interruptions,
            longest_deep_block: day.longest_deep.clone(),
            longest_deep_date: Some("2026-12-01".into()),
            daily_bars: Vec::new(),
            projects: day.projects.clone(),
            apps: day.apps.clone(),
        };

        let mut r_en = Redactor::new(false, LanguageMode::En);
        let daily_en = generate_markdown_report_styled(
            &day,
            &RhythmSummary::default(),
            ReportScope::Daily,
            ReportStyle::Detailed,
            &mut r_en,
            LanguageMode::En,
        );
        assert!(daily_en.contains("- Terminal:"));
        assert!(!daily_en.contains("终端"));

        let range_en = generate_range_markdown_report(
            &period,
            ReportStyle::Detailed,
            &mut r_en,
            LanguageMode::En,
        );
        assert!(range_en.contains("VS Code / Terminal"));
        assert!(range_en.contains("- **Terminal** —"));
        assert!(!range_en.contains("终端"));

        // Chinese reports preserve "终端" untouched
        let mut r_zh = Redactor::new(false, LanguageMode::Zh);
        let range_zh = generate_range_markdown_report(
            &period,
            ReportStyle::Detailed,
            &mut r_zh,
            LanguageMode::Zh,
        );
        assert!(range_zh.contains("VS Code / 终端"));
        assert!(range_zh.contains("- **终端** —"));
    }

    #[test]
    fn weekly_tie_break_prefers_latest_date_and_detailed_top_apps_avoid_fake_interruptions() {
        let mut day = DaySummary {
            date: "2026-12-03".into(),
            active_secs: 3_600,
            ..DaySummary::default()
        };
        day.apps.push(crate::model::AppBreakdown {
            app_exe: "WeChat.exe".into(),
            display_name: "WeChat".into(),
            domain: None,
            category: Category::CommsChat,
            category_id: Some("comms_chat".into()),
            total_secs: 600,
            avg_span_secs: 600,
            switches: 0,
            is_distraction: true,
            is_passive_media: false,
            top_hint: String::new(),
            project: None,
        });
        day.apps.push(crate::model::AppBreakdown {
            app_exe: "msedge.exe".into(),
            display_name: "Edge · zhihu.com".into(),
            domain: Some("zhihu.com".into()),
            category: Category::ResearchWeb,
            category_id: Some("research_web".into()),
            total_secs: 300,
            avg_span_secs: 100,
            switches: 3,
            is_distraction: true,
            is_passive_media: false,
            top_hint: String::new(),
            project: None,
        });

        let mut redactor = Redactor::new(false, LanguageMode::Zh);
        let daily_md = generate_markdown_report_styled(
            &day,
            &RhythmSummary::default(),
            ReportScope::Daily,
            ReportStyle::Detailed,
            &mut redactor,
            LanguageMode::Zh,
        );
        assert!(daily_md.contains("- WeChat：10m · 分心\n"));
        assert!(!daily_md.contains("打断 ×1"));
        assert!(daily_md.contains("- Edge · zhihu.com：5m · 分心切入 ×3\n"));

        let mut rhythm = RhythmSummary::default();
        rhythm.heatmap = vec![
            HeatmapDay {
                date: "2026-12-01".into(),
                weekday_mon0: 1,
                active_secs: 3_600,
                deep_focus_secs: 2_400,
                longest_deep_secs: 2_400,
                longest_deep_start_sod: 32_400,
                longest_deep_end_sod: 34_800,
                context_switches: 2,
                focus_score: 80,
                intensity_level: 2,
                top_projects: Vec::new(),
                mini_ribbon: Vec::new(),
            },
            HeatmapDay {
                date: "2026-12-03".into(),
                weekday_mon0: 3,
                active_secs: 3_600,
                deep_focus_secs: 2_400,
                longest_deep_secs: 2_400,
                longest_deep_start_sod: 50_400,
                longest_deep_end_sod: 52_800,
                context_switches: 2,
                focus_score: 80,
                intensity_level: 2,
                top_projects: Vec::new(),
                mini_ribbon: Vec::new(),
            },
        ];
        let weekly_md = generate_markdown_report_styled(
            &day,
            &rhythm,
            ReportScope::Weekly,
            ReportStyle::Standard,
            &mut redactor,
            LanguageMode::Zh,
        );
        assert!(
            weekly_md.contains("2026-12-03") && weekly_md.contains("14:00–14:40"),
            "weekly longest deep tie-break must pick latest date: {weekly_md}"
        );
    }
}
