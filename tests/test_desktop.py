"""Offline tests for the desktop scripts. Run with /usr/bin/python3 -B tests/test_desktop.py."""

import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


class DesktopTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        home = Path(tmp.name)
        env = patch.dict(os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"))
        env.start()
        cls.addClassCleanup(env.stop)
        old_path = sys.path[:]
        cls.addClassCleanup(setattr, sys, "path", old_path)
        cls.addClassCleanup(setattr, sys, "dont_write_bytecode", sys.dont_write_bytecode)
        source = Path(__file__).resolve().parents[1] / "config" / "niri"
        cls.config = home / ".config" / "niri"
        shutil.copytree(source, cls.config)
        cls.settings = SimpleNamespace(**runpy.run_path(str(cls.config / "settings/niri-settings")))
        cls.launcher = SimpleNamespace(**runpy.run_path(str(cls.config / "search/niri-search")))

    def test_korean_keyboard_search(self):
        app = self.launcher
        items = [app.item("단축키", "닫기", "", None, None),
                 app.item("명령어", "htop", "", None, None),
                 app.item("단축키", "전체 화면", "", None, None)]
        for query, expected in [("ekerl", "닫기"), ("ㅗ새ㅔ", "htop"), ("전체화면", "전체 화면")]:
            with self.subTest(query=query):
                self.assertEqual(app.search(items, query, {})[0].name, expected)

    def test_free_text_is_never_saved(self):
        app = self.launcher
        entry = app.search([], "arbitrary input", {})[0]
        history = {}
        app.remember(entry, history)
        self.assertEqual(history, {})
        self.assertFalse(Path(app.USED).exists())

    def test_clean_settings(self):
        raw = {"gaps": 999, "cursor": True, "motion": 1, "unknown": 0,
               "screens": {"eDP-1": {"off": True}, 'bad"name': {"off": True},
                           "DP-1": {"off": True, "mode": [0, 1, 2]}}}
        self.assertEqual(self.settings.clean(raw), {"gaps": 40, "screens": {"DP-1": {"off": True}}})

    def test_settings_with_niri(self):
        s = self.settings
        cases = [{}]
        cases.extend({key: v} for key, bounds in s.NUMBERS.items() for v in bounds)
        cases.extend({key: v} for key, (_, options) in s.CHOICES.items() for v in options)
        cases.extend({key: v} for key in s.SWITCHES for v in (False, True))
        cases.append({"screens": {"eDP-1": {"scale": 150, "mode": [1920, 1080, 60015]},
                                  "DP-1": {"at": [-1920, 0]}, "HDMI-A-1": {"off": True}}})
        for case in cases:
            with self.subTest(settings=case):
                (self.config / "settings.kdl").write_text(s.kdl(s.clean(case)), encoding="utf-8")
                result = subprocess.run(["niri", "validate", "-c", self.config / "native.kdl"],
                                        capture_output=True, text=True, timeout=5)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_dock_limits_and_reset(self):
        path = Path(self.launcher.SETTINGS)
        self.addCleanup(path.unlink, missing_ok=True)
        for value, expected in [(15, .7), (125, 1.25), (200, 1.6), (True, 1), ("large", 1)]:
            with self.subTest(value=value):
                path.write_text(json.dumps({"dock_scale": value}))
                self.assertEqual(self.launcher.dock_scale(), expected)
                self.assertEqual(self.settings.clean({"dock_scale": value}).get("dock_scale", 100),
                                 round(100 * expected))
        path.write_text("{")
        self.assertEqual(self.launcher.dock_scale(), 1.0)

    def test_system_appearance(self):
        # Keep the desktop preference in this child process, away from the user's session.
        script = """
import niri_theme as theme
from unittest.mock import patch
from gi.repository import GLib
with patch.object(theme.subprocess, 'run'):
    apps = theme.follow_system()
    for light, expected in [(True, 'prefer-light'), (False, 'prefer-dark')]:
        theme.switch(light)
        assert apps.get_string('color-scheme') == expected
        assert apps.get_string('gtk-theme').endswith('-dark') != light
        assert theme.current()[1] == light
    theme.set_scheme('default')
    assert apps.get_string('color-scheme') == 'default'
    assert theme.current()[1]
    apps.set_string('color-scheme', 'prefer-dark')
    while GLib.MainContext.default().iteration(False):
        pass
    assert not theme.current()[1]
"""
        subprocess.run([sys.executable, "-B", "-c", script], cwd=self.config / "theme",
                       env={**os.environ, "GSETTINGS_BACKEND": "memory"}, check=True, timeout=8)

    def test_theme_palette(self):
        theme = self.settings.niri_theme
        for name in theme.THEMES:
            for light in (False, True):
                with self.subTest(name=name, light=light):
                    colors = theme.colours(name, light)
                    self.assertNotEqual(colors["text"], colors["bg"])
                    for value in colors.values():
                        self.assertRegex(value, r"^#[0-9a-fA-F]{6}$")


if __name__ == "__main__":
    unittest.main()
