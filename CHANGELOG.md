# 更新日志 / Changelog

记录 DayDial 每个公开版本的主要更新（中文在前，英文版折叠在各版本末尾）。

## [0.5.0] - 2026-12-16

新增按程序所在目录/软件库一键批量归类（#3）、跨软件与网页的「专注组合」连续深度专注（#4），以及零联网「检查新版」入口与一批交互、性能及统计稳定性修复。

### 主要更新

- **按程序所在目录与软件库批量归类（#3）**
  - **目录归类视图与一键归类**：在「分类与规则」新增「目录归类」标签页，自动识别 Steam 等常见游戏/软件库及包含多款已记录软件的公共目录，支持一键归入内置「游戏与娱乐」或其他分类，也可点「+ 选文件夹…」任选目录，并通过行内层级标签一键放宽到上级目录。
  - **就地生效范围切换**：在「今日」点应用分类下拉时，可直接在弹层顶部切换「仅此软件」或「整个目录/软件库」，无需跳页即可完成目录级批量归类；单个软件随时可再单独改类覆盖目录规则。
  - **路径匹配规则与隐私保护**：规则支持按路径匹配与排除（`dir:` / `path:`），旧版配置文件自动无损补齐「游戏与娱乐」分类；开启隐私模式（`P`）后隐藏本机软件库探测、真实目录路径与匹配软件清单。
- **专注组合：跨工具工作流连续专注（#4）**
  - **扁平工作流组合**：在设置中新增「专注组合」管理页，可将同一工作流中的多个桌面应用、网页域名/标题或安装目录编为一组（如 编辑器 + 终端 + 文档站点 + AI 助手），组内成员互相切换时自动延续当前深度专注，不再被切碎。
  - **清晰的单一真相源边界**：是否可开启深度专注、是否为分心仍完全由「分类与规则」决定——分心项不会被专注组合悄悄豁免，显式属于不同项目的窗口也不会被跨项目混淆。
  - **实时预览与一键勾选**：支持从最近使用的软件、网站与目录一键勾选入组，并实时对比启用组合前后今日深度专注时长与切屏次数的变化。
- **零联网「检查新版」入口与界面优化**
  - 偏好设置页脚新增「检查新版 ›」跳转入口：Microsoft Store 版直达商店应用页，独立版直达 GitHub Releases 最新页，继续保持纯本地零后台联网。
  - 整合设置页中的桌面浮条展示模式选项，精简卡片层级。
  - 优化「目录归类」与「专注组合」的悬停命中与缓存机制：悬停行文字与成员标签即时响应、卡片贴紧当前行下方且不遮挡右侧操作按钮，悬停与滚动时零重复路径扫描。
- **统计准确度与运行时稳定性修复**
  - 统一历史数据重算时的状态归一化与中英文详细日报输出。
  - 修复浏览器域名缓存淘汰不同步、采集钩子超时线程残留、面板冷启动初始化差异及多实例唤起守卫等边界问题。

### 下载

- **`DayDial-Setup-0.5.0-x64.exe`**（推荐，约 `2.9 MiB`）：用户级 Windows 安装程序（装入 `%LOCALAPPDATA%\Programs\DayDial`，免管理员权限，支持简体中文与英文向导）。
- **PowerShell 一键安装/升级**：`irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.5.0-windows-x64.zip`**（约 `1.2 MiB`）：绿色便携包，内含单文件 `daydial.exe`（`2.41 MiB`，托盘常驻 `2.2 MB`）与文档。
- **`SHA256SUMS.txt`**：安装程序与便携包的 SHA-256 校验文件。

<details>
<summary>English Release Notes</summary>

Folder/library batch categorization (#3), flat cross-app & web Focus Groups (#4), a zero-network Check Updates link, plus hover/render caching and runtime stability fixes.

### Highlights

- **Batch Categorization by Folder & Software Library (#3)**
  - **Folders view & 1-click library mapping**: Added a dedicated `Folders` tab in Rules & Categories that surfaces recognized game/app libraries (such as `steamapps\common`) and multi-app shared folders for 1-click assignment, alongside `+ Pick Folder…` and inline parent-level widening chips.
  - **In-place scope switching**: The Today category picker popover now lets you toggle between classifying a single app or its parent folder/library without leaving the page; per-app overrides continue to take precedence whenever needed.
  - **Path clauses & Privacy Mode protection**: Rules support folder/path include and exclude clauses (`dir:` / `path:`), legacy configs auto-upgrade with the built-in Games & Play category, and Privacy Mode (`P`) hides local library probing, real folder paths, and matched app lists end-to-end.
- **Focus Groups for Cross-Tool Workflows (#4)**
  - **Flat workflow groups**: Added a `Focus Groups` settings subpage where related apps, web domains/titles, and tool directories can be grouped so switching among them sustains an active Deep Focus block instead of fragmenting it.
  - **Single source of truth**: Categories & Rules remain the sole authority for Deep vs. Neutral vs. Distraction roles—distracting items are never silently exempted by a group, and explicitly distinct projects remain separate.
  - **Quick-pick & live today preview**: Add items in one click from recent activity with a live preview of how the group affects today's Deep Focus duration and context-switch count.
- **Zero-Network Check Updates Link & UI Polish**
  - Added a `Check Updates ›` external link in the Preferences footer (opening the Microsoft Store page for Store builds or GitHub Releases for standalone installs) while preserving strict zero-network isolation.
  - Consolidated floating capsule display-mode settings into a single Preferences card.
  - Fixed sluggish hover tracking and added render caching in `Folders` and `Focus Groups` so hovering row text or member chips responds immediately without obscuring right-hand action buttons or rescanning paths on every frame.
- **Analytics & Runtime Reliability Fixes**
  - Aligned legacy segment state normalization during historical recalculation and brought English detailed Markdown reports into parity with Chinese output.
  - Fixed browser domain cache eviction desync, collector hook timeout thread leaks, panel cold-start parity, and multi-instance tray toggle guards.

### Downloads

- **`DayDial-Setup-0.5.0-x64.exe`** (Recommended, about `2.9 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.5.0-windows-x64.zip`** (about `1.2 MiB`): Portable archive with `daydial.exe` (`2.41 MiB`, `2.2 MB` resident tray RAM) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

</details>

## [0.4.1] - 2026-12-14

新增中英文界面实时切换、自动对齐系统阅读体量的字体与缩放方案（#1），以及完整的内置分类与内置规则自定义管理（#2）。

### 主要更新

- **中英文界面实时切换**
  - 顶栏（`EN` / `中文`）与偏好设置支持一键热切，主面板、托盘菜单、桌面浮条、导出报告及 DirectWrite 字体同步切换，无需重启。
- **字体清晰度、ClearType 与自动界面缩放（#1）**
  - **开箱自动对齐与系统文本大小联动**：主面板默认视觉基准校准至 `1.12×`（100% 系统缩放下正文对齐 Windows 11 原生 `14px` 体量），主窗口开启 ClearType 抗锯齿，中文界面优先使用 `Microsoft YaHei UI`，并在 `WM_SETTINGCHANGE` 时实时跟随 Windows「辅助功能 → 文本大小（`TextScaleFactor`）」。
  - **步进微调与快捷键**：偏好设置新增 `− 自动 +` 步进调节（`80%–200%`），主面板支持 `Ctrl +` / `Ctrl -` / `Ctrl 0` 随时缩放复位，并统一修复小于 100% 有效缩放下的面板指针判定、原生输入框与浮条坐标对齐。
- **内置分类与内置规则完整自定义（#2）**
  - **内置分类可隐藏**：除兜底「未分类」外，所有内置分类均可在「分类管理」中隐藏或恢复（保留历史记录），继续支持自定义分类名称、8 种色标与深度专注 / 常规活跃 / 分心打断属性。
  - **自定义与内置规则隔离及清理**：自定义规则置顶，新增「仅自定义」筛选与规则关键词实时搜索；内置默认规则归入可折叠分组，支持单条启停/删除、分组头一键「全部停用/启用」与二次确认「清空内置」，底部随时可两步「恢复默认规则」（不影响自定义规则）；悬停启用圆点与 `docs.rs +8` 等多目标规则时展示完整明细提示。
  - **规则引擎、日报与脱敏修复**：删除、停用或收窄修改内置规则以及隐藏内置分类后，拦截历史 `seg.cat` 回退复活；分心分类下的单条规则取消「分心」时同步将 `focus_role` 降为 `Neutral`；规则编辑器支持带空格引号与多条件无损回环；详细日报补齐自定义分类渲染；隐私模式（`P`）脱敏全链路覆盖自定义/改名分类名及 ASCII slug（含界面、CLI、Markdown、CSV 与 JSON 导出）。

### 下载

- **`DayDial-Setup-0.4.1-x64.exe`**（推荐，约 `2.8 MiB`）：用户级 Windows 安装程序（装入 `%LOCALAPPDATA%\Programs\DayDial`，免管理员权限，支持简体中文与英文向导）。
- **PowerShell 一键安装/升级**：`irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.4.1-windows-x64.zip`**（约 `1.1 MiB`）：绿色便携包，内含单文件 `daydial.exe`（`2.20 MiB`，托盘常驻 `2.3 MB`）与文档。
- **`SHA256SUMS.txt`**：安装程序与便携包的 SHA-256 校验文件。

<details>
<summary>English Release Notes</summary>

Bilingual GUI switching, automatic readability & DPI scaling calibration (#1), and full built-in rule & category customization (#2).

### Highlights

- **Bilingual Chinese / English Desktop GUI**
  - Switch between Simplified Chinese and English directly from the top bar (`EN` / `中文`) or Preferences, synchronizing dashboard views, tray menus, floating capsule, reports, and language-specific DirectWrite fonts without restarting.
- **Crisper Typography, ClearType & Automatic UI Scaling (#1)**
  - **Auto-calibrated baseline & Windows Text Size support**: Calibrated the default main-panel scale (`1.12×`, matching native Windows 11 `14px` body typography at 100% OS DPI), switched the opaque panel target to ClearType antialiasing, prioritized `Microsoft YaHei UI` in Chinese UI, and automatically followed Windows Accessibility Text Size (`TextScaleFactor`) live on `WM_SETTINGCHANGE`.
  - **Stepped override & shortcuts**: Added an `80%–200%` stepped override (`− Auto +`) in Preferences plus `Ctrl +` / `Ctrl -` / `Ctrl 0` shortcuts, with unified sub-100% DPI hit-testing across the panel, native inputs, and floating capsule.
- **Full Built-in Category & Rule Customization (#2)**
  - **Hide unused built-in categories**: Any built-in category (except the `Uncategorized` fallback) can now be hidden or restored while keeping historical records intact, alongside custom categories with 8 swatches and Deep / Neutral / Distraction roles.
  - **Clean built-in vs. custom rule management**: Isolated custom rules above a collapsible `Built-in Defaults` section, added a `Custom` filter chip and live rule search bar, enabled per-rule toggle/delete for built-in rules, added batch `Disable All` / `Enable All` and 2-step `Clear All` built-in controls plus 2-step `Restore Built-ins` (preserving all custom rules), and added rich hover tooltips showing full multi-target lists.
  - **Rule engine, report & Privacy Mode fixes**: Suppressed collector `seg.cat` resurrection for deleted, disabled, or narrowed built-in rules and hidden categories; downgraded `focus_role` to `Neutral` when distraction is explicitly disabled on a distraction category; added lossless quoted/multi-clause rule editor round-tripping; rendered custom categories in Detailed Daily Markdown reports; and extended zero-leak Privacy Mode (`P`) redaction to custom/renamed category names and ASCII slugs across UI, CLI, Markdown, CSV, and JSON exports.

### Downloads

- **`DayDial-Setup-0.4.1-x64.exe`** (Recommended, about `2.8 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.4.1-windows-x64.zip`** (about `1.1 MiB`): Portable archive with `daydial.exe` (`2.20 MiB`, `2.3 MB` resident tray RAM) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

</details>

## [0.4.0] - 2026-12-13

跨应用项目归并、后台放歌防误伤与复盘闭环更新，并接入 Microsoft Store MSIX 打包流程。

### 主要更新

- **跨应用项目归并与后台放歌防误伤**
  - **动态终端与 AI IDE 标题解析**：支持解析 Windows Terminal 的 `<任务> | <工作区>` 与盲文加载动画标题，识别 `Antigravity.exe` 等编辑器，并在 IDE、终端与浏览器间自动归并同一工作区项目。
  - **活跃输入下的后台音频保护与历史自愈**：打字写代码时后台听歌或副屏放音频不再把深度专注降级为被动影音；读取 v0.4 之前的历史数据时自动无损修复误标为 `passive_media` 的编码/写作片段。
- **深度专注判定诊断、阈值设置与时间轴聚焦对比**
  - 悬停 `深度专注 ⓘ` 或 `最长连续` 可查看清晰判定口径，在 `0m` 当天会指出最接近达标的专注段及打断原因。
  - 偏好设置新增深度专注达标门槛（`15m / 20m / 25m`）与切屏宽限（`90s / 3m / 5m`）切换并即时重算历史；筛选时间轴时对非命中段做去饱和弱化高亮。
- **时间轴改归属项目与重复项目合并**
  - 点击任意时间轴色块固定检查卡后，可直接修改、行内新建或清空所属项目（`改项目 ▾`），或在管理页合并重复发现的项目，均非破坏性写入 `annotations/`。
- **专注倒计时暂停、自定义时长与轮次落盘**
  - 托盘轻浮窗与桌面浮条均支持 `1–180m` 自定义时长、中途暂停/恢复与 `+5m` 延时，完成轮次自动记入 `annotations/` 供当日与日报复盘。
- **敏感项目锁**
  - 为私密或客户仓库上锁后，即使未开启全局隐私模式（`P`），导出 3:2 PNG/SVG 分享卡、Markdown 日报、CSV/JSON 与 CLI `today` 也会自动匿名受保护项目及其标题、域名和备注。
- **纯 Rust 本地 ZIP 备份与清理加固**
  - 设置页与 `daydial backup --out <file>.zip` 支持零外部依赖本地打包备份；界面导出 CSV 与覆写/敏感锁保持一致；新增运行中采集器的 `PurgeJournal`（`WM_APP_DATA_PURGED`）同步防止已清理数据回刷。
- **Microsoft Store（MSIX）打包流水线**
  - 在 Release 工作流中接入 Partner Center `AppxManifest.xml` 校验与 Windows SDK `.msix` 自动打包（`scripts/package-msix.ps1`）。

### 下载

- **`DayDial-Setup-0.4.0-x64.exe`**（约 `2.8 MiB`） / **`daydial-v0.4.0-windows-x64.zip`**（约 `1.0 MiB`，单文件 `2.08 MiB`） / **`SHA256SUMS.txt`**

<details>
<summary>English Release Notes</summary>

Cross-app project attribution, background-audio focus protection, and workflow closure update — alongside official Microsoft Store MSIX packaging readiness.

### Highlights

- **Cross-App Project Attribution & Background Audio Protection**
  - **Dynamic terminal & AI IDE title parsing**: Parses `<task> | <workspace>` and Braille task spinners in Windows Terminal, recognizes `Antigravity.exe` alongside VS Code, Cursor, Zed, JetBrains, and Visual Studio, and reconciles auto-discovered local workspaces across editors, terminals, and browser tabs.
  - **Active-input background audio protection & historical healing**: Listening to music or playing secondary-monitor audio while actively typing/coding no longer downgrades deep focus to passive media; legacy coding/writing segments stamped `passive_media` by pre-v0.4 collectors are healed non-destructively at read time.
- **Transparent Deep Focus Diagnostics, Threshold Controls & Timeline Spotlight**
  - Hovering `深度专注 ⓘ` or `最长连续` displays plain-language qualification rules and, on `0m` days, diagnoses the closest near-miss focus stretch and what interrupted it.
  - Added segmented controls in Preferences (`3`) for Deep Focus threshold (`15m / 20m / 25m`) and switch grace (`90s / 3m / 5m`) with instant historical recalculation, plus two-pass desaturated ghost-track spotlight contrast when filtering the timeline.
- **Timeline Project Reassignment & Duplicate Project Merging**
  - Click any timeline segment to pin its inspector and reassign, inline-create, or clear its project (`改项目 ▾`), or merge duplicate discovered projects from Preferences (`3`) — all stored non-destructively in `annotations/` without altering raw `events/` logs.
- **Focus Sprint Pause, Custom Duration & Sprint Persistence**
  - Focus timers in the tray popover and floating capsule now support `1–180m` custom durations, mid-sprint pause/resume, `+5m` extension, and automatic persistence of completed sprints to `annotations/` for Today and standup reviews.
- **Sensitive Project Lock**
  - Lock specific client or private repositories so exported 3:2 PNG/SVG share cards, Markdown standups, CSV/JSON exports, and CLI `today` summaries automatically anonymize locked projects (along with titles, domains, and notes) even when global Privacy Mode (`P`) is off.
- **One-Click Pure-Rust Local ZIP Backup & Purge Hardening**
  - Added a dependency-free local Store ZIP backup in Preferences and `daydial backup --out <file>.zip` (propagating all directory/file I/O errors cleanly), UI CSV export parity with annotations and sensitive locks, and live daemon `PurgeJournal` (`WM_APP_DATA_PURGED`) synchronization so running collectors never re-flush purged apps or dates.
- **Microsoft Store (MSIX) Packaging Pipeline**
  - Wired Partner Center `AppxManifest.xml` identity verification and automated Windows SDK `.msix` packaging (`scripts/package-msix.ps1`) into the Release workflow.

### Downloads

- **`DayDial-Setup-0.4.0-x64.exe`** (Recommended, about `2.8 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.4.0-windows-x64.zip`** (about `1.0 MiB`): Portable archive with `daydial.exe` (`2.08 MiB`, `2.3 MB` resident tray RAM) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

</details>

## [0.3.1] - 2026-12-11

专注判定准确度与稳定性更新：收紧深度专注块、最长连续与分心打断口径，对齐实时浮条与当日复盘数值，并修复一批边界问题。

### 主要改进

- **更准确的深度专注与连续段计算**
  - **不再因末尾零碎切屏抹掉整段深度专注**：40 分钟专注后短暂来回切屏时保留已达标的深度片段。
  - **实时与复盘口径统一**：托盘/浮条实时统计与完整日报复用同一套判定逻辑。
  - **更合理的伴随计分与防误分类**：核心深度活动须至少占一半时长；窗口标题站点关键词仅对浏览器生效，避免 VS Code 打开 `bilibili_api.rs` 或微信群名含 `GitHub` 误判。
  - **切屏宽限与打断识别更准确**：宽限内短切仍记分心但不打断专注块；同浏览器切不同站点或途经资源管理器/新标签页落入分心窗口可准确捕捉；离开/锁屏返回后的首个窗口不再误算打断。
- **实时浮条、计时器与边界修复**
  - 浮条仅在真正处于达标深度专注块内亮绿，里程碑节点跟随自定义阈值；专注倒计时支持捕获 15 秒内的短分心；跨午夜 00:00 干净切分；影音/会议状态切换按边界分段；修改阈值后自动刷新缓存并同步全视图。
- **稳定性与发版加固**
  - 修复非 ASCII 文本切片、PNG 导出尺寸校验、Win32 弹窗处理、跨午夜崩溃恢复与内置正则规则边界问题；为 Release 工作流补充并发与超时保护。

### 下载

- **`DayDial-Setup-0.3.1-x64.exe`**（约 `2.66 MiB`） / **`daydial-v0.3.1-windows-x64.zip`**（约 `925 KiB`，单文件 `1.74 MiB`） / **`SHA256SUMS.txt`**

<details>
<summary>English Release Notes</summary>

Focus-tracking accuracy and stability update. Tightens how deep work blocks, longest continuous streaks, and distractions are judged, keeps the live tray/capsule numbers in sync with daily reviews, and folds in stability hardening.

### What's Improved

- **More Accurate Deep Focus & Longest Continuous Streaks**
  - **No more losing a solid deep block to a messy tail**: A 40-minute focus session followed by brief back-and-forth switching no longer gets wiped out as a whole; DayDial now keeps the qualifying deep stretch intact.
  - **Consistent live vs. review numbers**: Real-time totals in the tray/capsule and full daily summaries now use the exact same calculation rules.
  - **Smarter companion credit & fewer false classifications**: Briefly opening an editor followed by long AI chat no longer counts as deep focus (at least half the block must be core deep work). Website keyword matching from window titles now applies only to browsers, so editing `bilibili_api.rs` in VS Code or opening a WeChat group named `GitHub` won't be misclassified.
  - **Clearer grace & cross-project rules**: Brief interruptions within the grace period (default 90 s) still count as distractions without breaking your focus block; switching directly between two coding projects counts as one continuous focus run while still recording the project switch; away time and short detours share one unified grace budget.
  - **Better interruption detection**: Switching between different sites in the same browser (e.g. docs to Zhihu, or a web meeting to Bilibili) and detours that pass briefly through a neutral window (like File Explorer or a New Tab) before landing on chat/video are now accurately caught as interruptions. Returning from a longer lock/AFK break no longer falsely flags the first app you open as an interruption.
- **Live Capsule, Timer & Boundary Fixes**
  - **Accurate live Deep Focus indicator**: The capsule now turns green only when you are genuinely inside a qualifying deep block, and its milestone tick follows your configured deep-focus threshold instead of assuming 25 minutes.
  - **Catching quick distractions during focus timers**: Switching to a distracting app for under 15 seconds is now detected immediately by the active focus countdown.
  - **Clean midnight & meeting/video splits**: Working past midnight now splits and saves yesterday's portion at 00:00 so the new day starts clean; entering and leaving passive video/meeting playback splits segments instead of rewriting earlier states.
  - **Instant live refresh & custom threshold support**: Changing deep-focus duration/grace thresholds automatically refreshes cached history; all dashboard KPIs, heatmap tooltips, SVG cards, and reports respect custom thresholds instead of hardcoding `25m`; saving offline logs or overrides updates live stats immediately.
  - **Clearer labels & tie-breaking**: Weekly longest-block ties pick the latest day consistently; Top Apps in CLI and detailed reports show distraction entry counts clearly instead of conflating them with focus interruptions.
- **Stability & Release Hardening**
  - Fixed edge-case crashes and bugs in non-ASCII text slicing, PNG export size checks, Win32 popup/modal handling, collector control updates, cross-midnight crash recovery, and built-in regex rules.
  - Added concurrency and timeout safeguards to the automated Release workflow.

### Downloads

- **`DayDial-Setup-0.3.1-x64.exe`** (Recommended, about `2.66 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.3.1-windows-x64.zip`** (about `925 KiB`): Portable archive with `daydial.exe` (`1.74 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

</details>

## [0.3.0] - 2026-12-09

功能与安全加固版本：新增跨天全文搜索、任意起止日期区间汇总、非破坏性离线补录与单段备注、零依赖线性时间正则规则、本地滚动崩溃日志与简体中文安装向导。

### 主要更新

- **跨天历史检索（`Ctrl+F`）**：支持按标题、项目、域名和备注全文检索历史活动并一键跳转对应日期，CLI `search` 同步支持 `--since` / `--until`。
- **任意日期区间汇总与双语报告**：`summary` / `report` / `export` / `search` 支持 `--since` / `--until` 自定义区间及 `--lang zh|en|auto`。
- **离线补录与单段备注（`annotations/`）**：支持通过 `+ 补录`、离开返回横幅或 `daydial log` / `annotate` 追加离线记录、改单段分类和写备注，不改动原始 `events/` 日志。
- **内置线性时间正则与排除规则（`mini_regex`）**：零外部 `regex` 依赖支持 `re:` 正则与 `!` 排除条件，防止 ReDoS 并实时重算历史。
- **本地崩溃日志（`crash.log`）、安全打包与修复**：记录上限 64 KiB 的滚动崩溃诊断；动态 DLL 加载锁定 `System32`；尊重任务管理器 `StartupApproved\Run` 自启状态；新增简体中文 Inno Setup 安装向导、CI/Release 自动化与 SLSA 溯源证明，并修复桌面浮条点击/拖拽捕获顺序、隐私模式编辑框脱敏与多处边界问题。

### 下载

- **`DayDial-Setup-0.3.0-x64.exe`**（约 `2.65 MiB`） / **`daydial-v0.3.0-windows-x64.zip`**（约 `911 KB`，单文件 `1.72 MiB`） / **`SHA256SUMS.txt`**

<details>
<summary>English Release Notes</summary>

Feature, security, and release-hardening update introducing cross-day history search, arbitrary date-range rollups, append-only offline logging & segment annotations, zero-dependency linear-time regex rules, local crash diagnostics, Simplified Chinese installer support, and Privacy Mode / capture fixes.

### Highlights

- **Cross-Day History Search (`Ctrl+F`)**
  - Added a floating `Ctrl+F` full-text search overlay across activity titles, projects, domains, and manual notes with instant click-to-jump navigation to the matching date, plus `--since` / `--until` range support in `daydial search`.
- **Arbitrary Date-Range Rollups & Bilingual Reports**
  - Added `--since YYYY-MM-DD --until YYYY-MM-DD` range rollups across `summary`, `report`, `export` (JSON / CSV / Markdown), and `search`, breaking free of fixed calendar week/month boundaries.
  - Added `--lang zh|en|auto` report localization (including English display mapping such as `Terminal`).
- **Append-Only Offline Logging & Segment Annotations (`annotations/`)**
  - Introduced non-destructive `annotations/YYYY-MM-DD.jsonl` overlays for offline activities (`daydial log`, `+ 补录` button, and optional AFK-return banner) and per-segment category overrides / text notes (`daydial annotate`, inline segment note modal) without modifying raw `events/` logs.
  - Aligned `purge_date` / `purge_app` with `annotations/` and `recent_away_span` cleanup.
- **Zero-Dependency Linear-Time Regex & Exclusion Rules (`mini_regex`)**
  - Built an in-tree Thompson NFA regex engine (`re:...`, `app:re:...`, `dom:re:...`) immune to ReDoS with zero external `regex` crate dependency, alongside `!` exclusion clauses (`!keyword`, `!re:...`) and live non-destructive history recalculation.
- **Local Rolling Crash Diagnostics (`crash.log`)**
  - Installed a zero-steady-state-overhead panic hook writing rolling diagnostics (`crash.log` / `crash.log.1`, capped at 64 KiB) with concurrency locking and automatic suppression of interactive error dialogs in CLI, `--no-ui`, `--self-test`, and `--capture` modes.

### Security, Packaging & CI

- **System32 DLL Load Locking & Caching**: Locked dynamic `LoadLibraryExW` calls for `d2d1.dll`, `dwrite.dll`, `dwmapi.dll`, and `comdlg32.dll` to `LOAD_LIBRARY_SEARCH_SYSTEM32` with `OnceLock` handle caching.
- **Autostart & `StartupApproved` Reconciliation**: Honored Windows Task Manager's `StartupApproved\Run` disabled state when reading or re-enabling login autostart, with enlarged registry read buffer handling.
- **Installer, PowerShell & Release Pipeline**:
  - Added a Simplified Chinese Inno Setup 6 language overlay (`packaging/ChineseSimplified.isl`, UTF-8 without BOM), preserved `REG_EXPAND_SZ` when editing User `PATH` in both `packaging/daydial.iss` and `install.ps1`, and fixed `install.ps1` generating `uninstall.ps1` with UTF-8 BOM + single-quote escaping so non-ASCII Windows usernames uninstall cleanly.
  - Added `SECURITY.md` and GitHub Actions CI (`ci.yml`) & Release (`release.yml`) workflows with strict `objdump` IAT audit gating, cross-file version consistency verification, `CHANGELOG.md`-sourced release notes, and SLSA build provenance attestations (`actions/attest-build-provenance@v2`).

### Fixes

- **Floating Capsule Click & Drag Capture Order**: Fixed `WM_LBUTTONUP` calling `ReleaseCapture()` before `drag.finish()`, which caused synchronous `WM_CAPTURECHANGED` re-entry to cancel capsule clicks and drags, backed by a Win32 regression test.
- **Privacy Mode (`P`) Zero-Leak Hardening**: Guarded segment-note and custom-rule edit modals against plaintext exposure under Privacy Mode, re-ran live search redaction and closed sensitive inline editors on external `WM_APP_SYNC_CONFIG` privacy toggles, and redacted `match_app` / `exclude_app` patterns in snapshots.
- **Dashboard, Rules & CLI Reliability**:
  - Kept the `Ctrl+F` search overlay open when expanding from the Tray Popover into the full window.
  - Switched `WM_APP_OPEN_OFFLINE_LOG` to the target event date instead of clamping to a previously viewed historical date.
  - Closed `--demo` write gaps across daemon config/autostart actions and CLI `log` / `annotate` / `purge`.
  - Fixed a potential UTF-8 slicing panic in `format_rule_pattern`, prevented non-ASCII rule ID collisions, preserved prefixes and exclusion clauses when editing rules, and prevented subcommand keywords from hijacking positional `log` / `search` arguments.

### Downloads

- **`DayDial-Setup-0.3.0-x64.exe`** (Recommended, about `2.65 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.3.0-windows-x64.zip`** (about `911 KB`): Portable archive with `daydial.exe` (`1.72 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

</details>

## [0.2.1] - 2026-12-03

聚焦修复桌面浮条「顶边自动隐藏」在单屏环境与长时间专注/提醒触发下的失效问题。

### 修复

- **提醒与计时期间维持顶边自动隐藏**：常驻浮条开启顶边自动隐藏后，即使触发 60 分钟久坐护眼提醒、分心提醒或专注倒计时，也会正常收进 9 px 彩色顶边窄条并在鼠标贴边时滑出。
- **自动隐藏定时器与悬停可靠性**：使 `TIMER_TOP_AUTO_HIDE` 跨采集刷新、配置重载和 DPI 变化具备自愈能力；修复分层窗口漏收 `WM_MOUSELEAVE` 或中断拖拽导致卡住无法收起的问题。

### 下载

- **`DayDial-Setup-0.2.1-x64.exe`** / **`daydial-v0.2.1-windows-x64.zip`**（单文件 `1.56 MiB`） / **`SHA256SUMS.txt`**

<details>
<summary>English Release Notes</summary>

Focused bugfix release hardening floating capsule **top-edge auto-hide** on single-monitor setups and long uninterrupted work sessions.

### Fixes

- **Top-Edge Auto-Hide Persistence During Nudges & Timers**
  - Fixed a regression where enabling a pinned floating capsule with **Top-Edge Auto-Hide** stopped hiding once continuous screen time crossed the 60-minute stretch nudge threshold (`StretchAlert`), distraction nudge threshold (`DistractionAlert`), or an active focus timer.
  - Pinned capsules with top-edge auto-hide enabled now always collapse cleanly into the color-coded 9 px top peek strip (emerald / amber / crimson) and expand on top-edge hover, while tray-only auto-surfaces (`visible = false`) continue to appear fully expanded for legibility.
- **Auto-Hide Timer & Hover Reliability**
  - Made `TIMER_TOP_AUTO_HIDE` synchronization idempotent and self-healing across collector updates, periodic ticks, config reloads, and DPI changes so polling can never remain permanently stopped after state transitions.
  - Prevented a missed `WM_MOUSELEAVE` on layered windows from freezing collapse when a hover tooltip was open, added `WM_CAPTURECHANGED` handling to recover cleanly from interrupted drags, and aligned initial collapsed peek sizing with `PILL_W_MAX_DIP`.

### Downloads

- **`DayDial-Setup-0.2.1-x64.exe`** (Recommended): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.2.1-windows-x64.zip`**: Portable archive with `daydial.exe` (`1.56 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for all release files.

</details>

## [0.2.0] - 2026-12-02

交互与视觉重构：转向「托盘轻浮窗优先」体验，精简全视图层级并增强应用下钻与浏览器识别。

### 主要更新

- **全新托盘轻浮窗（`416 × 544`）**：左键托盘即时呼出贴靠任务栏的无边框圆角浮窗，点击外部或按 `Esc` 关闭并归还 100% 图形内存，内置迷你时间轴、快捷改分类、一键 `25m / 45m` 专注倒计时与原地展开主窗口。
- **精简主窗口与偏好设置**：顶栏收束为「记录 · 节律」主入口与轻量化工具按钮；取消多余卡片边框；设置页重构为居中单列偏好面板，规则与分类管理按需展开。
- **应用行下钻与站点识别扩展**：点击任意应用行在时间轴高亮对应时段并展开明细；扩充 20+ 中英文常用站点免插件标题识别，并修复 `--demo` / `--popover` 启动路由与防误关宽限。

### 下载

- **`DayDial-Setup-0.2.0-x64.exe`** / **`daydial-v0.2.0-windows-x64.zip`**（单文件 `1.56 MiB`） / **`SHA256SUMS.txt`**

<details>
<summary>English Release Notes</summary>

Major UX & visual redesign shifting DayDial to a **tray-popover-first** experience with a calm, borderless visual hierarchy across every view.

### Highlights

- **New Tray-Anchored Compact Popover (`416 × 544`)**
  - Left-clicking the tray icon (or launching manually) now opens a borderless Win11 rounded popover docked above the taskbar; clicking outside or pressing `Esc` dismisses it immediately and reclaims 100% of graphics memory while the tray daemon stays resident at `2.2 MB`.
  - Features open-canvas `Active` & `Deep Focus` hero figures, a Trace-style hover-scrubbed mini timeline, 6 spacious rows with proportional category bars and hover-only `[Category ▾]` pills, one-click `25m / 45m` focus sprint controls, and in-place expansion (`⤢`) into the full review window.
- **Decluttered Full Review Window (`980 × 640`) & Unified Visual Language**
  - Simplified top chrome to two primary borderless links (`Today` · `Rhythm`), centered borderless date navigation, and quiet top-right icon utilities (`P`, theme, share, settings, collapse-to-popover) with hover tooltips and toggle-back / `Esc` navigation.
  - Replaced boxed 4-column KPI walls on both **Today** and **Rhythm** with open-canvas editorial typography; removed constant overhead timeline brackets and stacked app-row category dropdown pills (now revealed cleanly on hover/selection).
  - Rebuilt **Settings** into a centered single-column Preferences sheet, tucking the 29-row Rules & Custom Categories Studio cleanly into an on-demand sub-view (`Manage Categories & Rules ›`).
- **Interactive App Drilldown & Better Real-World Browser Coverage**
  - Clicking any app row in either the Popover or Today view now highlights its exact time blocks on the timeline and expands an inline detail drawer showing its time spans today.
  - Added a contextual, dismissible 1-click prompt to enable hostname-only browser domain tracking when unsplit browser usage is high on real data, plus expanded plugin-free title recognition for 20+ additional Chinese and global daily sites.
- **Daemon & Launch Reliability**
  - Fixed `--demo` / `--popover` launch routing so the resident tray daemon always starts cleanly (zero disk writes in `--demo`) and added a `350 ms` startup focus grace window to prevent premature popover dismissal on launch.

### Downloads

- **`DayDial-Setup-0.2.0-x64.exe`** (Recommended): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.2.0-windows-x64.zip`**: Portable archive with `daydial.exe` (`1.56 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for all release files.

</details>

## [0.1.0] - 2026-12-02

**DayDial** 首个公开发布版本：纯 Rust + Direct2D 编写的 Windows 本地屏幕时间记录与专注复盘工具。

### 主要特性

- **单文件便携与双进程内存隔离**：单文件 `1.51 MiB`，托盘后台常驻 `2.3 MB`（零静态图形、对话框与网络 DLL 导入），按需打开 Direct2D 四视图仪表盘并在关窗时 100% 归还图形内存。
- **事件驱动 Windows 采集器**：基于 `EVENT_SYSTEM_FOREGROUND` / `EVENT_OBJECT_NAMECHANGE`，支持 UWP 子进程拆包、三信号离开判定（含会议/全屏音频防误判）、免插件跨应用项目识别与默认关闭的纯主机名浏览器地址栏识别。
- **双主题四视图仪表盘（暖纸 / 深色）**：包含今日时间轴与明细、20 周热力图与节律曲线、项目/规则/自定义分类管理，以及 3:2 PNG/SVG 专注分享卡与 Markdown 日报导出。
- **托盘优先与按需桌面浮条**：支持专注/休息倒计时、柔和提醒、按 `P` 一键全链路脱敏、纯本地 JSONL 落盘与同步 CLI 子命令。

### 下载

- **`DayDial-Setup-0.1.0-x64.exe`** / **`daydial-v0.1.0-windows-x64.zip`**（单文件 `1.51 MiB`） / **`SHA256SUMS.txt`**

<details>
<summary>English Release Notes</summary>

Initial public release of **DayDial**, a local-first Windows screen-time tracker and focus chronometer written in native Rust and Direct2D.

### Highlights

- **Single Portable Executable (`1.51 MiB`) & Dual-Process Memory Isolation**
  - Resident tray-first background daemon consumes `2.3 MB` Private Bytes (`2.02 MiB` live `--silent` tray) with zero static imports to graphics (`d2d1`, `dwrite`, `windowscodecs`, `d3d10warp`), UIA, dialog (`comdlg32`, `propsys`), or networking DLLs.
  - On-demand Direct2D/DirectWrite four-view dashboard opens in `101–115 ms` and exits completely on close to return 100% of graphics memory to Windows.
- **Event-Driven Windows Collector**
  - Dedicated 64 KiB hook pump (`EVENT_SYSTEM_FOREGROUND` / `EVENT_OBJECT_NAMECHANGE`) with 1.5s debounce, 5s anti-starvation commit, and clean local-midnight splitting.
  - UWP `ApplicationFrameHost.exe` child PID unwrapping with splash-screen follow-up and elevated-process Toolhelp32 fallback.
  - 3-signal AFK engine (instant cutoff on lock/display-off/suspend, 49.7-day rollover-safe `GetLastInputInfo` with idle-tail backfill, and context-gated WASAPI audio/fullscreen guard for meetings and videos).
  - Plugin-free project extraction across IDEs, terminals, Obsidian, and browsers, plus optional hostname-only UIA address-bar reader (OFF by default).
- **Four-View Dual-Theme Dashboard (`Warm Paper` & `Obsidian`)**
  - **Today (`1`)**: `Day | Week | Month` rollups, interactive timeline with drag-to-measure span selection, deep-focus brackets, switch seismograph, native 16×16 app icons, and floating one-click recategorize/ignore popover.
  - **Rhythm (`2`)**: 20-week focus heatmap, single-day spotlight, 24-hour chronotype curve, and 8-week trend.
  - **Projects & Rules (`3`)**: Auto-detected project gallery, custom categories (8 dual-theme swatches + `Deep` / `Neutral` / `Distraction` roles) with non-destructive live recalculation, data hygiene controls, and on-demand pill/nudge settings.
  - **Share & Reports (`4`)**: Live 3:2 share card preview, `1440×960` (3×) PNG & `720×480` SVG export, and compact/detailed Markdown standup reports.
- **Tray-First Workflow & On-Demand Focus Pill**
  - Silent tray-first by default (`--silent` on autostart; manual launch opens the dashboard).
  - Pure CPU-SDF floating pill surfaces on demand for `25 / 45 / 60m` focus countdowns & `5m` breaks, soft distraction (`15m`) & continuous-screen (`60m`) nudges, and temporary pause / privacy indicators—or can optionally be pinned in Daily Deep Goal quota view.
- **Privacy Controls & Synchronous CLI**
  - Press `P` to deterministically mask project names, titles, domains, and file paths across UI, pill, cards, reports, and CLI.
  - Includes timed pause (`30m` / `1h`), title-less recording mode, append-only daily JSONL storage, portable mode (`daydial.portable`), and `today` / `summary` / `report` / `status` / `export` / `search` / `purge` / `doctor` CLI commands.

### Downloads

- **`DayDial-Setup-0.1.0-x64.exe`** (Recommended): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Start Menu shortcut, optional `--silent` login autostart & User `PATH`, standard Windows Settings uninstall preserving `%LOCALAPPDATA%\DayDial`).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex` (verifies `SHA256SUMS.txt` automatically).
- **`daydial-v0.1.0-windows-x64.zip`**: Portable archive with `daydial.exe` (`1.51 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for all release files.

</details>
