# LanBridge

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](./LICENSE)
[![Release](https://img.shields.io/github/v/release/wangchangkui/lanbridge?color=2563EB)](https://github.com/wangchangkui/lanbridge/releases)
[![Platforms](https://img.shields.io/badge/Platforms-Windows_%7C_macOS_(M%2FIntel)_%7C_Linux_(x64%2FARM64)-059669)](https://github.com/wangchangkui/lanbridge/releases)

轻量级、纯本地局域网运行的 **Windows / macOS / Linux ↔ 移动端跨端剪贴板同步、内置 `Ctrl+1` 截图贴图与大文件断点续传工作台**。

在任意一台电脑或服务器上启动轻量服务端，**其他设备无需安装客户端**，打开浏览器输入局域网地址（或扫码）即可实时共享剪贴板（文字 + 截图）并高速互传 GB 级大文件。

---

## 安装包下载（Releases）

前往 **[GitHub Releases](https://github.com/wangchangkui/lanbridge/releases/latest)** 下载对应系统与芯片架构的免安装/安装包（无需配置 Python 环境）：

| 操作系统 | 芯片架构 | 发布包文件名 | 说明 |
| :--- | :--- | :--- | :--- |
| **Windows 10 / 11** | `x86_64` (64 位) | `LanBridge-vX.Y.Z-win64.zip` | 单文件绿色免安装版，含托盘、面板与 `Ctrl+1` 截图标注 |
| **macOS (Apple Silicon)** | `arm64` (M1 / M2 / M3 / M4) | `LanBridge-vX.Y.Z-macos-arm64.dmg` | 原生 Apple Silicon `.dmg` 镜像，拖入 `Applications` 即可 |
| **macOS (Intel)** | `x86_64` | `LanBridge-vX.Y.Z-macos-x86_64.dmg` | 原生 Intel Mac `.dmg` 镜像 |
| **Linux (PC / 服务器)** | `x86_64` (`amd64`) | `LanBridge-vX.Y.Z-linux-x86_64.tar.gz` | 独立二进制可执行文件，含 `install-systemd.sh` 自启脚本 |
| **Linux (ARM64)** | `arm64` (`aarch64`) | `LanBridge-vX.Y.Z-linux-arm64.tar.gz` | 适用于树莓派 4/5、香橙派、ARM NAS、ARM 云服务器与虚拟机 |

---

## 核心特性

### 1. 双向剪贴板实时同步（保留近 100 条）
* **Windows / macOS / Linux 全平台自动监听**：
  * **Windows**：原生监听 `Ctrl+C`，支持纯文本、截图（内置 `Ctrl+1`、PixPin、Snipaste、`Win+Shift+S`、微信/QQ、Chrome 复制图片）及资源管理器单张图片文件复制。
  * **macOS**：基于原生 `NSPasteboard.changeCount()`（及 `pbpaste` 回退）监听 `Cmd+C`，支持文字与 PNG/TIFF 截图双向同步。
  * **Linux 桌面**：自动识别 **Wayland**（`wl-clipboard`）与 **X11**（`xclip` / `xsel`），支持文字与 PNG 截图双向同步；无桌面服务器/Docker 自动降级为纯网页剪贴板同步模式。
* **网页端反向粘贴**：在任意设备浏览器中直接 `Cmd+V` / `Ctrl+V` 粘贴文字或截图即可发送，开启自动写回后自动写入宿主机系统剪贴板（内置防循环去重）。
* **历史管理与看图缩放器**：
  * SQLite 本地持久化保留最新 **100 条**未置顶记录（置顶内容长期保留）。
  * 支持实时搜索、按来源筛选、纯 HTTP 局域网一键复制。
  * 内置大图查看器：支持鼠标滚轮无级缩放（`25%–600%`）、`1:1` 原图像素查看、双击放大/还原、放大后拖拽平移及移动端双指捏合缩放。

### 2. 内置 `Ctrl+1` 快捷截图与标注工作台（Windows）
* **全局热键即按即截**：后台零 CPU 监听系统级 `Ctrl+1`（完美兼容多显示器及负坐标扩展副屏），也可在桌面面板一键触发或开关热键。
* **智能窗口快速吸附 + 像素放大镜**：基于 DWM 真实边界（自动剔除 Windows 10/11 窗口透明阴影）悬停高亮吸附窗口，单击秒选窗口，拖拽自由框选；框选时显示 **4 倍像素放大镜**、坐标与 `#RRGGBB` 色值，锁定后支持 **8 控制点**微调选区。
* **全套 2x 超采样抗锯齿标注工具**：支持矩形/椭圆（无填充、半透明高亮填充、实心填充）、铅笔、矢量箭头、自动递增顺序序号（`①` `②` `③`）、马赛克打码与文字标注。
* **一键双端落盘**：按 `Enter` 或双击选区完成截图后，**立即写入 Windows 系统剪贴板（可直接 `Ctrl+V` 粘贴），同时自动实时同步至 LanBridge 网页端（Mac / iPhone 秒收标注图）**。

### 3. 局域网大文件分片断点续传
* **自适应智能分片**：桌面端 `1 MB × 3 并发`、移动端 `512 KB × 2 并发` 标准 `FormData` 流式上传 + 服务端落盘双保险核对，针对 iOS Safari 与局域网 Wi-Fi 深度优化。
* **真断点续传**：纯前端轻量文件指纹校验（兼容纯 HTTP 局域网环境），支持随时暂停/继续；断网、关闭或刷新页面后重新选择同一文件自动跳过已传分片接着传。
* **自动存入接收目录（免二次下载）**：上传完成后自动以**原始文件名**直接存入本机接收目录（默认 `Downloads/LanBridge`，同名文件自动追加 `(1)` 防覆盖，支持跨磁盘分区），桌面控制面板支持随时**更改目录**与**一键打开目录**。
* **下载断点续传 & 批量打包**：支持 HTTP `Range` (`206 Partial Content`) 断点续传下载，以及多选文件一键打包为 `.zip` 下载。

### 4. 极简离线体验与桌面控制
* **100% 离线纯局域网**：零外部 CDN 依赖（内置纯本地 SVG 二维码生成器），无需账号、不经云端。
* **原生系统托盘 & 开机静默自启**：Windows 关闭控制窗口自动隐藏到右下角系统托盘持续运行（右键托盘「打开 / 退出」），支持开机静默驻留托盘（`--silent`）；macOS 支持 `LaunchAgents` 自启与 Dock 唤出；Linux 支持 XDG 自启、`systemd` 服务与 Docker。
* **断线主动重连**：SSE 心跳看门狗 + 服务重启/休眠唤醒自动重连与全量数据补齐，无需手动刷新网页。

---

## 快捷截图与标注使用指南（`Ctrl+1`）

### 标注工具一览

| 工具 | 功能说明 | 支持属性 |
| :--- | :--- | :--- |
| **`□ 矩形` / `○ 椭圆`** | 绘制方框或圆圈重点框选 | **无填充 / 半透填充 / 实心填充**、边框粗细、颜色 |
| **`↗ 箭头`** | 绘制流线型矢量指示箭头 | 箭头与线条大小、颜色 |
| **`✎ 铅笔`** | 自由曲线手绘涂鸦标注 | 画笔粗细、颜色 |
| **`① 序号`** | 点击画面自动放置递增步骤标点（`1` → `2` → `3`...） | 标点尺寸、颜色 |
| **`▦ 马赛克`** | 涂抹式像素化打码，遮挡敏感文字或信息 | 画笔宽度与马赛克块粒度联动 |
| **`T 文字`** | 点击画面直接输入文字说明（自带反差描边） | 字号大小、颜色 |

### 截图快捷键对照表

| 快捷键 / 鼠标操作 | 作用 |
| :--- | :--- |
| **`Ctrl + 1`** | 全局唤起截图（多屏画面瞬时冻结） |
| **移动鼠标 + 左键单击** | 自动吸附光标下的窗口并一键锁定选区 |
| **按住左键拖拽** | 自由框选截图区域（未开始标注前可拖动 8 个控制点微调大小或平移选区） |
| **鼠标滚轮上下滚动** | 选中任意标注工具时，在 `1px – 40px` 之间无级微调粗细/大小 |
| **`Ctrl + Z` / `Ctrl + Y`** | 撤销上一步标注 / 重做标注 |
| **`Ctrl + S`** | 将当前标注好的截图另存为本地 `.png` / `.jpg` 文件 |
| **`Enter` 或 双击选区内部** | **完成截图**：自动复制到系统剪贴板并同步到 LanBridge 网页端 |
| **`Esc` 或 鼠标右键** | 未标注时右键返回重新选区；已标注或按 `Esc` 直接退出截图 |

---

## 快速开始

### 方式一：Windows 免安装版（推荐）
1. 下载 [`LanBridge-vX.Y.Z-win64.zip`](https://github.com/wangchangkui/lanbridge/releases/latest) 并解压。
2. 双击 `LanBridge.exe` 启动，面板会显示局域网访问地址（例如 `http://192.168.x.x:8787`），在其他设备浏览器输入该地址即可互传剪贴板与文件；随时按 `Ctrl+1` 即可截图并同步。
3. 如同一局域网下的其他设备首次无法访问，请右键压缩包内的 `放行防火墙8787端口` 脚本选择「以管理员身份运行」。

### 方式二：macOS 安装镜像（M 系列 `arm64` / Intel `x86_64`）
1. 根据芯片下载 [`LanBridge-vX.Y.Z-macos-arm64.dmg`](https://github.com/wangchangkui/lanbridge/releases/latest)（M1–M4）或 [`LanBridge-vX.Y.Z-macos-x86_64.dmg`](https://github.com/wangchangkui/lanbridge/releases/latest)（Intel）。
2. 双击挂载后将 `LanBridge.app` 拖入右侧 `Applications`（应用程序）文件夹。
3. **首次打开放行说明**：由于开源项目未购买苹果商业公证证书，首次打开如提示“无法验证开发者 / 已损坏”，在终端执行一行命令即可永久放行：
   ```bash
   xattr -cr /Applications/LanBridge.app
   ```

### 方式三：Linux 免安装版（`x86_64` / `ARM64`）
1. 根据架构下载 `LanBridge-vX.Y.Z-linux-x86_64.tar.gz` 或 `LanBridge-vX.Y.Z-linux-arm64.tar.gz`：
   ```bash
   tar -xzf LanBridge-v1.5.1-linux-x86_64.tar.gz   # ARM64 设备请换为 linux-arm64
   cd LanBridge
   chmod +x ./LanBridge
   ./LanBridge --cli          # 终端 / 无桌面服务器模式
   # 或 ./LanBridge           # 桌面环境自动弹出图形控制面板
   ```
2. （可选）Linux 桌面端如需自动监听本机 `Ctrl+C` 与自动写回，安装对应剪贴板工具：
   * Wayland：`sudo apt install wl-clipboard`
   * X11：`sudo apt install xclip`
3. （可选）一键配置 `systemd` 用户开机自启服务：
   ```bash
   bash ./install-systemd.sh
   ```

### 方式四：Docker 部署（适合 Linux 服务器 / NAS）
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

# Windows / macOS 桌面模式（含托盘、面板与截图热键）
pythonw launcher.py   # macOS / Linux 可用 python launcher.py

# 纯命令行 / 服务器模式
python launcher.py --cli --port 8787
```

---

## 本地构建独立 Release

```bash
pip install -r requirements-build.txt
python build_release.py --version v1.5.1
```

* **Windows** 运行产出：`release/LanBridge-v1.5.1-win64.zip`
* **macOS** 运行产出：`release/LanBridge-v1.5.1-macos-arm64.dmg` 或 `release/LanBridge-v1.5.1-macos-x86_64.dmg`
* **Linux** 运行产出：`release/LanBridge-v1.5.1-linux-x86_64.tar.gz` 或 `release/LanBridge-v1.5.1-linux-arm64.tar.gz`
* 向 GitHub 推送 `v*` 标签（如 `git push origin v1.5.1`）时，GitHub Actions（[`.github/workflows/release.yml`](./.github/workflows/release.yml)）会自动并行构建上述 **五大平台安装包 + `SHA256SUMS.txt`** 并发布到 GitHub Releases。

---

## 项目结构

```text
lanbridge/
├── launcher.py            # 跨平台桌面控制面板、开机自启、托盘与截图热键入口
├── screenshot_tool.py     # Ctrl+1 全局热键、多屏捕获、DWM 窗口吸附与 2x 抗锯齿标注引擎
├── tray.py                # Windows 原生系统托盘图标与右键菜单
├── app.py                 # Flask Web 服务、SSE 实时推送、Range 下载与 REST API
├── clipboard_watcher.py   # Windows / macOS / Linux 剪贴板监听与防循环写回
├── upload_manager.py      # 自适应分片断点续传、流式合并与自动落盘保存引擎
├── db.py                  # SQLite 持久化（剪贴板近 100 条、文件记录、配置项）
├── net_utils.py           # Windows / macOS / Linux 物理网卡 IPv4 智能识别
├── paths.py               # 源码模式与 PyInstaller 打包模式跨平台路径隔离
├── templates/index.html   # 响应式双栏工作台前端页面
├── static/                # 样式、纯本地 SVG 二维码、断点续传与看图缩放器脚本
├── build_release.py       # Windows (.zip) / macOS (.dmg) / Linux (.tar.gz) 打包脚本
├── Dockerfile             # 容器化部署镜像配置
└── .github/workflows/     # GitHub Actions 五平台并行构建与自动发布工作流
```

---

## 开源协议

本项目基于 [Apache License 2.0](./LICENSE) 协议开源。
