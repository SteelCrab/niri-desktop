# The desktop in a browser tab: an X server without a screen, niri as a window in it, and a web page that shows it.
#   docker build -f docker/Dockerfile -t niri-desktop . && docker run --rm -p 127.0.0.1:6080:6080 niri-desktop

FROM ubuntu:26.04 AS niri
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates cargo pkg-config \
        libdisplay-info-dev libgbm-dev libinput-dev libpango1.0-dev libseat-dev libxkbcommon-dev
ENV CARGO_PROFILE_RELEASE_DEBUG=false CARGO_PROFILE_RELEASE_STRIP=symbols NIRI_BUILD_COMMIT=916ab0a
WORKDIR /src
ADD https://github.com/niri-wm/niri.git#916ab0abcf2f5cb1021fd9c8e10689c01908aa54 .
COPY docker/notices.sh /tmp/
# As a window niri draws the whole screen again for every change. What changed is enough: the software
# renderer still has the last picture.
RUN sed -i 's/let age = 0;/let age = 1;/' src/backend/winit.rs \
    && cargo build --release --locked --no-default-features --features dbus \
    && install -D target/release/niri /out/niri && sh /tmp/notices.sh > /out/libraries.txt && rm -rf target ~/.cargo

FROM ubuntu:26.04 AS shell
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates cargo libxkbcommon-dev pkg-config
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY config config
COPY vendor vendor
COPY src src
COPY docker/notices.sh /tmp/
RUN cargo build --release --locked \
    && install -D target/release/niri-desktop /out/niri-desktop && sh /tmp/notices.sh > /out/libraries.txt && rm -rf target ~/.cargo

# Only the files of noVNC. The package would bring Node.js along.
FROM ubuntu:26.04 AS novnc
WORKDIR /tmp
RUN apt-get update && apt-get download novnc && dpkg-deb -x novnc_*.deb /out

FROM ubuntu:26.04
# Korean translations stay. Dictionaries and the font weights nobody sees here do not.
RUN printf '%s\n' \
        'path-include=/usr/share/locale/ko*/LC_MESSAGES/*.mo' \
        'path-exclude=/usr/share/ibus/dicts/*' \
        'path-exclude=/usr/share/fonts/opentype/noto/NotoSerifCJK-*' \
        'path-exclude=/usr/share/fonts/opentype/noto/NotoSansCJK-Black.ttc' \
        'path-exclude=/usr/share/fonts/opentype/noto/NotoSansCJK-DemiLight.ttc' \
        'path-exclude=/usr/share/fonts/opentype/noto/NotoSansCJK-Thin.ttc' \
        > /etc/dpkg/dpkg.cfg.d/korean
RUN apt-get update && apt-get install -y --no-install-recommends \
        # the screen and the page
        matchbox-window-manager python3-websockify tigervnc-standalone-server \
        # niri, drawing without a graphics card
        libdisplay-info3 libegl-mesa0 libegl1 libgl1-mesa-dri libgles2 libinput10 libpangocairo-1.0-0 libseat1 \
        libwayland-server0 libx11-xcb1 libxfixes3 libxi6 libxkbcommon-x11-0 \
        # what the desktop calls
        dbus-bin dbus-daemon file gettext-base gnome-shell-common gsettings-desktop-schemas libglib2.0-bin libnotify-bin \
        mako-notifier procps swaylock xdg-user-dirs xdg-utils zenity \
        # Korean
        fonts-noto-cjk fonts-noto-cjk-extra ibus-gtk4 ibus-hangul ibus-wayland language-pack-gnome-ko language-pack-ko tzdata \
        # apps
        ghostty gnome-calculator gnome-text-editor nautilus yaru-theme-icon \
    && rm -rf /var/lib/apt/lists/*
ADD --chmod=644 --checksum=sha256:36c50ecafc21357281833bb78a42df13a78912c1a946e48b3ef65b9085e742b0 \
    https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.4.0/patched-fonts/FiraCode/Regular/FiraCodeNerdFontPropo-Regular.ttf \
    /usr/share/fonts/truetype/

COPY --from=novnc /out/usr/share/novnc/core /usr/share/novnc/core
COPY --from=novnc /out/usr/share/novnc/vendor /usr/share/novnc/vendor
COPY --from=novnc /out/usr/share/doc/novnc/copyright /usr/share/doc/novnc/
COPY --from=niri /out/niri /usr/bin/
COPY --from=niri /out/libraries.txt /usr/share/doc/niri/
COPY --from=shell /out/libraries.txt /usr/share/doc/niri-desktop/
COPY docker/LICENSES.txt /usr/share/doc/niri-desktop/
COPY docker/backgrounds /usr/share/backgrounds
COPY docker/demo.gschema.override /usr/share/glib-2.0/schemas/90_demo.gschema.override
COPY docker/index.html /usr/share/novnc/
COPY docker/start.sh docker/serve.py /usr/local/bin/
RUN glib-compile-schemas --strict /usr/share/glib-2.0/schemas \
    && mkdir -m 1777 /tmp/.X11-unix \
    && userdel -r ubuntu && useradd -m -s /bin/bash niri && echo niri:niri | chpasswd

# There is no portal to ask, so GTK takes light or dark from GSettings, and icons and font from gtk-4.0/settings.ini.
# It talks to ibus directly: Ghostty 1.3 loses Enter and the arrow keys when Korean comes to it through Wayland.
ENV LANG=ko_KR.UTF-8 TZ=Asia/Seoul LIBGL_ALWAYS_SOFTWARE=1 ADW_DISABLE_PORTAL=1 GTK_IM_MODULE=ibus
USER niri
WORKDIR /home/niri
COPY --chown=niri docker/home ./
RUN --mount=from=shell,source=/out,target=/shell /shell/niri-desktop --install \
    && sed -i 's|"~/Pictures/Screenshots/|"~/사진/스크린샷/|' .config/niri/config.kdl \
    && .local/bin/niri-desktop settings --write && xdg-user-dirs-update && niri validate -c .config/niri/demo.kdl

LABEL org.opencontainers.image.title="niri-desktop" \
      org.opencontainers.image.description="브라우저에서 바로 써 보는 niri-desktop" \
      org.opencontainers.image.source="https://github.com/SteelCrab/niri-desktop"
EXPOSE 6080
CMD ["start.sh"]
