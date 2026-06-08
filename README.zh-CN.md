<div align="center">

# Ferry 🦀⛴️

**面向「你自己的设备」的本地优先工具箱：局域网内共享剪贴板 / 文件 / 文件夹，内置现代 SSH 终端，以及远程桌面（看屏 + 控制）——不上云、无账号、端到端加密。**

[![status](https://img.shields.io/badge/status-alpha-orange.svg)](#项目状态)
[![platform](https://img.shields.io/badge/platform-Windows-blue.svg)](#环境要求)
[![rust](https://img.shields.io/badge/Rust-edition%202024-orange.svg)](https://www.rust-lang.org)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#许可)

[功能](#功能) · [安装](#安装) · [使用](#使用) · [配置](#配置) · [架构](#架构) · [安全](#安全)

📖 **[English README](README.md)**

</div>

---

Ferry 起初是一个局域网点对点共享工具（这边复制、那边粘贴；一键传文件；文件夹保持同步），如今长成了一个小型**桌面运维驾驶舱**：它还内置了 **现代块式 SSH 终端** 和 **局域网远程桌面**（看屏 + 完整控制）。所有点对点流量都用共享配对码端到端加密，新设备必须经审批才能连接，且默认不接触云端——唯一的例外是**可选**的 AI 助手，它只与你自己配置的服务商通信。

> **项目状态：** Alpha，Windows 优先。能干净编译、核心逻辑有单元测试，但尚未在真机上充分打磨。请在你掌控的设备之间使用。详见[项目状态](#项目状态)。

<!-- 截图放在 docs/screenshot.png 后取消注释：
![Ferry GUI](docs/screenshot.png)
-->

## 功能

### 🔗 局域网共享
- **零配置发现** —— 通过 mDNS 找到其它 Ferry 设备，组成 P2P 网状并自动重连，无中心服务器。
- **端到端加密** —— 配对码经 BLAKE3 KDF 派生密钥，每条消息用 XChaCha20‑Poly1305 封装（每条随机 nonce）。
- **设备信任（TOFU）** —— 未知设备首次连接需审批；信任过的设备会被记住。
- **剪贴板同步** —— 文本与图片双向同步，带**历史记录**与一键重新复制。
- **文件传输** —— 向对端发送，实时进度、断线**续传**、可取消、BLAKE3 完整性校验；分块在有收益时做 **DEFLATE 压缩**。
- **文件夹同步** —— 监视文件夹并传播 新增 / 修改 / 删除（删除进**回收站**），支持冲突另存、忽略规则、连接时全量对账。改动的文件以 **rsync 式增量**传输——只有真正变化的字节才上网。
- **Windows 便利** —— 资源管理器右键**「用 Ferry 发送」**，以及实验性的 *这边复制文件 → 那边 `Ctrl+V` 粘贴*（剪贴板延迟渲染）。

### 💻 SSH 终端（现代块式）
- **保存会话**（TOML）、多标签、分屏，以及本地 shell（PowerShell / CMD / WSL）。
- **认证**：密码、密钥、键盘交互（**2FA**）。保存的密码 / 密钥口令**用 Windows DPAPI 加密落盘**——绝不明文。
- **主机密钥校验（TOFU）**（`known_hosts`）、**断线重连**、**会话录制**到日志文件。
- **SFTP 浏览器**（左侧标签）：列目录 / 上传 / 下载 / 新建 / 重命名 / 删除、拖拽上传、进度条、跟随终端目录。
- **隧道**：本地 `-L`、远程 `-R`、动态 `-D`（SOCKS）、**跳板机 ProxyJump**、**X11 转发**。
- 从 `~/.ssh/config` 和 **PuTTY** **导入**已有会话。
- **命令块**（基于 OSC 133 shell 集成）：每条命令 + 输出成为一张卡片，可重跑、复制、收藏、折叠。
- **内联图片**（sixel）直接在回滚区渲染。
- **规格驱动补全**，带描述（git / docker / kubectl / cargo / npm / …）、模糊匹配、历史、远端 `$PATH`，以及实时动态补全（路径 / 分支 / 容器 / 服务单元）。
- **AI 助手**（*可选，多服务商*）—— Anthropic 及任意 OpenAI 兼容服务商；密钥经 DPAPI 存储。自然语言 → 命令、解释上一条输出、**代理模式**（执行 → 读输出 → 迭代），以及**主动建议下一条命令（Active AI）**。
- **安全护栏**：**危险命令二次确认**（rm ‑rf、mkfs、fork 炸弹、`git push --force`、读取 `/etc/shadow` / 私钥 …）覆盖**所有**执行路径；发送给 AI 前**自动脱敏**；检测到 `sudo` / 口令提示时切换为**掩码输入**（不回显、不入历史）。
- **主题**、**命令面板**（Ctrl+Shift+P）、终端内搜索、片段 / 工作流、字号缩放、广播到所有标签。

### 🖥️ 远程桌面（局域网屏幕共享）
- **看屏 + 完整控制**对端：绝对鼠标、滚轮、键盘，以及 Unicode / 中文输入注入。
- **编码**：经 Windows Media Foundation 的 **H.264**（对动态画面友好），自动回退到 **JPEG 分块**（批量、256px 逐块差分、纯色块捷径）。
- **多显示器**选择、**画质预设**（低 / 中 / 高）以及 fps / 画质 / 清晰度细调。
- **空闲零开销抓帧**：DXGI 桌面复制（屏幕不变时几乎不耗 CPU），GDI 回退。
- 控制**仅在对端正在共享屏幕时**生效——绝不静默注入输入。

### 🖱️ 跨设备鼠标 / 键盘（KVM，实验性）
- 软件 **KVM**（Synergy 风格）：鼠标顶到屏幕边缘即「越界」控制另一台 PC、键盘随行；移动本机鼠标即可夺回控制权。对等模型，两端都能主动接管。含跨屏文件拖拽。

### 通用
- **两个前端** —— 轻量**系统托盘**版与**图形界面**版（egui）。
- **文件日志** —— 磁盘上的滚动日志，方便排障。

## 环境要求

- **Windows 10/11**（主要目标；代码使用跨平台 crate，但仅在 Windows 上测试，且远程桌面 / KVM 使用 Win32 API）。
- **Rust 1.85+**（edition 2024），**MSVC** 工具链。

## 安装

从源码构建：

```powershell
git clone https://github.com/<you>/ferry.git
cd ferry
cargo build --release
```

产物在 `target/release/`：

| 可执行文件      | 说明                    |
|-----------------|-------------------------|
| `ferry-gui.exe` | 图形界面（推荐）         |
| `ferry.exe`     | 后台系统托盘版          |

或开发时直接运行：

```powershell
cargo run -p ferry-gui     # 图形界面
cargo run -p ferry         # 纯托盘版
```

> 同一台机器只跑**其中一个**——它们共用同一引擎，否则会抢网络端口。SSH 终端与远程桌面界面在图形界面版里。

## 使用

### 快速上手（两台机器）

1. 让两台电脑接入**同一局域网**，各自运行 Ferry。
2. **首次**相遇时，各方会弹出**「信任此设备？」**——点**信任**。（可能还需在 Windows 防火墙放行 Ferry。）
3. 确保两端使用**相同的配对码**（默认 `ferry`，可在**设置**里修改）。
4. 在 A 复制文本 / 图片 → 在 B 粘贴；在**发送文件**里发文件。完成。

> 两端必须运行**同一 Ferry 版本**——线协议带版本号，版本不一致会拒绝连接。

### 剪贴板与文件
复制文本或图片会自动同步给信任的对端；**剪贴板**页保留历史并支持一键重新复制。**发送文件**选取文件并发送，带进度与取消；收到的文件有**「在文件夹中显示」**操作。也可在资源管理器**右键 →「用 Ferry 发送」**。

### 文件夹同步
设置一个**同步文件夹**（设置 / `sync_dir`）。Ferry 会与对端保持同步：新增 / 改动文件传播（改动走**增量**），删除进对方的**回收站**，同时编辑会以 `name.冲突-<设备>.ext` 保留。忽略规则写在 `sync_excludes`。

### SSH 终端
打开 **SSH 终端** 页。新建会话（主机 / 用户 / 认证）后连接，或从 `~/.ssh/config` / PuTTY 导入。左侧面板在**会话**与**文件（SFTP）**标签间切换。每个标签可在经典**终端**视图与**块视图**（命令块）之间切换。在块输入栏以 `?…`（或 `？…`）开头即可让 AI 生成命令；在 ✨AI 面板里配置服务商 / 密钥，并切换 **Active AI** / **脱敏**。危险命令会弹确认；检测到 `sudo` 口令会自动切换为掩码输入框。

### 远程桌面
打开 **远程桌面** 页，选一个已连接的对端，点 **▶ 查看**。即可实时看到它的屏幕；点击画面即可接管控制（鼠标 + 键盘）。可选显示器、选 **低/中/高** 预设（或细调 fps / 画质 / 清晰度）、切换 **H.264**。对端始终保有对自己机器的完整控制，且只有在它共享屏幕时才会注入输入。

### 跨设备鼠标 / 键盘（KVM，实验性）
*仅 Windows。* 在**设置**里于**两台**机器都勾选 **启用 KVM**，并把每台的**对端边缘**设为另一台 PC 所在的方向。鼠标顶到该边缘即越界（键盘随行）；在闲置机上移动本机鼠标即可夺回控制。v1 限制：单显示器、同 DPI 最佳，无法驱动 UAC / 安全桌面或独占全屏游戏。

### 配对码
配对码是让设备彼此可见的共享密钥。可在图形界面（**设置**）或托盘（**更改配对码…**）修改；两端必须一致。

## 配置

首次运行会生成 `config.toml`（可在图形界面 / 托盘里打开）。常用项：

```toml
device_name = "我的电脑"        # 向对端显示的名称（默认主机名）
room         = "ferry"         # 配对码：仅相同配对码的设备互联
port         = 45321           # TCP 端口（控制通道用 port + 1）
clipboard_poll_ms = 400        # 剪贴板轮询间隔
download_dir = 'C:\Users\me\Downloads\Ferry'

# sync_dir     = 'C:\Users\me\Documents\FerrySync'   # 启用文件夹同步
# sync_excludes = ["node_modules", ".git", ".tmp"]   # 忽略（子串匹配）
# history_limit = 50                                  # 剪贴板历史条数
# trusted = [...]   # 已审批设备，自动写入——一般不用手改

# kvm_enabled = false      # 跨机共享鼠标键盘（Windows，实验性）
# kvm_edge     = "Right"   # 对端 PC 在哪个屏幕边缘：Left / Right / Top / Bottom
```

SSH 会话、片段、AI 偏好与主机密钥单独保存在应用配置目录下（SSH 密码 / 口令与 AI 密钥经 DPAPI 加密）。日志写入本地 AppData 下的滚动文件（`…\ferry\ferry\logs\`），可从**设置 → 打开日志**进入。

## 架构

基于 mDNS 发现的 P2P 网状——无中心服务器；任意设备掉线都不影响其余。一个异步引擎（`ferry-core`）同时驱动两个前端。

```
设备 A ──┐     ① 发现   —— mDNS 广播 / 浏览，自动组网
设备 B ──┼── 加密 TCP    ② 会话   —— 相同配对码 = 同一「房间」，信任设备
设备 C ──┘                ③ 通道   —— 控制（小消息）+ 批量（文件 / 屏幕分块 / H.264）
```

- **传输层** —— 每条消息：`postcard`（紧凑二进制）→ **XChaCha20‑Poly1305** 封装 → 长度前缀。线协议带版本号，两端须一致。
- **引擎**（`ferry-core/src/engine/`）—— 命令 / 事件核心（`EngineCommand` / `EngineEvent`）+ 每对端句柄；拆分为 `dispatch`（消息循环）、`recv`、`sync`、`drag`、`media`（屏幕抓取 + H.264 解码）。
- **远程桌面** —— DXGI / GDI 在独立线程抓帧；分块差分 + JPEG，或 Media Foundation H.264；观看端解码并合成。
- **SSH** —— `russh`（ring 后端）+ `russh-sftp`；终端由 `vt100` 解析器渲染；图形终端是一棵 `terminal/` 模块树（sessions、sftp、ai_agent、命令块、补全规格、safety …）。

```
ferry/
├─ crates/
│  ├─ ferry-core/   # 协议 · 发现 · 传输 · 加密 · 剪贴板 · 引擎 · 屏幕 · ssh · kvm · 增量
│  ├─ ferry/        # 系统托盘二进制
│  └─ ferry-gui/    # egui 桌面二进制（局域网页面 + SSH 终端 + 远程桌面）
└─ Cargo.toml       # workspace
```

## 安全

- 设备凭共享**配对码**加入一个**房间**，经 **BLAKE3 KDF** 派生 32 字节密钥；所有局域网流量用 **XChaCha20‑Poly1305** 封装。
- 未知设备**经审批弹窗放行**（TOFU），信任后记住。
- 文件传输用 **BLAKE3** 端到端校验完整性。
- **SSH**：主机密钥固定（`known_hosts`，TOFU）；保存的密码 / 口令与 AI 密钥用 **Windows DPAPI** 加密，绝不明文。
- **远程桌面的输入注入**以对端正在共享屏幕为前提。
- **终端护栏**：危险命令需确认、发给 AI 前脱敏、口令提示掩码（不回显、不入历史）。
- **只有 AI 会离开你的网络**，且仅在你启用时——它在脱敏后调用你配置的服务商。

**已知限制：** 房间密钥直接由口令派生，弱配对码可被从抓取的密文暴力破解——计划引入 PAKE（如 SPAKE2）。多个 Windows 集成尚属实验性。请按 Alpha 软件对待。

## 项目状态

功能优先开发，目前处于 **Alpha** 阶段：

- ✅ 能干净编译；核心加密 / 协议 / 路径安全 / 增量 / 补全 / 安全逻辑有单元测试。
- ⚠️ 端到端行为（网络、剪贴板、同步、SSH、远程桌面、资源管理器集成）在真机上仅经轻度测试。
- 🪟 暂仅 Windows。

### 路线图

- [x] 剪贴板（文本 + 图片）同步 + 历史
- [x] 文件传输：续传、取消、进度、背压、分块压缩
- [x] 文件夹同步：删除传播、冲突另存、忽略规则、初始对账、**rsync 式增量**
- [x] 设备信任 / 审批；托盘 + 图形界面；文件日志；资源管理器「用 Ferry 发送」
- [x] **SSH 终端**：会话、SFTP、隧道、ProxyJump、X11、命令块、AI、补全、安全护栏
- [x] **远程桌面**：看屏 + 控制、多显示器、JPEG 分块 + **H.264**、DXGI 空闲零开销抓帧
- [x] 跨设备鼠标 / 键盘 —— 软件 KVM（实验性）
- [ ] 手动按 IP 添加对端（用于 mDNS 受限的网络）
- [ ] 分类型同步开关 + 暂停 / 免打扰
- [ ] 更强配对（PAKE）+ 二维码配对
- [ ] 远程桌面自适应码率；会话内文件传输
- [ ] 安装包、应用图标、开机自启、自动更新
- [ ] macOS / Linux / 移动端

## 贡献

欢迎提 Issue 与 PR：

```powershell
cargo build --workspace
cargo test -p ferry-core      # 以及：cargo test -p ferry-gui
cargo clippy --workspace
```

请保持改动聚焦，提交前跑一遍 `cargo fmt`。

## 许可

二选一：

- MIT License（[LICENSE-MIT](LICENSE-MIT)）
- Apache License, Version 2.0（[LICENSE-APACHE](LICENSE-APACHE)）

由你选择。除非另有声明，你有意提交并纳入本作品的任何贡献，均按上述双许可授权，无附加条款。

## 致谢

构建于 [tokio](https://tokio.rs)、[egui / eframe](https://github.com/emilk/egui)、[russh](https://github.com/Eugeny/russh) + [russh‑sftp](https://github.com/AspectUnk/russh-sftp)、[vt100](https://github.com/doy/vt100-rust)、[arboard](https://github.com/1Password/arboard)、[mdns‑sd](https://github.com/keepsimple1/mdns-sd)、[chacha20poly1305](https://github.com/RustCrypto/AEADs) + [blake3](https://github.com/BLAKE3-team/BLAKE3)、[image](https://github.com/image-rs/image)、[notify](https://github.com/notify-rs/notify)、[windows‑rs](https://github.com/microsoft/windows-rs) 等优秀 crate 之上。
