// perception-helper.exe: image-free perception for computer-use-mcp on Windows.
//
// The Windows counterpart of perception-helper.swift, speaking the same protocol so the TypeScript
// side (src/utils/perception*.ts) is shared. Built by `npm run build` (scripts/build-helper.mjs) with
// the C# compiler that ships with the .NET Framework in every Windows install, so there is nothing to
// install. That compiler only takes C# 5: no string interpolation, ?. or tuples.
//
// A long-lived process: one JSON request per line on stdin, one JSON reply per line on stdout.
//
//   request:  {"id": N, "cmd": "...", ...args}
//   reply:    {"id": N, "result": {...}}  or  {"id": N, "error": "...", "code": "..."}
//
// Coordinates are in the server's logical space: what a DPI-unaware process such as node (and so
// nut-js) sees, i.e. physical pixels divided by the system scale (1707x1067 for 2560x1600 at 150%).
// The helper itself is per-monitor DPI aware, so captures for OCR are taken at full resolution.
//
// Commands and results are those of perception-helper.swift. UI Automation control types are
// reported as the Accessibility role names the TypeScript side ranks and prints (Button -> AXButton,
// Edit -> AXTextField, Text -> AXStaticText, ...). "press" runs the element's Invoke pattern (or
// Toggle, SelectionItem, ExpandCollapse, whichever it has) rather than AXPress.
//
// Any request may carry "exclude": pid, the overlay helper's process, as for the Swift helper: screen
// captures (ocr, ocrfind, thumb, pixel) then leave its windows out, through the Magnification API.
//
// Extra error code: "no_desktop" when the input desktop isn't the user's (lock screen, screen saver,
// UAC prompt), where nothing can be read or captured.

using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Automation;

class HelperError : Exception {
	public readonly string Code;
	public HelperError(string code, string message) : base(message) { Code = code; }
}

static class Native {
	[StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
	[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
	[StructLayout(LayoutKind.Sequential)]
	public struct MONITORINFO {
		public int cbSize;
		public RECT rcMonitor;
		public RECT rcWork;
		public uint dwFlags;
	}
	public delegate bool EnumWindowsProc(IntPtr hwnd, IntPtr lParam);
	public delegate bool MonitorEnumProc(IntPtr hMonitor, IntPtr hdcMonitor, ref RECT lprcMonitor, IntPtr dwData);

	[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
	[DllImport("user32.dll")] public static extern uint GetDpiForSystem();
	[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
	[DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr hwnd, uint flags);
	[DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc proc, IntPtr lParam);
	[DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr parent, EnumWindowsProc proc, IntPtr lParam);
	[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
	[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hwnd);
	[DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr hwnd, uint cmd);
	[DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr hwnd, int index);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int max);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hwnd, StringBuilder text, int max);
	[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
	[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
	[DllImport("user32.dll")] public static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
	[DllImport("user32.dll")] public static extern bool CloseDesktop(IntPtr desktop);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool GetUserObjectInformation(IntPtr obj, int index, StringBuilder info, int length, out int needed);
	[DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr hwnd);
	[DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr hwnd, IntPtr dc);
	[DllImport("gdi32.dll")] public static extern IntPtr CreateCompatibleDC(IntPtr dc);
	[DllImport("gdi32.dll")] public static extern IntPtr CreateCompatibleBitmap(IntPtr dc, int w, int h);
	[DllImport("gdi32.dll")] public static extern IntPtr SelectObject(IntPtr dc, IntPtr obj);
	[DllImport("gdi32.dll")] public static extern bool BitBlt(IntPtr dst, int x, int y, int w, int h, IntPtr src, int sx, int sy, uint rop);
	[DllImport("gdi32.dll")] public static extern bool DeleteObject(IntPtr obj);
	[DllImport("gdi32.dll")] public static extern bool DeleteDC(IntPtr dc);
	[DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hwnd, int attr, out int value, int size);
	[DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hwnd, int attr, out RECT value, int size);
	[DllImport("kernel32.dll")] public static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
	[DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr handle);
	[DllImport("kernel32.dll", CharSet = CharSet.Unicode)] public static extern bool QueryFullProcessImageName(IntPtr process, int flags, StringBuilder path, ref int size);
	[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
	[DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr hwnd);
	[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hwnd, int cmd);
	[DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr hwnd);
	[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hwnd, IntPtr hWndInsertAfter, int X, int Y, int cx, int cy, uint uFlags);
	[DllImport("user32.dll")] public static extern bool EnumDisplayMonitors(IntPtr hdc, IntPtr lprcClip, MonitorEnumProc lpfnEnum, IntPtr dwData);
	[DllImport("user32.dll")] public static extern bool GetMonitorInfo(IntPtr hMonitor, ref MONITORINFO lpmi);
	[DllImport("user32.dll")] public static extern IntPtr MonitorFromWindow(IntPtr hwnd, uint dwFlags);
	[DllImport("user32.dll")] public static extern bool AttachThreadInput(uint attach, uint to, bool on);
	[DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
	[DllImport("user32.dll", SetLastError = true)] public static extern uint SendInput(uint count, INPUT[] inputs, int size);
	[StructLayout(LayoutKind.Sequential)] public struct MOUSEINPUT { public int dx, dy; public uint mouseData, dwFlags, time; public IntPtr dwExtraInfo; }
	// MOUSEINPUT is the union's largest member, so this has INPUT's size and union offset on 32 and 64 bit
	[StructLayout(LayoutKind.Sequential)] public struct INPUT { public uint type; public MOUSEINPUT mi; }
	[DllImport("oleacc.dll")] public static extern int AccessibleObjectFromWindow(IntPtr hwnd, uint id, ref Guid iid, [MarshalAs(UnmanagedType.IUnknown)] out object obj);
	[DllImport("advapi32.dll")] public static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
	[DllImport("advapi32.dll")] public static extern bool GetTokenInformation(IntPtr token, int cls, out int info, int length, out int returned);

	public const uint GA_ROOT = 2;
	public const uint GW_OWNER = 4;
	public const int GWL_STYLE = -16;
	public const int GWL_EXSTYLE = -20;
	public const int WS_EX_TOOLWINDOW = 0x80;
	public const int WS_EX_APPWINDOW = 0x40000;
	public const int WS_EX_NOACTIVATE = 0x08000000;
	public const int DWMWA_EXTENDED_FRAME_BOUNDS = 9;
	public const int DWMWA_CLOAKED = 14;
	public const uint SRCCOPY = 0x00CC0020;
	public const uint CAPTUREBLT = 0x40000000;
	public const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;
	public const uint MONITOR_DEFAULTTONEAREST = 2;
	public const uint MONITORINFOF_PRIMARY = 1;
	public const uint SWP_NOZORDER = 0x0004;
}

class MonInfo {
	public int Id;
	public IntPtr Handle;
	public bool Primary;
	public Rectangle Bounds;
	public Rectangle Work;
}

/// One top-level window that belongs to an app the user can see.
class AppWindow {
	public IntPtr Hwnd;
	public uint Pid;
	public string Title;
	public string Process;    // "chrome"
	public string Name;       // "Google Chrome": the exe's file description, else the process name
	public string Executable; // "chrome.exe"
}

static class Helper {
	static readonly JavaScriptSerializer Json = new JavaScriptSerializer { MaxJsonLength = int.MaxValue, RecursionLimit = 64 };
	static StreamWriter stdout;
	static readonly object outLock = new object();
	/// Physical pixels per logical point: the system DPI that DPI-unaware processes (node) are scaled to.
	public static double Scale = 1;

	static void Emit(Dictionary<string, object> message) {
		string line = Json.Serialize(message);
		lock (outLock) {
			stdout.Write(line);
			stdout.Write('\n');
			stdout.Flush();
		}
	}

	static int Main() {
		// Per-monitor aware v2: UI Automation rects and captures in physical pixels
		try { Native.SetProcessDpiAwarenessContext(new IntPtr(-4)); } catch (Exception) { }
		try { Scale = Native.GetDpiForSystem() / 96.0; } catch (Exception) { Scale = 1; }
		if (Scale <= 0) Scale = 1;

		var stdin = new StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false));
		stdout = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false));
		string line;
		while ((line = stdin.ReadLine()) != null) {
			if (line.Trim().Length == 0) continue;
			Dictionary<string, object> req;
			try {
				req = Json.Deserialize<Dictionary<string, object>>(line);
			} catch (Exception) {
				Emit(new Dictionary<string, object> { { "id", -1 }, { "error", "Malformed request" }, { "code", "bad_request" } });
				continue;
			}

			object id = req.ContainsKey("id") ? req["id"] : -1;
			try {
				Emit(new Dictionary<string, object> { { "id", id }, { "result", Handle(req) } });
			} catch (HelperError e) {
				Emit(new Dictionary<string, object> { { "id", id }, { "error", e.Message }, { "code", e.Code } });
			} catch (Exception e) {
				Emit(new Dictionary<string, object> { { "id", id }, { "error", e.GetType().Name + ": " + e.Message }, { "code", "failed" } });
			}
		}

		return 0;
	}

	static Dictionary<string, object> Handle(Dictionary<string, object> req) {
		string cmd = Str(req, "cmd") ?? "";
		// The overlay helper's process, when it is showing: captures leave its windows out
		double? exclude = Num(req, "exclude");
		excludePid = exclude.HasValue ? (uint)exclude.Value : 0;
		switch (cmd) {
		case "preflight": {
			string desktop = InputDesktopName();
			return new Dictionary<string, object> {
				{ "accessibility", true }, { "screen_capture", desktop == "Default" }, { "desktop", desktop ?? "" }, { "scale", Scale },
			};
		}
		case "tree": return Tree(req);
		case "windows": return WindowsList();
		case "activate": return Activate(req);
		case "movewindow": return MoveWindowToMonitor(req);
		case "press": return Press(req);
		case "hittest": return HitTest(req);
		case "ocr": return Ocr(req, null);
		case "ocrfind": return Ocr(req, Str(req, "text"));
		case "thumb": return Thumb(req);
		case "screenshot": return Screenshot(req);
		case "pixel": return Pixel(req);
		case "matchapp": {
			// For the unit tests: which of `apps` ([[name, process, executable]]) `text` names
			var apps = new List<AppWindow>();
			var raw = req.ContainsKey("apps") ? req["apps"] as ArrayList : null;
			if (raw != null) {
				foreach (object o in raw) {
					var a = o as ArrayList;
					apps.Add(new AppWindow {
						Name = a != null && a.Count > 0 ? a[0] as string : null,
						Process = a != null && a.Count > 1 ? a[1] as string : null,
						Executable = a != null && a.Count > 2 ? a[2] as string : null,
						Title = a != null && a.Count > 3 ? a[3] as string : null,
					});
				}
			}

			return new Dictionary<string, object> { { "index", BestApp(Str(req, "text") ?? "", apps) } };
		}
		default: throw new HelperError("bad_request", "Unknown command " + cmd);
		}
	}

	// MARK: - Request arguments

	static string Str(Dictionary<string, object> req, string key) {
		object v;
		return req.TryGetValue(key, out v) ? v as string : null;
	}

	static double? Num(Dictionary<string, object> req, string key) {
		object v;
		if (!req.TryGetValue(key, out v) || v == null) return null;
		if (v is int) return (int)v;
		if (v is long) return (long)v;
		if (v is decimal) return (double)(decimal)v;
		if (v is double) return (double)v;
		return null;
	}

	static int IntArg(Dictionary<string, object> req, string key, int fallback) {
		double? v = Num(req, key);
		return v.HasValue ? (int)v.Value : fallback;
	}

	static bool BoolArg(Dictionary<string, object> req, string key) {
		object v;
		return req.TryGetValue(key, out v) && v is bool && (bool)v;
	}

	/// The request's logical rect as a physical-pixel rectangle.
	static Rectangle PhysicalRect(Dictionary<string, object> req) {
		double? x = Num(req, "x"), y = Num(req, "y"), w = Num(req, "w"), h = Num(req, "h");
		if (!x.HasValue || !y.HasValue || !w.HasValue || !h.HasValue || w.Value <= 0 || h.Value <= 0) {
			throw new HelperError("bad_request", "x, y, w, h required");
		}

		int px = (int)Math.Floor(x.Value * Scale), py = (int)Math.Floor(y.Value * Scale);
		int pr = (int)Math.Ceiling((x.Value + w.Value) * Scale), pb = (int)Math.Ceiling((y.Value + h.Value) * Scale);
		return new Rectangle(px, py, Math.Max(1, pr - px), Math.Max(1, pb - py));
	}

	static double L(double physical) { return Math.Round(physical / Scale * 100) / 100; }

	// MARK: - Desktop

	/// "Default" for the user's desktop; "Winlogon" for the lock screen or UAC, "Screen-saver" for a screen saver.
	static string InputDesktopName() {
		IntPtr desktop = Native.OpenInputDesktop(0, false, 0x0001 /* DESKTOP_READOBJECTS */);
		if (desktop == IntPtr.Zero) return null;
		try {
			var name = new StringBuilder(256);
			int needed;
			return Native.GetUserObjectInformation(desktop, 2 /* UOI_NAME */, name, name.Capacity * 2, out needed) ? name.ToString() : null;
		} finally {
			Native.CloseDesktop(desktop);
		}
	}

	static void RequireDesktop() {
		string name = InputDesktopName();
		if (name != null && !string.Equals(name, "Default", StringComparison.OrdinalIgnoreCase)) {
			string what = name.IndexOf("screen", StringComparison.OrdinalIgnoreCase) >= 0 ? "a screen saver is running"
				: "the screen is locked or a UAC prompt is showing";
			throw new HelperError("no_desktop", "Windows isn't showing the desktop (" + what + "), so nothing on screen can be read until it is dismissed");
		}
	}

	// MARK: - Apps and windows

	static string WindowText(IntPtr hwnd) {
		var sb = new StringBuilder(512);
		Native.GetWindowText(hwnd, sb, sb.Capacity);
		return sb.ToString();
	}

	static string ClassName(IntPtr hwnd) {
		var sb = new StringBuilder(256);
		Native.GetClassName(hwnd, sb, sb.Capacity);
		return sb.ToString();
	}

	static readonly Dictionary<uint, string[]> processInfo = new Dictionary<uint, string[]>();

	/// [process name, display name, executable] for a pid, cached.
	static string[] ProcessInfo(uint pid) {
		string[] info;
		if (processInfo.TryGetValue(pid, out info)) return info;
		string path = null;
		IntPtr h = Native.OpenProcess(Native.PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
		if (h != IntPtr.Zero) {
			var sb = new StringBuilder(1024);
			int size = sb.Capacity;
			if (Native.QueryFullProcessImageName(h, 0, sb, ref size)) path = sb.ToString();
			Native.CloseHandle(h);
		}

		string exe = path != null ? Path.GetFileName(path) : null;
		string proc = exe != null ? Path.GetFileNameWithoutExtension(exe) : "pid " + pid;
		string name = null;
		try {
			if (path != null) {
				name = FileVersionInfo.GetVersionInfo(path).FileDescription;
				if (name != null) name = name.Trim();
			}
		} catch (Exception) { }

		info = new[] { proc, string.IsNullOrEmpty(name) ? proc : name, exe ?? proc };
		processInfo[pid] = info;
		return info;
	}

	/// Whether the process runs elevated, which a normal process can neither read nor send input to.
	static bool IsElevated(uint pid) {
		IntPtr h = Native.OpenProcess(Native.PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
		if (h == IntPtr.Zero) return false;
		try {
			IntPtr token;
			if (!Native.OpenProcessToken(h, 0x0008 /* TOKEN_QUERY */, out token)) return false;
			try {
				int elevated, returned;
				return Native.GetTokenInformation(token, 20 /* TokenElevation */, out elevated, 4, out returned) && elevated != 0;
			} finally {
				Native.CloseHandle(token);
			}
		} finally {
			Native.CloseHandle(h);
		}
	}

	static bool WindowFrame(IntPtr hwnd, out Native.RECT frame) {
		if (Native.DwmGetWindowAttribute(hwnd, Native.DWMWA_EXTENDED_FRAME_BOUNDS, out frame, 16) == 0 && frame.Right > frame.Left && frame.Bottom > frame.Top) {
			return true;
		}
		return Native.GetWindowRect(hwnd, out frame) && frame.Right > frame.Left && frame.Bottom > frame.Top;
	}

	static List<MonInfo> GetMonitors() {
		var raw = new List<MonInfo>();
		Native.EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, delegate(IntPtr hMon, IntPtr hdc, ref Native.RECT rc, IntPtr data) {
			Native.MONITORINFO mi = new Native.MONITORINFO();
			mi.cbSize = Marshal.SizeOf(typeof(Native.MONITORINFO));
			if (Native.GetMonitorInfo(hMon, ref mi)) {
				int mw = Math.Max(1, mi.rcMonitor.Right - mi.rcMonitor.Left);
				int mh = Math.Max(1, mi.rcMonitor.Bottom - mi.rcMonitor.Top);
				int ww = Math.Max(1, mi.rcWork.Right - mi.rcWork.Left);
				int wh = Math.Max(1, mi.rcWork.Bottom - mi.rcWork.Top);
				raw.Add(new MonInfo {
					Handle = hMon,
					Primary = (mi.dwFlags & Native.MONITORINFOF_PRIMARY) != 0 || (mi.rcMonitor.Left == 0 && mi.rcMonitor.Top == 0),
					Bounds = new Rectangle(mi.rcMonitor.Left, mi.rcMonitor.Top, mw, mh),
					Work = new Rectangle(mi.rcWork.Left, mi.rcWork.Top, ww, wh),
				});
			}
			return true;
		}, IntPtr.Zero);

		if (raw.Count == 0) {
			raw.Add(new MonInfo {
				Id = 1,
				Handle = IntPtr.Zero,
				Primary = true,
				Bounds = new Rectangle(0, 0, 1920, 1080),
				Work = new Rectangle(0, 0, 1920, 1040),
			});
			return raw;
		}

		raw.Sort(delegate(MonInfo a, MonInfo b) {
			int p = b.Primary.CompareTo(a.Primary);
			if (p != 0) return p;
			int x = a.Bounds.X.CompareTo(b.Bounds.X);
			if (x != 0) return x;
			return a.Bounds.Y.CompareTo(b.Bounds.Y);
		});
		for (int i = 0; i < raw.Count; i++) raw[i].Id = i + 1;
		return raw;
	}

	static MonInfo MonitorOfWindow(IntPtr hwnd, List<MonInfo> mons) {
		if (mons == null || mons.Count == 0) return null;
		if (hwnd != IntPtr.Zero) {
			IntPtr hm = Native.MonitorFromWindow(hwnd, Native.MONITOR_DEFAULTTONEAREST);
			if (hm != IntPtr.Zero) {
				for (int i = 0; i < mons.Count; i++) {
					if (mons[i].Handle == hm) return mons[i];
				}
			}
			Native.RECT r;
			if (WindowFrame(hwnd, out r)) {
				int cx = (r.Left + r.Right) / 2, cy = (r.Top + r.Bottom) / 2;
				for (int i = 0; i < mons.Count; i++) {
					if (mons[i].Bounds.Contains(cx, cy)) return mons[i];
				}
			}
		}
		return mons[0];
	}

	static Dictionary<string, object> WindowsList() {
		var mons = GetMonitors();
		var monOut = new List<Dictionary<string, object>>();
		for (int i = 0; i < mons.Count; i++) {
			MonInfo m = mons[i];
			monOut.Add(new Dictionary<string, object> {
				{ "id", m.Id },
				{ "primary", m.Primary },
				{ "x", (int)Math.Round(L(m.Bounds.X)) },
				{ "y", (int)Math.Round(L(m.Bounds.Y)) },
				{ "w", (int)Math.Round(L(m.Bounds.Width)) },
				{ "h", (int)Math.Round(L(m.Bounds.Height)) },
			});
		}

		IntPtr fg = Native.GetForegroundWindow();
		IntPtr fgRoot = fg != IntPtr.Zero ? Native.GetAncestor(fg, Native.GA_ROOT) : IntPtr.Zero;
		if (fgRoot == IntPtr.Zero) fgRoot = fg;
		MonInfo fgMon = MonitorOfWindow(fgRoot, mons);

		var wins = AppWindows();
		var winOut = new List<Dictionary<string, object>>();
		for (int i = 0; i < wins.Count && winOut.Count < 40; i++) {
			AppWindow w = wins[i];
			if (excludePid != 0 && w.Pid == excludePid) continue;
			if (w.Title == "Program Manager") continue;
			bool min = Native.IsIconic(w.Hwnd);
			MonInfo wm = MonitorOfWindow(w.Hwnd, mons);
			var item = new Dictionary<string, object> {
				{ "app", w.Name },
				{ "process", w.Process },
				{ "title", w.Title },
				{ "minimized", min },
				{ "front", fgRoot != IntPtr.Zero && (w.Hwnd == fgRoot || SameApp(fgRoot, w)) },
				{ "monitor", wm != null ? wm.Id : 1 },
			};
			Native.RECT rf;
			if (!min && WindowFrame(w.Hwnd, out rf)) {
				item["x"] = (int)Math.Round(L(rf.Left));
				item["y"] = (int)Math.Round(L(rf.Top));
				item["w"] = (int)Math.Round(L(rf.Right - rf.Left));
				item["h"] = (int)Math.Round(L(rf.Bottom - rf.Top));
			}
			winOut.Add(item);
		}

		return new Dictionary<string, object> {
			{ "monitors", monOut },
			{ "foreground_monitor", fgMon != null ? fgMon.Id : 1 },
			{ "windows", winOut },
		};
	}

	static Dictionary<string, object> MoveWindowToMonitor(Dictionary<string, object> req) {
		RequireDesktop();
		var mons = GetMonitors();
		int wantId = IntArg(req, "monitor", 1);
		if (wantId < 1 || wantId > mons.Count) {
			throw new HelperError("bad_monitor", "Invalid monitor " + wantId + " (available: 1.." + mons.Count + ")");
		}
		MonInfo dst = mons[wantId - 1];
		AppWindow win = PickWindow(Str(req, "app"), Str(req, "window"));
		MonInfo src = MonitorOfWindow(win.Hwnd, mons);

		if (Native.IsIconic(win.Hwnd)) Native.ShowWindow(win.Hwnd, 9 /* SW_RESTORE */);
		bool wasMax = Native.IsZoomed(win.Hwnd);
		if (wasMax) Native.ShowWindow(win.Hwnd, 9 /* SW_RESTORE */);

		Native.RECT cur;
		if (!Native.GetWindowRect(win.Hwnd, out cur)) {
			throw new HelperError("failed", "Could not read window bounds for " + win.Name);
		}
		int cw = Math.Max(200, cur.Right - cur.Left);
		int ch = Math.Max(150, cur.Bottom - cur.Top);
		int nw = Math.Min(cw, dst.Work.Width);
		int nh = Math.Min(ch, dst.Work.Height);
		int nx = dst.Work.X + Math.Max(0, (dst.Work.Width - nw) / 2);
		int ny = dst.Work.Y + Math.Max(0, (dst.Work.Height - nh) / 2);

		Native.SetWindowPos(win.Hwnd, IntPtr.Zero, nx, ny, nw, nh, Native.SWP_NOZORDER);
		if (wasMax) Native.ShowWindow(win.Hwnd, 3 /* SW_MAXIMIZE */);
		Native.SetForegroundWindow(win.Hwnd);

		Native.RECT after;
		WindowFrame(win.Hwnd, out after);
		return new Dictionary<string, object> {
			{ "moved", src == null || src.Id != dst.Id },
			{ "from_monitor", src != null ? src.Id : 1 },
			{ "monitor", dst.Id },
			{ "monitor_count", mons.Count },
			{ "app", win.Name },
			{ "title", win.Title },
			{ "x", (int)Math.Round(L(after.Left)) },
			{ "y", (int)Math.Round(L(after.Top)) },
			{ "w", (int)Math.Round(L(after.Right - after.Left)) },
			{ "h", (int)Math.Round(L(after.Bottom - after.Top)) },
		};
	}

	static bool IsCloaked(IntPtr hwnd) {
		int cloaked;
		return Native.DwmGetWindowAttribute(hwnd, Native.DWMWA_CLOAKED, out cloaked, 4) == 0 && cloaked != 0;
	}

	/// The app behind a top-level window. A UWP app's frame (ApplicationFrameHost) is reported as the
	/// app it hosts, whose CoreWindow is a child of the frame.
	static AppWindow Describe(IntPtr hwnd) {
		uint pid;
		Native.GetWindowThreadProcessId(hwnd, out pid);
		if (ClassName(hwnd) == "ApplicationFrameWindow") {
			uint hosted = 0;
			Native.EnumChildWindows(hwnd, (child, l) => {
				uint p;
				Native.GetWindowThreadProcessId(child, out p);
				if (p != pid && ClassName(child) == "Windows.UI.Core.CoreWindow") {
					hosted = p;
					return false;
				}

				return true;
			}, IntPtr.Zero);
			if (hosted != 0) pid = hosted;
		}

		string[] info = ProcessInfo(pid);
		return new AppWindow { Hwnd = hwnd, Pid = pid, Title = WindowText(hwnd), Process = info[0], Name = info[1], Executable = info[2] };
	}

	/// Visible, uncloaked, unowned top-level windows with a title, front to back: the ones on the taskbar.
	static List<AppWindow> AppWindows() {
		var list = new List<AppWindow>();
		Native.EnumWindows((hwnd, l) => {
			if (!Native.IsWindowVisible(hwnd) || IsCloaked(hwnd)) return true;
			int ex = Native.GetWindowLong(hwnd, Native.GWL_EXSTYLE);
			bool owned = Native.GetWindow(hwnd, Native.GW_OWNER) != IntPtr.Zero;
			if ((ex & Native.WS_EX_TOOLWINDOW) != 0 && (ex & Native.WS_EX_APPWINDOW) == 0) return true;
			if (owned && (ex & Native.WS_EX_APPWINDOW) == 0) return true;
			if (WindowText(hwnd).Length == 0) return true;
			list.Add(Describe(hwnd));
			return true;
		}, IntPtr.Zero);
		return list;
	}

	static string Squash(string s) {
		if (s == null) return "";
		var sb = new StringBuilder();
		foreach (char c in s.ToLowerInvariant()) if (!char.IsWhiteSpace(c)) sb.Append(c);
		return sb.ToString();
	}

	/// How well `query` names an app, best first: 0 its name or process name; 1 the same ignoring
	/// spaces and case, or its executable ("RobloxStudio" for "Roblox Studio", "chrome.exe"); 2 a prefix
	/// of its name; 3 a word of its name ("Chrome" for "Google Chrome"); 4 its window's title starts
	/// with it ("Settings", "Calculator" for UWP apps hosted by ApplicationFrameHost). -1 if none.
	static int AppMatchRank(string query, AppWindow a) {
		string q = query.ToLowerInvariant().Trim();
		if (q.Length == 0) return -1;
		string name = (a.Name ?? "").ToLowerInvariant();
		string proc = (a.Process ?? "").ToLowerInvariant();
		if (name == q || proc == q) return 0;
		string sq = Squash(query);
		if (sq == Squash(a.Name) || sq == Squash(a.Process) || sq == Squash(a.Executable)) return 1;
		if (name.StartsWith(q)) return 2;
		foreach (string word in name.Split(' ', '-', '_')) if (word == q) return 3;
		string title = (a.Title ?? "").ToLowerInvariant();
		if (title.Length > 0 && (title == q || title.StartsWith(q + " ") || title.EndsWith(" " + q) || title.Contains(" - " + q))) return 4;
		return -1;
	}

	/// The index of the app `query` names best; ties go to the first (frontmost) window.
	static int BestApp(string query, List<AppWindow> apps) {
		int best = -1, bestRank = int.MaxValue;
		for (int i = 0; i < apps.Count; i++) {
			int r = AppMatchRank(query, apps[i]);
			if (r >= 0 && r < bestRank) {
				best = i;
				bestRank = r;
			}
		}

		return best;
	}

	/// The window to read: of app `app` (else the foreground window's app), the one whose title
	/// contains `title`, else its frontmost window.
	static AppWindow PickWindow(string app, string title) {
		var windows = AppWindows();
		AppWindow chosen;
		if (!string.IsNullOrEmpty(app)) {
			int best = BestApp(app, windows);
			if (best < 0) {
				var names = windows.Select(w => w.Name).Distinct().Take(15).ToList();
				throw new HelperError("no_app", "No running app named \"" + app + "\"; apps with windows: " + (names.Count == 0 ? "none" : string.Join(", ", names)));
			}

			chosen = windows[best];
		} else {
			IntPtr fg = Native.GetForegroundWindow();
			if (fg == IntPtr.Zero) {
				RequireDesktop();
				if (windows.Count == 0) throw new HelperError("no_window", "No window is in front");
				chosen = windows[0];
			} else {
				IntPtr root = Native.GetAncestor(fg, Native.GA_ROOT);
				chosen = Describe(root == IntPtr.Zero ? fg : root);
			}
		}

		var mine = windows.Where(w => w.Pid == chosen.Pid).ToList();
		if (!string.IsNullOrEmpty(title)) {
			var hit = mine.FirstOrDefault(w => w.Title.IndexOf(title, StringComparison.OrdinalIgnoreCase) >= 0);
			if (hit != null) return hit;
			throw new HelperError("no_window", chosen.Name + " has no window titled \"" + title + "\"; its windows: "
				+ (mine.Count == 0 ? "none" : string.Join(", ", mine.Select(w => "\"" + w.Title + "\""))));
		}

		// Prefer the window asked about (the foreground one) unless it's minimised
		if (!Native.IsIconic(chosen.Hwnd)) return chosen;
		var shown = mine.FirstOrDefault(w => !Native.IsIconic(w.Hwnd));
		return shown ?? chosen;
	}

	/// Whether a window belongs to the same app as `win` (its process, or the app a UWP frame hosts).
	static bool SameApp(IntPtr hwnd, AppWindow win) {
		if (hwnd == IntPtr.Zero) return false;
		IntPtr root = Native.GetAncestor(hwnd, Native.GA_ROOT);
		return Describe(root == IntPtr.Zero ? hwnd : root).Pid == win.Pid;
	}

	/// Bring an app's window to the front and give it the keyboard. Windows only lets the process
	/// that received the last input take the foreground, so a zero-length relative mouse move is sent
	/// first (it makes this process that one without moving anything); attaching to the foreground
	/// thread's input is the fallback.
	static Dictionary<string, object> Activate(Dictionary<string, object> req) {
		RequireDesktop();
		AppWindow win = PickWindow(Str(req, "app"), Str(req, "window"));
		if (Native.IsIconic(win.Hwnd)) Native.ShowWindow(win.Hwnd, 9 /* SW_RESTORE */);
		var nudge = new Native.INPUT[1];
		nudge[0].type = 0;
		nudge[0].mi.dwFlags = 0x0001; // MOUSEEVENTF_MOVE, 0,0
		Native.SendInput(1, nudge, Marshal.SizeOf(typeof(Native.INPUT)));
		bool ok = false;
		for (int attempt = 0; attempt < 3 && !ok; attempt++) {
			if (attempt == 1) {
				uint fgPid;
				IntPtr fg = Native.GetForegroundWindow();
				uint fgThread = Native.GetWindowThreadProcessId(fg, out fgPid), me = Native.GetCurrentThreadId();
				if (fg != IntPtr.Zero && fgThread != me && Native.AttachThreadInput(me, fgThread, true)) {
					Native.BringWindowToTop(win.Hwnd);
					Native.SetForegroundWindow(win.Hwnd);
					Native.AttachThreadInput(me, fgThread, false);
				}
			} else {
				Native.SetForegroundWindow(win.Hwnd);
			}

			for (int wait = 0; wait < 10 && !ok; wait++) {
				Thread.Sleep(20);
				IntPtr fg = Native.GetForegroundWindow();
				ok = fg == win.Hwnd || Native.GetAncestor(fg, Native.GA_ROOT) == win.Hwnd || SameApp(fg, win);
			}
		}

		// The app is in front, but one of its own dialogs has the focus (a modal prompt): say so
		IntPtr focus = Native.GetForegroundWindow();
		string dialog = null;
		if (ok && focus != win.Hwnd && Native.GetAncestor(focus, Native.GA_ROOT) != win.Hwnd) dialog = WindowText(focus);

		Native.RECT frame;
		var mons = GetMonitors();
		MonInfo wm = MonitorOfWindow(win.Hwnd, mons);
		var result = new Dictionary<string, object> {
			{ "app", win.Name },
			{ "title", win.Title },
			{ "front", ok },
			{ "monitor", wm != null ? wm.Id : 1 },
			{ "monitor_count", mons.Count },
		};
		if (dialog != null) result["dialog"] = dialog;
		if (!ok) {
			// Windows won't let a normal process take the foreground from an elevated window (UIPI)
			IntPtr fg = Native.GetForegroundWindow();
			if (fg != IntPtr.Zero) {
				AppWindow front = Describe(Native.GetAncestor(fg, Native.GA_ROOT));
				result["in_front"] = front.Name + " (\"" + front.Title + "\")";
				if (IsElevated(front.Pid) && !IsElevated((uint)Process.GetCurrentProcess().Id)) result["in_front_elevated"] = true;
			}
		}
		if (Native.DwmGetWindowAttribute(win.Hwnd, Native.DWMWA_EXTENDED_FRAME_BOUNDS, out frame, 16) == 0) {
			result["window"] = new Dictionary<string, object> {
				{ "x", L(frame.Left) }, { "y", L(frame.Top) }, { "w", L(frame.Right - frame.Left) }, { "h", L(frame.Bottom - frame.Top) },
			};
		}

		return result;
	}

	// MARK: - UI Automation tree

	static readonly Dictionary<int, string> roles = new Dictionary<int, string> {
		{ ControlType.Button.Id, "AXButton" },
		{ ControlType.Calendar.Id, "AXGroup" },
		{ ControlType.CheckBox.Id, "AXCheckBox" },
		{ ControlType.ComboBox.Id, "AXComboBox" },
		{ ControlType.Custom.Id, "AXGroup" },
		{ ControlType.DataGrid.Id, "AXTable" },
		{ ControlType.DataItem.Id, "AXRow" },
		{ ControlType.Document.Id, "AXTextArea" },
		{ ControlType.Edit.Id, "AXTextField" },
		{ ControlType.Group.Id, "AXGroup" },
		{ ControlType.Header.Id, "AXGroup" },
		{ ControlType.HeaderItem.Id, "AXButton" },
		{ ControlType.Hyperlink.Id, "AXLink" },
		{ ControlType.Image.Id, "AXImage" },
		{ ControlType.List.Id, "AXList" },
		{ ControlType.ListItem.Id, "AXCell" },
		{ ControlType.Menu.Id, "AXMenu" },
		{ ControlType.MenuBar.Id, "AXMenuBar" },
		{ ControlType.MenuItem.Id, "AXMenuItem" },
		{ ControlType.Pane.Id, "AXGroup" },
		{ ControlType.ProgressBar.Id, "AXProgressIndicator" },
		{ ControlType.RadioButton.Id, "AXRadioButton" },
		{ ControlType.ScrollBar.Id, "AXScrollBar" },
		{ ControlType.Separator.Id, "AXSplitter" },
		{ ControlType.Slider.Id, "AXSlider" },
		{ ControlType.Spinner.Id, "AXIncrementor" },
		{ ControlType.SplitButton.Id, "AXMenuButton" },
		{ ControlType.StatusBar.Id, "AXGroup" },
		{ ControlType.Tab.Id, "AXTabGroup" },
		{ ControlType.TabItem.Id, "AXTab" },
		{ ControlType.Table.Id, "AXTable" },
		{ ControlType.Text.Id, "AXStaticText" },
		{ ControlType.Thumb.Id, "AXValueIndicator" },
		{ ControlType.TitleBar.Id, "AXGroup" },
		{ ControlType.ToolBar.Id, "AXToolbar" },
		{ ControlType.ToolTip.Id, "AXHelpTag" },
		{ ControlType.Tree.Id, "AXOutline" },
		{ ControlType.TreeItem.Id, "AXRow" },
		{ ControlType.Window.Id, "AXWindow" },
	};

	/// Element lists of the last few walks, for press and hittest.
	static readonly Dictionary<int, List<AutomationElement>> walks = new Dictionary<int, List<AutomationElement>>();
	static int walkCounter;
	/// Chromium render widgets already asked to turn on web accessibility
	static readonly HashSet<IntPtr> webAsked = new HashSet<IntPtr>();

	static CacheRequest TreeCache() {
		var cache = new CacheRequest();
		cache.TreeScope = TreeScope.Element | TreeScope.Descendants;
		cache.TreeFilter = Automation.ControlViewCondition;
		cache.AutomationElementMode = AutomationElementMode.Full;
		cache.Add(AutomationElement.NameProperty);
		cache.Add(AutomationElement.ControlTypeProperty);
		cache.Add(AutomationElement.BoundingRectangleProperty);
		cache.Add(AutomationElement.IsEnabledProperty);
		cache.Add(AutomationElement.HasKeyboardFocusProperty);
		cache.Add(AutomationElement.HelpTextProperty);
		cache.Add(AutomationElement.IsPasswordProperty);
		cache.Add(AutomationElement.IsOffscreenProperty);
		cache.Add(AutomationElement.ClassNameProperty);
		cache.Add(AutomationElement.IsValuePatternAvailableProperty);
		cache.Add(AutomationElement.IsTogglePatternAvailableProperty);
		cache.Add(AutomationElement.IsTextPatternAvailableProperty);
		cache.Add(ValuePattern.ValueProperty);
		cache.Add(TogglePattern.ToggleStateProperty);
		cache.Add(WindowPattern.IsModalProperty);
		return cache;
	}

	static object Cached(AutomationElement e, AutomationProperty p) {
		try {
			object v = e.GetCachedPropertyValue(p, true);
			return v == AutomationElement.NotSupported ? null : v;
		} catch (Exception) {
			return null;
		}
	}

	static string NonEmpty(object v) {
		string s = v as string;
		return string.IsNullOrEmpty(s) ? null : s;
	}

	class Walked {
		public List<Dictionary<string, object>> Nodes = new List<Dictionary<string, object>>();
		public List<AutomationElement> Elements = new List<AutomationElement>();
		public bool Truncated;
		public bool HasDocument;
		public Rect? Window;
	}

	static Walked Walk(IntPtr hwnd, int maxDepth, int maxNodes) {
		var w = new Walked();
		AutomationElement root;
		using (TreeCache().Activate()) {
			root = AutomationElement.FromHandle(hwnd);
		}

		// Iterative DFS so the output is in document order: (element, parent index, depth, parent role)
		var stack = new Stack<Tuple<AutomationElement, int, int, string>>();
		stack.Push(Tuple.Create(root, -1, 0, ""));
		while (stack.Count > 0) {
			var top = stack.Pop();
			AutomationElement e = top.Item1;
			int parent = top.Item2, depth = top.Item3;
			if (w.Nodes.Count >= maxNodes) {
				w.Truncated = true;
				break;
			}

			var type = Cached(e, AutomationElement.ControlTypeProperty) as ControlType;
			object rectObj = Cached(e, AutomationElement.BoundingRectangleProperty);
			Rect? rect = rectObj is System.Windows.Rect && !((System.Windows.Rect)rectObj).IsEmpty ? (Rect?)Rect.From((System.Windows.Rect)rectObj) : null;
			if (depth == 0) w.Window = rect;

			// Skip subtrees scrolled out of the window: lists and web pages expose all their rows
			if (depth > 0 && rect.HasValue && w.Window.HasValue && rect.Value.W > 0 && rect.Value.H > 0 && !rect.Value.Intersects(w.Window.Value)) {
				continue;
			}

			string role;
			if (type == null || !roles.TryGetValue(type.Id, out role)) role = "AXUnknown";
			if (type == ControlType.MenuItem && top.Item4 == "AXMenuBar") role = "AXMenuBarItem";
			if (type == ControlType.Document) {
				string cls = NonEmpty(Cached(e, AutomationElement.ClassNameProperty)) ?? "";
				// Chromium's (and Firefox's) page: a web area, as on macOS
				if (cls.StartsWith("Chrome_") || cls.StartsWith("Mozilla")) role = "AXWebArea";
				w.HasDocument = true;
			}

			var node = new Dictionary<string, object> { { "i", w.Nodes.Count }, { "p", parent }, { "d", depth }, { "role", role } };
			if (depth == 0) {
				object modal = Cached(e, WindowPattern.IsModalProperty);
				node["sub"] = modal is bool && (bool)modal ? "AXDialog" : "AXStandardWindow";
			}

			string name = NonEmpty(Cached(e, AutomationElement.NameProperty));
			if (name != null) node["title"] = name;
			string help = NonEmpty(Cached(e, AutomationElement.HelpTextProperty));
			if (help != null && help != name) node["desc"] = help;
			object isPassword = Cached(e, AutomationElement.IsPasswordProperty);
			bool password = isPassword is bool && (bool)isPassword;
			object hasToggle = Cached(e, AutomationElement.IsTogglePatternAvailableProperty);
			object hasValue = Cached(e, AutomationElement.IsValuePatternAvailableProperty);
			if (hasToggle is bool && (bool)hasToggle) {
				object state = Cached(e, TogglePattern.ToggleStateProperty);
				if (state is ToggleState) node["value"] = (ToggleState)state == ToggleState.On ? "1" : (ToggleState)state == ToggleState.Off ? "0" : "2";
			} else if (!password && hasValue is bool && (bool)hasValue) {
				string value = NonEmpty(Cached(e, ValuePattern.ValueProperty));
				// Text elements repeat their name as their value; links carry their URL
				if (value != null && value != name) node["value"] = value.Length > 500 ? value.Substring(0, 500) : value;
			}

			// Documents and rich edits (Notepad's page, Word) expose their text only through TextPattern
			object hasText = Cached(e, AutomationElement.IsTextPatternAvailableProperty);
			if (!password && !node.ContainsKey("value") && (type == ControlType.Document || type == ControlType.Edit) && hasText is bool && (bool)hasText) {
				try {
					object tp;
					if (e.TryGetCurrentPattern(TextPattern.Pattern, out tp)) {
						string text = ((TextPattern)tp).DocumentRange.GetText(500);
						if (!string.IsNullOrEmpty(text) && text != name) node["value"] = text;
					}
				} catch (Exception) { }
			}

			object enabled = Cached(e, AutomationElement.IsEnabledProperty);
			node["en"] = !(enabled is bool) || (bool)enabled;
			object focused = Cached(e, AutomationElement.HasKeyboardFocusProperty);
			if (focused is bool && (bool)focused) node["foc"] = true;
			if (rect.HasValue) {
				node["x"] = L(rect.Value.X);
				node["y"] = L(rect.Value.Y);
				node["w"] = L(rect.Value.W);
				node["h"] = L(rect.Value.H);
			}

			int index = w.Nodes.Count;
			w.Nodes.Add(node);
			w.Elements.Add(e);
			if (depth < maxDepth) {
				AutomationElementCollection children;
				try { children = e.CachedChildren; } catch (Exception) { children = null; }
				if (children != null) {
					for (int c = children.Count - 1; c >= 0; c--) stack.Push(Tuple.Create(children[c], index, depth + 1, role));
				}
			}
		}

		return w;
	}

	static Guid IID_IAccessible = new Guid("618736E0-3C3D-11CF-810C-00AA00389B71");

	/// Ask each Chromium render widget in the window that hasn't been asked yet for its MSAA object,
	/// which makes Chromium turn on web accessibility. Returns whether any widget was newly asked.
	/// Tracked per widget, not per process: a web view that opens later (a sign-in page inside an
	/// app whose main window was read first) is a new widget and gets asked too.
	static bool EnableChromiumAccessibility(IntPtr hwnd) {
		var widgets = new List<IntPtr>();
		Native.EnumChildWindows(hwnd, (child, l) => {
			if (ClassName(child) == "Chrome_RenderWidgetHostHWND" && !webAsked.Contains(child)) widgets.Add(child);
			return true;
		}, IntPtr.Zero);
		foreach (IntPtr widget in widgets) {
			webAsked.Add(widget);
			object acc;
			try {
				Native.AccessibleObjectFromWindow(widget, 0xFFFFFFFC /* OBJID_CLIENT */, ref IID_IAccessible, out acc);
				if (acc != null) Marshal.ReleaseComObject(acc);
			} catch (Exception) { }
		}

		return widgets.Count > 0;
	}

	static Dictionary<string, object> Tree(Dictionary<string, object> req) {
		RequireDesktop();
		AppWindow win = PickWindow(Str(req, "app"), Str(req, "window"));
		int maxDepth = IntArg(req, "maxDepth", 40), maxNodes = IntArg(req, "maxNodes", 5000);
		Walked w;
		try {
			w = Walk(win.Hwnd, maxDepth, maxNodes);
		} catch (Exception) {
			// A window closing mid-walk (a dialog being dismissed) makes UI Automation throw all sorts
			// (ElementNotAvailable, COM errors, even IndexOutOfRange from its cache): try once more,
			// then report it as gone, which wait_for treats as "not showing yet"
			Thread.Sleep(100);
			try {
				win = PickWindow(Str(req, "app"), Str(req, "window"));
				w = Walk(win.Hwnd, maxDepth, maxNodes);
			} catch (HelperError) {
				throw;
			} catch (Exception) {
				throw new HelperError("no_window", win.Name + "'s window closed while it was being read");
			}
		}

		// Chromium (Chrome, Edge, and Electron apps such as Discord or VS Code) builds its page's
		// accessibility tree only once an assistive client asks its render widget for it. The first
		// time a render widget shows up, ask, then wait for the page to show up in the tree.
		if (EnableChromiumAccessibility(win.Hwnd)) {
			var deadline = DateTime.UtcNow.AddSeconds(4);
			while (!w.HasDocument && DateTime.UtcNow < deadline) {
				Thread.Sleep(150);
				w = Walk(win.Hwnd, maxDepth, maxNodes);
			}
		}

		walkCounter++;
		walks[walkCounter] = w.Elements;
		walks.Remove(walkCounter - 4);
		var mons = GetMonitors();
		MonInfo wm = MonitorOfWindow(win.Hwnd, mons);
		var result = new Dictionary<string, object> {
			{ "walk", walkCounter },
			{ "app", win.Name },
			{ "pid", (int)win.Pid },
			{ "monitor", wm != null ? wm.Id : 1 },
			{ "monitor_count", mons.Count },
			{ "nodes", w.Nodes },
			{ "truncated", w.Truncated },
		};
		if (w.Window.HasValue) {
			Rect r = w.Window.Value;
			// The window's visible frame, without the invisible resize borders Windows 10+ adds
			Native.RECT frame;
			if (Native.DwmGetWindowAttribute(win.Hwnd, Native.DWMWA_EXTENDED_FRAME_BOUNDS, out frame, 16) == 0 && frame.Right > frame.Left) {
				r = new Rect(frame.Left, frame.Top, frame.Right - frame.Left, frame.Bottom - frame.Top);
			}

			result["window"] = new Dictionary<string, object> {
				{ "title", win.Title }, { "x", L(r.X) }, { "y", L(r.Y) }, { "w", L(r.W) }, { "h", L(r.H) },
			};
		}

		if (w.Nodes.Count <= 1 && IsElevated(win.Pid)) {
			result["note"] = win.Name + " runs as administrator, so its contents can't be read unless the server runs as administrator too";
		}

		return result;
	}

	static AutomationElement Element(Dictionary<string, object> req) {
		double? walk = Num(req, "walk"), i = Num(req, "i");
		if (!walk.HasValue || !i.HasValue) throw new HelperError("bad_request", "walk and i required");
		List<AutomationElement> elements;
		if (!walks.TryGetValue((int)walk.Value, out elements) || i.Value < 0 || i.Value >= elements.Count) {
			throw new HelperError("stale", "That element is no longer cached; run find again");
		}

		return elements[(int)i.Value];
	}

	/// Run a pattern call with a time limit: Invoke on a button that opens a modal dialog can block
	/// until the dialog closes. Past the limit the press is taken to have gone through.
	static bool RunBounded(Action action, int ms) {
		Exception failure = null;
		var thread = new Thread(() => {
			try { action(); } catch (Exception e) { failure = e; }
		});
		thread.IsBackground = true;
		thread.Start();
		if (!thread.Join(ms)) return true;
		if (failure != null) throw failure;
		return true;
	}

	static Dictionary<string, object> Press(Dictionary<string, object> req) {
		AutomationElement e = Element(req);
		object pattern;
		try {
			if (e.TryGetCurrentPattern(InvokePattern.Pattern, out pattern)) {
				RunBounded(() => ((InvokePattern)pattern).Invoke(), 1500);
				return Pressed("invoke");
			}

			if (e.TryGetCurrentPattern(TogglePattern.Pattern, out pattern)) {
				RunBounded(() => ((TogglePattern)pattern).Toggle(), 1500);
				return Pressed("toggle");
			}

			if (e.TryGetCurrentPattern(SelectionItemPattern.Pattern, out pattern)) {
				RunBounded(() => ((SelectionItemPattern)pattern).Select(), 1500);
				return Pressed("select");
			}

			if (e.TryGetCurrentPattern(ExpandCollapsePattern.Pattern, out pattern)) {
				var ec = (ExpandCollapsePattern)pattern;
				RunBounded(() => {
					if (ec.Current.ExpandCollapseState == ExpandCollapseState.Expanded) ec.Collapse(); else ec.Expand();
				}, 1500);
				return Pressed("expand");
			}
		} catch (ElementNotAvailableException) {
			throw new HelperError("stale", "That element is gone; run find again");
		} catch (Exception ex) {
			return new Dictionary<string, object> { { "pressed", false }, { "err", -1 }, { "why", ex.Message } };
		}

		return new Dictionary<string, object> { { "pressed", false }, { "err", -2 }, { "why", "it has no Invoke, Toggle, SelectionItem or ExpandCollapse pattern" } };
	}

	static Dictionary<string, object> Pressed(string how) {
		return new Dictionary<string, object> { { "pressed", true }, { "how", how } };
	}

	static Dictionary<string, object> HitTest(Dictionary<string, object> req) {
		AutomationElement target = Element(req);
		double? x = Num(req, "x"), y = Num(req, "y");
		if (!x.HasValue || !y.HasValue) throw new HelperError("bad_request", "hittest needs walk, i, x, y");
		AutomationElement hit;
		try {
			hit = AutomationElement.FromPoint(new System.Windows.Point(x.Value * Scale + Scale / 2, y.Value * Scale + Scale / 2));
		} catch (Exception) {
			return new Dictionary<string, object> { { "ok", false }, { "hit", "nothing" } };
		}

		int[] want;
		try { want = target.GetRuntimeId(); } catch (Exception) { throw new HelperError("stale", "That element is gone; run find again"); }
		var walker = TreeWalker.ControlViewWalker;
		AutomationElement cursor = hit;
		for (int hops = 0; cursor != null && hops < 15; hops++) {
			try {
				if (Automation.Compare(cursor.GetRuntimeId(), want)) return new Dictionary<string, object> { { "ok", true } };
				cursor = walker.GetParent(cursor);
			} catch (Exception) {
				break;
			}
		}

		string role = "element", label = "", app = "";
		try {
			var info = hit.Current;
			string mapped;
			role = info.ControlType != null && roles.TryGetValue(info.ControlType.Id, out mapped) ? mapped.Substring(2).ToLowerInvariant() : info.LocalizedControlType;
			label = info.Name ?? "";
			app = ProcessInfo((uint)info.ProcessId)[1];
		} catch (Exception) { }
		if (label.Length > 60) label = label.Substring(0, 60);
		return new Dictionary<string, object> { { "ok", false }, { "hit", role + " \"" + label + "\" (" + app + ")" } };
	}

	// MARK: - Screen capture

	/// Capture a physical-pixel rectangle of the virtual screen as 32-bit BGRA.
	/// The overlay's process for this request (0 for none). Its window is drawn over everything and
	/// a plain BitBlt includes it, so captures go through the Magnification API instead, whose filter
	/// list leaves chosen windows out of just this capture; screen recorders still see the overlay.
	static uint excludePid;

	/// Whether the overlay is drawing anywhere in `r` (physical pixels), from the rect it publishes;
	/// if it publishes none (an older helper), assume it might be.
	static bool OverlayCovers(Rectangle r) {
		try {
			using (var map = System.IO.MemoryMappedFiles.MemoryMappedFile.OpenExisting("Local\\ComputerUseMcpOverlay_" + excludePid))
			using (var view = map.CreateViewAccessor(0, 16, System.IO.MemoryMappedFiles.MemoryMappedFileAccess.Read)) {
				var drawn = new Rectangle(view.ReadInt32(0), view.ReadInt32(4), view.ReadInt32(8), view.ReadInt32(12));
				return drawn.Width > 0 && drawn.Height > 0 && drawn.IntersectsWith(r);
			}
		} catch (Exception) {
			return true;
		}
	}

	static Bitmap Capture(Rectangle r) {
		RequireDesktop();
		// overlay-helper sets WDA_EXCLUDEFROMCAPTURE (0x11), so DWM automatically omits the overlay
		// from BitBlt across all monitors (including negative-origin secondary displays) without
		// invoking Magnification.dll's unmanaged scaling callback (which can AV on multi-monitor rects).
		IntPtr screen = Native.GetDC(IntPtr.Zero);
		if (screen == IntPtr.Zero) throw new HelperError("capture_failed", "Screen capture failed: no screen DC");
		IntPtr mem = Native.CreateCompatibleDC(screen);
		IntPtr bmp = Native.CreateCompatibleBitmap(screen, r.Width, r.Height);
		IntPtr old = Native.SelectObject(mem, bmp);
		try {
			// No CAPTUREBLT: it makes the cursor flicker
			if (!Native.BitBlt(mem, 0, 0, r.Width, r.Height, screen, r.X, r.Y, Native.SRCCOPY)) {
				throw new HelperError("capture_failed", "Screen capture failed (BitBlt error " + Marshal.GetLastWin32Error() + ")");
			}

			Native.SelectObject(mem, old);
			using (var img = Image.FromHbitmap(bmp)) {
				return img.Clone(new Rectangle(0, 0, img.Width, img.Height), PixelFormat.Format32bppArgb);
			}
		} finally {
			Native.DeleteObject(bmp);
			Native.DeleteDC(mem);
			Native.ReleaseDC(IntPtr.Zero, screen);
		}
	}

	static byte[] Bgra(Bitmap b) {
		var data = b.LockBits(new Rectangle(0, 0, b.Width, b.Height), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
		try {
			var bytes = new byte[b.Width * b.Height * 4];
			for (int row = 0; row < b.Height; row++) {
				Marshal.Copy(data.Scan0 + row * data.Stride, bytes, row * b.Width * 4, b.Width * 4);
			}

			return bytes;
		} finally {
			b.UnlockBits(data);
		}
	}

	static Dictionary<string, object> Pixel(Dictionary<string, object> req) {
		double? x = Num(req, "x"), y = Num(req, "y");
		if (!x.HasValue || !y.HasValue) throw new HelperError("bad_request", "x, y required");
		// The middle of the logical point's physical pixels
		int px = (int)Math.Floor(x.Value * Scale + Scale / 2), py = (int)Math.Floor(y.Value * Scale + Scale / 2);
		using (var b = Capture(new Rectangle(px, py, 1, 1))) {
			Color c = b.GetPixel(0, 0);
			return new Dictionary<string, object> { { "hex", string.Format("#{0:x2}{1:x2}{2:x2}", c.R, c.G, c.B) } };
		}
	}

	static ImageCodecInfo jpegCodec;

	static ImageCodecInfo JpegCodec() {
		if (jpegCodec != null) return jpegCodec;
		foreach (ImageCodecInfo c in ImageCodecInfo.GetImageEncoders()) {
			if (string.Equals(c.MimeType, "image/jpeg", StringComparison.OrdinalIgnoreCase)) {
				jpegCodec = c;
				return c;
			}
		}
		return null;
	}

	static byte[] EncodeJpeg(Bitmap bmp, long quality) {
		using (var ms = new MemoryStream()) {
			ImageCodecInfo codec = JpegCodec();
			if (codec != null) {
				using (var ep = new EncoderParameters(1)) {
					ep.Param[0] = new EncoderParameter(System.Drawing.Imaging.Encoder.Quality, quality);
					bmp.Save(ms, codec, ep);
				}
			} else {
				bmp.Save(ms, ImageFormat.Jpeg);
			}
			return ms.ToArray();
		}
	}

	static Dictionary<string, object> Screenshot(Dictionary<string, object> req) {
		RequireDesktop();
		var mons = GetMonitors();
		MonInfo target = null;
		double? monArg = Num(req, "monitor");
		string appArg = Str(req, "app");
		string winArg = Str(req, "window");

		if (monArg.HasValue && (int)monArg.Value >= 1) {
			int mid = (int)monArg.Value;
			if (mid > mons.Count) {
				throw new HelperError("bad_monitor", "显示器编号超界：" + mid + "（当前检测到 " + mons.Count + " 块屏幕，可用编号 1.." + mons.Count + "）");
			}
			target = mons[mid - 1];
		} else if (!string.IsNullOrEmpty(appArg) || !string.IsNullOrEmpty(winArg)) {
			AppWindow aw = PickWindow(appArg, winArg);
			target = MonitorOfWindow(aw.Hwnd, mons);
		} else {
			IntPtr fg = Native.GetForegroundWindow();
			IntPtr root = fg != IntPtr.Zero ? Native.GetAncestor(fg, Native.GA_ROOT) : IntPtr.Zero;
			if (root == IntPtr.Zero) root = fg;
			if (root != IntPtr.Zero && !Native.IsIconic(root)) {
				uint fgPid;
				Native.GetWindowThreadProcessId(root, out fgPid);
				if (excludePid == 0 || fgPid != excludePid) {
					target = MonitorOfWindow(root, mons);
				}
			}
			if (target == null) target = mons[0];
		}

		int maxw = Math.Max(200, IntArg(req, "maxw", 1280));
		long quality = (long)Math.Max(30, Math.Min(95, IntArg(req, "quality", 80)));
		int outW, outH;
		byte[] jpegBytes;

		using (Bitmap full = Capture(target.Bounds)) {
			if (full.Width > maxw) {
				outW = maxw;
				outH = Math.Max(1, (int)Math.Round((double)full.Height * maxw / full.Width));
				using (var scaled = new Bitmap(outW, outH, PixelFormat.Format32bppArgb)) {
					using (var g = Graphics.FromImage(scaled)) {
						g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.Bilinear;
						g.DrawImage(full, 0, 0, outW, outH);
					}
					jpegBytes = EncodeJpeg(scaled, quality);
				}
			} else {
				outW = full.Width;
				outH = full.Height;
				jpegBytes = EncodeJpeg(full, quality);
			}
		}

		return new Dictionary<string, object> {
			{ "jpeg", Convert.ToBase64String(jpegBytes) },
			{ "monitor", target.Id },
			{ "primary", target.Primary },
			{ "monitor_count", mons.Count },
			{ "ox", (int)Math.Round(L(target.Bounds.X)) },
			{ "oy", (int)Math.Round(L(target.Bounds.Y)) },
			{ "lw", (int)Math.Round(L(target.Bounds.Width)) },
			{ "lh", (int)Math.Round(L(target.Bounds.Height)) },
			{ "iw", outW },
			{ "ih", outH },
		};
	}

	static Dictionary<string, object> Thumb(Dictionary<string, object> req) {
		Rectangle r = PhysicalRect(req);
		int maxw = IntArg(req, "maxw", 400);
		using (var full = Capture(r)) {
			double s = Math.Min(1.0, (double)maxw / full.Width);
			int w = Math.Max(1, (int)(full.Width * s)), h = Math.Max(1, (int)(full.Height * s));
			using (var small = new Bitmap(w, h, PixelFormat.Format32bppArgb)) {
				using (var g = Graphics.FromImage(small)) {
					g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.Bilinear;
					g.DrawImage(full, 0, 0, w, h);
				}

				byte[] bgra = Bgra(small);
				if (req.ContainsKey("rgb") && req["rgb"] is bool && (bool)req["rgb"]) {
					// Colour, for matching things that differ from their surroundings by hue more than brightness
					var rgb = new byte[w * h * 3];
					for (int i = 0; i < w * h; i++) {
						rgb[i * 3] = bgra[i * 4 + 2];
						rgb[i * 3 + 1] = bgra[i * 4 + 1];
						rgb[i * 3 + 2] = bgra[i * 4];
					}

					return new Dictionary<string, object> { { "w", w }, { "h", h }, { "rgb", Convert.ToBase64String(rgb) } };
				}

				var gray = new byte[w * h];
				for (int i = 0; i < gray.Length; i++) {
					gray[i] = (byte)((bgra[i * 4] * 29 + bgra[i * 4 + 1] * 150 + bgra[i * 4 + 2] * 77) >> 8);
				}

				return new Dictionary<string, object> { { "w", w }, { "h", h }, { "gray", Convert.ToBase64String(gray) } };
			}
		}
	}

	// MARK: - OCR (Windows.Media.Ocr)

	static Windows.Media.Ocr.OcrEngine ocrEngine;

	static Windows.Media.Ocr.OcrEngine Engine() {
		if (ocrEngine != null) return ocrEngine;
		ocrEngine = Windows.Media.Ocr.OcrEngine.TryCreateFromUserProfileLanguages();
		if (ocrEngine == null) {
			foreach (var lang in Windows.Media.Ocr.OcrEngine.AvailableRecognizerLanguages) {
				ocrEngine = Windows.Media.Ocr.OcrEngine.TryCreateFromLanguage(lang);
				if (ocrEngine != null) break;
			}
		}

		if (ocrEngine == null) {
			throw new HelperError("no_ocr", "Windows has no OCR language installed; add one in Settings > Time & language > Language & region (a language's optical character recognition feature)");
		}

		return ocrEngine;
	}

	static Dictionary<string, object> Ocr(Dictionary<string, object> req, string query) {
		Rectangle r = PhysicalRect(req);
		var t0 = Stopwatch.StartNew();
		Bitmap image = Capture(r);
		double msCapture = t0.Elapsed.TotalMilliseconds;
		try {
			// Windows OCR misses small UI text: enlarge until text is ~2x its size at 100% scaling,
			// within the engine's size limit
			double up = Math.Max(1.0, 2.0 / Scale);
			uint maxDim = Windows.Media.Ocr.OcrEngine.MaxImageDimension;
			up = Math.Min(up, (double)maxDim / Math.Max(image.Width, image.Height));
			double down = 1.0;
			if (up < 1.0) {
				down = up;
				up = 1.0;
			}

			double f = up * down;
			if (Math.Abs(f - 1.0) > 0.01) {
				int w = Math.Max(1, (int)(image.Width * f)), h = Math.Max(1, (int)(image.Height * f));
				var scaled = new Bitmap(w, h, PixelFormat.Format32bppArgb);
				using (var g = Graphics.FromImage(scaled)) {
					g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
					g.DrawImage(image, 0, 0, w, h);
				}

				image.Dispose();
				image = scaled;
			}

			var bitmap = Windows.Graphics.Imaging.SoftwareBitmap.CreateCopyFromBuffer(
				Windows.Security.Cryptography.CryptographicBuffer.CreateFromByteArray(Bgra(image)), Windows.Graphics.Imaging.BitmapPixelFormat.Bgra8, image.Width, image.Height,
				Windows.Graphics.Imaging.BitmapAlphaMode.Premultiplied);
			var engine = Engine();
			var result = Await(engine.RecognizeAsync(bitmap));
			double msOcr = t0.Elapsed.TotalMilliseconds - msCapture;

			var lines = new List<Dictionary<string, object>>();
			foreach (var line in result.Lines) {
				var words = line.Words.ToList();
				if (words.Count == 0) continue;
				// Line text as the words joined with spaces, tracking where each word sits in it
				var text = new StringBuilder();
				var starts = new List<int>();
				foreach (var word in words) {
					if (text.Length > 0) text.Append(' ');
					starts.Add(text.Length);
					text.Append(word.Text);
				}

				string s = text.ToString();
				var entry = new Dictionary<string, object> { { "text", s }, { "conf", 1.0 } };
				AddBox(entry, "", words.Select(Box), r, f);
				if (!string.IsNullOrEmpty(query)) {
					int at = s.IndexOf(query, StringComparison.OrdinalIgnoreCase);
					if (at < 0) at = s.Replace(" ", "").IndexOf(query.Replace(" ", ""), StringComparison.OrdinalIgnoreCase) >= 0 ? -2 : -1;
					if (at >= 0) {
						int end = at + query.Length;
						var hit = new List<Rect>();
						for (int k = 0; k < words.Count; k++) {
							int ws = starts[k], we = starts[k] + words[k].Text.Length;
							if (ws < end && we > at) hit.Add(Box(words[k]));
						}

						if (hit.Count > 0) AddBox(entry, "m", hit, r, f);
					}
				}

				lines.Add(entry);
			}

			return new Dictionary<string, object> { { "lines", lines }, { "ms_capture", msCapture }, { "ms_ocr", msOcr } };
		} finally {
			image.Dispose();
		}
	}

	/// Block on a WinRT async operation. (The in-box compiler can't use System.Runtime.WindowsRuntime's
	/// AsTask: it needs the Windows SDK's merged Windows.winmd rather than System32's split ones.)
	static T Await<T>(Windows.Foundation.IAsyncOperation<T> op) {
		using (var done = new ManualResetEventSlim(false)) {
			op.Completed = (o, status) => done.Set();
			if (!done.Wait(60000)) throw new HelperError("failed", "Text recognition timed out");
		}

		if (op.Status == Windows.Foundation.AsyncStatus.Error) throw new HelperError("failed", "Text recognition failed: " + op.ErrorCode.Message);
		return op.GetResults();
	}

	static Rect Box(Windows.Media.Ocr.OcrWord word) {
		var b = word.BoundingRect;
		return new Rect(b.X, b.Y, b.Width, b.Height);
	}

	/// Union of image-space boxes, converted to global logical points, stored as prefix+x/y/w/h.
	static void AddBox(Dictionary<string, object> entry, string prefix, IEnumerable<Rect> boxes, Rectangle region, double factor) {
		double x0 = double.MaxValue, y0 = double.MaxValue, x1 = double.MinValue, y1 = double.MinValue;
		foreach (var b in boxes) {
			x0 = Math.Min(x0, b.X);
			y0 = Math.Min(y0, b.Y);
			x1 = Math.Max(x1, b.X + b.W);
			y1 = Math.Max(y1, b.Y + b.H);
		}

		if (x0 == double.MaxValue) return;
		entry[prefix + "x"] = L(region.X + x0 / factor);
		entry[prefix + "y"] = L(region.Y + y0 / factor);
		entry[prefix + "w"] = L((x1 - x0) / factor);
		entry[prefix + "h"] = L((y1 - y0) / factor);
	}
}

/// Screen captures that leave one process's windows out (the overlay), through the Magnification
/// API: a hidden magnifier window at 1x whose source is the rectangle to capture and whose filter list
/// excludes the windows; its scaling callback hands over the pixels before anything is drawn. Set up
/// once, on the thread that reads requests (the callback runs synchronously on it).
static class MagCapture {
	[StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
	[StructLayout(LayoutKind.Sequential)] public struct MAGIMAGEHEADER { public uint width, height; public Guid format; public uint stride, offset; public UIntPtr cbSize; }
	public delegate bool ScalingCallback(IntPtr hwnd, IntPtr src, MAGIMAGEHEADER srcHeader, IntPtr dst, MAGIMAGEHEADER dstHeader, RECT unclipped, RECT clipped, IntPtr dirty);
	delegate IntPtr WndProc(IntPtr h, uint m, IntPtr w, IntPtr l);
	delegate bool EnumProc(IntPtr h, IntPtr l);
	[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct WNDCLASSEX { public int cbSize; public uint style; public WndProc proc; public int cls, wnd; public IntPtr inst, icon, cursor, bg; public string menu, name; public IntPtr iconSm; }
	[DllImport("Magnification.dll")] static extern bool MagInitialize();
	[DllImport("Magnification.dll")] static extern bool MagSetWindowSource(IntPtr hwnd, RECT rect);
	[DllImport("Magnification.dll")] static extern bool MagSetWindowFilterList(IntPtr hwnd, uint mode, int count, IntPtr[] list);
	[DllImport("Magnification.dll")] static extern bool MagSetImageScalingCallback(IntPtr hwnd, ScalingCallback cb);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern ushort RegisterClassEx(ref WNDCLASSEX c);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr CreateWindowEx(uint ex, string cls, string name, uint style, int x, int y, int w, int h, IntPtr parent, IntPtr menu, IntPtr inst, IntPtr param);
	[DllImport("user32.dll")] static extern IntPtr DefWindowProc(IntPtr h, uint m, IntPtr w, IntPtr l);
	[DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint f);
	[DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
	[DllImport("user32.dll")] static extern bool ShowWindow(IntPtr hwnd, int cmd);
	[DllImport("user32.dll")] static extern bool DestroyWindow(IntPtr hwnd);
	[DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
	[DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern IntPtr GetModuleHandle(string n);

	static readonly WndProc wndProc = DefWindowProc;
	static readonly ScalingCallback callback = OnScaled;
	static bool failed;
	static Bitmap result;

	static bool OnScaled(IntPtr hwnd, IntPtr src, MAGIMAGEHEADER h, IntPtr dst, MAGIMAGEHEADER dh, RECT unclipped, RECT clipped, IntPtr dirty) {
		int w = (int)h.width, ht = (int)h.height, stride = (int)h.stride;
		var bmp = new Bitmap(w, ht, PixelFormat.Format32bppArgb);
		var data = bmp.LockBits(new Rectangle(0, 0, w, ht), ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
		try {
			var row = new byte[w * 4];
			for (int y = 0; y < ht; y++) {
				Marshal.Copy(src + (int)h.offset + y * stride, row, 0, row.Length);
				// The magnifier leaves alpha at 0; captures are opaque
				for (int x = 3; x < row.Length; x += 4) row[x] = 255;
				Marshal.Copy(row, 0, data.Scan0 + y * data.Stride, row.Length);
			}
		} finally {
			bmp.UnlockBits(data);
		}

		result = bmp;
		return true;
	}

	static bool initialized;

	/// The magnifier only renders reliably the first time a window is used (later captures at other
	/// sizes came back stale, black, or hung), so each capture gets a fresh one: ~5 ms.
	public static Bitmap Capture(Rectangle want, uint pid) {
		if (failed) return null;
		if (!initialized) {
			if (!MagInitialize()) {
				failed = true;
				return null;
			}

			var wc = new WNDCLASSEX { cbSize = Marshal.SizeOf(typeof(WNDCLASSEX)), proc = wndProc, inst = GetModuleHandle(null), name = "ComputerUseMcpMagHost" };
			RegisterClassEx(ref wc);
			initialized = true;
		}

		var windows = new List<IntPtr>();
		EnumWindows((hwnd, l) => {
			uint p;
			GetWindowThreadProcessId(hwnd, out p);
			if (p == pid) windows.Add(hwnd);
			return true;
		}, IntPtr.Zero);
		if (windows.Count == 0) return null;

		// A tiny magnifier window doesn't render: capture at least 64x64 round the request and crop
		int w = Math.Max(64, want.Width), h = Math.Max(64, want.Height);
		var r = new Rectangle(want.X - (w - want.Width) / 2, want.Y - (h - want.Height) / 2, w, h);
		IntPtr inst = GetModuleHandle(null);
		// As WebRTC's magnifier capturer does: a layered host never shown, and the magnifier hidden
		IntPtr host = CreateWindowEx(0x00080000 /* WS_EX_LAYERED */, "ComputerUseMcpMagHost", "", 0, 0, 0, 0, 0, IntPtr.Zero, IntPtr.Zero, inst, IntPtr.Zero);
		IntPtr mag = host == IntPtr.Zero ? IntPtr.Zero : CreateWindowEx(0, "Magnifier", "", 0x40000000 | 0x10000000 /* WS_CHILD | WS_VISIBLE */, 0, 0, 0, 0, host, IntPtr.Zero, inst, IntPtr.Zero);
		try {
			if (mag == IntPtr.Zero) return null;
			ShowWindow(mag, 0 /* SW_HIDE */);
			if (!MagSetImageScalingCallback(mag, callback)) return null;
			MagSetWindowFilterList(mag, 0 /* MW_FILTERMODE_EXCLUDE */, windows.Count, windows.ToArray());
			SetWindowPos(mag, IntPtr.Zero, r.X, r.Y, r.Width, r.Height, 0);
			result = null;
			if (!MagSetWindowSource(mag, new RECT { L = r.X, T = r.Y, R = r.Right, B = r.Bottom })) return null;
			Bitmap got = result;
			result = null;
			if (got == null || got.Width != r.Width || got.Height != r.Height) {
				if (got != null) got.Dispose();
				return null;
			}

			if (r == want) return got;
			using (got) {
				return got.Clone(new Rectangle(want.X - r.X, want.Y - r.Y, want.Width, want.Height), PixelFormat.Format32bppArgb);
			}
		} finally {
			if (mag != IntPtr.Zero) DestroyWindow(mag);
			if (host != IntPtr.Zero) DestroyWindow(host);
		}
	}
}

/// A rectangle in physical pixels (System.Windows.Rect without the WPF baggage).
struct Rect {
	public double X, Y, W, H;
	public Rect(double x, double y, double w, double h) { X = x; Y = y; W = w; H = h; }
	public static Rect From(System.Windows.Rect r) { return new Rect(r.X, r.Y, r.Width, r.Height); }
	public bool Intersects(Rect o) { return X < o.X + o.W && o.X < X + W && Y < o.Y + o.H && o.Y < Y + H; }
}
