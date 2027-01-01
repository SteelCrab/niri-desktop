"""Install a single niri-rdp instance. Never change the user's home or RDP state."""
import argparse
import hashlib
import os
from pathlib import Path
import pwd
import re
import subprocess

HERE = Path(__file__).resolve().parent
# Order matters. Install the permission rule last and remove it first.
FILES = {
    "usr/local/libexec/niri-rdp": "niri-rdp",
    "usr/local/libexec/niri-desktop-screen": "files/niri-desktop-screen",
    "usr/local/libexec/niri-desktop-session": "files/niri-desktop-session",
    "etc/systemd/user/niri-compositor.service": "files/niri-compositor.service",
    "etc/systemd/user/niri-lock.service": "files/niri-lock.service",
    "etc/pam.d/niri-rdp": "files/pam-niri-rdp",
    "etc/pam.d/niri-desktop": "files/pam-niri-desktop",
    "etc/systemd/system/niri-desktop.service": "files/niri-desktop.service",
    "etc/systemd/system/niri-rdp.service": "files/niri-rdp.service",
    "etc/polkit-1/rules.d/60-niri-rdp.rules": "files/niri-rdp.rules",
}
MANIFEST = "etc/niri-rdp.sha256"


def manifest(contents):
    return "".join(f"{hashlib.sha256(data).hexdigest()}  {path}\n"
                   for path, data in contents.items()).encode()


def install(root, account, port, vt):
    tokens = {"USER": account.pw_name, "UID": str(account.pw_uid),
              "PORT": str(port), "VT": str(vt), "NAME": "niri-rdp", "DESKTOP": "niri-desktop"}
    contents = {}
    for path, source in FILES.items():
        if not (HERE / source).is_file():
            raise SystemExit(f"Missing {source}. Run ./build.sh first.")
        data = (HERE / source).read_bytes()
        if source.startswith("files/"):
            data = re.sub(rb"@([A-Z]+)@", lambda m: tokens[m[1].decode()].encode(), data)
        contents[path] = data
    contents[MANIFEST] = manifest(contents)
    for path in contents:
        dest = root / path
        if dest.resolve() != dest or dest.exists():
            raise SystemExit(f"Refusing to overwrite {dest}")
    created = []
    try:
        for path, data in contents.items():
            dest = root / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            with dest.open("xb") as f:
                created.append(dest)
                f.write(data)
                os.fchmod(f.fileno(), 0o755 if path.startswith("usr/") else 0o644)
    except BaseException:
        for dest in reversed(created):
            dest.unlink(missing_ok=True)
        raise


def uninstall(root, account):
    contents = {}
    for path in FILES:
        dest = root / path
        if dest.resolve() != dest or not dest.is_file():
            raise SystemExit(f"Missing or replaced {dest}. Inspect the installation first.")
        contents[path] = dest.read_bytes()
    stamp = root / MANIFEST
    if stamp.resolve() != stamp or not stamp.is_file() or stamp.read_bytes() != manifest(contents):
        raise SystemExit("Missing manifest or modified files. Inspect the installation first.")
    unit = contents["etc/systemd/system/niri-rdp.service"].decode().splitlines()
    if f"User={account.pw_name}" not in unit:
        raise SystemExit("A different account owns this installation.")
    if root == Path("/"):
        for unit_name in ("niri-rdp", "niri-desktop"):
            state = subprocess.check_output(["systemctl", "show", unit_name,
                                             "--property=ActiveState", "--value"], text=True)
            if state.strip() not in ("inactive", "failed"):
                raise SystemExit(f"Log out and stop {unit_name} before uninstalling.")
        subprocess.run(["systemctl", "disable", "niri-rdp.service"], check=True)
    for path in reversed(FILES):
        (root / path).unlink()
    stamp.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["install", "uninstall"])
    parser.add_argument("user")
    parser.add_argument("port", type=int, nargs="?")
    parser.add_argument("vt", type=int, nargs="?")
    parser.add_argument("--stage", type=Path, help="render into a new directory without systemctl")
    args = parser.parse_args()
    if not re.fullmatch(r"[a-z_][a-z0-9_-]*", args.user):
        parser.error("a local account name is required")
    try:
        account = pwd.getpwnam(args.user)
    except KeyError:
        parser.error("unknown user")
    if not account.pw_uid or account.pw_name != args.user:
        parser.error("choose a non-root account")
    if args.action == "install":
        if not (1024 <= (args.port or 0) <= 65535 and 2 <= (args.vt or 0) <= 63):
            parser.error("provide a port from 1024 to 65535 and a free VT from 2 to 63")
    elif args.port is not None or args.vt is not None:
        parser.error("uninstall accepts only the account name")
    if args.stage is not None:
        root = args.stage.resolve()
        if root == Path("/") or args.stage.is_symlink():
            parser.error("choose a separate staging directory")
        if args.action == "install":
            if root.exists():
                parser.error("choose a new staging directory")
            root.mkdir(mode=0o700)
    else:
        if os.geteuid() != 0:
            parser.error("use --stage DIRECTORY or run as root")
        root = Path("/")
    if args.action == "install":
        install(root, account, args.port, args.vt)
    else:
        uninstall(root, account)
    if args.stage is None:
        subprocess.run(["systemctl", "daemon-reload"], check=True)
        if Path(f"/run/user/{account.pw_uid}/bus").exists():
            subprocess.run(["systemctl", "--user", "-M", args.user + "@", "daemon-reload"],
                           check=True)


if __name__ == "__main__":
    main()
