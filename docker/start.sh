#!/bin/bash
# The container lives as long as this script: X server, page, and a desktop that comes back after signing out.
trap exit TERM INT
export DISPLAY=:1 XDG_RUNTIME_DIR=/tmp/run XDG_CURRENT_DESKTOP=niri USER=niri
rm -rf $XDG_RUNTIME_DIR /tmp/.X1-lock /tmp/.X11-unix/X1 # left over when the container was started before
mkdir -m 700 $XDG_RUNTIME_DIR

# no network port of its own: the page comes in through the socket
Xvnc :1 -geometry 1600x1000 -rfbport -1 -rfbunixpath $XDG_RUNTIME_DIR/vnc -SecurityTypes None -AlwaysShared -RawKeyboard -nolisten tcp 2> /tmp/x.log &
until [[ -S /tmp/.X11-unix/X1 && -S $XDG_RUNTIME_DIR/vnc ]]; do kill -0 $! || { cat /tmp/x.log; exit 1; }; sleep .05; done
matchbox-window-manager -use_titlebar no -kbdconfig /dev/null & # keeps niri as large as the page

while :; do
	dbus-run-session -- niri -c ~/.config/niri/demo.kdl &> /tmp/niri.log
	sleep 1
done &
# The page comes last: niri notices a new scale only once it is up.
for _ in {1..100}; do NIRI_SOCKET=$(echo $XDG_RUNTIME_DIR/niri.*.sock) niri msg version &> /dev/null && break; sleep .1; done
serve.py &
echo 'http://localhost:6080'
wait -n # without X server or page there is nothing to see
