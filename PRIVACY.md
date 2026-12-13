# DayDial 隐私政策 / Privacy Policy

**最后更新 / Last Updated:** 2026-12-13

---

## 中文说明

DayDial 是一款纯本地运行的 Windows 桌面屏幕时间与专注复盘工具。**DayDial 不收集、不上传、不共享任何个人数据，也不包含任何网络通信功能。**

### 1. 零联网与零遥测边界

- DayDial 的依赖锁文件（`Cargo.lock`）不包含 HTTP、Socket、TLS、统计分析或崩溃上报库。
- 发布版二进制 `daydial.exe` 的 PE 静态导入表不包含 `ws2_32.dll`、`winhttp.dll` 或 `wininet.dll`，该约束由自动化单元测试、CI 与 `--self-test` 持续校验。
- DayDial 不设账号系统、不提供云同步、不进行后台屏幕截图，也不向任何第三方发送遥测数据。
- 可选全局快捷键（默认关闭）仅通过 Windows 标准 `RegisterHotKey` / `UnregisterHotKey` 向系统注册你指定的组合键，**绝不安装全局低级键盘钩子（`WH_KEYBOARD_LL`），也不会监听或记录任何日常击键内容**。

### 2. 仅保存在你本机设备上的数据

为实现本地屏幕时间统计与复盘，DayDial 只在你的 Windows 设备本地读取并保存以下数据：

- **活动记录（`events/YYYY-MM-DD.jsonl`）**：前台窗口的可执行文件名、应用显示名、本地时间戳、活跃/离开（AFK）状态、由本地规则推导的项目名与分类，以及可选的窗口标题（在「偏好设置」中关闭「记录窗口标题」后，标题仅在内存用于项目识别，落盘自动置空）。
- **浏览器站点域名（默认关闭）**：仅当你主动在「偏好设置」中开启「浏览器站点域名识别」后，DayDial 才会在浏览器前景停留稳定后通过本地 Windows UI Automation 读取地址栏，并在写入磁盘前原地裁掉路径与查询参数，只保留主机名（例如 `github.com`）。
- **配置、规则与手动标注（`config.json`、`rules.json`、`annotations/YYYY-MM-DD.jsonl`）**：你的主题/浮条/热键偏好、自定义分类与项目规则（含项目合并别名与敏感项目标记）、手动补录或编辑的离线活动、单段分类/项目覆写与备注，以及已完成的专注冲刺轮次记录。
- **本地进程同步态（`live_state.json`、`daemon_runtime.json`）**：当前活跃片段检查点、常驻守护 PID、专注/休息倒计时实时状态与本地热键占用提示，仅用于守护进程与按需 `--panel` 面板之间同步显示，不纳入备份压缩包。
- **本地崩溃日志（`crash.log`）**：仅当程序发生未捕获异常时在本地滚动记录，单文件上限 `64 KiB`，不自动上传。

### 3. 本地存储位置与卸载行为

- **独立安装版 / 便携版**：默认存放在 `%LOCALAPPDATA%\DayDial\`（便携模式存放在程序同级 `data\` 目录）。
- **Microsoft Store（MSIX）版本**：Windows 会将 `%LOCALAPPDATA%\DayDial` 自动重定向到当前用户的应用沙箱目录 `%LOCALAPPDATA%\Packages\<PackageFamilyName>\LocalCache\Local\DayDial\`。请注意，**卸载 Microsoft Store 版应用时，Windows 会自动清空整个 `LocalCache` 目录**；卸载前请先通过「偏好设置 → 本地数据目录」打开目录备份或导出历史记录。

### 4. 外部链接说明

当你在托盘右键菜单或「偏好设置」中主动点击「GitHub 开源」「问题反馈」或「Windows 启动设置」时，DayDial 仅调用 Windows 原生 `ShellExecuteW` 打开你的系统默认浏览器或 Windows 设置页面，程序自身不发起任何网络请求。

### 5. 数据控制、备份与删除

你可以随时完全控制、备份或清除本机数据：

- **全局脱敏（`P`）与敏感项目锁**：按 `P` 键开启全局脱敏模式，即时在界面、浮条、报告、分享卡与 CLI 输出中匿名化全部项目名、站点域名、窗口标题、备注与本机路径；你也可以在项目列表中单独开启某个项目的**敏感项目锁**，即使未开启全局 `P`，导出分享卡（SVG/PNG）、Markdown 报告、CSV、JSON 以及终端 `today` / `summary` 输出也会自动匿名该敏感项目及其标题、域名与备注（非敏感项目保持明文）。两种脱敏均只作用于显示与导出，本地原始日志保持不变。
- **采集粒度开关**：在「偏好设置」中可随时关闭「记录窗口标题」或「浏览器站点域名识别」，也可将任意可执行文件加入忽略列表。
- **纯本地 ZIP 备份**：在「偏好设置」点击一键备份或执行 `daydial backup [--out <path.zip>]`，程序使用纯本地无压缩（Store-only）ZIP 将 `manifest.json`、`config.json`、`rules.json`、`events/*.jsonl` 与 `annotations/*.jsonl` 打包到你指定的本地路径（自动跳过 `cache/`、`live_state.json`、`daemon_runtime.json` 与 `crash.log`），全程无任何网络传输。
- **自动保留期与按应用/日期清理**：在「偏好设置」中可设置历史自动保留天数（`永不 / 90 天 / 180 天 / 365 天`，在启动及跨日时自动本地清理超期记录），也可在界面内预览某款已记录应用的影响段数与天数并二次确认清除。命令行 `daydial purge` 默认只预览影响天数，可显式加 `--dry-run`；每次只选 `--app <exe>`、`--date YYYY-MM-DD` 或 `--before YYYY-MM-DD` 之一（`--before` 不含截止日，也接受正整数保留天数），核对后加 `--confirm` 才会永久删除。
- **非破坏式补录编辑与撤销**：编辑或撤销离线补录会在 `annotations/` 追加新记录，原始记录仍留在本地文件中。
- 直接打开本地数据目录即可查看或手动删除全部文件。

### 6. 联系与安全反馈

如对本隐私政策或本地数据边界有任何疑问，请通过 [GitHub Issues](https://github.com/Yanagi42/daydial/issues) 联系我们；安全漏洞披露流程见 [SECURITY.md](SECURITY.md)。

---

## English Version

DayDial is a local-only Windows desktop screen-time and focus-review application. **DayDial does not collect, transmit, or share any personal data, and contains no networking functionality.**

### 1. Zero-Network & Zero-Telemetry Boundary

- `Cargo.lock` contains no HTTP, socket, TLS, analytics, or telemetry dependencies.
- The release executable (`daydial.exe`) has zero static PE imports to `ws2_32.dll`, `winhttp.dll`, or `wininet.dll`, verified continuously by unit tests, CI, and `--self-test`.
- DayDial has no user accounts, no cloud sync, no background screenshots, and no third-party analytics or crash uploads.
- Optional global hotkeys (OFF by default) register only your chosen key combinations through standard Win32 `RegisterHotKey` / `UnregisterHotKey`. **DayDial never installs a global low-level keyboard hook (`WH_KEYBOARD_LL`) and never monitors or logs keystrokes.**

### 2. Data Stored Strictly on Your Local Device

To compute daily timelines, project rollups, and focus metrics, DayDial stores the following files strictly on your Windows device:

- **Activity Logs (`events/YYYY-MM-DD.jsonl`)**: foreground process executable name, display name, local timestamps, active/idle (AFK) state, locally derived project and category tags, and optional window titles (when **Record Window Titles** is turned off in Preferences, titles are used only in memory for project matching and written as empty strings on disk).
- **Browser Hostnames (OFF by default)**: only if you explicitly enable **Browser Hostname Detection** in Preferences does DayDial query the browser address bar via local Windows UI Automation after dwell, stripping URL paths and query strings in place so only the hostname (e.g. `github.com`) is stored.
- **Preferences, Rules & Annotations (`config.json`, `rules.json`, `annotations/YYYY-MM-DD.jsonl`)**: UI/pill/hotkey settings, custom categories and project rules (including merged project aliases and sensitive-project flags), manual or edited offline activity entries, per-segment category/project overrides and notes, and completed focus-sprint records.
- **Local Process Coordination Files (`live_state.json`, `daemon_runtime.json`)**: current segment checkpoint, resident daemon PID, active focus/break countdown state, and local hotkey conflict notices used solely to keep the on-demand `--panel` process synchronized with the tray daemon (excluded from backup archives).
- **Local Crash Log (`crash.log`)**: written locally on unhandled panics only, capped at `64 KiB`, never uploaded.

### 3. Storage Location & Uninstall Behavior

- **Standalone Installer / Portable ZIP**: stored in `%LOCALAPPDATA%\DayDial\` (or `./data` in portable mode).
- **Microsoft Store (MSIX)**: Windows automatically virtualizes `%LOCALAPPDATA%\DayDial` into `%LOCALAPPDATA%\Packages\<PackageFamilyName>\LocalCache\Local\DayDial\`. **Uninstalling a Microsoft Store / MSIX app automatically deletes its `LocalCache` folder**; please open the data folder from Preferences to back up or export your history before uninstalling.

### 4. External Links

Clicking optional informational links (**GitHub**, **Feedback / Issues**, or **Windows Startup Apps**) simply invokes Win32 `ShellExecuteW` to hand off the URI to your default web browser or Windows Settings. DayDial itself never initiates network connections.

### 5. User Control, Local Backup & Data Deletion

You retain full control over all local files at all times:

- **Global Privacy Mode (`P`) & Sensitive Project Lock**: press `P` to anonymize all project names, domains, titles, notes, and local paths across views, the floating pill, reports, share cards, and CLI output. You can also mark individual projects as **Sensitive** in Preferences/Rules so exports (SVG/PNG share cards, Markdown reports, CSV, JSON) and CLI `today` / `summary` outputs automatically anonymize those projects (along with their titles, domains, and notes) even when global `P` is off, while non-sensitive projects remain readable. Both modes mask display and export output without altering raw local files.
- **Collection Controls**: disable window-title recording, turn off browser hostname detection, or add executables to the ignore list in Preferences at any time.
- **Local-Only ZIP Backup**: create a standard Store-only `.zip` archive from Preferences or via `daydial backup [--out <path.zip>]`. The archive bundles `manifest.json`, `config.json`, `rules.json`, `events/*.jsonl`, and `annotations/*.jsonl` locally (excluding `cache/`, `live_state.json`, `daemon_runtime.json`, and `crash.log`) with zero network activity.
- **Automatic Retention & App/Date Purge**: configure automatic history retention (`Never / 90 / 180 / 365 days`, enforced locally on startup and midnight rollover) or preview and purge a specific recorded application from Preferences after confirmation. From the CLI, `daydial purge` previews the affected day count by default (`--dry-run`); select one of `--app <exe>`, `--date YYYY-MM-DD`, or `--before YYYY-MM-DD` (exclusive cutoff; also accepts a positive day count), and pass `--confirm` to permanently remove matching local records.
- **Non-Destructive Edits & Undo**: editing or undoing an offline entry appends a new record to `annotations/` while earlier entries remain on disk.
- Delete the local data directory directly at any time.

### 6. Contact & Security

For privacy questions or bug reports, open an issue at [GitHub Issues](https://github.com/Yanagi42/daydial/issues). For security vulnerability disclosures, see [SECURITY.md](SECURITY.md).
