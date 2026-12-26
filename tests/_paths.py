"""Register repository root and src/* sub-layers on sys.path for standalone test discovery."""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
for candidate in (ROOT, ROOT / "src" / "core", ROOT / "src" / "desktop", ROOT / "src" / "remote", ROOT / "src" / "ai"):
    s = str(candidate)
    if s not in sys.path:
        sys.path.insert(0, s)
