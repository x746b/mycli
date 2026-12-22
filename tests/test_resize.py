#!/usr/bin/env python3
"""Resize a real terminal in every state and compare what is on screen.

Uses a private tmux server; nothing touches the user's own terminals.
"""
import http.server
import json
import os
import re
import shutil
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from test_sandbox import BINARY

ANSWER = '''Some **prose** that is long enough to wrap on a narrow terminal but not on a wide one, really.

```python
def add(a, b):
    return a + b
```

| Name | Value |
|---|---|
| alpha | 1 |

END-OF-ANSWER
'''


class API(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_): pass

    def do_GET(self):
        body = json.dumps({'data': [{'id': name} for name in ('alpha', 'beta')]}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()

        def send(delta, finish=None):
            self.wfile.write(('data: ' + json.dumps({'choices': [{'index': 0, 'delta': delta, 'finish_reason': finish}]}) + '\n\n').encode())
            self.wfile.flush()

        last = body['messages'][-1]
        text = last['content'] if isinstance(last['content'], str) else json.dumps(last['content'])
        if last['role'] == 'user' and 'RUN' in text:
            send({'tool_calls': [{'index': 0, 'id': 'c1', 'type': 'function', 'function': {
                'name': 'Bash', 'arguments': json.dumps({'command': 'echo TOOL-OUTPUT ' + 'x' * 60})}}]}, 'tool_calls')
        elif last['role'] == 'user' and 'SLOW' in text:
            send({'reasoning_content': 'Thinking about this for a while, in a sentence that has to wrap somewhere.\n'})
            send({'content': 'FIRST-HALF\n\n'})
            self.server.gate.wait(20)
            send({'content': 'SECOND-HALF\n'}, 'stop')
        else:
            send({'content': ANSWER}, 'stop')
        self.wfile.write(b'data: [DONE]\n\n')


CONFIG = '''model = "alpha"
base_url = "http://127.0.0.1:%d/v1"
api_key = "test"
context_window = 32768
max_tokens = 2048
tool_tier = "simple"
suggestions = "off"
'''


def main():
    if not shutil.which('tmux'): return print('SKIP: tmux unavailable')
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    server.gate = threading.Event()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-resize-', dir='/var/tmp') as directory:
        root = Path(directory)
        project, config = root / 'home/project', root / 'xdg/mycli/config.toml'
        project.mkdir(parents=True)
        config.parent.mkdir(parents=True)
        config.write_text(CONFIG % server.server_port)
        env = {k: v for k, v in os.environ.items() if not k.startswith(('MYCLI_', 'TMUX'))}
        env.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
        socket = str(root / 'tmux.sock')

        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(): return tm('capture-pane', '-pt', 'main')
        def everything(): return tm('capture-pane', '-S', '-', '-pt', 'main')
        def send(text): tm('send-keys', '-t', 'main', '-l', text)

        def wait_for(text):
            for _ in range(150):
                if text in screen(): return
                time.sleep(.05)
            raise AssertionError(f'No {text!r}:\n{screen()}')

        def settled():
            """The output once it has stopped changing."""
            before = None
            for _ in range(60):
                time.sleep(.2)
                now = everything()
                if now == before: return now
                before = now
            raise AssertionError('the screen never settles')

        def resize(cols, rows):
            tm('resize-window', '-t', 'main', '-x', str(cols), '-y', str(rows))
            time.sleep(.3)
            return settled()

        def check(text, cols, rows, footer=True):
            """One header, one footer in the last rows, rules and boxes whole."""
            lines = text.splitlines()
            assert text.count('Session: ') == 1, text
            for line in lines:
                bare = line.strip()
                if re.fullmatch('─+', bare): assert len(bare) >= cols - 1, f'broken rule at {cols}x{rows}:\n{text}'
                if bare.startswith('╭'): assert bare.endswith('╮'), f'broken box at {cols}x{rows}:\n{text}'
                if bare.startswith('│ def'): assert bare.endswith('│'), f'broken box at {cols}x{rows}:\n{text}'
            if footer:
                last = screen().split('\n')[:rows]
                assert re.fullmatch('─+', last[-3]) and len(last[-3]) == cols, f'footer rule at {cols}x{rows}:\n{text}'
                assert last[-2] == '~/project' and last[-1].startswith('↑') and len(re.findall('^↑', text, re.M)) == 1, f'footer at {cols}x{rows}:\n{text}'

        tm('new-session', '-d', '-s', 'main', '-x', '110', '-y', '40', str(BINARY))
        try:
            wait_for('sandbox o')
            settled()
            for count in (1, 2):
                send('show me')
                tm('send-keys', '-t', 'main', 'Enter')
                for _ in range(100):
                    if everything().count('END-OF-ANSWER') == count: break
                    time.sleep(.05)
                settled()
            send('half typed')
            # The first redraw also removes what the shell left above mycli.
            settled()
            resize(109, 40)
            original = resize(110, 40)
            check(original, 110, 40)
            assert original.count('END-OF-ANSWER') == 2 and original.count('› show me') == 2 and original.count('› half typed') == 1, original
            for cols, rows in [(110, 20), (60, 40), (60, 12), (170, 45), (45, 30), (110, 60), (30, 10)]:
                text = resize(cols, rows)
                check(text, cols, rows)
                assert text.count('END-OF-ANSWER') == 2 and text.count('› half typed') == 1, f'{cols}x{rows}:\n{text}'
            assert resize(110, 40) == original
            print('PASS: shrinking, growing and going back leaves screen and scrollback as they were')

            resize(80, 4)  # no room for the footer
            assert resize(110, 40) == original
            for cols in range(108, 60, -4): tm('resize-window', '-t', 'main', '-x', str(cols), '-y', '30')
            assert resize(110, 40) == original
            # A wrapped line, edited in the middle after a change of height only.
            tm('send-keys', '-t', 'main', 'C-u')
            long = ' '.join(f'word{n}' for n in range(30))
            send(long)
            tm('send-keys', '-t', 'main', *['Left'] * 100)
            settled()
            resize(110, 25)
            send('INSERTED')
            text = resize(111, 25)
            joined = ''.join(line.rstrip('\n') for line in text.splitlines())
            assert long[:-100] + 'INSERTED' + long[-100:] in joined, text
            check(text, 111, 25)
            tm('send-keys', '-t', 'main', 'C-u')
            send('half typed')
            text = resize(110, 40)
            assert text == original, text
            send(' and more')
            wait_for('› half typed and more')
            tm('send-keys', '-t', 'main', 'C-u')
            print('PASS: a tiny window and a fast drag recover; the half-typed line can be edited')

            send('SLOW')
            tm('send-keys', '-t', 'main', 'Enter')
            wait_for('FIRST-HALF')
            text = resize(70, 30)
            check(text, 70, 30)
            assert text.count('FIRST-HALF') == 1 and 'SECOND-HALF' not in text and text.count('✻ Thought for') == 1
            server.gate.set()
            wait_for('SECOND-HALF')
            text = resize(100, 30)
            check(text, 100, 30)
            assert text.index('FIRST-HALF') < text.index('SECOND-HALF') and 'Thinking about this' not in text
            tm('send-keys', '-t', 'main', 'C-o')
            time.sleep(.5)
            text = settled()
            check(text, 100, 30)
            assert '│ Thinking about this for a while' in text
            tm('send-keys', '-t', 'main', 'C-o')
            print('PASS: resizing while the model answers')

            send('RUN')
            tm('send-keys', '-t', 'main', 'Enter')
            wait_for('approval required')
            for cols, rows in [(60, 25), (120, 35)]:
                text = resize(cols, rows)
                check(text, cols, rows)
                assert text.count('approval required') == 1 and len(re.findall(r'^ +Yes ', text, re.M)) == 1, text
            tm('send-keys', '-t', 'main', 'y')
            wait_for('⎿ ✓')
            time.sleep(.5)
            text = resize(90, 30)
            check(text, 90, 30)
            assert text.count('echo TOOL-OUTPUT') == 1 and 'enter confirm' not in text and '⎿ ✓' in text
            print('PASS: resizing an open approval dialog, and the finished one')

            send('/model')
            tm('send-keys', '-t', 'main', 'Enter')
            wait_for('▸ alpha')
            text = resize(70, 20)
            check(text, 70, 20)
            assert text.count('▸ alpha') == 1
            tm('send-keys', '-t', 'main', 'Down')
            time.sleep(.2)
            tm('send-keys', '-t', 'main', 'Escape')
            time.sleep(.3)
            assert '▸' not in settled()
            send('/settings')
            tm('send-keys', '-t', 'main', 'Enter')
            wait_for('Cancel')
            tm('resize-window', '-t', 'main', '-x', '100', '-y', '35')
            time.sleep(.5)
            assert 'Cancel' in screen()
            tm('send-keys', '-t', 'main', 'Escape')
            wait_for('Settings unchanged')
            text = settled()
            check(text, 100, 35)
            assert text.count('› /settings') == 1
            print('PASS: resizing a picker and the settings menu')

            send('/clear')
            tm('send-keys', '-t', 'main', 'Enter')
            time.sleep(.4)
            text = resize(80, 30)
            assert 'END-OF-ANSWER' not in text and text.count('›') == 1, text
            print('PASS: /clear stays cleared')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
