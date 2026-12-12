# DayDial 隐私政策 / Privacy Policy

**最后更新 / Last Updated:** 2026-12-12

---

## 中文说明

DayDial 是一款纯本地运行的 Windows 桌面屏幕时间与专注复盘工具。**DayDial 不收集、不上传、不共享任何个人数据，也不包含任何网络通信功能。**

### 1. 零联网与零遥测边界

- DayDial 的依赖锁文件（`Cargo.lock`）不包含 HTTP、Socket、TLS、统计分析或崩溃上报库。
- 发布版二进制 `daydial.exe` 的 PE 静态导入表不包含 `ws2_32.dll`、`winhttp.dll` 或 `wininet.dll`，该约束由自动化单元测试、CI 与 `--self-test` 持续校验。
- DayDial 不设账号系统、不提供云同步、不进行后台屏幕截图，也不向任何第三方发送遥测数据。

### 2. 仅保存在你本机设备上的数据

为实现本地屏幕时间统计与复盘，DayDial 只在你的 Windows 设备本地读取并保存以下数据：

- **活动记录（`events/YYYY-MM-DD.jsonl`）**：前台窗口的可执行文件名、应用显示名、本地时间戳、活跃/离开（AFK）状态、由本地规则推导的项目名与分类，以及可选的窗口标题（在「偏好设置」中关闭「记录窗口标题」后，标题仅在内存用于项目识别，落盘自动置空）。
- **浏览器站点域名（默认关闭）**：仅当你主动在「偏好设置」中开启「浏览器站点域名识别」后，DayDial 才会在浏览器前景停留稳定后通过本地 Windows UI Automation 读取地址栏，并在写入磁盘前原地裁掉路径与查询参数，只保留主机名（例如 `github.com`）。
- **配置、规则与手动标注（`config.json`、`rules.json`、`annotations/YYYY-MM-DD.jsonl`）**：你的主题/浮条偏好、自定义分类与归类规则、手动补录的离线活动与单段备注。
- **本地崩溃日志（`crash.log`）**：仅当程序发生未捕获异常时在本地滚动记录，单文件上限 `64 KiB`，不自动上传。

### 3. 本地存储位置与卸载行为

- **独立安装版 / 便携版**：默认存放在 `%LOCALAPPDATA%\DayDial\`（便携模式存放在程序同级 `data\` 目录）。
- **Microsoft Store（MSIX）版本**：Windows 会将 `%LOCALAPPDATA%\DayDial` 自动重定向到当前用户的应用沙箱目录 `%LOCALAPPDATA%\Packages\<PackageFamilyName>\LocalCache\Local\DayDial\`。请注意，**卸载 Microsoft Store 版应用时，Windows 会自动清空整个 `LocalCache` 目录**；卸载前请先通过「偏好设置 → 本地数据目录」打开目录备份或导出历史记录。

### 4. 外部链接说明

当你在托盘右键菜单或「偏好设置」中主动点击「GitHub 开源」「问题反馈」或「Windows 启动设置」时，DayDial 仅调用 Windows 原生 `ShellExecuteW` 打开你的系统默认浏览器或 Windows 设置页面，程序自身不发起任何网络请求。

### 5. 数据控制与删除

你可以随时完全控制或清除本机数据：

- 按 `P` 键开启「一键脱敏模式」，即时在界面、报告和分享卡中匿名化项目名、站点域名与窗口标题。
- 在「偏好设置」中关闭「记录窗口标题」或「浏览器站点域名识别」。
- 使用 CLI 精准清理指定应用或早于某日期的记录：`daydial purge --app <exe>` 或 `daydial purge --before YYYY-MM-DD`。
- 直接打开本地数据目录并删除全部文件。

### 6. 联系与安全反馈

如对本隐私政策或本地数据边界有任何疑问，请通过 [GitHub Issues](https://github.com/Yanagi42/daydial/issues) 联系我们；安全漏洞披露流程见 [SECURITY.md](SECURITY.md)。

---

## English Version

DayDial is a local-only Windows desktop screen-time and focus-review application. **DayDial does not collect, transmit, or share any personal data, and contains no networking functionality.**

### 1. Zero-Network & Zero-Telemetry Boundary

- `Cargo.lock` contains no HTTP, socket, TLS, analytics, or telemetry dependencies.
- The release executable (`daydial.exe`) has zero static PE imports to `ws2_32.dll`, `winhttp.dll`, or `wininet.dll`, verified continuously by unit tests, CI, and `--self-test`.
- DayDial has no user accounts, no cloud sync, no background screenshots, and no third-party analytics or crash uploads.

### 2. Data Stored Strictly on Your Local Device

To compute daily timelines, project rollups, and focus metrics, DayDial stores the following files strictly on your Windows device:

- **Activity Logs (`events/YYYY-MM-DD.jsonl`)**: foreground process executable name, display name, local timestamps, active/idle (AFK) state, locally derived project and category tags, and optional window titles (when **Record Window Titles** is turned off in Preferences, titles are used only in memory for project matching and written as empty strings on disk).
- **Browser Hostnames (OFF by default)**: only if you explicitly enable **Browser Hostname Detection** in Preferences does DayDial query the browser address bar via local Windows UI Automation after dwell, stripping URL paths and query strings in place so only the hostname (e.g. `github.com`) is stored.
- **Preferences, Rules & Annotations (`config.json`, `rules.json`, `annotations/YYYY-MM-DD.jsonl`)**: UI settings, custom categories/rules, manual offline activity entries, and segment notes.
- **Local Crash Log (`crash.log`)**: written locally on unhandled panics only, capped at `64 KiB`, never uploaded.

### 3. Storage Location & Uninstall Behavior

- **Standalone Installer / Portable ZIP**: stored in `%LOCALAPPDATA%\DayDial\` (or `./data` in portable mode).
- **Microsoft Store (MSIX)**: Windows automatically virtualizes `%LOCALAPPDATA%\DayDial` into `%LOCALAPPDATA%\Packages\<PackageFamilyName>\LocalCache\Local\DayDial\`. **Uninstalling a Microsoft Store / MSIX app automatically deletes its `LocalCache` folder**; please open the data folder from Preferences to back up or export your history before uninstalling.

### 4. External Links

Clicking optional informational links (**GitHub**, **Feedback / Issues**, or **Windows Startup Apps**) simply invokes Win32 `ShellExecuteW` to hand off the URI to your default web browser or Windows Settings. DayDial itself never initiates network connections.

### 5. User Control & Data Deletion

You retain full control over all local files at all times:

- Press `P` to toggle **Privacy Mode**, anonymizing project names, domains, and titles across views, reports, and share cards.
- Disable window-title recording or browser hostname detection in Preferences.
- Purge specific apps or older dates via CLI: `daydial purge --app <exe>` or `daydial purge --before YYYY-MM-DD`.
- Delete the local data directory directly at any time.

### 6. Contact & Security

For privacy questions or bug reports, open an issue at [GitHub Issues](https://github.com/Yanagi42/daydial/issues). For security vulnerability disclosures, see [SECURITY.md](SECURITY.md).
