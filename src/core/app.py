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

from ai_agent import ComputerUseAgentManager
from ai_scheduler import AiTaskScheduler
from agent_dialog import control_word
from clipboard_watcher import create_clipboard_watcher
from db import Database
from net_utils import get_lan_addresses, get_tailscale_info
from paths import get_data_dir, get_resource_dir
from remote_control import RawWebSocket, RemoteDesktopManager, compute_ws_accept_key
from tls_utils import build_server_ssl_context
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


def create_app(port: int = 8787, start_watcher: bool = True, start_scheduler: bool = True):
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
    ai_mgr = ComputerUseAgentManager(db=db, remote_mgr=remote_mgr, bus=bus)
    ai_scheduler = AiTaskScheduler(db=db, ai_mgr=ai_mgr, bus=bus)
    if start_scheduler:
        ai_scheduler.start()

    app.extensions["db"] = db
    app.extensions["bus"] = bus
    app.extensions["uploader"] = uploader
    app.extensions["watcher"] = watcher
    app.extensions["remote_mgr"] = remote_mgr
    app.extensions["ai_mgr"] = ai_mgr
    app.extensions["ai_scheduler"] = ai_scheduler

    @app.after_request
    def add_no_cache_headers(resp):
        if (
            request.path == "/"
            or request.path.startswith("/static/")
            or request.path.startswith("/api/ai/")
            or request.path.startswith("/api/info")
        ):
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
        hp = app.config.get("HTTPS_PORT")
        urls = [
            {
                "ip": a["ip"],
                "adapter": a["adapter"],
                "url": f"http://{a['ip']}:{p}",
                "https_url": f"https://{a['ip']}:{hp}" if hp else "",
            }
            for a in addrs
        ]
        ts_info = dict(get_tailscale_info(p) or {})
        if ts_info.get("state") == "running" and hp and ts_info.get("ip"):
            ts_info["https_url"] = f"https://{ts_info['ip']}:{hp}"
            if ts_info.get("dns_name"):
                ts_info["https_magic_url"] = f"https://{ts_info['dns_name']}:{hp}"
        active_prof = ai_mgr.get_active_profile()
        return jsonify(
            {
                "version": APP_VERSION,
                "hostname": socket.gethostname(),
                "platform": sys.platform,
                "clipboard_backend": getattr(watcher, "backend_name", "none"),
                "port": p,
                "https_port": hp,
                "tls_enabled": bool(hp),
                "ca_cert_url": "/api/tls/root-ca.crt" if hp else "",
                "primary_url": urls[0]["url"] if urls else f"http://127.0.0.1:{p}",
                "primary_https_url": (
                    urls[0]["https_url"] if (hp and urls) else (f"https://127.0.0.1:{hp}" if hp else "")
                ),
                "urls": urls,
                "tailscale": ts_info,
                "settings": db.get_settings(),
                "ai_active_profile": {
                    "id": active_prof.get("id", ""),
                    "name": active_prof.get("name", ""),
                    "model": active_prof.get("model", ""),
                },
                "max_clipboard_items": 100,
                "chunk_size": 4 * 1024 * 1024,
            }
        )

    @app.route("/api/tls/root-ca.crt")
    def api_tls_root_ca():
        ca_path = app.config.get("TLS_CA_CERT_PATH") or os.path.join(
            DATA_DIR, "tls", "lanbridge-root-ca.crt"
        )
        if not os.path.isfile(ca_path):
            return jsonify({"error": "本地 HTTPS 根证书尚未生成"}), 404
        with open(ca_path, "rb") as f:
            pem_data = f.read()
        resp = Response(pem_data, mimetype="application/x-x509-ca-cert")
        resp.headers["Content-Disposition"] = 'attachment; filename="lanbridge-root-ca.crt"'
        return resp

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
            payload = {
                "sdp": sdp,
                "quality": data.get("quality") or "hd",
                "monitor": data.get("monitor", 0),
            }
            if data.get("max_fps") is not None:
                payload["max_fps"] = int(data.get("max_fps"))
            ans = remote_mgr.sidecar.negotiate_offer(payload)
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

    # ---------------- AI Voice & Computer Use Agent APIs ----------------

    def _verify_ai_access() -> bool:
        if request.remote_addr in ("127.0.0.1", "::1"):
            return True
        auth_hdr = (request.headers.get("Authorization") or "").strip()
        token = auth_hdr[7:].strip() if auth_hdr.lower().startswith("bearer ") else ""
        if not token:
            token = (request.args.get("token") or "").strip()
        return remote_mgr.verify_token(token)

    def _is_loopback_request() -> bool:
        return request.remote_addr in ("127.0.0.1", "::1")

    @app.route("/api/ai/config", methods=["GET", "POST"])
    def api_ai_config():
        if not _is_loopback_request():
            return jsonify({"ok": False, "error": "AI 模型配置已移至电脑端 LanBridge「设置」面板"}), 403
        if request.method == "GET":
            return jsonify({"ok": True, "config": ai_mgr.get_public_config()})
        data = request.get_json(silent=True) or {}
        try:
            updated = ai_mgr.update_config(data)
            return jsonify({"ok": True, "config": updated})
        except Exception as exc:
            return jsonify({"ok": False, "error": str(exc)}), 400

    @app.route("/api/ai/models", methods=["POST"])
    def api_ai_list_models():
        if not _is_loopback_request():
            return jsonify({"ok": False, "error": "请在电脑端 LanBridge「设置」中配置模型"}), 403
        data = request.get_json(silent=True) or {}
        try:
            models = ai_mgr.list_provider_models(data)
            return jsonify({"ok": True, "models": models})
        except Exception as exc:
            return jsonify({"ok": False, "error": str(exc)}), 502

    @app.route("/api/ai/test", methods=["POST"])
    def api_ai_test_profile():
        if not _is_loopback_request():
            return jsonify({"ok": False, "error": "请在电脑端 LanBridge「设置」中测试模型连接"}), 403
        data = request.get_json(silent=True) or {}
        try:
            res = ai_mgr.test_profile_connection(data)
            return jsonify(res)
        except Exception as exc:
            return jsonify({"ok": False, "error": str(exc)}), 502

    def _ai_session():
        # Per-browser grouping only. Authorization still requires the existing remote token.
        value = request.headers.get("X-LanBridge-Conversation", "")
        return value if re.fullmatch("[a-f0-9]{32}", value) else ""

    @app.route("/api/ai/status", methods=["GET"])
    def api_ai_status():
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        snapshot = ai_mgr.get_status(session=_ai_session(), model_task=request.args.get("model_task", ""),
                                     model_after=request.args.get("model_after", 0, type=int))
        response = jsonify({"ok": True, "task": snapshot})
        response.headers["Cache-Control"] = "no-store"
        return response

    @app.get("/api/ai/frame/<task_id>/<int:step>/<kind>/<int:revision>")
    def api_ai_frame(task_id, step, kind, revision):
        session = _ai_session()
        if not session or not _verify_ai_access() or not db.get_settings().get("remote_control_enabled", True):
            return jsonify({"ok": False, "error": "未授权"}), 403
        jpeg = ai_mgr.get_frame(session, task_id, step, kind, revision)
        if jpeg is None:
            return jsonify({"ok": False, "error": "本步截图已失效"}), 404
        return Response(jpeg, mimetype="image/jpeg", headers={
            "Cache-Control": "private, no-store",
            "X-Content-Type-Options": "nosniff",
            "Cross-Origin-Resource-Policy": "same-origin",
        })

    @app.route("/api/ai/capabilities", methods=["GET"])
    def api_ai_capabilities():
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        return jsonify({"ok": True, "capabilities": ai_mgr.get_capabilities()})

    @app.route("/api/ai/browser/open", methods=["POST"])
    def api_ai_browser_open():
        if not _verify_ai_access() or not db.get_settings().get("remote_control_enabled", True):
            return jsonify({"ok": False, "error": "未授权或远程控制已关闭"}), 403
        if not request.is_json or request.get_json(silent=True) != {"open": True}:
            return jsonify({"ok": False, "error": "请从 AI 操控面板打开浏览器"}), 400
        try:
            ai_mgr.open_ai_browser()
        except RuntimeError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 409
        return jsonify({"ok": True})

    @app.route("/api/ai/start", methods=["POST"])
    def api_ai_start():
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        if not db.get_settings().get("remote_control_enabled", True):
            return jsonify({"ok": False, "error": "宿主机已在设置中关闭远程控制"}), 403
        data = request.get_json(silent=True)
        if not isinstance(data, dict) or "allow_all" in data:
            return jsonify({"ok": False, "error": "任务或权限参数无效"}), 400
        instruction = str(data.get("instruction") or "").strip()
        try:
            snap = ai_mgr.start_task(instruction, int(data.get("monitor", 0)), session=_ai_session(),
                                     guide_id=str(data.get("guide_id") or ""))
            return jsonify({"ok": True, "task": snap})
        except Exception as exc:
            return jsonify({"ok": False, "error": str(exc)}), 400

    @app.route("/api/ai/control", methods=["POST"])
    def api_ai_control():
        if not _verify_ai_access() or not db.get_settings().get("remote_control_enabled", True):
            return jsonify({"ok": False, "error": "未授权或远程控制已关闭"}), 403
        data = request.get_json(silent=True)
        keys = ("action", "task_id", "text", "name", "guide_id")
        if (not isinstance(data, dict) or set(data).difference(keys)
                or any(not isinstance(data.get(k, ""), str) for k in keys)
                or len(data.get("text", "")) > 6000):
            return jsonify({"ok": False, "error": "操作参数无效"}), 400
        text = data.get("text", "").strip()
        action = data.get("action")
        if action == "steer":
            action = control_word(text) or action
        try:
            snap = ai_mgr.control(action, _ai_session(), data.get("task_id"), text=text,
                                  name=data.get("name", ""), guide_id=data.get("guide_id", ""))
            return jsonify({"ok": True, "task": snap})
        except (RuntimeError, ValueError) as exc:
            return jsonify({"ok": False, "error": str(exc)}), 409 if isinstance(exc, RuntimeError) else 400

    @app.route("/api/ai/stop", methods=["POST"])
    def api_ai_stop():
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        data = request.get_json(silent=True) or {}
        reason = str(data.get("reason") or "已手动停止并接管控制权").strip()
        ai_mgr.stop_task(reason=reason)
        snap = ai_mgr.get_status(session=_ai_session())
        return jsonify({"ok": True, "task": snap})

    @app.route("/api/ai/permission", methods=["POST"])
    def api_ai_permission():
        if not _verify_ai_access() or not db.get_settings().get("remote_control_enabled", True):
            return jsonify({"ok": False, "error": "未授权或远程控制已关闭"}), 403
        data = request.get_json(silent=True)
        if (not isinstance(data, dict) or type(data.get("allow_all")) is not bool
                or not isinstance(data.get("task_id"), str)):
            return jsonify({"ok": False, "error": "需要指定任务和操作权限"}), 400
        try:
            ai_mgr.set_permission(data["task_id"], data["allow_all"], data.get("confirm_id", ""))
            snap = ai_mgr.get_status(session=_ai_session())
        except RuntimeError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 409
        return jsonify({"ok": True, "task": snap})

    @app.route("/api/ai/confirm", methods=["POST"])
    def api_ai_confirm():
        if not _verify_ai_access() or not db.get_settings().get("remote_control_enabled", True):
            return jsonify({"ok": False, "error": "未授权"}), 403
        data = request.get_json(silent=True)
        if not isinstance(data, dict) or type(data.get("approved")) is not bool:
            return jsonify({"ok": False, "error": "确认参数无效"}), 400
        try:
            ai_mgr.resolve_confirmation(data["approved"], task_id=data.get("task_id"),
                                        confirm_id=data.get("confirm_id"))
            snap = ai_mgr.get_status(session=_ai_session())
        except RuntimeError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 409
        return jsonify({"ok": True, "task": snap})

    # ---------------- AI Scheduled Automation Tasks APIs ----------------

    @app.route("/api/ai/schedules", methods=["GET"])
    def api_ai_schedules_list():
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        return jsonify({"ok": True, "schedules": ai_scheduler.list_tasks()})

    @app.route("/api/ai/schedules/from-nl", methods=["POST"])
    def api_ai_schedules_create_nl():
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        data = request.get_json(silent=True)
        if not isinstance(data, dict):
            return jsonify({"ok": False, "error": "请求参数无效"}), 400
        prompt = str(data.get("prompt") or "").strip()
        monitor_id = int(data.get("monitor_id") or 0) if str(data.get("monitor_id") or "0").isdigit() else 0
        try:
            item = ai_scheduler.create_from_nl(prompt, monitor_id=monitor_id)
            return jsonify({"ok": True, "schedule": item}), 201
        except ValueError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 400
        except Exception as exc:
            return jsonify({"ok": False, "error": f"AI 解析定时任务失败：{exc}"}), 502

    @app.route("/api/ai/schedules/<schedule_id>/modify-nl", methods=["POST"])
    def api_ai_schedules_modify_nl(schedule_id: str):
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        data = request.get_json(silent=True)
        if not isinstance(data, dict):
            return jsonify({"ok": False, "error": "请求参数无效"}), 400
        instruction = str(data.get("instruction") or "").strip()
        try:
            item, summary = ai_scheduler.modify_from_nl(schedule_id, instruction)
            return jsonify({"ok": True, "schedule": item, "change_summary": summary})
        except KeyError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 404
        except ValueError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 400
        except Exception as exc:
            return jsonify({"ok": False, "error": f"AI 修改定时任务失败：{exc}"}), 502

    @app.route("/api/ai/schedules/<schedule_id>/toggle", methods=["POST"])
    def api_ai_schedules_toggle(schedule_id: str):
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        data = request.get_json(silent=True)
        if not isinstance(data, dict) or type(data.get("enabled")) is not bool:
            return jsonify({"ok": False, "error": "缺少 enabled 布尔参数"}), 400
        try:
            item = ai_scheduler.set_enabled(schedule_id, data["enabled"])
            return jsonify({"ok": True, "schedule": item})
        except KeyError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 404

    @app.route("/api/ai/schedules/<schedule_id>/run-now", methods=["POST"])
    def api_ai_schedules_run_now(schedule_id: str):
        if not _verify_ai_access() or not db.get_settings().get("remote_control_enabled", True):
            return jsonify({"ok": False, "error": "未授权或远程控制已关闭"}), 403
        try:
            item = ai_scheduler.run_now(schedule_id)
            return jsonify({"ok": True, "schedule": item})
        except KeyError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 404
        except RuntimeError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 409

    @app.route("/api/ai/schedules/<schedule_id>/runs", methods=["GET"])
    def api_ai_schedules_runs(schedule_id: str):
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        limit = request.args.get("limit", 10, type=int)
        return jsonify({"ok": True, "runs": ai_scheduler.get_runs(schedule_id, limit=limit)})

    @app.route("/api/ai/schedules/<schedule_id>", methods=["PUT"])
    def api_ai_schedules_update_manual(schedule_id: str):
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        data = request.get_json(silent=True)
        if not isinstance(data, dict):
            return jsonify({"ok": False, "error": "请求参数无效"}), 400
        try:
            item = ai_scheduler.update_manual(
                schedule_id,
                title=str(data.get("title") or ""),
                instruction=str(data.get("instruction") or ""),
                cron_expr=str(data.get("cron_expr") or ""),
            )
            return jsonify({"ok": True, "schedule": item})
        except KeyError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 404
        except ValueError as exc:
            return jsonify({"ok": False, "error": str(exc)}), 400

    @app.route("/api/ai/schedules/<schedule_id>", methods=["DELETE"])
    def api_ai_schedules_delete(schedule_id: str):
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        if not ai_scheduler.delete_task(schedule_id):
            return jsonify({"ok": False, "error": "定时任务不存在"}), 404
        return jsonify({"ok": True})

    @app.route("/api/ai/transcribe", methods=["POST"])
    def api_ai_transcribe():
        if not _verify_ai_access():
            return jsonify({"ok": False, "error": "未授权"}), 403
        if "file" not in request.files:
            return jsonify({"ok": False, "error": "未收到音频文件"}), 400
        f = request.files["file"]
        raw_audio = f.read()
        fname = f.filename or "voice.wav"
        mtype = f.mimetype or "audio/wav"
        auto_exec = str(request.form.get("auto_execute", "1")).strip() in ("1", "true", "yes")
        if auto_exec and request.headers.get("Sec-Fetch-Site") == "cross-site":
            return jsonify({"ok": False, "error": "禁止跨站执行语音指令"}), 403
        monitor_id = int(request.form.get("monitor", "0") or 0)
        try:
            transcript = ai_mgr.transcribe_audio(raw_audio, filename=fname, mime_type=mtype)
            if not transcript:
                return jsonify({"ok": False, "error": "未识别出清晰的语音指令，请靠近麦克风重试"}), 400
            task_snap = None
            if auto_exec:
                if not db.get_settings().get("remote_control_enabled", True):
                    return jsonify({"ok": False, "error": "宿主机已在设置中关闭远程控制", "text": transcript}), 403
                task_snap = ai_mgr.start_task(instruction=transcript, monitor_id=monitor_id, session=_ai_session())
            return jsonify({"ok": True, "text": transcript, "task": task_snap})
        except Exception as exc:
            return jsonify({"ok": False, "error": str(exc)}), 502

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
        try:
            result = uploader.init_upload(
                fingerprint=fingerprint,
                filename=filename,
                total_size=total_size,
                chunk_size=chunk_size,
                mime_type=mime_type,
                source=source_label,
            )
        except OSError as exc:
            return jsonify({"error": str(exc)}), 507
        return jsonify(result)

    @app.route("/api/uploads/<upload_id>/status", methods=["GET"])
    def api_upload_status(upload_id: str):
        st = uploader.get_upload_status(upload_id)
        if st is None:
            return jsonify({"error": "上传会话不存在"}), 404
        return jsonify(st)

    @app.route("/api/uploads/<upload_id>/chunk/<int:index>", methods=["PUT", "POST"])
    def api_upload_chunk(upload_id: str, index: int):
        if (request.mimetype or "").startswith("multipart/"):
            # Legacy clients: multipart/form-data (parsed by Werkzeug into a spooled temp file).
            part = request.files.get("chunk")
            if part is None:
                return jsonify({"error": "缺少分片数据"}), 400
            ok, info = uploader.save_chunk(upload_id, index, part.stream)
        else:
            # Raw application/octet-stream body: streamed straight to disk, no parsing or buffering.
            ok, info = uploader.save_chunk(upload_id, index, request.stream, request.content_length)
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


def find_available_port(preferred: int, exclude: set = None) -> int:
    skip = set(exclude or set()) | {18788, 18789}
    for p in range(preferred, preferred + 30):
        if p in skip:
            continue
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            try:
                s.bind(("0.0.0.0", p))
                return p
            except OSError:
                continue
    return preferred


class DualWerkzeugServer:
    """Supervises both the primary HTTP server and the companion HTTPS server (for iOS/WAN mic & WebRTC)."""

    def __init__(self, http_srv, https_srv=None, http_port: int = 8787, https_port: int = None):
        self.http_srv = http_srv
        self.https_srv = https_srv
        self.http_port = http_port
        self.https_port = https_port

    def shutdown(self):
        for s in (self.https_srv, self.http_srv):
            if s is not None:
                try:
                    s.shutdown()
                except Exception:
                    pass

    def server_close(self):
        for s in (self.https_srv, self.http_srv):
            if s is not None:
                try:
                    s.server_close()
                except Exception:
                    pass


def start_dual_werkzeug_servers(flask_app, http_port: int) -> DualWerkzeugServer:
    flask_app.config["SERVER_PORT"] = int(http_port)
    handler_cls = make_lanbridge_request_handler(flask_app)

    http_srv = make_server(
        "0.0.0.0",
        int(http_port),
        flask_app,
        threaded=True,
        request_handler=handler_cls,
    )
    http_srv.daemon_threads = True
    http_srv.block_on_close = False

    https_srv = None
    https_port = None
    try:
        addrs = get_lan_addresses()
        extra_ips = [a["ip"] for a in addrs if a.get("ip")]
        extra_dns = []
        ts_info = get_tailscale_info(http_port)
        if ts_info.get("ip"):
            extra_ips.append(ts_info["ip"])
        if ts_info.get("dns_name"):
            extra_dns.append(ts_info["dns_name"])

        ssl_ctx, tls_meta = build_server_ssl_context(
            DATA_DIR, extra_ips=extra_ips, extra_dns=extra_dns
        )
        if ssl_ctx is not None:
            cand_https = find_available_port(int(http_port) + 1, exclude={int(http_port)})
            https_srv = make_server(
                "0.0.0.0",
                int(cand_https),
                flask_app,
                threaded=True,
                request_handler=handler_cls,
                ssl_context=ssl_ctx,
            )
            https_srv.daemon_threads = True
            https_srv.block_on_close = False
            # Silence benign self-signed TLS probe resets before user accepts browser certificate
            https_srv.handle_error = lambda *_a, **_kw: None
            https_port = int(cand_https)
            flask_app.config["HTTPS_PORT"] = https_port
            flask_app.config["TLS_CA_CERT_PATH"] = tls_meta.get("ca_cert_path", "")
        else:
            flask_app.config["HTTPS_PORT"] = None
    except Exception:
        https_srv = None
        https_port = None
        flask_app.config["HTTPS_PORT"] = None

    t_http = threading.Thread(
        target=http_srv.serve_forever,
        kwargs={"poll_interval": 0.08},
        name=f"LanBridgeHTTP-{http_port}",
        daemon=True,
    )
    t_http.start()

    if https_srv is not None:
        t_https = threading.Thread(
            target=https_srv.serve_forever,
            kwargs={"poll_interval": 0.08},
            name=f"LanBridgeHTTPS-{https_port}",
            daemon=True,
        )
        t_https.start()

    return DualWerkzeugServer(
        http_srv=http_srv,
        https_srv=https_srv,
        http_port=int(http_port),
        https_port=https_port,
    )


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
