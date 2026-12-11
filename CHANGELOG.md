# Changelog

All notable changes to **LanBridge** will be documented in this file.

## [v1.0.0] - 2026-12-11

### Added
- **双向剪贴板实时同步**：Windows 原生监听 `Ctrl+C`（支持纯文本、PixPin / Snipaste / 系统截图及资源管理器图片文件复制），通过 SSE 实时推送到 Mac / 手机网页，SQLite 持久化保留近 100 条（置顶项长期保留）。
- **反向写回 Windows**：Mac / 浏览器支持直接 `Cmd+V` 粘贴文字或截图，可自动写回 Windows 系统剪贴板（内置防循环去重）。
- **大文件分片断点续传**：4 MB 分片 + 3 并发传输，支持暂停/继续/断网重选续传、HTTP `Range` (`206`) 断点续传下载与多文件 `.zip` 打包下载。
- **截图预览缩放器**：支持滚轮缩放（25%–600%）、`1:1` 原始像素大小查看、双击缩放切换、拖拽平移与双指捏合缩放。
- **断线主动重连**：SSE 心跳看门狗 + 服务重启/休眠唤醒自动重连与全量补同步。
- **Windows 原生桌面面板与托盘**：关闭窗口自动隐藏到右下角系统托盘（右键仅「打开 / 退出」），面板内集中管理剪贴板监听、自动写回与开机静默自启（`--silent`）。
- **独立免安装 Release 构建**：支持 PyInstaller 单文件打包 `LanBridge.exe` 与 GitHub Actions 自动发布 Release。
