"""Keep native browser picture-in-picture windows on the focused workspace."""

import json
import os
import re
import socket
import threading
import time

APP = re.compile(r"google-chrome(-stable)?|com\.google\.chrome|chromium(-browser)?|org\.chromium\.chromium|firefox|org\.mozilla\.firefox", re.I)
TITLE = re.compile(r"picture[ -]in[ -]picture|pip 모드|화면 속 화면", re.I)


def picture(window):
    app = window.get("app_id")
    return (not app or APP.fullmatch(app)) and TITLE.fullmatch(window.get("title") or "")


def action(path, kind, **params):
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(1)
        connection.connect(path)
        connection.sendall(json.dumps({"Action": {kind: params}}).encode() + b"\n")
        with connection.makefile("rb") as reply:
            return "Ok" in json.loads(reply.readline())


def follow(events, send):
    pictures = {}
    focused = None

    def bring(wid):
        if focused is not None and pictures[wid] != focused:
            if send("MoveWindowToWorkspace", window_id=wid, reference={"Id": focused}, focus=False):
                pictures[wid] = focused

    def update(window):
        wid = window["id"]
        if not picture(window):
            pictures.pop(wid, None)
            return
        if wid not in pictures and not window["is_floating"]:
            send("MoveWindowToFloating", id=wid)
        pictures[wid] = window.get("workspace_id")
        bring(wid)

    for line in events:
        (kind, data), = json.loads(line).items()
        if kind == "WindowsChanged":
            pictures.clear()
            for window in data["windows"]:
                update(window)
        elif kind == "WindowOpenedOrChanged":
            update(data["window"])
        elif kind == "WindowClosed":
            pictures.pop(data["id"], None)
        elif kind == "WorkspacesChanged" or (kind == "WorkspaceActivated" and data["focused"]):
            if kind == "WorkspacesChanged":
                focused = next((w["id"] for w in data["workspaces"] if w["is_focused"]), None)
            else:
                focused = data["id"]
            for wid in pictures:
                bring(wid)


def watch(path):
    while os.path.exists(path):
        try:
            with socket.socket(socket.AF_UNIX) as stream:
                stream.connect(path)
                stream.sendall(b'"EventStream"\n')
                with stream.makefile("rb") as events:
                    follow(events, lambda kind, **options: action(path, kind, **options))
        except (OSError, ValueError):
            pass
        time.sleep(2)


def start():
    path = os.environ.get("NIRI_SOCKET")
    if path:
        threading.Thread(target=watch, args=(path,), name="pip-follow", daemon=True).start()
