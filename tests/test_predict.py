#!/usr/bin/env python3
"""Typing predictions in a real terminal, on a private tmux server."""
import http.server
import io
import json
import os
import shutil
import subprocess
import tempfile
import threading
import time
from pathlib import Path

import test_settings
from test_sandbox import BINARY


class API(test_settings.API):
    """Answers prompts; for the question about the next prompt, what `suggest` says."""
    suggest = 'NONE'

    def do_POST(self):
        length = int(self.headers['Content-Length'])
        body = json.loads(self.rfile.read(length))
        if 'Predict the next message' not in str(body['messages'][-1]['content']):
            self.rfile = io.BytesIO(json.dumps(body).encode())
            self.headers.replace_header('Content-Length', str(len(self.rfile.getvalue())))
            return super().do_POST()
        self.server.asked.append(body)
        if API.suggest == 'HOLD':
            self.server.hold.wait(8)
            text = 'too late'
        else:
            text = API.suggest
        event = {'choices': [{'index': 0, 'delta': {'content': text}, 'finish_reason': 'stop'}]}
        try: self.reply('text/event-stream', ('data: ' + json.dumps(event) + '\n\ndata: [DONE]\n\n').encode())
        except OSError: self.server.dropped = True


def main():
    if not shutil.which('tmux'): return print('SKIP: tmux unavailable')
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    server.requests, server.asked, server.hold = [], [], threading.Event()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-predict-', dir='/var/tmp') as directory:
        root = Path(directory)
        project, config = root / 'home/project', root / 'xdg/mycli/config.toml'
        project.mkdir(parents=True)
        config.parent.mkdir(parents=True)
        config.write_text((test_settings.CONFIG % server.server_port).replace('suggestions = "off"', 'suggestions = "auto"'))
        config.chmod(0o600)
        (config.parent / 'history').write_text('#V2\nrun the hashcat benchmark\nplease run the hashcat benchmark\nonly zyxwvu once\n')
        env = {k: v for k, v in os.environ.items() if not k.startswith(('MYCLI_', 'TMUX', 'NO_COLOR'))}
        env.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
        socket = str(root / 'tmux.sock')

        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(*args): return tm('capture-pane', *args, '-pt', 'main')
        def send(text): tm('send-keys', '-t', 'main', '-l', text)
        def key(*names): tm('send-keys', '-t', 'main', *names)
        def line(): return [row for row in screen().splitlines() if row.startswith(' ›')][-1][3:]

        def shows(text):
            for _ in range(100):
                if line() == text: return
                time.sleep(.03)
            raise AssertionError(f'{line()!r} instead of {text!r}:\n{screen()}')

        def sent(count):
            for _ in range(100):
                if len(server.requests) >= count and 'working ·' not in screen(): break
                time.sleep(.05)
            time.sleep(.3)
            return server.requests[count - 1]['messages'][-1]['content']

        tm('new-session', '-d', '-s', 'main', '-x', '100', '-y', '30', str(BINARY))
        try:
            for _ in range(100):
                if ' ›' in screen(): break
                time.sleep(.05)
            time.sleep(.5)
            send('can you pl')
            shows('can you please')
            grey = next(row for row in screen('-e').splitlines() if 'can you' in row)
            assert 'can you pl\x1b[' in grey, repr(grey)
            key('Tab')
            send('run the ha')
            shows('can you please run the hashcat')
            key('Right')
            send('now')
            shows('can you please run the hashcat now')
            key('Enter')
            assert sent(1).endswith('can you please run the hashcat now')
            print('PASS: predictions from common English and own prompts; Tab and right arrow accept')

            send('write a python fun')
            shows('write a python function')
            tm('resize-window', '-t', 'main', '-x', '100', '-y', '20')
            time.sleep(.5)
            shows('write a python function')
            tm('resize-window', '-t', 'main', '-x', '14', '-y', '20')
            time.sleep(.5)
            tm('resize-window', '-t', 'main', '-x', '90', '-y', '25')
            time.sleep(.5)
            shows('write a python function')
            key('Left')
            shows('write a python fun')
            key('End')
            key('Enter')
            assert sent(2).endswith('write a python fun'), 'only what was typed is sent'
            assert 'python function' not in screen()
            print('PASS: predictions survive resizing, vanish when the cursor moves, and are never sent')

            API.suggest = '"now add some tests, please"'
            send('first')
            key('Enter')
            sent(3)
            shows('now add some tests, please')
            body, before = server.asked[-1], server.requests[-1]
            assert body['messages'][:len(before['messages'])] == before['messages'] and body.get('tools') == before.get('tools'), 'must share the prefix'
            tm('resize-window', '-t', 'main', '-x', '20', '-y', '20')
            time.sleep(.5)
            assert line().startswith('now add') and line().endswith('…'), screen()
            tm('resize-window', '-t', 'main', '-x', '90', '-y', '25')
            time.sleep(.5)
            shows('now add some tests, please')
            key('Enter')
            time.sleep(.3)
            assert len(server.requests) == 3, 'Enter alone must not send a suggestion'
            send('x')
            shows('x')
            key('BSpace')
            shows('now add some tests, please')
            key('Tab')
            send(' now')
            shows('now add some tests, please now')
            API.suggest = 'HOLD'
            key('Enter')
            assert sent(4).endswith('now add some tests, please now')
            assert 'Predict the next' not in json.dumps(server.requests), 'the question must stay out of the conversation'
            time.sleep(.3)
            asked = len(server.asked)
            send('typed meanwhile')
            time.sleep(.3)
            server.hold.set()
            time.sleep(.5)
            shows('typed meanwhile')
            key('C-u')
            time.sleep(.3)
            shows('')
            API.suggest = 'NONE'
            send('/set suggestions off')
            key('Enter')
            time.sleep(.6)
            send('fifth')
            key('Enter')
            sent(5)
            assert len(server.asked) == asked
            print('PASS: the next prompt is suggested, never sent by itself, and gives way to typing')

            for text in ('/hel', 'cat src/mai', 'only zyxw', 'main.pyth'):
                send(text)
                time.sleep(.2)
                shows(text)
                key('C-u')
            send('/he')
            key('Tab')
            time.sleep(.3)
            assert line().startswith('/help'), line()
            key('C-u')
            send('/set predictions off')
            key('Enter')
            time.sleep(.8)
            send('can you pl')
            time.sleep(.3)
            shows('can you pl')
            print('PASS: quiet in commands and paths; Tab still completes commands; can be switched off')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
