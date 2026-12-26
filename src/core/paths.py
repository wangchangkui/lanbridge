import os
import sys


PROJECT_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def is_frozen() -> bool:
    """Return True when running from a PyInstaller bundled executable."""
    return bool(getattr(sys, "frozen", False))


def get_resource_dir() -> str:
    """Directory holding bundled static assets (templates/, static/)."""
    if is_frozen():
        return getattr(sys, "_MEIPASS", os.path.dirname(sys.executable))
    web_dir = os.path.join(PROJECT_ROOT, "web")
    return web_dir if os.path.isdir(web_dir) else PROJECT_ROOT


def get_app_dir() -> str:
    """Writable application directory for logs and persistent state."""
    if is_frozen():
        # On macOS, /Applications/LanBridge.app (or a mounted .dmg) may be read-only;
        # use ~/Library/Application Support/LanBridge instead.
        if sys.platform == "darwin":
            support_dir = os.path.join(
                os.path.expanduser("~"), "Library", "Application Support", "LanBridge"
            )
            os.makedirs(support_dir, exist_ok=True)
            return support_dir
        return os.path.dirname(os.path.abspath(sys.executable))
    return PROJECT_ROOT


def get_data_dir() -> str:
    env_dir = os.environ.get("LANBRIDGE_DATA_DIR", "").strip()
    if env_dir:
        return env_dir
    return os.path.join(get_app_dir(), "data")


def get_default_save_dir() -> str:
    env_dir = os.environ.get("LANBRIDGE_SAVE_DIR", "").strip()
    if env_dir:
        return env_dir
    home = os.path.expanduser("~")
    if home and os.path.isdir(home):
        candidate = os.path.join(home, "Downloads", "LanBridge")
        try:
            os.makedirs(candidate, exist_ok=True)
            return candidate
        except OSError:
            pass
    return os.path.join(get_data_dir(), "files")
