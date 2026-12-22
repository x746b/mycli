#!/usr/bin/env python3
"""What is on screen while the model is still answering.

The mock model waits at gates, so every state can be looked at in peace. Uses a
private tmux server; nothing touches the user's own terminals.
"""
import difflib
import http.server
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import test_resize
from test_sandbox import BINARY

CODE = ''.join(f'value_{n} = {n}  # line {n}\n' for n in range(60))


class API(test_resize.API):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()

        def send(delta, finish=None):
            self.wfile.write(('data: ' + json.dumps({'choices': [{'index': 0, 'delta': delta, 'finish_reason': finish}]}) + '\n\n').encode())
            self.wfile.flush()

        def say(text):
            for piece in re.findall(r'\S+\s*|\s+', text): send({'content': piece})

        def gate(name):
            self.server.at = name
            self.server.gate.acquire(timeout=20)

        last = body['messages'][-1]
        text = last['content'] if isinstance(last['content'], str) else json.dumps(last['content'])
        if last['role'] != 'user':
            say('TOOL-DONE\n')
        elif 'CODE' in text:
            say('Here it comes, still in the mid')
            gate('prose')
            say('dle of a line.\n\n```python\n' + CODE[:CODE.index('value_40')] + 'value_40 = ')
            gate('code')
            say(CODE[CODE.index('value_40') + 11:] + '```\n\n| Name | Value |\n|---|---|\n| alpha | 1 |\n| be')
            gate('table')
            say('ta | 2 |\n\nEND-OF-CODE\n')
        elif 'RUN' in text:
            gate('silent')
            send({'tool_calls': [{'index': 0, 'id': 'c1', 'type': 'function', 'function': {
                'name': 'Bash', 'arguments': json.dumps({'command': 'echo TOOL-OUTPUT'})}}]})
            send({}, 'tool_calls')
            self.wfile.write(b'data: [DONE]\n\n')
            return
        send({}, 'stop')
        self.wfile.write(b'data: [DONE]\n\n')


def main():
    if not shutil.which('tmux'): return print('SKIP: tmux unavailable')
    show = '--show' in sys.argv
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    server.gate, server.at = threading.Semaphore(0), ''
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-live-', dir='/var/tmp') as directory:
        root = Path(directory)
        project, config = root / 'home/project', root / 'xdg/mycli/config.toml'
        project.mkdir(parents=True)
        config.parent.mkdir(parents=True)
        config.write_text(test_resize.CONFIG % server.server_port)
        env = {k: v for k, v in os.environ.items() if not k.startswith(('MYCLI_', 'TMUX'))}
        env.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
        socket = str(root / 'tmux.sock')

        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(): return tm('capture-pane', '-pt', 'main')
        def everything(): return tm('capture-pane', '-S', '-', '-pt', 'main')
        def send(text): tm('send-keys', '-t', 'main', '-l', text)
        def enter(text): send(text); tm('send-keys', '-t', 'main', 'Enter')

        def wait_for(check, what):
            for _ in range(200):
                if check(): return
                time.sleep(.03)
            raise AssertionError(f'No {what}:\n{screen()}')

        def at(name):
            """The screen while the model waits at a gate."""
            wait_for(lambda: server.at == name, f'gate {name}')
            time.sleep(.25)
            text = screen()
            if show: print(f'━━━ {name}\n{text.rstrip()}')
            return text

        def go(): server.gate.release()

        def dock(text, typed=''):
            """Clock, rule, input line, then the footer: nothing between or after."""
            rows = text.rstrip('\n').split('\n')
            line = next(i for i in range(len(rows) - 1, -1, -1) if rows[i].startswith(' ›'))
            assert rows[line].rstrip() == f' › {typed}'.rstrip(), text
            assert re.fullmatch('─+', rows[line - 1]), text
            assert text.count('working · ') == 1 or 'enter confirm' in text, text
            assert rows[-1].startswith('↑') and re.fullmatch('─+', rows[-3]), text
            return rows, line

        tm('new-session', '-d', '-s', 'main', '-x', '100', '-y', '40', str(BINARY))
        try:
            wait_for(lambda: 'sandbox o' in screen(), 'start')
            time.sleep(.3)
            enter('CODE please')
            text = at('prose')
            assert 'Here it comes, still in the mid' in text and 'working · ' in text
            dock(text)
            send('typed ahead')
            wait_for(lambda: '› typed ahead' in screen(), 'typed text')
            go()
            text = at('code')
            assert 'line 39' in text and 'value_40 =' in text and 'line 41' not in text
            rows, line = dock(text, 'typed ahead')
            assert line == len(rows) - 4, 'the input line must sit on the footer:\n' + text
            print('PASS: prose and code show up while they are written; typing ahead is visible')

            tm('resize-window', '-t', 'main', '-x', '70', '-y', '30')
            time.sleep(.5)
            text = everything()
            assert text.count('line 39') == 1 and text.count('value_40') == 1 and text.count('line 0\n') <= 1 and text.count('working · ') == 1, text
            dock(screen(), 'typed ahead')
            tm('resize-window', '-t', 'main', '-x', '100', '-y', '40')
            time.sleep(.5)
            go()
            text = at('table')
            assert 'alpha' in text and 'be' not in text[text.index('alpha'):text.index('working')], text
            go()
            wait_for(lambda: 'END-OF-CODE' in screen() and 'working · ' not in screen(), 'end of the answer')
            wait_for(lambda: '› typed ahead' in screen(), 'typed text in the editor')
            text = everything()
            for n in range(60): assert len(re.findall(rf'line {n}\b', text)) == 1, f'line {n}:\n{text}'
            rows = screen().rstrip('\n').split('\n')
            assert rows[-4].startswith(' › typed ahead'), 'the input line left the footer:\n' + screen()
            assert text.count('beta') == 1 and text.count('╭─ python') == 1 and text.count('working') == 0
            tm('resize-window', '-t', 'main', '-x', '99', '-y', '40')
            time.sleep(.5)
            tm('resize-window', '-t', 'main', '-x', '100', '-y', '40')
            time.sleep(.5)
            # Blank rows above the input line keep it in place; they are not output.
            text, again = (re.sub(r'\n+(─+\n › typed)', r'\n\n\1', t) for t in (text, everything()))
            assert again.rstrip() == text.rstrip(), 'streamed and redrawn output differ:\n' + '\n'.join(difflib.unified_diff(text.splitlines(), again.splitlines(), lineterm='', n=2))
            print('PASS: resize while code streams; streamed and redrawn output are the same')

            tm('send-keys', '-t', 'main', 'C-u')
            enter('RUN it')
            at('silent')
            wait_for(lambda: 'working · 2s' in screen(), 'a running clock')
            send('y')  # Typed before the question: must not answer it.
            go()
            wait_for(lambda: 'enter confirm' in screen(), 'question')
            time.sleep(.3)
            text = screen()
            if show: print(f'━━━ approval\n{text.rstrip()}')
            dock(text, 'y')
            for rows in ('6', '3', '40'):
                tm('resize-window', '-t', 'main', '-x', '100', '-y', rows)
                time.sleep(.4)
                assert ' Yes ' in screen(), f'the question is hidden with {rows} rows:\n{screen()}'
            tm('send-keys', '-t', 'main', 'Right')
            tm('send-keys', '-t', 'main', 'Left')
            tm('send-keys', '-t', 'main', 'Enter')
            wait_for(lambda: 'TOOL-DONE' in screen() and 'working' not in screen(), 'tool result')
            text = everything()
            if show: print(f'━━━ done\n{screen().rstrip()}')
            assert 'enter confirm' not in text and text.count('✓ allowed') == 1 and text.count('⎿ ✓') == 1
            print('PASS: the clock runs in silence; early keys never answer an approval')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
