<div align="center">

<img src="./docs/images/lanbridge-cover.jpg" width="100%" alt="LanBridge · 手机发指令，电脑来执行。AI 远程桌面、双向剪贴板和大文件续传" />

**[访问官网](https://lanbridge.cc.cd/)**　·　**[下载安装包](https://lanbridge.cc.cd/#download)**　·　**[AI 操控演示](https://lanbridge.cc.cd/#ai)**　·　[更新日志](./CHANGELOG.md)　·　[反馈问题](https://github.com/wangchangkui/lanbridge/issues)

[![最新正式版](https://img.shields.io/github/v/release/wangchangkui/lanbridge?label=Release&color=2563eb)](https://github.com/wangchangkui/lanbridge/releases/latest)
[![构建状态](https://img.shields.io/github/actions/workflow/status/wangchangkui/lanbridge/release.yml?label=Build)](https://github.com/wangchangkui/lanbridge/actions/workflows/release.yml)
[![Apache 2.0](https://img.shields.io/badge/License-Apache%202.0-40516b)](./LICENSE)

</div>

**LanBridge 让手机、平板和另一台电脑通过浏览器连接你的电脑。** 在电脑上复制一张截图，手机就能查看。把视频从手机传到电脑，断线后还能接着传。需要操作桌面时，你可以用触屏控制鼠标，也可以用文字或语音给 AI 下达任务。

只在被连接的电脑上安装 LanBridge。**传文件、同步剪贴板和手动远控都不需要配置 AI。**

> **[v1.12.0](https://github.com/wangchangkui/lanbridge/releases/tag/v1.12.0) 新增 AI 定时任务（自动化）与 Codex OAuth 直连**。在 AI 面板「定时」标签用一句话创建 Cron 定时任务（如每 30 分钟查看微信群聊并总结），支持自然语言或手动修改时间与内容、后台常驻自动执行与执行记录回看；同时支持浏览器 OAuth 直连 Codex 和历史指令一键重跑。升级后请刷新手机网页并重启电脑端。

[安装与连接](#安装与连接) · [手机 AI 操控](#手机-ai-操控) · [常用功能](#常用功能) · [数据与权限](#数据与权限) · [常见问题](#常见问题) · [开发与部署](#开发与部署)

## 安装与连接

### 1. 在电脑上选择安装包

[官网下载页](https://lanbridge.cc.cd/#download) 和 [GitHub Releases](https://github.com/wangchangkui/lanbridge/releases/latest) 提供相同的发布文件。安装包已包含运行环境，无需另外安装 Python。

| 主机系统 | 选择的文件后缀 | 怎样启动 |
| --- | --- | --- |
| [Windows 10 / 11](https://lanbridge.cc.cd/#windows) | `win64.zip` | 解压到固定目录，双击 `LanBridge.exe` |
| [macOS · Apple 芯片](https://lanbridge.cc.cd/#mac) | `macos-arm64.dmg` | 打开镜像，将 LanBridge 拖到「应用程序」 |
| [macOS · Intel](https://lanbridge.cc.cd/#mac) | `macos-x86_64.dmg` | 打开镜像，将 LanBridge 拖到「应用程序」 |
| [Linux · x86_64](https://lanbridge.cc.cd/#linux) | `linux-x86_64.tar.gz` | 解压，进入 `LanBridge` 目录运行 `./LanBridge` |
| [Linux · ARM64](https://lanbridge.cc.cd/#linux) | `linux-arm64.tar.gz` | 适用于 ARM64 设备，无桌面环境运行 `./LanBridge --cli` |

Mac 用户可在苹果菜单的「关于本机」中查看芯片类型。如需校验，下载同一版本的 `SHA256SUMS.txt`，用 `Get-FileHash`（Windows）、`shasum -a 256`（macOS）或 `sha256sum`（Linux）计算安装包摘要，与文件中对应行比对。

### 2. 用手机或另一台电脑连接

1. 让两台设备加入同一个**可信局域网**。启动 LanBridge，确认主面板显示「运行中」。
2. 在主机点击「在浏览器打开」→「扫码 / 外网」，用手机扫码。也可在另一台设备的浏览器中输入面板上的完整局域网地址，如 `http://192.168.1.20:8787`。请使用你自己电脑显示的地址。
3. 在主机复制一句话，检查网页「剪贴板流」中是否出现。手机上传文件时，电脑默认将文件保存到 `~/Downloads/LanBridge`，可以在主面板打开或更改接收目录。

> **使用范围**　远控 PIN 用于远程桌面和手机 AI 操控。能访问工作台的设备也可能看到剪贴板和文件，请勿将服务端口直接开放到公网。异地访问可让两台设备加入同一 [Tailscale](https://tailscale.com/download) 私有网络，使用面板上显示的 Tailscale 地址。

## 手机 AI 操控

假设电脑上开着工作日历，你想查周五的会议时间。配置好模型后，在手机「远程桌面」中输入电脑显示的 PIN，切换到 **AI**，试试这条指令。

> 查一下周五的设计评审会几点开始，告诉我时间和地点。只查看，不修改日程。

<p align="center">
  <a href="https://lanbridge.cc.cd/#ai"><img src="./docs/images/showcase-ai.png" width="560" alt="AI 远程桌面示例。日历显示周五 14:30 的设计评审会，下面是操作记录和模型输出" /></a>
  <br />
  <sub>用 v1.10.0 远控界面和示例日历展示操作流程。<a href="https://lanbridge.cc.cd/#ai">查看分步演示</a></sub>
</p>

### 第一次设置

1. **在电脑上配置视觉模型。** 打开「设置」→「AI 操控模型」→「配置模型」。点「新增配置」可以保留原有模型。选好模型后，点击「测试连接」和「保存并启用」。
   - **ChatGPT 订阅**　选择「Codex OAuth」→「登录 ChatGPT」。在系统浏览器完成授权，选择个人或 Team / Business 工作区，返回软件选择模型。无需安装 Codex 或填写 API Key。可用模型和用量以工作区的 Codex 权限及额度为准，点击「测试连接」验证。
   - **其他模型**　选择 OpenAI 兼容接口或 Anthropic，填写 Base URL、模型名称和所需的 API Key。可使用支持图片输入的本地或远程模型。
2. **选择目标窗口。** 切到目标显示器，把要操作的网页或应用放到前台。需要登录时，请先自行登录。
3. **输入或说出任务。** 点「发送」，或在支持麦克风的浏览器里按住说话。任务进行中可以点「暂停」「继续」，也能直接「补充」指令。点「停止」可接管电脑。
4. **检查结果。** 「对话」显示消息和当前状态，点「记录」查看操作步骤、模型输出和点击位置。列表可以单独滑动，横屏手机会把对话放在桌面右侧。

订阅模式参考 [Hermes 的 Codex 浏览器登录](https://github.com/NousResearch/hermes-agent/blob/main/hermes_cli/auth_codex_browser.py)。登录时请保持本机 1455 端口空闲。授权页面可能显示 Codex，确认是本人在 LanBridge 发起的登录后再继续。授权完成后回到 LanBridge 测试连接并保存。旧版内置 Codex 的登录需重新授权。此方式依赖 Codex 客户端接口，接口及工作区权限可能变化。

点账号名称可添加、切换工作区或退出当前账号。LanBridge 独立保存凭据，在请求前按需续期。Windows 使用当前用户的系统加密保护，macOS 和 Linux 使用仅当前用户可访问的凭据文件。退出会影响使用该账号的所有模型配置，不影响另外安装的 Codex 或 Hermes。不会自动切换到其他账号或 API Key。

测试连接仅发送简短文本。执行任务时，指令和截图通过 HTTPS 直接发送给 OpenAI，桌面操作和权限确认由 LanBridge 处理。

### 对话与快捷操作

- **重新执行**　在「对话」中找到之前发过的指令，或点「记录」旁的时钟图标查看「历史对话」。点击指令旁的回转箭头，核对原文后点「确定」，就会在当前屏幕上发起新任务。输入框里的草稿会保留。任务运行或暂停时不能重发，已隐藏或截断的指令也不能重发。历史沿用当前对话的保留范围，最多 12 条消息，闲置 30 分钟、开启新对话或重启服务后清空。
- **追问和纠正**　比如先问「周五有什么会议」，再问「第二场在哪个会议室」。执行中发「改查下周五」或按住麦克风说出补充指令，会取消旧回复并重新观察画面。已经执行的操作不会撤销。语音中断后可点「继续」。
- **快捷**　点「往下滚」「下一个标签页」等按钮，或直接输入对应文字。电脑会核对前台窗口后执行，无需模型。滚动后 15 秒内可在同一窗口说「再来一点」。Linux 需要 X11 和 `xdotool`，面板会检测这两项条件。
- **经验**　完成任务后，点「经验」检查名称、目标及步骤提示，再点「保存这次经验」。下次点已保存的经验，按需修改目标后发送。程序会重新定位控件，不保存点击坐标或自动重放按键。请勿把隐私内容写进经验。
- **对话设置**　点右侧调节图标。默认启用「屏幕感知」，在操作后和等待期间用本机缩略图判断画面变化，稳定后提前继续。打开「新对话」会清空当前消息和操作记录，保留已保存的经验。
- **显示完整对话**　新安装默认关闭。在「对话设置」开启后，新指令和回复按原文显示，近期消息原文也会用于主模型的后续请求。此选项按浏览器和访问地址保存。旧版已经替换的消息无法恢复。关闭会清空当前对话与操作记录，手动保存的经验仍以明文保存在电脑上。模型调试日志继续脱敏。
- **双模型复核**　默认仅使用主模型。需要复核时，在电脑上添加另一个已配置的视觉模型，切回主模型标签，在「辅助模型」下拉框选中第二个模型，保存。手机可在对话设置中关闭或重新开启复核。辅助模型只核对局部截图，不执行操作。连接失败时由主模型接手。

> [!IMPORTANT]
> 输入框与「发送」之间的按钮显示当前操作权限，点击可切换。默认「逐次确认」，遇到发送、删除等确认请求时，可以「允许这次」或「取消任务」。**「全部允许」会立即放行当前待确认的操作，并影响这台电脑上所有已授权的设备，重启后仍然有效。** 系统权限、网站登录和验证码仍需本人处理。

<details>
<summary><strong>模型怎样定位网页按钮和桌面控件？</strong></summary>

- **网页**　安装包包含 Playwright 驱动，使用电脑上已有的 Edge、Chrome 或 Chromium。默认打开独立的 `ai-browser` 用户目录，首次使用需要单独登录。已连接的网页可按可见控件、表格行及分组定位，也支持内嵌页面和开放的 Shadow DOM。
- **桌面应用**　Windows 使用 UI Automation，macOS 使用辅助功能接口。模型结合前台应用、焦点和窗口状态定位目标。前台窗口变化或控件编号过期时，会重新观察画面。
- **坐标校准**　主模型默认自动校准。本次服务运行期间首次用该配置分析屏幕时，程序会额外请求一次模型，发送一张本地生成的三色测试图。校准不包含桌面或指令，不点击鼠标。外部接口可能按请求计费。三个中心点能一致匹配时，程序复用测出的坐标单位。未通过时暂用 0–1000，五分钟后在下次任务重试。可在电脑端「AI 远程操控模型 → 高级设置」手动指定单位，旧版手动设置会保留。
- **计划与复查**　模型按目标列出检查点。程序保存已核实的进度、关键发现、近期失败及待核实结果，并对比操作前后的窗口、焦点、控件、整屏缩略图和目标区域。勾选等可读状态会重新查询。完成依据不足时会再观察，仍无法确认时返回原因。可在「记录 → 模型输出」查看校准结果、检查点进度、电脑复查和恢复策略。
- **Freefall 流式规划和独立决策**　主模型支持 OpenAI 兼容接口、Anthropic 和 Gemini 的 SSE 流。流式片段由固定版本的 Freefall StreamGuard 去重和检查顺序，完整 JSON 通过校验后才会进入执行器。规划中的检查点只在内存任务队列中预览，取消、截断、画面切换或重复片段都会丢弃旧动作。独立决策器在连续查不到新资料时选择换方法，并在实际操作后的 done 前单独核实结果。设置中可选择跟随主模型，或只使用本地规则。决策器只读整屏，不拥有输入通道。画面变化检测使用 [Freefall ChangeGate](https://github.com/walidboulanouar/freefall/blob/67d375713405aab12cea4bc5eadab121d822af71/src/freefall/capture/gate.py)，流式校验和决策协议来源固定在同一提交的 [StreamGuard](https://github.com/walidboulanouar/freefall/blob/67d375713405aab12cea4bc5eadab121d822af71/src/freefall/brain/stream_guard.py) 与 [StructuredDecider](https://github.com/walidboulanouar/freefall/blob/67d375713405aab12cea4bc5eadab121d822af71/src/freefall/decide/structured.py)，见 [MIT 许可](./lb_freefall/LICENSE)。任务规划和输入执行由 LanBridge 负责。
- **截图定位**　主模型每轮规划都会看到所选显示器的完整画面，最长边上限为 3840 像素。优先使用当前页面或系统的可定位控件，同名时需核实所属行或控件编号。视觉定位会由程序计算目标框中心，放大检查边界和落点。复核失败后，优先重新查找控件，必要时从整屏重新定位，再用局部图核对。连续三次复核不通过，任务会暂停，这三次都不会点击。可以补充目标位置或调整画面后点「继续」。
- **回看截图**　在「记录」点「截图」打开最近一步，或点步骤旁的「看图」。画面来自该步发给模型的图片。橙圈是模型建议点，青色虚线框是放大范围，绿点表示复核通过，实际操作结果看图下的记录。点「标记」可隐藏标记，点「＋」后可滑动检查细节。有局部图时可以切换「局部复核」或「放大阅读」。两块局部图从上到下对应整屏框 1、2。只执行本机快捷操作的步骤没有模型截图。
- **任务进度**　精简模式和经典模式默认都不限制总步数（`agent.max_steps` 为 `0`）。长任务可以持续执行，保留重复操作检测和 120 秒确认超时，你也可以随时手动停止。经典模式下，模型可通过 `find_control` 查找控件，`inspect` 查看局部，`recall` 回看同一任务中的步骤。
- **断线恢复**　主模型临时掉线后，每次等待 30 秒再重试，最多重试 5 次。重新规划时会刷新截图，重试不占用任务步数。手机端会显示重试进度，等待期间也可以停止任务。

详见 [任务执行](./ai_agent.py)、[计划与复查](./agent_workflow.py)、[网页控制](./playwright_bridge.py)、[桌面控件](./ui_automation.py)、[自动校准](./coordinate_calibration.py)、[坐标复核](./click_grounding.py) 和 [任务上下文](./agent_context.py)。控件编号与网页文档优先的设计参考了 [Windows-MCP](https://github.com/CursorTouch/Windows-MCP)。

</details>

### Windows 启动与权限

对于「打开桌面上的某应用，启动某游戏」这样的明确指令，Windows 端会先按名称匹配桌面、开始菜单快捷方式或注册的应用。多个同名入口指向不同目标时会暂停。第二阶段核实独立前台窗口，只有启动器、下载页或更新页时不会直接报告成功。

Windows 电脑端「设置」显示 LanBridge 当前的系统权限。控制以管理员身份启动的应用时，点击「以管理员身份重启」，在电脑上确认 Windows 提示，再用手机重连。取消提示会保留原服务。管理员模式会扩大已授权设备的操作范围，请保护好远控 PIN。退出后正常启动可恢复普通权限。手机的「全部允许」只管理 LanBridge 内部确认，不会代替 Windows 授权，也不能保证能控制安全桌面或受保护的程序。

## 常用功能

| 想做什么 | 怎样使用 |
| --- | --- |
| 在设备间复制文字和截图 | 主机复制，网页查看。也可以把内容粘贴到网页发送给主机。保留最近 100 条未置顶记录，置顶项单独保留。 |
| 把手机视频传到电脑 | 在网页选择文件，或从另一台电脑拖入文件。网络中断后重选同一文件即可续传。支持多文件打包下载。 |
| 手动操作电脑 | 进入「远程桌面」，选择触控板或直点模式，可用双指滚动、缩放，输入中文或切换显示器。Windows 和 macOS 的 WebRTC 模式最高支持 60 FPS，实际表现取决于硬件和网络。 |
| 截图、标注和提取文字 | Windows 按 `Ctrl + 1` 框选区域，添加箭头、序号或马赛克。滚动长截图可拼接页面，本地 OCR 可提取、编辑或导出文字。 |

<details>
<summary><strong>查看网页工作台和桌面设置</strong></summary>

![局域网剪贴板与文件传输](./docs/images/showcase-web.png)

![桌面主面板与偏好设置](./docs/images/showcase-desktop.png)

</details>

<details>
<summary><strong>查看 Windows 截图工具和快捷键</strong></summary>

![截图标注工具栏](./docs/images/showcase-screenshot.png)

| 操作 | 作用 |
| --- | --- |
| `Ctrl + 1`，单击窗口或拖拽 | 吸附窗口或自由框选，可拖动边缘微调 |
| 滚动鼠标滚轮 | 标注时调整线条宽度，长截图模式下滚动拼接 |
| `Ctrl + Z` / `Ctrl + Y` | 撤销 / 重做 |
| `Ctrl + S` | 另存为图片 |
| `Enter` 或双击选区 | 完成并复制到剪贴板 |
| `Esc` | 退出截图 |

![滚动长截图与本地 OCR](./docs/images/showcase-longshot-ocr.png)

</details>

## 数据与权限

| 使用场景 | 数据去向 |
| --- | --- |
| 局域网工作台 | 文件和剪贴板内容在设备与主机之间传输。项目官网只提供介绍、示例和下载入口。 |
| AI 操控 | 主模型会收到任务指令、所选显示器的完整截图、应用信息、可见控件标签、近期对话和本次选用的经验提示。开启双模型时，辅助模型会收到局部截图和待核对的问题。使用外部服务时，数据会离开局域网，调用可能产生费用。请先隐藏敏感内容。 |
| 对话与经验 | 对话按浏览器和访问地址分组，最近 12 条消息暂存在电脑内存，闲置 30 分钟后过期，服务重启后清空。手动保存的经验保存在电脑数据库中。更换浏览器、访问地址或清除网站数据后将无法从原入口访问。 |
| AI 记录截图 | 仅当前任务的发起会话可按需查看。电脑端最多暂存 64 MiB 图片，超出时按步骤淘汰最早的图片。开始新任务、清空对话、对话过期或服务重启会清除截图。密码框获得焦点时不保留该步截图。图片可能包含屏幕上其他窗口的内容，请注意隐私。 |
| 语音输入 | 优先使用浏览器语音识别。不可用时，主机可能依次尝试已配置的兼容转写接口，包括其他模型配置，Windows 还可以尝试本机识别。如不希望提交录音，使用文字输入。 |
| 本机存储 | 剪贴板历史和模型配置保存在主机数据目录。独立 AI 浏览器会保留登录状态。任务步骤和模型输出保存在内存，新任务或服务重启会清空。请妥善保管数据目录，勿上传其中的数据库、证书或浏览器资料。 |

## 常见问题

**手机能打开官网，为什么连不上自己的电脑？**

请使用电脑面板上的地址或二维码。检查主机是否在运行、端口是否正确，以及访客 Wi-Fi 是否隔离了设备。默认 HTTP 端口为 `8787`，实际端口以主面板为准。

**手机没有 AI 按钮，或者语音不可用？**

升级主机后刷新手机页面，重新连接远程桌面。网页使用[麦克风](https://developer.mozilla.org/zh-CN/docs/Web/API/MediaDevices/getUserMedia)通常需要浏览器认可的安全连接和麦克风权限。使用主机提供的 HTTPS 地址并核实证书。如无法确认连接可信，请改用文字输入。

**Mac 能看到画面却不能点击？**

在「系统设置 → 隐私与安全性」检查 LanBridge 的[录屏](https://support.apple.com/zh-cn/guide/mac-help/mchld6aa7d23/mac)和[辅助功能](https://support.apple.com/zh-cn/guide/mac-help/mh43185/mac)权限。前者允许查看画面，后者允许键鼠操作。修改后彻底退出并重开应用。

**Linux 服务器能否控制桌面？**

纯命令行或标准 Docker 容器适合运行网页工作台和文件服务。远控和桌面 AI 操作依赖可用的图形会话、屏幕捕获与输入能力。Linux 桌面同步系统剪贴板时，Wayland 需要 `wl-clipboard`，X11 可选 `xclip` 或 `xsel`，其中 `xsel` 仅处理文字。

## 开发与部署

<details>
<summary><strong>从源码启动、运行测试和打包</strong></summary>

发布工作流使用 Python 3.13。以下命令以 macOS 和 Linux 为例。

```sh
git clone https://github.com/wangchangkui/lanbridge.git
cd lanbridge
python -m venv .venv
# macOS / Linux
source .venv/bin/activate
# Windows PowerShell 中改用 .\.venv\Scripts\Activate.ps1
python -m pip install -r requirements.txt
python launcher.py
```

- 无界面启动使用 `python launcher.py --cli --port 8787`。
- 运行测试使用 `python -m unittest discover -s tests -v`。网页集成测试使用独立的本地浏览器实例。
- 构建当前平台安装包，先运行 `python -m pip install -r requirements-build.txt`，再执行 `python build_release.py --version v1.11.3`。Windows 和 macOS 原生远控组件还需要对应平台的构建工具链。
- 推送 `v*` 标签会触发 [GitHub Actions](./.github/workflows/release.yml) 的多平台构建、测试和发布流程。产物包括五个安装包和 `SHA256SUMS.txt`。

</details>

<details>
<summary><strong>Docker 与持久化目录</strong></summary>

在仓库根目录运行。下例只将端口绑定到本机，供本机访问 `http://127.0.0.1:8787`。需要局域网访问时，请根据自己的可信网络设置绑定地址和访问范围。

```sh
docker build -t lanbridge .
docker run -d --name lanbridge --restart unless-stopped \
  -p 127.0.0.1:8787:8787 \
  -e LANBRIDGE_SAVE_DIR=/data/files \
  -v lanbridge-data:/data lanbridge
```

`LANBRIDGE_DATA_DIR` 指定数据目录，`LANBRIDGE_SAVE_DIR` 指定默认接收目录。Docker 镜像使用 `/data` 存储数据。macOS 安装版的默认数据目录在 `~/Library/Application Support/LanBridge/data`。备份时请同时检查实际接收目录。

</details>

[Apache License 2.0](./LICENSE) · [版本记录](./CHANGELOG.md) · [提交问题](https://github.com/wangchangkui/lanbridge/issues)
