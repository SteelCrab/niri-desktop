# niri-desktop guide

A Korean-language desktop shell for [niri](https://github.com/niri-wm/niri)
on Linux. A single Rust application draws the top bar, dock, wallpaper,
launcher, settings and control center using [iced](https://iced.rs/) and
Wayland layer surfaces. Install the niri compositor separately.

[한국어](ko.md) · [Keyboard shortcuts](#shortcuts)

![Searching for the terminal, typing in the editor and the overview of all windows](hero.gif)

*Recordings use an isolated session with invented files, notifications, music and network data.*

## Try it in a browser

Docker shows the whole desktop in a browser tab. Nothing is installed.

```sh
docker run --rm -p 127.0.0.1:6080:6080 ghcr.io/steelcrab/niri-desktop
```

Open <http://localhost:6080>. The lock screen's password is `niri`. The page
itself has none, so keep `127.0.0.1` in the command: without it, anybody in
your network can use this desktop and its terminal.

- **Super** is ⌘ on a Mac and the left Alt key elsewhere.
- **Some keys stay with the browser.** ⌘Q quits it and ⌘W closes the tab. Use
  **Ctrl + Alt + W** to close a window, **Ctrl + Alt + T** for the terminal and
  **Ctrl + Alt + L** to lock.
- **Korean.** On a Mac, type with your own input method. Elsewhere, switch with
  the 한/영 key or **Shift + Space**.
- **Copy and paste** with **Ctrl + C** and **Ctrl + V**, also on a Mac, and with
  Shift as well in the terminal. The clipboard is not shared with your computer.
- **Not available:** Wi-Fi, Bluetooth, sound, brightness and sleep.

Press Ctrl + C where you started it to end it. Every change goes with it.

## Install

Use a current stable Rust toolchain with Cargo, a C linker, `pkg-config` and
the Wayland and xkbcommon development libraries. The desktop expects a niri
session with D-Bus, `gio`, `gsettings`, Mako and swaylock. It was tested with
niri 26.12. Install Noto Sans CJK KR for Korean text and FiraCode Nerd Font
Propo for status icons.

Run these commands as the desktop user. Check the dry run before installing.
The installer changes nothing if one of its target files exists. Once niri has
run, `~/.config/niri/config.kdl` is there, so move it away first. A separate
Linux account is useful for trying the shell alongside a customized niri setup.

```sh
git clone https://github.com/SteelCrab/niri-desktop.git
cd niri-desktop
cargo build --release --locked
target/release/niri-desktop --dry-run
target/release/niri-desktop --install
niri validate -c ~/.config/niri/config.kdl
```

The installer copies the executable to `~/.local/bin/niri-desktop`, places
niri, Mako and swaylock files under `~/.config`, and adds **설정** and
**꾸미기** to `~/.local/share/applications`. It leaves package installation
to your distribution. Save your work, log out and select **Niri** at login.

## Using the desktop

- **Search and pin apps.** Press **Super + D** to find apps, shortcuts and
  commands, even when you type with the wrong one of the Korean and English
  layouts. Commands open in Ghostty for review before you press Enter.
  Use **+** on the dock to pin apps and drag icons to reorder them. Other
  running apps appear to the right of a line while they have a window. Drag one
  over the line to pin it, or turn this off with
  **설정 → 창 → 실행 중인 앱도 표시**.
- **Switch workspaces.** Click a workspace number in the top bar. Its icons
  show open apps. Picture-in-picture windows of Chrome, Chromium and Firefox
  follow workspace changes when their title is in English or Korean.
- **Check the load.** Click the gauge in the top bar for processor, memory and
  temperature.
- **Adjust the layout.** Panels scale with the available logical screen size.
  Narrow screens show a shorter clock and fold the tray icons into one button.
  Open **설정 → 화면** for resolution and scaling from 50% to 200%, or
  **설정 → 창 → 독 크기** to size the dock independently from 70% to 160%. A new
  resolution is undone after 12 seconds unless you choose **이대로 두기**.

  ![Changing the dock size and the gaps between windows, then the network page](settings.gif)

- **Capture the screen.** Press **Ctrl + Alt + S** to capture an area, a window
  or the whole screen, with an optional delay of 3 or 10 seconds.
- **Customize the background.** Right-click the wallpaper to open the gallery.
  Choose or add a picture or a plain color, adjust zoom, brightness, blur and
  color strength, or select one of six palettes. Point at a picture to move your
  own to the trash or to hide one of the system's. Pictures set as background in
  the photo or file app are taken over as well. Tap **Super**
  to open the overview with the same wallpaper. Choose light, dark or system
  default under **설정 → 화면 → 색상 모드**. **웹페이지도 어둡게** also darkens
  light websites in Chrome and related browsers while dark mode is on. Restart
  the browser to apply it. Dark logos can become hard to see. Only niri follows
  the color mode, so if you leave niri in dark mode, pages stay dark in GNOME
  too. Turn the option off first if you do not want that.

### Lock and sleep

Press **Super + Alt + L** or use the power menu to lock the screen. The lock
screen checks your account password through PAM and starts again if it fails,
so the desktop stays covered. swaylock remains as a fallback, and its PAM
service is used when it is installed.

![Locking from the power menu and typing the password](lock.gif)

**설정 → 잠금과 절전** sets automatic locking, turning the screen off, sleep on
battery or mains power, and what closing the lid does. Automatic actions are
off until you choose a time, except that the screen turns off one minute after
you lock it. **잠근 뒤 화면 끄기** switches that off. The screen locks before the
computer sleeps unless you turn that off. **깨어 있기** in the power menu pauses
automatic actions, and a cup in the top bar shows that it is on.

If another user or program blocks sleep, the power menu says who and lets you
continue after administrator approval. With the lid closed, the screen is locked
instead, and the computer sleeps once nothing is in the way. Over remote desktop,
only automatic locking runs, because sleep or a dark screen would end the
connection.

### Calendar and notifications

Click the clock in the center of the top bar to open the month view and mark
visible notifications as read. Use the arrows to change months and **오늘**
to return to the current month. **방해 금지** toggles Do Not Disturb.
**모두 지우기** clears the panel and dismisses active Mako notifications.

![Example notifications arriving, then the calendar and Do Not Disturb](calendar.gif)

### Connections and devices

Press **Super + Shift + C** for Wi-Fi, Bluetooth, audio, brightness, the power
mode, media and the light or dark look.
Open **설정 → 네트워크** for Wi-Fi and Ethernet status, IP addresses, gateways
and DNS. When a Wi-Fi adapter is available, the Wi-Fi button
(**주변 네트워크**) opens the Wi-Fi picker. Click a saved connection to edit it
or **+** (**연결 추가**) to add one. Both open NetworkManager's editor. Saving an
active connection may interrupt a remote session, so the page asks first.

![The gauge, then nearby Wi-Fi networks, the volume, the power mode and music in the control center](control.gif)

### Desktop integrations

| Feature | Tools and services |
| --- | --- |
| Dock favorites | The `org.gnome.shell` schema, provided by `gnome-shell-common` on Ubuntu. Pins are shared with GNOME for this account. |
| App defaults and wallpaper picker | `xdg-mime` and Zenity |
| HEIC, AVIF, TIFF and SVG wallpapers | ImageMagick or `glycin-thumbnailer` |
| Terminal and Korean input | Ghostty, IBus and `ibus-hangul` |
| Sound and media | PipeWire, WirePlumber, `pactl` and `playerctl` |
| Devices | `nmcli`, `nm-connection-editor`, `bluetoothctl`, `brightnessctl` and `powerprofilesctl` |
| Lock and sleep | PAM, systemd-logind and swaylock as a fallback |
| Session | MATE polkit agent, desktop portals and `xwayland-satellite` for X11 apps |

## Remote desktop

The optional RDP server and the previous shell are available on
the [legacy branch](https://github.com/SteelCrab/niri-desktop/tree/legacy/rdp).
Installing the main branch does not set up a remote login service.

While that server runs, **설정 → 화면 → 맥에서 보는 화면** sets the size and
scaling for the next connection. **화면 전송** chooses how the picture is sent:
**그래픽카드** compresses it as H.264 on an NVIDIA card, **색까지 선명하게** does
the same with full color detail, and **프로세서** works without a card.

## Checks

```sh
cargo test --locked
niri validate -c config/niri/config.kdl
niri validate -c config/niri/native.kdl
```

## Attribution

[config.kdl](../config/niri/config.kdl) adapts niri's default configuration,
copyright 2024 YaLTeR, under [GPL-3.0-or-later](../LICENSES/GPL-3.0-or-later.txt).

## Shortcuts

Click the keyboard icon on the dock or **단축키** in Settings (**설정**).
Hover over any of the 27 shortcuts to preview its action without running it.
**Super + Shift + /** opens niri's built-in shortcut overlay.

![Previewing what shortcuts do in the shortcut guide](shortcuts.gif)

### Everyday actions

Super is the Windows key. On a Mac, use Command for Super and Option for Alt.
The desktop shows them as ⌘ and ⌥. If the client intercepts
a shortcut, the last column lists fallback keys defined in
[config/niri/native.kdl](../config/niri/native.kdl).

| Keys | Action | Fallback |
| --- | --- | --- |
| Super + D | Search apps, commands and shortcuts | Ctrl + Alt + D |
| Super + Shift + C | Toggle the control center | |
| Super + T | Open Ghostty | Ctrl + Alt + T |
| Super + Shift + / | Show niri's shortcut overlay | Ctrl + Alt + K |
| Tap Super | Toggle the overview | |
| Super + Q | Close the focused window | Ctrl + Alt + W |
| Super + Shift + F | Toggle fullscreen | Ctrl + Alt + F |
| Super + Alt + L | Lock the screen | Ctrl + Alt + L |
| Super + Shift + E | Show the logout confirmation | Ctrl + Alt + Q |
| Print Screen | Select an area to capture. Add Ctrl for the whole screen or Alt for the window. | |
| Ctrl + Alt + S | Open the capture menu | |

### Windows and workspaces

Windows can stack vertically in a column. Moving a column moves every window in it.

| Keys | Action |
| --- | --- |
| Super + ← / → | Focus the column to the left or right |
| Super + ↑ / ↓ | Focus the window above or below |
| Super + Ctrl + arrow | Move the column left or right, or the window up or down |
| Super + F | Toggle maximized column width |
| Super + R | Cycle through preset column widths |
| Super + `-` / `=` | Decrease or increase width by 10%. Add Shift to adjust height. |
| Super + `[` / `]` | Join or split a column on the left or right |
| Super + W | Toggle tabs for the column |
| Super + V | Switch the window between floating and tiled |
| Super + 1–9 | Go to a numbered workspace |
| Super + Ctrl + 1–9 | Send the column to a numbered workspace |
| Super + U / I | Go to the workspace below or above |
| Super + Ctrl + U / I | Send the column to the workspace below or above |
| Super + Shift + arrow | Focus the monitor in that direction |
