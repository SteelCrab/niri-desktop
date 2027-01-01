"""Render the shortcut guide into memory without a display server."""

import os
from pathlib import Path
import runpy
import sys
import unittest
from unittest.mock import patch

import cairo


GUIDE = Path(__file__).resolve().parents[1] / "config/niri/settings/niri-hotkeys"


def frame(draw, effect, progress, colors):
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, 360, 210)
    draw(cairo.Context(surface), 360, 210, effect, progress, colors)
    surface.flush()
    return bytes(surface.get_data())


class ShortcutPreviewTests(unittest.TestCase):
    def test_every_shortcut_animates(self):
        with patch.dict(os.environ, GDK_BACKEND="x11", DISPLAY=""), \
                patch.object(sys, "path", sys.path.copy()), patch.object(sys, "dont_write_bytecode", True):
            guide = runpy.run_path(str(GUIDE))
        shortcuts = [entry for _, entries in guide["GROUPS"] for entry in entries]
        self.assertGreaterEqual(len(shortcuts), 24)
        for light in (False, True):
            colors = guide["niri_theme"].colours("sky", light)
            for effect, label, keys, _ in shortcuts:
                with self.subTest(shortcut=label, keys=keys, light=light):
                    frames = {frame(guide["draw_demo"], effect, t, colors) for t in (0, 0.5, 1)}
                    self.assertEqual(len(frames), 3)


if __name__ == "__main__":
    unittest.main()
