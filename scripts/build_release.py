import argparse
import hashlib
import io
import os
import platform
import plistlib
import shutil
import subprocess
import sys
import tarfile
import time
import zipfile

ROOT_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def _src_paths() -> list[str]:
    return [
        ROOT_DIR,
        os.path.join(ROOT_DIR, "src", "core"),
        os.path.join(ROOT_DIR, "src", "desktop"),
        os.path.join(ROOT_DIR, "src", "remote"),
        os.path.join(ROOT_DIR, "src", "ai"),
    ]


def _pyinstaller_path_args() -> list[str]:
    args: list[str] = []
    for p in _src_paths():
        args.extend(["--paths", p])
    return args


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def normalize_arch() -> str:
    raw = (platform.machine() or "x86_64").lower()
    if raw in ("aarch64", "arm64"):
        return "arm64"
    if raw in ("x86_64", "amd64"):
        return "x86_64"
    return raw


def playwright_args():
    """Bundle the build platform's own driver and preserve execute permission."""
    import playwright

    node = "node.exe" if sys.platform == "win32" else "node"
    path = os.path.join(os.path.dirname(playwright.__file__), "driver", node)
    if not os.path.isfile(path):
        raise RuntimeError(f"Missing Playwright driver: {path}")
    return ["--collect-data", "playwright", "--add-binary", f"{path}{os.pathsep}playwright/driver"]


def build_windows(version: str, release_dir: str, dist_dir: str):
    for p in _src_paths():
        if p not in sys.path:
            sys.path.insert(0, p)
    from tray import ensure_tray_icon_file

    ico_path = ensure_tray_icon_file(os.path.join(ROOT_DIR, "web", "static", "lanbridge.ico"))
    rtc_bin = os.path.join(ROOT_DIR, "bin", "lanbridge-rtc.exe")
    cargo_manifest = os.path.join(ROOT_DIR, "native", "rust-rtc", "Cargo.toml")
    if not os.path.isfile(rtc_bin) and os.path.isfile(cargo_manifest) and shutil.which("cargo"):
        print("Building native Rust 60FPS WebRTC engine (lanbridge-rtc)...")
        subprocess.check_call(["cargo", "build", "--release", "--manifest-path", cargo_manifest], cwd=ROOT_DIR)
        built_rtc = os.path.join(ROOT_DIR, "native", "rust-rtc", "target", "release", "lanbridge-rtc.exe")
        if os.path.isfile(built_rtc):
            os.makedirs(os.path.dirname(rtc_bin), exist_ok=True)
            shutil.copy2(built_rtc, rtc_bin)

    cmd = [
        sys.executable,
        "-m",
        "PyInstaller",
        "--noconfirm",
        "--clean",
        "--onefile",
        "--windowed",
        "--name",
        "LanBridge",
        "--icon",
        ico_path,
        *_pyinstaller_path_args(),
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'web', 'templates')}{os.pathsep}templates",
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'web', 'static')}{os.pathsep}static",
        "--collect-data",
        "certifi",
    ]
    if os.path.isfile(rtc_bin):
        cmd.extend(["--add-binary", f"{rtc_bin}{os.pathsep}bin"])
    cmd.extend([
        "--hidden-import",
        "win32timezone",
        "--hidden-import",
        "win32com.shell.shell",
        "--hidden-import",
        "win32security",
        "--hidden-import",
        "win32event",
        "--hidden-import",
        "win32api",
        "--hidden-import",
        "win32gui",
        "--hidden-import",
        "win32process",
        "--hidden-import",
        "win32con",
        *playwright_args(),
        "--collect-submodules",
        "lb_freefall",
        "--hidden-import",
        "uiautomation",
        "--collect-binaries",
        "uiautomation",
        "--hidden-import",
        "comtypes",
        "--exclude-module",
        "numpy",
        "--exclude-module",
        "cv2",
        "--exclude-module",
        "onnxruntime",
        "--exclude-module",
        "rapidocr_onnxruntime",
        "--exclude-module",
        "PySide6",
        "--exclude-module",
        "matplotlib",
        "--exclude-module",
        "scipy",
        os.path.join(ROOT_DIR, "launcher.py"),
    ])
    print("Running PyInstaller (Windows):", " ".join(cmd))
    subprocess.check_call(cmd, cwd=ROOT_DIR)

    exe_path = os.path.join(dist_dir, "LanBridge.exe")
    if not os.path.isfile(exe_path):
        raise RuntimeError(f"Expected executable not found: {exe_path}")

    zip_name = f"LanBridge-{version}-win64.zip"
    zip_path = os.path.join(release_dir, zip_name)

    quick_start = (
        f"LanBridge {version} (Windows 免安装便携版)\r\n"
        "==========================================\r\n\r\n"
        "1. 双击 LanBridge.exe 即可启动服务（无需安装 Python，内置 Rust 60FPS WebRTC 硬件加速内核）。\r\n"
        "2. 弹窗中会显示局域网访问地址（如 http://192.168.x.x:8787）、外网 Tailscale 直连地址与远程控制 PIN 码：\r\n"
        "   在 Mac / iPad / iPhone / 其他设备浏览器打开该地址，即可实时同步剪贴板、断点续传大文件，\r\n"
        "   或输入 PIN 码一键开启 60 FPS WebRTC 网页远程桌面操控（支持虚拟触控板、双指缩放滚轮与中文直输）。\r\n"
        "3. 按 Ctrl+1 可随时触发快捷截图（支持窗口自动吸附、形状/箭头/铅笔/序号/马赛克标注、\r\n"
        "   鼠标滚轮长截图拼接与 OCR 文字识别），完成后自动复制到系统剪贴板并同步到网页端。\r\n"
        "4. 关闭主窗口会自动隐藏到右下角系统托盘继续在后台运行；\r\n"
        "   右键托盘图标可选择「打开」或「退出」。\r\n"
        "5. 上传的文件默认自动保存在本机 Downloads\\LanBridge 目录（可在面板随时更改目录）。\r\n"
        "6. 如其他设备首次无法访问或 WebRTC 被防火墙拦截，请右键「放行防火墙8787端口」脚本选择以管理员身份运行（自动放行 TCP 8787 与 UDP 18788）。\r\n"
    )

    fw_script = os.path.join(ROOT_DIR, "scripts", "windows", "放行防火墙8787端口(如Mac连不上请右键管理员运行).bat")
    license_file = os.path.join(ROOT_DIR, "LICENSE")

    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.write(exe_path, arcname="LanBridge/LanBridge.exe")
        if os.path.isfile(fw_script):
            zf.write(fw_script, arcname="LanBridge/放行防火墙8787端口(如Mac连不上请右键管理员运行).bat")
        if os.path.isfile(license_file):
            zf.write(license_file, arcname="LanBridge/LICENSE")
        zf.writestr("LanBridge/使用说明.txt", quick_start.encode("utf-8-sig"))

    return zip_path, zip_name


def _generate_macos_icns(build_dir: str) -> str:
    """Render high-resolution 1024px iconset using Pillow and compile to .icns via iconutil."""
    from PIL import Image, ImageDraw

    base_size = 1024
    img = Image.new("RGBA", (base_size, base_size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)

    # macOS Big Sur / Sequoia squircle-proportioned dark tile (#0F172A)
    pad = 96
    draw.rounded_rectangle(
        [pad, pad, base_size - pad, base_size - pad],
        radius=190,
        fill=(15, 23, 42, 255),
    )

    # Crisp dual-link motif (Signal Blue + Pure White)
    draw.rounded_rectangle(
        [230, 384, 624, 640],
        radius=128,
        outline=(59, 130, 246, 255),
        width=76,
    )
    draw.rounded_rectangle(
        [400, 384, 794, 640],
        radius=128,
        outline=(255, 255, 255, 255),
        width=76,
    )

    iconset_dir = os.path.join(build_dir, "LanBridge.iconset")
    os.makedirs(iconset_dir, exist_ok=True)

    specs = [
        ("icon_16x16.png", 16),
        ("icon_16x16@2x.png", 32),
        ("icon_32x32.png", 32),
        ("icon_32x32@2x.png", 64),
        ("icon_128x128.png", 128),
        ("icon_128x128@2x.png", 256),
        ("icon_256x256.png", 256),
        ("icon_256x256@2x.png", 512),
        ("icon_512x512.png", 512),
        ("icon_512x512@2x.png", 1024),
    ]
    for fname, px in specs:
        resized = img.resize((px, px), Image.Resampling.LANCZOS)
        resized.save(os.path.join(iconset_dir, fname), format="PNG")

    icns_path = os.path.join(build_dir, "LanBridge.icns")
    subprocess.check_call(["iconutil", "-c", "icns", iconset_dir, "-o", icns_path])
    return icns_path


def build_macos(version: str, release_dir: str, dist_dir: str, build_dir: str):
    arch = normalize_arch()
    os.makedirs(build_dir, exist_ok=True)
    icns_path = _generate_macos_icns(build_dir)

    sck_swift = os.path.join(ROOT_DIR, "native", "mac_sck.swift")
    sck_dylib = os.path.join(ROOT_DIR, "bin", "liblanbridge_sck.dylib")
    if os.path.isfile(sck_swift):
        os.makedirs(os.path.dirname(sck_dylib), exist_ok=True)
        target_triple = f"{arch}-apple-macos12.3"
        print(f"Compiling native macOS 60FPS ScreenCaptureKit + VideoToolbox H.264 engine ({target_triple})...")
        subprocess.check_call(
            [
                "swiftc",
                "-O",
                "-swift-version",
                "5",
                "-emit-library",
                "-target",
                target_triple,
                "-framework",
                "ScreenCaptureKit",
                "-framework",
                "VideoToolbox",
                "-framework",
                "CoreMedia",
                "-framework",
                "CoreVideo",
                "-framework",
                "CoreGraphics",
                "-framework",
                "ApplicationServices",
                "-framework",
                "Carbon",
                "-framework",
                "Foundation",
                sck_swift,
                "-o",
                sck_dylib,
            ],
            cwd=ROOT_DIR,
        )
        subprocess.check_call(["codesign", "--force", "--sign", "-", sck_dylib])

    rtc_dylib = os.path.join(ROOT_DIR, "bin", "liblanbridge_rtc_lib.dylib")
    rtc_manifest = os.path.join(ROOT_DIR, "native", "rust-rtc", "Cargo.toml")
    if not os.path.isfile(rtc_dylib) and os.path.isfile(rtc_manifest):
        os.makedirs(os.path.dirname(rtc_dylib), exist_ok=True)
        print(f"Compiling native macOS in-process Rust WebRTC engine ({arch})...")
        subprocess.check_call(
            ["cargo", "build", "--release", "--lib", "--manifest-path", rtc_manifest],
            cwd=ROOT_DIR,
        )
        built_rtc = os.path.join(ROOT_DIR, "native", "rust-rtc", "target", "release", "liblanbridge_rtc_lib.dylib")
        if os.path.isfile(built_rtc):
            shutil.copy2(built_rtc, rtc_dylib)
    if os.path.isfile(rtc_dylib):
        subprocess.check_call(["codesign", "--force", "--sign", "-", rtc_dylib])

    cmd = [
        sys.executable,
        "-m",
        "PyInstaller",
        "--noconfirm",
        "--clean",
        "--onedir",
        "--windowed",
        "--name",
        "LanBridge",
        "--icon",
        icns_path,
        "--osx-bundle-identifier",
        "com.lanbridge.app",
        *_pyinstaller_path_args(),
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'web', 'templates')}{os.pathsep}templates",
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'web', 'static')}{os.pathsep}static",
    ]
    if os.path.isfile(sck_dylib):
        cmd.extend(["--add-binary", f"{sck_dylib}{os.pathsep}bin"])
    if os.path.isfile(rtc_dylib):
        cmd.extend(["--add-binary", f"{rtc_dylib}{os.pathsep}bin"])
    cmd.extend([
        "--collect-data",
        "certifi",
        *playwright_args(),
        "--collect-submodules",
        "lb_freefall",
        "--hidden-import",
        "Quartz",
        os.path.join(ROOT_DIR, "launcher.py"),
    ])
    print(f"Running PyInstaller (macOS {arch}):", " ".join(cmd))
    subprocess.check_call(cmd, cwd=ROOT_DIR)

    app_bundle = os.path.join(dist_dir, "LanBridge.app")
    if not os.path.isdir(app_bundle):
        raise RuntimeError(f"Expected macOS app bundle not found: {app_bundle}")

    # Polish Info.plist for Retina displays & clean bundle version
    info_plist_path = os.path.join(app_bundle, "Contents", "Info.plist")
    if os.path.isfile(info_plist_path):
        with open(info_plist_path, "rb") as f:
            plist_data = plistlib.load(f)
        clean_ver = version.lstrip("v") or "1.4.0"
        plist_data["CFBundleDisplayName"] = "LanBridge"
        plist_data["CFBundleName"] = "LanBridge"
        plist_data["CFBundleShortVersionString"] = clean_ver
        plist_data["CFBundleVersion"] = clean_ver
        plist_data["NSHighResolutionCapable"] = True
        with open(info_plist_path, "wb") as f:
            plistlib.dump(plist_data, f)

    # Ad-hoc sign the .app bundle (required on Apple Silicon arm64)
    subprocess.check_call(["codesign", "--force", "--deep", "--sign", "-", app_bundle])

    # Stage DMG folder with LanBridge.app + /Applications drag-drop symlink + README
    dmg_stage = os.path.join(build_dir, "dmg_stage")
    shutil.rmtree(dmg_stage, ignore_errors=True)
    os.makedirs(dmg_stage, exist_ok=True)

    # MUST preserve symlinks inside .app bundle so Framework layout & codesign stay valid!
    shutil.copytree(app_bundle, os.path.join(dmg_stage, "LanBridge.app"), symlinks=True)
    os.symlink("/Applications", os.path.join(dmg_stage, "Applications"))

    mac_readme = (
        f"LanBridge {version} (macOS {arch})\n"
        "==========================================\n\n"
        "1. 安装方式：将 LanBridge.app 拖入右侧 Applications（应用程序）文件夹即可。\n\n"
        "2. 首次打开提示「无法验证开发者 / 已损坏」的放行方法：\n"
        "   由于本开源项目未购买苹果 $99/年商业公证证书，首次打开如遇拦截，\n"
        "   打开「终端 (Terminal)」执行以下一行命令即可永久放行：\n\n"
        "   xattr -cr /Applications/LanBridge.app\n\n"
        "3. 使用说明：\n"
        "   - 打开后会自动监听 Mac 的 Cmd+C 剪贴板（文字 + 截图），并提供局域网 Web 地址。\n"
        "   - 上传的文件默认自动保存在 ~/Downloads/LanBridge（可在面板随时更改目录）。\n"
        "   - 点击左上角红色关闭按钮会隐藏窗口并在后台继续运行；点击程序坞 (Dock) 图标可重新唤出。\n"
    )
    with open(os.path.join(dmg_stage, "首次打开说明.txt"), "w", encoding="utf-8") as f:
        f.write(mac_readme)

    license_file = os.path.join(ROOT_DIR, "LICENSE")
    if os.path.isfile(license_file):
        shutil.copy2(license_file, os.path.join(dmg_stage, "LICENSE"))

    dmg_name = f"LanBridge-{version}-macos-{arch}.dmg"
    dmg_path = os.path.join(release_dir, dmg_name)
    if os.path.exists(dmg_path):
        os.remove(dmg_path)

    # Retry hdiutil up to 3 times in case Spotlight briefly locks dmg_stage on macOS CI
    last_err = None
    for attempt in range(3):
        try:
            subprocess.check_call(
                [
                    "hdiutil",
                    "create",
                    "-volname",
                    f"LanBridge {version}",
                    "-srcfolder",
                    dmg_stage,
                    "-ov",
                    "-format",
                    "UDZO",
                    dmg_path,
                ]
            )
            last_err = None
            break
        except subprocess.CalledProcessError as e:
            last_err = e
            time.sleep(2)
    if last_err is not None:
        raise last_err

    return dmg_path, dmg_name


def build_linux(version: str, release_dir: str, dist_dir: str):
    arch = normalize_arch()
    cmd = [
        sys.executable,
        "-m",
        "PyInstaller",
        "--noconfirm",
        "--clean",
        "--onefile",
        "--name",
        "LanBridge",
        *_pyinstaller_path_args(),
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'web', 'templates')}{os.pathsep}templates",
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'web', 'static')}{os.pathsep}static",
        "--collect-data",
        "certifi",
        *playwright_args(),
        "--collect-submodules",
        "lb_freefall",
        os.path.join(ROOT_DIR, "launcher.py"),
    ]
    print(f"Running PyInstaller (Linux {arch}):", " ".join(cmd))
    subprocess.check_call(cmd, cwd=ROOT_DIR)

    bin_path = os.path.join(dist_dir, "LanBridge")
    if not os.path.isfile(bin_path):
        raise RuntimeError(f"Expected binary not found: {bin_path}")
    os.chmod(bin_path, 0o755)

    tar_name = f"LanBridge-{version}-linux-{arch}.tar.gz"
    tar_path = os.path.join(release_dir, tar_name)

    install_systemd = """#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$DIR/LanBridge"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
UNIT_FILE="$UNIT_DIR/lanbridge.service"

chmod +x "$BIN"
mkdir -p "$UNIT_DIR"

cat > "$UNIT_FILE" <<EOF
[Unit]
Description=LanBridge LAN Clipboard & File Transfer Service
After=network-online.target

[Service]
Type=simple
WorkingDirectory=$DIR
ExecStart=$BIN --cli --port 8787
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable --now lanbridge.service
echo "LanBridge systemd user service installed and started!"
echo "Check status with: systemctl --user status lanbridge.service"
"""

    quick_start = (
        f"LanBridge {version} (Linux {arch} 独立免安装版)\n"
        "==========================================\n\n"
        "1. 赋予执行权限并启动：\n"
        "   chmod +x ./LanBridge\n"
        "   ./LanBridge --cli          # 终端/服务器模式（无界面）\n"
        "   ./LanBridge                # 桌面环境自动弹出图形控制面板（无桌面自动回落 CLI）\n\n"
        "2. 桌面环境自动监听本机 Ctrl+C（可选安装其一）：\n"
        "   - Wayland: sudo apt install wl-clipboard\n"
        "   - X11    : sudo apt install xclip\n"
        "   （未安装或无桌面服务器模式也可正常使用网页剪贴板同步与大文件断点续传）\n\n"
        "3. 配置开机自启（systemd 用户服务）：\n"
        "   bash ./install-systemd.sh\n\n"
        "4. 防火墙放行 8787 端口（如有启用 ufw/firewalld）：\n"
        "   sudo ufw allow 8787/tcp\n"
    )

    license_file = os.path.join(ROOT_DIR, "LICENSE")

    def add_text_file(tf: tarfile.TarFile, arcname: str, text: str, mode: int = 0o644):
        raw = text.encode("utf-8")
        info = tarfile.TarInfo(name=arcname)
        info.size = len(raw)
        info.mode = mode
        tf.addfile(info, io.BytesIO(raw))

    with tarfile.open(tar_path, "w:gz") as tf:
        tf.add(bin_path, arcname="LanBridge/LanBridge")
        add_text_file(tf, "LanBridge/install-systemd.sh", install_systemd, mode=0o755)
        add_text_file(tf, "LanBridge/README.txt", quick_start, mode=0o644)
        if os.path.isfile(license_file):
            tf.add(license_file, arcname="LanBridge/LICENSE")

    return tar_path, tar_name


def _stamp_version_file(version: str):
    ver_tag = version if version.startswith("v") else f"v{version}"
    ver_file = os.path.join(ROOT_DIR, "src", "core", "version.py")
    content = f'APP_VERSION = "{ver_tag}"\nGITHUB_REPO = "wangchangkui/lanbridge"\n'
    with open(ver_file, "w", encoding="utf-8") as f:
        f.write(content)


def main():
    parser = argparse.ArgumentParser(
        description="Build standalone Windows / macOS (.dmg) / Linux release for LanBridge"
    )
    parser.add_argument("--version", default="v1.12.12", help="Release version tag, e.g. v1.12.12")
    args = parser.parse_args()
    version = args.version.strip()
    _stamp_version_file(version)

    dist_dir = os.path.join(ROOT_DIR, "dist")
    build_dir = os.path.join(ROOT_DIR, "build")
    release_dir = os.path.join(ROOT_DIR, "release")
    shutil.rmtree(dist_dir, ignore_errors=True)
    shutil.rmtree(build_dir, ignore_errors=True)
    os.makedirs(release_dir, exist_ok=True)

    if sys.platform == "win32":
        pkg_path, pkg_name = build_windows(version, release_dir, dist_dir)
        sums_name = "SHA256SUMS-win64.txt"
    elif sys.platform == "darwin":
        pkg_path, pkg_name = build_macos(version, release_dir, dist_dir, build_dir)
        sums_name = f"SHA256SUMS-macos-{normalize_arch()}.txt"
    elif sys.platform.startswith("linux"):
        pkg_path, pkg_name = build_linux(version, release_dir, dist_dir)
        sums_name = f"SHA256SUMS-linux-{normalize_arch()}.txt"
    else:
        raise RuntimeError(f"Unsupported build platform: {sys.platform}")

    checksum = sha256_file(pkg_path)
    sums_path = os.path.join(release_dir, sums_name)
    with open(sums_path, "w", encoding="utf-8") as f:
        f.write(f"{checksum}  {pkg_name}\n")

    size_mb = os.path.getsize(pkg_path) / (1024 * 1024)
    print("\nRelease built successfully:")
    print(f"  PACKAGE : {pkg_path} ({size_mb:.2f} MB)")
    print(f"  SHA-256 : {checksum}")


if __name__ == "__main__":
    main()
