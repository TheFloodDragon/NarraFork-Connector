"""Optional Playwright/Chromium desktop test. No ArkWeb, mobile device, release receipt or production traffic."""

import os
import re
import threading
import unittest
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory

from playwright.sync_api import sync_playwright


TEMPLATE = (Path(__file__).resolve().parents[1] / 'probe/entry/src/main/resources/rawfile/persistent_probe.html').read_text(encoding='utf-8')


class FixtureTest(unittest.TestCase):
    def test_marker_persistence_separation_and_shared_control(self):
        run = uuid.uuid4().hex
        document = {}

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path in document:
                    mime, content = 'text/html; charset=utf-8', document[self.path]
                elif re.fullmatch('/__nfcheck__/' + run + '/[AB][.]js', self.path):
                    mime, content = 'application/javascript', "self.addEventListener('install', e => e.waitUntil(self.skipWaiting()));"
                else:
                    self.send_error(403)
                    return
                data = content.encode('utf-8')
                self.send_response(200)
                self.send_header('Content-Type', mime)
                self.send_header('Content-Length', str(len(data)))
                self.send_header('Cache-Control', 'no-store')
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        self.addCleanup(server.server_close)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.shutdown)
        origin = f'http://127.0.0.1:{server.server_port}'

        def read(context, side, mode):
            ticket = uuid.uuid4().hex
            path = '/mount-' + side.lower() + '/index.html'
            document[path] = (TEMPLATE.replace('https://nf-persistent.invalid', origin).replace('__RUN__', run)
                              .replace('__SIDE__', side).replace('__OP__', mode).replace('__DOC__', ticket))
            page = context.new_page()
            try:
                page.goto(origin + path)
                prefix = 'nf1:' + ticket + ':'
                page.wait_for_function('prefix => document.title.startsWith(prefix)', arg=prefix, timeout=12000)
                return page.title().removeprefix(prefix)
            finally:
                page.close()

        with TemporaryDirectory() as tmp, sync_playwright() as pw:
            def open_partition(name):
                return pw.chromium.launch_persistent_context(
                    str(Path(tmp) / name), headless=True, executable_path=os.environ.get('NF_TEST_CHROMIUM'),
                    args=['--disable-background-networking', '--proxy-server=http://127.0.0.1:9'])

            with open_partition('a') as a, open_partition('b') as b:
                self.assertEqual(read(a, 'A', 'seed'), '-----|AAAAA')
                # Both mounts in the very same browser partition must observe all five markers.
                # The fixture must not overwrite the other side even when a seed was requested.
                self.assertEqual(read(a, 'B', 'seed'), 'AAAAA|AAAAA')
                self.assertEqual(read(b, 'B', 'seed'), '-----|BBBBB')
                self.assertEqual(read(a, 'A', 'read'), 'AAAAA|AAAAA')
                self.assertEqual(read(b, 'B', 'read'), 'BBBBB|BBBBB')
            with open_partition('a') as a, open_partition('b') as b:
                self.assertEqual(read(a, 'A', 'read'), 'AAAAA|AAAAA')
                self.assertEqual(read(b, 'B', 'read'), 'BBBBB|BBBBB')
            # Simulate a fresh disposable directory; testing OS clone removal is device-only.
            with open_partition('fresh-a') as fresh, open_partition('b') as b:
                self.assertEqual(read(fresh, 'A', 'read'), '-----|-----')
                self.assertEqual(read(b, 'B', 'read'), 'BBBBB|BBBBB')


if __name__ == '__main__':
    unittest.main()
