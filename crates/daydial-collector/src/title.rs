//! Zero-plugin window title & context parser covering IDEs, browsers (including Win11 Edge
//! `\u{200B}`), terminals, and communication/meeting apps.
//!
//! Pure Rust, zero-regex, Unicode-safe, `< 1 µs` per title.

use daydial_core::model::Category;

use crate::traits::{ActivityKey, ParsedContext};

/// Computes deterministic 64-bit FNV-1a hash (used for `(HWND, title_hash)` UIA cache keys).
#[inline]
pub fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in input.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Returns `true` when `exe_lower` is a supported web browser executable basename.
pub fn is_browser_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "arc.exe"
            | "vivaldi.exe"
            | "opera.exe"
            | "zen.exe"
            | "waterfox.exe"
            | "floorp.exe"
            | "librewolf.exe"
            | "thorium.exe"
            | "chromium.exe"
    )
}

/// Returns `true` when `exe_lower` belongs to the Chromium UIA address-bar family.
pub fn is_chromium_browser_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "chrome.exe"
            | "msedge.exe"
            | "brave.exe"
            | "arc.exe"
            | "vivaldi.exe"
            | "opera.exe"
            | "thorium.exe"
            | "chromium.exe"
    )
}

/// Returns `true` when `exe_lower` belongs to the Gecko (Firefox) UIA address-bar family.
pub fn is_gecko_browser_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "firefox.exe" | "zen.exe" | "waterfox.exe" | "floorp.exe" | "librewolf.exe"
    )
}

/// Strips Win11 Edge zero-width spaces (`\u{200B}`), bidi/BOM marks, control chars,
/// collapses runs of whitespace, and trims.
pub fn clean_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if matches!(
            ch,
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{200E}' | '\u{200F}' | '\u{FEFF}'
        ) {
            continue;
        }
        if ch.is_control() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Strips leading notification badge counters like `(3) `, `(99+) `, `[2] `,
/// Braille CLI spinners (`\u{2800}..\u{28FF}`), and editor unsaved dirty markers
/// `● `, `• `, `◦ `, `* `.
fn strip_leading_badges(mut s: &str) -> &str {
    loop {
        let before = s;
        s = s.trim_start();
        s = s.trim_start_matches(|c: char| ('\u{2800}'..='\u{28FF}').contains(&c));
        s = s.trim_start();
        for prefix in ["● ", "• ", "◦ ", "* ", "🔴 ", "🟢 "] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
            }
        }
        if let Some(rest) = strip_numeric_paren_prefix(s, '(', ')') {
            s = rest;
        }
        if let Some(rest) = strip_numeric_paren_prefix(s, '[', ']') {
            s = rest;
        }
        if s == before {
            break;
        }
    }
    s
}

fn strip_numeric_paren_prefix(s: &str, open: char, close: char) -> Option<&str> {
    let rest = s.strip_prefix(open)?;
    let close_idx = rest.find(close)?;
    if close_idx == 0 || close_idx > 6 {
        return None;
    }
    let inside = &rest[..close_idx];
    let core = inside.strip_suffix('+').unwrap_or(inside);
    if !core.is_empty() && core.bytes().all(|b| b.is_ascii_digit()) {
        let after = &rest[close_idx + close.len_utf8()..];
        if after.is_empty() || after.starts_with(' ') {
            return Some(after.trim_start());
        }
    }
    None
}

/// Returns `true` when `exe_lower` is a terminal / shell host executable basename.
pub fn is_terminal_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "windowsterminal.exe"
            | "pwsh.exe"
            | "powershell.exe"
            | "cmd.exe"
            | "alacritty.exe"
            | "wezterm-gui.exe"
            | "warp.exe"
            | "mintty.exe"
            | "conhost.exe"
            | "tabby.exe"
            | "hyper.exe"
    )
}

/// Builds a low-cardinality semantic `ActivityKey` so volatile title ticks
/// (e.g. `cargo build [12/80]`, `⠋/⠙` Braille spinners, `agy · 15:47` -> `agy · 15:48`,
/// `(3) Slack`) and unknown-domain browser tabs never micro-split JSONL segments, while
/// distinct terminal tabs without a parsed project split cleanly instead of overwriting
/// previous tab titles in-place.
pub fn build_activity_key(app_exe: &str, ctx: &ParsedContext) -> ActivityKey {
    let app_id = app_exe.trim().to_ascii_lowercase();
    let context_bucket = match (&ctx.project, &ctx.site) {
        (Some(_), _) => String::new(),
        (None, Some(_)) => String::new(),
        // Browsers without a known domain stay on a stable app-level key so page loading /
        // untagged tabs don't micro-split; browsers still split cleanly whenever `site`/`dom`
        // or rule-inferred `project` changes.
        (None, None) if ctx.is_browser || is_browser_exe(&app_id) => String::new(),
        // Terminals without a parsed project bucket by normalized non-volatile title so
        // switching tabs (`DayDial...` <-> `agy · HH:MM` <-> `PowerShell`) splits cleanly
        // without micro-splitting on Braille spinners, clocks, or build counters.
        (None, None) if is_terminal_exe(&app_id) => ctx
            .document
            .as_deref()
            .map(terminal_context_bucket)
            .unwrap_or_default(),
        (None, None) => ctx
            .document
            .as_deref()
            .map(normalize_context_bucket)
            .unwrap_or_default(),
    };
    ActivityKey {
        app_id,
        project: ctx.project.clone(),
        site: ctx.site.clone(),
        context_bucket,
    }
}

/// Normalizes a terminal caption into a bounded (`<= 32` chars) lowercase context bucket:
/// strips Braille spinners, leading badges, shell elevation prefixes, clocks (`15:47`),
/// and progress counters (`[12/80]`, `42%`) so same-tab ticks stay merged while distinct
/// terminal tabs split cleanly and preserve their original title.
pub fn terminal_context_bucket(cleaned_title: &str) -> String {
    let cleaned = clean_title(cleaned_title);
    let core = strip_terminal_prefixes(&cleaned);
    let normalized = normalize_context_bucket(core);
    let trimmed = trim_bucket_separators(&normalized);
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_lowercase();
    let bounded: String = lower.chars().take(32).collect();
    trim_bucket_separators(&bounded).to_string()
}

fn trim_bucket_separators(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '·' | '-' | '–' | '—' | '|' | ':' | '/' | '•')
    })
}

/// Strips volatile numeric counters (`[12/80]`, `42%`, `12:34`) from a context string
/// so rapid progress updates produce an identical `ActivityKey`.
pub fn normalize_context_bucket(raw: &str) -> String {
    let cleaned = strip_leading_badges(raw);
    let mut out = String::with_capacity(cleaned.len().min(96));
    let mut chars = cleaned.chars().peekable();
    while let Some(ch) = chars.next() {
        // Drop bracketed progress tokens like `[12/80]` or `(42%)`
        if ch == '[' || ch == '(' {
            let close = if ch == '[' { ']' } else { ')' };
            let mut buf = String::new();
            let mut found_close = false;
            for c2 in chars.by_ref() {
                if c2 == close {
                    found_close = true;
                    break;
                }
                buf.push(c2);
                if buf.len() > 24 {
                    break;
                }
            }
            if found_close && is_volatile_counter(&buf) {
                continue;
            }
            out.push(ch);
            out.push_str(&buf);
            if found_close {
                out.push(close);
            }
            continue;
        }
        if ch.is_ascii_digit() {
            let mut token = String::new();
            token.push(ch);
            while let Some(&next) = chars.peek() {
                if next.is_ascii_digit() || matches!(next, ':' | '/' | '%' | '.') {
                    token.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            if token.contains(':') || token.contains('/') || token.ends_with('%') {
                continue;
            }
            out.push_str(&token);
            continue;
        }
        out.push(ch);
    }
    let normalized = clean_title(&out);
    normalized.chars().take(64).collect()
}

fn is_volatile_counter(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let has_digit = t.bytes().any(|b| b.is_ascii_digit());
    has_digit
        && t.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'/' | b'%' | b':' | b'.' | b' ' | b'-'))
}

/// Main zero-plugin title & app context extractor.
pub fn parse_window_context(app_exe: &str, app_display_name: &str, raw_title: &str) -> ParsedContext {
    let cleaned_owned = clean_title(raw_title);
    parse_window_context_cleaned(app_exe, app_display_name, &cleaned_owned)
}

/// Fast path when caller has already run `clean_title` on the window caption.
pub fn parse_window_context_cleaned(
    app_exe: &str,
    app_display_name: &str,
    cleaned_title: &str,
) -> ParsedContext {
    let exe = app_exe.trim().to_ascii_lowercase();
    let title = strip_leading_badges(cleaned_title);

    let mut ctx = ParsedContext {
        app_name: app_display_name.to_string(),
        category_hint: None,
        project: None,
        document: None,
        site: None,
        is_browser: false,
        is_media_or_meeting: false,
    };

    // Family 1: Editors, IDEs & Knowledge Tools
    if parse_editor_or_ide(&exe, title, &mut ctx) {
        return ctx;
    }

    // Family 2: Browsers
    if is_browser_exe(&exe) {
        ctx.is_browser = true;
        parse_browser(title, &mut ctx);
        return ctx;
    }

    // Family 3: Terminals & Shells
    if parse_terminal(&exe, title, &mut ctx) {
        return ctx;
    }

    // Family 4: Communication & Meetings
    if parse_comms_or_meeting(&exe, title, &mut ctx) {
        return ctx;
    }

    // Family 5: Design, Office, Media Players & System Utilities
    parse_other_apps(&exe, title, &mut ctx);
    ctx
}

// ============================================================================
// Family 1: Editors, IDEs & Knowledge Tools
// ============================================================================

fn parse_editor_or_ide(exe: &str, title: &str, ctx: &mut ParsedContext) -> bool {
    match exe {
        "code.exe"
        | "code - insiders.exe"
        | "cursor.exe"
        | "windsurf.exe"
        | "vscodium.exe"
        | "trae.exe"
        | "antigravity.exe" => {
            ctx.category_hint = Some(Category::Engineering);
            let stripped = strip_any_suffix(
                title,
                &[
                    " - Visual Studio Code - Insiders",
                    " - Visual Studio Code",
                    " - Cursor",
                    " - Windsurf",
                    " - VSCodium",
                    " - Trae",
                    " - Antigravity",
                ],
            );
            let parts: Vec<&str> = stripped
                .split(" - ")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            match parts.len() {
                0 => {}
                1 => {
                    let only = parts[0];
                    if !is_generic_editor_page(only) {
                        // Sometimes VS Code displays just `<workspace>` when no file tab is open
                        if !only.contains('.') && !only.contains(' ') {
                            ctx.project = clean_workspace_name(only);
                        } else {
                            ctx.document = Some(only.to_string());
                        }
                    } else {
                        ctx.document = Some(only.to_string());
                    }
                }
                _ => {
                    // Rightmost segment is workspace/folder (may carry [WSL: ...] / [SSH: ...])
                    let workspace_raw = parts[parts.len() - 1];
                    let doc_raw = parts[..parts.len() - 1].join(" - ");
                    ctx.project = clean_workspace_name(workspace_raw);
                    if !doc_raw.is_empty() {
                        ctx.document = Some(doc_raw);
                    }
                }
            }
            true
        }
        "zed.exe" => {
            ctx.category_hint = Some(Category::Engineering);
            let stripped = strip_any_suffix(title, &[" — Zed", " - Zed"]);
            if let Some((proj, doc)) = split_once_any(stripped, &[" — ", " – ", " - "]) {
                ctx.project = clean_workspace_name(proj);
                if !doc.is_empty() {
                    ctx.document = Some(doc.to_string());
                }
            } else if !stripped.is_empty() {
                ctx.project = clean_workspace_name(stripped);
            }
            true
        }
        "idea64.exe"
        | "rustrover64.exe"
        | "clion64.exe"
        | "pycharm64.exe"
        | "webstorm64.exe"
        | "goland64.exe"
        | "rider64.exe"
        | "datagrip64.exe"
        | "phpstorm64.exe"
        | "rubymine64.exe"
        | "studio64.exe" => {
            ctx.category_hint = Some(Category::Engineering);
            let stripped = strip_any_suffix(
                title,
                &[
                    " - IntelliJ IDEA",
                    " - RustRover",
                    " - CLion",
                    " - PyCharm",
                    " - WebStorm",
                    " - GoLand",
                    " - Rider",
                    " - DataGrip",
                    " - PhpStorm",
                    " - RubyMine",
                    " - Android Studio",
                ],
            );
            if let Some((left, right)) = split_once_any(stripped, &[" – ", " — ", " - "]) {
                ctx.project = clean_workspace_name(strip_bracketed_suffix(left));
                if !right.is_empty() {
                    ctx.document = Some(right.to_string());
                }
            } else if !stripped.is_empty() {
                ctx.project = clean_workspace_name(strip_bracketed_suffix(stripped));
            }
            true
        }
        "devenv.exe" => {
            ctx.category_hint = Some(Category::Engineering);
            let mut core = strip_any_suffix(
                title,
                &[
                    " - Microsoft Visual Studio",
                    " - Visual Studio",
                ],
            );
            loop {
                let next = strip_any_suffix(
                    core,
                    &[
                        " (Administrator)",
                        " (管理员)",
                        " (Running)",
                        " (Debugging)",
                        " (正在运行)",
                        " (正在调试)",
                    ],
                );
                if next == core {
                    break;
                }
                core = next;
            }
            if let Some((sln, doc)) = split_once_any(core, &[" - "]) {
                ctx.project = clean_workspace_name(sln);
                ctx.document = Some(doc.to_string());
            } else if !core.is_empty() {
                ctx.project = clean_workspace_name(core);
            }
            true
        }
        "obsidian.exe" => {
            ctx.category_hint = Some(Category::DesignWriting);
            let core = strip_obsidian_suffix(title);
            let parts: Vec<&str> = core
                .split(" - ")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() >= 2 {
                ctx.project = clean_workspace_name(parts[parts.len() - 1]);
                ctx.document = Some(parts[..parts.len() - 1].join(" - "));
            } else if parts.len() == 1 {
                ctx.document = Some(parts[0].to_string());
            }
            true
        }
        "notion.exe" => {
            ctx.category_hint = Some(Category::DesignWriting);
            let core = strip_any_suffix(title, &[" | Notion", " - Notion", " — Notion"]);
            if !core.is_empty() && !core.eq_ignore_ascii_case("Notion") {
                ctx.document = Some(core.to_string());
            }
            true
        }
        "sublime_text.exe" | "notepad++.exe" => {
            ctx.category_hint = Some(Category::Engineering);
            let core = strip_any_suffix(title, &[" - Sublime Text", " - Notepad++"]);
            if !core.is_empty() {
                ctx.document = Some(core.to_string());
                if let Some(proj) = extract_project_from_path(core) {
                    ctx.project = Some(proj);
                }
            }
            true
        }
        "notepad.exe" => {
            ctx.category_hint = Some(Category::DesignWriting);
            let core = strip_any_suffix(title, &[" - Notepad", " - 记事本"]);
            if !core.is_empty() {
                ctx.document = Some(core.to_string());
            }
            true
        }
        _ => false,
    }
}

fn is_generic_editor_page(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    matches!(
        l.as_str(),
        "welcome"
            | "get started"
            | "settings"
            | "keyboard shortcuts"
            | "extensions"
            | "release notes"
            | "untitled"
            | "visual studio code"
            | "cursor"
            | "windsurf"
    )
}

fn strip_bracketed_suffix(s: &str) -> &str {
    let t = s.trim();
    if let Some(idx) = t.find(" [") {
        if t.ends_with(']') {
            return t[..idx].trim();
        }
    }
    t
}

fn clean_workspace_name(raw: &str) -> Option<String> {
    let mut s = strip_bracketed_suffix(raw.trim());
    // Strip trailing remote/workspace parentheticals e.g. `(Workspace)`, `(SSH: box)`, `(WSL: Ubuntu)`
    loop {
        let before = s;
        if let Some(idx) = s.rfind(" (") {
            if s.ends_with(')') {
                let inner = &s[idx + 2..s.len() - 1];
                let il = inner.to_ascii_lowercase();
                if il == "workspace"
                    || il.starts_with("wsl:")
                    || il.starts_with("ssh:")
                    || il.starts_with("dev container")
                    || il.starts_with("codespaces")
                    || il.starts_with("remote")
                {
                    s = s[..idx].trim();
                }
            }
        }
        for suf in [".code-workspace", ".sln", ".csproj"] {
            if let Some(rest) = strip_suffix_icase(s, suf) {
                s = rest.trim();
            }
        }
        if s == before {
            break;
        }
    }
    let s = s.trim();
    if s.is_empty() || is_generic_editor_page(s) {
        None
    } else {
        Some(s.to_string())
    }
}

fn strip_obsidian_suffix(title: &str) -> &str {
    if let Some(idx) = title.rfind(" - Obsidian") {
        title[..idx].trim()
    } else {
        title
    }
}

// ============================================================================
// Family 2: Browsers & Website Recognition
// ============================================================================

fn parse_browser(title: &str, ctx: &mut ParsedContext) {
    let page = strip_browser_chrome(title);
    if !page.is_empty() {
        ctx.document = Some(page.to_string());
    }

    // Default browser category before site specialization
    ctx.category_hint = Some(Category::ResearchWeb);

    // 1. GitHub (supports repo homepage, PR, Issue, Discussions, Commit, Actions)
    if let Some((proj, doc)) = match_github(page) {
        ctx.site = Some("github.com".into());
        ctx.project = proj;
        ctx.document = Some(doc);
        ctx.category_hint = Some(Category::Engineering);
        return;
    }

    // 2. GitLab
    if let Some(rest) = strip_any_suffix_opt(page, &[" · GitLab", " - GitLab"]) {
        ctx.site = Some("gitlab.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::Engineering);
        if let Some(seg) = rest.rsplit(" · ").next() {
            if let Some(repo) = extract_owner_repo_token(seg) {
                ctx.project = Some(repo);
            }
        }
        return;
    }

    // 3. Video / Streaming (sets is_media_or_meeting = true for Signal C!)
    if let Some(rest) = strip_any_suffix_opt(
        page,
        &[
            "_哔哩哔哩_bilibili",
            "-哔哩哔哩_bilibili",
            " - 哔哩哔哩",
            "_bilibili",
            " - bilibili",
        ],
    ) {
        ctx.site = Some("bilibili.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }
    if page.contains("哔哩哔哩") && page.contains("bilibili") {
        ctx.site = Some("bilibili.com".into());
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - YouTube", " — YouTube"]) {
        ctx.site = Some("youtube.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }
    if page.eq_ignore_ascii_case("YouTube") {
        ctx.site = Some("youtube.com".into());
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - Twitch", " on Twitch"]) {
        ctx.site = Some("twitch.tv".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - Netflix", " | Netflix"]) {
        ctx.site = Some("netflix.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }
    if page.contains("Coursera") || page.contains("Udemy") {
        ctx.site = Some(if page.contains("Coursera") {
            "coursera.org".into()
        } else {
            "udemy.com".into()
        });
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }

    // 4. Web Meetings
    if page.contains("Google Meet") || page.starts_with("Meet - ") {
        ctx.site = Some("meet.google.com".into());
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }
    if page.contains("腾讯会议") || page.contains("飞书会议") {
        ctx.site = Some(if page.contains("腾讯会议") {
            "meeting.tencent.com".into()
        } else {
            "vc.feishu.cn".into()
        });
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }

    // 5. Developer Docs & Q&A
    if let Some(rest) = strip_any_suffix_opt(page, &[" - Stack Overflow"]) {
        ctx.site = Some("stackoverflow.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::Engineering);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - MDN Web Docs", " | MDN", " - MDN"]) {
        ctx.site = Some("developer.mozilla.org".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - docs.rs", " | docs.rs"]) {
        ctx.site = Some("docs.rs".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with(" - Rust")
        && (page.contains("::")
            || page.contains(" in ")
            || page.starts_with("std")
            || page.starts_with("core")
            || page.starts_with("alloc")
            || page.contains("windows"))
    {
        ctx.site = Some("docs.rs".into());
        ctx.document = Some(strip_any_suffix(page, &[" - Rust"]).to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.contains("crates.io") {
        ctx.site = Some("crates.io".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }

    // 6. AI Assistants
    if page.eq_ignore_ascii_case("ChatGPT")
        || page.ends_with(" - ChatGPT")
        || page.ends_with(" | ChatGPT")
    {
        ctx.site = Some("chatgpt.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.eq_ignore_ascii_case("Claude")
        || page.ends_with(" - Claude")
        || page.ends_with(" | Claude")
    {
        ctx.site = Some("claude.ai".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.eq_ignore_ascii_case("Gemini")
        || page.contains("Google Gemini")
        || page.ends_with(" - Gemini")
    {
        ctx.site = Some("gemini.google.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.contains("DeepSeek") {
        ctx.site = Some("chat.deepseek.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.contains("Perplexity") {
        ctx.site = Some("perplexity.ai".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }

    // 7. Design / PM / Online Docs
    if let Some(rest) = strip_any_suffix_opt(page, &[" – Figma", " — Figma", " - Figma"]) {
        ctx.site = Some("figma.com".into());
        ctx.document = Some(rest.to_string());
        ctx.project = clean_figma_project_name(rest);
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - Linear", " — Linear"]) {
        ctx.site = Some("linear.app".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - Jira", " - Confluence"]) {
        ctx.site = Some("atlassian.net".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(
        page,
        &[
            " - 飞书云文档",
            " - 飞书文档",
            " - Feishu Docs",
            " - Lark Docs",
            " - 飞书",
        ],
    ) {
        ctx.site = Some("feishu.cn".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" | Notion", " - Notion"]) {
        ctx.site = Some("notion.so".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(
        page,
        &[
            " - Google Docs",
            " - Google Sheets",
            " - Google Slides",
            " - Google 文档",
            " - Google 表格",
            " - Google 幻灯片",
        ],
    ) {
        ctx.site = Some("docs.google.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" · 语雀", " - 语雀"]) {
        ctx.site = Some("yuque.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }

    // 8. Knowledge, Forums & Social
    if let Some(rest) = strip_any_suffix_opt(page, &[" - 知乎", " - 知乎专栏"]) {
        ctx.site = Some("zhihu.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - 掘金", " - 稀土掘金"]) {
        ctx.site = Some("juejin.cn".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with("_CSDN博客") || page.ends_with(" - CSDN") || page.contains("-CSDN博客") {
        ctx.site = Some("csdn.net".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - V2EX"]) {
        ctx.site = Some("v2ex.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with(" - 小红书") || page.contains("小红书") {
        ctx.site = Some("xiaohongshu.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with(" - 微博") || page.contains("微博") {
        ctx.site = Some("weibo.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" / X", " / Twitter"]) {
        ctx.site = Some("x.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.contains(" on X:") {
        ctx.site = Some("x.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.contains(" : r/") || page.ends_with(" - Reddit") || page.ends_with(" : Reddit") {
        ctx.site = Some("reddit.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - LINUX DO", " · LINUX DO", " | LINUX DO"]) {
        ctx.site = Some("linux.do".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.eq_ignore_ascii_case("LINUX DO")
        || page.starts_with("LINUX DO - ")
        || page.contains("LINUX DO")
    {
        ctx.site = Some("linux.do".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" | Hacker News", " - Hacker News"]) {
        ctx.site = Some("news.ycombinator.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }

    // 8b. Additional high-frequency Chinese & Global daily sites (zero-plugin fallback when UIA OFF)
    if page.ends_with(" - 抖音") || page.contains("抖音-记录美好生活") {
        ctx.site = Some("douyin.com".into());
        ctx.category_hint = Some(Category::MediaMeeting);
        ctx.is_media_or_meeting = true;
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" (豆瓣)", " - 豆瓣"]) {
        ctx.site = Some("douban.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with(" - 豆包") || page == "豆包" || contains_ascii_ci(page, "doubao.com") {
        ctx.site = Some("doubao.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if contains_ascii_ci(page, "kimi.ai")
        || contains_ascii_ci(page, "kimi.moonshot.cn")
        || page.ends_with(" - Kimi")
        || page.eq_ignore_ascii_case("Kimi")
    {
        ctx.site = Some("kimi.moonshot.cn".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.contains("中国知网") || contains_ascii_ci_word(page, "cnki") {
        ctx.site = Some("cnki.net".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if contains_ascii_ci(page, "google scholar")
        || contains_ascii_ci(page, "scholar.google.")
        || page.contains("谷歌学术")
    {
        ctx.site = Some("scholar.google.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if contains_ascii_ci(page, "overleaf") {
        ctx.site = Some("overleaf.com".into());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if contains_ascii_ci(page, "dribbble") {
        ctx.site = Some("dribbble.com".into());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if contains_ascii_ci(page, "localhost:") {
        ctx.site = Some("localhost".into());
        ctx.category_hint = Some(Category::Engineering);
        return;
    }
    if page.contains("127.0.0.1:") {
        ctx.site = Some("127.0.0.1".into());
        ctx.category_hint = Some(Category::Engineering);
        return;
    }
    if page.contains("通义千问") || page.ends_with(" - 通义") {
        ctx.site = Some("tongyi.aliyun.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with("_百度搜索") || page.ends_with(" - 百度") {
        ctx.site = Some("baidu.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - Google 搜索", " - Google Search"]) {
        ctx.site = Some("google.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with(" - Gmail") || page.contains(" - Gmail") {
        ctx.site = Some("mail.google.com".into());
        ctx.category_hint = Some(Category::CommsChat);
        return;
    }
    if page.contains("Google Calendar") || page.contains("Google 日历") {
        ctx.site = Some("calendar.google.com".into());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if page.ends_with(" - Google Drive") || page.ends_with(" - Google 云端硬盘") {
        ctx.site = Some("drive.google.com".into());
        ctx.category_hint = Some(Category::DesignWriting);
        return;
    }
    if page.contains("Google AI Studio") {
        ctx.site = Some("aistudio.google.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(
        page,
        &[" - Wikipedia", " - 维基百科，自由的百科全书", " - 维基百科"],
    ) {
        ctx.site = Some("wikipedia.org".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with(" | Discord") || page.ends_with(" - Discord") || page == "Discord" {
        ctx.site = Some("discord.com".into());
        ctx.category_hint = Some(Category::CommsChat);
        return;
    }
    if page.ends_with(" – Telegram") || page.ends_with(" - Telegram") || page == "Telegram Web" {
        ctx.site = Some("web.telegram.org".into());
        ctx.category_hint = Some(Category::CommsChat);
        return;
    }
    if page.ends_with(" - Hugging Face") || page.contains("Hugging Face") {
        ctx.site = Some("huggingface.co".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if contains_ascii_ci(page, "arxiv:")
        || contains_ascii_ci(page, "arxiv.org")
        || page.ends_with(" - arXiv")
        || page.ends_with(" | arXiv")
        || page.eq_ignore_ascii_case("arXiv")
    {
        ctx.site = Some("arxiv.org".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if let Some(rest) = strip_any_suffix_opt(page, &[" - npm", " | npm"]) {
        ctx.site = Some("npmjs.com".into());
        ctx.document = Some(rest.to_string());
        ctx.category_hint = Some(Category::Engineering);
        return;
    }
    if page.ends_with(" · PyPI") || page.ends_with(" - PyPI") {
        ctx.site = Some("pypi.org".into());
        ctx.category_hint = Some(Category::Engineering);
        return;
    }
    if page.ends_with(" – Vercel") || page.ends_with(" - Vercel") {
        ctx.site = Some("vercel.com".into());
        ctx.category_hint = Some(Category::Engineering);
        return;
    }
    if page.ends_with(" | Microsoft Learn") || page.ends_with(" - Microsoft Learn") {
        ctx.site = Some("learn.microsoft.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }
    if page.ends_with(" | Apple Developer Documentation") {
        ctx.site = Some("developer.apple.com".into());
        ctx.category_hint = Some(Category::ResearchWeb);
        return;
    }

    // 9. Exact standalone GitHub top-level navigation pages (checked after Linear/Jira/etc.
    //    so prefixed/suffixed third-party pages never false-positive).
    if matches!(
        page,
        "Your Repositories"
            | "Pull Requests"
            | "Notifications"
            | "Issues"
            | "Explore"
            | "GitHub Dashboard"
    ) {
        ctx.site = Some("github.com".into());
        ctx.category_hint = Some(Category::Engineering);
    }
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

fn contains_ascii_ci_word(haystack: &str, needle_lower: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    for (idx, w) in hb.windows(nb.len()).enumerate() {
        if w.eq_ignore_ascii_case(nb) {
            let left_ok = idx == 0 || !hb[idx - 1].is_ascii_alphanumeric();
            let right_ok = idx + nb.len() == hb.len() || !hb[idx + nb.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

fn strip_browser_chrome(title: &str) -> &str {
    let mut s = title.trim();
    // Strip main browser application suffix
    s = strip_any_suffix(
        s,
        &[
            " - Google Chrome",
            " - Chromium",
            " - Microsoft Edge",
            " — Mozilla Firefox",
            " - Mozilla Firefox",
            " - Brave",
            " - Vivaldi",
            " - Opera",
            " - Arc",
            " - Zen Browser",
            " — Zen Browser",
            " - Waterfox",
        ],
    );
    // Strip Edge / Chrome profile & private suffixes
    loop {
        let before = s;
        s = strip_any_suffix(
            s,
            &[
                " - Personal",
                " - Work",
                " - Guest",
                " - InPrivate",
                " - 个人",
                " - 工作",
                " - 访客",
                " (Incognito)",
                " (无痕)",
                " (Private Browsing)",
            ],
        );
        // Strip Edge multi-tab summary: " and 5 more pages" / " 以及另外 5 个页面" / " 和另外 5 个页面"
        if let Some(stripped) = strip_edge_more_pages_suffix(s) {
            s = stripped;
        }
        if s == before {
            break;
        }
    }
    s.trim()
}

fn strip_edge_more_pages_suffix(s: &str) -> Option<&str> {
    if let Some(idx) = s.rfind(" and ") {
        let tail = &s[idx + 5..];
        if let Some(num_part) = tail
            .strip_suffix(" more pages")
            .or_else(|| tail.strip_suffix(" more page"))
        {
            if !num_part.is_empty() && num_part.bytes().all(|b| b.is_ascii_digit()) {
                return Some(s[..idx].trim_end());
            }
        }
    }
    for marker in [" 以及另外 ", " 和另外 ", " 以及另外", " 和另外"] {
        if let Some(idx) = s.rfind(marker) {
            let tail = &s[idx + marker.len()..];
            if let Some(num_part) = tail
                .strip_suffix(" 个页面")
                .or_else(|| tail.strip_suffix("个页面"))
            {
                let np = num_part.trim();
                if !np.is_empty() && np.bytes().all(|b| b.is_ascii_digit()) {
                    return Some(s[..idx].trim_end());
                }
            }
        }
    }
    None
}

fn match_github(page: &str) -> Option<(Option<String>, String)> {
    // Pattern 1: "GitHub - owner/repo: description" or "GitHub - owner/repo"
    if let Some(rest) = page.strip_prefix("GitHub - ") {
        let proj = extract_github_repo_name(rest);
        return Some((proj, rest.to_string()));
    }
    // Pattern 2: "... · GitHub" / "... - GitHub" / "GitHub"
    if page.contains(" · GitHub") || page.ends_with(" - GitHub") || page == "GitHub" {
        let core = strip_any_suffix(page, &[" · GitHub", " - GitHub"]);
        let proj = extract_repo_from_dot_segments(core);
        return Some((proj, core.to_string()));
    }
    // Pattern 3: Modern GitHub titles without trailing " · GitHub":
    // - "<title> · Pull Request #42 · owner/repo"
    // - "Pull requests · owner/repo", "Issues · owner/repo", "Actions · owner/repo", ...
    // - "<file> at <branch> · owner/repo"
    // - "Comparing main...feat · owner/repo"
    if page.contains(" · ") {
        let has_gh_marker = page.contains(" · Pull Request #")
            || page.contains(" · Issue #")
            || page.contains(" · Discussion #")
            || page.starts_with("Pull requests · ")
            || page.starts_with("Issues · ")
            || page.starts_with("Actions · ")
            || page.starts_with("Commits · ")
            || page.starts_with("Releases · ")
            || page.starts_with("Discussions · ")
            || page.starts_with("Projects · ")
            || page.starts_with("Security · ")
            || page.starts_with("Insights · ")
            || page.starts_with("Settings · ")
            || page.starts_with("Wiki · ")
            || page.starts_with("Branches · ")
            || page.starts_with("Tags · ")
            || page.starts_with("Packages · ")
            || page.starts_with("New Issue · ")
            || page.starts_with("Comparing ")
            || page.contains(" at ");
        if has_gh_marker {
            if let Some(repo) = extract_repo_from_dot_segments(page) {
                return Some((Some(repo), page.to_string()));
            }
        }
    }
    // Pattern 4: Direct GitHub repo title format `owner/repo: description` or exact `owner/repo`
    if let Some(first_part) = page.split(": ").next() {
        let trimmed = first_part.trim();
        if !trimmed.contains(' ') && trimmed.contains('/') {
            if let Some(repo) = extract_github_repo_name(trimmed) {
                return Some((Some(repo), page.to_string()));
            }
        }
    }
    None
}

fn extract_repo_from_dot_segments(core: &str) -> Option<String> {
    for part in core.rsplit(" · ") {
        if let Some(repo) = extract_github_repo_name(part) {
            return Some(repo);
        }
    }
    extract_github_repo_name(core)
}

/// Extracts clean `<repo>` name from an `<owner>/<repo>` token (e.g. `octocat/daydial` -> `daydial`)
/// so GitHub browser tabs automatically aggregate with VS Code & Terminal segments for the same repo.
fn extract_github_repo_name(s: &str) -> Option<String> {
    let trimmed = s.trim();
    for raw_tok in trimmed.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| {
            matches!(c, ':' | ',' | ';' | '(' | ')' | '[' | ']' | '"' | '\'')
        });
        let Some((owner, repo)) = tok.split_once('/') else {
            continue;
        };
        if repo.contains('/') {
            continue;
        }
        if is_valid_github_ident(owner) && is_valid_github_ident(repo) {
            return Some(repo.to_string());
        }
    }
    None
}

fn extract_owner_repo_token(s: &str) -> Option<String> {
    extract_github_repo_name(s)
}

fn clean_figma_project_name(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let sl = s.to_ascii_lowercase();
    if matches!(
        sl.as_str(),
        "figma" | "drafts" | "recents" | "recent" | "community" | "untitled" | "home"
    ) {
        return None;
    }
    Some(s.to_string())
}

fn is_valid_github_ident(s: &str) -> bool {
    if s.is_empty() || s.len() > 64 {
        return false;
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

// ============================================================================
// Family 3: Terminals & Shells
// ============================================================================

fn strip_terminal_prefixes(mut core: &str) -> &str {
    loop {
        let before = core;
        core = strip_leading_badges(core).trim();
        for prefix in [
            "Administrator: ",
            "管理员: ",
            "MINGW64:",
            "UCRT64:",
            "MSYS:",
            "Windows PowerShell - ",
            "PowerShell 7 - ",
            "pwsh - ",
            "PS ",
        ] {
            if let Some(rest) = strip_prefix_icase(core, prefix) {
                core = rest.trim();
            }
        }
        if core == before {
            break;
        }
    }
    core
}

fn is_generic_terminal_workspace(ws: &str) -> bool {
    matches!(
        ws.trim().to_ascii_lowercase().as_str(),
        "agent-home"
            | "users"
            | "desktop"
            | "documents"
            | "home"
            | "projects"
            | "repos"
            | "workspace"
            | "workspaces"
            | "downloads"
            | "pictures"
            | "music"
            | "videos"
    )
}

fn is_shell_pipe_command(tok: &str) -> bool {
    matches!(
        tok.trim().to_ascii_lowercase().as_str(),
        "grep"
            | "rg"
            | "awk"
            | "sed"
            | "less"
            | "more"
            | "head"
            | "tail"
            | "sort"
            | "uniq"
            | "wc"
            | "tee"
            | "jq"
            | "xargs"
            | "cat"
            | "clip"
            | "findstr"
            | "select-string"
            | "out-null"
            | "format-table"
    )
}

fn extract_terminal_pipe_workspace(workspace_raw: &str) -> Option<String> {
    let raw = workspace_raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(from_path) = extract_project_from_path(raw) {
        if !is_generic_terminal_workspace(&from_path) {
            return Some(from_path);
        }
        return None;
    }
    let cleaned = clean_workspace_name(raw)?;
    let char_count = cleaned.chars().count();
    if !(2..=64).contains(&char_count)
        || cleaned.chars().any(char::is_whitespace)
        || cleaned.starts_with('-')
        || cleaned.contains('/')
        || cleaned.contains('\\')
        || is_volatile_counter(&cleaned)
        || is_generic_terminal_workspace(&cleaned)
        || is_generic_terminal_title(&cleaned)
        || is_rejected_system_dir(&cleaned)
        || is_drive_or_root_seg(&cleaned)
        || is_skipped_subdir(&cleaned)
        || is_shell_pipe_command(&cleaned)
    {
        return None;
    }
    Some(cleaned)
}

fn parse_terminal(exe: &str, title: &str, ctx: &mut ParsedContext) -> bool {
    if !is_terminal_exe(exe) {
        return false;
    }

    ctx.category_hint = Some(Category::Engineering);

    let core = strip_terminal_prefixes(title);

    // Ignore generic shell/prompt titles & clock stamps (`15:47`, `Windows PowerShell`, `cmd.exe`, etc.)
    if is_generic_terminal_title(core) {
        if !core.is_empty() {
            ctx.document = Some(core.to_string());
        }
        return true;
    }

    // Neovim / Vim inside terminal: e.g. `collector.rs (C:\Users\...\time-trace\src) - NVIM`
    if let Some(nvim_body) = strip_any_suffix_opt(core, &[" - NVIM", " - VIM", " - nvim", " - vim"]) {
        if let Some(open) = nvim_body.rfind('(') {
            if nvim_body.ends_with(')') {
                let file_part = nvim_body[..open].trim();
                let path_part = &nvim_body[open + 1..nvim_body.len() - 1];
                if !file_part.is_empty() {
                    ctx.document = Some(file_part.to_string());
                }
                ctx.project = extract_project_from_path(path_part);
                return true;
            }
        }
        if !nvim_body.is_empty() {
            ctx.document = Some(nvim_body.to_string());
        }
        return true;
    }

    if !core.is_empty() {
        ctx.document = Some(core.to_string());
    }

    // Attempt path extraction (Windows `C:\...`, MSYS `/c/...`, Unix `~/...`, `user@host:~/...`)
    if let Some(proj) = extract_project_from_path(core) {
        ctx.project = Some(proj);
        return true;
    }

    // CLI / AI agent terminal pattern: `<task> | <workspace>` (e.g. `修复构建 | daydial`).
    // Generic host/root workspace names (`agent-home`, `users`, `workspace`, ...) intentionally
    // leave `ctx.project = None` so `RuleEngine` can match specific project names inside `<task>`.
    if let Some((task_raw, ws_raw)) = core.rsplit_once(" | ") {
        let task = strip_leading_badges(task_raw).trim();
        if !task.is_empty() {
            if let Some(ws) = extract_terminal_pipe_workspace(ws_raw) {
                ctx.project = Some(ws);
                ctx.document = Some(task.to_string());
                return true;
            }
        }
    }

    // Extract CLI tool hint if present at start of terminal title
    if let Some(first_word) = core.split_whitespace().next() {
        let lw = first_word.to_ascii_lowercase();
        if matches!(
            lw.as_str(),
            "cargo"
                | "rustc"
                | "git"
                | "nvim"
                | "vim"
                | "claude"
                | "codex"
                | "agy"
                | "python"
                | "pytest"
                | "uv"
                | "node"
                | "npm"
                | "pnpm"
                | "yarn"
                | "docker"
                | "ssh"
                | "kubectl"
                | "go"
        ) {
            ctx.document = Some(core.to_string());
        }
    }

    true
}

/// Extracts a meaningful project directory name from a Windows/Unix/SSH path embedded in a title.
pub fn extract_project_from_path(text: &str) -> Option<String> {
    // 1. Check for `user@host:<path>`
    let candidate = if let Some(at_idx) = text.find('@') {
        let after_at = &text[at_idx + 1..];
        if let Some(colon_idx) = after_at.find(':') {
            let after_colon = &after_at[colon_idx + 1..];
            if after_colon.starts_with('~') || after_colon.starts_with('/') {
                after_colon.trim()
            } else {
                text
            }
        } else {
            text
        }
    } else {
        text
    };

    // 2. Locate start of path substring (Windows `X:\`, `~/`, `/c/`, `/home/`, `/Users/`)
    let raw_path_slice = find_path_slice(candidate)?;
    // Strip trailing prompt marker and any command typed after `>` (e.g. `PS C:\dev\foo> cargo test`)
    let path_slice = match raw_path_slice.find('>') {
        Some(idx) => raw_path_slice[..idx].trim(),
        None => raw_path_slice,
    };

    // Split on `/` and `\`
    let mut segs: Vec<&str> = path_slice
        .split(['\\', '/'])
        .map(|s| s.trim_matches(|c: char| matches!(c, '"' | '\'' | ')' | ']' | '>' | ':')))
        .filter(|s| !s.is_empty())
        .collect();

    if segs.is_empty() {
        return None;
    }

    // If path ends with a file extension (e.g. `main.rs`, `pwsh.exe`), drop the filename
    if let Some(last) = segs.last() {
        if looks_like_file(last) {
            segs.pop();
        }
    }

    // Determine index of username segment under `Users/<user>` or `home/<user>` so we never return `<user>` as a project
    let user_home_idx = segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("users") || s.eq_ignore_ascii_case("home"))
        .map(|i| i + 1);

    // Reject any path rooted under OS/system/install trees (e.g. `C:\Windows\System32\WindowsPowerShell\v1.0\...`)
    if segs.iter().any(|s| is_system_root_tree(s)) {
        return None;
    }

    // Walk from tail upward, skipping generic subdirs (`src`, `rust`, `crates`, `docs`, etc.)
    let mut idx = segs.len();
    while idx > 0 {
        idx -= 1;
        let seg = segs[idx];
        if Some(idx) == user_home_idx {
            return None;
        }
        if is_drive_or_root_seg(seg) {
            return None;
        }
        if is_skipped_subdir(seg) {
            continue;
        }
        if is_rejected_system_dir(seg) {
            return None;
        }
        return Some(seg.to_string());
    }
    None
}

fn find_path_slice(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    // Look for Windows drive pattern `[A-Za-z]:\` or `[A-Za-z]:/`
    for i in 0..bytes.len().saturating_sub(2) {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            return Some(s[i..].trim());
        }
    }
    // Look for `~/` or `~\`
    if let Some(idx) = s.find("~/").or_else(|| s.find("~\\")) {
        return Some(s[idx..].trim());
    }
    // Look for absolute Unix / MSYS path starting with `/` (must be at start or preceded by separator,
    // NEVER matching progress fractions like `[12/80]`!)
    for (idx, b) in bytes.iter().enumerate() {
        if *b != b'/' {
            continue;
        }
        let prev_ok = idx == 0
            || matches!(
                bytes[idx - 1],
                b' ' | b'\t' | b':' | b'(' | b'"' | b'\''
            );
        if !prev_ok {
            continue;
        }
        let slice = s[idx..].trim();
        if slice.len() >= 3
            && !slice.starts_with("//")
            && slice.as_bytes()[1].is_ascii_alphabetic()
        {
            return Some(slice);
        }
    }
    None
}

fn is_system_root_tree(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "windows"
            | "system32"
            | "syswow64"
            | "program files"
            | "program files (x86)"
            | "programdata"
            | "appdata"
    )
}

fn looks_like_file(seg: &str) -> bool {
    let Some((_, ext)) = seg.rsplit_once('.') else {
        return false;
    };
    !ext.is_empty()
        && ext.len() <= 5
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "exe" | "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "cpp" | "h" | "hpp"
                | "md" | "toml" | "json" | "yaml" | "yml" | "txt" | "ps1" | "sh" | "bat" | "cmd"
                | "html" | "css" | "sql"
        )
}

fn is_drive_or_root_seg(seg: &str) -> bool {
    if seg == "~" || seg == "." || seg == ".." {
        return true;
    }
    let b = seg.as_bytes();
    // Single letter drive (`c` in `/c/Users/...`) or `C:`
    (b.len() == 1 && b[0].is_ascii_alphabetic())
        || (b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

fn is_skipped_subdir(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "src"
            | "rust"
            | "web"
            | "frontend"
            | "backend"
            | "crates"
            | "packages"
            | "docs"
            | "tests"
            | "test"
            | "scripts"
            | "build"
            | "target"
            | "dist"
            | "bin"
            | "lib"
            | "app"
            | "cmd"
            | "pkg"
            | "internal"
            | "repos"
            | "projects"
            | "workspace"
            | "workspaces"
            | "code"
            | "dev"
    )
}

fn is_generic_terminal_title(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return true;
    }
    let tl = t.to_ascii_lowercase();
    if matches!(
        tl.as_str(),
        "windows powershell"
            | "powershell"
            | "powershell 7"
            | "pwsh"
            | "pwsh.exe"
            | "command prompt"
            | "cmd"
            | "cmd.exe"
            | "administrator"
            | "bash"
            | "zsh"
            | "fish"
            | "sh"
            | "wsl"
            | "ubuntu"
            | "windows terminal"
            | "terminal"
    ) {
        return true;
    }
    // Reject pure timestamps like `15:47` or `15:47:02`
    t.contains(':') && t.bytes().all(|b| b.is_ascii_digit() || b == b':')
}

fn is_rejected_system_dir(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "windows"
            | "system32"
            | "syswow64"
            | "users"
            | "home"
            | "desktop"
            | "downloads"
            | "documents"
            | "pictures"
            | "music"
            | "videos"
            | "program files"
            | "program files (x86)"
            | "programdata"
            | "appdata"
            | "local"
            | "roaming"
            | "temp"
            | "tmp"
            | "root"
            | "etc"
            | "usr"
            | "var"
            | "opt"
            | "work"
    )
}

// ============================================================================
// Family 4: Communication & Meetings
// ============================================================================

fn parse_comms_or_meeting(exe: &str, title: &str, ctx: &mut ParsedContext) -> bool {
    let tl = title.to_ascii_lowercase();
    match exe {
        "wemeetapp.exe" => {
            ctx.category_hint = Some(Category::MediaMeeting);
            ctx.document = non_empty_string(title);
            let is_login = tl.contains("login") || title.contains("登录");
            ctx.is_media_or_meeting = !is_login
                && (title.contains("腾讯会议")
                    || tl.contains("tencent meeting")
                    || title.contains("会议")
                    || tl.contains("meeting"));
            true
        }
        "zoom.exe" | "cpthost.exe" => {
            ctx.category_hint = Some(Category::MediaMeeting);
            ctx.document = non_empty_string(title);
            ctx.is_media_or_meeting = tl.contains("zoom meeting")
                || tl.contains("zoom webinar")
                || title.contains("Zoom 会议")
                || exe == "cpthost.exe";
            true
        }
        "ms-teams.exe" | "teams.exe" => {
            let in_meeting = tl.contains("meeting")
                || tl.contains("call")
                || title.contains("会议")
                || title.contains("通话");
            ctx.category_hint = Some(if in_meeting {
                Category::MediaMeeting
            } else {
                Category::CommsChat
            });
            ctx.is_media_or_meeting = in_meeting;
            ctx.document = non_empty_string(strip_any_suffix(title, &[" | Microsoft Teams"]));
            true
        }
        "feishu.exe" | "lark.exe" | "dingtalk.exe" => {
            let in_meeting = title.contains("视频会议")
                || title.contains("语音通话")
                || title.contains("会议")
                || tl.contains("meeting")
                || tl.contains("video call");
            ctx.category_hint = Some(if in_meeting {
                Category::MediaMeeting
            } else {
                Category::CommsChat
            });
            ctx.is_media_or_meeting = in_meeting;
            ctx.document = non_empty_string(title);
            true
        }
        "slack.exe" | "discord.exe" => {
            let in_call = tl.contains("huddle") || tl.contains("voice") || tl.contains("call");
            ctx.category_hint = Some(if in_call {
                Category::MediaMeeting
            } else {
                Category::CommsChat
            });
            ctx.is_media_or_meeting = in_call;
            ctx.document = non_empty_string(strip_any_suffix(title, &[" - Slack", " - Discord"]));
            true
        }
        "wechat.exe" | "weixin.exe" | "telegram.exe" | "qq.exe" => {
            let in_call = title.contains("语音通话")
                || title.contains("视频通话")
                || tl.contains("voice call")
                || tl.contains("video call");
            ctx.category_hint = Some(if in_call {
                Category::MediaMeeting
            } else {
                Category::CommsChat
            });
            ctx.is_media_or_meeting = in_call;
            ctx.document = non_empty_string(title);
            true
        }
        _ => false,
    }
}

// ============================================================================
// Family 5: Design, Office, Media & System
// ============================================================================

fn parse_other_apps(exe: &str, title: &str, ctx: &mut ParsedContext) {
    ctx.document = non_empty_string(title);
    match exe {
        "figma.exe" => {
            ctx.category_hint = Some(Category::DesignWriting);
            let doc = strip_any_suffix(title, &[" – Figma", " — Figma", " - Figma"]);
            ctx.document = non_empty_string(doc);
            ctx.project = clean_figma_project_name(doc);
        }
        "winword.exe" | "excel.exe" | "powerpnt.exe" | "wps.exe" | "et.exe" | "wpp.exe" => {
            ctx.category_hint = Some(Category::DesignWriting);
        }
        "potplayermini64.exe" | "potplayermini.exe" | "vlc.exe" | "mpv.exe" => {
            ctx.category_hint = Some(Category::MediaMeeting);
            ctx.is_media_or_meeting = true;
        }
        "spotify.exe" | "cloudmusic.exe" | "qqmusic.exe" => {
            ctx.category_hint = Some(Category::MediaMeeting);
            // Music players intentionally keep `is_media_or_meeting = false`
            // so leaving music open does not prevent AFK cutoff!
            ctx.is_media_or_meeting = false;
        }
        "gemini.exe" => {
            ctx.app_name = "Gemini".into();
            ctx.category_hint = Some(Category::ResearchWeb);
        }
        "claude.exe" => {
            ctx.app_name = "Claude".into();
            ctx.category_hint = Some(Category::ResearchWeb);
        }
        "chatgpt.exe" => {
            ctx.app_name = "ChatGPT".into();
            ctx.category_hint = Some(Category::ResearchWeb);
        }
        "explorer.exe" | "systemsettings.exe" | "taskmgr.exe" | "calculatorapp.exe" => {
            ctx.category_hint = Some(Category::Uncategorized);
        }
        _ => {}
    }
}

// ============================================================================
// String Helpers
// ============================================================================

fn non_empty_string(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn strip_any_suffix<'a>(s: &'a str, suffixes: &[&str]) -> &'a str {
    strip_any_suffix_opt(s, suffixes).unwrap_or(s)
}

fn strip_any_suffix_opt<'a>(s: &'a str, suffixes: &[&str]) -> Option<&'a str> {
    for suf in suffixes {
        if let Some(rest) = strip_suffix_icase(s, suf) {
            return Some(rest.trim_end());
        }
    }
    None
}

fn strip_suffix_icase<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() {
        return None;
    }
    let split_at = s.len() - suffix.len();
    if !s.is_char_boundary(split_at) {
        return None;
    }
    let tail = &s[split_at..];
    if tail.eq_ignore_ascii_case(suffix) {
        Some(&s[..split_at])
    } else {
        None
    }
}

fn strip_prefix_icase<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() || !s.is_char_boundary(prefix.len()) {
        return None;
    }
    if s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn split_once_any<'a>(s: &'a str, seps: &[&str]) -> Option<(&'a str, &'a str)> {
    for sep in seps {
        if let Some((l, r)) = s.split_once(sep) {
            return Some((l.trim(), r.trim()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vscode_cursor_windsurf_zed_jetbrains_vs_obsidian() {
        let c1 = parse_window_context(
            "code.exe",
            "VS Code",
            "● collector.rs - time-trace [WSL: Ubuntu] - Visual Studio Code",
        );
        assert_eq!(c1.project.as_deref(), Some("time-trace"));
        assert_eq!(c1.document.as_deref(), Some("collector.rs"));
        assert_eq!(c1.category_hint, Some(Category::Engineering));

        let c2 = parse_window_context(
            "code.exe",
            "VS Code",
            "Cargo.toml - gauge.code-workspace (Workspace) - Visual Studio Code",
        );
        assert_eq!(c2.project.as_deref(), Some("gauge"));

        let c3 = parse_window_context("cursor.exe", "Cursor", "main.rs - trace - Cursor");
        assert_eq!(c3.project.as_deref(), Some("trace"));

        let c4 = parse_window_context("windsurf.exe", "Windsurf", "lib.rs - alpha - Windsurf");
        assert_eq!(c4.project.as_deref(), Some("alpha"));

        let c5 = parse_window_context("zed.exe", "Zed", "time-trace — main.rs");
        assert_eq!(c5.project.as_deref(), Some("time-trace"));
        assert_eq!(c5.document.as_deref(), Some("main.rs"));

        let c6 = parse_window_context(
            "rustrover64.exe",
            "RustRover",
            "time-trace [C:\\repos\\time-trace] – lib.rs",
        );
        assert_eq!(c6.project.as_deref(), Some("time-trace"));
        assert_eq!(c6.document.as_deref(), Some("lib.rs"));

        let c7 = parse_window_context(
            "devenv.exe",
            "Visual Studio",
            "TraceCore (Debugging) (Administrator) - Microsoft Visual Studio",
        );
        assert_eq!(c7.project.as_deref(), Some("TraceCore"));

        let c8 = parse_window_context(
            "obsidian.exe",
            "Obsidian",
            "Architecture Notes - SecondBrain - Obsidian v1.7.4",
        );
        assert_eq!(c8.project.as_deref(), Some("SecondBrain"));
        assert_eq!(c8.document.as_deref(), Some("Architecture Notes"));
        assert_eq!(c8.category_hint, Some(Category::DesignWriting));
    }

    #[test]
    fn edge_zwsp_and_browser_sites() {
        let edge_en = parse_window_context(
            "msedge.exe",
            "Edge",
            "GitHub - octocat/time-trace: Native Windows Rust tracker and 7 more pages - Personal - Microsoft\u{200B} Edge",
        );
        assert!(edge_en.is_browser);
        assert_eq!(edge_en.site.as_deref(), Some("github.com"));
        assert_eq!(edge_en.project.as_deref(), Some("time-trace"));
        assert_eq!(edge_en.category_hint, Some(Category::Engineering));

        let edge_zh = parse_window_context(
            "msedge.exe",
            "Edge",
            "深入理解 Windows WinEventHook - 知乎 以及另外 3 个页面 - 个人 - Microsoft\u{200B} Edge",
        );
        assert_eq!(edge_zh.site.as_deref(), Some("zhihu.com"));
        assert!(!edge_zh.is_media_or_meeting);

        let gh_pr = parse_window_context(
            "chrome.exe",
            "Chrome",
            "(2) Fix UWP unwrapping · Pull Request #42 · octocat/time-trace - Google Chrome",
        );
        assert_eq!(gh_pr.site.as_deref(), Some("github.com"));
        assert_eq!(gh_pr.project.as_deref(), Some("time-trace"));

        // Additional GitHub tab formats (PR list, Issues list, file-at-branch, compare) -> clean repo name
        let gh_prs = parse_window_context("brave.exe", "Brave", "Pull requests · octocat/time-trace - Brave");
        assert_eq!(gh_prs.site.as_deref(), Some("github.com"));
        assert_eq!(gh_prs.project.as_deref(), Some("time-trace"));

        let gh_issues = parse_window_context("brave.exe", "Brave", "Issues · octocat/gauge - Brave");
        assert_eq!(gh_issues.site.as_deref(), Some("github.com"));
        assert_eq!(gh_issues.project.as_deref(), Some("gauge"));

        let gh_file = parse_window_context(
            "chrome.exe",
            "Chrome",
            "crates/daydial-collector/src/title.rs at main · octocat/time-trace - Google Chrome",
        );
        assert_eq!(gh_file.site.as_deref(), Some("github.com"));
        assert_eq!(gh_file.project.as_deref(), Some("time-trace"));

        let gh_cmp = parse_window_context(
            "msedge.exe",
            "Edge",
            "Comparing main...feat/uia · octocat/byteatlas - Microsoft\u{200B} Edge",
        );
        assert_eq!(gh_cmp.site.as_deref(), Some("github.com"));
        assert_eq!(gh_cmp.project.as_deref(), Some("byteatlas"));

        // Generic GitHub pages MUST set site=github.com with project=None
        let gh_your_repos = parse_window_context("brave.exe", "Brave", "Your Repositories - Brave");
        assert_eq!(gh_your_repos.site.as_deref(), Some("github.com"));
        assert_eq!(gh_your_repos.project, None);

        let bili = parse_window_context(
            "chrome.exe",
            "Chrome",
            "Rust 异步底层原理精讲_哔哩哔哩_bilibili - Google Chrome",
        );
        assert_eq!(bili.site.as_deref(), Some("bilibili.com"));
        assert!(bili.is_media_or_meeting);
        assert_eq!(bili.category_hint, Some(Category::MediaMeeting));

        let yt = parse_window_context(
            "firefox.exe",
            "Firefox",
            "Jon Gjengset — Crust of Rust - YouTube — Mozilla Firefox",
        );
        assert_eq!(yt.site.as_deref(), Some("youtube.com"));
        assert!(yt.is_media_or_meeting);

        let mdn = parse_window_context(
            "brave.exe",
            "Brave",
            "CanvasRenderingContext2D - Web APIs | MDN - Brave",
        );
        assert_eq!(mdn.site.as_deref(), Some("developer.mozilla.org"));

        let docs_rs = parse_window_context(
            "chrome.exe",
            "Chrome",
            "windows::Win32::UI::Accessibility - Rust - Google Chrome",
        );
        assert_eq!(docs_rs.site.as_deref(), Some("docs.rs"));

        let claude = parse_window_context("arc.exe", "Arc", "Architecture Review - Claude - Arc");
        assert_eq!(claude.site.as_deref(), Some("claude.ai"));

        let figma = parse_window_context("chrome.exe", "Chrome", "Trace Chronometer – Figma - Google Chrome");
        assert_eq!(figma.site.as_deref(), Some("figma.com"));
        assert_eq!(figma.project.as_deref(), Some("Trace Chronometer"));
        assert_eq!(figma.category_hint, Some(Category::DesignWriting));

        let figma_app = parse_window_context("figma.exe", "Figma", "Trace Chronometer – Figma");
        assert_eq!(figma_app.project.as_deref(), Some("Trace Chronometer"));
        let figma_drafts = parse_window_context("figma.exe", "Figma", "Drafts – Figma");
        assert_eq!(figma_drafts.project, None);

        let feishu = parse_window_context(
            "msedge.exe",
            "Edge",
            "Q4 Roadmap - 飞书云文档 - Work - Microsoft\u{200B} Edge",
        );
        assert_eq!(feishu.site.as_deref(), Some("feishu.cn"));
        assert_eq!(feishu.category_hint, Some(Category::DesignWriting));

        let x = parse_window_context("chrome.exe", "Chrome", "Rust Lang (@rustlang) / X - Google Chrome");
        assert_eq!(x.site.as_deref(), Some("x.com"));

        let reddit = parse_window_context("chrome.exe", "Chrome", "Zero-cost Win32 in Rust : r/rust - Google Chrome");
        assert_eq!(reddit.site.as_deref(), Some("reddit.com"));

        let so = parse_window_context(
            "chrome.exe",
            "Chrome",
            "winapi - SetWinEventHook Rust - Stack Overflow - Google Chrome",
        );
        assert_eq!(so.site.as_deref(), Some("stackoverflow.com"));
        assert_eq!(so.category_hint, Some(Category::Engineering));

        let gpt = parse_window_context("chrome.exe", "Chrome", "Win32 AFK Design - ChatGPT - Google Chrome");
        assert_eq!(gpt.site.as_deref(), Some("chatgpt.com"));

        let gemini = parse_window_context("chrome.exe", "Chrome", "Google Gemini - Google Chrome");
        assert_eq!(gemini.site.as_deref(), Some("gemini.google.com"));

        let linear = parse_window_context("chrome.exe", "Chrome", "TRC-42 Collector Spec - Linear - Google Chrome");
        assert_eq!(linear.site.as_deref(), Some("linear.app"));

        let jira = parse_window_context("chrome.exe", "Chrome", "[PLAT-9] Memory Audit - Jira - Google Chrome");
        assert_eq!(jira.site.as_deref(), Some("atlassian.net"));

        let notion_web = parse_window_context("chrome.exe", "Chrome", "Design Spec | Notion - Google Chrome");
        assert_eq!(notion_web.site.as_deref(), Some("notion.so"));
    }

    #[test]
    fn terminals_and_meetings() {
        let wt = parse_window_context(
            "windowsterminal.exe",
            "Windows Terminal",
            "Administrator: C:\\Users\\dev\\workspace\\repos\\time-trace\\crates\\src",
        );
        assert_eq!(wt.project.as_deref(), Some("time-trace"));
        assert_eq!(wt.category_hint, Some(Category::Engineering));

        let ps_prompt = parse_window_context("pwsh.exe", "PowerShell", "PS C:\\dev\\my-app> cargo test");
        assert_eq!(ps_prompt.project.as_deref(), Some("my-app"));

        let d_work = parse_window_context("windowsterminal.exe", "Windows Terminal", "D:\\work\\my-app");
        assert_eq!(d_work.project.as_deref(), Some("my-app"));

        let tilde_proj = parse_window_context("warp.exe", "Warp", "~/projects/bar");
        assert_eq!(tilde_proj.project.as_deref(), Some("bar"));

        // Generic shell names & timestamps MUST NOT produce false-positive projects
        for generic in [
            "Windows PowerShell",
            "PowerShell",
            "Command Prompt",
            "cmd.exe",
            "Administrator",
            "pwsh",
            "bash",
            "zsh",
            "wsl",
            "15:47",
            "agy · 15:47",
        ] {
            let parsed = parse_window_context("windowsterminal.exe", "Windows Terminal", generic);
            assert_eq!(parsed.project, None, "generic title `{generic}` must yield project=None");
        }

        let alacritty = parse_window_context("alacritty.exe", "Alacritty", "user@dev:~/repos/gauge/rust");
        assert_eq!(alacritty.project.as_deref(), Some("gauge"));

        let sys32 = parse_window_context(
            "pwsh.exe",
            "PowerShell",
            "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        );
        assert_eq!(sys32.project, None);

        let nvim = parse_window_context(
            "wezterm-gui.exe",
            "WezTerm",
            "engine.rs (~/repos/time-trace/src) - NVIM",
        );
        assert_eq!(nvim.project.as_deref(), Some("time-trace"));
        assert_eq!(nvim.document.as_deref(), Some("engine.rs"));

        let wemeet = parse_window_context("wemeetapp.exe", "Tencent Meeting", "腾讯会议 - 架构评审");
        assert!(wemeet.is_media_or_meeting);
        assert_eq!(wemeet.category_hint, Some(Category::MediaMeeting));

        let zoom = parse_window_context("zoom.exe", "Zoom", "Zoom Meeting");
        assert!(zoom.is_media_or_meeting);

        let teams = parse_window_context("ms-teams.exe", "Teams", "Weekly Sync Meeting | Microsoft Teams");
        assert!(teams.is_media_or_meeting);

        let feishu_call = parse_window_context("feishu.exe", "Feishu", "周会 - 视频会议");
        assert!(feishu_call.is_media_or_meeting);

        let dingtalk = parse_window_context("dingtalk.exe", "DingTalk", "钉钉");
        assert!(!dingtalk.is_media_or_meeting);
        assert_eq!(dingtalk.category_hint, Some(Category::CommsChat));

        let slack_huddle = parse_window_context("slack.exe", "Slack", "Huddle - #eng - Slack");
        assert!(slack_huddle.is_media_or_meeting);

        let discord = parse_window_context("discord.exe", "Discord", "#general - Discord");
        assert!(!discord.is_media_or_meeting);
        assert_eq!(discord.category_hint, Some(Category::CommsChat));

        let wechat = parse_window_context("wechat.exe", "WeChat", "微信");
        assert!(!wechat.is_media_or_meeting);
        assert_eq!(wechat.category_hint, Some(Category::CommsChat));
    }

    #[test]
    fn volatile_title_ticks_share_activity_key() {
        let a = parse_window_context("pwsh.exe", "PowerShell", "cargo build [12/80] 15%");
        let b = parse_window_context("pwsh.exe", "PowerShell", "cargo build [59/80] 74%");
        assert_eq!(build_activity_key("pwsh.exe", &a), build_activity_key("pwsh.exe", &b));
    }

    #[test]
    fn linux_do_github_pages_ai_apps_and_no_micro_split_keys() {
        let ldo = parse_window_context(
            "brave.exe",
            "Brave",
            "LINUX DO - 新的理想型社区 - Brave",
        );
        assert_eq!(ldo.site.as_deref(), Some("linux.do"));
        assert_eq!(ldo.category_hint, Some(Category::ResearchWeb));

        let ldo_post = parse_window_context(
            "brave.exe",
            "Brave",
            "Rust Win32 开发经验分享 - LINUX DO - Brave",
        );
        assert_eq!(ldo_post.site.as_deref(), Some("linux.do"));

        let gh_repos = parse_window_context("brave.exe", "Brave", "Your Repositories - Brave");
        assert_eq!(gh_repos.site.as_deref(), Some("github.com"));
        assert_eq!(gh_repos.category_hint, Some(Category::Engineering));

        let gh_notif = parse_window_context("chrome.exe", "Chrome", "Notifications - Google Chrome");
        assert_eq!(gh_notif.site.as_deref(), Some("github.com"));

        let gemini = parse_window_context("gemini.exe", "Gemini", "Gemini");
        assert_eq!(gemini.app_name, "Gemini");
        assert_eq!(gemini.category_hint, Some(Category::ResearchWeb));

        let claude = parse_window_context("claude.exe", "Claude", "Claude");
        assert_eq!(claude.app_name, "Claude");
        assert_eq!(claude.category_hint, Some(Category::ResearchWeb));

        // Same-tab terminal volatile ticks (clocks & Braille spinners) MUST NOT split ActivityKey,
        // while distinct terminal tabs (`PowerShell` vs `agy · 15:47` vs `DayDial...`) MUST split
        // cleanly so switching tabs never overwrites the previous tab's title in-place.
        let wt1 = parse_window_context("windowsterminal.exe", "Windows Terminal", "PowerShell");
        let wt2 = parse_window_context("windowsterminal.exe", "Windows Terminal", "agy · 15:47");
        let wt2_next = parse_window_context("windowsterminal.exe", "Windows Terminal", "agy · 15:48");
        let wt3 = parse_window_context(
            "windowsterminal.exe",
            "Windows Terminal",
            "⠋ DayDial 缺陷修复 | agent-home",
        );
        let wt3_next = parse_window_context(
            "windowsterminal.exe",
            "Windows Terminal",
            "⠙ DayDial 缺陷修复 | agent-home",
        );
        assert_eq!(
            build_activity_key("windowsterminal.exe", &wt2),
            build_activity_key("windowsterminal.exe", &wt2_next)
        );
        assert_eq!(
            build_activity_key("windowsterminal.exe", &wt3),
            build_activity_key("windowsterminal.exe", &wt3_next)
        );
        assert_ne!(
            build_activity_key("windowsterminal.exe", &wt1),
            build_activity_key("windowsterminal.exe", &wt2)
        );
        assert_ne!(
            build_activity_key("windowsterminal.exe", &wt2),
            build_activity_key("windowsterminal.exe", &wt3)
        );

        // Unknown-domain browser title changes MUST NOT split ActivityKey!
        let b1 = parse_window_context("brave.exe", "Brave", "起始页 - Brave");
        let b2 = parse_window_context("brave.exe", "Brave", "Loading... - Brave");
        assert_eq!(build_activity_key("brave.exe", &b1), build_activity_key("brave.exe", &b2));
        // Known-domain browser switch STILL splits cleanly!
        assert_ne!(build_activity_key("brave.exe", &ldo), build_activity_key("brave.exe", &gh_repos));
    }

    #[test]
    fn braille_spinner_pipe_workspace_and_terminal_context_bucket() {
        // 1. Braille spinners (\u{2800}..\u{28FF}) stripped from terminal & IDE captions
        let spin_proj = parse_window_context(
            "windowsterminal.exe",
            "Windows Terminal",
            "⠋ 修复采集器根因 | daydial",
        );
        assert_eq!(spin_proj.project.as_deref(), Some("daydial"));
        assert_eq!(spin_proj.document.as_deref(), Some("修复采集器根因"));

        let admin_spin = parse_window_context(
            "windowsterminal.exe",
            "Windows Terminal",
            "Administrator: ⠹ cargo test | byteatlas [WSL: Ubuntu]",
        );
        assert_eq!(admin_spin.project.as_deref(), Some("byteatlas"));
        assert_eq!(admin_spin.document.as_deref(), Some("cargo test"));

        // 2. Generic host/root workspaces MUST NOT shadow task-title project inference
        for generic_ws in [
            "agent-home",
            "Users",
            "Desktop",
            "Documents",
            "home",
            "projects",
            "repos",
            "workspace",
        ] {
            let title = format!("⠸ 检查 daydial 项目缺陷 | {generic_ws}");
            let parsed = parse_window_context("windowsterminal.exe", "Windows Terminal", &title);
            assert_eq!(
                parsed.project, None,
                "generic workspace `{generic_ws}` must not populate project_hint"
            );
        }

        // Shell pipeline commands after `|` must not become fake projects
        let pipe_cmd = parse_window_context(
            "windowsterminal.exe",
            "Windows Terminal",
            "cargo test | rg error",
        );
        assert_eq!(pipe_cmd.project, None);
        let pipe_single = parse_window_context(
            "windowsterminal.exe",
            "Windows Terminal",
            "git log | less",
        );
        assert_eq!(pipe_single.project, None);

        // 3. `terminal_context_bucket` collapses volatile ticks & caps at 32 chars
        assert_eq!(
            terminal_context_bucket("⠋ DayDial 缺陷修复 | agent-home"),
            terminal_context_bucket("⠙ DayDial 缺陷修复 | agent-home")
        );
        assert_eq!(
            terminal_context_bucket("agy · 15:47"),
            terminal_context_bucket("agy · 15:48")
        );
        assert_eq!(terminal_context_bucket("agy · 15:47"), "agy");
        assert_eq!(terminal_context_bucket("15:47"), "");
        assert_eq!(
            terminal_context_bucket("cargo build [12/80] 15%"),
            terminal_context_bucket("cargo build [59/80] 74%")
        );
        assert_ne!(
            terminal_context_bucket("DayDial专注修复"),
            terminal_context_bucket("agy · 15:47")
        );
        assert_ne!(
            terminal_context_bucket("agy · 15:47"),
            terminal_context_bucket("PowerShell")
        );
        let long_bucket = terminal_context_bucket(
            "⠋ 这是一个非常非常长而且超过三十二个字符的终端任务标题用于验证截断上限",
        );
        assert!(long_bucket.chars().count() <= 32);
    }

    #[test]
    fn browser_title_parses_academic_design_ai_and_localhost_domains_zero_plugin() {
        let cases = [
            (
                "深度学习在大模型中的应用 - 中国知网 - Microsoft Edge",
                "cnki.net",
                Category::ResearchWeb,
            ),
            (
                "文献检索 - CNKI - Google Chrome",
                "cnki.net",
                Category::ResearchWeb,
            ),
            (
                "attention mechanism - Google Scholar - Microsoft Edge",
                "scholar.google.com",
                Category::ResearchWeb,
            ),
            (
                "transformer - 谷歌学术 - Google Chrome",
                "scholar.google.com",
                Category::ResearchWeb,
            ),
            (
                "[2401.12345] Scaling Laws | arXiv - Brave",
                "arxiv.org",
                Category::ResearchWeb,
            ),
            (
                "Thesis_2026 - Overleaf, Online LaTeX Editor - Google Chrome",
                "overleaf.com",
                Category::DesignWriting,
            ),
            (
                "Swiss Dashboard UI - Dribbble - Microsoft Edge",
                "dribbble.com",
                Category::DesignWriting,
            ),
            (
                "长文本论文总结 - Kimi - Microsoft Edge",
                "kimi.moonshot.cn",
                Category::ResearchWeb,
            ),
            (
                "代码重构助手 - 豆包 - Google Chrome",
                "doubao.com",
                Category::ResearchWeb,
            ),
            (
                "localhost:5173/dashboard - Google Chrome",
                "localhost",
                Category::Engineering,
            ),
            (
                "127.0.0.1:8080/api/docs - Microsoft Edge",
                "127.0.0.1",
                Category::Engineering,
            ),
        ];

        for (raw_title, expected_site, expected_cat) in cases {
            let ctx = parse_window_context("msedge.exe", "Microsoft Edge", raw_title);
            assert_eq!(
                ctx.site.as_deref(),
                Some(expected_site),
                "failed site inference for `{raw_title}`"
            );
            assert_eq!(
                ctx.category_hint,
                Some(expected_cat),
                "failed category hint for `{raw_title}`"
            );
        }
    }
}
