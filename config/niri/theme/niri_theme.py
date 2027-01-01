#!/usr/bin/python3 -I
"""테마: 상단 바, 검색창, 제어센터, 배경화면 편집 창, 알림, 창 테두리, 잠금 화면의 색.

테마는 여섯 가지 색이고, 색마다 어두운 판과 밝은 판이 있다. 한 판은 바탕, 글자, 강조 세 가지 색이고
나머지는 여기서 계산한다. 테마를 바꾸면 아래 파일들을 새로 쓰고, 각 프로그램은 그 파일이 바뀐 것을 보고
바로 색을 바꾼다. 밝게/어둡게를 바꾸면 앱 창도 같이 바뀐다.
  colors.css   상단 바와 우리 창들 (@t_... 이름의 색)
  colors.kdl   niri 창 테두리
  mako         알림
  ~/.config/swaylock/config   잠금 화면
고르는 곳: 색은 "꾸미기" 창의 점, 밝게/어둡게는 제어센터와 "꾸미기" 창의 해/달 단추.
niri_theme.py pine light  처럼 불러도 된다.
"""
import os, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.realpath(__file__))
CSS = os.path.join(HERE, "colors.css")
#        이름     어두운 판: 바탕, 글자, 강조              밝은 판
THEMES = {
    "sky":  ("하늘", ("#1e1e2e", "#cdd6f4", "#7fc8ff"), ("#edf1f7", "#2a3444", "#1c62cf")),
    "ink":  ("먹", ("#1d1e20", "#d9dadc", "#e4e0d6"), ("#f1f1ee", "#2c2d2f", "#46484c")),
    "pine": ("솔", ("#17261f", "#cfe3d6", "#86d3a4"), ("#eceee6", "#33362f", "#2f6b4f")),
    "jade": ("옥", ("#13262b", "#cde5ea", "#66d3dc"), ("#e8f1f3", "#22393f", "#0b6675")),
    "plum": ("자두", ("#2b1b2c", "#eedbec", "#f3a0cd"), ("#f6edf4", "#432d40", "#a22f6c")),
    "clay": ("감", ("#2a1f1a", "#f0dfd3", "#ffab74"), ("#f7efe8", "#44342b", "#a4470d")),
}
OLD = {"night": ("sky", False), "cloud": ("sky", True), "paper": ("pine", True)}   # 밝은 판이 따로 없던 때의 이름


def parts(colour):
    return [int(colour[i:i + 2], 16) for i in (1, 3, 5)]


def mix(a, b, share):
    """a에 b를 share만큼 섞는다."""
    return "#" + "".join(f"{round(x + (y - x) * share):02x}" for x, y in zip(parts(a), parts(b)))


def colours(name=None, light=None):
    """한 판의 모든 색. 적지 않은 것은 지금 쓰는 테마."""
    now = current()
    name, light = name or now[0], now[1] if light is None else light
    bg, text, accent = THEMES[name][1 + light]
    return {
        "bg": bg, "text": text, "accent": accent,
        "strong": mix(text, "#000000" if light else "#ffffff", .75),   # 제목과 지금 고른 것
        "dim": mix(text, bg, .18 if light else .24), "faint": mix(text, bg, .55),        # 덧붙이는 말, 못 쓰는 것
        "well": mix(bg, "#ffffff", .55) if light else mix(bg, text, .05),
        "hover": mix(bg, text, .11), "press": mix(bg, accent, .26), "chosen": mix(bg, text, .24 if not light else .16),
        "track": mix(bg, text, .17), "line": mix(bg, text, .22),
        "field": "#ffffff" if light else mix(bg, "#000000", .42),      # 글자를 치는 칸
        "on": "#ffffff" if light else mix(bg, "#000000", .42),         # 강조색 위의 글자
        "warn": "#a8520a" if light else "#f9a56b", "bad": "#b3261e" if light else "#f38ba8",
    }


def current():
    """지금 테마의 이름과, 밝은 판인지."""
    try:
        with open(CSS, encoding="utf-8") as f:
            words = f.readline().split()
        return OLD.get(words[1]) or (words[1] if words[1] in THEMES else "sky", words[2] == "light")
    except (OSError, IndexError):
        return "sky", False


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with tempfile.TemporaryDirectory(dir=os.path.dirname(path)) as tmp:
        new = os.path.join(tmp, "theme")
        with open(new, "w", encoding="utf-8") as f:
            f.write(text)
        os.replace(new, path)


def apply(name=None, light=None):
    now = current()
    name, light = name or now[0], now[1] if light is None else light
    c = colours(name, light)
    bare = {k: v[1:] for k, v in c.items()}
    write(os.path.join(HERE, "colors.kdl"), f"""// niri_theme.py가 쓴다. 테마를 바꾸면 덮어쓴다
layout {{
    focus-ring {{
        active-color "{c['accent']}"
        inactive-color "{c['line']}"
    }}
}}
""")
    write(os.path.join(HERE, "mako"), f"""# niri_theme.py가 쓴다. 테마를 바꾸면 덮어쓴다
background-color={c['bg']}f5
text-color={c['text']}
border-color={c['line']}
progress-color=over {c['press']}
[urgency=critical]
border-color={c['warn']}
""")
    write(os.path.expanduser("~/.config/swaylock/config"), f"""# niri_theme.py가 쓴다. 테마를 바꾸면 덮어쓴다
color={bare['bg']}
font=Noto Sans CJK KR
indicator-radius=70
indicator-thickness=6
inside-color={bare['well']}
ring-color={bare['line']}
key-hl-color={bare['accent']}
bs-hl-color={bare['warn']}
text-color={bare['strong']}
line-color=00000000
separator-color=00000000
inside-ver-color={bare['well']}
ring-ver-color={bare['accent']}
text-ver-color={bare['strong']}
inside-clear-color={bare['well']}
ring-clear-color={bare['line']}
text-clear-color={bare['strong']}
inside-wrong-color={bare['well']}
ring-wrong-color={bare['bad']}
text-wrong-color={bare['bad']}
""")
    write(CSS, f"/* {name} {'light' if light else 'dark'} : niri_theme.py가 쓴다. 테마를 바꾸면 덮어쓴다 */\n" + "".join(f"@define-color t_{k} {v};\n" for k, v in c.items()))
    subprocess.run(["makoctl", "reload"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)


def interface():
    from gi.repository import Gio
    schema = "org.gnome.desktop.interface"
    source = Gio.SettingsSchemaSource.get_default()
    if source and source.lookup(schema, True):
        return Gio.Settings.new(schema)


def sync_appearance(apps, *_):
    """Use the desktop preference as the source of truth, including external changes."""
    light = apps.get_string("color-scheme") != "prefer-dark"
    look = apps.get_string("gtk-theme")
    if not apps.get_user_value("gtk-theme") and os.path.isdir("/usr/share/themes/Yaru"):
        look = "Yaru"
    if look.startswith(("Yaru", "Adwaita")):
        target = look.removesuffix("-dark") + ("" if light else "-dark")
        if target != apps.get_string("gtk-theme"):
            apps.set_string("gtk-theme", target)
    if current()[1] != light:
        apply(None, light)


def follow_system():
    apps = interface()
    if apps:
        apps.connect("changed::color-scheme", sync_appearance)
        sync_appearance(apps)
    return apps


def set_scheme(value):
    from gi.repository import Gio
    apps = interface()
    if not apps:
        apply(None, value != "prefer-dark")
        return
    if not apps.set_string("color-scheme", value):
        raise OSError("시스템 색상 모드를 바꾸지 못했습니다")
    sync_appearance(apps)
    Gio.Settings.sync()


def switch(light):
    set_scheme("prefer-light" if light else "prefer-dark")


def close_menus():
    """열려 있는 오른쪽 클릭 메뉴를 닫는다. 메뉴가 열려 있으면 같은 프로그램의 다른 창은 키보드를 받지 못한다."""
    from gi.repository import Gtk
    menu = Gtk.grab_get_current()
    if isinstance(menu, Gtk.MenuShell):
        menu.cancel()


KEPT = []


def dress(css, changed=lambda: None):
    """창에 테마 색과 css를 입히고, 테마가 바뀌면 다시 입힌다."""
    from gi.repository import Gdk, Gio, GLib, Gtk
    if not os.path.exists(CSS):
        apply()
    colour, look = Gtk.CssProvider(), Gtk.CssProvider()

    def load():
        try:
            colour.load_from_path(CSS)
        except GLib.Error:
            pass
        look.load_from_data(css)
        return False
    load()
    for provider in (colour, look):
        Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
    watch = Gio.File.new_for_path(HERE).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, None)

    def moved(_m, f, other, _event):
        if CSS in (f.get_path(), other and other.get_path()):
            load(); changed()
    watch.connect("changed", moved)
    KEPT.append(watch)   # 버려지면 더 이상 알려 주지 않는다


if __name__ == "__main__":
    words = sys.argv[1:]
    if words and all(w in THEMES or w in ("light", "dark") for w in words):
        apply(next((w for w in words if w in THEMES), None))
        if "light" in words or "dark" in words:
            switch("light" in words)
    else:
        name, light = current()
        print(*(f"{key}  {t[0]}{'  (지금, ' + ('밝게' if light else '어둡게') + ')' if key == name else ''}" for key, t in THEMES.items()), sep="\n")
