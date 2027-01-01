"""Exercise the actual installer in a temporary home."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from gi.repository import GioUnix

INSTALL = Path(__file__).resolve().parents[1] / "install.py"


class InstallTests(unittest.TestCase):
    def test_clean_home(self):
        with tempfile.TemporaryDirectory(prefix="niri test ") as tmp:
            home = Path(tmp)
            def run(*args):
                return subprocess.run([INSTALL, *args], env={**os.environ, "HOME": tmp},
                                      capture_output=True, text=True, timeout=10)
            check = run("--dry-run")
            self.assertEqual(check.returncode, 0, check.stderr)
            self.assertFalse(list(home.iterdir()))
            installed = run()
            self.assertEqual(installed.returncode, 0, installed.stderr)
            apps = home / ".local/share/applications"
            for name in ("settings", "wallpaper"):
                entry = apps / f"niri-{name}.desktop"
                # niri is an unregistered desktop ID. Use the same loader as the dock.
                app = GioUnix.DesktopAppInfo.new_from_filename(str(entry))
                self.assertIsNotNone(app)
                self.assertTrue(app.get_show_in("niri"))
                self.assertFalse(app.get_show_in("GNOME"))
                exe = home / ".config/niri" / name / f"niri-{name}"
                self.assertIn(f'Exec="{exe}"', entry.read_text())
                self.assertTrue(os.access(exe, os.X_OK))
            config = home / ".config/waybar/config.jsonc"
            bar = json.loads("\n".join(line for line in config.read_text().splitlines()
                                       if not line.lstrip().startswith("//")))
            self.assertTrue(Path(bar["custom/power"]["menu-file"]).is_file())
            self.assertTrue((home / ".config/niri/search/zsh/.zshrc").is_file())
            custom = home / ".config/niri/config.kdl"
            custom.write_text("// saved")
            config.unlink()
            self.assertNotEqual(run().returncode, 0)
            self.assertEqual(custom.read_text(), "// saved")
            self.assertFalse(config.exists())


if __name__ == "__main__":
    unittest.main()
