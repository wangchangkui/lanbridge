import argparse
import hashlib
import os
import shutil
import subprocess
import sys
import zipfile

ROOT_DIR = os.path.dirname(os.path.abspath(__file__))


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def main():
    parser = argparse.ArgumentParser(description="Build standalone Windows release for LanBridge")
    parser.add_argument("--version", default="v1.0.0", help="Release version tag, e.g. v1.0.0")
    args = parser.parse_args()
    version = args.version.strip()

    # Ensure tray icon exists before bundling
    sys.path.insert(0, ROOT_DIR)
    from tray import ensure_tray_icon_file

    ico_path = ensure_tray_icon_file(os.path.join(ROOT_DIR, "static", "lanbridge.ico"))

    dist_dir = os.path.join(ROOT_DIR, "dist")
    build_dir = os.path.join(ROOT_DIR, "build")
    release_dir = os.path.join(ROOT_DIR, "release")
    shutil.rmtree(dist_dir, ignore_errors=True)
    shutil.rmtree(build_dir, ignore_errors=True)
    os.makedirs(release_dir, exist_ok=True)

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

    print("Running PyInstaller:", " ".join(cmd))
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

    checksum = sha256_file(zip_path)
    sums_path = os.path.join(release_dir, "SHA256SUMS.txt")
    with open(sums_path, "w", encoding="utf-8") as f:
        f.write(f"{checksum}  {zip_name}\n")

    size_mb = os.path.getsize(zip_path) / (1024 * 1024)
    print(f"\nRelease built successfully:")
    print(f"  ZIP     : {zip_path} ({size_mb:.2f} MB)")
    print(f"  SHA-256 : {checksum}")


if __name__ == "__main__":
    main()
