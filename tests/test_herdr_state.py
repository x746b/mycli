#!/usr/bin/env python3
"""What herdr knows about mycli: idle, working, blocked, gone, and resuming.

A private herdr server with its own home and a mock model at gates. Nothing
touches the user's herdr.
"""
import http.server
import json
import os
import shutil
import subprocess
import tempfile
import threading
import time
from pathlib import Path

import test_resize
from test_sandbox import BINARY


class API(test_resize.API):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        last = body['messages'][-1]
        self.server.gate.acquire(timeout=20)
        delta, end = {'content': 'ANSWER'}, 'stop'
        if last['role'] == 'user' and 'RUN' in str(last['content']):
            delta, end = {'tool_calls': [{'index': 0, 'id': 'c1', 'type': 'function', 'function': {'name': 'Bash', 'arguments': '{"command": "echo hi"}'}}]}, 'tool_calls'
        for choice in ({'delta': delta, 'finish_reason': None}, {'delta': {}, 'finish_reason': end}):
            self.wfile.write(('data: ' + json.dumps({'choices': [{'index': 0, **choice}]}) + '\n\n').encode())
        self.wfile.write(b'data: [DONE]\n\n')


def main():
    herdr = shutil.which('herdr')
    if not herdr or not shutil.which('tmux'): return print('SKIP: herdr or tmux unavailable')
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    server.gate = threading.Semaphore(0)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-hstate-', dir='/var/tmp') as directory:
        root = Path(directory)
        project, tools = root / 'home/project', root / 'bin'
        for path in (project, tools, root / 'cfg/mycli', root / 'cfg/herdr', root / 'run'): path.mkdir(parents=True)
        (root / 'run').chmod(0o700)
        # By its name, as herdr starts it again.
        (tools / 'mycli').symlink_to(BINARY)
        (root / 'cfg/herdr/config.toml').write_text('onboarding = false\n')
        (root / 'cfg/mycli/config.toml').write_text(test_resize.CONFIG % server.server_port)
        env = {'HOME': str(root / 'home'), 'XDG_CONFIG_HOME': str(root / 'cfg'), 'XDG_DATA_HOME': str(root / 'data'), 'XDG_STATE_HOME': str(root / 'state'),
               'XDG_RUNTIME_DIR': str(root / 'run'), 'PATH': f'{tools}:{Path(herdr).parent}:/usr/bin:/bin', 'TERM': 'xterm-256color', 'SHELL': '/bin/sh', 'LANG': 'C.UTF-8',
               'NO_PROXY': '127.0.0.1', 'no_proxy': '127.0.0.1'}
        socket = str(root / 'tmux.sock')

        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(): return tm('capture-pane', '-pt', 'main')
        def key(*names): tm('send-keys', '-t', 'main', *names)
        def enter(text): key('-l', text); key('Enter')

        def agents():
            done = subprocess.run([herdr, 'agent', 'list'], env=env, capture_output=True, text=True, timeout=10)
            return json.loads(done.stdout)['result']['agents'] if done.returncode == 0 and done.stdout.startswith('{') else []
        def state(): return [(a['agent'], a['agent_status']) for a in agents()]

        def wait_for(check, what, seconds=8):
            until = time.time() + seconds
            while time.time() < until:
                if check(): return
                time.sleep(.05)
            raise AssertionError(f'No {what}: {agents()}\n{screen()}')

        def ready(status): return state() == [('mycli', status)]

        tm('new-session', '-d', '-s', 'main', '-x', '130', '-y', '40', herdr)
        try:
            wait_for(lambda: '$' in screen(), 'shell in herdr')
            time.sleep(.5)
            # Another agent that runs mycli in a terminal of its own.
            enter("script -qc mycli /dev/null")
            wait_for(lambda: 'sandbox o' in screen(), 'nested mycli')
            time.sleep(1)
            assert state() == [], state()
            enter('/exit'); time.sleep(.5); enter('n'); time.sleep(.8)
            print('PASS: a mycli below another program does not speak for the pane')

            enter('clear; mycli')
            wait_for(lambda: 'sandbox o' in screen(), 'mycli')
            wait_for(lambda: ready('idle'), 'idle')
            enter('RUN it')
            wait_for(lambda: ready('working'), 'working')
            server.gate.release()
            wait_for(lambda: 'esc deny' in screen() and ready('blocked'), 'blocked at the question')
            key('y')
            wait_for(lambda: ready('working'), 'working again')
            server.gate.release()
            # herdr says "done" until the pane was looked at.
            wait_for(lambda: state() in ([('mycli', 'idle')], [('mycli', 'done')]), 'ready again')
            print('PASS: herdr knows when mycli is idle, works, or waits for a decision')

            sessions = lambda: {p.name for p in (root / 'cfg/mycli/sessions').iterdir()}
            before = sessions()
            subprocess.run([herdr, 'server', 'stop'], env=env, capture_output=True, timeout=15)
            wait_for(lambda: subprocess.run(['tmux', '-S', socket, 'has-session'], env=env, capture_output=True).returncode != 0, 'end of herdr')
            tm('new-session', '-d', '-s', 'main', '-x', '130', '-y', '40', herdr)
            wait_for(lambda: 'ANSWER' in screen() and 'RUN it' in screen(), 'the same conversation after a restart', 15)
            wait_for(lambda: state() and state()[0][0] == 'mycli', 'mycli in the sidebar again')
            assert sessions() == before, 'a new session instead of the old one'
            print('PASS: after a restart of herdr the session is back in its pane')

            enter('/exit')
            time.sleep(.5)
            enter('y')
            wait_for(lambda: state() == [], 'release')
            print('PASS: leaving mycli gives the pane back')
        finally:
            subprocess.run([herdr, 'server', 'stop'], env=env, capture_output=True, timeout=15)
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
