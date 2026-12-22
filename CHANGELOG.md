# Changelog

All notable changes to **LanBridge** will be documented in this file.

## [v1.11.1] - 2026-12-22

### 修复与优化
- **解决长页面/列表反复上下滑动问题（`lean_agent.py`、`screen_marks.py`）**：
  - 新增跨屏阅读记忆字段 `note`（并自动保留滚动步骤观察摘要），多屏分段阅读不再因忘记上一屏内容而反复回滚。
  - 修复防重复提示误将有效单向连续滚动标记为“禁止再做”的问题；触达顶部/底部无变化时明确反馈已到边界，并新增上下往返振荡（`up ↔ down`）自动拦截与收敛机制。
  - 优化前台窗口 OCR 标注优先级与超长列表均匀采样，修复多显示器焦点在另一块屏幕时当前屏幕标注被归入背景截断的问题，同时在提示中列出本屏已打开窗口。

## [v1.11.0] - 2026-12-22

### 手机端 AI 操控体验重构（精简回路 + OCR 编号定位）
- **单步单次调用精简引擎（`lean_agent.py`）**：默认启用 `lean` 执行回路，每步仅请求一次模型，自动对本地模型裁剪至 `1280px` 并关闭冗长思考阻塞，单步响应提速至数秒级；移除易导致误暂停的多重拦截，异常自动写回上下文由模型自主纠偏。
- **常驻本地 OCR 编号标注（Set-of-Mark，`screen_marks.py`）**：基于系统内置 `Windows.Media.Ocr` 常驻识别画面文字并绘制编号框，自动标注 `[0] 当前输入焦点` 并区分前台与背景窗口，小参数本地模型直接按编号（`mark`）点击与输入，无需盲估像素坐标。
- **微信发消息固定技能与区域精准滚动（`wechat_skill.py`）**：识别微信发消息指令后自动唤醒窗口、全局搜索跳过网络结果定位真实联系人/群聊、OCR 核实会话标题防发错人并完成发送；支持按目标区域或当前前台窗口执行上下滚动与页面内容阅读总结。
- **应用启动与流式基础增强**：支持解析 Windows 桌面与开始菜单快捷方式并报告窗口管理员权限差异；保留 Freefall `StreamGuard` / `ChangeGate` 画面变化门控，同时兼容切换 `classic` 校验回路。

### 发布与镜像加速
- 发布流程自动将五大平台安装包与校验摘要同步至 Cloudflare R2 国内直连镜像（`lanbridge.cc.cd`），无代理环境也可高速下载与检查更新。

## [v1.10.0] - 2026-12-20

### 手机端 AI 操控
- 在电脑端设置模型后，可在手机远程桌面的 AI 面板输入或说出任务。面板支持滚动查看操作记录、模型输出和点击位置。
- 网页优先使用 Playwright 读取 DOM，Windows 使用 UI Automation，macOS 使用辅助功能。无法定位控件时，结合全屏截图、局部画面和坐标操作。
- 任务会结合前后台窗口、焦点和历史步骤判断进度。默认取消原有的 15 步限制，保留手动停止与重复操作检测。
- 新安装默认逐次确认敏感操作。选择「全部允许」后，所有连接到该电脑的已授权设备都能跳过 LanBridge 的发送、删除等操作确认，直到手动切回「逐次确认」。系统和网站授权仍需自行处理。

### 远程桌面与安装
- 调整局域网远控的编码、帧调度和输入处理，修复多显示器坐标偏差。
- 提供 Windows x64、macOS Apple Silicon 和 Intel、Linux x86_64 和 ARM64 共五个包，附 `SHA256SUMS.txt`。
- 安装包内置 Playwright 驱动。网页操控可使用本机已有的 Edge、Chrome 或 Chromium，手机面板会显示浏览器检测结果。升级后请刷新手机页面并重连。

## [v1.6.0] - 2026-12-18

### Added
- **鼠标滚轮驱动滚动长截图（`long_screenshot.py`）**：
  - 在 `Ctrl+1` 框选区域后的悬浮工具栏新增 **`↕ 长截图`** 按钮，完全跟随用户自己的鼠标滚轮节奏向下实时拼接（不抢鼠标指针、不强制自动滚屏）。
  - 采用 `70ms` 高频帧追踪与活动列自动隔离算法（自动排除左右静态侧边栏与滚动条干扰），精准保留顶部固定导航栏与底部固定输入框（不重复拼接头尾），并对静止闪烁光标及向上回滚做防误触保护。
  - 镂空选区框与实时拼接缩略图悬浮面板采用 Win32 `WDA_EXCLUDEFROMCAPTURE` 从系统截图中自动隐身，即使截取全屏最大化窗口也不会拍入悬浮 UI；完成后一键写入本机剪贴板并同步至局域网网页端。
- **双引擎本地高精度 OCR 文字识别（`ocr_tool.py`）**：
  - 在 `Ctrl+1` 截图悬浮工具栏新增 **`OCR 识别`** 按钮，按视觉行基线自动还原多列排版文本。
  - 支持本地高精度 `RapidOCR`（PaddleOCR ONNX）优先识别，单文件便携版自动降级至系统内置 `Windows.Media.Ocr` 零依赖引擎；结果弹窗支持直接编辑文本、导出 `.txt` 以及一键 **`复制全部并同步`** 至本机剪贴板与局域网网页端。

### Changed
- **桌面控制面板极简双视图重构（`launcher.py`）**：
  - 采用主控视图（`448×326`）+ 偏好设置视图（`448×448`）渐进式收纳设计，移除主界面冗余按钮，新增 4x 超采样抗锯齿胶囊开关（`PillToggle`），视觉更克制清爽。
- **README 全面视觉升级**：新增定制 SVG 矢量横幅、四大高清实机界面展示图集与 Mermaid 系统架构拓扑图。

## [v1.5.1] - 2026-12-18

### Docs & Release
- 完善 `README.md`：新增五大平台 Release 下载矩阵表、`Ctrl+1` 快捷截图与全套标注工具详细指南、完整快捷键对照表及最新架构目录说明。
- 更新 Windows 便携版内置 `使用说明.txt`，加入 `Ctrl+1` 截图与标注说明，并构建发布五大平台正式安装包。

## [v1.5.0] - 2026-12-18

### Added
- **内置 `Ctrl+1` 全局快捷截图与标注工作台（`screenshot_tool.py`）**：
  - 支持多显示器（含负坐标副屏）全屏捕获、DWM 精确窗口边界快速吸附（无透明阴影边距）、4 倍像素放大镜与 8 控制点微调选区。
  - 内置悬浮标注工具栏：支持 **矩形 / 椭圆**（无填充、半透明高亮填充、实心填充）、**铅笔自由标注**、**矢量箭头**、**自动递增顺序序号（①②③）**、**马赛克涂抹打码** 与 **文字标注**。
  - 所有工具支持 4 档预设大小 + 鼠标滚轮无级调节粗细（`1px–40px`）、8 色快捷调色盘 + 自定义取色器、2 倍超采样抗锯齿渲染、撤销（`Ctrl+Z`）/ 重做（`Ctrl+Y`）与另存为（`Ctrl+S`）。
  - 完成截图（`Enter` / 双击 / 点击「✓ 完成」）后自动写入系统剪贴板并实时推送至局域网网页端；桌面控制面板新增 `Ctrl+1` 热键开关与「立即截图」按钮。

### Fixed
- 优化 GitHub Actions macOS `arm64` 构建后的冒烟测试启动轮询等待，确保五大平台安装包稳定联合发版。

## [v1.4.0] - 2026-12-12

### Added
- **原生 macOS `.dmg` 安装包（同时支持 Apple Silicon M 系列 `arm64` 与 Intel `x86_64`）**：
  - 新增 `MacClipboardWatcher`：基于 macOS 原生 `NSPasteboard.changeCount()`（与 `pbpaste`/`pbcopy` 回退）支持 `Cmd+C` 文本及 PNG/TIFF 截图双向同步。
  - 新增 macOS `ifconfig` 物理网卡识别（优先 `en0`/`en1`，自动过滤 `utun`/`awdl`/`bridge` 虚拟网卡）。
  - 适配 macOS 标准数据路径（`~/Library/Application Support/LanBridge`）、`LaunchAgents` 开机静默自启以及 Dock 图标点击重新唤出与退出回调。
  - `build_release.py` 自动生成高清 Retina `.icns` 图标、打包 `LanBridge.app`、执行 Ad-hoc 签名并压制标准拖拽安装 `.dmg`。
  - GitHub Actions 新增 `macos-15`（`arm64`）与 `macos-15-intel`（`x86_64`）双架构构建与实跑冒烟测试，自动发布五大平台安装包。

## [v1.3.0] - 2026-12-12

### Added
- **上传文件自动存入指定接收文件夹（免二次下载）**：
  - 网页端上传完成后自动以**原始文件名**直接存入宿主机接收目录（默认 `Downloads/LanBridge`，重名自动追加 `(1)` 防覆盖，支持跨磁盘分区移动），无需在宿主机浏览器再点一次下载。
  - 桌面控制面板新增 **「文件接收保存目录」** 卡片，支持随时点击 **「更改目录」** 自定义保存路径或 **「打开目录」** 直接在资源管理器中查看已接收的文件。

### Fixed
- **彻底解决 iPhone / iOS Safari 大文件上传卡顿**：移动端采用 `512 KB` 标准 `multipart/form-data` 表单分片流 + `fetch()` 超时控制 + `/api/uploads/<id>/status` 服务端落盘双保险校验，规避 iOS WebKit 与代理层大包回包丢失问题。
- 精简文件传输面板头部副文案，界面更加清爽。

## [v1.2.2] - 2026-12-11

### Fixed
- **彻底解决 iOS Safari 每次重选文件只传完当前这批分片（3片或1片）就停住的问题**：
  - 每次选文件创建独立 `<input type="file">` 并由上传任务持有至完成，不再在 `change` 事件里同步清空 `input.value = ""`（避免 iOS WebKit 提前回收沙盒临时文件句柄）。
  - 恢复 Werkzeug `Connection: close` 避免 HTTP/1.1 Keep-Alive 半关闭导致的 `status: 0` TCP 重置；并为 `complete` 接口补充自动重试。

## [v1.2.1] - 2026-12-11

### Fixed
- **修复 iPhone / iOS Safari 上传大文件在传完前 3 片后卡住不动的问题**：
  - 分片上传先将 `File.slice` 读入 `ArrayBuffer` 再经 `POST` 发送，规避 iOS WebKit 并发读取 `File` 切片 XHR 假死的经典 Bug。
  - 默认分片优化为 **2 MB**，移动端自动使用单通道稳定顺序传输、桌面端 2 并发；并新增 **15 秒无进度卡死检测 + 30 秒单片超时自动重试**，绝不无限挂起。
  - 服务端启用 **HTTP/1.1 Keep-Alive** 并改进分片完整性读取；续传自动继承已有未完成会话的分片大小，历史未完成任务可直接无损续传。

## [v1.2.0] - 2026-12-11

### Added
- **原生 ARM64 (aarch64) Linux 支持**：
  - GitHub Actions 新增原生 `ubuntu-24.04-arm` 构建与实跑冒烟测试任务，自动产出 `LanBridge-vX.Y.Z-linux-arm64.tar.gz`（适用于树莓派 4/5、香橙派、ARM NAS、ARM 云服务器与 Apple Silicon Linux 虚拟机）。
  - `build_release.py` 自动规范架构命名（`aarch64` → `arm64`）并按平台生成独立 SHA-256 校验文件，发布时自动合并到 `SHA256SUMS.txt`。

## [v1.1.0] - 2026-12-11

### Added
- **完整 Linux 平台支持**：
  - 新增 `LinuxClipboardWatcher`：支持 Wayland（`wl-clipboard`）与 X11（`xclip` / `xsel`）文本与 PNG 截图双向剪贴板同步，无桌面环境自动降级为纯网页同步与文件传输模式。
  - 增强 `net_utils.py`：支持解析 Linux `ip -4 -o addr show` 并自动过滤 Docker/veth/virbr/TUN 等虚拟网卡。
  - 跨平台 `launcher.py`：支持 Linux 桌面 GUI、XDG 开机自启（`~/.config/autostart/lanbridge.desktop`）以及 `--cli` 无桌面服务器模式。
  - 新增 `Dockerfile` 支持一键容器化部署（NAS / Ubuntu / Debian 服务器）。
- **Linux 独立免安装 Release 与 CI 自动化**：
  - `build_release.py` 支持在 Linux 下打包独立单文件可执行程序 `LanBridge-vX.Y.Z-linux-x86_64.tar.gz`（附带 `install-systemd.sh` 一键开机自启脚本）。
  - GitHub Actions 升级为 **Windows + Linux 双平台并行构建**，并在 Ubuntu Runner 中自动执行 Linux 二进制冒烟测试后统一发布 Release。

## [v1.0.0] - 2026-12-11

### Added
- **双向剪贴板实时同步**：Windows 原生监听 `Ctrl+C`（支持纯文本、PixPin / Snipaste / 系统截图及资源管理器图片文件复制），通过 SSE 实时推送到 Mac / 手机网页，SQLite 持久化保留近 100 条（置顶项长期保留）。
- **反向写回 Windows**：Mac / 浏览器支持直接 `Cmd+V` 粘贴文字或截图，可自动写回 Windows 系统剪贴板（内置防循环去重）。
- **大文件分片断点续传**：4 MB 分片 + 3 并发传输，支持暂停/继续/断网重选续传、HTTP `Range` (`206`) 断点续传下载与多文件 `.zip` 打包下载。
- **截图预览缩放器**：支持滚轮缩放（25%–600%）、`1:1` 原始像素大小查看、双击缩放切换、拖拽平移与双指捏合缩放。
- **断线主动重连**：SSE 心跳看门狗 + 服务重启/休眠唤醒自动重连与全量补同步。
- **Windows 原生桌面面板与托盘**：关闭窗口自动隐藏到右下角系统托盘（右键仅「打开 / 退出」），面板内集中管理剪贴板监听、自动写回与开机静默自启（`--silent`）。
- **独立免安装 Release 构建**：支持 PyInstaller 单文件打包 `LanBridge.exe` 与 GitHub Actions 自动发布 Release。
