import sys
import types
import unittest
from unittest.mock import patch

import _paths  # noqa: F401
from PIL import Image

import long_screenshot


class FastCaptureTests(unittest.TestCase):
    def test_quartz_rawmode_mapping(self):
        # Apple Silicon default: NoneSkipFirst | ByteOrder32Little -> memory B,G,R,X
        self.assertEqual(long_screenshot._quartz_rawmode(6 | 0x2000), "BGRA")
        self.assertEqual(long_screenshot._quartz_rawmode(2 | 0x2000), "BGRA")
        self.assertEqual(long_screenshot._quartz_rawmode(6), "ARGB")
        self.assertEqual(long_screenshot._quartz_rawmode(5 | 0x2000), "ABGR")
        self.assertEqual(long_screenshot._quartz_rawmode(1), "RGBA")
        self.assertIsNone(long_screenshot._quartz_rawmode(0))

    def test_fast_downscale_uses_integer_reduce_for_retina(self):
        img = Image.new("RGB", (2880, 1800), (10, 20, 30))
        out = long_screenshot.fast_downscale(img, (1440, 900))
        self.assertEqual(out.size, (1440, 900))
        self.assertEqual(out.getpixel((5, 5)), (10, 20, 30))
        odd = long_screenshot.fast_downscale(Image.new("RGB", (3024, 1964)), (1512, 982))
        self.assertEqual(odd.size, (1512, 982))
        same = Image.new("RGB", (100, 50))
        self.assertIs(long_screenshot.fast_downscale(same, (100, 50)), same)

    def test_grab_screen_macos_uses_quartz_without_screencapture(self):
        w, h = 8, 4
        bpr = w * 4
        # B,G,R,X little-endian pixels: pure red
        raw = bytes([0, 0, 255, 255]) * (w * h)

        fake_q = types.SimpleNamespace(
            CGMainDisplayID=lambda: 1,
            CGDisplayCreateImage=lambda did: "cg",
            CGDisplayCreateImageForRect=lambda did, rect: "cg",
            CGRectMake=lambda *a: a,
            CGImageGetWidth=lambda cg: w,
            CGImageGetHeight=lambda cg: h,
            CGImageGetBitsPerPixel=lambda cg: 32,
            CGImageGetBitsPerComponent=lambda cg: 8,
            CGImageGetBitmapInfo=lambda cg: 6 | 0x2000,
            CGImageGetBytesPerRow=lambda cg: bpr,
            CGImageGetDataProvider=lambda cg: "prov",
            CGDataProviderCopyData=lambda prov: raw,
        )

        def _no_subprocess(*_a, **_k):
            raise AssertionError("ImageGrab/screencapture must not be used when Quartz works")

        with patch.object(sys, "platform", "darwin"), patch.dict(sys.modules, {"Quartz": fake_q}), \
                patch.object(long_screenshot.ImageGrab, "grab", _no_subprocess):
            img = long_screenshot.grab_screen(target_size=(4, 2))
            region = long_screenshot.grab_screen(bbox=(0, 0, 8, 4))
        self.assertEqual(img.size, (4, 2))
        self.assertEqual(img.mode, "RGB")
        self.assertEqual(img.getpixel((0, 0)), (255, 0, 0))
        self.assertEqual(region.size, (8, 4))

    def test_grab_screen_macos_falls_back_when_quartz_unavailable(self):
        fallback = Image.new("RGB", (6, 6), (1, 2, 3))
        with patch.object(sys, "platform", "darwin"), patch.dict(sys.modules, {"Quartz": None}), \
                patch.object(long_screenshot.ImageGrab, "grab", lambda *a, **k: fallback):
            img = long_screenshot.grab_screen(target_size=(3, 3))
        self.assertEqual(img.size, (3, 3))

    def test_macos_long_screenshot_uses_four_outer_border_strips(self):
        created = []

        class FakeTop:
            def __init__(self, _parent):
                self.geom = ""
                self.destroyed = False
                created.append(self)

            def withdraw(self): pass
            def overrideredirect(self, _v): pass
            def attributes(self, *_a): pass
            def configure(self, **_k): pass
            def geometry(self, g): self.geom = g
            def deiconify(self): pass
            def update_idletasks(self): pass
            def winfo_exists(self): return not self.destroyed
            def destroy(self): self.destroyed = True

        sess = object.__new__(long_screenshot.LongScreenshotSession)
        sess.parent = object()
        sess.screen_bbox = (100, 200, 500, 600)
        sess._frame_win = None
        sess._border_wins = []
        sess._hud_win = None
        sess._closed = False
        sess._after_id = None
        sess.on_close = None
        sess._position_toplevel = lambda *_a: None

        fake_tk = types.SimpleNamespace(Toplevel=FakeTop)
        with patch.object(sys, "platform", "darwin"), patch.object(long_screenshot, "tk", fake_tk):
            sess._build_hollow_frame()
            self.assertIsNone(sess._frame_win)
            self.assertEqual(len(sess._border_wins), 4)
            # Every strip is strictly outside (100,200,500,600)
            geoms = [w.geom for w in sess._border_wins]
            self.assertIn("404x2+98+198", geoms)   # top
            self.assertIn("404x2+98+600", geoms)   # bottom
            self.assertIn("2x400+98+200", geoms)   # left
            self.assertIn("2x400+500+200", geoms)  # right
            sess._cleanup()
            self.assertTrue(all(w.destroyed for w in created))

    def test_macos_long_screenshot_tick_keeps_full_retina_resolution(self):
        calls = []

        def fake_grab(bbox=None, target_size=None):
            calls.append((bbox, target_size))
            return Image.new("RGB", (200, 100), (12, 34, 56))

        sess = object.__new__(long_screenshot.LongScreenshotSession)
        sess._closed = False
        sess._poll_escape_key = lambda: False
        sess.screen_bbox = (10, 20, 110, 70)
        sess.stitcher = types.SimpleNamespace(push_frame=lambda _f: 0, size=(200, 100))
        sess._hud_win = types.SimpleNamespace(winfo_exists=lambda: False)
        sess.parent = types.SimpleNamespace(after=lambda *_a: "after-1")
        sess._after_id = None

        with patch.object(sys, "platform", "darwin"), patch.object(long_screenshot, "grab_screen", fake_grab):
            sess._tick_loop()

        self.assertEqual(calls, [((10, 20, 110, 70), None)])

    def test_screenshot_overlay_preserves_full_retina_crop_and_annotations(self):
        import screenshot_tool

        raw = Image.new("RGB", (200, 100), (10, 10, 10))
        hires = Image.new("RGB", (400, 200), (20, 30, 40))
        # Paint a distinct single-pixel marker inside the Retina region corresponding to logical (10,20)-(110,70)
        hires.putpixel((24, 44), (250, 120, 10))

        ov = object.__new__(screenshot_tool.ScreenshotOverlay)
        ov.raw_screen = raw
        ov.hires_screen = hires
        ov._scale_x = 2.0
        ov._scale_y = 2.0
        ov.sel = (10, 20, 110, 70)
        ov._composited_crop = None
        ov._commit_pending_text = lambda: None

        # Without annotations: _crop_hires and _get_final_image return native 2x Retina size (200x100)
        crop = ov._crop_hires(10, 20, 110, 70)
        self.assertEqual(crop.size, (200, 100))
        self.assertEqual(crop.getpixel((4, 4)), (250, 120, 10))

        final_plain = ov._get_final_image()
        self.assertEqual(final_plain.size, (200, 100))
        self.assertEqual(final_plain.getpixel((4, 4)), (250, 120, 10))

        # With Retina annotations (rect, arrow, mosaic, step, text): keeps 200x100 & draws at 2x coords
        ov._base_crop = crop.convert("RGBA")
        ov.annotations = [
            {"type": "rect", "p1": (10, 10), "p2": (60, 40), "color": "#EF4444", "size": 2, "fill_mode": "none"},
            {"type": "arrow", "p1": (70, 10), "p2": (95, 35), "color": "#22C55E", "size": 2},
            {"type": "mosaic", "points": [(5, 40), (30, 45)], "size": 2},
            {"type": "step", "pt": (80, 35), "num": 1, "color": "#2563EB", "size": 2},
            {"type": "text", "pt": (15, 25), "text": "Hi", "color": "#FFFFFF", "size": 2},
        ]
        ov._rebake_annotations()
        self.assertEqual(ov._composited_crop.size, (200, 100))
        # Rect top edge in 2x coordinates sits around y=20, x=20..120 (NOT logical y=10, x=10..60)
        top_edge_px = ov._composited_crop.getpixel((70, 21))
        self.assertGreater(top_edge_px[0], 180)
        self.assertLess(top_edge_px[1], 100)
        unpainted_logical_px = ov._composited_crop.getpixel((35, 10))
        self.assertEqual(unpainted_logical_px[:3], (20, 30, 40))

        final_ann = ov._get_final_image()
        self.assertEqual(final_ann.size, (200, 100))
        self.assertEqual(final_ann.mode, "RGB")


if __name__ == "__main__":
    unittest.main()
