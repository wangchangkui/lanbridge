import os
import sys


def is_frozen() -> bool:
    """Return True when running from a PyInstaller bundled executable."""
    return bool(getattr(sys, "frozen", False))


def get_resource_dir() -> str:
    """Directory holding bundled static assets (templates/, static/)."""
    if is_frozen():
        return getattr(sys, "_MEIPASS", os.path.dirname(sys.executable))
    return os.path.dirname(os.path.abspath(__file__))


def get_app_dir() -> str:
    """Writable directory next to the executable (or source root) for persistent data."""
    if is_frozen():
        return os.path.dirname(os.path.abspath(sys.executable))
    return os.path.dirname(os.path.abspath(__file__))


def get_data_dir() -> str:
    env_dir = os.environ.get("LANBRIDGE_DATA_DIR", "").strip()
    if env_dir:
        return env_dir
    return os.path.join(get_app_dir(), "data")
