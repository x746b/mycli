#!/usr/bin/env python3
"""Offline check of /settings with real mouse events: python3 tests/test_settings.py [binary]. Needs tmux."""

import http.server
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import threading
import time

from test_sandbox import BINARY


class API(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass

    def reply(self, kind, payload):
        self.send_response(200)
        self.send_header('Content-Type', kind)
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        self.reply('application/json', json.dumps({'data': [{'id': name} for name in ('alpha', 'beta')]}).encode())

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.requests.append(body)
        event = {'choices': [{'index': 0, 'delta': {'content': f'ANSWER {len(self.server.requests)}'}, 'finish_reason': 'stop'}]}
        self.reply('text/event-stream', ('data: ' + json.dumps(event) + '\n\ndata: [DONE]\n\n').encode())


CONFIG = '''# my notes
model = "alpha"   # the fast one
base_url = "http://127.0.0.1:%d/v1"
api_key = "TEST-SECRET"
context_window = 32768
max_tokens = 2048
tool_tier = "simple"
suggestions = "off"

[local.big]
model = "big-model"
'''


def main():
    if not shutil.which('tmux'): return print('SKIP: tmux unavailable')
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    server.requests = []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-settings-', dir='/var/tmp') as directory:
        root = Path(directory)
        project, config = root / 'home/project', root / 'xdg/mycli/config.toml'
        project.mkdir(parents=True)
        config.parent.mkdir(parents=True)
        original = CONFIG % server.server_port
        config.write_text(original)
        config.chmod(0o600)
        env = {k: v for k, v in os.environ.items() if not k.startswith(('MYCLI_', 'TMUX'))}
        env.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
        # A private server: never the user's own tmux.
        socket = str(root / 'tmux.sock')

        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(): return tm('capture-pane', '-pt', 'main')

        def wait_for(text, gone=False):
            for _ in range(120):
                if (text in screen()) != gone: return
                time.sleep(.05)
            raise AssertionError(f'{"Still" if gone else "No"} {text!r}:\n{screen()}')

        def click(text):
            wait_for(text)
            for y, row in enumerate(screen().splitlines(), 1):
                if text in row:
                    x = row.index(text) + len(text) // 2 + 1
                    # What a terminal sends for a left click with SGR mouse reporting.
                    tm('send-keys', '-t', 'main', '-l', f'\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m')
                    time.sleep(.15)
                    return

        def command(text):
            tm('send-keys', '-t', 'main', '-l', text)
            tm('send-keys', '-t', 'main', 'Enter')

        def ask(text):
            count = len(server.requests)
            command(text)
            wait_for(f'ANSWER {count + 1}')
            time.sleep(.3)
            return server.requests[-1]

        tm('new-session', '-d', '-s', 'main', '-x', '120', '-y', '40', shlex.join([str(BINARY)]))
        try:
            wait_for('sandbox on')
            ask('FIRST QUESTION')
            command('/settings')
            click('Max turns')
            click(' + ')
            click('Sandbox')
            click('○ off')
            assert 'new conversation' not in screen()
            click('Apply  a')
            wait_for('/set network off')
            wait_for('network off (conversation kept)')
            assert tm('display-message', '-pt', 'main', '#{mouse_any_flag}').strip() == '0', 'mouse must be the terminal\'s again'
            assert config.read_text() == original
            request = ask('SECOND QUESTION')
            assert 'FIRST QUESTION' in json.dumps(request['messages'])
            command('/sandbox')
            wait_for('network off')
            print('PASS: clicks change this session only, the conversation and terminal mouse survive')

            command('/settings')
            click('○ beta')
            click('○ off')  # Set as default
            wait_for('starts a new conversation')
            click('Assistant')
            wait_for('Helper agents')
            click('○ medium')
            click('Apply and save')
            wait_for('Switched to beta')
            wait_for('Tools: Medium')
            request = ask('THIRD QUESTION')
            assert request['model'] == 'beta' and 'FIRST QUESTION' not in json.dumps(request['messages'])
            assert 'Edit' in [t['function']['name'] for t in request['tools']]
            assert config.read_text() == original.replace('"alpha"', '"beta"').replace('"simple"', '"medium"')
            assert (config.parent / 'config.toml.bak').read_text() == original
            assert config.stat().st_mode & 0o777 == 0o600
            print('PASS: saving edits only the changed values and keeps comments, backup and permissions')

            command('/settings')
            click('API keys')
            wait_for('Local server')
            assert 'TEST-SECRET' not in screen()
            tm('send-keys', '-t', 'main', 'C-c')
            wait_for('Settings unchanged')
            ask('FOURTH QUESTION')  # Ctrl+C closed the menu, not mycli
            command('/settings')
            click('beta ▾' if 'beta ▾' in screen() else '○ big')
            click('○ off')  # Set as default
            click('Apply  a')
            wait_for('Switched to big-model')
            assert 'default_profile = "local.big"' in config.read_text() and 'model = "beta"   # the fast one' in config.read_text()
            command('/quit')
            wait_for('Keep this session')
            tm('send-keys', '-t', 'main', '-l', 'n')
            tm('send-keys', '-t', 'main', 'Enter')
            for args, model in (([], 'big-model'), (['-m', 'alpha'], 'alpha')):
                server.requests.clear()
                subprocess.run([str(BINARY), *args, 'go'], cwd=project, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=20, check=True)
                assert server.requests[-1]['model'] == model
            print('PASS: a ticked default is saved, used at the next start, and yields to -m')
            print('PASS: keys are not shown; Ctrl+C only closes the menu')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, capture_output=True)
    server.shutdown()


if __name__ == '__main__':
    main()
