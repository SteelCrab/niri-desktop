#!/usr/bin/python3
"""The page on port 6080, and the way from there to the X server."""
import ipaddress
import multiprocessing
import os
import re
from urllib.parse import parse_qs, urlsplit

from websockify.websocketproxy import ProxyRequestHandler, WebSocketProxy

SCALE = os.path.expanduser('~/.config/niri/scale.kdl')


def local(host):
    """localhost or a bare address. A website could let any other name lead here."""
    try:
        name = urlsplit('//' + host).hostname
        return name == 'localhost' or bool(ipaddress.ip_address(name))
    except ValueError:
        return False


class Handler(ProxyRequestHandler):
    def do_GET(self):
        if local(self.headers.get('Host', '')):
            super().do_GET()
        else:
            self.send_error(403, 'Open this page as http://localhost:6080')

    def end_headers(self):
        self.send_header('Cache-Control', 'no-cache')  # or the browser keeps the page of an older image
        self.send_header('X-Frame-Options', 'DENY')  # not inside the page of another website
        super().end_headers()

    def validate_connection(self):
        host = self.headers.get('Host', '')
        if not local(host) or urlsplit(self.headers.get('Origin', '')).netloc != host:  # the script of another website
            self.send_error(403)
            raise self.server.EClose('refused: not from this page')
        scale = parse_qs(urlsplit(self.path).query).get('scale', ['1'])[0]
        if re.fullmatch(r'[1-4](\.[0-9]+)?', scale):
            with open(SCALE, 'w') as f:
                f.write(f'output "winit" {{ scale {scale}; }}\n')


multiprocessing.set_start_method('fork')  # a visitor is a copy of this process, not a new start
WebSocketProxy(Handler, listen_port=6080, web='/usr/share/novnc', file_only=True,
               unix_target=os.environ['XDG_RUNTIME_DIR'] + '/vnc').start_server()
