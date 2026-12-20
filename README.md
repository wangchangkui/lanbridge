<div align="center">

<img src="./docs/images/hero-banner.svg" alt="LanBridge Banner" width="100%" />

<br />

[![Release](https://img.shields.io/github/v/release/wangchangkui/lanbridge?style=flat-square&logo=github&label=Release&color=2563EB)](https://github.com/wangchangkui/lanbridge/releases/latest)
[![Build Status](https://img.shields.io/github/actions/workflow/status/wangchangkui/lanbridge/release.yml?style=flat-square&logo=githubactions&label=Release%20CI)](https://github.com/wangchangkui/lanbridge/actions)
[![Platforms](https://img.shields.io/badge/Platforms-Windows%20%7C%20macOS%20(M%2FIntel)%20%7C%20Linux%20(x64%2FARM64)-059669?style=flat-square)](https://github.com/wangchangkui/lanbridge/releases/latest)
[![Zero Cloud](https://img.shields.io/badge/Privacy-100%25%20Local%20LAN%20%C2%B7%20Zero%20Cloud-0F172A?style=flat-square)](#系统架构)
[![License](https://img.shields.io/badge/License-Apache_2.0-3B82F6?style=flat-square)](./LICENSE)

<p align="center">
  <b>跨平台剪贴板实时同步 · 60 FPS WebRTC 网页远程桌面操控 · 内置 <code>Ctrl+1</code> 截图标注 / 滚轮长截图 / 本地 OCR · GB 级大文件断点续传</b>
  <br />
  <sub>在一台主机启动轻量服务，<b>Mac / iPhone / iPad / Android / 其他电脑无需安装客户端</b>，浏览器扫码或通过 Tailscale 外网 P2P 直连即可高速互通与丝滑远控。</sub>
</p>

<p align="center">
  <a href="#安装包下载releases"><b>⬇ 下载安装包</b></a> &nbsp;·&nbsp;
  <a href="#界面与功能预览"><b>✨ 界面预览</b></a> &nbsp;·&nbsp;
  <a href="#核心能力矩阵"><b>🚀 核心特性</b></a> &nbsp;·&nbsp;
  <a href="#网页远程桌面与外网-tailscale-直连"><b>🖥️ 60FPS 远程桌面与外网直连</b></a> &nbsp;·&nbsp;
  <a href="#ctrl1-截图长截图与-ocr-指南"><b>✂️ Ctrl+1 截图与长截图/OCR</b></a> &nbsp;·&nbsp;
  <a href="#快速开始"><b>⚡ 快速开始</b></a>
</p>

</div>

---

## 界面与功能预览

### 1. 跨端响应式 Web 工作台（零客户端安装 · 扫码即连）
> 左栏实时同步近 **100 条**文字与高清截图流（支持 `Cmd+V` / `Ctrl+V` 反向写回宿主机剪贴板与 `25%–600%` 看图无级缩放），右栏支持拖拽或选文件进行 **GB 级大文件自适应分片断点续传**，上传完自动以原文件名落盘。

<p align="center">
  <img src="./docs/images/showcase-web.png" alt="LanBridge Web Workbench" width="100%" />
</p>

### 2. 极简桌面主控面板 & 渐进式偏好设置
> 采用双视图无干扰设计：主界面集成**服务运行总开关**（与运行状态实时联动，一键暂停/恢复服务而无需退出后台）、局域网与 Tailscale 外网地址、远控 PIN 码及接收目录快捷入口；「设置」面板支持**自定义监听端口免重启热切换**、远控开关、系统剪贴板监听、`Ctrl+1` 热键与开机静默自启，关闭窗口自动驻留系统托盘。

<p align="center">
  <img src="./docs/images/showcase-desktop.png" alt="LanBridge Desktop Launcher & Settings" width="100%" />
</p>

### 3. 内置 `Ctrl+1` 智能吸附截图与 2x 超采样抗锯齿标注工作台
> 支持多显示器（含负坐标扩展副屏）瞬时冻结捕获、DWM 无阴影窗口精准吸附、4 倍像素放大镜与 8 控制点选区微调；内置矩形/椭圆（无填充 / 半透高亮 / 实心）、矢量箭头、铅笔、递增序号 `①②③`、马赛克打码与文字标注。

<p align="center">
  <img src="./docs/images/showcase-screenshot.png" alt="LanBridge Ctrl+1 Screenshot & Annotation Studio" width="100%" />
</p>

### 4. 鼠标滚轮驱动长截图 & 本地双引擎高精度 OCR 文字识别
> 框定选区后一键开启**滚轮长截图**（以你自己的鼠标滚轮节奏为准，高频实时去重拼接、自动保留首尾固定栏且不拍入悬浮框）或 **OCR 文字识别**（提取文字可直接编辑、导出 TXT，或一键复制并同步至 Mac / 手机网页端）。

<p align="center">
  <img src="./docs/images/showcase-longshot-ocr.png" alt="LanBridge Scrolling Long Screenshot & Local OCR" width="100%" />
</p>

---

## 安装包下载（Releases）

前往 **[GitHub Releases](https://github.com/wangchangkui/lanbridge/releases/latest)** 下载对应系统与芯片架构的独立打包版本（无需安装配置 Python）：

| 操作系统 | 芯片架构 | 发布包文件名 | 说明 |
| :--- | :--- | :--- | :--- |
| **Windows 10 / 11** | `x86_64` (64 位) | `LanBridge-v1.10.0-win64.zip` | 单文件绿色免安装版，内置 **Rust 60 FPS WebRTC 远控内核**、系统托盘、`Ctrl+1` 截图标注、长截图与本地 OCR |
| **macOS (Apple Silicon)** | `arm64` (M1 / M2 / M3 / M4) | `LanBridge-v1.10.0-macos-arm64.dmg` | 原生 Apple Silicon `.dmg` 镜像，内置 **`ScreenCaptureKit` + `VideoToolbox` 硬件 60 FPS WebRTC 远控内核** |
| **macOS (Intel)** | `x86_64` | `LanBridge-v1.10.0-macos-x86_64.dmg` | 原生 Intel Mac `.dmg` 安装镜像，内置 **`ScreenCaptureKit` + `VideoToolbox` 硬件 60 FPS WebRTC 远控内核** |
| **Linux (桌面 / 服务器)** | `x86_64` (`amd64`) | `LanBridge-v1.10.0-linux-x86_64.tar.gz` | 独立单文件二进制，含桌面 GUI、`--cli` 无头模式与 `install-systemd.sh` |
| **Linux (ARM64)** | `arm64` (`aarch64`) | `LanBridge-v1.10.0-linux-arm64.tar.gz` | 原生适配树莓派 4/5、香橙派、ARM NAS、ARM 云服务器与虚拟机 |

---

## 核心能力矩阵

| 模块 | 关键技术与体验亮点 |
| :--- | :--- |
| **🖥️ 60 FPS WebRTC 网页远控** | 内置原生 **Rust `lanbridge-rtc` 硬件加速内核**（GPU `DXGI Desktop Duplication` + D3D11 `VideoProcessorBlt` 硬件色彩缩放 + Media Foundation 低延迟零 B 帧 `H.264` + 单端口 UDP WebRTC `:18788`），2K 屏单帧捕获+编码仅 **~3 ms**，稳定跑满 **60 FPS** 且带宽降低约 28 倍；深度适配 **iPad / iPhone**（虚拟触控板加速度指针、双指无级缩放与滚轮、中文软键盘直输、沉浸全屏与多显示器秒切），无人连接时 **0% CPU/GPU 占用**；若极端网络屏蔽 UDP 自动 4 秒无感回退至脏矩形 WebSocket 兼容流。 |
| **🌐 Tailscale 外网 P2P 直连** | 自动探测本机 Tailscale 虚拟组网状态并在桌面面板与网页扫码窗同步展示 `100.x.y.z:8787` 外网直连二维码（未安装时支持桌面面板一键引导安装）；去除国内阻塞的 Google STUN，使外网 5G / 异地 Wi-Fi 也能通过 WireGuard 端到端加密隧道直连 60 FPS 远控与传文件。 |
| **🔄 双向剪贴板同步** | **Windows**（原生监听 `Ctrl+C` 文字、截图、PixPin/Snipaste 延迟渲染、资源管理器单图文件）、**macOS**（`NSPasteboard` 监听 `Cmd+C` 文字与 PNG/TIFF）、**Linux**（自动适配 Wayland `wl-clipboard` 与 X11 `xclip`/`xsel`）；网页端粘贴自动防循环写回宿主机，SQLite 本地持久化近 **100 条**记录（置顶项永久保留）。 |
| **✂️ `Ctrl+1` 截图标注** | 系统级零 CPU 占用热键；DWM 真实窗口边界快速吸附 + 4x 放大镜色值取样；2x 超采样抗锯齿矢量绘制（矩形/椭圆三种填充、流线箭头、铅笔、自动递增序号、联动马赛克、描边文字）；双击或按 `Enter` **同时写入本机剪贴板并推送至局域网网页端**。 |
| **↕️ 滚轮实时长截图** | **完全跟随用户鼠标滚轮节奏**（不抢鼠标指针、不强制自动滚屏）；`70ms` 高频帧追踪 + 活动列自动隔离（无视左右静态侧边栏与滚动条干扰），智能识别并保留顶部固定导航与底部固定输入框（绝不重复拼接头尾）；采用 Win32 `WDA_EXCLUDEFROMCAPTURE` 使选区框与悬浮面板在系统截图中自动隐身。 |
| **🔍 本地双引擎 OCR** | 框选任意区域一键提取中英文文本，按视觉行基线自动还原多列排版；源码环境优先调用高精度 `RapidOCR`（PaddleOCR ONNX），单文件便携版自动无缝回退至 Windows 10/11 原生 `Windows.Media.Ocr` 零依赖引擎；支持弹窗内直接编辑、导出 `.txt` 与一键复制同步多端。 |
| **📦 大文件断点续传** | 桌面端 `1 MB × 3 并发`、移动端 `512 KB × 2 并发` 标准 `FormData` 分片流 + 服务端状态双保险核对（深度兼容 iOS Safari 大文件传输）；断网/刷新后重选同一文件自动跳过已传分片；上传完成**直接以原文件名存入本机接收目录**（免二次手动下载），支持 HTTP `Range (206)` 续传下载与多文件 `.zip` 打包下载。 |
| **🛡️ 纯离线 & 一键热更新** | **100% 纯局域网通信**：零云端中转、零外部 CDN 依赖（内置纯本地 SVG 二维码引擎）；SSE 实时推送 + 心跳看门狗断线自愈重连；内置**国内免翻墙在线更新引擎**（`jsDelivr` + GitHub 双通道检新、多镜像自动测速切线、强制官方 `SHA-256` 校验与 Windows / macOS / Linux 三端免删旧版原地覆盖重启）；原生托盘驻留与跨平台开机静默自启。 |

---

## 网页远程桌面与外网 Tailscale 直连

1. **PIN 码安全验证与随时开关**
   - 桌面主界面直观展示当前 **4 位远控 PIN 码**（支持一键随机刷新）；可在「设置」面板随时关闭「允许开启网页远程控制」或自定义 PIN，关闭或改密瞬间自动切断所有在连会话。
2. **iPad / iPhone 触屏人体工学操控**
   - **双指针模式**：支持 **「触控板」**（单指滑动驱动带速度曲线的虚拟光标，精准点按细小窗口按钮）与 **「直点」**（点哪即哪，长按触发右键）。
   - **多指手势与拇指底座**：双指上下滑动触发平滑鼠标滚轮，双指捏合支持 `100%–400%` 画面放大平移；底部配备 `≥44pt` 大尺寸拇指操控栏（`左键`、`右键`、`按住拖拽`、`滚轮 ▲/▼`、`中文直输抽屉` 与 `Win+D / Alt+Tab / 任务管理器 / 锁屏` 快捷指令条）。
3. **异地 / 5G 外网 P2P 直连**
   - 电脑与手机/iPad 登录同一 [Tailscale](https://tailscale.com/download) 账号后，LanBridge 主界面会自动亮起 **`外网直连 (P2P 已连通)`** 地址，异地 4G/5G 无需公网 IP 或云服务器中转即可直接打开网页远控与传大文件。
   - *提示：若 Windows 开启了代理工具的 TUN 虚拟网卡模式，请将 `tailscaled.exe` 与 `100.64.0.0/10` 加入代理直连白名单（Bypass），避免 P2P UDP 流量绕行海外代理。*

---

## `Ctrl+1` 截图、长截图与 OCR 指南

### 工具栏功能一览

| 工具 / 按钮 | 功能说明 | 支持属性 / 交互 |
| :--- | :--- | :--- |
| **`□ 矩形` / `○ 椭圆`** | 绘制方框或圆圈重点框选 | **无填充 / 半透填充 / 实心填充**、边框粗细、颜色 |
| **`↗ 箭头`** | 绘制流线型抗锯齿矢量指示箭头 | 箭头与线条大小联动、颜色 |
| **`✎ 铅笔`** | 自由平滑曲线手绘涂鸦标注 | 画笔粗细、颜色 |
| **`① 序号`** | 点击画面自动放置递增步骤标点（`1` → `2` → `3`...） | 标点尺寸、颜色 |
| **`▦ 马赛克`** | 涂抹式像素化打码，遮挡密码、Token 或隐私信息 | 画笔宽度与马赛克块粒度自动联动 |
| **`T 文字`** | 点击画面直接输入文字说明（自带高反差描边） | 字号大小、颜色 |
| **`↕ 长截图`** | 进入鼠标滚轮驱动的滚动长截图实时拼接模式 | 在选区内向下滚动滚轮实时预览，支持另存为或一键完成并同步 |
| **`OCR 识别`** | 提取当前框选区域内的文字并打开可编辑识别面板 | 支持在线修改文本、导出 `.txt`、一键复制全部并同步至网页端 |

### 快捷键对照表

| 快捷键 / 鼠标操作 | 作用 |
| :--- | :--- |
| **`Ctrl + 1`** | 全局唤起快捷截图（多显示器画面瞬时冻结） |
| **移动鼠标 + 左键单击** | 自动高亮吸附光标下的窗口并一键锁定选区 |
| **按住左键拖拽** | 自由框选截图区域（未标注前可拖动 **8 个控制点**微调大小或平移选区） |
| **鼠标滚轮上下滚动** | 标注模式下无级微调画笔粗细（`1px – 40px`）；长截图模式下驱动页面向下实时拼接 |
| **`Ctrl + Z` / `Ctrl + Y`** | 撤销上一步标注 / 重做标注 |
| **`Ctrl + S`** | 将当前截图直接另存为本地 `.png` / `.jpg` 文件 |
| **`Enter` 或 双击选区内部** | **完成截图**：立即写入系统剪贴板并同步到 LanBridge 局域网网页端 |
| **`Esc` 或 鼠标右键** | 未标注时右键返回重新吸附选区；已标注、长截图中或按 `Esc` 直接取消退出 |

---

## 系统架构

```mermaid
flowchart LR
    subgraph Host["宿主机 (Windows / macOS / Linux)"]
        direction TB
        RTC["Rust 60FPS WebRTC 内核 (lanbridge-rtc)\nDXGI GPU 捕获 · D3D11 NV12 · H.264 硬编 · UDP :18788"]
        HK["Ctrl+1 截图工作台\n窗口吸附 · 2x标注 · 滚轮长截图 · 本地OCR"]
        CW["系统剪贴板监听器\nWin32 / NSPasteboard / Wayland & X11"]
        FLASK["LanBridge 本地引擎 (:8787)\nFlask + SSE 实时总线 + PIN 鉴权 + WS 兼容流"]
        UM["分片断点续传管理器\n流式校验合并 · 原文件名直存本地目录"]
        DB[("SQLite WAL\n近100条剪贴板 + 置顶 + PIN 配置")]

        HK -->|截图 / 长截图 / OCR文本| CW
        HK -->|实时广播| FLASK
        CW <-->|双向防循环同步| FLASK
        FLASK <-->|SDP 鉴权握手| RTC
        FLASK <--> DB
        FLASK <--> UM
    end

    subgraph Clients["局域网 / Tailscale 外网任意设备 (零客户端安装)"]
        direction TB
        MAC["macOS Safari / Chrome\nCmd+V 同步剪贴板 · 60FPS 远程桌面"]
        IOS["iPhone / iPad Safari\n虚拟触控板远控 · 512KB 稳定分片传大文件"]
        AND["Android / 平板 / 其他电脑\n25%~600% 看图缩放 · Range 断点下载"]
    end

    FLASK <==>|"局域网 / Tailscale P2P\nHTTP + SSE (:8787)"| Clients
    RTC <==>|"60FPS H.264 视频流 + 双 DataChannel\n纯 P2P UDP (:18788)"| Clients
```

### AI 电脑操控的混合执行路径

每一步操作前，LanBridge 会检查前台应用、后台窗口、焦点和可定位的控件。明确指定单个已打开的应用时，可以直接切换到已有窗口。遇到多个同名窗口时，模型可以用本轮观察中的 `window_id` 选择窗口。系统拒绝切换时会报告失败，避免反复启动。Windows 通过 Win32 获取窗口及最小化状态，macOS 通过 NSWorkspace 识别运行中的应用，Linux 在可用的 X11 环境中复用 xdotool。权限或接口不可用时，部分信息可能缺失。

内置技能按任务组合，包括查找、网页、编辑和消息处理。模型可返回简短的 `plan` 检查点和 `expected` 预期变化，下一步会结合新截图、焦点和控件变化核对进度。程序会拦截反复点击同一区域的操作。如果模型响应期间前台窗口发生切换，会丢弃旧动作。消息任务会区分搜索与草稿，分开输入和提交。

### AI 操作权限

在手机「远程桌面 → AI」点盾牌按钮。新安装默认使用「逐次确认」，可以单独允许一次或取消任务。选择「全部允许」会立即放行当前待确认的操作，并让此后所有文字和语音任务跳过 LanBridge 的操作确认，包括发送和删除。所有连接到这台电脑的设备共用此设置，刷新、重连和重启后仍然有效。请只在可信设备上使用，并保护好远控 PIN。

点黄色「全部允许」切回「逐次确认」即可收回权限。需要立即中断任务时点「停止」。切换权限不会自动完成系统提权、网站登录、验证码等需要本人处理的步骤。

每次决策会发送当前选中显示器的完整画面，默认保留原图细节，最长边上限为 3840 像素。若模型明确拒绝图片大小或上下文长度，会用同一幅完整画面缩小重试。遇到小字，模型可通过 `inspect` 指定整屏坐标和问题，读取原图局部放大后的内容。放大结果只供参考，下一次操作仍按新截取的整屏定位。高清截图和额外识别可能增加耗时与模型费用。

程序在当前任务内保留操作记录，区分预期结果、窗口与控件变化、模型观察和失败原因。每一步会优先提供关键发现及最近进展。长任务中的记录可通过 `recall` 按起始步骤 `from_step` 或关键词 `keyword` 查回，每次最多 8 条。任务结束后不会把这些上下文带入下一项任务。模型的读数仍可能出错。

截图、应用名、前台控件的简短标签和任务上下文会发送给你选择的模型。截图和模型提取的内容可能包含私人信息。程序不会把任务记录和截图写入文件，也不会把输入框的值作为控件标签采集或把后台窗口标题发给模型。Playwright 在本机核对刚写入的文本是否一致。本机或局域网模型最多收到 16 个后台窗口的应用信息。其他模型默认只收到与目标有关的后台应用，明确要求查看后台时例外。模型能否进行推理由模型服务决定。

### 网页与桌面控件

在手机端「远程桌面 → AI」中点「打开 AI 浏览器」，在电脑上新开的窗口访问目标网站，再输入任务。首次使用需要在该窗口登录，之后沿用数据目录下的独立 `ai-browser` 资料。程序不会复制日常浏览器的登录信息。退出服务前请保存网页上的工作。

发布包包含 [Playwright](https://playwright.dev/python/docs/api/class-browsertype) 及驱动，复用本机 Edge、Chrome 或 Chromium，无需另装 Node.js 或下载浏览器包。面板会显示驱动、浏览器检测和连接状态。默认使用本地管道启动独立浏览器。已有调试会话可通过本机 `127.0.0.1:9222` 或环境变量 `LANBRIDGE_CDP_URL` 接入，请勿将调试端口暴露到网络。

程序先检查前台窗口和网页焦点。已连接的网页通过 Playwright 读取可见 DOM，支持表单、列表、表格、内嵌页面和开放的 Shadow DOM。Windows 普通窗口用 UI Automation。浏览器没有接入 Playwright 时，Windows 会优先查找网页文档区域，减少把地址栏当成站内搜索框的情况。macOS 原生窗口使用 Accessibility API，需要辅助功能授权。自绘界面、画布等没有可用控件时，模型仍可根据最新截图使用坐标。

控件编号和网页文档优先的思路参考 [Windows-MCP](https://github.com/CursorTouch/Windows-MCP)，无需运行单独的 MCP 服务。网页与 Windows 的控件带有本轮有效的 `ref`，同名控件可按 `scope` 区分所属行或分组。模型可用 `{"action":"find_control","keyword":"库存","offset":0}` 搜索当前可见控件，每次最多返回 40 项。用 `{"action":"click","ref":"p9-3","checked":true}` 选中指定复选框并核对结果。编号失效、匹配不唯一或点击结果不明时，程序会重新观察，不会按旧坐标补点。编号随观察刷新，示例编号不可复用。

坐标以选定显示器的完整截图为基准。模型截图等比缩放，手机视频分辨率不影响点击。电脑端「AI 远程操控模型设置 → 截图坐标」可为每个配置保存默认单位，支持自动、0–1000、像素和 0–1。模型指令中的 `coord_mode` 可以声明本次使用的单位。超出范围的点会被拦截。

普通 JSON 模型通过截图点击时，程序会用本步的 `aim` 或操作意图和局部放大图再做一次只读定位。默认使用 0–1000 且回复没标单位时，程序会同时核对相距较远的像素候选位置。复核不通过或目标区域已经变化时会取消本次点击。此过程会多一次模型请求，增加耗时和可能的调用费用。按控件编号操作、没有目标描述、焦点在密码框或使用 UI-TARS 原生协议时不会发起局部定位请求。

Windows 在截图点击前会移动鼠标并尝试读取物理光标位置。若实测位置与预计位置相差超过 2 像素，程序会取消点击。可在手机的「模型输出」里核对最初落点、局部复核结果和电脑执行记录。位置吻合只说明鼠标到达了指定像素，任务是否成功还需要核对下一步画面。

手机端进入「远程桌面 → AI」，底部「操作记录」和「模型输出」可以分别上下滑动，点左侧标题可同时收起。两栏用相同的步骤编号。点右侧任意一步可查看模型公开给出的观察、操作意图、预期结果、脱敏后的指令参数、电脑执行记录和下一步观察。坐标动作还会显示模型截图尺寸、坐标单位与预计桌面像素位置。预计位置不代表点击成功。点「跟随最新」可继续实时查看。

模型输出仅展示公开回复中已解析的操作信息，不含服务商的内部推理、原始响应或输入正文。控件标签和模型摘要仍可能包含可见的个人信息。记录只保存在电脑端内存中，手机刷新重新连接后可继续查看，启动新任务或重启服务会清空。旧版未记录的模型输出无法补回。

任务默认持续到模型明确报告完成或失败。旧配置中的默认 15 步限制会自动取消。可随时点「停止」接管。画面基本不变且模型连续重复同一操作、等待确认超时，或达到 200 步保护上限时，任务会标记为「已停止」。请在执行重要操作时核对屏幕和确认提示。

---

## 快速开始

### 方式一：Windows 免安装版（开箱即用）
1. 下载 [`LanBridge-v1.10.0-win64.zip`](https://github.com/wangchangkui/lanbridge/releases/latest) 并解压。
2. 双击 `LanBridge.exe` 启动，主面板即显示局域网访问地址（如 `http://192.168.x.x:8787`）、外网 Tailscale 地址与远控 PIN 码；在 Mac / iPad / 手机浏览器打开即可同步剪贴板、传大文件或开启 **60 FPS WebRTC 远程桌面**；随时按下 **`Ctrl+1`** 即可截图标注、滚轮长截图或 OCR 识字。
3. 如局域网内其他设备首次无法连入，右键压缩包内的 `放行防火墙8787端口` 脚本选择「以管理员身份运行」即可一键放行 `TCP 8787` 与 `UDP 18788`。

### 方式二：macOS 安装镜像（Apple Silicon `arm64` / Intel `x86_64`）
1. 根据芯片架构下载 [`LanBridge-v1.10.0-macos-arm64.dmg`](https://github.com/wangchangkui/lanbridge/releases/latest)（M1–M4）或 [`LanBridge-v1.10.0-macos-x86_64.dmg`](https://github.com/wangchangkui/lanbridge/releases/latest)（Intel）。
2. 双击挂载后将 `LanBridge.app` 拖入 `Applications`（应用程序）文件夹。
3. **首次打开放行提示**：因开源项目未使用苹果付费商业公证证书，首次启动如提示“无法验证开发者 / 已损坏”，在终端执行一行命令即可永久放行：
   ```bash
   xattr -cr /Applications/LanBridge.app
   ```

### 方式三：Linux 独立二进制（`x86_64` / `ARM64`）
1. 下载对应架构压缩包并解压运行：
   ```bash
   tar -xzf LanBridge-v1.10.0-linux-x86_64.tar.gz   # 树莓派 / ARM 服务器请使用 linux-arm64
   cd LanBridge
   chmod +x ./LanBridge
   ./LanBridge --cli          # 无桌面服务器 / SSH 终端模式
   # 或 ./LanBridge           # Linux 桌面环境自动弹出图形控制面板
   ```
2. （可选）Linux 桌面环境安装系统剪贴板工具即可开启本机 `Ctrl+C` 自动双向同步：
   * Wayland：`sudo apt install wl-clipboard`
   * X11：`sudo apt install xclip`
3. （可选）一键安装 `systemd` 用户级开机自启服务：
   ```bash
   bash ./install-systemd.sh
   ```

### 方式四：Docker 容器部署（NAS / 家用服务器）
```bash
docker build -t lanbridge .
docker run -d --name lanbridge --restart unless-stopped \
  -p 8787:8787 \
  -v $(pwd)/lanbridge-data:/data \
  lanbridge
```

### 方式五：从源码运行（Python 3.10+）
```bash
git clone https://github.com/wangchangkui/lanbridge.git
cd lanbridge
pip install -r requirements.txt

# （可选，推荐 Windows 源码运行安装以获得最高精度离线 OCR 与 OpenCV 极速长截图匹配）
pip install rapidocr-onnxruntime opencv-python-headless

# 启动桌面控制面板（含托盘与 Ctrl+1 全局热键）
pythonw launcher.py   # macOS / Linux 可用 python launcher.py

# 或启动纯命令行模式
python launcher.py --cli --port 8787
```

---

## 本地构建多平台 Release

```bash
pip install -r requirements-build.txt
python build_release.py --version v1.10.0
```

* **Windows** 产出：`release/LanBridge-v1.10.0-win64.zip`（自动编译并内嵌 `rust-rtc` 60 FPS WebRTC 引擎）
* **macOS** 产出：`release/LanBridge-v1.10.0-macos-arm64.dmg` / `release/LanBridge-v1.10.0-macos-x86_64.dmg`
* **Linux** 产出：`release/LanBridge-v1.10.0-linux-x86_64.tar.gz` / `release/LanBridge-v1.10.0-linux-arm64.tar.gz`
* 向 GitHub 推送 `v*` 标签（如 `git push origin v1.10.0`）时，GitHub Actions（[`.github/workflows/release.yml`](./.github/workflows/release.yml)）将自动并行构建 **五大平台安装包 + `SHA256SUMS.txt`** 并执行实跑冒烟测试后发布至 GitHub Releases。

---

## 项目目录结构

```text
lanbridge/
├── launcher.py            # 极简双视图桌面控制面板、在线更新弹窗、Tailscale 引导、PIN 与热键入口
├── updater.py             # 国内免翻墙双通道查更新、多镜像测速下载、SHA-256 校验与三端原地覆盖更新引擎
├── version.py             # 全局版本号标识（构建 Release 时自动对齐 Git 标签）
├── remote_control.py      # 远程桌面 PIN/HMAC 鉴权、Rust WebRTC 守护桥接与跨平台脏矩形兼容流
├── control_tree.py        # 控件编号、查找与分组校验
├── playwright_bridge.py   # Playwright 网页观察与操作
├── ui_automation.py       # 浏览器 DOM / Windows UIA / macOS Accessibility 混合语义执行器
├── tests/                 # Computer Use 混合执行器基础测试
├── rust-rtc/              # 原生 Rust 60 FPS WebRTC 内核 (DXGI + D3D11 NV12 + MF H.264 + UDP Mux)
├── screenshot_tool.py     # Ctrl+1 全局热键、多屏捕获、DWM 窗口吸附与 2x 抗锯齿标注工作台
├── long_screenshot.py     # 鼠标滚轮驱动高频长截图去重拼接引擎与隐身悬浮预览面板
├── ocr_tool.py            # 本地双引擎 OCR 文字识别（RapidOCR + WinRT 零依赖回退）与结果弹窗
├── tray.py                # Windows 原生系统托盘图标与右键菜单
├── app.py                 # Flask Web 服务、SSE 实时推送、WebRTC 信令与 HTTP Range 下载 API
├── clipboard_watcher.py   # Windows / macOS / Linux 跨平台剪贴板监听与防循环写回
├── upload_manager.py      # 自适应分片断点续传、流式合并与原文件名自动落盘引擎
├── db.py                  # SQLite WAL 持久化（剪贴板近 100 条、置顶保留、文件与远控 PIN 配置）
├── net_utils.py           # 跨平台物理网卡 IPv4 智能排序与 Tailscale P2P 网状网络状态探测
├── paths.py               # 源码模式与 PyInstaller 打包模式跨平台目录隔离
├── templates/index.html   # 响应式双栏工作台与暗色沉浸式远程桌面舞台
├── static/                # 样式系统、60FPS WebRTC 触控远控客户端、本地二维码与分片上传脚本
├── docs/images/           # README 矢量横幅与高清界面展示图集
├── build_release.py       # Windows (.zip) / macOS (.dmg) / Linux (.tar.gz) 自动化构建脚本
├── Dockerfile             # 容器化部署镜像构建文件
└── .github/workflows/     # GitHub Actions 五平台并行构建、冒烟测试与自动发版工作流
```

---

## 开源协议

本项目基于 [Apache License 2.0](./LICENSE) 协议开源，欢迎 Star ⭐、Fork 与提交 PR。
