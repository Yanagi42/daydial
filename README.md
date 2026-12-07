<div align="center">

<img src="crates/daydial-app/assets/app.svg" width="68" height="68" alt="DayDial icon" />

<h1>DayDial</h1>

<p>
  <strong>Windows 原生屏幕时间与专注复盘工具</strong><br />
  纯 Rust + Direct2D 单文件（<strong>1.56 MiB</strong>），静默驻留托盘（<strong>2.2 MB</strong>），左键弹出 416px 轻量时间轴浮窗，点开可展开完整复盘面板。
</p>

<p>
  <a href="https://github.com/Yanagi42/daydial/releases/latest"><img src="https://img.shields.io/badge/Download-Windows%2010%20%2F%2011%20x64-1B7A5E?style=flat-square" alt="Download DayDial for Windows 10/11 x64" /></a>
  <img src="https://img.shields.io/badge/Rust-Direct2D-18191C?style=flat-square&logo=rust&logoColor=ECEFF4" alt="Rust + Direct2D" />
  <img src="https://img.shields.io/badge/Single%20Exe-1.56%20MiB-2F343D?style=flat-square" alt="1.56 MiB Single Exe" />
  <img src="https://img.shields.io/badge/Daemon%20RAM-2.2%20MB-2F343D?style=flat-square" alt="2.2 MB Daemon RAM" />
  <img src="https://img.shields.io/badge/Local%20Only-Zero%20Network-B87314?style=flat-square" alt="Local Only Zero Network" />
  <img src="https://img.shields.io/badge/License-MIT-5E6068?style=flat-square" alt="MIT License" />
</p>

<p>
  <strong>简体中文</strong> · <a href="README_EN.md">English</a>
</p>

<p>
  <a href="#下载与安装">下载与安装</a> ·
  <a href="#核心功能">核心功能</a> ·
  <a href="#按需浮条">按需浮条</a> ·
  <a href="#底层设计">底层设计</a> ·
  <a href="#架构与实测">架构与实测</a> ·
  <a href="#cli-与快捷键">CLI 与快捷键</a>
</p>

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/today-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/today-light.png" />
  <img src="docs/screenshots/today-light.png" alt="DayDial 今日时间轴与专注复盘面板（随系统自动切换浅色 Warm Paper / 深色 Obsidian 主题）" width="96%" />
</picture>

<p>
  <sub>内置 Warm Paper（浅色）与 Obsidian（深色）双主题，自动匹配 Win11 标题栏与桌面浮条配色。</sub>
</p>

</div>

| 单文件体积 | 后台常驻内存 | 面板开启 / 关窗回收 | 静态导入隔离 |
| :---: | :---: | :---: | :---: |
| **`1.56 MiB`** | **`2.2 MB`** | **`90 ms` · 100% 归还** | **0 图形 / 0 网络 DLL** |

<br />

## 核心功能

### 托盘轻浮窗（主入口）与极简复盘面板

日常看一眼时间分布不需要打开全屏大窗口。左键托盘图标直接在任务栏上方弹出 `416×544` 无边框轻浮窗，失焦即关并 100% 归还图形内存：扫一眼「今日活跃 / 深度专注」、彩色时间轴和前 6 项应用进度条，点击任意应用行可就地下钻查看具体时段并高亮时间轴，也可一键启动 `25m / 45m` 专注冲刺或展开完整复盘窗。

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/popover-light.png" alt="416px 托盘轻浮窗（Warm Paper 浅色）" width="76%" />
      <br /><sub><b>托盘轻浮窗 · 浅色</b> · 失焦即收起，悬停时间轴看明细，点应用行下钻</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/popover-dark.png" alt="416px 托盘轻浮窗（Obsidian 深色）" width="76%" />
      <br /><sub><b>托盘轻浮窗 · 深色</b> · 同步 Win11 圆角与阴影，底部一键专注冲刺</sub>
    </td>
  </tr>
</table>

### 时间轴复盘、跨应用项目归并与脱敏模式

多数时间记录软件只列一张软件时长排行，看完仍难判断一天真正推进了什么。DayDial 会从 VS Code、Cursor、Zed、JetBrains、Visual Studio、Obsidian 窗口标题、Windows Terminal 路径和浏览器站点里自动识别项目，把同一项目的编辑器、终端与文档聚合成一条连续记录。在同一项目内切去跑测试或查文档，不会打断正在计时的深度专注段。

在「今日」视图顶部可以切换 `日 | 周 | 月` 三种尺度，按 `Ctrl+F` 跨天全文检索历史活动并一键跳转对应日期，点击 `+ 补录`（或离开回归后的轻量单行提示）非破坏式追加离线活动与单段分类覆写/文字备注，也可在全天时间轴上直接**拖拽框选任意区间测距**。需要截图或录屏时，按 `P` 可一键将项目名、标题、域名、备注与本机路径稳定替换为匿名代号（`项目 A`、`site-01`），同步覆盖全部面板、桌面浮条、分享卡和 CLI 输出。

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/week-light.png" alt="周/月汇总视图：7 天堆叠柱图与跨日项目排行" width="100%" />
      <br /><sub><b>日 / 周 / 月汇总</b> · 深度、常规与分心堆叠柱图，支持跨日项目排行</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/today-privacy.png" alt="按 P 一键脱敏模式预览" width="100%" />
      <br /><sub><b>一键脱敏（<code>P</code>）</b> · 顶部琥珀提示条，项目名与窗口标题全面匿名化</sub>
    </td>
  </tr>
</table>

### 20 周专注热力图与昼夜节律

切换到「节律」视图（快捷键 `2`）可以查看近 20 周专注热力图、单日详情速览、24 小时昼夜专注曲线与近 8 周走势，找出自己每天状态最稳的黄金时段，也方便按天回溯历史记录。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/rhythm-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/rhythm-light.png" />
    <img src="docs/screenshots/rhythm-dark.png" alt="20 周专注热力图与 24 小时昼夜节律曲线" width="96%" />
  </picture>
  <br />
  <sub>20 周专注热力图、24 小时节律分布与近 8 周深度趋势（点击任意一天可直达当日时间轴）。</sub>
</p>

### 原生图标、自定义分类与 3:2 分享卡

应用列表会异步提取真实的 16×16 Windows 程序图标，点击任意分类标签即可弹出浮层一键改类或忽略该应用。规则引擎支持通配符、内置线性时间防 ReDoS 正则（`re:...`）与排除条件（`!关键词` / `!re:...`），并提供 8 组浅深双主题自定义分类色板；修改规则后对全部历史记录实时重算，不破坏原始日志。

在「报告与分享」视图（快捷键 `4`）可以一键复制 Markdown 日报/周报，或直接导出 `720×480` 矢量 SVG 与 `1440×960`（3×）高清脱敏 PNG 分享卡。

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/projects-light.png" alt="项目、规则、自定义分类与采集设置" width="100%" />
      <br /><sub><b>项目、规则与数据卫生（<code>3</code>）</b> · 自定义分类、每日深度目标与无标题落盘开关</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/projects-capsule-light.png" alt="浮条与提醒设置页签" width="100%" />
      <br /><sub><b>浮条与提醒设置</b> · 控制常驻浮条、显示视角、分心/久坐阈值与一键专注计时</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/share-dark.png" alt="报告与分享视图" width="100%" />
      <br /><sub><b>报告与分享（<code>4</code>）</b> · 3:2 卡片实时预览与 Markdown 日报/周报一键复制</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/share-card.png" alt="导出的 3x 高清脱敏专注分享卡 PNG" width="100%" />
      <br /><sub><b>导出的 3× 脱敏分享卡</b> · <code>1440×960</code> 高清 PNG，同步支持矢量 SVG</sub>
    </td>
  </tr>
</table>

<br />

## 按需浮条

日常工作时，DayDial 默认只留在系统托盘里安静记录，桌面保持干干净净；左键托盘图标随时打开或关闭复盘面板。内置的纯 CPU-SDF 轻量浮条仅在真正需要看一眼时间进度的场景下自动浮现：

- **主动专注与休息倒计时**：从托盘右键或面板一键启动 `25 / 45 / 60 分钟` 专注冲刺，浮条按秒倒计时并统计本轮分心切换次数；到点轻柔提示，可直接加时 10 分钟或切入 `5 分钟` 休息，休息结束后自动收回托盘。
- **分心超时与久坐护眼软提醒**：停在分心应用连续超过阈值（默认 `15m`），或连续用屏未离开超过阈值（默认 `60m`）时，浮条轻轻露头提示；切回工作或离开电脑后自动重置并收起，也可以右键暂缓 20 分钟。
- **暂停 / 脱敏状态显性化**：开启定时暂停（`30m / 1h`）或按 `P` 脱敏期间自动提示当前状态，恢复后自动缩回托盘。
- **可选常驻与目标进度视角**：如果希望常驻屏幕，可在托盘或设置里手动开启，默认以「今日深度目标进度（如 `1h 42m/2h`）」展示，也支持切换回当前专注视角或顶边自动隐藏细条。

<p align="center">
  <img src="docs/screenshots/capsule-states.png" alt="纯 CPU-SDF 按需桌面浮条全状态与悬停卡片（Warm Paper 浅色与 Obsidian 深色对比）" width="94%" />
  <br />
  <sub>按需桌面浮条双主题状态对照：专注/休息倒计时、今日目标进度、分心与久坐软提醒、脱敏/暂停自动露头、极简模式与悬停摘要卡。</sub>
</p>

<br />

## 底层设计

针对 Windows 桌面时间记录最常见的四个坑，DayDial 在采集层做了专门处理：

1. **窄范围事件钩子，不拖慢系统输入**  
   独立 64 KiB 栈线程注册 `EVENT_SYSTEM_FOREGROUND` 与 `EVENT_OBJECT_NAMECHANGE`（避开窗口移动产生的高频事件洪峰）。回调在 `< 2 µs` 内入队，工作线程完成 1.5 秒去抖、5 秒防饥饿提交和跨午夜切片。
2. **还原 UWP 与高权限窗口真实进程**  
   遇到 `ApplicationFrameHost.exe` 时枚举子窗口提取 `CoreWindow` / `DesktopWindowContentBridge` 的真实 PID，并在闪屏期延迟复查；遇到管理员进程返回拒绝访问时回退到限频 Toolhelp32 快照，同时缓存应用显示名与图标路径。
3. **三信号离开判定（AFK），避免两头误判**  
   锁屏、息屏或休眠立即切断当前片段并进入零唤醒等待，防止系统半夜唤醒误算一整夜；键鼠空闲采用无符号差值规避 49.7 天 `GetTickCount` 回绕，判离开时回溯到最后一次输入时刻；仅在空闲超过 60 秒后才惰性检查音频电平与全屏状态，且只在视频/会议前景窗口生效，后台听歌不会误保活编辑器。
4. **免装浏览器插件的上下文提取 + 可选地址栏域名**  
   默认仅凭窗口标题即可识别主流 IDE 工作区、终端目录和常见站点（含 Win11 Edge 零宽字符清理与 GitHub 仓库提取）。需要更细的域名统计时，可在设置里手动开启 UIA 地址栏读取（**默认关闭**）：仅在浏览器前景稳定超过 2 秒后低优先级读取地址栏，跳过网页 DOM，原地裁掉路径与查询参数，只保留主机名。

<br />

## 架构与实测

`daydial.exe` 采用**单文件双进程架构**，并动态加载 `D2D1CreateFactory` 与 `DWriteCreateFactory`，使图形库完全不出现在常驻进程的 PE 静态导入表中：

```mermaid
flowchart LR
  Hooks["Win32 Hook + WTS/Power<br/>(64 KiB 独立泵线程)"] --> Worker["Collector Worker<br/>UWP · 3信号AFK · 标题解析"]
  Worker --> Store["本地数据目录 (%LOCALAPPDATA%\\DayDial)<br/>events/YYYY-MM-DD.jsonl · live_state.json · daily_summaries.json"]
  Worker --> Daemon["常驻后台 daydial.exe (2.3 MB)<br/>纯托盘 + CPU-SDF 按需浮条"]
  Daemon <-->|"WM_APP_* 轻量 IPC"| Panel["按需面板 daydial.exe --panel (33.8 MB)<br/>Direct2D + DirectWrite · 关窗归还 100% 内存"]
  Store --> Panel
  Store --> CLI["同步 CLI (today / summary / report / export / search / purge / doctor)"]
```

以下基准采自本机 Windows 11 x64（`rustc 1.100.0` `x86_64-pc-windows-gnu`，LTO + `strip`，运行 `daydial.exe --self-test --allow-multiple` 与 `cargo test --workspace --all-targets`）：

| 指标 | 实测结果 | 说明 |
| :--- | ---: | :--- |
| 便携单文件体积（`daydial.exe`） | **`1.56 MiB`** | 无额外运行时 DLL |
| 后台常驻私用内存（`daemon_priv_mb`） | **`2.2 MB`** | 纯托盘静默常驻约 `2.02 MiB`；进程内零 D2D / DWrite / WARP / WIC 加载 |
| 展开面板内存峰值（`panel_priv_mb`） | **`32.5–33.8 MB`** | 覆盖全部 4 视图 × 双主题 × 脱敏共 17 次渲染后峰值 |
| 关闭面板后常驻内存（`after_close_priv_mb`） | **`2.2 MB`** | 子进程退出，系统即时回收全部图形栈内存 |
| 面板冷启动 / 再次打开（`open1` / `reopen`） | **`97.3 ms` / `89.5 ms`** | 后台线程读盘与前端 Direct2D / 字体预热并行 |
| 静态导入表隔离（`objdump -p`） | **15 个系统 DLL · 0 图形 / 网络 DLL** | 无 `d2d1`、`dwrite`、`d3d10warp`、`windowscodecs`、`UIAutomationCore`、`ws2_32`、`winhttp` |
| 自动化测试（`cargo test --workspace`） | **`148 / 148` 通过** | `core` 52 · `collector` 46 · `ui` 30 · `app` 20，0 警告 |

<br />

## 下载与安装

### 1. Windows 安装程序（推荐）

前往 [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest) 下载 `DayDial-Setup-0.2.1-x64.exe`（约 `2.6 MiB`）并运行：

- **免管理员权限**：默认安装到 `%LOCALAPPDATA%\Programs\DayDial`，与用户数据目录 `%LOCALAPPDATA%\DayDial` 分离。
- **开箱即用**：自动创建开始菜单快捷方式，安装向导中可勾选「开机静默自启（`--silent`）」与加入用户 `PATH`（随时在终端运行 `daydial` 命令）。
- **标准卸载**：可在 Windows「设置 → 应用 → 安装的应用」中直接卸载；覆盖升级默认保留历史记录与规则，交互卸载时会询问是否保留个人数据。

> **关于 Windows SmartScreen 提示**：个人开源项目未购买商业代码签名证书，首次运行安装程序若出现蓝色拦截弹窗，点击「更多信息 → 仍要运行」即可；也可以对照同目录的 `SHA256SUMS.txt` 校验文件哈希。

### 2. PowerShell 一键安装 / 升级 / 卸载

会自动拉取最新 Release 压缩包、核验 `SHA256SUMS.txt`、安装到 `%LOCALAPPDATA%\Programs\DayDial`、写入开始菜单与用户 `PATH`，并注册到 Windows「安装的应用」：

```powershell
# 安装或平滑升级到最新版本
irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex

# 安装并一并开启开机静默自启
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Autostart

# 卸载程序（默认保留 %LOCALAPPDATA%\DayDial 历史数据）
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Uninstall

# 卸载并彻底清除全部本地数据
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Uninstall -Purge
```

### 3. 绿色便携版（ZIP）

在 [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest) 下载 `daydial-v0.2.1-windows-x64.zip`（约 `820 KB`），解压后直接运行 `daydial.exe`。如果希望配置与历史记录随身存于同目录，在 `daydial.exe` 旁新建空文件 `daydial.portable` 或 `data\` 文件夹（或加 `--portable` 启动）即可；否则默认存于 `%LOCALAPPDATA%\DayDial\`。

### 4. 首次体验与日常使用

想先看界面效果、不写任何本地数据，可以用内置 20 周演示数据启动：

```powershell
daydial --demo
```

直接启动 `daydial` 会开启后台记录并打开主面板，关闭窗口后自动静默留在系统托盘（开机自启会附带 `--silent`，开机纯后台不弹窗）：

- **左键托盘图标**：随时打开或关闭仪表盘。
- **右键托盘图标**：开启 `25 / 45 / 60m` 专注倒计时或 `5m` 休息、复制今日日报、切换一键脱敏、定时暂停（`30m / 1h` / 手动恢复）、切换主题、开启常驻浮条或打开数据目录。

<details>
<summary><b>展开查看：从源码编译、自检与本地构建安装包</b></summary>

<br />

需要 Rust（`x86_64-pc-windows-gnu`）与 MinGW `windres`；如需一并生成安装程序，另需本机安装 Inno Setup 6（`winget install --id JRSoftware.InnoSetup --scope user`）：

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
```

</details>

<br />

## CLI 与快捷键

### 命令行子命令（零界面输出，支持管道与 `--privacy`；便携版请改用 `.\daydial.exe`）

```powershell
daydial today --demo                                  # 今日摘要、分时专注条与项目/应用排行
daydial today --privacy --json                        # 脱敏 JSON 输出
daydial summary --days 14 --demo                      # 近 14 天节律与连续达标汇总
daydial summary --since 2026-11-24 --until 2026-12-01 # 任意起止日期区间汇总（打破自然周/月限制）
daydial report --since 2026-11-24 --until 2026-12-01 --lang en # 任意区间 Markdown 复盘（支持 zh/en）
daydial report --demo --privacy --compact --copy      # 脱敏 Markdown 日报（可加 --weekly / --detailed）
daydial status                                        # 检查后台守护状态、当前专注与数据目录
daydial search rust-lang --days 30 --privacy          # 跨天全文检索活动与备注（支持 --since/--until / --json）
daydial log "客户架构评审" --from 14:00 --to 14:45 --cat media_meeting # 追加式离线活动补录
daydial annotate --date 2026-12-01 --from 10:00 --to 10:30 --cat engineering --note "发版复盘" # 单段覆写/备注
daydial purge --app WeChat.exe                        # 原子清理指定应用、日期（--date）或过期记录（--before）
daydial doctor --privacy                              # 只读诊断：体积、数据目录、守护与隔离状态
daydial export --demo --svg card.svg --dark --privacy # 导出 720×480 矢量 SVG 分享卡
daydial export --demo --png card.png --dark --privacy # 导出 1440×960 (3×) 高清 PNG 分享卡
daydial export --demo --csv today.csv --privacy       # 导出脱敏 CSV 明细（支持 --since/--until）
```

### 仪表盘快捷键

| 快捷键 | 操作 | 快捷键 | 操作 |
| :--- | :--- | :--- | :--- |
| `1` – `4` | 切换 今日 / 节律 / 项目与规则 / 报告与分享 | `P` | 一键开关脱敏模式（同步桌面浮条与导出） |
| `Ctrl+F` | 跨天全文搜索历史活动（点击结果直达当日） | `D` | 切换 Warm Paper 浅色 / Obsidian 深色主题 |
| `←` / `→` | 切换前一日/周/月 或 后一日/周/月 | `Ctrl+C` | 复制当前 Markdown 日报/周报到剪贴板 |
| `T` / `R` | 回到今日 / 立即刷新本地轨迹数据 | `Esc` | 关闭弹层/测距框选，再按一次关闭面板释放内存 |

<br />

## 隐私边界与非目标

- **纯本地，无网络依赖**：`Cargo.lock` 与 PE 导入表均不含任何网络库或 HTTP / Socket 依赖，由单元测试、GitHub Actions CI 与 `--self-test` 持续校验（发布包校验与构建溯源见 [SECURITY.md](SECURITY.md)）。
- **纯文本按天存储**：原始记录按天追加写入 `events/YYYY-MM-DD.jsonl` 且永不原地改写；离线补录与单段备注独立追加于 `annotations/YYYY-MM-DD.jsonl`，规则调整时非破坏式重算历史统计；异常退出时仅滚动写入本地 `crash.log`（≤64 KiB）。关闭「记录窗口标题」后，标题只在内存里完成识别，落盘时自动置空。
- **明确不做的范围**：不做云同步与账号体系，不做后台屏幕截图，不做强制锁软件或团队监控。

## 开源协议

基于 [MIT License](LICENSE) 开源。
