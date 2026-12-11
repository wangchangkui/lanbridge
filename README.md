# LanBridge

轻量级、纯本地局域网运行的 **Windows ↔ macOS / 移动端跨端剪贴板同步与大文件断点续传工作台**。

在 Windows 上启动一个轻量服务端与原生托盘程序，**Mac / iPhone / 其他设备无需安装任何客户端**，打开浏览器输入局域网地址即可实时共享剪贴板（文字 + 截图）并高速互传 GB 级大文件。

---

## 核心特性

### 1. 双向剪贴板实时同步（保留近 100 条）
* **Windows 自动监听**：按下 `Ctrl+C` 复制文字、截图（支持 PixPin、Snipaste、`Win+Shift+S`、微信/QQ、Chrome 复制图片）或资源管理器单张图片文件，自动实时推送（SSE）至所有已打开的网页。
* **Mac / 浏览器反向粘贴**：在网页中直接 `Cmd+V` 粘贴文字或截图即可发送，开启自动写回后自动写入 Windows 系统剪贴板，Windows 直接 `Ctrl+V` 即可使用。
* **历史管理与看图增强**：
  * SQLite 本地持久化保留最新 **100 条**未置顶记录（置顶内容长期保留）。
  * 支持实时搜索、按来源筛选（Windows / Mac·网页 / 已置顶）、一键写回 Windows、纯 HTTP 局域网一键复制。
  * 内置大图预览器：支持滚轮无级缩放（25%–600%）、`1:1` 原图像素查看、双击放大还原、放大拖拽看局部及移动端双指捏合缩放。

### 2. 局域网大文件分片断点续传
* **4 MB 分片 + 3 并发高速传输**：支持单个文件、压缩包与 GB 级大文件拖拽上传。
* **真断点续传**：纯前端轻量指纹校验（兼容局域网非 HTTPS 环境），支持随时暂停/继续；断网、关闭或刷新页面后重新选择同一文件会自动跳过已传分片继续上传。
* **下载断点续传 & 批量打包**：支持 HTTP `Range` (`206 Partial Content`) 断点续传下载，支持多选文件一键打包为 `.zip` 下载。

### 3. 极简离线体验与桌面托盘控制
* **100% 离线纯局域网**：零外部 CDN 依赖（内置纯本地 SVG 二维码生成），无需账号、不经云端。
* **原生系统托盘 & 开机静默自启**：
  * 关闭控制窗口自动最小化到 Windows 右下角系统托盘，后台持续运行；右键托盘图标提供简洁的「打开 / 退出」菜单。
  * 控制面板集中管理「监听 Windows Ctrl+C」「自动写入 Windows 剪贴板」「开机自动静默启动」开关。
* **断线自动重连**：内置心跳看门狗与重连自动补全机制，服务重启或设备休眠唤醒后网页几秒内自动恢复同步，无需手动刷新。

---

## 快速开始

### 方式一：直接下载 Windows 免安装版（推荐，无需装 Python）
1. 前往 [Releases](../../releases) 页面下载最新的 `LanBridge-vX.Y.Z-win64.zip` 并解压。
2. 双击运行 `LanBridge.exe`，窗口会显示本机和局域网访问地址（例如 `http://192.168.x.x:8787`）。
3. 在 Mac 或手机浏览器输入该地址（或点击网页右上角「扫码」用手机扫描），即可开始同步。

> **防火墙提示**：如果同一局域网下的 Mac 首次无法打开页面，请右键压缩包内的 `放行防火墙8787端口(如Mac连不上请右键管理员运行).bat`，选择「以管理员身份运行」放行 TCP `8787` 端口即可。

### 方式二：从源码运行（Python 3.10+）
```bash
git clone https://github.com/wangchangkui/lanbridge.git
cd lanbridge
pip install -r requirements.txt

# 启动带桌面控制面板与系统托盘的完整版（Windows）
pythonw launcher.py

# 或以命令行模式启动（支持 --port 自定义端口）
python app.py --port 8787
```

---

## 本地构建 Windows 独立 Release

本项目使用 PyInstaller 打包单文件绿色版，并提供可复现的打包脚本：

```bash
pip install -r requirements-build.txt
python build_release.py --version v1.0.0
```

构建完成后会在 `release/` 目录生成：
* `LanBridge-v1.0.0-win64.zip`（包含独立 `LanBridge.exe`、防火墙放行脚本、使用说明与协议文件）
* `SHA256SUMS.txt`（完整性校验值）

同时项目内置 `.github/workflows/release.yml`：向仓库推送 `v*` 格式标签（例如 `git push origin v1.0.0`）时，GitHub Actions 会自动构建 Windows 免安装压缩包并发布到 GitHub Releases。

---

## 项目结构

```text
lan-bridge/
├── launcher.py            # Windows 桌面控制面板、开机自启与托盘启动入口
├── tray.py                # 原生 Win32 系统托盘图标与右键菜单
├── app.py                 # Flask Web 服务、SSE 实时推送、Range 下载与 API
├── clipboard_watcher.py   # Windows 剪贴板监听（文本、截图、图片文件与防循环写回）
├── upload_manager.py      # 4 MB 分片断点续传与流式合并引擎
├── db.py                  # SQLite 持久化（剪贴板近 100 条、文件与分片会话）
├── net_utils.py           # 局域网物理网卡 IPv4 智能识别（自动过滤虚拟网卡）
├── paths.py               # 源码模式与 PyInstaller 打包模式路径隔离
├── templates/index.html   # 响应式工作台前端页面
├── static/                # 样式、离线二维码生成器、断点续传与看图缩放脚本
├── build_release.py       # Windows 独立 Release 一键打包脚本
└── .github/workflows/     # GitHub Actions 自动构建与发布工作流
```

---

## 开源协议

本项目基于 [Apache License 2.0](./LICENSE) 协议开源。
