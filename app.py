import argparse
import io
import json
import os
import queue
import re
import socket
import sys
import tempfile
import threading
import time
import urllib.parse
import uuid
import webbrowser
import zipfile
from typing import Dict, Any, Set

from flask import (
    Flask,
    Response,
    jsonify,
    render_template,
    request,
    send_from_directory,
    stream_with_context,
)
from PIL import Image
from werkzeug.serving import WSGIRequestHandler, make_server

from clipboard_watcher import create_clipboard_watcher
from db import Database
from net_utils import get_lan_addresses, get_tailscale_info
from paths import get_data_dir, get_resource_dir
from remote_control import RawWebSocket, RemoteDesktopManager, compute_ws_accept_key
from upload_manager import ResumableUploadManager
from version import APP_VERSION

RESOURCE_DIR = get_resource_dir()
DATA_DIR = get_data_dir()


class EventBus:
    """Thread-safe Server-Sent Events broadcaster."""

    def __init__(self):
        self._lock = threading.Lock()
        self._clients: Set[queue.Queue] = set()

    def subscribe(self) -> queue.Queue:
        q: queue.Queue = queue.Queue(maxsize=128)
        with self._lock:
            self._clients.add(q)
        return q

    def unsubscribe(self, q: queue.Queue):
        with self._lock:
            self._clients.discard(q)

    def publish(self, event_type: str, payload: Any):
        msg = f"event: {event_type}\ndata: {json.dumps(payload, ensure_ascii=False)}\n\n"
        with self._lock:
            dead = []
            for q in self._clients:
                try:
                    q.put_nowait(msg)
                except queue.Full:
                    dead.append(q)
            for q in dead:
                self._clients.discard(q)

    def close_all(self):
        """Wake and close all active SSE streams immediately before server shutdown or port change."""
        with self._lock:
            clients = list(self._clients)
            self._clients.clear()
        for q in clients:
            try:
                q.put_nowait(None)
            except queue.Full:
                try:
                    q.get_nowait()
                    q.put_nowait(None)
                except Exception:
                    pass


def detect_client_label(user_agent: str) -> str:
    ua = (user_agent or "").lower()
    if "iphone" in ua:
        return "iPhone 网页"
    if "ipad" in ua:
        return "iPad 网页"
    if "macintosh" in ua or "mac os x" in ua:
        return "Mac 网页"
    if "android" in ua:
        return "Android 网页"
    if "windows" in ua:
        return "Windows 网页"
    return "浏览器"


def create_app(port: int = 8787, start_watcher: bool = True):
    app = Flask(
        __name__,
        template_folder=os.path.join(RESOURCE_DIR, "templates"),
        static_folder=os.path.join(RESOURCE_DIR, "static"),
    )
    app.config["JSON_AS_ASCII"] = False
    app.config["SERVER_PORT"] = port
    app.config["TEMPLATES_AUTO_RELOAD"] = True

    db = Database(DATA_DIR)
    bus = EventBus()
    uploader = ResumableUploadManager(db)

    def on_windows_clip(item: Dict[str, Any]):
        bus.publish("clipboard_added", item)

    watcher = create_clipboard_watcher(db=db, on_new_item=on_windows_clip)
    if start_watcher:
        watcher.start()

    remote_mgr = RemoteDesktopManager(db=db, write_clipboard_fn=watcher.write_text)

    app.extensions["db"] = db
    app.extensions["bus"] = bus
    app.extensions["uploader"] = uploader
    app.extensions["watcher"] = watcher
    app.extensions["remote_mgr"] = remote_mgr

    @app.after_request
    def add_no_cache_headers(resp):
        if request.path == "/" or request.path.startswith("/static/"):
            resp.headers["Cache-Control"] = "no-store, no-cache, must-revalidate, max-age=0"
            resp.headers["Pragma"] = "no-cache"
            resp.headers["Expires"] = "0"
        return resp

    # ---------------- Pages ----------------

    @app.route("/")
    def index():
        resp = Response(render_template("index.html"), mimetype="text/html; charset=utf-8")
        resp.headers["Cache-Control"] = "no-store, no-cache, must-revalidate, max-age=0"
        return resp

    # ---------------- Info & Settings ----------------

    @app.route("/api/info")
    def api_info():
        addrs = get_lan_addresses()
        p = app.config["SERVER_PORT"]
        urls = [
            {
                "ip": a["ip"],
                "adapter": a["adapter"],
                "url": f"http://{a['ip']}:{p}",
            }
            for a in addrs
        ]
        ts_info = get_tailscale_info(p)
        return jsonify(
            {
                "version": APP_VERSION,
                "hostname": socket.gethostname(),
                "platform": sys.platform,
                "clipboard_backend": getattr(watcher, "backend_name", "none"),
                "port": p,
                "primary_url": urls[0]["url"] if urls else f"http://127.0.0.1:{p}",
                "urls": urls,
                "tailscale": ts_info,
                "settings": db.get_settings(),
                "max_clipboard_items": 100,
                "chunk_size": 4 * 1024 * 1024,
            }
        )

    @app.route("/api/tailscale")
    def api_tailscale():
        p = app.config["SERVER_PORT"]
        return jsonify(get_tailscale_info(p, force_refresh=True))

    @app.route("/api/settings", methods=["POST"])
    def api_update_settings():
        data = request.get_json(silent=True) or {}
        for key in ("auto_sync_to_windows", "watcher_enabled"):
            if key in data:
                db.set_setting(key, bool(data[key]))
        if "save_dir" in data and isinstance(data["save_dir"], str) and data["save_dir"].strip():
            try:
                db.set_save_dir(data["save_dir"])
            except Exception as e:
                return jsonify({"error": f"设置保存目录失败: {e}"}), 400
        settings = db.get_settings()
        bus.publish("settings_updated", settings)
        return jsonify(settings)

    # ---------------- Remote Desktop Control APIs ----------------

    @app.route("/api/remote/status", methods=["GET"])
    def api_remote_status():
        token = (request.args.get("token") or "").strip()
        auth_hdr = (request.headers.get("Authorization") or "").strip()
        if not token and auth_hdr.lower().startswith("bearer "):
            token = auth_hdr[7:].strip()
        st = remote_mgr.get_public_status()
        st["authorized"] = remote_mgr.verify_token(token)
        return jsonify(st)

    @app.route("/api/remote/auth", methods=["POST"])
    def api_remote_auth():
        data = request.get_json(silent=True) or {}
        pin = str(data.get("pin") or "")
        client_ip = request.remote_addr or "unknown"
        ok, token, err_msg = remote_mgr.authenticate_pin(client_ip, pin)
        if not ok:
            code = 403 if "已" in err_msg else 401
            return jsonify({"ok": False, "error": err_msg}), code
        return jsonify({"ok": True, "token": token})

    @app.route("/api/remote/webrtc/offer", methods=["POST"])
    def api_remote_webrtc_offer():
        auth_hdr = (request.headers.get("Authorization") or "").strip()
        token = auth_hdr[7:].strip() if auth_hdr.lower().startswith("bearer ") else ""
        if not remote_mgr.verify_token(token):
            return jsonify({"ok": False, "error": "远控会话未授权或已关闭"}), 403
        data = request.get_json(silent=True) or {}
        sdp = str(data.get("sdp") or "").strip()
        if not sdp:
            return jsonify({"ok": False, "error": "缺少 WebRTC SDP Offer"}), 400
        try:
            ans = remote_mgr.sidecar.negotiate_offer(
                {
                    "sdp": sdp,
                    "quality": data.get("quality") or "hd",
                    "monitor": data.get("monitor", 0),
                }
            )
            return jsonify(ans)
        except Exception as e:
            return jsonify({"ok": False, "error": str(e)}), 502

    @app.route("/api/remote/paste", methods=["POST"])
    def api_remote_paste():
        auth_hdr = (request.headers.get("Authorization") or "").strip()
        token = auth_hdr[7:].strip() if auth_hdr.lower().startswith("bearer ") else ""
        if not remote_mgr.verify_token(token):
            return jsonify({"ok": False, "error": "未授权"}), 403
        data = request.get_json(silent=True) or {}
        txt = str(data.get("text") or "")
        if txt:
            remote_mgr.injector.inject_text(txt, via_clipboard_paste=True)
        return jsonify({"ok": True})

    @app.route("/api/remote/hotkey", methods=["POST"])
    def api_remote_hotkey():
        auth_hdr = (request.headers.get("Authorization") or "").strip()
        token = auth_hdr[7:].strip() if auth_hdr.lower().startswith("bearer ") else ""
        if not remote_mgr.verify_token(token):
            return jsonify({"ok": False, "error": "未授权"}), 403
        data = request.get_json(silent=True) or {}
        hid = str(data.get("id") or "").strip()
        if hid:
            remote_mgr.injector.inject_hotkey(hid)
        return jsonify({"ok": True})

    # ---------------- SSE Stream ----------------

    @app.route("/api/events")
    def api_events():
        q = bus.subscribe()

        def gen():
            idle_ticks = 0
            try:
                yield "event: connected\ndata: {\"ok\": true}\n\n"
                while True:
                    try:
                        msg = q.get(timeout=2.0)
                        if msg is None:
                            break
                        idle_ticks = 0
                        yield msg
                    except queue.Empty:
                        idle_ticks += 1
                        if idle_ticks >= 5:
                            idle_ticks = 0
                            yield "event: ping\ndata: {\"ok\": true}\n\n"
            finally:
                bus.unsubscribe(q)

        headers = {
            "Cache-Control": "no-cache",
            "X-Accel-Buffering": "no",
            "Connection": "keep-alive",
        }
        return Response(stream_with_context(gen()), mimetype="text/event-stream", headers=headers)

    # ---------------- Clipboard APIs ----------------

    @app.route("/api/clipboard", methods=["GET"])
    def api_list_clipboard():
        search = (request.args.get("q") or "").strip()
        source = (request.args.get("source") or "").strip()
        pinned_only = request.args.get("pinned") == "1"
        items = db.list_clipboard_items(search=search, source=source, pinned_only=pinned_only)
        return jsonify({"items": items, "count": len(items)})

    @app.route("/api/clipboard", methods=["POST"])
    def api_add_clipboard():
        source_label = detect_client_label(request.headers.get("User-Agent", ""))
        settings = db.get_settings()

        # Multipart image paste from browser (e.g. Cmd+V screenshot on Mac)
        if "image" in request.files:
            file_storage = request.files["image"]
            raw = file_storage.read()
            if not raw:
                return jsonify({"error": "图片内容为空"}), 400
            try:
                img = Image.open(io.BytesIO(raw))
                w, h = img.size
                out_buf = io.BytesIO()
                img.save(out_buf, format="PNG", optimize=True)
                png_bytes = out_buf.getvalue()
            except Exception:
                return jsonify({"error": "无法解析粘贴的图片"}), 400

            content_hash = db.hash_bytes(png_bytes)
            filename = f"clip_{int(time.time())}_{uuid.uuid4().hex[:8]}.png"
            full_path = os.path.join(db.clip_img_dir, filename)
            with open(full_path, "wb") as f:
                f.write(png_bytes)

            item = db.add_clipboard_item(
                content_type="image",
                content=f"截图 {w}×{h}",
                content_hash=content_hash,
                source="web",
                source_label=source_label,
                image_filename=filename,
                image_width=w,
                image_height=h,
            )
            if settings.get("auto_sync_to_windows", True):
                actual_path = os.path.join(db.clip_img_dir, item["image_filename"])
                watcher.write_image_file(actual_path)
            bus.publish("clipboard_added", item)
            return jsonify({"item": item, "synced_to_windows": settings.get("auto_sync_to_windows", True)}), 201

        # JSON text paste
        data = request.get_json(silent=True) or {}
        text = data.get("content", "")
        if not isinstance(text, str) or text == "":
            return jsonify({"error": "请输入或粘贴内容后再发送"}), 400

        custom_label = (data.get("source_label") or "").strip() or source_label
        content_hash = db.hash_text(text)
        item = db.add_clipboard_item(
            content_type="text",
            content=text,
            content_hash=content_hash,
            source="web",
            source_label=custom_label,
        )
        synced = False
        if settings.get("auto_sync_to_windows", True):
            synced = watcher.write_text(text)

        bus.publish("clipboard_added", item)
        return jsonify({"item": item, "synced_to_windows": synced}), 201

    @app.route("/api/clipboard/<int:item_id>/sync-windows", methods=["POST"])
    def api_sync_item_to_windows(item_id: int):
        item = db.get_clipboard_item(item_id)
        if not item:
            return jsonify({"error": "记录不存在"}), 404
        if item["content_type"] == "image" and item.get("image_filename"):
            ok = watcher.write_image_file(os.path.join(db.clip_img_dir, item["image_filename"]))
        else:
            ok = watcher.write_text(item["content"])
        if not ok:
            return jsonify({"error": "写入 Windows 剪贴板失败，可能被其他程序占用，请重试"}), 500
        return jsonify({"ok": True})

    @app.route("/api/clipboard/<int:item_id>/pin", methods=["POST"])
    def api_pin_clipboard(item_id: int):
        item = db.toggle_pin_clipboard(item_id)
        if not item:
            return jsonify({"error": "记录不存在"}), 404
        bus.publish("clipboard_updated", item)
        return jsonify({"item": item})

    @app.route("/api/clipboard/<int:item_id>", methods=["DELETE"])
    def api_delete_clipboard(item_id: int):
        ok = db.delete_clipboard_item(item_id)
        if not ok:
            return jsonify({"error": "记录不存在"}), 404
        bus.publish("clipboard_deleted", {"id": item_id})
        return jsonify({"ok": True})

    @app.route("/api/clipboard/clear", methods=["POST"])
    def api_clear_clipboard():
        data = request.get_json(silent=True) or {}
        include_pinned = bool(data.get("include_pinned", False))
        deleted = db.clear_clipboard(include_pinned=include_pinned)
        bus.publish("clipboard_cleared", {"include_pinned": include_pinned})
        return jsonify({"deleted": deleted})

    @app.route("/api/clipboard/image/<path:filename>")
    def api_clipboard_image(filename: str):
        safe = os.path.basename(filename)
        return send_from_directory(db.clip_img_dir, safe)

    # ---------------- Resumable Upload & File Sharing APIs ----------------

    @app.route("/api/files", methods=["GET"])
    def api_list_files():
        return jsonify(
            {
                "files": db.list_shared_files(),
                "pending": uploader.list_pending_uploads(),
            }
        )

    @app.route("/api/uploads/init", methods=["POST"])
    def api_upload_init():
        data = request.get_json(silent=True) or {}
        fingerprint = str(data.get("fingerprint") or "").strip()
        filename = str(data.get("filename") or "").strip()
        total_size = data.get("total_size", 0)
        chunk_size = data.get("chunk_size", 4 * 1024 * 1024)
        mime_type = str(data.get("mime_type") or "")

        if not fingerprint or not filename:
            return jsonify({"error": "缺少文件标识或文件名"}), 400

        source_label = detect_client_label(request.headers.get("User-Agent", ""))
        result = uploader.init_upload(
            fingerprint=fingerprint,
            filename=filename,
            total_size=total_size,
            chunk_size=chunk_size,
            mime_type=mime_type,
            source=source_label,
        )
        return jsonify(result)

    @app.route("/api/uploads/<upload_id>/status", methods=["GET"])
    def api_upload_status(upload_id: str):
        st = uploader.get_upload_status(upload_id)
        if st is None:
            return jsonify({"error": "上传会话不存在"}), 404
        return jsonify(st)

    @app.route("/api/uploads/<upload_id>/chunk/<int:index>", methods=["PUT", "POST"])
    def api_upload_chunk(upload_id: str, index: int):
        if "chunk" in request.files:
            data = request.files["chunk"].read()
        else:
            data = request.get_data(cache=False)
        ok, info = uploader.save_chunk_bytes(upload_id, index, data)
        if not ok:
            return jsonify({"error": info}), 400
        return jsonify({"ok": True, "index": index, "bytes": int(info)})

    @app.route("/api/uploads/<upload_id>/complete", methods=["POST"])
    def api_upload_complete(upload_id: str):
        ok, result = uploader.complete_upload(upload_id)
        if not ok:
            return jsonify({"error": result}), 400
        bus.publish("file_added", result)
        return jsonify({"file": result}), 201

    @app.route("/api/uploads/<upload_id>", methods=["DELETE"])
    def api_upload_cancel(upload_id: str):
        uploader.cancel_upload(upload_id)
        return jsonify({"ok": True})

    @app.route("/api/files/<file_id>/download", methods=["GET"])
    def api_download_file(file_id: str):
        rec = db.get_shared_file(file_id)
        if not rec:
            return jsonify({"error": "文件不存在"}), 404
        full_path = rec.get("file_path") or os.path.join(db.files_dir, rec["stored_name"])
        if not os.path.isfile(full_path):
            return jsonify({"error": "文件已从磁盘移除"}), 404

        file_size = os.path.getsize(full_path)
        range_header = request.headers.get("Range")
        encoded_name = urllib.parse.quote(rec["original_name"])
        ascii_fallback = re.sub(r"[^\x20-\x7e]", "_", rec["original_name"]).replace('"', "_")
        disposition = f"attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded_name}"

        start = 0
        end = file_size - 1
        status_code = 200

        if range_header and file_size > 0:
            m = re.match(r"bytes=(\d*)-(\d*)", range_header.strip())
            if m:
                g_start, g_end = m.group(1), m.group(2)
                if g_start:
                    start = int(g_start)
                    end = int(g_end) if g_end else file_size - 1
                elif g_end:
                    suffix_len = int(g_end)
                    start = max(0, file_size - suffix_len)
                    end = file_size - 1
                if start >= file_size or start > end:
                    return Response(
                        status=416,
                        headers={"Content-Range": f"bytes */{file_size}"},
                    )
                end = min(end, file_size - 1)
                status_code = 206

        length = (end - start + 1) if file_size > 0 else 0

        def generate_chunks():
            with open(full_path, "rb") as f:
                f.seek(start)
                remaining = length
                while remaining > 0:
                    chunk = f.read(min(1024 * 1024, remaining))
                    if not chunk:
                        break
                    remaining -= len(chunk)
                    yield chunk

        headers = {
            "Content-Disposition": disposition,
            "Accept-Ranges": "bytes",
            "Content-Length": str(length),
            "Cache-Control": "no-store",
        }
        if status_code == 206:
            headers["Content-Range"] = f"bytes {start}-{end}/{file_size}"

        return Response(
            stream_with_context(generate_chunks()),
            status=status_code,
            mimetype=rec.get("mime_type") or "application/octet-stream",
            headers=headers,
        )

    @app.route("/api/files/batch-zip", methods=["POST"])
    def api_batch_zip():
        data = request.get_json(silent=True) or {}
        ids = data.get("ids") or []
        if not ids:
            return jsonify({"error": "未选择文件"}), 400

        tmp = tempfile.NamedTemporaryFile(delete=False, suffix=".zip")
        tmp_path = tmp.name
        tmp.close()

        used_names: Dict[str, int] = {}
        added = 0
        try:
            with zipfile.ZipFile(tmp_path, "w", compression=zipfile.ZIP_STORED) as zf:
                for fid in ids:
                    rec = db.get_shared_file(str(fid))
                    if not rec:
                        continue
                    fpath = rec.get("file_path") or os.path.join(db.files_dir, rec["stored_name"])
                    if not os.path.isfile(fpath):
                        continue
                    arcname = rec["original_name"]
                    if arcname in used_names:
                        used_names[arcname] += 1
                        stem, ext = os.path.splitext(arcname)
                        arcname = f"{stem}_{used_names[arcname]}{ext}"
                    else:
                        used_names[arcname] = 0
                    zf.write(fpath, arcname=arcname)
                    added += 1

            if added == 0:
                os.remove(tmp_path)
                return jsonify({"error": "没有找到可打包的文件"}), 404

            zip_size = os.path.getsize(tmp_path)

            def stream_and_cleanup():
                try:
                    with open(tmp_path, "rb") as f:
                        while True:
                            chunk = f.read(1024 * 1024)
                            if not chunk:
                                break
                            yield chunk
                finally:
                    try:
                        os.remove(tmp_path)
                    except OSError:
                        pass

            ts = time.strftime("%Y%m%d_%H%M%S")
            return Response(
                stream_with_context(stream_and_cleanup()),
                mimetype="application/zip",
                headers={
                    "Content-Disposition": f'attachment; filename="lanbridge_{ts}.zip"',
                    "Content-Length": str(zip_size),
                },
            )
        except Exception as e:
            if os.path.exists(tmp_path):
                try:
                    os.remove(tmp_path)
                except OSError:
                    pass
            return jsonify({"error": f"打包失败: {e}"}), 500

    @app.route("/api/files/<file_id>", methods=["DELETE"])
    def api_delete_file(file_id: str):
        ok = db.delete_shared_file(file_id)
        if not ok:
            return jsonify({"error": "文件不存在"}), 404
        bus.publish("file_deleted", {"id": file_id})
        return jsonify({"ok": True})

    return app


def make_lanbridge_request_handler(flask_app: Flask):
    """
    Custom WSGIRequestHandler that intercepts `/api/remote/ws` RFC 6455 WebSocket upgrades
    directly on the same 8787 TCP port while preserving standard HTTP/1.0 WSGI handling
    for all REST, SSE, and chunked file upload routes.
    """

    class LanBridgeRequestHandler(WSGIRequestHandler):
        def run_wsgi(self):
            raw_path = self.path or ""
            path_only, _, query_str = raw_path.partition("?")
            upgrade_hdr = (self.headers.get("Upgrade") or "").strip().lower()
            if path_only == "/api/remote/ws" and upgrade_hdr == "websocket":
                self._handle_remote_websocket(query_str)
                return
            super().run_wsgi()

        def _handle_remote_websocket(self, query_str: str):
            self.close_connection = True
            remote_mgr: Optional[RemoteDesktopManager] = flask_app.extensions.get("remote_mgr")
            sec_key = (self.headers.get("Sec-WebSocket-Key") or "").strip()
            params = urllib.parse.parse_qs(query_str)
            token = (params.get("token", [""])[0] or "").strip()

            if remote_mgr is None or not sec_key or not remote_mgr.verify_token(token):
                try:
                    self.connection.sendall(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                except Exception:
                    pass
                return

            accept_val = compute_ws_accept_key(sec_key)
            handshake = (
                "HTTP/1.1 101 Switching Protocols\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                f"Sec-WebSocket-Accept: {accept_val}\r\n\r\n"
            ).encode("ascii")
            try:
                self.connection.sendall(handshake)
            except Exception:
                return

            ws = RawWebSocket(self.connection)
            remote_mgr.serve_websocket(ws)

    return LanBridgeRequestHandler


def find_available_port(preferred: int) -> int:
    for p in range(preferred, preferred + 20):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            try:
                s.bind(("0.0.0.0", p))
                return p
            except OSError:
                continue
    return preferred


def main():
    parser = argparse.ArgumentParser(description="LanBridge - 局域网剪贴板与文件传输服务")
    parser.add_argument("--port", type=int, default=int(os.environ.get("LANBRIDGE_PORT", "8787")))
    parser.add_argument("--no-browser", action="store_true", help="启动时不自动打开本机浏览器")
    parser.add_argument("--no-watcher", action="store_true", help="禁用 Windows 剪贴板监听")
    args = parser.parse_args()

    port = find_available_port(args.port)
    app = create_app(port=port, start_watcher=not args.no_watcher)

    addrs = get_lan_addresses()
    primary = addrs[0]["ip"] if addrs else "127.0.0.1"

    backend_name = getattr(app.extensions.get("watcher"), "backend_name", "none")
    print("\n" + "=" * 62)
    print("  LanBridge 局域网剪贴板 & 大文件断点续传服务已启动")
    print("=" * 62)
    print(f"  本机访问地址 :  http://127.0.0.1:{port}")
    for a in addrs[:4]:
        print(f"  局域网访问   :  http://{a['ip']}:{port}   ({a['adapter']})")
    print("-" * 62)
    if backend_name in ("win32", "nspasteboard", "pbpaste", "wayland", "xclip", "xsel"):
        print(f"  本机剪贴板监听: 已运行 ({backend_name}, 自动同步保留近 100 条)")
    else:
        print("  本机剪贴板监听: 无桌面环境/未安装 wl-clipboard 或 xclip（纯网页同步模式）")
    print("  按 Ctrl+C 停止服务")
    print("=" * 62 + "\n", flush=True)

    if not args.no_browser:
        def open_soon():
            time.sleep(0.8)
            try:
                webbrowser.open(f"http://127.0.0.1:{port}")
            except Exception:
                pass

        threading.Thread(target=open_soon, daemon=True).start()

    # Use Werkzeug threaded server with same-port WebSocket upgrade handler
    import logging
    logging.getLogger("werkzeug").setLevel(logging.WARNING)
    srv = make_server(
        "0.0.0.0",
        port,
        app,
        threaded=True,
        request_handler=make_lanbridge_request_handler(app),
    )
    srv.serve_forever()


if __name__ == "__main__":
    main()
