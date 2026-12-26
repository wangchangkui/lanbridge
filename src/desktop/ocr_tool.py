from __future__ import annotations

import base64
import importlib
import io
import os
import queue
import re
import subprocess
import sys
import tempfile
import threading
import time
try:
    import tkinter as tk
    from tkinter import filedialog
except Exception:
    tk = None  # type: ignore
    filedialog = None  # type: ignore
from typing import Any, Callable, List, Optional, Tuple

from PIL import Image, ImageOps, ImageTk

_RAPID_OCR_LOCK = threading.Lock()
_RAPID_OCR_INSTANCE: Any = None
_RAPID_OCR_UNAVAILABLE = False

# Strip artificial spaces inserted between CJK characters / fullwidth punctuation by WinRT OCR
_CJK_SPACE_RE = re.compile(
    r"(?<=[\u4e00-\u9fff\u3000-\u303f\uff00-\uffef])[ \t]+(?=[\u4e00-\u9fff\u3000-\u303f\uff00-\uffef])"
)


def _preprocess_for_ocr(img: Image.Image) -> Image.Image:
    """
    Normalize image to RGB, upscale small 1x UI crops with Lanczos for higher CJK glyph fidelity,
    and add a quiet white margin so characters touching selection edges are not clipped by detectors.
    """
    rgb = img.convert("RGB")
    w, h = rgb.size
    if w <= 0 or h <= 0:
        return rgb

    # Upscale small crops (e.g. 9pt desktop UI text) while capping max dimension to keep inference fast
    if min(w, h) < 180 and max(w, h) < 1200:
        scale = 2.0
    elif min(w, h) < 640 and max(w, h) < 1600:
        scale = 1.5
    else:
        scale = 1.0

    if scale > 1.0:
        rgb = rgb.resize(
            (max(1, int(round(w * scale))), max(1, int(round(h * scale)))),
            Image.Resampling.LANCZOS,
        )

    return ImageOps.expand(rgb, border=16, fill=(255, 255, 255))


def _get_rapid_ocr() -> Any:
    """Dynamically load RapidOCR (PaddleOCR ONNX) if installed in the Python environment."""
    global _RAPID_OCR_INSTANCE, _RAPID_OCR_UNAVAILABLE
    if _RAPID_OCR_UNAVAILABLE:
        return None
    if _RAPID_OCR_INSTANCE is not None:
        return _RAPID_OCR_INSTANCE

    with _RAPID_OCR_LOCK:
        if _RAPID_OCR_INSTANCE is not None:
            return _RAPID_OCR_INSTANCE
        if _RAPID_OCR_UNAVAILABLE:
            return None
        try:
            mod = importlib.import_module("rapidocr_onnxruntime")
            cls = getattr(mod, "RapidOCR")
            _RAPID_OCR_INSTANCE = cls()
            return _RAPID_OCR_INSTANCE
        except Exception:
            _RAPID_OCR_UNAVAILABLE = True
            return None


def _group_ocr_boxes_to_lines(raw_items: List[Any]) -> str:
    """
    Group quadrilateral OCR bounding boxes into natural reading lines (top-to-bottom,
    then left-to-right within the same horizontal baseline).
    """
    parsed = []
    for item in raw_items:
        if not item or len(item) < 2:
            continue
        box, text = item[0], str(item[1] or "").strip()
        if not text:
            continue
        try:
            xs = [float(pt[0]) for pt in box]
            ys = [float(pt[1]) for pt in box]
            left_x = min(xs)
            top_y = min(ys)
            bot_y = max(ys)
            cy = (top_y + bot_y) * 0.5
            lh = max(8.0, bot_y - top_y)
            parsed.append({"left_x": left_x, "cy": cy, "lh": lh, "text": text})
        except Exception:
            parsed.append({"left_x": 0.0, "cy": 0.0, "lh": 16.0, "text": text})

    if not parsed:
        return ""

    parsed.sort(key=lambda d: (d["cy"], d["left_x"]))

    lines: List[List[dict]] = []
    for entry in parsed:
        placed = False
        for line in reversed(lines[-3:]):
            avg_cy = sum(x["cy"] for x in line) / len(line)
            avg_lh = sum(x["lh"] for x in line) / len(line)
            tol = max(entry["lh"], avg_lh) * 0.55
            if abs(entry["cy"] - avg_cy) <= tol:
                line.append(entry)
                placed = True
                break
        if not placed:
            lines.append([entry])

    lines.sort(key=lambda ln: sum(x["cy"] for x in ln) / len(ln))
    out_lines: List[str] = []
    for line in lines:
        line.sort(key=lambda x: x["left_x"])
        out_lines.append("  ".join(x["text"] for x in line))
    return "\n".join(out_lines).strip()


def _ocr_with_rapidocr(img: Image.Image) -> Optional[str]:
    engine = _get_rapid_ocr()
    if engine is None:
        return None
    prepared = _preprocess_for_ocr(img)
    buf = io.BytesIO()
    prepared.save(buf, format="PNG")
    res, _ = engine(buf.getvalue())
    if not res:
        return ""
    return _group_ocr_boxes_to_lines(res)


def _ocr_with_windows_winrt(img: Image.Image) -> str:
    """
    Zero-dependency Windows 10/11 built-in OCR fallback using Windows.Media.Ocr via WinRT.
    Works inside lightweight standalone PyInstaller executables without ONNX/OpenCV.
    """
    if sys.platform != "win32":
        raise RuntimeError("当前系统未安装内置 WinRT OCR 引擎")

    prepared = _preprocess_for_ocr(img)
    fd, tmp_path = tempfile.mkstemp(prefix="lanbridge_ocr_", suffix=".png")
    os.close(fd)
    try:
        prepared.save(tmp_path, format="PNG")
        escaped_path = tmp_path.replace("'", "''")
        ps_script = f"""$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
}})[0]
Function Await($WinRtTask, $ResultType) {{
    $asTask = $asTaskGeneric.MakeGenericMethod($ResultType)
    $netTask = $asTask.Invoke($null, @($WinRtTask))
    $netTask.Wait(-1) | Out-Null
    $netTask.Result
}}
[Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime] | Out-Null
[Windows.Media.Ocr.OcrEngine,Windows.Media.Ocr,ContentType=WindowsRuntime] | Out-Null
[Windows.Globalization.Language,Windows.Globalization,ContentType=WindowsRuntime] | Out-Null

$file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync('{escaped_path}')) ([Windows.Storage.StorageFile])
$stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
try {{
    $decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
    $bitmap = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
    $engine = $null
    foreach ($tag in @('zh-Hans-CN', 'zh-Hans', 'zh-CN')) {{
        if (-not $engine) {{
            try {{
                $lang = [Windows.Globalization.Language]::new($tag)
                if ([Windows.Media.Ocr.OcrEngine]::IsLanguageSupported($lang)) {{
                    $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($lang)
                }}
            }} catch {{}}
        }}
    }}
    if (-not $engine) {{
        $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
    }}
    if (-not $engine) {{
        throw 'No Windows OCR language pack available'
    }}
    $result = Await ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult])
    foreach ($line in $result.Lines) {{
        Write-Output $line.Text
    }}
}} finally {{
    $stream.Dispose()
}}
"""
        encoded = base64.b64encode(ps_script.encode("utf-16le")).decode("ascii")
        creation_flags = getattr(subprocess, "CREATE_NO_WINDOW", 0x08000000)
        out_bytes = subprocess.check_output(
            ["powershell", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
            stderr=subprocess.DEVNULL,
            creationflags=creation_flags,
            timeout=25,
        )
        raw_text = out_bytes.decode("utf-8", errors="replace").replace("\r\n", "\n").strip()
        cleaned_lines = [_CJK_SPACE_RE.sub("", ln).strip() for ln in raw_text.split("\n")]
        return "\n".join(ln for ln in cleaned_lines if ln)
    finally:
        try:
            if os.path.exists(tmp_path):
                os.remove(tmp_path)
        except Exception:
            pass


def recognize_image_text(img: Image.Image) -> Tuple[str, str]:
    """
    Recognize text from a PIL Image using the best available local OCR engine.
    Returns (text, engine_name).
    """
    try:
        rapid_res = _ocr_with_rapidocr(img)
        if rapid_res is not None:
            return rapid_res, "RapidOCR"
    except Exception:
        pass

    text = _ocr_with_windows_winrt(img)
    return text, "Windows OCR"


class OcrResultDialog:
    """
    Minimalist studio window displaying OCR text extraction results:
      - Runs OCR asynchronously in a background thread so UI stays responsive
      - Editable text canvas supporting selection, inline edits, TXT export, and one-click Copy + LAN Sync
    """

    def __init__(
        self,
        parent: tk.Tk,
        image: Image.Image,
        on_sync_text: Optional[Callable[[str], None]] = None,
        icon_path: Optional[str] = None,
    ):
        self.parent = parent
        self.image = image.convert("RGB")
        self.on_sync_text = on_sync_text
        self._closed = False
        self._result_queue: "queue.Queue[Tuple[str, Any]]" = queue.Queue()
        self._ui_font = "Microsoft YaHei UI" if sys.platform == "win32" else "Sans"

        self.win = tk.Toplevel(parent)
        self.win.title("OCR 文字识别 · LanBridge")
        self.win.configure(bg="#F4F6F9")
        self.win.geometry("540x430")
        self.win.minsize(440, 320)

        if sys.platform == "win32" and icon_path and os.path.isfile(icon_path):
            try:
                self.win.iconbitmap(icon_path)
            except Exception:
                pass

        self._build_ui()
        self._center_window(540, 430)
        self.win.protocol("WM_DELETE_WINDOW", self.close)
        self.win.bind("<Escape>", lambda _e: self.close())

        self._bring_to_front()
        threading.Thread(target=self._run_ocr_worker, name="LanBridgeOCR", daemon=True).start()
        self.win.after(60, self._poll_ocr_queue)

    def _center_window(self, w: int, h: int):
        sw = self.win.winfo_screenwidth()
        sh = self.win.winfo_screenheight()
        x = max(0, (sw - w) // 2)
        y = max(0, (sh - h) // 2 - 20)
        self.win.geometry(f"{w}x{h}+{x}+{y}")

    def _bring_to_front(self):
        self.win.deiconify()
        self.win.lift()
        if sys.platform == "win32":
            self.win.attributes("-topmost", True)
            self.win.focus_force()
            self.win.after(260, lambda: self._safe_unset_topmost())

    def _safe_unset_topmost(self):
        if not self._closed and self.win.winfo_exists():
            self.win.attributes("-topmost", False)

    def _build_ui(self):
        outer = tk.Frame(self.win, bg="#F4F6F9", padx=20, pady=16)
        outer.pack(fill="both", expand=True)

        # Header Row: Title + Live Status Badge + Thumbnail Preview
        header = tk.Frame(outer, bg="#F4F6F9")
        header.pack(fill="x", pady=(0, 12))

        title_col = tk.Frame(header, bg="#F4F6F9")
        title_col.pack(side="left", fill="x", expand=True)

        title_line = tk.Frame(title_col, bg="#F4F6F9")
        title_line.pack(fill="x")

        tk.Label(
            title_line,
            text="OCR 文字识别",
            font=(self._ui_font, 13, "bold"),
            bg="#F4F6F9",
            fg="#0F172A",
        ).pack(side="left", padx=(0, 10))

        self.status_badge = tk.Label(
            title_line,
            text=" 正在识别... ",
            font=(self._ui_font, 8, "bold"),
            bg="#DBEAFE",
            fg="#1D4ED8",
            padx=7,
            pady=2,
        )
        self.status_badge.pack(side="left")

        w, h = self.image.size
        self.meta_label = tk.Label(
            title_col,
            text=f"选区尺寸 {w} × {h} px  ·  可直接编辑识别结果后复制同步",
            font=(self._ui_font, 8),
            bg="#F4F6F9",
            fg="#64748B",
            anchor="w",
        )
        self.meta_label.pack(fill="x", pady=(3, 0))

        # Crisp miniature thumbnail on the right of the header
        thumb = self.image.copy()
        thumb.thumbnail((76, 44), Image.Resampling.LANCZOS)
        self._thumb_photo = ImageTk.PhotoImage(thumb)
        thumb_box = tk.Frame(
            header,
            bg="#FFFFFF",
            highlightbackground="#CBD5E1",
            highlightthickness=1,
            padx=2,
            pady=2,
        )
        thumb_box.pack(side="right")
        tk.Label(thumb_box, image=self._thumb_photo, bg="#FFFFFF", bd=0).pack()

        # Footer Action Bar (packed at bottom FIRST so buttons never clip at any DPI or window size)
        footer = tk.Frame(outer, bg="#F4F6F9")
        footer.pack(side="bottom", fill="x")

        self.export_btn = tk.Button(
            footer,
            text="导出 TXT",
            font=(self._ui_font, 9, "bold"),
            bg="#E8EDF5",
            fg="#334155",
            activebackground="#DCE3EE",
            activeforeground="#0F172A",
            relief="flat",
            bd=0,
            padx=12,
            pady=7,
            cursor="hand2",
            state="disabled",
            command=self.export_txt,
        )
        self.export_btn.pack(side="left")

        self.copy_sync_btn = tk.Button(
            footer,
            text="复制全部并同步",
            font=(self._ui_font, 9, "bold"),
            bg="#2563EB",
            fg="#FFFFFF",
            activebackground="#1D4ED8",
            activeforeground="#FFFFFF",
            disabledforeground="#CBD5E1",
            relief="flat",
            bd=0,
            padx=18,
            pady=7,
            cursor="hand2",
            state="disabled",
            command=self.copy_and_sync,
        )
        self.copy_sync_btn.pack(side="right")

        tk.Button(
            footer,
            text="关闭",
            font=(self._ui_font, 9, "bold"),
            bg="#E8EDF5",
            fg="#334155",
            activebackground="#DCE3EE",
            activeforeground="#0F172A",
            relief="flat",
            bd=0,
            padx=14,
            pady=7,
            cursor="hand2",
            command=self.close,
        ).pack(side="right", padx=(0, 8))

        # Main Editable Text Card
        editor_card = tk.Frame(
            outer,
            bg="#FFFFFF",
            highlightbackground="#E2E8F0",
            highlightcolor="#3B82F6",
            highlightthickness=1,
            padx=12,
            pady=10,
        )
        editor_card.pack(side="top", fill="both", expand=True, pady=(0, 14))

        scrollbar = tk.Scrollbar(editor_card, orient="vertical", relief="flat", bd=0)
        scrollbar.pack(side="right", fill="y")

        self.text_box = tk.Text(
            editor_card,
            height=8,
            font=(self._ui_font, 10),
            bg="#FFFFFF",
            fg="#0F172A",
            insertbackground="#2563EB",
            selectbackground="#DBEAFE",
            selectforeground="#0F172A",
            relief="flat",
            bd=0,
            wrap="word",
            padx=4,
            pady=2,
            spacing1=3,
            spacing2=2,
            spacing3=3,
            yscrollcommand=scrollbar.set,
        )
        self.text_box.pack(side="left", fill="both", expand=True)
        scrollbar.configure(command=self.text_box.yview)
        self.text_box.insert("1.0", "正在提取截图中的文字，请稍候...")
        self.text_box.configure(fg="#64748B")

    def _run_ocr_worker(self):
        t0 = time.perf_counter()
        try:
            text, engine = recognize_image_text(self.image)
            elapsed_ms = int((time.perf_counter() - t0) * 1000)
            self._result_queue.put(("ok", (text, engine, elapsed_ms)))
        except Exception as e:
            self._result_queue.put(("err", str(e)))

    def _poll_ocr_queue(self):
        if self._closed or not self.win.winfo_exists():
            return
        try:
            status, payload = self._result_queue.get_nowait()
        except queue.Empty:
            self.win.after(60, self._poll_ocr_queue)
            return

        if status == "ok":
            text, engine, elapsed_ms = payload
            self._on_ocr_success(text, engine, elapsed_ms)
        else:
            self._on_ocr_error(str(payload))

    def _on_ocr_success(self, text: str, engine: str, elapsed_ms: int):
        if self._closed or not self.win.winfo_exists():
            return
        self.text_box.delete("1.0", "end")
        if not text.strip():
            self.text_box.insert("1.0", "（未在选区内检测到可识别的文字）")
            self.text_box.configure(fg="#94A3B8")
            self.status_badge.configure(text=" 未检测到文字 ", bg="#FEF3C7", fg="#B45309")
            return

        self.text_box.configure(fg="#0F172A")
        self.text_box.insert("1.0", text)
        self.text_box.focus_set()

        lines = [ln for ln in text.splitlines() if ln.strip()]
        char_count = len(text.replace("\n", "").replace(" ", ""))
        self.status_badge.configure(
            text=f" ✓ {char_count} 字 · {len(lines)} 行 ",
            bg="#DCFCE7",
            fg="#15803D",
        )
        w, h = self.image.size
        self.meta_label.configure(
            text=f"选区 {w} × {h} px  ·  {engine} ({elapsed_ms} ms)  ·  支持直接编辑后复制同步"
        )
        self.copy_sync_btn.configure(state="normal")
        self.export_btn.configure(state="normal")

    def _on_ocr_error(self, err_msg: str):
        if self._closed or not self.win.winfo_exists():
            return
        self.text_box.delete("1.0", "end")
        self.text_box.configure(fg="#DC2626")
        self.text_box.insert("1.0", f"OCR 识别失败：\n{err_msg}")
        self.status_badge.configure(text=" 识别失败 ", bg="#FEE2E2", fg="#DC2626")

    def _get_editor_text(self) -> str:
        return self.text_box.get("1.0", "end-1c").strip()

    def copy_and_sync(self):
        txt = self._get_editor_text()
        if not txt:
            return

        handled_clip = False
        if self.on_sync_text:
            try:
                handled_clip = bool(self.on_sync_text(txt))
            except Exception:
                handled_clip = False

        if not handled_clip:
            try:
                self.win.clipboard_clear()
                self.win.clipboard_append(txt)
                self.win.update()
            except Exception:
                pass

        self.copy_sync_btn.configure(text="✓ 已复制并同步", bg="#16A34A", activebackground="#15803D")
        self.win.after(1800, self._reset_copy_btn)

    def _reset_copy_btn(self):
        if not self._closed and self.win.winfo_exists():
            self.copy_sync_btn.configure(
                text="复制全部并同步", bg="#2563EB", activebackground="#1D4ED8"
            )

    def export_txt(self):
        txt = self._get_editor_text()
        if not txt:
            return
        default_name = f"LanBridge_OCR_{time.strftime('%Y%m%d_%H%M%S')}.txt"
        path = filedialog.asksaveasfilename(
            parent=self.win,
            title="导出 OCR 识别文本",
            initialfile=default_name,
            defaultextension=".txt",
            filetypes=[("文本文件", "*.txt")],
        )
        if not path:
            return
        try:
            with open(path, "w", encoding="utf-8") as f:
                f.write(txt)
        except Exception:
            pass

    def close(self):
        if self._closed:
            return
        self._closed = True
        try:
            if self.win.winfo_exists():
                self.win.destroy()
        except Exception:
            pass
