"""Exercise the workspace app overlay without a running desktop."""

import json
from pathlib import Path
import runpy
import shutil
import tempfile
import unittest

BAR = Path(__file__).resolve().parents[1] / "config" / "waybar"
HELPER = runpy.run_path(str(BAR / "workspace-apps"))
SPACES = [
    {"id": 41, "idx": 1, "output": "eDP-1", "name": "private-space"},
    {"id": 45, "idx": 2, "output": "eDP-1"},
    {"id": 51, "idx": 1, "output": "HDMI-A-1"},
]


def window(wid, name, workspace=41):
    return {"id": wid, "app_id": name, "workspace_id": workspace, "title": "private"}


def render(*events):
    return list(HELPER["updates"](map(json.dumps, events), lambda name: f'icon("{name}")'))


class WaybarTests(unittest.TestCase):
    def test_all_apps_not_only_focused_one(self):
        windows = [window(1, "com.google.Chrome"), window(2, "google-chrome"),
                   window(3, "ghostty"), window(4, "Firecrab"), window(5, "firefox", 51)]
        css, = render({"Ok": "Handled"}, {"WorkspacesChanged": {"workspaces": SPACES}},
                      {"WindowsChanged": {"windows": windows}},
                      {"WorkspaceActivated": {"id": 45, "focused": True}},
                      {"WindowOpenedOrChanged": {"window": dict(windows[0], title="changed")}},
                      {"WindowClosed": {"id": 2}})
        first, other = css.split("window#waybar.HDMI-A-1")
        self.assertIn("window#waybar.eDP-1 #workspaces button:nth-child(1)", first)
        self.assertEqual(first.count('icon("google-chrome")'), 1)
        self.assertIn('icon("com.mitchellh.ghostty")', first)
        self.assertIn('icon("firecrab-desktop")', first)
        self.assertNotIn("firefox", first)
        self.assertIn('icon("firefox")', other)
        for text in ("private", "changed", "nth-child(2)"):
            self.assertNotIn(text, css)

    def test_chrome_and_its_untagged_pip_share_an_icon(self):
        windows = [window(1, "google-chrome"), dict(window(2, ""), title="PIP 모드")]
        css, = render({"WorkspacesChanged": {"workspaces": SPACES}}, {"WindowsChanged": {"windows": windows}})
        self.assertEqual(css.count('icon("'), 1)
        self.assertIn('icon("google-chrome")', css)

    def test_move_reindex_and_close(self):
        empty, opened, moved, renumbered, closed = render(
            {"WindowsChanged": {"windows": []}}, {"WorkspacesChanged": {"workspaces": SPACES}},
            {"WindowOpenedOrChanged": {"window": window(9, "ghostty")}},
            {"WindowOpenedOrChanged": {"window": window(9, "ghostty", 45)}},
            {"WorkspacesChanged": {"workspaces": [dict(SPACES[1], idx=1)]}},
            {"WindowClosed": {"id": 9}})
        self.assertEqual(empty, closed)
        self.assertEqual(empty, HELPER["HEADER"])
        self.assertIn("nth-child(1)", opened)
        self.assertIn("nth-child(2)", moved)
        self.assertEqual(renumbered, opened)

    def test_missing_icon_and_untrusted_strings(self):
        icon = HELPER["icon_resolver"]()
        self.assertIn("application-x-executable", icon("not-installed-niri-demo-app"))
        self.assertIn("application-x-executable", icon('bad"); @import url("x'))
        css = HELPER["stylesheet"]([dict(SPACES[0], output="bad{")], {1: (41, "")}, icon)
        self.assertEqual(css, HELPER["HEADER"])

    def test_native_clicks_and_style_reload(self):
        cfg = json.loads("\n".join(line for line in (BAR / "config.jsonc").read_text().splitlines()
                                   if not line.lstrip().startswith("//")))
        self.assertIn("niri/workspaces", cfg["modules-left"])
        self.assertFalse(cfg["niri/workspaces"].get("disable-click"))
        self.assertIn("custom/workspace-apps", cfg["modules-left"])
        self.assertTrue(cfg["reload_style_on_change"])
        self.assertIn('@import url("workspace-apps.css")', (BAR / "style.css").read_text())
        with tempfile.TemporaryDirectory() as tmp:
            script = shutil.copy(BAR / "workspace-apps", tmp)
            module = runpy.run_path(script)
            for css in ("/* first */", module["HEADER"]):
                module["publish"](css)
                self.assertEqual(module["SHEET"].read_text(), css)


if __name__ == "__main__":
    unittest.main()
