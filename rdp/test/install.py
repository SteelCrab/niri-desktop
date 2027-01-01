"""Offline packaging checks. Run after ./build.sh as a regular user."""
import os
from pathlib import Path
import pwd
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
ACCOUNT = pwd.getpwuid(os.getuid()).pw_name


def run(script, *args, ok=True):
    result = subprocess.run([ROOT / script, *args], capture_output=True, text=True)
    if (result.returncode == 0) != ok:
        raise AssertionError((script, args, result.stderr))


if not os.getuid():
    raise SystemExit("Run this test as a regular user.")
with tempfile.TemporaryDirectory() as td:
    stage = Path(td) / "image"
    options = ["--stage", stage]
    for bad in ([], ["", "3390", "8"], ["root", "3390", "8"], ["../../", "3390", "8"],
                [ACCOUNT, "0", "8"], [ACCOUNT, "65536", "8"], [ACCOUNT, "3390", "1"]):
        run("install.sh", *options, *bad, ok=False)
    assert not stage.exists()
    run("install.sh", *options, ACCOUNT, "3390", "8")
    service = stage / "etc/systemd/system/niri-rdp.service"
    unit = service.read_text()
    assert f"User={ACCOUNT}\n" in unit and " -p 3390 " in unit and " -t 8\n" in unit
    assert "IPAddressDeny=any\n" in unit and "IPAddressAllow=localhost " in unit
    assert f"/run/user/{os.getuid()}" in unit
    assert os.access(stage / "usr/local/libexec/niri-rdp", os.X_OK)
    assert not (stage / "home").exists()
    run("install.sh", *options, ACCOUNT, "3391", "9", ok=False)
    assert service.read_text() == unit
    service.write_text(unit + "# customized\n")
    run("uninstall.sh", *options, ACCOUNT, ok=False)
    assert service.read_text().endswith("# customized\n")
    service.write_text(unit)
    run("uninstall.sh", *options, ACCOUNT)
    assert not any(path.is_file() for path in stage.rglob("*"))
print("Offline RDP install checks passed")
