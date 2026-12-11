import argparse
import hashlib
import io
import os
import platform
import shutil
import subprocess
import sys
import tarfile
import zipfile

ROOT_DIR = os.path.dirname(os.path.abspath(__file__))


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def build_windows(version: str, release_dir: str, dist_dir: str):
    sys.path.insert(0, ROOT_DIR)
    from tray import ensure_tray_icon_file

    ico_path = ensure_tray_icon_file(os.path.join(ROOT_DIR, "static", "lanbridge.ico"))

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
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'templates')}{os.pathsep}templates",
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'static')}{os.pathsep}static",
        "--hidden-import",
        "win32timezone",
        os.path.join(ROOT_DIR, "launcher.py"),
    ]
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
        "1. 双击 LanBridge.exe 即可启动服务（无需安装 Python）。\r\n"
        "2. 弹窗中会显示局域网访问地址（例如 http://192.168.x.x:8787），\r\n"
        "   在 Mac / iPhone / 其他设备浏览器打开该地址即可同步剪贴板与传输大文件。\r\n"
        "3. 关闭主窗口会自动隐藏到右下角系统托盘继续在后台运行；\r\n"
        "   右键托盘图标可选择「打开」或「退出」。\r\n"
        "4. 如 Mac 首次无法访问，请右键「放行防火墙8787端口」脚本选择以管理员身份运行。\r\n"
        "5. 剪贴板数据与上传文件保存在同级 data\\ 目录下，纯本地局域网运行，不经过任何云端。\r\n"
    )

    fw_script = os.path.join(ROOT_DIR, "放行防火墙8787端口(如Mac连不上请右键管理员运行).bat")
    license_file = os.path.join(ROOT_DIR, "LICENSE")

    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.write(exe_path, arcname="LanBridge/LanBridge.exe")
        if os.path.isfile(fw_script):
            zf.write(fw_script, arcname="LanBridge/放行防火墙8787端口(如Mac连不上请右键管理员运行).bat")
        if os.path.isfile(license_file):
            zf.write(license_file, arcname="LanBridge/LICENSE")
        zf.writestr("LanBridge/使用说明.txt", quick_start.encode("utf-8-sig"))

    return zip_path, zip_name


def normalize_linux_arch() -> str:
    raw = (platform.machine() or "x86_64").lower()
    if raw in ("aarch64", "arm64"):
        return "arm64"
    if raw in ("x86_64", "amd64"):
        return "x86_64"
    return raw


def build_linux(version: str, release_dir: str, dist_dir: str):
    arch = normalize_linux_arch()
    cmd = [
        sys.executable,
        "-m",
        "PyInstaller",
        "--noconfirm",
        "--clean",
        "--onefile",
        "--name",
        "LanBridge",
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'templates')}{os.pathsep}templates",
        "--add-data",
        f"{os.path.join(ROOT_DIR, 'static')}{os.pathsep}static",
        os.path.join(ROOT_DIR, "launcher.py"),
    ]
    print("Running PyInstaller (Linux):", " ".join(cmd))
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


def main():
    parser = argparse.ArgumentParser(description="Build standalone Windows/Linux release for LanBridge")
    parser.add_argument("--version", default="v1.1.0", help="Release version tag, e.g. v1.1.0")
    args = parser.parse_args()
    version = args.version.strip()

    dist_dir = os.path.join(ROOT_DIR, "dist")
    build_dir = os.path.join(ROOT_DIR, "build")
    release_dir = os.path.join(ROOT_DIR, "release")
    shutil.rmtree(dist_dir, ignore_errors=True)
    shutil.rmtree(build_dir, ignore_errors=True)
    os.makedirs(release_dir, exist_ok=True)

    if sys.platform == "win32":
        pkg_path, pkg_name = build_windows(version, release_dir, dist_dir)
        sums_name = "SHA256SUMS-win64.txt"
    elif sys.platform.startswith("linux"):
        pkg_path, pkg_name = build_linux(version, release_dir, dist_dir)
        sums_name = f"SHA256SUMS-linux-{normalize_linux_arch()}.txt"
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
