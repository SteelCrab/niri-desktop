# niri-desktop

A Korean-language desktop shell for [niri](https://github.com/YaLTeR/niri)
on Linux. A single Rust application draws the top bar, dock, wallpaper,
launcher, settings and control center using [iced](https://iced.rs/) and
Wayland layer surfaces. Install the niri compositor separately.

[한국어 사용법](docs/ko.md) · [Keyboard shortcuts](#shortcuts)

![Window layout and dock size controls](docs/desktop.png)

*Screenshots use an isolated session with synthetic notifications and network data.*

## Try it

Use a current stable Rust toolchain with Cargo, a C linker, `pkg-config` and
the Wayland and xkbcommon development libraries. The desktop expects a niri
session with D-Bus, `gio`, `gsettings`, Mako and swaylock. Install Noto Sans
CJK KR for Korean text and FiraCode Nerd Font Propo for status icons.

Run these commands as the desktop user. Check the dry run before installing.
The installer refuses to overwrite existing targets, so a separate Linux
account is useful for trying the shell alongside a customized niri setup.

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
  commands. Commands open in Ghostty for review before you press Enter.
  Use **+** on the dock to pin apps and drag icons to reorder them.
- **Switch workspaces.** Click a workspace number in the top bar. Its icons
  show open apps. Browser picture-in-picture windows with recognized English
  or Korean titles follow workspace changes.
- **Adjust the layout.** Panels scale with the available logical screen size.
  Narrow screens show a shorter clock and hide the tray. Open **설정 → 화면**
  for display scaling or **설정 → 창 → 독 크기** to size the dock independently
  from 70% to 160%.
- **Customize the background.** Right-click the wallpaper to choose a picture,
  adjust zoom, brightness and blur, or select one of six palettes. Tap **Super**
  to open the overview with the same wallpaper. Choose light, dark or system
  default under **설정 → 화면 → 색상 모드**.

### Calendar and notifications

Click the clock in the center of the top bar to open the month view and mark
visible notifications as read. Use the arrows to change months and **오늘**
to return to the current month. **방해 금지** toggles Do Not Disturb.
**모두 지우기** clears the panel and dismisses active Mako notifications.

![Calendar with example notifications](docs/calendar.png)

### Connections and devices

Press **Super + Shift + C** for Wi-Fi, Bluetooth, audio, media and brightness.
Open **설정 → 네트워크** for Wi-Fi and Ethernet status, IP addresses, gateways
and DNS. When a Wi-Fi adapter is available, **네트워크 선택** opens the
Wi-Fi picker. Selecting a saved profile leaves the connection unchanged.
**편집** and **추가** open NetworkManager's editor. Saving an active profile
may interrupt a remote session.

![Wi-Fi and Ethernet settings with example connections](docs/network.png)

### Desktop integrations

| Feature | Tools and services |
| --- | --- |
| Dock favorites | The `org.gnome.shell` schema, provided by `gnome-shell-common` on Ubuntu. Pins are shared with GNOME for this account. |
| App defaults and wallpaper picker | `xdg-mime` and Zenity |
| Terminal and Korean input | Ghostty, IBus and `ibus-hangul` |
| Sound and media | PipeWire, WirePlumber, `pactl` and `playerctl` |
| Devices | `nmcli`, `nm-connection-editor`, `bluetoothctl`, `brightnessctl` and `powerprofilesctl` |
| Session | MATE polkit agent, desktop portals and `xwayland-satellite` for X11 apps |

## Remote desktop

The optional RDP server and the previous shell are available on
the [legacy branch](https://github.com/SteelCrab/niri-desktop/tree/legacy/rdp).
Installing the main branch does not set up a remote login service.

## Checks

```sh
cargo test --locked
niri validate -c config/niri/config.kdl
niri validate -c config/niri/native.kdl
```

## Attribution

[config.kdl](config/niri/config.kdl) adapts niri's default configuration,
copyright 2024 YaLTeR, under [GPL-3.0-or-later](LICENSES/GPL-3.0-or-later.txt).

## Shortcuts

Click the **keyboard icon** on the dock or **단축키 안내** in Settings
(**설정**). Hover over any of the 24 shortcuts to preview its action without
running it. **Super + Shift + /** opens niri's built-in shortcut overlay.

![Shortcut guide previewing Super + T to open a terminal](docs/hotkeys.png)

### Everyday actions

On a Mac, use Command for Super and Option for Alt. If the client intercepts
a shortcut, the last column lists fallback keys defined in
[config/niri/native.kdl](config/niri/native.kdl).

| Keys | Action | RDP alternative |
| --- | --- | --- |
| Super + D | Search apps, commands and shortcuts | Ctrl + Alt + D |
| Super + Shift + C | Toggle the control center | |
| Super + T | Open Ghostty | Ctrl + Alt + T |
| Super + Shift + / | Show niri's shortcut overlay | Ctrl + Alt + K |
| Tap Super | Toggle the overview | |
| Super + Q | Close the focused window | Ctrl + Alt + W |
| Super + Shift + F | Toggle fullscreen | Ctrl + Alt + F |
| Super + Alt + L | Lock the screen | |
| Super + Shift + E | Show the logout confirmation | Ctrl + Alt + Q |
| Print Screen | Select an area to capture. Add Ctrl for the whole screen or Alt for the window. | |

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
