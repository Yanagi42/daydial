<div align="center">

<img src="crates/daydial-app/assets/app.svg" width="72" height="72" alt="DayDial icon" />

<h1>DayDial</h1>

<p>
  <strong>Windows 原生 Rust 极轻屏幕时间与专注复盘工具（Local-First Automatic Time &amp; Focus Chronometer）</strong><br />
  单个便携可执行文件（<strong>1.74 MiB</strong>），默认纯系统托盘无感后台记录仅 <strong>2.5 MB</strong>，按需浮现专注倒计时与节律提醒，免装浏览器扩展，纯本地零联网。
</p>

<p>
  <img src="https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-18191C?style=flat-square" alt="Windows 10/11 x64" />
  <img src="https://img.shields.io/badge/Single%20Exe-1.74%20MiB-1B7A5E?style=flat-square" alt="1.74 MiB Single Exe" />
  <img src="https://img.shields.io/badge/Daemon%20RAM-2.5%20MB-1B7A5E?style=flat-square" alt="2.5 MB Daemon RAM" />
  <img src="https://img.shields.io/badge/Rust%20%2B%20Direct2D-Zero%20Network-B87314?style=flat-square" alt="Rust + Direct2D Zero Network" />
  <img src="https://img.shields.io/badge/License-MIT-5E6068?style=flat-square" alt="MIT License" />
</p>

<p>
  <strong>简体中文</strong> · <a href="README_EN.md">English</a>
</p>

<p>
  <a href="#快速上手">快速上手</a> ·
  <a href="#界面预览">界面预览</a> ·
  <a href="#解决四个-windows-实际难题">底层设计</a> ·
  <a href="#架构与实测数据">架构与实测</a> ·
  <a href="#命令行与快捷键">CLI 与快捷键</a> ·
  <a href="#隐私边界与非目标">隐私边界</a>
</p>

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/today-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/today-light.png" />
  <img src="docs/screenshots/today-light.png" alt="DayDial 今日时间轴与专注诊断面板（自动适配系统浅色/深色主题）" width="96%" />
</picture>

<sub>内置 Warm Paper（浅色纸感）与 Obsidian（深色工作室）双主题，Win11 标题栏颜色与桌面悬浮胶囊同步切换。</sub>

</div>

<br />

## 为什么做 DayDial

多数时间记录工具只给一份“某软件用了几小时”的排行，看完之后很难判断一天到底推进了什么。Windows 端现有方案也各有取舍：有的需要启动多套后台服务再装浏览器插件，有的常驻几十上百 MB 内存，有的遇到 UWP 现代应用全记成 `ApplicationFrameHost.exe`，或者半夜锁屏后误算一整夜。

DayDial 把重心放在**连续深度专注、跨应用项目归并与上下文碎片化诊断**上：

- **自动跨应用归并项目**：从 VS Code / Cursor / Zed / JetBrains / Visual Studio / Obsidian 窗口标题、Windows Terminal 路径和浏览器站点里提取项目名，把同一项目内的编辑器、终端与文档聚合成一条记录；同项目内切去跑测试或查文档不会打断正在计时的深度专注块。
- **日 / 周 / 月三尺度汇总与时间轴测距**：在「今日」顶部一键切换 `日 | 周 | 月` 视图（按自然日/周/月对齐并展示堆叠柱图），在全天时间轴上支持悬停读数与**拖拽框选任意区间测距**，直接看到最长连续专注段（如 `09:42–11:09 · 87m`）、上下文切换次数与打断集中时段。
- **原生应用图标、自定义分类与一键改类**：应用列表异步提取真实 16×16 Windows 程序图标（无路径时自动回退柔和字母徽标）；点击任意分类标签即可弹出浮层一键改类或忽略该应用，并支持新建/编辑自定义分类（8 组浅深双主题色板 + 深度专注 / 常规活跃 / 分心打断角色），修改后非破坏式实时重算历史统计。
- **默认无感托盘 + 按需浮现的专注浮条**：平时仅驻留系统托盘（不打扰桌面，左键随时开关复盘面板），只在你主动开启 **25 / 45 / 60 分钟专注倒计时**（到点轻柔提示并可一键接 5 分钟休息）、停留在分心应用超时（默认 15 分钟）、连续用屏超时（默认 60 分钟）或开启暂停/脱敏状态时按需露头；如需常驻，也可手动开启并默认以「今日深度目标进度」视角展示。
- **按 `P` 一键脱敏与全链路隐私控制**：按 `P` 把项目名、窗口标题、域名和本机路径稳定替换为匿名代号（`项目 A`、`site-01`），同步覆盖 4 个面板视图、桌面悬浮浮条、3:2 专注分享卡（PNG / SVG）、Markdown 日报/周报与全部 CLI 导出；日常使用还支持右键**定时暂停（30 分钟 / 1 小时）**、无标题记录模式、忽略应用清单与原子清理命令 `purge`。

## 界面预览

以下截图全部由 `daydial.exe --capture --demo` 离线实机 Direct2D / WIC 渲染，点击可查看原图。

<table>
  <tr>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/today-light.png" alt="今日视图：浅色纸感主题与时间轴悬浮提示" width="100%" />
      <br /><sub><b>今日时间轴（浅色 · <code>1</code>）</b><br />深度专注括号、拖拽测距、打断刻度与项目聚合</sub>
    </td>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/week-light.png" alt="本周汇总视图：7 天堆叠柱图与项目应用汇总" width="100%" />
      <br /><sub><b>周 / 月汇总（<code>日 | 周 | 月</code>）</b><br />7 天深度/常规/分心堆叠柱图与跨日项目排行</sub>
    </td>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/today-privacy.png" alt="一键脱敏模式预览" width="100%" />
      <br /><sub><b>一键脱敏（<code>P</code>）</b><br />顶部琥珀色提示条，项目与标题全面替换为代号</sub>
    </td>
  </tr>
  <tr>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/rhythm-dark.png" alt="节律视图：20 周专注热力图与昼夜节律曲线" width="100%" />
      <br /><sub><b>20 周热力图与昼夜节律（<code>2</code>）</b><br />单日速览、黄金专注时段与近 8 周趋势</sub>
    </td>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/projects-light.png" alt="项目与规则视图" width="100%" />
      <br /><sub><b>项目、规则与采集设置（<code>3</code>）</b><br />规则/自定义分类管理、每日深度目标与数据卫生开关</sub>
    </td>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/share-dark.png" alt="报告与分享视图" width="100%" />
      <br /><sub><b>报告与分享（<code>4</code>）</b><br />3:2 分享卡所见即所得预览与 Markdown 日报一键复制</sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/screenshots/capsule-states.png" alt="桌面微型专注胶囊六种状态与悬停卡片（浅色与深色对比）" width="49%" />
  <img src="docs/screenshots/share-card.png" alt="导出的 3x 高清脱敏专注分享卡 PNG" width="49%" />
  <br />
  <sub>左：纯 CPU-SDF 按需桌面浮条（专注/休息倒计时、每日深度目标进度、分心与久坐软提醒、脱敏/暂停自动露头与顶边细条） · 右：导出的 <code>1440×960</code>（3×）脱敏专注分享卡</sub>
</p>

## 解决四个 Windows 实际难题

1. **事件驱动焦点监听，不拖慢系统输入**  
   独立 64 KiB 栈的 `daydial-hook-pump` 线程注册两条窄范围 `SetWinEventHook`（`EVENT_SYSTEM_FOREGROUND` 与 `EVENT_OBJECT_NAMECHANGE`，避开 `EVENT_OBJECT_LOCATIONCHANGE` 洪峰）。回调在 `< 2 µs` 内把 `(HWND, timestamp)` 推入有界队列，后台工作线程再完成 1.5 秒去抖、5 秒防饥饿提交和跨午夜切片。
2. **UWP / WinUI 与管理员窗口真实进程还原**  
   遇到 `ApplicationFrameHost.exe` 时枚举子窗口定位 `Windows.UI.Core.CoreWindow` 或 `DesktopWindowContentBridge` 的真实 PID，并在启动闪屏期延迟复查；遇到高权限进程返回 `ERROR_ACCESS_DENIED` 时回退到限频 Toolhelp32 进程快照，同时缓存 `FileDescription`、常见应用别名与进程图标路径。
3. **三信号离开判定（AFK），避免两头误判**  
   锁屏、息屏或休眠（`WTSRegisterSessionNotification`、`GUID_CONSOLE_DISPLAY_STATE`、`PBT_APMSUSPEND`）立即切断当前片段并进入零唤醒等待，阻止凌晨系统唤醒误计；键鼠空闲使用 `GetTickCount().wrapping_sub(dwTime)` 规避 49.7 天 32 位回绕，并在判离开时将结束时间回溯到最后输入时刻；仅当空闲超过 60 秒后才惰性查询 WASAPI 音频电平与全屏/演示状态，且只在视频/会议前景窗口生效（后台放音乐时不会误保活编辑器）。
4. **免装插件上下文提取 + 可选 UIA 域名读取**  
   默认仅凭窗口标题即可提取主流 IDE 工作区、终端目录、常见文档与站点（含 Win11 Edge 零宽字符清理与 GitHub 仓库识别）。如需更细的浏览器域名统计，可在「项目与规则」手动开启 UIA 域名读取（**默认关闭**）：仅在浏览器前景稳定超过 2 秒后于低优先级线程读取地址栏，跳过网页 DOM，并在原地裁掉路径与查询参数，只保留主机名。

## 架构与实测数据

`daydial.exe` 采用**单文件双进程架构**，并把 `D2D1CreateFactory` / `DWriteCreateFactory` 全部改为动态加载，彻底移出 PE 静态导入表：

```mermaid
flowchart LR
  Hooks["Win32 Hook + WTS/Power<br/>(64 KiB 独立泵线程)"] --> Worker["Collector Worker<br/>UWP · 3信号AFK · 标题解析"]
  Worker --> Store["本地数据目录 (%LOCALAPPDATA%\\DayDial)<br/>events/YYYY-MM-DD.jsonl · live_state.json · daily_summaries.json"]
  Worker --> Capsule["常驻进程 daydial.exe (2.4 MB)<br/>纯 CPU-SDF + 2× GDI 悬浮胶囊 + 托盘"]
  Capsule <-->|"WM_APP_* 轻量 IPC"| Panel["按需面板 daydial.exe --panel (31.7 MB)<br/>软件 Direct2D + DirectWrite · 关窗归还 100% 内存"]
  Store --> Panel
  Store --> CLI["同步 CLI (today / summary / report / export / search / purge / doctor)"]
```

实测基准采集自本机 Windows 11 x64（`rustc 1.100.0` `x86_64-pc-windows-gnu`，LTO + `strip`，`daydial.exe --self-test --allow-multiple` 与 `cargo test --workspace --all-targets`）：

| 指标 | 实测结果 | 说明 |
|---|---:|---|
| 便携单文件体积 (`daydial.exe`) | **`1.74 MiB`** | `1,820,160` 字节，无额外运行时 DLL |
| 后台常驻私用内存 (`daemon_priv_mb`) | **`2.5 MB`** | 纯托盘 + CPU-SDF 按需浮条，进程内不加载 D2D/DWrite/WARP/WIC |
| 展开四视图面板内存 (`panel_priv_mb`) | **`33.7 MB`** | 覆盖全部 4 视图 × 双主题 × 脱敏共 17 次渲染后峰值 |
| 关闭面板后常驻内存 (`after_close_priv_mb`) | **`2.6 MB`** | 子进程退出，系统即时回收 100% 图形栈内存 |
| 面板冷启动 / 再次打开 (`open1` / `reopen`) | **`133.2 ms` / `110.2 ms`** | 后台线程读盘与前端 D2D/字体预热并行 |
| 静态导入表隔离 (`objdump -p`) | **0 个图形/网络 DLL** | 无 `d2d1`、`dwrite`、`d3d10warp`、`windowscodecs`、`UIAutomationCore`、`ws2_32`、`winhttp` |
| 自动化测试 (`cargo test --workspace`) | **`136 / 136` 通过** | `daydial-core` 49 · `daydial-collector` 42 · `daydial-ui` 27 · `daydial-app` 18，0 警告 |

## 快速上手

### 1. 立即体验（无需积累数据）

下载或编译得到 `daydial.exe` 后，先用内置确定性 20 周演示数据直接打开仪表盘（绝不向磁盘写入任何用户数据）：

```powershell
.\daydial.exe --demo
```

### 2. 日常使用

双击 `daydial.exe` 启动无感后台记录并直接打开主仪表盘，关掉窗口后自动静默留在系统托盘（开机自启默认附带 `--silent`，纯后台不弹窗）：

- **左键系统托盘图标**：随时打开或关闭四视图复盘仪表盘。
- **右键系统托盘图标**：一键开启 **25 / 45 / 60 分钟专注倒计时** 或 **5 分钟休息**（浮条自动出现，结束后自动收起）、复制今日日报、切换一键脱敏、定时暂停（30 分钟 / 1 小时 / 手动恢复）、浅色/深色主题、开启常驻桌面浮条、开机静默自启或打开本地数据目录。
- **自定义浮条与软提醒**：在仪表盘「项目与规则」左下角切换到「浮条与提醒」，可开关常驻桌面浮条、切换「目标进度 / 当前专注」视角，以及调整分心超时提醒（`关 | 15m | 25m`）、久坐用屏提醒（`关 | 60m | 90m`）和暂停/脱敏自动露头。
- **便携模式**：在 `daydial.exe` 同目录新建空文件 `daydial.portable` 或 `data\` 文件夹（或加 `--portable` 启动），所有数据改存至同目录 `data\`；否则默认存于 `%LOCALAPPDATA%\DayDial\`（兼容旧版 `trace.portable` 标记）。

### 3. 从源码编译与自检

需要 Rust（`x86_64-pc-windows-gnu`）与 MinGW `windres`：

```powershell
cargo test --workspace --all-targets
cargo build --release --workspace
copy target\release\daydial.exe .\daydial.exe

# 运行双进程内存、DLL 隔离、延迟与脱敏零泄露自检
.\daydial.exe --self-test --allow-multiple

# 无头离线渲染全部视觉验测图与分享卡
.\daydial.exe --capture .\captures --demo --allow-multiple
```

## 命令行与快捷键

### CLI 子命令（零界面输出，支持管道与 `--privacy`）

```powershell
.\daydial.exe today --demo                                      # 今日摘要、分时专注条与项目/应用排行
.\daydial.exe today --privacy --json                            # 脱敏 JSON 输出
.\daydial.exe summary --days 14 --demo                          # 近 14 天节律与连续达标汇总
.\daydial.exe report --demo --privacy --compact                 # 脱敏 Markdown 日报（可加 --weekly / --detailed / --copy）
.\daydial.exe status                                            # 检查后台守护状态、当前专注与数据目录
.\daydial.exe search rust-lang --days 30 --privacy              # 跨天全文检索活动记录（支持 --json）
.\daydial.exe purge --app WeChat.exe                            # 原子清理指定应用/日期/过期历史（--date / --before）
.\daydial.exe doctor --privacy                                  # 只读诊断：体积、数据目录、守护与隔离状态
.\daydial.exe export --demo --svg card.svg --dark --privacy     # 导出 720x480 矢量 SVG 分享卡
.\daydial.exe export --demo --png card.png --dark --privacy     # 导出 1440x960 (3x) 高清 PNG 分享卡
.\daydial.exe export --demo --csv today.csv --privacy           # 导出脱敏 CSV 明细
```

### 仪表盘快捷键

| 快捷键 | 操作 | 快捷键 | 操作 |
|---|---|---|---|
| `1` – `4` | 切换 今日 / 节律 / 项目与规则 / 报告与分享 | `P` | 一键开关脱敏模式（同步悬浮胶囊与导出） |
| `←` / `→` | 切换前一日/周/月 或 后一日/周/月 | `D` | 切换浅色纸感 / 深色工作室主题 |
| `T` | 回到今日 / 本周期 | `Ctrl+C` | 复制当前 Markdown 日报/周报到剪贴板 |
| `R` / `F5` | 立即刷新本地轨迹数据 | `Esc` | 关闭弹层/测距框选，再按一次关闭面板释放内存 |

## 隐私边界与非目标

- **纯本地，无网络栈**：`Cargo.lock` 与 PE 导入表均不包含任何网络库或 HTTP/Socket 依赖，自动化单元测试持续校验该约束。
- **纯文本按天存储，无 SQLite 锁冲突**：原始记录按天追加写入 `events/YYYY-MM-DD.jsonl`，修改 `rules.json` 时非破坏式重算全部历史归类；`cache/daily_summaries.json` 加速 20 周热力图与周/月汇总读取。开启「不记录窗口标题」后，标题仅在内存里完成项目/分类识别，落盘时自动置空。
- **明确不做的功能**：不做云同步与账号体系，不做后台屏幕截图，不做强制锁软件或团队监控。

## 开源协议

基于 [MIT License](LICENSE) 开源。
