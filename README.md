# LanBridge

轻量级、纯本地局域网运行的 **Windows / macOS / Linux ↔ 移动端跨端剪贴板同步与大文件断点续传工作台**。

在 Windows、macOS 或 Linux（含桌面版 / 无桌面服务器 / NAS / Docker）上启动一个轻量服务端，**其他设备无需安装任何客户端**，打开浏览器输入局域网地址即可实时共享剪贴板（文字 + 截图）并高速互传 GB 级大文件。

---

## 核心特性

### 1. 双向剪贴板实时同步（保留近 100 条）
* **Windows / macOS / Linux 全平台自动监听**：
  * **Windows**：原生监听 `Ctrl+C`，支持纯文本、截图（PixPin、Snipaste、`Win+Shift+S`、微信/QQ、Chrome 复制图片）以及资源管理器单张图片文件。
  * **macOS**：基于原生 `NSPasteboard.changeCount()`（及 `pbpaste` 回退）监听 `Cmd+C`，支持文字与 PNG/TIFF 截图双向同步。
  * **Linux 桌面**：自动识别 **Wayland**（`wl-clipboard`）与 **X11**（`xclip` / `xsel`），支持文字与 PNG 截图双向同步。
  * **Linux 无桌面服务器 / Docker**：自动回落为纯网页剪贴板同步 + 大文件传输服务。
* **Mac / 浏览器反向粘贴**：在网页中直接 `Cmd+V` 粘贴文字或截图即可发送，开启自动写回后自动写入宿主机系统剪贴板，直接 `Ctrl+V` 即可粘贴。
* **历史管理与看图增强**：
  * SQLite 本地持久化保留最新 **100 条**未置顶记录（置顶内容长期保留）。
  * 支持实时搜索、按来源筛选、纯 HTTP 局域网一键复制。
  * 内置大图预览器：支持滚轮无级缩放（25%–600%）、`1:1` 原图像素查看、双击放大还原、放大拖拽看局部及移动端双指捏合缩放。

### 2. 内置 `Ctrl+1` 快捷截图与标注（自动同步剪贴板）
* **全局 `Ctrl+1` 一键唤起**（支持多显示器扩展屏，桌面面板可随时开关）。
* **智能窗口快速吸附 + 自由框选**：移动鼠标基于 DWM 精确边界自动高亮吸附当前窗口（单击秒选窗口，拖拽自由框选，附带 4x 像素放大镜、RGB/Hex 取色与 8 控制点微调选区）。
* **全套标注工具栏**（2x 超采样抗锯齿渲染）：
  * **矩形 / 椭圆形状**：支持 **无填充 / 半透填充 / 实心填充** 三种模式，可调边框大小与颜色。
  * **铅笔自由画笔 & 矢量箭头**：支持 4 档粗细（或鼠标滚轮无级调节 `1px–40px`）及调色盘/自定义颜色。
  * **顺序序号标点（`1`, `2`, `3`...）**：点击自动递增打点，支持大小与颜色设置。
  * **马赛克涂抹打码** & **文字标注**。
  * 支持无限撤销（`Ctrl+Z`）/ 重做（`Ctrl+Y`）、另存为文件（`Ctrl+S`），按 `Enter` 或双击选区即刻**写入本机系统剪贴板并实时同步到 Mac / iPhone 网页端**。

### 3. 局域网大文件分片断点续传
* **2 MB 分片 + 自适应并发高速传输**：桌面端 2 并发、iOS/移动端稳定串行传输，支持单个文件、压缩包与 GB 级大文件拖拽上传。
* **真断点续传**：纯前端轻量指纹校验（兼容局域网非 HTTPS 环境），支持随时暂停/继续；断网、关闭或刷新页面后重新选择同一文件会自动跳过已传分片继续上传。
* **自动存入接收目录（无需二次下载）**：网页上传完成后自动以原文件名存入本机接收目录（默认 `Downloads/LanBridge`，同名文件自动编号防覆盖），桌面控制面板支持随时**更改目录**与**一键打开文件夹**。
* **下载断点续传 & 批量打包**：其他设备也可从网页端通过 HTTP `Range` (`206 Partial Content`) 断点续传下载，或多选一键打包为 `.zip` 下载。

### 4. 极简离线体验与桌面控制
* **100% 离线纯局域网**：零外部 CDN 依赖（内置纯本地 SVG 二维码生成），无需账号、不经云端。
* **Windows 原生系统托盘 & 开机静默自启**：关闭控制窗口自动隐藏到右下角系统托盘持续运行，右键托盘仅「打开 / 退出」；控制面板集中管理监听、写回与开机静默自启开关。
* **Linux systemd / XDG 自启 & Docker 支持**：内置一键 `install-systemd.sh` 与 `Dockerfile`。
* **断线自动重连**：SSE 心跳看门狗 + 重连自动补全数据，服务重启或设备休眠唤醒后网页几秒内自动恢复同步，无需手动刷新。

---

## 快速开始

### 方式一：Windows 免安装版（推荐）
1. 前往 [Releases](../../releases) 下载最新的 `LanBridge-vX.Y.Z-win64.zip` 并解压。
2. 双击 `LanBridge.exe` 即可启动（无需安装 Python），在 Mac / 手机浏览器打开窗口显示的局域网地址即可。
3. 如同一局域网下的 Mac 首次无法访问，请右键管理员运行压缩包内的 `放行防火墙8787端口` 脚本。

### 方式二：macOS 安装镜像（支持 M 系列 `arm64` 与 Intel `x86_64`）
1. 前往 [Releases](../../releases) 根据芯片下载对应 `.dmg` 镜像并双击打开：
   * Apple Silicon（M1 / M2 / M3 / M4）：`LanBridge-vX.Y.Z-macos-arm64.dmg`
   * Intel 芯片 Mac：`LanBridge-vX.Y.Z-macos-x86_64.dmg`
2. 将 `LanBridge.app` 拖入右侧 `Applications`（应用程序）文件夹。
3. **首次打开放行提示**：由于开源项目未购买苹果商业公证证书，首次启动如提示“无法验证开发者 / 已损坏”，在终端执行一行命令即可放行：
   ```bash
   xattr -cr /Applications/LanBridge.app
   ```

### 方式三：Linux 免安装版（支持 `x86_64` 与 `ARM64 / aarch64`）
1. 前往 [Releases](../../releases) 根据架构下载对应压缩包并解压：
   * x86_64（普通 PC / 云服务器）：`LanBridge-vX.Y.Z-linux-x86_64.tar.gz`
   * ARM64（树莓派 4/5、香橙派、ARM NAS、ARM 云服务器、Apple Silicon Linux 虚拟机）：`LanBridge-vX.Y.Z-linux-arm64.tar.gz`
   ```bash
   tar -xzf LanBridge-v1.2.0-linux-arm64.tar.gz   # x86_64 请换为 linux-x86_64
   cd LanBridge
   chmod +x ./LanBridge
   ./LanBridge --cli          # 终端 / 服务器模式
   # 或 ./LanBridge           # 桌面环境自动弹出图形面板
   ```
2. （可选）Linux 桌面端如需自动监听本机 `Ctrl+C` 与自动写回，安装对应剪贴板工具即可：
   * Wayland：`sudo apt install wl-clipboard`
   * X11：`sudo apt install xclip`
3. （可选）一键安装 systemd 用户开机自启服务：
   ```bash
   bash ./install-systemd.sh
   ```

### 方式四：Docker 运行（适合 Linux 服务器 / NAS）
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

# Windows 桌面（含托盘与面板）
pythonw launcher.py

# Linux 桌面 / 服务器
python launcher.py --cli --port 8787
```

---

## 本地构建独立 Release

```bash
pip install -r requirements-build.txt
python build_release.py --version v1.1.0
```

* 在 Windows 上运行会生成 `release/LanBridge-v1.4.0-win64.zip`
* 在 macOS 上运行会按当前芯片生成 `release/LanBridge-v1.4.0-macos-arm64.dmg` 或 `release/LanBridge-v1.4.0-macos-x86_64.dmg`
* 在 Linux 上运行会按当前架构生成 `release/LanBridge-v1.4.0-linux-x86_64.tar.gz` 或 `release/LanBridge-v1.4.0-linux-arm64.tar.gz`
* 推送 `v*` Tag 时，GitHub Actions（[`.github/workflows/release.yml`](./.github/workflows/release.yml)）会自动并行构建 **Windows x64 + macOS ARM64 + macOS Intel + Linux x86_64 + Linux ARM64 五平台产物**并统一发布到 GitHub Releases。

---

## 开源协议

本项目基于 [Apache License 2.0](./LICENSE) 协议开源。
