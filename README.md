<p align="center">
  <img src="docs/images/logo.svg" width="96" alt="HyperDrop">
</p>

<h1 align="center">HyperDrop · 澎湃快传</h1>

<p align="center">
  <b>纯 Rust 原生 Windows x64 小米互传与跨设备剪贴板客户端</b><br>
  零小米原厂二进制依赖 · 双向 60+ MB/s 高速互传 · 多设备同时在线 · GPUI 原生流畅界面 · 后台常驻仅 ~20 MB
</p>

<p align="center">
  <a href="https://github.com/ZeroYe/HyperDrop/releases/latest"><strong>下载最新 Release (v1.2.2)</strong></a> ·
  <a href="#核心特性">核心特性</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#架构与性能">架构与性能</a> ·
  <a href="#常见问题">常见问题</a> ·
  <a href="CHANGELOG.md">更新日志</a>
</p>

<p align="center">
  <img alt="Version 1.2.2" src="https://img.shields.io/badge/Version-v1.2.2-2563EB">
  <img alt="Platform Windows x64" src="https://img.shields.io/badge/Platform-Windows%20x64-0078D4">
  <img alt="UI GPUI" src="https://img.shields.io/badge/UI-GPUI%20%2B%20gpui--kit-0F766E">
  <img alt="Peak Speed 60+ MB/s" src="https://img.shields.io/badge/Speed-60%2B%20MB%2Fs-F59E0B">
  <img alt="Daemon RAM 20MB" src="https://img.shields.io/badge/RAM-~20%20MB%20(Private%20~2.7%20MB)-16A34A">
  <img alt="License MIT" src="https://img.shields.io/badge/License-MIT-0EA5E9">
</p>

---

## 核心特性

- **GPUI + `gpui-kit` 纯 Rust 原生界面（参考 `YuKongA/oplus-connect` 重构）**：Direct3D 11 硬件加速，通顶一体化白/深灰左侧导航栏（`设备` / `文件互传` / `扩展插件` / `传输历史` + 底部聚合 `设置`）、统一 52px 大标题页头与多层柔光投影悬浮卡片，支持浅色 / 深色 / 跟随系统主题、强调色与圆角自定义。
- **设备中心 / 文件互传网格、多设备拖放与剪贴板图片预览**：
  - **「设备」中心** 采用柔光天空背景 + 悬浮圆形设备节点 + 选中态悬浮快捷操作条（手机投屏 / 发送文件 / 发文件夹 / 剪贴板图 / 响铃寻机）与右下角悬浮刷新按钮，可一键切换 **中心 / 列表 / 雷达** 三种视图；
  - **「文件互传」** 提供 2 列响应式悬浮设备接收卡片，拖入文件高亮橙色边框直发，拖到窗口其他区域且有 2 台及以上设备在线时弹出目标设备选择器（支持 `↑`/`↓`/`Enter`/`Esc`）；
  - **剪贴板图片发送前预览确认**：点击「发剪贴板图」或「粘贴」检测到剪贴板图片时弹出分页预览窗（单图大图 / 多图 2×2 网格、`←`/`→` 翻页、`Esc` 取消并自动清理临时文件）；
  - **传输历史键盘效率**：支持 `↑`/`↓` 选择、`Enter` 打开、`Ctrl+C` 复制路径与 `Delete`/`Backspace` 单条删除；
  - 支持资源管理器右键菜单与「发送到」直唤独立紧凑发送窗口（`--send-ui`），传输过程中主窗口与发送窗口均支持一键 **「取消发送 / 取消接收」**。
- **扩展插件管理中心 & 独立妙享桌面投屏插件（`hyperdrop-mirror`）**：
  - 内置 **「扩展插件」** 页面按需下载安装独立扩展模块（SHA-256 严格校验、免 API 限流直链、支持离线导入本地 ZIP），主程序保持轻量；
  - 独立进程运行的 `hyperdrop-mirror` 插件采用 `oplus-connect` 风格深色圆角手机壳 + 顶部圆形图标控制组 + 底部居中矢量 Android 三键导航栏，内置纯 Rust WFD RTSP/RTP + MPEG-2 TS 音视频解复用 + OpenH264 实时解码 + `symphonia` AAC-LC / WFD LPCM Windows WASAPI 实时音频播放，支持手机主屏镜像、最近应用独立小窗、横竖屏自动缩放窗口、静音与音量调节、`F6` / `Esc` 画面与本地工具栏双焦点隔离，以及键鼠/横向滚轮反控。
- **双向高速文件互传（实测 `60+ MB/s`）**：
  - 原生调用 Windows `wlanapi.dll` + ACM 事件回调快速接入小米手机 / 平板 5 GHz Wi-Fi Direct 热点（`DIRECT-...`），支持有线电脑 15 秒热点热复用（全程不断有线网）；
  - 8 通道并发 MiExpress TCP + `AES-128-GCM` 硬件加速 + 4 MiB 套接字缓冲。
- **多设备同时在线、设备电量 / 远程响铃找手机 & 跨设备剪贴板同步**：
  - 后台 `--daemon` 守护进程维护多设备并行 Lyra 会话池，手机与平板可同时在线、互不顶号；
  - 实时展示已连接小米设备的 **电量与充电状态**，并支持一键 **「响铃 / 停止响铃」** 远程查找手机；
  - 集中式剪贴板同步支持文本与图片双向同步及多端中继，配合高 DPI 原生悬浮窗预览；
  - 系统托盘左键直达主页、右键菜单控制开关，右键「退出 HyperDrop」可同步关闭所有前台窗口并清理后台会话。
- **开箱即用的网络与云端排障能力**：
  - **一键放行防火墙（自动提权）**：基于 Windows 原生 `INetFwPolicy2` COM 接口（零 PowerShell/CMD 脚本）一次性放行域 / 专用 / 公用网络（含 P2P 热点 `192.168.49.0/24`）入站 TCP/UDP，并自动清理冲突阻止规则；
  - **代理 / TUN 物理网卡直连**：通过 `IP_UNICAST_IF` 绕过 Clash / Mihomo / sing-box 等代理或虚拟网卡；
  - **云端设备管理**：持久化稳定设备 ID，在「小米账号」页可直接查看与一键清理重复的云端电脑记录；
  - **异步日志诊断**：毫秒级后台分析与隐私脱敏报告导出，支持切换「本次运行 / 全部日志」。
- **应用内自动检查与无缝更新**：
  - 在 **「设置 → 常规 / 关于」** 内置「更新」卡片，默认采用免 API 限流的 GitHub 重定向通道每 24 小时静默检查更新，并支持可选本地 GitHub Token（5000 次/小时）与 `SHA256SUMS.txt` 严格校验；
  - 支持下次启动时无感替换或点击 **「立即重启更新」** 原地原子升级（含 `.old` 备份回滚与受保护目录 UAC 按需提权）。

---

## 快速开始

### 1. 下载运行（Windows 10 / 11 x64）

前往 [**GitHub Releases**](https://github.com/ZeroYe/HyperDrop/releases/latest) 下载 `HyperDrop-v1.2.2-win64.zip`（或单文件 `hyperdrop.exe`），解压到固定目录后双击运行 `hyperdrop.exe`：

1. **放行防火墙（推荐首次点击一次）**：打开左下角 **「设置」→「诊断」** → 点击 **「一键放行防火墙（自动提权）」** → 在系统 UAC 弹窗点击「是」。
2. **扫码登录**：打开左下角 **「设置」→「账号」**（或首页点击「扫码登录」）→ 使用同一小米账号的手机或平板扫码登录。
3. **开始互传 / 投屏**：在 **「设备」** 中心或 **「文件互传」** 页直接拖拽 / 选文件发送到附近设备；如需手机投屏，打开左侧 **「扩展插件」** 按需安装「妙享桌面 · 手机投屏」插件即可。

### 2. 从源码构建（Windows x64）

依赖环境：Rust（stable，MSVC 工具链）、`protoc`（Protobuf 编译器）与 Visual Studio C++ Build Tools。

```powershell
git clone https://github.com/ZeroYe/HyperDrop.git
cd HyperDrop
cargo test --workspace
cargo build --release --target x86_64-pc-windows-msvc
```

可选使用打包脚本生成便携发布压缩包、独立插件包与校验文件：

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File scripts/package-release.ps1 -Version 1.2.2
```

---

## 常用命令行参数

| 命令 | 说明 |
| :--- | :--- |
| `hyperdrop` | 启动 / 连接后台服务并打开主页雷达窗口 |
| `hyperdrop --daemon` | 纯后台单实例守护模式（系统托盘 + 原生悬浮窗） |
| `hyperdrop --page <slug>` | 打开主窗口并定位到指定页：`home` / `plugins` / `settings` / `transfer` / `account` / `history` / `diagnostics` / `about` |
| `hyperdrop --send-ui [路径...]` | 打开独立紧凑发送窗口（支持传入多个文件 / 文件夹） |
| `hyperdrop --status` | 在控制台打印账号、配置与当前发现的局域网设备 |
| `hyperdrop --send <文件...>` | 无界面直接发送文件到首个发现的局域网设备 |
| `hyperdrop --preview-step <1-10>` | 无需登录离线预览各界面布局（含 `10=扩展插件`） |

---

## 架构与性能

### 资源占用基准（Windows 11 x64 实测）

```powershell
powershell -ExecutionPolicy Bypass -File scripts\bench-memory.ps1 -SampleSeconds 10
```

| 方案 | 体积 | 常驻 Working Set | 专用内存 (Private WS) | 空载平均 CPU | 外部依赖 |
| :--- | :---: | :---: | :---: | :---: | :--- |
| 官方小米电脑管家 / 互联服务 | ~1,026 MB | ~670 MB | — | — | Electron + 闭源 DLL |
| **HyperDrop `--daemon` (Rust)** | **单文件 ~10 MB zip** | **~20–22 MB** | **~2.7–3.8 MB** | **0.00%–0.16%** | **零原厂依赖 / 零运行时** |

### 工程结构

| Crate | 职责 |
| :--- | :--- |
| `crates/proto` (`hyperdrop-proto`) | `prost` 0.14 编译的 Lyra / Auth / Mirror / MiExpress 协议帧与 TLV 编解码 |
| `crates/core` (`hyperdrop-core`) | mDNS 设备发现、KCP/LAN 传输、Windows 原生 `wlanapi` P2P 热点接入、`IP_UNICAST_IF` 物理网卡绕过、P-256 双向认证、扫码登录与云端设备管理、MiShare 8 通道并发传输、Universal Clipboard、传输历史与轮转日志 |
| `crates/app` (`hyperdrop`) | `--daemon` 守护宿主、认证 loopback IPC、Win32 系统托盘与原生高 DPI 悬浮窗、GPUI Fluent 界面、COM UAC 防火墙放行器、后台异步日志诊断 |

---

## 常见问题

- **手机 / 平板发文件给电脑失败或超时**：
  手机发送文件时会临时创建 5 GHz Wi-Fi Direct 热点（`192.168.49.0/24`），Windows 会将其识别为「公用网络」。请在软件内点击 **「一键放行防火墙（自动提权）」**，并确认电脑 Wi-Fi 开关处于开启状态（无需断开有线网），且已停用或卸载原版小米互联服务。
- **手机分享列表中出现多个「我的小米笔记本」**：
  打开侧栏 **「小米账号」** → **「云端电脑设备管理」**，点击 **「一键清理重复设备」** 或逐条删除多余的旧记录，然后开关一次手机「小米互传 / 互联互通」刷新缓存。
- **开启代理 / TUN 模式时连接异常**：
  HyperDrop 已自动通过 `IP_UNICAST_IF` 绕过常见代理网卡；若代理仍劫持回包，可将 `192.168.49.0/24` 与 `192.168.0.0/16` 加入 TUN 绕过列表。
- **日志与数据路径**：
  - 数据与日志：`%LOCALAPPDATA%\zeroye\hyperdrop\`（主程序日志位于 `data\logs\daemon.log`，投屏插件日志位于 `data\logs\mirror.log`）
  - 配置文件：`%APPDATA%\zeroye\hyperdrop\config.json`
- **卸载与清理**：
  在设置中关闭「开机自启」与「右键菜单」，右键托盘退出软件即可（也可运行发布包内附带的 `一键卸载还原.bat`）。如需移除防火墙规则，可在 Windows 高级安全防火墙中删除 `HyperDrop-Inbound-TCP` 与 `HyperDrop-Inbound-UDP`。

---

## 致谢与免责声明

- 本项目为个人开源、非商业的独立协议兼容实现，与小米科技有限责任公司无任何隶属、授权或合作关系；不包含任何小米官方闭源二进制、DLL、驱动或官方商标资产。
- 底层协议与核心组件参考和改编自 MIT 开源项目 [ZeroFormStudio/HyperClix](https://github.com/ZeroFormStudio/HyperClix)、[Aurum807/mi-hyperconnect-lite](https://github.com/Aurum807/mi-hyperconnect-lite) 与 `skywind3000/kcp`（详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)），界面设计灵感参考 [nekodrop](https://github.com/zheznanohana/nekodrop) 与 [YuKongA/oplus-connect](https://github.com/YuKongA/oplus-connect)。

## License

[MIT](LICENSE)
