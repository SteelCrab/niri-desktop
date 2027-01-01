"""Replay niri's newline-delimited event stream without opening a socket."""

import json
from pathlib import Path
import runpy
import unittest
from unittest.mock import Mock, call


FOLLOW = runpy.run_path(str(Path(__file__).resolve().parents[1] / "config/niri/shell/pip_follow.py"))["follow"]


def window(title, app="google-chrome", *, floating=True, workspace=1):
    return {"id": 17, "app_id": app, "title": title, "workspace_id": workspace, "is_floating": floating}


def changed(win):
    return {"WindowOpenedOrChanged": {"window": win}}


def activate(workspace, focused=True):
    return {"WorkspaceActivated": {"id": workspace, "focused": focused}}


def move_to(workspace):
    return call("MoveWindowToWorkspace", window_id=17, reference={"Id": workspace}, focus=False)


def replay(*events, results=None):
    send = Mock(return_value=True, side_effect=results)
    lines = ((json.dumps(event, ensure_ascii=False) + "\n").encode() for event in events)
    FOLLOW(lines, send)
    return send.call_args_list


class PictureInPictureTests(unittest.TestCase):
    def test_ordinary_windows_stay_put(self):
        for title, app in [("YouTube", "google-chrome"), ("Picture-in-Picture - Firefox", "firefox"),
                           ("Picture-in-Picture", "org.gnome.TextEditor"), (None, None)]:
            with self.subTest(title=title, app=app):
                self.assertEqual(replay(changed(window(title, app, floating=False)), activate(2)), [])

    def test_korean_titles_and_missing_app_id(self):
        for title, app in [("화면 속 화면", "org.mozilla.firefox"), ("PiP 모드", "com.google.Chrome"),
                           ("PIP 모드", ""), ("Picture in Picture", None)]:
            with self.subTest(title=title, app=app):
                self.assertEqual(replay(activate(2), changed(window(title, app, floating=False))),
                                 [call("MoveWindowToFloating", id=17), move_to(2)])

    def test_title_change_starts_and_stops_following(self):
        ordinary = window("Video")
        pip = window("Picture-in-Picture")
        self.assertEqual(replay(changed(ordinary), activate(2), changed(pip), changed(ordinary),
                                activate(3)), [move_to(2)])

    def test_rapid_changes_follow_focus_without_stealing_it(self):
        initial = {"WorkspacesChanged": {"workspaces": [{"id": 1, "is_focused": True}]}}
        windows = {"WindowsChanged": {"windows": [window("Picture-in-Picture")]}}
        self.assertEqual(replay({"Ok": "Handled"}, windows, initial, activate(9, focused=False),
                                activate(2), activate(3), activate(3), {"WindowClosed": {"id": 17}},
                                activate(4)), [move_to(2), move_to(3)])

    def test_failed_move_can_be_retried(self):
        self.assertEqual(replay(changed(window("Picture-in-Picture")), activate(2), activate(2),
                                activate(2), results=[False, True]), [move_to(2), move_to(2)])


if __name__ == "__main__":
    unittest.main()
