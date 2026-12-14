# DayDial Microsoft Store (MSIX) 上架与验证清单

本清单面向个人免费 Microsoft Store 开发者账号审核通过后的手动提审流程。所有离线工程资产与校验脚本已就绪，按以下步骤逐项完成即可。

## 1. 准备 Windows 10/11 SDK 打包工具

打包 `.msix` 需要 Windows SDK 中的 `makeappx.exe`（以及用于索引高 DPI / 无底板任务栏图标的 `makepri.exe`）：

```powershell
winget install --id Microsoft.WindowsSDK.10.0.26100 --accept-package-agreements
```

安装完成后，脚本会自动扫描 `PATH` 与 `C:\Program Files (x86)\Windows Kits\10\bin\*\x64\`。

## 2. 在 Partner Center 获取应用标识

1. 登录 Microsoft Partner Center → **Windows & Xbox** → **Apps and games** → 保留应用名称 `DayDial`（若重名可保留如 `DayDial 专注计时` 并同步清单与列表名称）。
2. 进入 **Product management → Product Identity**，复制以下三项精确值：
   - `Package/Identity/Name`（例：`12345YourPublisher.DayDial`）
   - `Package/Identity/Publisher`（例：`CN=XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX`）
   - `Package/Properties/PublisherDisplayName`

## 3. 生成可上传的 `.msix` 包

推荐直接通过脚本参数注入 Partner Center 标识（不污染仓库模板中的占位符），或先更新 `packaging/msix/AppxManifest.xml` 后再执行：

```powershell
.\scripts\package-msix.ps1 `
  -IdentityName "<Partner Center Package/Identity/Name>" `
  -Publisher "CN=<Partner Center Publisher GUID>" `
  -PublisherDisplayName "<Partner Center PublisherDisplayName>"
```

脚本会自动执行：
- `cargo build --release --locked`
- 发布二进制体积与 PE 静态导入表隔离审计（零图形 / 零网络 DLL）
- 暂存 `target\msix\stage\`（`daydial.exe`、`AppxManifest.xml`、`Assets\*.png`）
- 校验 XML 结构、`MinVersion >= 10.0.19041.0`、`runFullTrust`、`desktop:StartupTask`（`uap10:Parameters="--silent"`）、`uap5:AppExecutionAlias`（`daydial.exe`）、`PRIVACY.md` 与全部 12 张 PNG 尺寸
- 若本机存在 `makepri.exe` 与 `makeappx.exe`，生成 `resources.pri` 并输出 `target\msix\DayDial-<version>-x64.msix` 及 SHA-256

> **关于代码签名**：上传至 Microsoft Store 的 `.msix` **无需**商业 EV 代码签名证书——Microsoft Store 审核通过后会自动用微软官方商店证书重签名，安装与运行全程免 SmartScreen 拦截。仅在本地旁加载（Sideload）测试时需要临时自签证书。

## 4. 本地旁加载与 WACK 预检（可选但强烈建议）

如需在提审前做一次完整真机验证：

1. 用自签测试证书签名并安装到本地（证书 Subject 须与临时 `Publisher` 一致），或直接运行 Windows App Certification Kit（WACK）对 `.msix` 执行桌面桥认证检查。
2. 确认终端直接输入 `daydial doctor --privacy`（通过 `uap5:AppExecutionAlias`）可正常执行，且输出包含 `Autostart Windows Startup Apps (MSIX)`。
3. 确认托盘右键点击「开机自启（Windows 启动设置）」或首次空态页点击「前往启动设置 ›」会跳转至 Windows `启动应用` 页面（`ms-settings:startupapps`），且列表中出现 `DayDial` 启动任务（默认关闭，用户开启后以 `--silent` 静默驻留托盘）。
4. 确认应用运行时触发静默更新/会话结束（`WM_QUERYENDSESSION` / `WM_ENDSESSION`）会先落盘当前活动段与 `live_state.json` 再退出，并凭借 `RegisterApplicationRestart("--silent", 0)` 自动静默拉回系统托盘。

## 5. Partner Center 提审填写要点

- **受限能力说明（`runFullTrust`）**：
  DayDial 是纯原生 Win32 桌面时间统计与专注计时工具，需要完整桌面信任权限以订阅系统前台窗口事件钩子（`SetWinEventHook`）、读取窗口标题、在系统托盘常驻以及按需通过本地 UI Automation 读取浏览器地址栏主机名。应用无任何联网功能（无网络库与网络 DLL）。
- **隐私政策链接与声明**：
  - 公开隐私政策 URL：`https://github.com/Yanagi42/daydial/blob/main/PRIVACY.md`
  - 声明内容：全本地运行，零遥测、零账号、零联网请求；所有活动日志与配置仅保存在本机应用数据目录，支持一键隐私脱敏与按应用/日期清理。
- **商店截图与图标**：
  直接复用 `docs/screenshots/` 中的桌面高清截图（`today-light.png`、`today-dark.png`、`popover-light.png`、`rhythm-dark.png`、`share-dark.png`）与 `packaging/msix/Assets/StoreLogo.scale-200.png`（或由 `app.svg` 导出的 300×300 高清图）。
- **分类与年龄分级**：
  Productivity（效率工具）；纯本地工具软件，IARC 问卷全「否」即可。

## 6. Store 版 `LocalCache` 数据目录与卸载须知

- Windows 会将 MSIX 应用对 `%LOCALAPPDATA%\DayDial` 的读写自动重定向到包沙箱内的 `%LOCALAPPDATA%\Packages\<PFN>\LocalCache\Local\DayDial\`。
- **Store 静默升级**：覆盖升级会完整保留 `LocalCache`，且 DayDial 已注册 `RegisterApplicationRestart("--silent", 0)` 并在 `WM_QUERYENDSESSION`/`WM_ENDSESSION` 中安全落盘、移除托盘图标并干净退出，更新后自动恢复静默托盘采集。
- **Store 卸载行为**：Windows 卸载 MSIX 应用时会**自动清空整个 `LocalCache` 目录**。应用内「偏好设置 → 本地数据目录」与 `README.md` 均已加入明确提示，提醒 Store 用户在卸载前先打开目录备份或导出历史记录。

## 7. 后续发版快捷流程（本地一键同步 + 拉包）

DayDial 商店 Product ID 为 `9P5R35GLT0PZ`（公开链接：`https://apps.microsoft.com/detail/9P5R35GLT0PZ`）。后续发新版可直接用 `scripts/release.ps1`：

```powershell
# 1) 同步全部版本号与 Cargo.lock 并跑测试预检（不自动推送）
.\scripts\release.ps1 -Version 0.4.2

# 2) 一键提交、打 tag、推送、等待 Release Actions 编完并拉回 .msix + 打开上传页
.\scripts\release.ps1 -Version 0.4.2 -Push

# 3) 仅拉取已发版本的 Store .msix 并打开文件夹与 Partner Center 概览页
.\scripts\release.ps1 -FetchStore
```
