// input-helper.exe: native input for computer-use-mcp on Windows (run_sequence, drags, relative moves).
//
// The Windows counterpart of the JXA player in src/utils/sequenceMac.ts. One long-lived process,
// JSON lines over stdin/stdout like perception-helper.exe, built by `npm run build` with the C#
// compiler that ships with Windows (C# 5).
//
//   {"id", "cmd": "play", "events": [...], "end": ms, "keep"?: Bool}
//       -> {"actual", "sent", "maxDrift", "avgDrift", "released": [...], "locked": Bool}
//       keep: leave keys pressed at the end down (a game loop holds a key across calls and releases
//       it itself, or with "release" if it fails); buttons are still released
//   {"id", "cmd": "release", "keys": [[vk, scan, ext], ...], "buttons": ["left", ...]}
//       releases those the system still reports as down -> {"released": [...]}
//   {"id", "cmd": "pos"} -> {"x", "y"}  (logical)
//
// Events, times in ms from the start and positions in the server's logical space (physical pixels
// divided by the system scale, what DPI-unaware node sees):
//   [t, "k", vk, scan, ext, down]   key by scan code (what games read), or by vk when scan is 0
//   [t, "c", text, down]            Unicode characters (down only; each is pressed and released)
//   [t, "b", button, down, clicks]  mouse button at the cursor
//   [t, "m", seg, x, y, e]          eased move: cursor = start + (to - start) * e, start taken when
//                                   the segment's e = 0 event runs
//   [t, "r", dx, dy]                relative motion
//   [t, "s", dx, dy]                scroll, in pixels (positive dy = down)
//
// Moves are sent as relative motion with real deltas, so games and 3D viewports that read raw mouse
// input (a camera turned by dragging) see them; an absolute warp has no delta and turns nothing.
// Relative motion goes through pointer acceleration, so with no button held, or the left one (a UI
// drag), each step re-aims at the path from where the cursor actually is, dividing by the gain
// learned from the previous steps (closed loop), and a move ends with an exact SetCursorPos. Plain
// deltas of the path are sent instead while the right or middle button is held (a camera turn or
// pan, often in a viewport that warps the cursor back each frame, which steering would fight), for
// relative moves with any button held, and once the cursor turns out to be captured (moves of
// several counts that go nowhere).
//
// Timing: timeBeginPeriod(1), sleep until 3 ms before each event, then spin.

using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;

static class Input {
	[StructLayout(LayoutKind.Sequential)] public struct MOUSEINPUT { public int dx, dy; public uint mouseData, dwFlags, time; public IntPtr dwExtraInfo; }
	[StructLayout(LayoutKind.Sequential)] public struct KEYBDINPUT { public ushort wVk, wScan; public uint dwFlags, time; public IntPtr dwExtraInfo; }
	// MOUSEINPUT is the union's largest member, so these have INPUT's size and union offset on 32 and 64 bit
	[StructLayout(LayoutKind.Sequential)] public struct MOUSE { public uint type; public MOUSEINPUT mi; }
	[StructLayout(LayoutKind.Sequential)] public struct KEYBD { public uint type; public KEYBDINPUT ki; public long pad; }
	[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }

	[DllImport("user32.dll", SetLastError = true)] static extern uint SendInput(uint n, MOUSE[] inputs, int size);
	[DllImport("user32.dll", SetLastError = true)] static extern uint SendInput(uint n, KEYBD[] inputs, int size);
	[DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
	[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
	[DllImport("user32.dll")] public static extern short GetAsyncKeyState(int vk);
	[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
	[DllImport("user32.dll")] public static extern uint GetDpiForSystem();
	[DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
	[DllImport("winmm.dll")] public static extern uint timeBeginPeriod(uint ms);
	[DllImport("winmm.dll")] public static extern uint timeEndPeriod(uint ms);

	const uint MOVE = 0x0001, MOVE_NOCOALESCE = 0x2000, WHEEL = 0x0800, HWHEEL = 0x1000;
	const uint KEYUP = 0x0002, SCANCODE = 0x0008, EXTENDED = 0x0001, UNICODE = 0x0004;
	static readonly int mouseSize = Marshal.SizeOf(typeof(MOUSE));

	public static void Mouse(uint flags, int dx, int dy, int data) {
		var i = new MOUSE[1];
		i[0].type = 0;
		i[0].mi.dwFlags = flags;
		i[0].mi.dx = dx;
		i[0].mi.dy = dy;
		i[0].mi.mouseData = unchecked((uint)data);
		if (SendInput(1, i, mouseSize) != 1) throw new Win32Error("SendInput (mouse)");
	}

	public static void Move(int dx, int dy) { Mouse(MOVE | MOVE_NOCOALESCE, dx, dy, 0); }

	public static void Key(int vk, int scan, bool ext, bool down) {
		var i = new KEYBD[1];
		i[0].type = 1;
		if (scan != 0) {
			i[0].ki.wScan = (ushort)scan;
			i[0].ki.dwFlags = SCANCODE | (ext ? EXTENDED : 0);
		} else {
			i[0].ki.wVk = (ushort)vk;
			i[0].ki.dwFlags = ext ? EXTENDED : 0;
		}

		if (!down) i[0].ki.dwFlags |= KEYUP;
		if (SendInput(1, i, Marshal.SizeOf(typeof(KEYBD))) != 1) throw new Win32Error("SendInput (key)");
	}

	public static void Unicode(char c, bool down) {
		var i = new KEYBD[1];
		i[0].type = 1;
		i[0].ki.wScan = c;
		i[0].ki.dwFlags = UNICODE | (down ? 0 : KEYUP);
		if (SendInput(1, i, Marshal.SizeOf(typeof(KEYBD))) != 1) throw new Win32Error("SendInput (text)");
	}

	static readonly Dictionary<string, uint[]> buttonFlags = new Dictionary<string, uint[]> {
		{ "left", new uint[] { 0x0002, 0x0004 } }, { "right", new uint[] { 0x0008, 0x0010 } }, { "middle", new uint[] { 0x0020, 0x0040 } },
	};

	public static readonly Dictionary<string, int> buttonVk = new Dictionary<string, int> { { "left", 0x01 }, { "right", 0x02 }, { "middle", 0x04 } };

	public static void Button(string button, bool down) {
		uint[] f;
		if (!buttonFlags.TryGetValue(button, out f)) throw new ArgumentException("unknown button " + button);
		Mouse(down ? f[0] : f[1], 0, 0, 0);
	}

	public static void Scroll(int dx, int dy) {
		// About 100 pixels per wheel notch (120 units); the wheel counts up as positive
		if (dy != 0) Mouse(WHEEL, 0, 0, -(int)Math.Round(dy * 1.2));
		if (dx != 0) Mouse(HWHEEL, 0, 0, (int)Math.Round(dx * 1.2));
	}

	/// The system swaps the left and right buttons for left-handed users; GetAsyncKeyState reports physical ones.
	public static bool Down(int vk) { return (GetAsyncKeyState(vk) & 0x8000) != 0; }
}

class Win32Error : Exception {
	public Win32Error(string what) : base(what + " failed (error " + Marshal.GetLastWin32Error() + "); input to an app running as administrator is blocked unless the server runs as administrator too") { }
}

static class Player {
	static readonly JavaScriptSerializer Json = new JavaScriptSerializer { MaxJsonLength = int.MaxValue };
	static double scale = 1;
	static readonly Stopwatch clock = Stopwatch.StartNew();
	static double Now() { return clock.Elapsed.TotalMilliseconds; }

	static int Main() {
		try { Input.SetProcessDpiAwarenessContext(new IntPtr(-4)); } catch (Exception) { }
		try { scale = Input.GetDpiForSystem() / 96.0; } catch (Exception) { }
		if (scale <= 0) scale = 1;
		var stdin = new StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false));
		var stdout = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false));
		string line;
		while ((line = stdin.ReadLine()) != null) {
			if (line.Trim().Length == 0) continue;
			object id = -1;
			Dictionary<string, object> reply;
			try {
				var req = Json.Deserialize<Dictionary<string, object>>(line);
				if (req.ContainsKey("id")) id = req["id"];
				reply = new Dictionary<string, object> { { "id", id }, { "result", Handle(req) } };
			} catch (Exception e) {
				reply = new Dictionary<string, object> { { "id", id }, { "error", e.Message } };
			}

			stdout.Write(Json.Serialize(reply));
			stdout.Write('\n');
			stdout.Flush();
		}

		return 0;
	}

	static double Num(object v) {
		if (v is int) return (int)v;
		if (v is long) return (long)v;
		if (v is decimal) return (double)(decimal)v;
		if (v is double) return (double)v;
		throw new ArgumentException("expected a number, got " + v);
	}

	static Dictionary<string, object> Handle(Dictionary<string, object> req) {
		string cmd = req["cmd"] as string;
		if (cmd == "pos") {
			Input.POINT p;
			Input.GetCursorPos(out p);
			return new Dictionary<string, object> { { "x", p.X / scale }, { "y", p.Y / scale } };
		}

		if (cmd == "release") {
			var released = new List<object>();
			foreach (object o in (ArrayList)req["keys"]) {
				var k = (ArrayList)o;
				int vk = (int)Num(k[0]);
				if (Input.Down(vk)) {
					Input.Key(vk, (int)Num(k[1]), (bool)k[2], false);
					released.Add(vk);
				}
			}

			foreach (object o in (ArrayList)req["buttons"]) {
				string b = (string)o;
				if (Input.Down(Input.buttonVk[b])) {
					Input.Button(b, false);
					released.Add(b);
				}
			}

			return new Dictionary<string, object> { { "released", released } };
		}

		if (cmd == "play") return Play((ArrayList)req["events"], Num(req["end"]), req.ContainsKey("keep") && req["keep"] is bool && (bool)req["keep"]);
		throw new ArgumentException("unknown command " + cmd);
	}

	class Seg { public double X0, Y0; public bool Locked; }

	static Dictionary<string, object> Play(ArrayList events, double end, bool keep) {
		var heldKeys = new List<int[]>();     // [vk, scan, ext]
		var heldButtons = new List<string>();
		var segs = new Dictionary<int, Seg>();
		var released = new List<object>();
		bool anyLocked = false;
		stuck = 0;
		int sent = 0;
		double maxDrift = 0, totalDrift = 0;
		Input.POINT p;
		Input.GetCursorPos(out p);
		// The cursor in physical pixels, as the player last placed it (followed even when a game hides it)
		double cx = p.X, cy = p.Y;
		// Where relative moves are aiming, and whether the cursor turned out to be captured
		double rx = 0, ry = 0;
		bool relTracking = false, relLocked = false;
		timeBeginPeriod();
		double t0 = Now() + 5; // a moment for the first event, so it isn't late by the set-up
		try {
			foreach (object o in events) {
				var ev = (ArrayList)o;
				double at = t0 + Num(ev[0]);
				WaitUntil(at);
				string kind = (string)ev[1];
				switch (kind) {
				case "k": {
					int vk = (int)Num(ev[2]), scan = (int)Num(ev[3]);
					bool ext = (bool)ev[4], down = (bool)ev[5];
					Input.Key(vk, scan, ext, down);
					int at2 = heldKeys.FindIndex(h => h[0] == vk && h[1] == scan);
					if (down && at2 < 0) heldKeys.Add(new[] { vk, scan, ext ? 1 : 0 });
					if (!down && at2 >= 0) heldKeys.RemoveAt(at2);
					break;
				}
				case "c": {
					if ((bool)ev[3]) {
						foreach (char c in (string)ev[2]) {
							Input.Unicode(c, true);
							Input.Unicode(c, false);
						}
					}

					break;
				}
				case "b": {
					string b = (string)ev[2];
					bool down = (bool)ev[3];
					Input.Button(b, down);
					if (down && !heldButtons.Contains(b)) heldButtons.Add(b);
					if (!down) heldButtons.Remove(b);
					break;
				}
				case "m": {
					relTracking = false;
					int seg = (int)Num(ev[2]);
					double tx = Num(ev[3]) * scale, ty = Num(ev[4]) * scale, e = Num(ev[5]);
					Seg s;
					if (e == 0) {
						Input.GetCursorPos(out p);
						segs[seg] = new Seg { X0 = p.X, Y0 = p.Y };
						cx = p.X;
						cy = p.Y;
						continue;
					}

					if (!segs.TryGetValue(seg, out s)) segs[seg] = s = new Seg { X0 = cx, Y0 = cy };
					double wx = s.X0 + (tx - s.X0) * e, wy = s.Y0 + (ty - s.Y0) * e;
					// A right or middle drag is a camera turn or pan nearly everywhere; viewports that
					// warp the cursor back each frame would fight the steering, so send the path's deltas
					if (heldButtons.Contains("right") || heldButtons.Contains("middle")) s.Locked = true;
					if (s.Locked) {
						// Captured cursor: send the path's own step as a delta
						int dx = (int)Math.Round(wx - cx), dy = (int)Math.Round(wy - cy);
						if (dx != 0 || dy != 0) Input.Move(dx, dy);
						cx += dx;
						cy += dy;
					} else {
						if (!Steer(wx, wy, 1)) s.Locked = anyLocked = true;

						cx = wx;
						cy = wy;
						// The segment's last step lands exactly (no raw delta, so a camera isn't nudged)
						if (e >= 1 && !s.Locked) Input.SetCursorPos((int)Math.Round(tx), (int)Math.Round(ty));
					}

					break;
				}
				case "r": {
					double ddx = Num(ev[2]) * scale, ddy = Num(ev[3]) * scale;
					// With a button held this is a camera turn: plain deltas (see "m")
					if (relLocked || heldButtons.Count > 0) {
						Input.Move((int)Math.Round(ddx), (int)Math.Round(ddy));
					} else {
						// Aim at where the cursor should be, since pointer acceleration scales
						// relative motion: the cursor lands where asked, and a game reading raw
						// input still gets deltas that add up to about the same
						if (!relTracking) {
							Input.GetCursorPos(out p);
							rx = p.X;
							ry = p.Y;
							relTracking = true;
						}

						rx += ddx;
						ry += ddy;
						// The first try is the step itself; the rest settle it where asked
						if (!Steer(rx, ry, 4)) relLocked = anyLocked = true;
					}

					cx += ddx;
					cy += ddy;
					break;
				}
				case "s":
					Input.Scroll((int)Num(ev[2]), (int)Num(ev[3]));
					break;
				default:
					throw new ArgumentException("unknown event " + kind);
				}

				double drift = Math.Max(0, Now() - at);
				sent++;
				maxDrift = Math.Max(maxDrift, drift);
				totalDrift += drift;
			}

			WaitUntil(t0 + end);
		} finally {
			for (int i = keep ? -1 : heldKeys.Count - 1; i >= 0; i--) {
				try {
					Input.Key(heldKeys[i][0], heldKeys[i][1], heldKeys[i][2] != 0, false);
					released.Add(heldKeys[i][0]);
				} catch (Exception) { }
			}

			foreach (string b in heldButtons) {
				try {
					Input.Button(b, false);
					released.Add(b);
				} catch (Exception) { }
			}

			Input.timeEndPeriod(1);
		}

		return new Dictionary<string, object> {
			{ "actual", Now() - t0 }, { "sent", sent }, { "maxDrift", maxDrift }, { "avgDrift", sent > 0 ? totalDrift / sent : 0 },
			{ "released", released }, { "locked", anyLocked },
		};
	}

	static void timeBeginPeriod() { Input.timeBeginPeriod(1); }

	/// Pointer acceleration's current gain: cursor pixels moved per count sent, learned from each step.
	static double gain = 1;

	/// Send a relative move from `before` and wait (up to 5 ms) for the cursor to show it: input is
	/// processed asynchronously, so reading the cursor straight away can return the old position.
	/// Learns the acceleration gain from how far it went. Returns whether the cursor moved.
	static bool MoveAndSettle(int dx, int dy, Input.POINT before) {
		Input.Move(dx, dy);
		double until = Now() + 5;
		Input.POINT after;
		do {
			Input.GetCursorPos(out after);
			if (after.X != before.X || after.Y != before.Y) {
				double sent = Math.Sqrt((double)dx * dx + (double)dy * dy);
				double moved = Math.Sqrt(Math.Pow(after.X - before.X, 2) + Math.Pow(after.Y - before.Y, 2));
				// Only moves well clear of the virtual-desktop edge (where the cursor is clamped) teach the gain.
				// Virtual desktop origin can be negative when a secondary monitor sits left of or above primary.
				int vx = Input.GetSystemMetrics(76 /* SM_XVIRTUALSCREEN */);
				int vy = Input.GetSystemMetrics(77 /* SM_YVIRTUALSCREEN */);
				int vr = vx + Input.GetSystemMetrics(78 /* SM_CXVIRTUALSCREEN */);
				int vb = vy + Input.GetSystemMetrics(79 /* SM_CYVIRTUALSCREEN */);
				if (sent >= 2 && after.X > vx && after.Y > vy && after.X < vr - 1 && after.Y < vb - 1) {
					gain = Math.Max(0.2, Math.Min(8, 0.5 * gain + 0.5 * (moved / sent)));
				}

				stuck = 0;
				return true;
			}

			Thread.SpinWait(200);
		} while (Now() < until);

		// A move of a count or two can vanish into the sub-pixel remainder; several counts going
		// nowhere, twice running, means a game has captured the cursor
		if (Math.Abs(dx) + Math.Abs(dy) >= 3) stuck++;
		return false;
	}

	/// Consecutive sizeable moves that didn't move the cursor.
	static int stuck;
	static bool Captured { get { return stuck >= 2; } }

	/// Steer the cursor from where it is to (x, y) physical with relative moves, correcting for
	/// acceleration. Returns false once the cursor turns out to be captured.
	static bool Steer(double x, double y, int tries) {
		for (int i = 0; i < tries; i++) {
			Input.POINT p;
			Input.GetCursorPos(out p);
			double ex = x - p.X, ey = y - p.Y;
			if (Math.Abs(ex) < 1 && Math.Abs(ey) < 1) return true;
			int dx = (int)Math.Round(ex / gain), dy = (int)Math.Round(ey / gain);
			if (dx == 0 && dy == 0) {
				dx = Math.Sign((int)Math.Round(ex));
				dy = Math.Sign((int)Math.Round(ey));
			}

			if (!MoveAndSettle(dx, dy, p)) {
				if (Captured) return false;
				// A tiny move that vanished: leave the rest to the next step
				if (Math.Abs(dx) + Math.Abs(dy) < 3) return true;
			}
		}

		return true;
	}

	static void WaitUntil(double target) {
		for (double r = target - Now(); r > 0; r = target - Now()) {
			if (r > 3) Thread.Sleep((int)(r - 2));
			else Thread.SpinWait(50);
		}
	}
}
