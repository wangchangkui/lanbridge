# Changelog

All notable changes to **LanBridge** will be documented in this file.

## [v2.5.1] - 2027-01-02

### 纯 Rust 霓虹流光 AI 光标叠层、大容量双栏技能库管理与全链路大文件上传增强
- **纯 Rust 原生霓虹流光 AI 光标光环与多色点击冲击波（`skyshot-engine::pointer_fx`）**：
  - 无需任何外部辅助 `.exe`，在进程内通过原生透明穿透分层窗口（`UpdateLayeredWindow` 32 位预乘 Alpha 软着色器）实时渲染围绕鼠标指针旋转的 **霓虹玫红 `#FF388E` → 电光紫 `#9333EA` → 赛博青 `#22D3EE` 流光极光环**、三次贝塞尔曲线彗星拖尾以及双环扩散点击水波纹（左键玫红+青色、右键电光蓝+紫色、双击级联脉冲），并保持点击中心像素通透不挡目标。
  - 原生支持双屏/多显示器虚拟桌面坐标；录屏与手机远程桌面画面全程可见，而在 AI 自身感知截图瞬间自动通过 `WDA_EXCLUDEFROMCAPTURE` 无闪烁隐身，闲置或任务结束时平滑淡出并进入零 CPU 休眠。
- **桌面端「技能包与提示词」双栏大容量检视器与界面精简**：
  - 将「AI 操控 → 技能包与提示词」重构为定高三分类摘要条（标准 `SKILL.md` 技能包 / 手写提示词 / AI 自学习指南）+ 双栏技能库检视弹窗（支持实时搜索、分类筛选、60 条/批增量渲染、`SKILL.md` 附属 `references/` 与 `scripts/` 明细预览、删除 AI 自学习条目及高达 3,000 文件扫描上限），数百份技能也不再撑高主面板。
  - 精简概览页「远程桌面」卡片底部冗余引擎状态字样。
- **外网反代 / 微信 WebView 文件选择兼容与局域网高速持久化分片写入**：
  - 上传虚线框、续传与剪贴板发图全面改为真实布局透明 `<input type="file">` 覆盖层（选后自动驻留句柄保活并换新），彻底解决微信内置浏览器及移动端 WebView 拦截合成点击导致点击无响应的问题；文件指纹改为仅采样头部 64 KB 并附带超时降级。
  - 后端分片上传升级为会话级持久化文件句柄 + `512 KB` 内存聚合 `seek_write` 定点落盘与瞬时句柄占用自动重试改名，配合前端全局单任务队列、按链路自适应分片与分阶段超时，消除 Windows Defender 高频关句柄扫描与 HTTP/1.1 连接池耗尽导致的局域网分片卡顿。

## [v2.5.0] - 2027-01-01

### 全协议交错深度思考（Interleaved Thinking）、纯 Rust 原生 MCP 客户端与标准 `SKILL.md` 技能引擎
- **全协议跨工具轮次交错深度思考（Interleaved Thinking）**：
  - 每个 AI 模型配置支持独立设定深度思考强度（`自动推荐` / `高强度` / `中等` / `轻量` / `关闭`），原生适配 `OpenAI / DeepSeek / Qwen`（`reasoning_effort` / `thinking` / `enable_thinking` + 动态扩容 `max_tokens` 至 8K–12K + 跨工具调用轮次完整保留 `reasoning_content`）、`Anthropic`（`interleaved-thinking` + `budget_tokens` + `thinking/signature` 块保持）及 `OpenAI Codex`（`reasoning.effort` + `store: false` 下 `reasoning.encrypted_content` 回放）。
  - 内置 `HTTP 400` 自适应思考能力探测与内存缓存，对不支持扩展思考参数的模型零报错无感降级；网页端「模型推理详情」独立展示每一步完整深度思考过程。
- **纯 Rust 原生 MCP 客户端（GUI + API 双模协同）**：
  - 新增 `ai_mcp` 模块（`<data_dir>/ai-mcp/mcp.json`），100% 兼容 Claude Desktop / Cursor `mcpServers` 配置格式，零第三方 SDK 原生支持本地 `stdio`（Windows `CREATE_NO_WINDOW` 无黑框静默运行 + `.cmd/.exe` 自动解析 + 断线重连）与远程 `Streamable HTTP (2025-03-26)` / `HTTP+SSE (2024-11-05)` 双传输。
  - 自适应工具挂载（$\le 24$ 个外部工具直接挂载，$> 24$ 个自动切换 `mcp` 按需检索网关防上下文膨胀）；MCP 配置管理严格锁定宿主机桌面端（HTTP 远端返回 `403`）。
- **兼容开源 `SKILL.md` 生态的三级渐进式技能引擎**：
  - 新增 `<data_dir>/ai-skills/<skill>/SKILL.md` 标准技能包目录支持（100% 向下兼容 `data/ai-prompts/` 现有全部单文件提示词与 `learned/` 自学习指南），支持按需读取 `references/` 参考文档与受控执行受信任 `scripts/` 辅助脚本（AI 自学习 `learned/` 目录严格禁止执行脚本）。

## [v2.4.0] - 2026-12-31

### 四层跨任务认知记忆（人物关系画像 + 中文 FTS5 情景检索）与任务后技能自学习闭环
- **定长透明核心画像（`data/ai-memory/`）**：
  - 新增 `CONTACTS.md`（人物关系与微信/飞书/邮箱备注映射，上限 2,500 字）、`USER.md`（主人偏好与工作习惯，上限 1,500 字）与 `MEMORY.md`（本机环境与常用路径事实，上限 2,000 字）三份可读可改 Markdown 档案；空档案零 Token 开销，写入严格校验字数上限并自动脱敏密码与密钥。
- **6 小时跨任务连续记忆桥 + 中文混合分词 SQLite `FTS5` 检索**：
  - 新任务启动自动附带最近 6 小时内最多 4 条历史任务摘要，无缝消解“刚才那个人 / 刚才那个文件”跨任务指代。
  - 新增 `ai_memory_episodes`（保留最近 500 条）与内置 CJK 单字 + 二元词组（Bigram）混合分词 `FTS5` 全文索引，扩展 `memory` 工具支持 `search_history`、`remember_person`、`remember_fact`、`read_profile`、`update_profile`，毫秒级 BM25 精准召回 2~4 字中文人名与过往事项。
- **任务后异步反思与 `learned/` 软件技能自进化**：
  - 任务完成且具备学习信号（涉及人物/偏好、用户中途 `steer` 纠正、≥ 4 步复杂任务或错误恢复）时，后台异步发起零截图纯文本轻量复盘，自动增量合并 `CONTACTS.md` / `USER.md` 并沉淀软件避坑指南至独立子目录 `data/ai-prompts/learned/*.md`（物理隔离手写提示词）。
  - 桌面端「AI 操控」新增「跨任务记忆与自学习」透明管理卡片，支持独立开关、实时查看各档案字数/条目统计、一键打开记忆目录及一键清空自学习数据。

## [v2.3.2] - 2026-12-31

### 网页访问密码门禁、桌面端本地安全管理与公网穿透（FRP / 反向代理）安全加固
- **桌面端可配置网页访问密码门禁（`web_auth`）**：
  - 在桌面端「偏好设置 → 网页访问密码」新增本地密码门禁开关（支持设置/修改密码、一键踢出所有已登录设备、随时关闭保护），密码仅以每机独立 16 字节随机盐 + 10,000 轮迭代 SHA-256 摘要存储于本机 SQLite（绝不保存明文）。
  - 开启后未授权访问 `/` 返回独立轻量验证页（`login.html`），所有 `/api/*` 与内部脚本统一拦截返回 `401`；验证通过后签发 `HttpOnly; SameSite=Lax`（HTTPS 反代下自动附加 `Secure`）HMAC-SHA256 签名会话 Cookie（支持 7 天保持登录、顶栏一键「锁定」及服务端持久化吊销防重放）。
- **公网穿透与反向代理深度安全加固**：
  - **移除 `127.0.0.1` HTTP 回环免检特权**：修复经 `frpc` / 本机反代转发时 `127.0.0.1` 绕过远控二次 PIN 的问题，所有 `/api/ai/*` 操控与定时任务接口统一强制校验远控 PIN Token；AI 模型配置与目录管理接口以及 `save_dir` 修改严格锁定为仅限宿主机桌面端进程内 Tauri IPC 调用。
  - **防跨站请求伪造（CSRF / CSWSH）与安全响应头**：对所有写接口及 WebSocket 升级强制校验 `Origin` / `Sec-Fetch-Site: same-origin`（阻断跨站及同主域跨端口请求），全局补充 `X-Frame-Options: DENY`、`Content-Security-Policy: frame-ancestors 'none'`、`X-Content-Type-Options: nosniff`。
  - **支持回环 HAProxy PROXY Protocol v1 真实访客 IP 识别与外网穿透体验优化**：本机回环连接自动无损识别 `PROXY` v1 头还原真实访客 IP 以独立计数防爆破；公网穿透访问时自动展示外网地址并加速远程桌面 WebSocket 流畅回退。

## [v2.3.0] - 2026-12-31

### 纯 Rust 跨平台 AI 操控融合引擎、拟人贝塞尔曲线键鼠与物理接管保护
- **纯 Rust 进程内跨平台操控驱动（零外置 `.exe` Helper）**：
  - 移除原先内嵌的 3 个 Windows C# 辅助程序与 `build.rs` 编译依赖，全面切换为纯 Rust 进程内跨平台感知与输入底座（`skyshot-engine` + `native_cu`），原生支持 **Windows**（UI Automation + Chromium/WebView2 `AccessibleObjectFromWindow` DOM 自动唤醒）、**macOS**（`AXUIElement` / CoreGraphics）与 **Linux X11**（AT-SPI / XTest / RandR），且完整保留 LanBridge 自身窗口可见性（不再灰块遮罩）。
  - **本机纯 Rust 系统 OCR 自动回退**：Windows 端进程内直调 WinRT `Windows.Media.Ocr`（小字号自动放大 + 词级精确包围盒定位）；遇到无原生 UIA 控件的自绘应用或 DirectX 全屏画面时，`ui_tree` / `find` / `click_text` 自动回退本机 OCR 提取文字与坐标，大幅减少无效截图。
- **拟人化键鼠轨迹、物理鼠标让位与实时交互**：
  - **三次贝塞尔曲线 + 最小急动度（Minimum-Jerk）平滑移动**：所有点击、悬停、拖拽与定点滚动均沿自然手腕弧线变速滑行，配合硬件级纯按键/鼠标按压时序（35ms 悬停稳定 + 50–55ms 按压保持），兼顾桌面软件与 30/60 FPS 全屏应用响应。
  - **物理键鼠接管让位与双击 `Esc` 急停**：任务执行期间检测到用户移动物理鼠标自动暂停让位（松开约 1.2s 后自动恢复），连按两次 `Esc` 立即紧急停止并交还控制权。
  - **代码级安全护栏与运行中补充纠偏**：硬件级拒绝向密码框自动输入；高风险动作支持前端弹窗确认（`/api/ai/confirm`），执行中可随时发送实时补充指令（`/api/ai/control` `steer`）动态调整计划。
- **长任务稳定性、区域滚动校验与防死循环增强**：
  - **带局部画面变化校验的 `scroll`**：滚动前后自动比对目标坐标周围 `360×360` 区域像素变化率并如实反馈是否发生有效滚动，引导模型在分栏界面显式传入列表区域 `coordinate: [x, y]`，杜绝滚错面板误判“列表无更多内容”。
  - **无网格边界空间同点死循环熔断**：结合 14 条滑动消息精简、`plan` 候选数据笔记账本与 `guides` 固定上下文，新增跨轮次 `28px` 欧氏半径同点连击检测（连续 3 轮强警告换思路，连续 6 轮自动熔断止损），防止动态背景干扰全屏像素差检测造成 Token 浪费。

## [v2.2.1] - 2026-12-30

### 浏览器端远程桌面与 AI 操控控制台全新设计（Precision Studio Console）
- **沉浸式暗色导播工作台与无缝顶栏过渡**：
  - 切换到「远程桌面」时，全局顶栏与页面自动过渡为统一黑曜石暗色主题（`#070A10` / `#0D121C`）并以 `100dvh` 弹性全屏铺满，消除亮色灰底页面嵌套暗色方框的割裂感与桌面端多余纵向滚动条。
  - 精简连接门禁卡片（`#remoteGate`），配备实时状态指示灯胶囊，去除底部冗余小字提示。
- **单行 KVM 统一控制栏（`.remote-topbar`）**：
  - 统一所有分段胶囊与控制按钮高度节奏（外框 `32px` / 内胶囊 `24px`），使用轻量光学分隔线替代多重粗边框，统一品牌钴蓝与实时信号绿视觉层级。
- **宽屏左右分栏 AI 副驾侧边栏（`#remoteAiDrawer`）**：
  - 桌面宽屏（`≥ 1080px`）采用左侧全高 `16:9` 远程画面 + 右侧全高 AI 副驾工作台双栏布局，彻底释放远程画面纵向高度；「步骤」视图下「操作记录」与「模型输出」上下全宽叠放，完整显示推理思考与执行轨迹。
  - 升级右侧双层宽幅指令输入卡（整行输入框 + 底部「按住说话」「逐次确认」「发送」操作栏）；手机与平板端（`< 1080px`）自适应为紧凑底部面板与 `≥ 44px` 触控底座。

## [v2.2.0] - 2026-12-30

### 功能提示词按需加载、多显示器（副屏）操控、思考内容实时透出与稳定性增强
- **功能提示词目录（`data/ai-prompts/`）与 `guides` 工具**：
  - 支持按软件或网页拆分存放 `.md` / `.txt` 专属提示词（支持一级子目录如 `web/feishu.md` 及中英文逗号/顿号 `match` 关键词）；首次启动自动生成 `README.md` 与默认参考示例 `browser.md`（删除后不重复生成）。
  - **渐进式按需注入 + 防遗忘保留**：任务启动时仅向上下文注入轻量目录索引（空目录零额外 Token 开销），AI 按需调用只读工具 `guides`（`list` / `read`）读取正文；已读指南自动固定于本任务系统上下文中，不受长任务历史消息精简（260 字截断）影响。
  - **桌面端轻量管理**：在「AI 操控 → 系统提示词」卡片内新增精简「功能提示词」文件标签区与分体式菜单（一键打开目录、刷新列表、复制新建模板），并在切回窗口（`focus`）或切页时自动静默同步列表。
- **多显示器 / 副屏原生协同操控**：
  - `list_windows` / `list_monitors` 自动枚举所有显示器分辨率、虚拟桌面起点并标注每个窗口所属屏幕（如 `[屏1·主屏]`、`[屏2]`）与焦点状态。
  - `screenshot` 默认自动跟随当前焦点窗口所在屏幕（也支持传 `monitor: 1..N` 指定任意屏幕），并自动同步 Web 控制台帧预览 `monitor_id`。
  - **单屏局部坐标自动偏移换算**：基于副屏截图点击时直接使用图内 `[0..宽, 0..高]` 正数局部逻辑坐标，底层自动换算跨屏偏移（兼容左置/上置负坐标副屏），修复 `input-helper` 负坐标虚拟桌面边界的加速度学习判断，并新增 `move_window` 跨屏移动窗口动作。
- **推理模型思考内容实时展示与可读动作摘要**：
  - 兼容提取 OpenAI 兼容接口 `reasoning_content` / `reasoning` / `<think>`、Anthropic `thinking` 内容块以及 OpenAI Codex Responses `reasoning` 摘要，在操作流气泡、顶部实时状态栏与「模型日志」详情中完整呈现每步思考过程（不再被工具调用文案覆盖）。
  - 工具调用日志附带可读参数摘要（如 `computer.focus_app(Microsoft Edge)`、`computer.run_script(7步: …)`）。
- **原生 Helper 稳定性与熔断增强**：
  - `overlay-helper` 改用 Win10/11 DWM 原生 `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 在截图中自动隐去粉色指示层，彻底消除 `Magnification.dll` 回调在副屏截图时的越界崩溃。
  - `JsonLineHelper` 新增子进程异常退出/断管自动拉起（Auto-Respawn）并无感重试当前请求；`TaskTracker` 新增连续 8 次工具报错自动中止保护，避免异常空转浪费 Token。

## [v2.1.0] - 2026-12-30

### 恢复 macOS & Linux 全平台发布 + Windows 权限提示与防卡死保护
- **macOS 原生适配（`arm64` / `x86_64` `.dmg`）**：
  - 集成 `liblanbridge_sck.dylib`（ScreenCaptureKit + VideoToolbox H.264 硬件编码）进程内 WebRTC 引擎（`mac-webrtc-videotoolbox-h264`），并内置 `screencapture` WS JPEG 兜底与 CoreGraphics `CGEvent*` 鼠标/键盘/Unicode/滚轮/快捷键注入。
  - 上报真实「屏幕录制 / 辅助功能」授权状态；接入 `screencapture -i` 交互式截图与原生 `.app` + `.dmg` 打包（含 `Control+1` 托盘文案与自适应图标）。
- **Linux 适配（`x86_64` / `arm64` `.tar.gz`）**：
  - 支持 `xrandr` 多屏枚举、`xdotool` 键鼠/文本/快捷键注入、`import` / `scrot` / `grim` WS JPEG 远控推流（`linux-ws-jpeg`）与 `gnome-screenshot` / `scrot` / `xfce4-screenshooter` / `grim+slurp` 交互式截图。
- **Windows 权限状态徽标、UIPI 光标校验与单实例锁**：
  - 桌面端顶栏新增运行权限标注（`管理员运行` / `普通权限` + 黄色 `!` 悬浮提示），非管理员模式下明确提醒 UIPI 可能导致高权限窗口点击失效。
  - AI 操控点击后校验真实系统光标位移（偏差 > 25px 立即报错并提示管理员权限）；新增画面无变化 5 轮 / 连续点击被拦截 3 次自动中止熔断器，且 `key`/`mouse_move` 不再误清零拦截计数，避免浪费 Token。
  - 桌面端新增 `lanbridge.lock` 排他单实例锁，防止重复启动造成端口漂移（`8787` / `8789`）与权限状态不一致。
- **全平台 CI 发布与 R2 镜像**：恢复 Windows / macOS（`arm64` + `x86_64`）/ Linux（`x86_64` + `arm64`）五端构建、端到端服务端冒烟测试、`SHA256SUMS.txt` 校验与 Cloudflare R2 自动镜像。

## [v2.0.0] - 2026-12-30

### 全面切换 Rust v2 架构（Windows 首发正式版）
> **说明**：本次 `v2.0.0` 为 Rust v2 架构首个正式版，**先发布 Windows（`win64.zip`）**；macOS / Linux 原生远控（ScreenCaptureKit 回调）、交互式截图覆盖层与计算机操控 helper 将在后续 `v2.x` 版本中补齐并恢复多端发布。

- **纯 Rust 核心与低内存桌面壳**：基于 `axum` + `rusqlite`（完全兼容 v1.x 数据库）+ `rust-embed` + `arboard` + Tauri 2 重构桌面端（`LanBridge.exe`）与无头服务端（`lanbridge-server.exe`）；大文件采用零缓冲直写分片上传（`.lanbridge-part` + `done.bin`），支持 HTTP Range 断点下载与 `batch-zip`。
- **内置 120–180Hz 高刷 WebRTC 远控 + 完整 WS 兜底**：进程内集成 `native/rust-rtc`（Windows WGC/DXGI 采集 + MediaFoundation H.264 硬件编码 + UDP），自带 HMAC-SHA256 PIN 鉴权、Local Root CA HTTPS 伴随服务（395 天 SAN 证书）与局域网/Tailscale 发现；修复 WS 兜底空壳协议（`ping`/`pong`、`0x4B` `StretchBlt` JPEG 推流、多屏键鼠/文本/切屏/画质），并支持 **WS → WebRTC 无缝自动升级**与冷启动超时防误判。
- **原生 Win32 截图、标注与 WinRT OCR**：实现框选截图覆盖层（矩形/椭圆/箭头/画笔/马赛克/序号/文字、6 色、撤销重做、4× 放大镜、`Ctrl+S` 保存、`[ − ] 4px [ + ]` 及滚轮 `1..24px` 粗细调节、`10px` 缩放手柄）、`Windows.Media.Ocr` 可编辑预览弹窗（确认后再复制同步），以及 `Ctrl+1` 前台不隐藏/后台不弹出主窗口行为。
- **原生 Computer Use、多模型配置、Codex OAuth 与 Token 用量统计**：
  - 集成零 Node.js 内嵌 Windows 原生 helper（UI Automation、OCR、输入与透明覆盖层）、多模型配置管理、自定义系统提示词与 OpenAI Codex OAuth 登录。
  - 兼容 OpenAI Compatible / Anthropic / OpenAI Codex 三协议，支持自然语言定时任务（并发互斥排队、重启跳过过期周期）与任务执行历史。
  - **新增 Token 用量统计**：无论手动发起还是定时任务，结束后均在最终回复、执行记录及 `summary` 中输出 `本次消耗 Token：总量（输入 · 输出）`（接口未返回时明确提示）。
- **桌面 UI 精简与重设计**：采用双栏 App Shell（概览 / 远程桌面 / AI 操控 / 偏好设置），内置离线 SVG 二维码弹窗，移除冗余的引擎小字、侧栏底部截图按钮和版本字样。

## [v1.12.12] - 2026-12-29

### 新增 macOS 原生窗口吸附截图与悬停显示优化
- **接入 Quartz 窗口枚举**：此前 `enumerate_snappable_windows()` 仅实现了 Windows 分支，macOS 上一直只有全屏兜底。现改为通过 `CGWindowListCopyWindowInfo` 按 Z-order 枚举真实应用窗口，自动过滤自身进程、系统覆盖层（Dock/控制中心/菜单栏/WindowManager/Spotlight 等）、透明/离屏窗口、无标题全屏 Finder 桌面层、细条与重复矩形。
- **悬停高亮与角标防遮挡**：鼠标在同一窗口内移动跳过重复重绘，停在空白桌面时保持暗色蒙版不闪白；在 `_bright_cv` 上绘制 `2px` 内描边保证贴边/最大化窗口四边可见；`y1 < 34` 时角标画在 `_bright_cv` 内防止被子控件遮挡；角标展示真实 Retina 输出像素尺寸并按中文宽度估算底框。

## [v1.12.11] - 2026-12-29

### 修复 macOS Retina 截图发糊问题（保留原生全分辨率）
- **原因**：`v1.12.7` 引入快速屏幕采集时，macOS 遮罩直接调用了 `grab_screen(target_size=(vw, vh))`，在采集阶段就把 Retina 原生像素（例如 `3024×1964`）缩成 1× 逻辑点（`1512×982`），丢掉了 75% 的像素；后续保存、复制、标注、OCR 和长截图首帧全部从模糊的 1× 图中裁剪。
- **修复**：采集阶段保留完整原生 Retina 像素缓冲（`hires_screen`），仅单独降采样一份 `raw_screen` 用于遮罩界面快速预览；裁剪、保存、剪贴板复制、OCR 以及标注烘焙（矩形、箭头、马赛克、步骤编号、文字）均按缩放倍率在原生分辨率上绘制。
- **长截图同步清晰**：macOS 滚动长截图逐帧采集改为保留完整原生 Retina 分辨率（`target_size=None`），与首帧一致。

## [v1.12.10] - 2026-12-29

### macOS 截图防弹出、权限检测与零拷贝拖拽优化
- **彻底拦截 `ReopenApplication` 弹出主窗口**：在 macOS 截图进行中及结束后 0.8s 内忽略 `schedule_show` / `_bring_to_front` / `OnShow`；主窗口即使处于最小化或跨桌面空间也会先收起；遮罩通过 `NSWindow.makeKeyAndOrderFront_` + `NSScreenSaverWindowLevel` 置顶聚焦。
- **截图前屏幕录制权限检测**：解决 ad-hoc 覆盖更新后旧授权失效导致「只能截到桌面壁纸」却无提示的问题，未授权时直接引导调用「重置并授权」。
- **零拷贝拖拽视口提速**：macOS 打开截图时仅上传一次亮色底图纹理，拖动/移动/缩放选区期间不再调用 `PIL.crop()` / `ImageTk.PhotoImage()` / `bbox()`，显著提升拖动流畅度。

## [v1.12.9] - 2026-12-29

### macOS 截图不再弹出主窗口
- **原因**：截图遮罩需要获取键盘焦点，macOS 激活应用时会把 LanBridge 主窗口一起带到前台，看起来就是"先弹出主界面再隐藏"。
- **修复**：在其他应用中按 `Control+1` 时，屏幕采集完成后、应用激活前先收起主窗口；截图完成或取消后自动隐藏 LanBridge，焦点回到你原来的应用（可直接 `Cmd+V` 粘贴）。下次通过 Dock 或 `Cmd+Tab` 回到 LanBridge 时主窗口自动恢复。
- 如果截图前你本来就在看 LanBridge 主窗口，则保持原样不隐藏；OCR 结果窗口等后续弹窗也不会被误隐藏。

## [v1.12.8] - 2026-12-28

### 修复 macOS 滚动长截图黑屏、无法滚动与按钮样式异常
- **修复黑屏与无法滚动**：Tkinter `-transparentcolor` 仅在 Windows 生效，macOS Aqua 会把整块选区画成不透明纯黑并拦截所有滚轮事件。现改为在选区外围绘制 4 条 `2px` 蓝色细边框，选区内部完全无遮挡、可正常滚动且不污染逐帧拼接画面。
- **修复长截图悬浮面板按钮样式**：将 `另存为`、`取消`、`完成长截图` 三个 `tk.Button` 替换为跨平台 `_HudBtn`（基于 `tk.Label`），配合 `PingFang SC` / `Menlo` 字体，在 macOS 下正确显示深色底与高对比度文字。

## [v1.12.7] - 2026-12-28

### macOS 截图秒开、无闪烁
- **去掉 screencapture 子进程**：Pillow 在 macOS 上每次截图都会启动 `screencapture`、写 Retina PNG 到磁盘再解码（约 300~700ms）。现改为进程内 Quartz `CGDisplayCreateImage` 直接读取帧缓冲（失败时自动回退），长截图逐帧采集同样走快速通道。
- **图像处理提速约 10 倍**：Retina 缩放改为整数倍 `reduce`，暗色遮罩改为查表变换，本地基准从 48ms 降至 4.7ms。
- **热键响应更快**：macOS `Control+1` 改为独立 15ms 轮询并立即执行，不再等待 60ms 通用队列；启动时后台预热 Quartz，首次截图无导入卡顿。
- **消除打开时闪烁**：遮罩窗口先以全透明映射并预设最终尺寸，暗色截图绘制完成后再显示并获取焦点，不再先闪黑屏或默认小窗。

## [v1.12.6] - 2026-12-28

### 桌面端偏好设置重设计（固定顶栏/底栏 + 平滑滚动）
- **紧凑固定高度 + 上下滑动**：将设置页重构为固定顶栏（`← 返回` / `偏好设置`）、平滑滚动内容区（支持 Windows 滚轮、macOS 触控板、Linux 滚轮，溢出时自动显示滚动条）与固定底栏（`软件版本` / `检查更新`），合并「保存目录 + 监听端口」为单一分组卡片，Windows/macOS 窗口高度稳定控制在 `560~576px`。
- **修复 macOS 设置中「配置模型」按钮被挤出看不见**：调整 `AI 操控模型` 行布局，优先从右侧固定 `配置模型` 按钮并对模型名徽标做长度截断，同时为模型配置弹窗增加屏幕高度边界保护，确保在小屏 Mac 上按钮始终清晰可见。

## [v1.12.5] - 2026-12-28

### macOS 设置面板与截图体验全面修复
- **修复设置页底部内容被裁剪**：`_fit_window_height` 主动取活跃面板实际高度、在 macOS 上增加 Cocoa 标题栏/边距补偿并限制不超过屏幕高度，切换至设置页后补一次异步二次测量，确保底部版本与检查更新卡片完整显示。
- **修复截图打开时全屏发白（没有变灰）**：在 macOS / Linux（无单窗口吸附列表）下不再自动高亮「全屏」区域盖住暗色遮罩，打开即呈现清晰 42% 深灰遮罩 + 顶部提示「按住拖拽框选截图区域 · Esc 取消」。
- **修复截图底部工具栏按钮白底白字看不清**：将截图工具栏与属性栏的全部 `tk.Button` 替换为跨平台 `_ChipBtn`（基于 `tk.Label`），配合 `PingFang SC` / `Menlo` 字体，在 macOS Aqua 下准确呈现深色底 + 高对比度文字。
- **优化截图拖拽流畅度**：截图底图改为 `RGB` 减少 25% 内存拷贝，并对 120Hz 触控板/鼠标移动拖拽做 16ms 合帧节流，显著降低 macOS 截图卡顿。

## [v1.12.4] - 2026-12-28

### Windows WGC（DWM 合成采集）双后端支持
- **新增 WGC（Windows Graphics Capture）后端**：基于 `windows` 原生 WinRT `CreateFreeThreaded` 无锁帧池与 D3D11 VideoProcessor GPU 转换；默认去黄色隐私边框（`SetIsBorderRequired(false)`）、原生采集真实系统光标、原生支持跨显卡笔记本 / HDR / 帧生成及 DX12 全屏游戏切屏，消除 `DXGI_ERROR_ACCESS_LOST` 导致的画面卡顿。
- **自动回退与设置开关**：默认采用 `自动` 模式（WGC 优先，不支持或连续异常自动回退 DXGI）；桌面端「设置」新增 `采集引擎` 分段开关（`自动 / WGC / DXGI`），并同步支持 `LANBRIDGE_CAPTURE_BACKEND` 环境变量覆盖与 `/health` 状态上报。
- **CI 稳定性**：放宽 `test_playwright_bridge.py` 中 `#aiFrameImage` 可见性等待超时（4s → 12s），避免 `macos-15-intel` 偶发抖动。

## [v1.12.3] - 2026-12-28

### 修复 macOS 按下 `Control+1` 崩溃（`PyEval_RestoreThread` / `SIGABRT`）
- **彻底移除 Carbon 回调重入 Python/Tkinter**：`native/mac_sck.swift` 中的 `macHotKeyEventHandler` 不再直接回调 Python `CFUNCTYPE`（此前在 `Tcl_DoOneEvent` 事件分发栈中重入 Python 触发 CPython 3.13 `PyEval_RestoreThread` 致命崩溃），改为仅在原生侧原子累加触发计数，由主线程 UI 轮询循环安全消费。
- **跨线程/热键调度全量走 `_ui_cb_queue`**：`schedule_screenshot`、`schedule_show`、`schedule_exit` 均改为投递至线程安全的 Python 队列，在干净的主线程上下文执行，杜绝后台线程或事件钩子直接调用 `root.after()` 破坏 `_tkinter` GIL 状态。

## [v1.12.2] - 2026-12-28

### macOS 全局截图快捷键修复
- **macOS `Control+1` 全局热键支持**：在 `native/mac_sck.swift` 中接入 Carbon `RegisterEventHotKey`（免辅助功能/输入监控权限，支持安全输入场景），并在 `GlobalHotkeyManager` 中增加 Quartz `CGEventTapCreate` 自动回退（兼容源码运行或 Carbon 异常场景）。
- **设置项与启动联动**：修复 macOS 启动时未调用 `hotkey_mgr.start()` 及设置页隐藏快捷键开关的问题；若被系统「调度中心 → 切换到桌面 1」占用，会提示具体排查路径。
- **Retina 截图覆盖层适配**：按逻辑像素尺寸创建截图遮罩（修复 Retina 屏 2× 放大错位），后台触发时自动将应用切至前台接收鼠键事件，并补齐 macOS `Command+Z/Y/S` 与右键取消快捷键。

## [v1.12.1] - 2026-12-26

### 工程结构重构与维护
- **模块化目录重构**：将原有平铺根目录的 39 个 Python 模块归类至 `src/{core,desktop,remote,ai}/`，原生引擎移至 `native/`（`rust-rtc/`、`mac_sck.swift`），前端资源移至 `web/`，构建与 Windows 脚本移至 `scripts/`，根目录仅保留入口 `launcher.py` 与项目元数据。
- **清理冗余配置与测试稳定性**：移除已废弃的 `Dockerfile` 及 README 部署段，修复 macOS `DialogApiTests` 临时目录 SQLite 清理竞争；包含 `v1.12.0` 的全部功能与《三角洲》DXGI 远控卡死自动重建修复。
- 同步更新 `build_release.py`、GitHub Actions 五大平台发布流程与 `pyproject.toml`，全量 223 项单元测试及打包冒烟验证通过。

## [v1.12.0] - 2026-12-26

### AI 定时任务（自然语言自动化）
- **一句话创建定时任务（`cron_utils.py`、`ai_scheduler.py`、`static/js/ai_schedules.js`）**：在手机与网页「远程桌面 → AI 操控面板」工具栏新增 **`定时`** 标签。输入自然语言（如「帮我每 30 分钟打开微信看看 V2 交流群聊了一些什么」），AI 自动拟定简短标题、整理标准化执行指令并转换为标准 5 段 Cron 表达式。
- **后台常驻自动执行与互斥排队**：宿主机服务启动后自动守护调度，关闭网页仍按时触发；支持并发互斥排队（已有 AI 任务运行时不抢占键鼠）、启停开关、立即执行与执行记录回看（每任务保留最近 20 条 AI 执行摘要），重启后自动跳过已错过的历史周期不堆积补跑。
- **双模式修改（改时间 + 改内容）**：任务卡片「修改」弹窗提供 **`一句话修改`**（自然语言告诉 AI 只改时间、只改内容或一起改）与 **`手动编辑`**（直接修改标题、执行指令与 Cron 表达式并附常用快捷周期），兼容 OpenAI 兼容接口、Anthropic、Gemini 与 Codex OAuth 模型。

### AI 操控与登录体验升级
- **直连 Codex 浏览器 OAuth 登录（`chatgpt_auth.py`）**：支持个人与 Team 工作区直接通过浏览器授权登录并自动刷新 Token，无需安装或打包 Codex CLI。
- **历史指令确认重跑与精简指令栏**：支持从对话历史确认并重新执行指令，将操作权限切换按钮移至发送前，界面更清爽。
- **修复全屏游戏切换导致的远控画面卡死（`rust-rtc`）**：启动 DX12/全屏游戏（如《三角洲行动》）触发 `DXGI_ERROR_ACCESS_LOST` 时，不再吞掉重建错误并停留在旧帧；支持失败或连续失效自动完整重建 D3D11/DXGI 抓屏与编码管线，并检测同一显示器的分辨率与刷新率变化。

## [v1.11.3] - 2026-12-23

### AI 长任务与断线恢复

- **长任务默认不限步数**。精简模式和经典模式分别取消了 40 步和 200 步的默认上限。任务可以一直执行到模型确认完成。仍支持手动停止、自定义步数限制和防空转检测。
- **模型临时掉线后自动重试**。主模型连接中断、请求超时、服务暂时不可用或流式回复提前断开时，任务会保留当前进度。首次失败后，每次等待 30 秒再请求，最多重试 5 次。第 5 次重试仍失败才结束任务。连接恢复后，下一次断线重新计数。
- **恢复时重新观察桌面**。重试规划时会重新截图，丢弃中断的回复，不重复执行已完成的操作。重试不占用任务步数。手机端可以看到重试次数，等待期间也能随时停止。

升级后重启电脑端 LanBridge 即可生效，无需修改默认配置。密钥错误、权限不足等需要修改配置的问题仍会直接提示。

## [v1.11.2] - 2026-12-23

> 本版本是 `v1.11.x` 系列首个公开发布的五大平台正式版，完整包含 `v1.11.0` 与 `v1.11.1` 的手机 AI 精简执行回路、OCR 编号定位、微信发消息技能与长页面滚动防振荡优化，并新增以下核心升级：

### 超大文件直写流式上传重构（`upload_manager.py`、`app.py`、`static/js/app.js`）
- **单文件直写零合并**：接收端不再落地数万个独立分片小文件，直接将分片按偏移量写入目标目录隐藏临时文件（`.<文件名>.<id>.lanbridge-part`），上传完成瞬时 `os.replace` 原子重命名，磁盘写入量从 3 倍降至 1 倍，彻底消除上传数十 GB 大文件时的电脑卡顿。
- **自适应大分片与原始二进制流**：桌面端按文件大小自动选择 `4–32 MB` 分片（如 33 GB 文件由约 3.38 万次请求降至约 1,988 次），改用 `PUT application/octet-stream` 原始流直写，跳过 multipart 解析与整片内存缓冲，SQLite 状态更新节流至 10 秒/次；移动端保持 `512 KB`（>2 GB 时 `2 MB`）稳定分片，并新增上传前磁盘余量检查（空间不足返回 `507`）与 15 秒空闲超时机制。
- **O(1) 二进制续传日志**：改用追加写入的 `done.bin` 索引记录已完成分片，断点续传恢复与状态查询不再遍历海量分片文件，同时兼容旧版分片目录会话。

### 手机网页状态面板与发布稳定性
- 手机 AI 面板新增执行引擎状态条，实时显示网页 DOM、Windows UIA、macOS Accessibility 和截图坐标回退的优先顺序；页面显示 Freefall 流式规划、独立决策后端和全屏上下文状态，模型记录区分流式回复与完整回复。
- 修复 Windows 打包版 `--self-test-updater` 退出时等待并发镜像测速线程导致的长时间挂起问题，确保五大平台 CI 冒烟测试快速稳定通过。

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
