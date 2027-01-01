#!/usr/bin/python3 -I
"""Install a new per-user niri desktop. Existing files are never overwritten."""

import argparse
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parent


def plan(home):
    """Render the two formats that require literal absolute paths."""
    location = str(home)
    if not home.is_absolute() or any(ord(ch) < 32 for ch in location):
        raise ValueError("Use an absolute home directory without control characters.")
    for src in sorted((ROOT / "config").rglob("*")):
        if not src.is_file() or "__pycache__" in src.parts or src.name.startswith(".zcompdump"):
            continue
        dest = home / ".config" / src.relative_to(ROOT / "config")
        data = src.read_text(encoding="utf-8")
        if src.name == "config.jsonc":
            data = data.replace("@HOME@", json.dumps(location, ensure_ascii=False)[1:-1])
        yield dest, data, src.stat().st_mode & 0o755
    # Desktop Entry Exec parses quoted arguments after the string escape pass.
    escaped = "".join(("\\" + c) if c in '"`$\\' else c for c in location)
    escaped = escaped.replace("\\", "\\\\").replace("%", "%%")
    for src in sorted((ROOT / "applications").glob("*.desktop.in")):
        dest = home / ".local/share/applications" / src.stem
        yield dest, src.read_text(encoding="utf-8").replace("@HOME@", escaped), 0o644


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dry-run", action="store_true", help="list files without writing them")
    args = parser.parse_args()
    if os.geteuid() == 0 and not args.dry_run:
        sys.exit("Run as the desktop user without sudo.")
    files = list(plan(Path.home()))
    conflicts = [str(dest) for dest, _, _ in files if os.path.lexists(dest)]
    if args.dry_run:
        for dest, _, _ in files:
            print(dest)
    if conflicts:
        sys.exit("Existing files would conflict. Review them first.\n" + "\n".join(conflicts))
    if args.dry_run:
        return
    created = []
    try:
        for dest, data, mode in files:
            dest.parent.mkdir(parents=True, exist_ok=True)
            with dest.open("x", encoding="utf-8") as out:
                created.append(dest)
                out.write(data)
                os.fchmod(out.fileno(), mode)
    except BaseException:
        for dest in reversed(created):
            dest.unlink(missing_ok=True)
        raise
    print(f"Installed {len(created)} files. Select niri at the next login.")


if __name__ == "__main__":
    main()
