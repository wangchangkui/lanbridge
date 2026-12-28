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


if __name__ == "__main__":
    unittest.main()
