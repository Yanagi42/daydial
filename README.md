<div align="center">

<img src="crates/daydial-app/assets/app.svg" width="68" height="68" alt="DayDial icon" />

<h1>DayDial</h1>

<p>
  <strong>Windows 原生屏幕时间与专注复盘工具，纯 Rust + Direct2D 编写的 2.41 MiB 单文件。</strong><br />
  平时只占 <strong>2.3 MB</strong> 内存待在系统托盘，纯本地零联网。同一项目在编辑器、终端和浏览器之间来回切换不断专注，也支持自定义「专注组合」与按目录一键归类。
</p>

<p>
  <a href="https://apps.microsoft.com/detail/9P5R35GLT0PZ?cid=github_readme"><img src="https://img.shields.io/badge/Microsoft_Store-%E5%AE%98%E6%96%B9%E5%95%86%E5%BA%97%E5%AE%89%E8%A3%85-0078D4?style=flat-square" alt="从 Microsoft Store 安装 DayDial" /></a>
  <a href="https://github.com/Yanagi42/daydial/releases/latest"><img src="https://img.shields.io/badge/Download_v0.5.0-Windows%2010%20%2F%2011%20x64-1B7A5E?style=flat-square" alt="Download DayDial v0.5.0 for Windows 10/11 x64" /></a>
  <img src="https://img.shields.io/badge/Rust-Direct2D-18191C?style=flat-square&logo=rust&logoColor=ECEFF4" alt="Rust + Direct2D" />
  <img src="https://img.shields.io/badge/Single%20Exe-2.41%20MiB-2F343D?style=flat-square" alt="2.41 MiB Single Exe" />
  <img src="https://img.shields.io/badge/Daemon%20RAM-2.3%20MB-2F343D?style=flat-square" alt="2.3 MB Daemon RAM" />
  <img src="https://img.shields.io/badge/Local%20Only-Zero%20Network-B87314?style=flat-square" alt="Local Only Zero Network" />
  <img src="https://img.shields.io/badge/License-MIT-5E6068?style=flat-square" alt="MIT License" />
  <a href="https://linux.do"><img src="https://img.shields.io/badge/LINUX%20DO-社区交流-1B7A5E?style=flat-square" alt="LINUX DO 社区" /></a>
</p>

<p>
  <strong>简体中文</strong> · <a href="README_EN.md">English</a>
</p>

<p>
  <a href="#下载与安装">下载与安装</a> ·
  <a href="#核心功能">核心功能</a> ·
  <a href="#隐私与设计边界">隐私与设计边界</a> ·
  <a href="#底层设计">底层设计</a> ·
  <a href="#架构与实测">架构与实测</a> ·
  <a href="#cli-与快捷键">CLI 与快捷键</a>
</p>

</div>

> **推荐下载**：从 [**Microsoft Store**](https://apps.microsoft.com/detail/9P5R35GLT0PZ?cid=github_readme) 一键安装（官方签名，免 SmartScreen 提示并自动更新）；也可在 [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest) 下载图形安装程序 **`DayDial-Setup-0.5.0-x64.exe`**（约 `2.9 MiB`，免管理员权限）或免安装绿色便携包 **`daydial-v0.5.0-windows-x64.zip`**（约 `1.2 MiB`，解压即用）。

```powershell
# 或用一行 PowerShell 安装/升级（自动校验 SHA-256，免管理员权限）
irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex
```

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/today-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/today-light.png" />
  <img src="docs/screenshots/today-light.png" alt="DayDial 今日时间轴与专注复盘面板（随系统自动切换浅色 Warm Paper / 深色 Obsidian 主题）" width="96%" />
</picture>

<p>
  <sub>内置 Warm Paper（浅色）与 Obsidian（深色）双主题，自动匹配 Win11 标题栏配色。</sub>
</p>

</div>

| 单文件体积 | 后台常驻内存 | 关窗内存回收 | 静态导入隔离 |
| :---: | :---: | :---: | :---: |
| **`2.41 MiB`** | **`2.3 MB`** | **100% 归还图形内存** | **0 D2D 图形栈 / 0 网络 DLL** |

<br />

## 核心功能

### 平时安静留在托盘，点开就是 416px 轻浮窗

日常看一眼今天的专注进度，没必要切出一个全屏大窗口。左键系统托盘图标，任务栏上方会直接弹出 `416×544` 无边框轻浮窗，失焦或按 `Esc` 立刻关闭并把图形内存全部还给系统。浮窗里能直接看「今日活跃 / 深度专注」、悬停扫读彩色时间轴、点击任意应用行下钻具体时段，也可以启动 `25 / 45 / 60m` 或自定义分钟（`1–180m`）专注倒计时、中途暂停或继续，需要细看时再展开完整复盘窗。

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/popover-light.png" alt="416px 托盘轻浮窗（Warm Paper 浅色）" width="76%" />
      <br /><sub><b>托盘轻浮窗 · 浅色</b> · 失焦即收起，点应用行下钻时段</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/popover-dark.png" alt="416px 托盘轻浮窗（Obsidian 深色）" width="76%" />
      <br /><sub><b>托盘轻浮窗 · 深色</b> · 同步 Win11 圆角与阴影，底部一键专注冲刺</sub>
    </td>
  </tr>
</table>

### 同一项目切应用不断专注、专注组合与目录归类

只看单个软件时长，很难还原一天真正推进了什么。DayDial 自动从 VS Code、Cursor、Zed、JetBrains、Visual Studio、Obsidian、Windows Terminal 和常见浏览器提取项目名，把同一个项目下的编辑器、终端和文档归成一条记录；**在同一个项目里切不同应用写代码、跑测试或查资料，深度专注计时保持连续，不会被打断。**

遇到跨软件但没有统一项目名的工作流（比如 写文档 + 文献工具 + 参考网页 + AI 助手），可以在设置中新建**专注组合**，将常用桌面应用、网页域名/标题和安装目录编为一组。组内成员之间切换会自动延续当前深度专注，页面提供从最近使用一键勾选以及启用前后今日专注时长、切屏次数的实时预览；软件是否属于分心仍统一由「分类与规则」决定，不会被组合悄悄豁免。

分类管理也尽量省去逐个添规则的麻烦：「目录归类」视图会自动识别 Steam 等常见游戏/软件库与多应用公共目录，一键即可整目录批量归类，在「今日」下拉改分类时也能直接切换仅对当前软件还是整个目录生效（单个软件随时可再单独改类覆盖）。内置分类支持按需隐藏，内置规则可折叠、搜索、停用或删除；规则引擎同时支持路径（`dir:`）、通配符、防 ReDoS 正则（`re:`）和排除条件（`!`），所有改动对历史记录实时重算。

在「记录」与「节律」视图中，可以切换 `日 | 周 | 月 | 区间` 汇总、拖拽时间轴框选测距、打开 `14 / 30 / 90` 天单项目档案、按 `Ctrl+F` 跨天全文搜索历史标题与备注，以及查看 20 周专注热力图与 24 小时昼夜曲线。遇到自动归类偏差或线下白板讨论，点击任意时间轴色块即可单独改分类、改归属项目（`改项目 ▾`）、写备注，或点 `+ 补录` 追加离线活动（所有覆写与补录都独立追加在 `annotations/`，不改动原始 `events/` 日志）。主面板同时支持顶栏中英文实时切换、ClearType 字体自动对齐系统文本大小与 `Ctrl +` / `Ctrl -` 缩放微调。

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/focus-groups-dark.png" />
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/focus-groups-light.png" />
        <img src="docs/screenshots/focus-groups-light.png" alt="专注组合管理页：跨软件、网页与目录的连续专注组合" width="100%" />
      </picture>
      <br /><sub><b>专注组合</b> · 跨软件/网页一键勾选入组，实时预览今日专注与切屏变化</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/folders-dark.png" />
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/folders-light.png" />
        <img src="docs/screenshots/folders-light.png" alt="目录归类与已识别项目：自动识别软件库一键批量归类" width="100%" />
      </picture>
      <br /><sub><b>目录归类与项目</b> · 自动识别软件库与公共目录，一键批量归类</sub>
    </td>
  </tr>
</table>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/rhythm-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/rhythm-light.png" />
    <img src="docs/screenshots/rhythm-dark.png" alt="20 周专注热力图与 24 小时昼夜节律曲线" width="96%" />
  </picture>
  <br />
  <sub>20 周专注热力图、24 小时节律分布与近 8 周趋势（点击热力图任意一天直达当日时间轴）。</sub>
</p>

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/week-light.png" alt="周/月/区间汇总视图：堆叠柱图与跨日项目排行" width="100%" />
      <br /><sub><b>日 / 周 / 月 / 区间汇总</b> · 深度、常规与分心堆叠柱图，支持跨日项目排行与单项目档案</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/projects-light.png" alt="偏好设置与分类规则入口" width="100%" />
      <br /><sub><b>偏好设置与规则（<code>3</code>）</b> · 自启、专注门槛、热键、保留期、ZIP 备份，内置「目录归类」与「专注组合」管理</sub>
    </td>
  </tr>
</table>

### 一键脱敏、敏感项目锁与 3:2 分享卡

想把今天的工作节奏发给团队、写进周报，或者录屏演示时不想露出客户和仓库名称，按 `P` 就能打开全局脱敏模式：项目名、窗口标题、域名、备注和本机目录路径会统一替换成稳定代号（`项目 A`、`site-01`），同步覆盖所有面板、桌面浮条、分享卡和 CLI 输出，同时自动关闭并清空敏感编辑框。如果平时只想保护个别涉密客户或私有仓，可以在项目管理里给它打开**敏感项目锁**：即使未按 `P`，导出分享卡、Markdown 报告、CSV、JSON 以及终端 `today` 摘要时也会自动匿名化该敏感项目，其余公开项目保持原名可读。

在「报告与分享」视图（快捷键 `4`）可以直接按单日、自然周或自定义区间复制精简/详细 Markdown 复盘（CLI 同样支持 `--since` / `--until` 与 `--lang zh|en` 双语输出），也能一键导出 `720×480` 矢量 SVG、`1440×960`（3×）高清 PNG 分享卡、JSON 汇总与 CSV 明细。

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/today-privacy.png" alt="按 P 一键脱敏模式预览" width="100%" />
      <br /><sub><b>一键脱敏（<code>P</code>）</b> · 顶部琥珀徽标，项目、域名与标题全局匿名化</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/share-dark.png" alt="报告与分享视图" width="100%" />
      <br /><sub><b>报告与分享（<code>4</code>）</b> · 3:2 卡片实时预览与 Markdown 日报一键复制</sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/screenshots/share-card.png" alt="导出的 3x 高清脱敏专注分享卡 PNG" width="66%" />
  <br />
  <sub>直接导出的 <code>1440×960</code>（3×）高清脱敏专注卡，同步支持 <code>720×480</code> 矢量 SVG。</sub>
</p>

### 按需露头的桌面浮条

桌面浮条默认隐藏，不挡住日常工作区。只有在需要节奏提示时，纯 CPU-SDF 绘制的轻浮条才会浮出来：

- 启动 `25 / 45 / 60m` 或自定义分钟（`1–180m`）专注冲刺与 `5m` 休息倒计时，支持中途暂停/继续与 `+5m` 延长，按秒更新并记录本轮分心次数；冲刺记录会落盘写入 `annotations/` 供首页与日报回看，倒计时达成后浮条停留 30 秒（悬停或打开菜单期间不抢收）便自动收回托盘。
- 在分心应用停留超过阈值（默认 `15m`）或连续用屏超过阈值（默认 `60m`）时轻柔提醒，切回工作、离开电脑或右键暂缓 20 分钟即收起。
- 定时暂停记录（`30m / 1h`）或处于脱敏模式（`P`）时显性提示当前状态，恢复后自动隐藏。
- 如果习惯常驻屏幕，可以在托盘或设置里手动开启，支持「今日深度目标进度（如 `1h 42m/2h`）」与顶边自动隐藏细条。

<p align="center">
  <img src="docs/screenshots/capsule-states.png" alt="纯 CPU-SDF 按需桌面浮条全状态与悬停卡片（Warm Paper 浅色与 Obsidian 深色对比）" width="94%" />
  <br />
  <sub>按需桌面浮条双主题状态对照：专注/休息倒计时、目标进度视角、分心与久坐软提醒、暂停/脱敏提示及悬停摘要卡。</sub>
</p>

<br />

## 隐私与设计边界

DayDial 面向希望安静后台记录、按需打开复盘或写周报的 Windows 开发者、写作者与独立工作者，专注于个人本地屏幕时间与专注复盘（无云端账号、无后台截屏、无强制锁软件或团队监控）。

离线边界直接由代码和构建门禁兜底：`Cargo.lock` 和 PE 静态导入表都不含任何网络库（无 `ws2_32.dll`、`winhttp.dll`、`wininet.dll`）；设置页底部的「检查新版 ›」仅通过系统浏览器打开商店或 GitHub 发布页，后台零联网；可选全局热键也仅调用系统 `RegisterHotKey`，不安装全局键盘钩子，每次单元测试、GitHub Actions CI 和 `--self-test` 都会自动核查。所有数据以纯文本按天存在 `%LOCALAPPDATA%\DayDial`（便携模式在 `./data`）：原始活动追加在 `events/YYYY-MM-DD.jsonl`，离线补录、单段覆写与专注冲刺轮次追加在 `annotations/YYYY-MM-DD.jsonl`，崩溃诊断本地滚动写在 `crash.log`（上限 `64 KiB`）。关闭「记录窗口标题」后，标题只在内存里做项目识别，落盘自动置空；随时可通过偏好设置或 `daydial backup` 一键导出纯本地 ZIP 备份。

每个官方 Release 都附带 `SHA256SUMS.txt` 与 GitHub 构建溯源证明（`gh attestation verify`），隐私边界见 [PRIVACY.md](PRIVACY.md)，校验步骤与漏洞上报渠道见 [SECURITY.md](SECURITY.md)。

<br />

## 底层设计

Windows 桌面时间统计有四个很现实的坑，DayDial 在采集层逐一做了处理：

1. **窄范围事件钩子**：独立 64 KiB 栈线程只订阅 `EVENT_SYSTEM_FOREGROUND` 与 `EVENT_OBJECT_NAMECHANGE`，避开窗口拖拽产生的事件洪峰。回调在 `< 2 µs` 内入队，由工作线程做 1.5 秒去抖、5 秒防饥饿提交和跨午夜切片。
2. **还原 UWP 与管理员窗口进程**：遇到 `ApplicationFrameHost.exe` 时向下遍历 `CoreWindow` / `DesktopWindowContentBridge` 子窗口取真实 PID，并在闪屏期延迟复查；遇到提权窗口返回拒绝访问时回退到限频 Toolhelp32 快照。
3. **三信号离开判定（AFK）**：锁屏、息屏或休眠立刻切断当前片段并进入零唤醒等待，防止系统半夜唤醒把一整夜算进活跃时间；键鼠空闲采用无符号差值避开 49.7 天 `GetTickCount` 回绕，判离开时回溯到最后一次输入时刻；仅在空闲超过 60 秒后惰性检查音频电平与全屏状态，且只在视频/会议前景窗口生效，后台听歌不会误保活编辑器。
4. **免插件标题解析 + 可选 UIA 主机名**：默认靠窗口标题识别主流 IDE 工作区、终端目录与常见站点（含 Win11 Edge 零宽字符清理）。需要更细域名统计时，可在设置里手动开启 UIA 地址栏读取（**默认关闭**）：浏览器前景稳定 2 秒后低优先级读取地址栏，跳过网页 DOM，原地裁掉路径与查询参数，只保留主机名。

<br />

## 架构与实测

`daydial.exe` 使用单文件双进程架构。`D2D1CreateFactory`、`DWriteCreateFactory`、`GetSaveFileNameW` 和 `DwmSetWindowAttribute` 全部通过 `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` 按需动态加载，常驻守护进程零加载 Direct2D / DirectWrite / WIC / WARP 图形栈、通用对话框、UIA 或网络 DLL（PE 静态导入保持 15 个核心 Win32 系统 DLL，0 网络/禁止项）：

```mermaid
flowchart LR
  Hooks["Win32 Hook + WTS/Power<br/>(64 KiB 独立泵线程)"] --> Worker["Collector Worker<br/>UWP · 3信号AFK · 标题解析"]
  Worker --> Store["本地数据目录 (%LOCALAPPDATA%\\DayDial)<br/>events/ · annotations/ · live_state.json · daemon_runtime.json · crash.log"]
  Worker --> Daemon["常驻后台 daydial.exe (2.3 MB)<br/>纯托盘 + CPU-SDF 按需浮条 + RegisterHotKey"]
  Daemon <-->|"WM_APP_* 轻量 IPC"| Panel["按需面板 daydial.exe --panel (25.1–33.0 MB)<br/>Direct2D + DirectWrite · 关窗归还 100% 内存"]
  Store --> Panel
  Store --> CLI["同步 CLI (today / summary / report / export / search / log / annotate / status / backup / purge / doctor)"]
```

以下数据采自 Windows 11 x64（`rustc 1.100.0` `x86_64-pc-windows-gnu`，LTO + `strip`，运行 `cargo test --workspace --all-targets`、`objdump -p` 与 `daydial.exe --self-test --allow-multiple`）：

| 指标 | 实测结果 | 说明 |
| :--- | ---: | :--- |
| 便携单文件体积（`daydial.exe`） | **`2.41 MiB`** | `2,528,768 B`，无额外运行时 DLL |
| 后台常驻私用内存（`daemon_priv_mb`） | **`2.3 MB`** | 纯托盘静默约 `2.0–2.3 MB`，进程内零 D2D / DWrite / WARP / WIC |
| 展开面板内存峰值（`panel_priv_mb`） | **`25.1–33.0 MB`** | 覆盖全部视图 × 双语 × 双主题 × 脱敏共 33 组渲染后峰值 |
| 关闭面板后常驻内存（`after_close_priv_mb`） | **`2.3 MB`** | 面板子进程退出，系统即时回收全部图形栈内存 |
| 面板启动耗时（冷开 / 再开） | **约 `90–115 ms`** | Windows 11 交互桌面实测参考值 |
| 静态导入表隔离（`objdump -p`） | **15 个核心 Win32 系统 DLL · 0 禁止项** | 后台守护零加载 Direct2D / DirectWrite / WIC / WARP 图形栈 DLL，零对话框、零 UIA、零网络 DLL |
| 自动化测试（`cargo test --workspace`） | **`316 / 316` 通过** | `core` 117 · `collector` 70 · `ui` 76 · `app` 53，0 警告 |

<br />

## 下载与安装

### 1. Microsoft Store（推荐，免 SmartScreen 弹窗）

前往 [**Microsoft Store（DayDial）**](https://apps.microsoft.com/detail/9P5R35GLT0PZ?cid=github_readme) 直接安装（或在微软商店中搜索 `DayDial`）。商店版由微软官方签名、无 SmartScreen 拦截提示，支持后台静默升级（自动安全落盘并恢复托盘采集），内置 `daydial` 命令行别名，并可在 Windows「启动应用」中管理开机静默自启。

> **Store 版数据提醒**：商店覆盖升级会自动保留全部记录；如需卸载 Store 版，Windows 会同时清空 MSIX 沙箱内的 `LocalCache` 目录，卸载前可在「偏好设置」一键导出本地 ZIP 备份（其余安装方式卸载均默认保留或先询问）。

### 2. Windows 安装程序（GitHub Releases）

前往 [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest) 下载 **`DayDial-Setup-0.5.0-x64.exe`**（约 `2.9 MiB`）直接运行。安装向导提供简体中文与英文界面，默认安装到 `%LOCALAPPDATA%\Programs\DayDial`（免管理员权限），与个人数据目录 `%LOCALAPPDATA%\DayDial` 隔离。向导中可按需勾选开机静默自启（`--silent`）和加入用户 `PATH`；升级自动保留历史数据，交互卸载时会询问是否保留记录。

> **关于 SmartScreen 提示**：GitHub 直装包未购买商业代码签名证书，首次运行若出现蓝色拦截弹窗，点「更多信息 → 仍要运行」即可，或直接选用上方 Microsoft Store 版。你也可以用同页的 `SHA256SUMS.txt` 或 `gh attestation verify` 核验官方发布包（方法见 [SECURITY.md](SECURITY.md)）。

### 3. PowerShell 一键安装 / 升级 / 卸载

自动下载最新 Release 压缩包、核验 `SHA256SUMS.txt`、写入开始菜单与用户 `PATH`（保留 `REG_EXPAND_SZ`），并注册到 Windows「安装的应用」：

```powershell
# 安装或覆盖升级到最新版本
irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex

# 安装并开启开机静默自启
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Autostart

# 卸载程序（默认保留 %LOCALAPPDATA%\DayDial 历史数据）
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Uninstall

# 卸载并清除全部本地记录与配置
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Uninstall -Purge
```

### 4. 绿色便携版（ZIP）

在 [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest) 下载 **`daydial-v0.5.0-windows-x64.zip`**（约 `1.2 MiB`），解压后直接运行 `daydial.exe`。在 `daydial.exe` 同目录新建空文件 `daydial.portable` 或 `data\` 文件夹（或加 `--portable` 启动）即可把记录与配置随身存放在同目录，否则默认存入 `%LOCALAPPDATA%\DayDial\`。

首次运行 `daydial` 会开启后台记录并打开界面，关窗后自动留在托盘（开机自启附带 `--silent` 不弹窗）；如果想先看演示效果且不写入任何本地数据，可运行 `daydial --panel --demo --allow-multiple`。

<details>
<summary><b>从源码编译、自检与本地打包安装程序</b></summary>

<br />

需要 Rust（`x86_64-pc-windows-gnu`）与 MinGW `windres`；如需构建安装程序，本机另需安装 Inno Setup 6（`winget install --id JRSoftware.InnoSetup --scope user`）：

```powershell
cargo test --workspace --all-targets
cargo build --release --workspace
copy target\release\daydial.exe .\daydial.exe

# 运行双进程内存、DLL 隔离、延迟与脱敏零泄露自检
.\daydial.exe --self-test --allow-multiple

# 无头离屏渲染全部视觉验测图与分享卡
.\daydial.exe --capture .\captures --demo --allow-multiple

# 本地打包安装程序、便携 ZIP 与 SHA256SUMS.txt（输出到 dist\v<version>\）
.\scripts\package-release.ps1

# 本地预演并校验离线 MSIX 布局（若本机已装 Windows SDK MakeAppx，额外在 target\msix\ 生成测试包）
.\scripts\package-msix.ps1
```

</details>

<br />

## CLI 与快捷键

### 命令行子命令（纯本地同步输出，支持管道、`--json` 与 `--privacy`；便携版改用 `.\daydial.exe`）

```powershell
# 1. 快速日报与周报
daydial today --demo                                            # 今日摘要、分时专注条与项目/应用排行
daydial today --privacy --json                                  # 脱敏 JSON 输出
daydial report --demo --privacy --compact --copy                # 脱敏 Markdown 日报（支持 --weekly / --detailed）

# 2. 任意日期区间与跨天检索
daydial summary --days 14 --demo                                       # 近 14 天活动、专注与项目汇总（1–365 天）
daydial summary --since 2026-11-24 --until 2026-12-01 --demo           # 任意起止日期区间汇总
daydial report --since 2026-11-24 --until 2026-12-01 --lang en --demo  # 任意区间双语 Markdown 复盘（zh / en）
daydial search rust-lang --days 30 --privacy                           # 跨天全文检索活动与备注（支持 --since/--until / --json）

# 3. 离线补录与单段备注（非破坏式写入 annotations/）
daydial log "客户架构评审" --from 14:00 --to 14:45 --cat media_meeting --project daydial
daydial annotate --date 2026-12-01 --from 10:00 --to 10:30 --cat engineering --note "发版复盘"

# 4. 分享卡与明细导出（未开 --privacy 时也会自动匿名标记了敏感锁的项目）
daydial export --demo --svg card.svg --dark --privacy           # 导出 720×480 矢量 SVG 分享卡（支持 --since/--until）
daydial export --demo --png card.png --dark --privacy           # 导出 1440×960 (3×) 高清 PNG 分享卡
daydial export --demo --csv today.csv --privacy                 # 导出 CSV 明细（支持 --weekly 与 --since/--until）

# 5. 运行状态、本地 ZIP 备份、原子清理与体检
daydial status                                                  # 查看后台守护状态、当前专注与数据目录
daydial backup --out daydial-backup.zip                         # 纯本地打包配置、规则、events/ 与 annotations/ 为标准 ZIP
daydial purge --app WeChat.exe                                  # 仅预览，追加 --confirm 才删除
daydial purge --before 2026-11-01 --dry-run                      # 预览指定日期之前的记录，也可传保留天数
daydial doctor --privacy                                        # 只读诊断：体积、数据目录、守护与隔离状态
```

### 仪表盘快捷键

| 快捷键 | 操作 | 快捷键 | 操作 |
| :--- | :--- | :--- | :--- |
| `1` – `4` | 切换 记录 / 节律 / 偏好设置 / 报告与分享 | `P` | 开关全局脱敏（同步浮条与导出，关闭敏感编辑框） |
| `Ctrl+F` | 跨天全文搜索历史活动（轻浮窗下自动展开） | `D` | 切换 Warm Paper 浅色 / Obsidian 深色主题 |
| `←` / `→` | 切换前/后一日、周、月或自定义区间 | `Ctrl+C` | 复制当前 Markdown 日报/周报/区间报告到剪贴板 |
| `T` / `R` | 回到今日 / 立即刷新本地数据 | `Ctrl +` / `-` / `0` | 步进调整或复位面板界面缩放（`80%–200%`） |
| `Esc` | 逐层收起弹层/测距框选，再按一次关闭面板释放内存 | | |

> 另可在「偏好设置」中按需开启**系统全局快捷键**（默认关闭，支持自定义切换脱敏如 `Ctrl+Alt+P` 与一键开启/暂停专注冲刺如 `Ctrl+Alt+F`）。

<br />

## 社区

本项目发布于 [LINUX DO](https://linux.do) 社区，欢迎在社区交流使用体验、反馈问题或提交规则适配建议。

## 开源协议

基于 [MIT License](LICENSE) 开源。
