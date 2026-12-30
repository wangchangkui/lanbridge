// overlay-helper.exe: the on-screen overlay that shows what computer-use-mcp is doing, for people
// watching live or in a screen recording (Windows). The counterpart of overlay-helper.swift, with
// the same commands, look, timings and layout; built by `npm run build` with the C# compiler that
// ships with Windows (C# 5).
//
// The server starts it on first use and writes one JSON command per line on stdin. It writes one
// line, "ready", once its window is on screen; nothing else is written back. It exits when stdin
// closes (the server went away).
//
// It draws into one transparent, click-through, topmost layered window over the primary screen that
// never takes focus or shows in the taskbar or Alt+Tab. It does not exclude itself from capture
// (WDA_EXCLUDEFROMCAPTURE would hide it from OBS too), so screen recordings show it. The agent
// never reads it: it publishes where it is drawing (see Publish), and the perception helper captures
// any area that overlaps that through the Magnification API with this process's windows filtered out.
//
// Commands (coordinates in the server's logical space: physical pixels / the system scale):
//   move {x, y, ms}  path {points, ms}  click {x, y, button?, count?}  box {x, y, w, h}
//   key {text}  type {text, ms}  caption {text, ttl?, step?, total?, tone?}  goal {text, ttl?}  hide
// See overlay-helper.swift for what each does.
//
// Redraws run at ~60 fps only while something animates; a static caption costs nothing.

using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.IO;
using System.IO.MemoryMappedFiles;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;

static class Native {
	[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; public POINT(int x, int y) { X = x; Y = y; } }
	[StructLayout(LayoutKind.Sequential)] public struct SIZE { public int W, H; public SIZE(int w, int h) { W = w; H = h; } }
	[StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
	[StructLayout(LayoutKind.Sequential, Pack = 1)] public struct BLENDFUNCTION { public byte Op, Flags, Alpha, Format; }

	[DllImport("user32.dll")] public static extern bool UpdateLayeredWindow(IntPtr hwnd, IntPtr dst, ref POINT pos, ref SIZE size, IntPtr src, ref POINT srcPos, int key, ref BLENDFUNCTION blend, int flags);
	[DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr hwnd);
	[DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr hwnd, IntPtr dc);
	[DllImport("gdi32.dll")] public static extern IntPtr CreateCompatibleDC(IntPtr dc);
	[DllImport("gdi32.dll")] public static extern IntPtr SelectObject(IntPtr dc, IntPtr obj);
	[DllImport("gdi32.dll")] public static extern bool DeleteObject(IntPtr obj);
	[DllImport("gdi32.dll")] public static extern bool DeleteDC(IntPtr dc);
	[StructLayout(LayoutKind.Sequential)] public struct BITMAPINFOHEADER { public int Size, Width, Height; public short Planes, BitCount; public int Compression, SizeImage, XPels, YPels, ClrUsed, ClrImportant; }
	[DllImport("gdi32.dll")] public static extern IntPtr CreateDIBSection(IntPtr dc, ref BITMAPINFOHEADER info, uint usage, out IntPtr bits, IntPtr section, uint offset);
	[StructLayout(LayoutKind.Sequential)] public struct ULWINFO { public int Size; public IntPtr DstDc, DstPos, DstSize, SrcDc, SrcPos; public int Key; public IntPtr Blend; public int Flags; public IntPtr Dirty; }
	[DllImport("user32.dll")] public static extern bool UpdateLayeredWindowIndirect(IntPtr hwnd, ref ULWINFO info);
	[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
	[DllImport("user32.dll")] public static extern uint GetDpiForSystem();
	[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
	[DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr hwnd, uint flags);
	[DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
	[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hwnd);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hwnd, StringBuilder text, int max);
	[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
	[DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hwnd, int attr, out RECT value, int size);
	[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int w, int h, uint flags);
	[DllImport("user32.dll")] public static extern bool SetWindowDisplayAffinity(IntPtr hwnd, uint dwAffinity);
}

/// A value animated from one number to another over a time, eased.
class Anim {
	public double From, To, Start, Duration;
	public Anim(double v) { From = To = v; }
	public double At(double now) {
		if (Duration <= 0 || now >= Start + Duration) return To;
		if (now <= Start) return From;
		double t = (now - Start) / Duration;
		double e = t < 0.5 ? 2 * t * t : 1 - Math.Pow(-2 * t + 2, 2) / 2;
		return From + (To - From) * e;
	}
	public bool Running(double now) { return Duration > 0 && now < Start + Duration; }
	public void Go(double now, double to, double ms) { From = At(now); To = to; Start = now; Duration = ms; }
	public void Set(double v) { From = To = v; Duration = 0; }
}

class Ripple { public PointF At; public Color Colour; public double Start; }
class Flash { public RectangleF Rect; public double Start; }

class OverlayForm : Form {
	static readonly Color Accent = Color.FromArgb(255, 255, 69, 140);
	static readonly Color DoneColour = Color.FromArgb(255, 51, 209, 102);
	static readonly Color FailedColour = Color.FromArgb(255, 255, 92, 77);
	static readonly Color Panel = Color.FromArgb(230, 15, 15, 15);
	const float CaptionFont = 34, StepFont = 19, GoalFont = 26, HudFont = 21;
	const float MinAreaWidth = 720, MinWindow = 40;

	readonly double scale;
	readonly Rectangle screen;
	readonly Stopwatch clock = Stopwatch.StartNew();
	readonly System.Windows.Forms.Timer frameTimer = new System.Windows.Forms.Timer { Interval = 15 };
	double Now { get { return clock.Elapsed.TotalMilliseconds; } }

	// Agent cursor (logical points), possibly along a path
	PointF cursorFrom, cursorTo;
	PointF[] cursorPath;
	double moveStart, moveMs;
	bool cursorKnown;
	readonly Anim cursorAlpha = new Anim(0);
	double idleAt = double.MaxValue;

	readonly List<Ripple> ripples = new List<Ripple>();
	readonly List<Flash> flashes = new List<Flash>();

	// Key HUD
	string hudText = "", hudTarget = "";
	bool hudEndsWithKey;
	readonly Anim hudAlpha = new Anim(0);
	double hudHideAt = double.MaxValue;
	string typeFull = "", typeBase = "";
	int typeTicks, typeTick;
	double typeStart, typeTickMs;

	// Narration
	string captionText = "", captionHeader;
	double? captionFraction;
	Color captionColour = Accent;
	readonly Anim captionAlpha = new Anim(0);
	readonly Anim captionBar = new Anim(0);
	double captionHideAt = double.MaxValue;

	// Goal banner
	string goalText = "";
	readonly Anim goalAlpha = new Anim(0);
	double goalHideAt = double.MaxValue;

	readonly Bitmap canvas;
	readonly IntPtr memDc, dib;
	bool shown;

	public OverlayForm(double scale, Rectangle screen) {
		this.scale = scale;
		this.screen = screen;
		FormBorderStyle = FormBorderStyle.None;
		ShowInTaskbar = false;
		StartPosition = FormStartPosition.Manual;
		Bounds = screen;
		// Draw straight into a DIB section selected into a memory DC once, so each frame is presented
		// by UpdateLayeredWindow alone (GetHbitmap would copy the whole screen-sized canvas per frame)
		var info = new Native.BITMAPINFOHEADER { Size = 40, Width = screen.Width, Height = -screen.Height, Planes = 1, BitCount = 32 };
		IntPtr screenDc = Native.GetDC(IntPtr.Zero);
		memDc = Native.CreateCompatibleDC(screenDc);
		Native.ReleaseDC(IntPtr.Zero, screenDc);
		IntPtr bits;
		dib = Native.CreateDIBSection(memDc, ref info, 0, out bits, IntPtr.Zero, 0);
		Native.SelectObject(memDc, dib);
		canvas = new Bitmap(screen.Width, screen.Height, screen.Width * 4, PixelFormat.Format32bppPArgb, bits);
		frameTimer.Tick += (s, e) => Render();
		wakeTimer.Tick += (s, e) => { wakeTimer.Stop(); Kick(); };
	}

	protected override bool ShowWithoutActivation { get { return true; } }

	protected override CreateParams CreateParams {
		get {
			var cp = base.CreateParams;
			// Layered, click-through, topmost, never activated, not in Alt+Tab
			cp.ExStyle |= 0x00080000 | 0x00000020 | 0x00000008 | 0x08000000 | 0x00000080;
			return cp;
		}
	}

	protected override void OnShown(EventArgs e) {
		base.OnShown(e);
		// Let DWM exclude this HUD overlay from BitBlt/WGC captures natively (Win10 2004+ / Win11),
		// avoiding Magnification.dll callbacks while keeping the overlay visible on the user's monitor.
		try { Native.SetWindowDisplayAffinity(Handle, 0x00000011 /* WDA_EXCLUDEFROMCAPTURE */); } catch (Exception) { }
		Render();
		// A windowed (winexe) process: write to the raw handle, as Console's own writer may not be set up
		try {
			var stdout = Console.OpenStandardOutput();
			byte[] ready = Encoding.ASCII.GetBytes("ready\n");
			stdout.Write(ready, 0, ready.Length);
			stdout.Flush();
		} catch (Exception) { }
	}

	// MARK: - Layout (the same rules as Layout in overlay-helper.swift, in logical points)

	RectangleF Usable {
		get {
			Rectangle w = Screen.PrimaryScreen.WorkingArea;
			return new RectangleF((float)((w.X - screen.X) / scale), (float)((w.Y - screen.Y) / scale), (float)(w.Width / scale), (float)(w.Height / scale));
		}
	}

	/// The foreground window, widened to MinAreaWidth round its centre and kept on screen; else the usable screen.
	RectangleF Area() {
		RectangleF usable = Usable;
		IntPtr fg = Native.GetForegroundWindow();
		if (fg != IntPtr.Zero) {
			IntPtr root = Native.GetAncestor(fg, 2);
			if (root != IntPtr.Zero) fg = root;
			var cls = new StringBuilder(64);
			Native.GetClassName(fg, cls, 64);
			string c = cls.ToString();
			Native.RECT r;
			if (c != "Progman" && c != "WorkerW" && c != "Shell_TrayWnd" && !Native.IsIconic(fg)
				&& (Native.DwmGetWindowAttribute(fg, 9, out r, 16) == 0 || Native.GetWindowRect(fg, out r))) {
				var win = new RectangleF((float)((r.Left - screen.X) / scale), (float)((r.Top - screen.Y) / scale), (float)((r.Right - r.Left) / scale), (float)((r.Bottom - r.Top) / scale));
				RectangleF visible = RectangleF.Intersect(win, usable);
				if (visible.Width >= MinWindow && visible.Height >= MinWindow) {
					float width = Math.Min(usable.Width, Math.Max(visible.Width, MinAreaWidth));
					float x = Math.Min(Math.Max(visible.X + visible.Width / 2 - width / 2, usable.Left), usable.Right - width);
					return new RectangleF(x, visible.Y, width, visible.Height);
				}
			}
		}

		return usable;
	}

	static float OnScreen(float top, float height, RectangleF usable) { return Math.Max(usable.Top, Math.Min(top, usable.Bottom - height)); }

	static float CaptionTop(RectangleF a, RectangleF usable, float height) {
		float below = usable.Bottom - a.Bottom;
		return OnScreen(below >= height + 20 ? a.Bottom + 10 : a.Bottom - height - 18, height, usable);
	}

	static float GoalTop(RectangleF a, RectangleF usable, float height) {
		float above = a.Top - usable.Top;
		return OnScreen(above >= height + 16 ? a.Top - height - 8 : a.Top + 12, height, usable);
	}

	static float LeftOf(RectangleF a, RectangleF usable, float width) {
		return Math.Max(usable.Left, Math.Min(a.Left + a.Width / 2 - width / 2, usable.Right - width));
	}

	// MARK: - Text

	Font MakeFont(string family, float size, FontStyle style) {
		try { return new Font(family, (float)(size * scale), style, GraphicsUnit.Pixel); } catch (Exception) { return new Font(FontFamily.GenericSansSerif, (float)(size * scale), style, GraphicsUnit.Pixel); }
	}

	Font captionFont, stepFont, goalFont, hudFont;
	Font CapFont { get { return captionFont ?? (captionFont = MakeFont("Segoe UI Semibold", CaptionFont, FontStyle.Regular)); } }
	Font StpFont { get { return stepFont ?? (stepFont = MakeFont("Segoe UI", StepFont, FontStyle.Bold)); } }
	Font GolFont { get { return goalFont ?? (goalFont = MakeFont("Segoe UI Semibold", GoalFont, FontStyle.Regular)); } }
	Font HdFont { get { return hudFont ?? (hudFont = MakeFont("Cascadia Mono", HudFont, FontStyle.Regular)); } }

	static readonly Graphics measurer = Graphics.FromImage(new Bitmap(1, 1));
	static readonly StringFormat measureFormat = StringFormat.GenericTypographic;

	/// Width of `s` in `font`, in logical points.
	float TextWidth(string s, Font font) {
		lock (measurer) {
			measureFormat.FormatFlags |= StringFormatFlags.MeasureTrailingSpaces;
			return (float)(measurer.MeasureString(s, font, PointF.Empty, measureFormat).Width / scale);
		}
	}

	/// `text` broken into at most `lines` lines no wider than `maxWidth` (logical), the last ending
	/// in "…" if it doesn't all fit.
	List<string> Wrap(string text, Font font, float maxWidth, int lines) {
		var out_ = new List<string>();
		string[] words = text.Split(new[] { ' ' }, StringSplitOptions.RemoveEmptyEntries);
		string line = "";
		int i = 0;
		for (; i < words.Length; i++) {
			string attempt = line.Length == 0 ? words[i] : line + " " + words[i];
			if (TextWidth(attempt, font) <= maxWidth || line.Length == 0) {
				line = attempt;
				continue;
			}

			out_.Add(line);
			line = words[i];
			if (out_.Count == lines) break;
		}

		if (out_.Count < lines && line.Length > 0) {
			out_.Add(line);
			line = "";
			i = words.Length;
		}

		bool more = i < words.Length || line.Length > 0;
		if (out_.Count > lines) out_.RemoveRange(lines, out_.Count - lines);
		if (more && out_.Count > 0) {
			string last = out_[out_.Count - 1];
			while (last.Length > 0 && TextWidth(last + "…", font) > maxWidth) last = last.Substring(0, last.Length - 1);
			out_[out_.Count - 1] = last.TrimEnd() + "…";
		}

		// A single word wider than the line
		for (int k = 0; k < out_.Count; k++) {
			while (out_[k].Length > 1 && TextWidth(out_[k], font) > maxWidth) out_[k] = out_[k].Substring(0, out_[k].Length - 2) + "…";
		}

		return out_;
	}

	float LineHeight(Font font) { return (float)(font.GetHeight() / scale) + 2; }

	// MARK: - Commands

	public void HandleCommand(Dictionary<string, object> req) {
		double now = Now;
		switch (req.ContainsKey("cmd") ? req["cmd"] as string : "") {
		case "move": MoveCursor(Pt(req), Num(req, "ms", 0), now); break;
		case "path": {
			var pts = new List<PointF>();
			var raw = req.ContainsKey("points") ? req["points"] as ArrayList : null;
			if (raw != null) foreach (object o in raw) { var p = o as ArrayList; if (p != null && p.Count == 2) pts.Add(new PointF((float)Num(p[0]), (float)Num(p[1]))); }
			if (pts.Count > 0) PathTo(pts.ToArray(), Num(req, "ms", 0), now);
			break;
		}
		case "click": ClickAt(Pt(req), req.ContainsKey("button") ? req["button"] as string : "left", (int)Num(req, "count", 1), now); break;
		case "box":
			flashes.Add(new Flash { Rect = new RectangleF((float)Num(req, "x", 0), (float)Num(req, "y", 0), (float)Num(req, "w", 0), (float)Num(req, "h", 0)), Start = now });
			break;
		case "key": Key(req["text"] as string ?? "", now); break;
		case "type": TypeText(req["text"] as string ?? "", Num(req, "ms", 0), now); break;
		case "caption":
			Caption(req["text"] as string ?? "", req.ContainsKey("ttl") ? (double?)Num(req, "ttl", 0) : null,
				req.ContainsKey("step") ? (int?)Num(req, "step", 0) : null, req.ContainsKey("total") ? (int?)Num(req, "total", 0) : null,
				req.ContainsKey("tone") ? req["tone"] as string : null, now);
			break;
		case "goal":
			goalText = req["text"] as string ?? "";
			goalHideAt = double.MaxValue;
			if (goalText.Length == 0) goalAlpha.Go(now, 0, 300);
			else {
				if (goalAlpha.To < 1) goalAlpha.Go(now, 1, 200);
				if (req.ContainsKey("ttl")) goalHideAt = now + Num(req, "ttl", 0) * 1000;
			}
			break;
		case "hide":
			foreach (var a in new[] { cursorAlpha, hudAlpha, captionAlpha, goalAlpha }) a.Go(now, 0, 300);
			break;
		}

		Kick();
	}

	static double Num(object v) {
		if (v is int) return (int)v;
		if (v is long) return (long)v;
		if (v is decimal) return (double)(decimal)v;
		if (v is double) return (double)v;
		return 0;
	}

	static double Num(Dictionary<string, object> req, string key, double fallback) { return req.ContainsKey(key) ? Num(req[key]) : fallback; }
	static PointF Pt(Dictionary<string, object> req) { return new PointF((float)Num(req, "x", 0), (float)Num(req, "y", 0)); }

	PointF CursorNow(double now) {
		if (!cursorKnown) {
			Native.POINT p;
			Native.GetCursorPos(out p);
			return new PointF((float)((p.X - screen.X) / scale), (float)((p.Y - screen.Y) / scale));
		}

		if (moveMs <= 0 || now >= moveStart + moveMs) return cursorTo;
		double t = Math.Max(0, (now - moveStart) / moveMs);
		if (cursorPath != null) {
			// Linear along the path's points, from where the cursor was
			int n = cursorPath.Length;
			double pos = t * n;
			int i = Math.Min(n - 1, (int)pos);
			PointF a = i == 0 ? cursorFrom : cursorPath[i - 1], b = cursorPath[i];
			float f = (float)(pos - i);
			return new PointF(a.X + (b.X - a.X) * f, a.Y + (b.Y - a.Y) * f);
		}

		double e = t < 0.5 ? 2 * t * t : 1 - Math.Pow(-2 * t + 2, 2) / 2;
		return new PointF((float)(cursorFrom.X + (cursorTo.X - cursorFrom.X) * e), (float)(cursorFrom.Y + (cursorTo.Y - cursorFrom.Y) * e));
	}

	void ShowCursor(double now) {
		if (cursorAlpha.To < 1) cursorAlpha.Go(now, 1, 120);
		// The cursor stays while the agent is busy and fades once it's been idle a while
		idleAt = now + 6000;
	}

	void MoveCursor(PointF to, double ms, double now) {
		PointF from = CursorNow(now);
		ShowCursor(now);
		cursorFrom = from;
		cursorTo = to;
		cursorPath = null;
		cursorKnown = true;
		bool far = Math.Abs(to.X - from.X) > 1 || Math.Abs(to.Y - from.Y) > 1;
		moveStart = now;
		moveMs = far ? ms : 0;
	}

	void PathTo(PointF[] points, double ms, double now) {
		PointF from = CursorNow(now);
		ShowCursor(now);
		cursorFrom = from;
		cursorPath = points;
		cursorTo = points[points.Length - 1];
		cursorKnown = true;
		moveStart = now;
		moveMs = ms;
	}

	void ClickAt(PointF at, string button, int count, double now) {
		PointF cur = CursorNow(now);
		if (!cursorKnown || Math.Abs(cur.X - at.X) > 1 || Math.Abs(cur.Y - at.Y) > 1) MoveCursor(at, 0, now);
		ShowCursor(now);
		Color c = button == "right" ? Color.FromArgb(255, 10, 132, 255) : (button == "middle" ? Color.FromArgb(255, 48, 209, 88) : Accent);
		for (int n = 0; n < Math.Max(1, Math.Min(3, count)); n++) ripples.Add(new Ripple { At = at, Colour = c, Start = now + n * 140 });
	}

	void ShowHud(string text, double now, double hold) {
		hudText = text;
		if (hudAlpha.To < 1) hudAlpha.Go(now, 1, 100);
		hudHideAt = now + hold;
	}

	static string Clip(string s) { return s.Length > 60 ? "…" + s.Substring(s.Length - 59) : s; }

	void FinishReveal() {
		typeTicks = 0;
		if (hudAlpha.To > 0) hudText = hudTarget; else { hudText = ""; hudTarget = ""; }
	}

	string hudLine = "";

	void Key(string text, double now) {
		FinishReveal();
		hudLine = hudLine.Length == 0 || hudAlpha.To == 0 ? text : hudLine + "  " + text;
		hudTarget = hudLine;
		hudEndsWithKey = true;
		ShowHud(Clip(hudLine), now, 1100);
	}

	void TypeText(string text, double ms, double now) {
		FinishReveal();
		if (text.Length == 0) return;
		if (hudAlpha.To == 0) hudLine = "";
		typeBase = hudLine.Length == 0 ? "" : hudLine + (hudEndsWithKey ? "  " : "");
		typeFull = text;
		hudTarget = typeBase + text;
		hudLine = hudTarget;
		hudEndsWithKey = false;
		typeTicks = Math.Max(1, Math.Min(text.Length, (int)(ms / 30)));
		typeTick = 0;
		typeStart = now;
		typeTickMs = ms / typeTicks;
		AdvanceTyping(now);
	}

	void AdvanceTyping(double now) {
		if (typeTicks == 0) return;
		int tick = Math.Min(typeTicks, 1 + (int)((now - typeStart) / Math.Max(1, typeTickMs)));
		if (tick != typeTick) {
			typeTick = tick;
			int n = (int)Math.Ceiling(typeFull.Length * (double)tick / typeTicks);
			ShowHud(Clip(typeBase + typeFull.Substring(0, Math.Min(n, typeFull.Length))), now, 1100);
		}

		if (typeTick >= typeTicks) typeTicks = 0;
	}

	void Caption(string text, double? ttl, int? step, int? total, string tone, double now) {
		captionHideAt = double.MaxValue;
		if (text.Length == 0) {
			captionAlpha.Go(now, 0, 300);
			return;
		}

		captionText = text;
		captionColour = tone == "done" ? DoneColour : (tone == "failed" ? FailedColour : Accent);
		captionHeader = tone == "done" ? "✓ Finished" : (tone == "failed" ? "✗ Stopped" : (step.HasValue && total.HasValue && total.Value > 0 ? "Step " + step.Value + " of " + total.Value : null));
		captionFraction = tone == "done" ? 1 : (step.HasValue && total.HasValue && total.Value > 0 ? (double?)((double)step.Value / total.Value) : null);
		captionBar.Go(now, captionFraction ?? 0, 250);
		if (captionAlpha.To < 1) captionAlpha.Go(now, 1, 150);
		if (ttl.HasValue) captionHideAt = now + ttl.Value * 1000;
	}

	// MARK: - Drawing

	readonly System.Windows.Forms.Timer wakeTimer = new System.Windows.Forms.Timer();

	void Kick() {
		wakeTimer.Stop();
		if (!frameTimer.Enabled) frameTimer.Start();
		Render();
	}

	bool Animating(double now) {
		if (cursorAlpha.Running(now) || hudAlpha.Running(now) || captionAlpha.Running(now) || goalAlpha.Running(now) || captionBar.Running(now)) return true;
		if (moveMs > 0 && now < moveStart + moveMs) return true;
		return ripples.Count > 0 || flashes.Count > 0 || typeTicks > 0;
	}

	/// The next time a timer fires (the cursor's idle fade, a caption's ttl), or MaxValue.
	double NextDeadline() {
		return Math.Min(Math.Min(idleAt, hudHideAt), Math.Min(captionHideAt, goalHideAt));
	}

	/// What was drawn this frame and the last one, in physical pixels: only that is cleared and presented.
	RectangleF drawn = RectangleF.Empty, drawnBefore = RectangleF.Empty;

	void Mark(RectangleF physical) {
		drawn = drawn.IsEmpty ? physical : RectangleF.Union(drawn, physical);
	}

	RectangleF Px(RectangleF r) { return new RectangleF((float)(r.X * scale), (float)(r.Y * scale), (float)(r.Width * scale), (float)(r.Height * scale)); }

	static GraphicsPath Rounded(RectangleF r, float radius) {
		var p = new GraphicsPath();
		float d = Math.Min(radius * 2, Math.Min(r.Width, r.Height));
		p.AddArc(r.X, r.Y, d, d, 180, 90);
		p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
		p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
		p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
		p.CloseFigure();
		return p;
	}

	static Color Fade(Color c, double alpha) { return Color.FromArgb((int)Math.Max(0, Math.Min(255, c.A * alpha)), c.R, c.G, c.B); }

	void Pill(Graphics g, RectangleF r, float radius, Color border, float borderWidth, double alpha, Color? fill = null) {
		RectangleF p = Px(r);
		float s = (float)scale;
		Mark(RectangleF.Inflate(p, 12 * s, 12 * s));
		// A soft shadow: a few widening translucent outlines
		for (int k = 3; k >= 1; k--) {
			using (var path = Rounded(RectangleF.Inflate(p, k * 3 * s, k * 3 * s), radius * s + k * 3 * s))
			using (var b = new SolidBrush(Color.FromArgb((int)(alpha * 22), 0, 0, 0))) g.FillPath(b, path);
		}

		using (var path = Rounded(p, radius * s)) {
			using (var b = new SolidBrush(Fade(fill ?? Panel, alpha))) g.FillPath(b, path);
			if (borderWidth > 0) using (var pen = new Pen(Fade(border, alpha), borderWidth * s)) g.DrawPath(pen, path);
		}
	}

	void DrawText(Graphics g, string s, Font font, Color colour, RectangleF r, double alpha, StringAlignment align = StringAlignment.Center) {
		using (var b = new SolidBrush(Fade(colour, alpha)))
		using (var f = new StringFormat { Alignment = align, LineAlignment = StringAlignment.Near, Trimming = StringTrimming.None, FormatFlags = StringFormatFlags.NoWrap }) {
			g.DrawString(s, font, b, Px(r), f);
		}
	}

	float captionTopNow = -1;

	void Render() {
		double now = Now;
		if (idleAt <= now) { cursorAlpha.Go(now, 0, 600); idleAt = double.MaxValue; }
		if (hudHideAt <= now) { hudAlpha.Go(now, 0, 350); hudHideAt = double.MaxValue; hudLine = ""; hudTarget = ""; }
		if (captionHideAt <= now) { captionAlpha.Go(now, 0, 400); captionHideAt = double.MaxValue; }
		if (goalHideAt <= now) { goalAlpha.Go(now, 0, 500); goalHideAt = double.MaxValue; }
		AdvanceTyping(now);
		ripples.RemoveAll(r => now > r.Start + 600);
		flashes.RemoveAll(f => now > f.Start + 1000);

		using (var g = Graphics.FromImage(canvas)) {
			// Clear what the last frame drew; this frame's drawing is marked as it goes
			if (!drawnBefore.IsEmpty) {
				g.SetClip(drawnBefore);
				g.Clear(Color.Transparent);
				g.ResetClip();
			}

			drawn = RectangleF.Empty;
			g.SmoothingMode = SmoothingMode.AntiAlias;
			g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
			g.CompositingQuality = CompositingQuality.HighQuality;
			RectangleF usable = Usable;
			RectangleF area = RectangleF.Empty;
			bool areaKnown = false;
			Func<RectangleF> getArea = () => { if (!areaKnown) { area = Area(); areaKnown = true; } return area; };
			float s = (float)scale;

			// Found-element outlines
			foreach (var f in flashes) {
				double t = (now - f.Start) / 1000;
				double a = t < 0.12 ? t / 0.12 : (t < 0.75 ? 1 : Math.Max(0, (1 - t) / 0.25));
				RectangleF r = Px(RectangleF.Inflate(f.Rect, 4, 4));
				Mark(RectangleF.Inflate(r, 3 * s, 3 * s));
				using (var path = Rounded(r, 6 * s)) {
					using (var b = new SolidBrush(Fade(Color.FromArgb(31, Accent), a))) g.FillPath(b, path);
					using (var pen = new Pen(Fade(Accent, a), 3 * s)) g.DrawPath(pen, path);
				}
			}

			// Goal banner
			double ga = goalAlpha.At(now);
			if (ga > 0.01 && goalText.Length > 0) {
				RectangleF a = getArea();
				float padX = 26, maxText = Math.Min(a.Width - 40, 1100) - padX * 2;
				var lines = Wrap(goalText, GolFont, maxText, 2);
				float lh = LineHeight(GolFont), tw = 0;
				foreach (string l in lines) tw = Math.Max(tw, TextWidth(l, GolFont));
				float w = tw + padX * 2, h = lh * lines.Count + 26;
				float top = GoalTop(a, usable, h), left = LeftOf(a, usable, w);
				Pill(g, new RectangleF(left, top, w, h), 14, Color.FromArgb(217, 255, 255, 255), 2, ga);
				for (int i = 0; i < lines.Count; i++) DrawText(g, lines[i], GolFont, Color.White, new RectangleF(left, top + 13 + i * lh, w, lh), ga);
			}

			// Narration
			double ca = captionAlpha.At(now);
			captionTopNow = -1;
			if (ca > 0.01 && captionText.Length > 0) {
				RectangleF a = getArea();
				float padX = 30, maxText = Math.Min(a.Width - 40, 1100) - padX * 2;
				var lines = Wrap(captionText, CapFont, maxText, 2);
				float lh = LineHeight(CapFont), tw = 0;
				foreach (string l in lines) tw = Math.Max(tw, TextWidth(l, CapFont));
				float headerH = captionHeader == null ? 0 : StepFont * 1.3f + 4;
				float barH = captionFraction.HasValue ? 6 + 12 : 0;
				float w = Math.Max(tw, captionHeader == null ? 0 : 260) + padX * 2;
				float h = 16 + headerH + lh * lines.Count + barH + 18;
				float top = CaptionTop(a, usable, h), left = LeftOf(a, usable, w);
				captionTopNow = top;
				Pill(g, new RectangleF(left, top, w, h), 18, captionColour, 3, ca);
				if (captionHeader != null) DrawText(g, captionHeader, StpFont, captionColour, new RectangleF(left, top + 16, w, headerH), ca);
				for (int i = 0; i < lines.Count; i++) DrawText(g, lines[i], CapFont, Color.White, new RectangleF(left, top + 16 + headerH + i * lh, w, lh), ca);
				if (captionFraction.HasValue) {
					var track = new RectangleF(left + padX, top + h - 18 - 6, w - padX * 2, 6);
					using (var path = Rounded(Px(track), 3 * s)) using (var b = new SolidBrush(Fade(Color.FromArgb(46, 255, 255, 255), ca))) g.FillPath(b, path);
					float fw = (float)(track.Width * Math.Max(0, Math.Min(1, captionBar.At(now))));
					if (fw > 0.5f) using (var path = Rounded(Px(new RectangleF(track.X, track.Y, fw, 6)), 3 * s)) using (var b = new SolidBrush(Fade(captionColour, ca))) g.FillPath(b, path);
				}
			}

			// Key HUD, just above the narration (or where it would be)
			double ha = hudAlpha.At(now);
			if (ha > 0.01 && hudText.Length > 0) {
				RectangleF a = getArea();
				float w = Math.Min(a.Width - 40, TextWidth(hudText, HdFont) + 28), h = HudFont * 1.3f + 14;
				float bottom = captionTopNow >= 0 ? captionTopNow : CaptionTop(a, usable, 120);
				float top = OnScreen(bottom - h - 12, h, usable), left = LeftOf(a, usable, w);
				Pill(g, new RectangleF(left, top, w, h), 10, Color.FromArgb(89, 255, 255, 255), 1, ha, Color.FromArgb(184, 20, 20, 20));
				DrawText(g, hudText, HdFont, Color.FromArgb(235, 235, 235), new RectangleF(left + 14, top + 7, w - 28, h - 14), ha);
			}

			// Click ripples
			foreach (var r in ripples) {
				if (now < r.Start) continue;
				double t = Math.Min(1, (now - r.Start) / 600), e = 1 - (1 - t) * (1 - t);
				float radius = (float)(26 * (0.3 + 1.3 * e)) * s;
				double a = 1 - e;
				PointF c = new PointF(r.At.X * s, r.At.Y * s);
				var circle = new RectangleF(c.X - radius, c.Y - radius, radius * 2, radius * 2);
				Mark(RectangleF.Inflate(circle, 4 * s, 4 * s));
				using (var b = new SolidBrush(Fade(Color.FromArgb(64, r.Colour), a))) g.FillEllipse(b, circle);
				using (var pen = new Pen(Fade(r.Colour, a), 4 * s)) g.DrawEllipse(pen, circle);
			}

			// The agent cursor: a pink arrow with a white outline and a soft glow, tip at its position
			double cuA = cursorAlpha.At(now);
			if (cuA > 0.01 && cursorKnown) {
				PointF at = CursorNow(now);
				Mark(new RectangleF((at.X - 10) * s, (at.Y - 10) * s, 45 * s, 55 * s));
				var arrow = new[] { new PointF(0, 0), new PointF(0, 26), new PointF(7, 20), new PointF(12, 31), new PointF(17, 29), new PointF(12, 18), new PointF(21, 18) };
				var pts = new PointF[arrow.Length];
				for (int i = 0; i < arrow.Length; i++) pts[i] = new PointF((at.X + arrow[i].X) * s, (at.Y + arrow[i].Y) * s);
				using (var path = new GraphicsPath()) {
					path.AddPolygon(pts);
					for (int k = 4; k >= 1; k--) using (var glow = new Pen(Fade(Color.FromArgb(40, Accent), cuA), (2 + k * 3) * s) { LineJoin = LineJoin.Round }) g.DrawPath(glow, path);
					using (var b = new SolidBrush(Fade(Accent, cuA))) g.FillPath(b, path);
					using (var pen = new Pen(Fade(Color.White, cuA), 2 * s) { LineJoin = LineJoin.Round }) g.DrawPath(pen, path);
				}
			}
		}

		RectangleF dirty = drawnBefore.IsEmpty ? drawn : (drawn.IsEmpty ? drawnBefore : RectangleF.Union(drawn, drawnBefore));
		drawnBefore = drawn;
		Publish(drawn, now);
		Present(dirty);
		if (!Animating(now)) {
			frameTimer.Stop();
			// Nothing moving: sleep until the next timer (a fade-out) instead of redrawing at 60 fps
			double next = NextDeadline();
			wakeTimer.Stop();
			if (next != double.MaxValue) {
				wakeTimer.Interval = (int)Math.Max(1, Math.Min(int.MaxValue, next - now + 1));
				wakeTimer.Start();
			}
		}
	}

	// Where the overlay is drawing, for the perception helper: it captures a plain (fast) BitBlt
	// unless the area it reads overlaps this, and only then leaves the overlay out the slow way.
	// "Local\ComputerUseMcpOverlay_<pid>": int x, y, w, h in virtual-screen physical pixels (w = 0:
	// nothing drawn). A rect lingers 300 ms after it was last drawn, so a fade that just ended counts.
	MemoryMappedFile published;
	MemoryMappedViewAccessor publishedView;
	RectangleF recent = RectangleF.Empty;
	double recentUntil;

	void Publish(RectangleF frame, double now) {
		if (!frame.IsEmpty) {
			recent = recentUntil > now && !recent.IsEmpty ? RectangleF.Union(recent, frame) : frame;
			recentUntil = now + 300;
		} else if (now > recentUntil) {
			recent = RectangleF.Empty;
		}

		try {
			if (publishedView == null) {
				published = MemoryMappedFile.CreateOrOpen("Local\\ComputerUseMcpOverlay_" + Process.GetCurrentProcess().Id, 16);
				publishedView = published.CreateViewAccessor(0, 16);
			}

			Rectangle r = recent.IsEmpty ? Rectangle.Empty : Rectangle.Ceiling(RectangleF.Inflate(recent, 4, 4));
			publishedView.Write(0, r.X + screen.X);
			publishedView.Write(4, r.Y + screen.Y);
			publishedView.Write(8, r.Width);
			publishedView.Write(12, r.Height);
		} catch (Exception) { }

		// A lingering rect must be cleared once it expires, even with nothing else to draw
		if (frame.IsEmpty && !recent.IsEmpty) {
			wakeTimer.Stop();
			wakeTimer.Interval = (int)Math.Max(1, recentUntil - now + 1);
			wakeTimer.Start();
		}
	}

	IntPtr ulwPos, ulwSize, ulwSrc, ulwBlend, ulwDirty;

	/// Hand the canvas to the window, saying only `dirty` (physical pixels, canvas space) changed.
	void Present(RectangleF dirty) {
		if (ulwPos == IntPtr.Zero) {
			ulwPos = Marshal.AllocHGlobal(8);
			ulwSize = Marshal.AllocHGlobal(8);
			ulwSrc = Marshal.AllocHGlobal(8);
			ulwBlend = Marshal.AllocHGlobal(4);
			ulwDirty = Marshal.AllocHGlobal(16);
			Marshal.StructureToPtr(new Native.POINT(screen.X, screen.Y), ulwPos, false);
			Marshal.StructureToPtr(new Native.SIZE(canvas.Width, canvas.Height), ulwSize, false);
			Marshal.StructureToPtr(new Native.POINT(0, 0), ulwSrc, false);
			Marshal.StructureToPtr(new Native.BLENDFUNCTION { Op = 0, Flags = 0, Alpha = 255, Format = 1 }, ulwBlend, false);
		}

		var info = new Native.ULWINFO {
			Size = Marshal.SizeOf(typeof(Native.ULWINFO)), DstPos = ulwPos, DstSize = ulwSize, SrcDc = memDc, SrcPos = ulwSrc, Blend = ulwBlend, Flags = 2,
		};
		if (shown) {
			// After the first frame, only the changed part is sent; with nothing changed, nothing is
			if (dirty.IsEmpty) return;
			Rectangle d = Rectangle.Intersect(Rectangle.Ceiling(RectangleF.Inflate(dirty, 2, 2)), new Rectangle(0, 0, canvas.Width, canvas.Height));
			if (d.Width <= 0 || d.Height <= 0) return;
			Marshal.StructureToPtr(new Native.RECT { Left = d.Left, Top = d.Top, Right = d.Right, Bottom = d.Bottom }, ulwDirty, false);
			info.Dirty = ulwDirty;
		}

		Native.UpdateLayeredWindowIndirect(Handle, ref info);
		if (!shown) {
			shown = true;
			// Stay above other topmost windows that come later (notifications, other overlays)
			Native.SetWindowPos(Handle, new IntPtr(-1), 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010);
		}
	}
}

static class Program {
	[STAThread]
	static int Main() {
		try { Native.SetProcessDpiAwarenessContext(new IntPtr(-4)); } catch (Exception) { }
		double scale = 1;
		try { scale = Native.GetDpiForSystem() / 96.0; } catch (Exception) { }
		if (scale <= 0) scale = 1;
		Application.EnableVisualStyles();
		var form = new OverlayForm(scale, Screen.PrimaryScreen.Bounds);
		var json = new JavaScriptSerializer();
		var reader = new Thread(() => {
			var stdin = new StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false));
			string line;
			while ((line = stdin.ReadLine()) != null) {
				Dictionary<string, object> req;
				try { req = json.Deserialize<Dictionary<string, object>>(line); } catch (Exception) { continue; }
				if (req == null) continue;
				try { form.BeginInvoke(new Action(() => form.HandleCommand(req))); } catch (Exception) { }
			}

			try { form.BeginInvoke(new Action(() => Application.Exit())); } catch (Exception) { Environment.Exit(0); }
		});
		reader.IsBackground = true;
		form.HandleCreated += (s, e) => reader.Start();
		Application.Run(form);
		return 0;
	}
}
