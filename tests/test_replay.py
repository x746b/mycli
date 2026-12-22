#!/usr/bin/env python3
"""A resumed conversation looks like it did when it took place.

Uses a private tmux server and the mock model of test_live.py.
"""
import difflib
import http.server
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import test_live
import test_resize
from test_sandbox import BINARY


def main():
    if not shutil.which('tmux'): return print('SKIP: tmux unavailable')
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), test_live.API)
    server.gate, server.at = threading.Semaphore(0), ''
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-replay-', dir='/var/tmp') as directory:
        root = Path(directory)
        project, config = root / 'home/project', root / 'xdg/mycli/config.toml'
        project.mkdir(parents=True)
        config.parent.mkdir(parents=True)
        config.write_text((test_resize.CONFIG % server.server_port).replace('"simple"', '"medium"').replace('32768', '131072'))
        env = {k: v for k, v in os.environ.items() if not k.startswith(('MYCLI_', 'TMUX'))}
        env.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
        socket = str(root / 'tmux.sock')

        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(): return tm('capture-pane', '-pt', 'main')
        def everything(): return tm('capture-pane', '-S', '-', '-pt', 'main')
        def key(*names): tm('send-keys', '-t', 'main', *names)
        def enter(text): tm('send-keys', '-t', 'main', '-l', text); key('Enter')
        def go(count=1):
            for _ in range(count): server.gate.release()

        def wait_for(check, what):
            for _ in range(250):
                if check(): return
                time.sleep(.03)
            raise AssertionError(f'No {what}:\n{screen()}')

        def start(*args):
            tm('new-session', '-d', '-s', 'main', '-x', '100', '-y', '40', str(BINARY), *args)
            wait_for(lambda: '\n ›' in screen() and 'sandbox o' in everything(), 'prompt')
            time.sleep(.5)

        def leave():
            enter('/quit')
            wait_for(lambda: 'Keep this session' in screen(), 'question')
            key('Enter')
            for _ in range(100):
                if subprocess.run(['tmux', '-S', socket, 'has-session', '-t', 'main'], env=env, stderr=subprocess.DEVNULL).returncode: return
                time.sleep(.05)
            raise AssertionError('mycli does not exit')

        def conversation():
            """From the first prompt to the last output, without times."""
            text = everything()
            text = text[text.index(' › CODE'):text.rindex('\n ›')]
            text = re.sub(r' · [\d.]+m?s\b| for \d+s\b', '', text)
            text = re.sub(r'\n  Resumed .*', '', text)
            return re.sub(r'\n{2,}', '\n\n', re.sub(r'\n─+\s*$', '', text)).rstrip()

        try:
            start()
            go(3)
            enter('CODE please')
            wait_for(lambda: 'END-OF-CODE' in screen() and 'working ·' not in screen(), 'answer')
            go(5)
            enter('WRITE them')
            for name, reply in (('one.py', 'y'), ('two.py', 'n')):
                wait_for(lambda: 'enter confirm' in screen() and name in screen().split('╭')[-1], f'question for {name}')
                key(reply)
                time.sleep(.4)
            wait_for(lambda: 'TOOL-DONE' in screen() and 'working ·' not in screen(), 'end of the writes')
            go(3)
            enter('PLAN it')
            wait_for(lambda: 'PLAN-END' in screen() and 'working ·' not in screen(), 'end of the plan')
            enter('CODE again')
            wait_for(lambda: 'still in the mid' in screen().split('CODE again')[-1], 'start of an answer')
            time.sleep(.3)
            key('Escape')
            wait_for(lambda: 'interrupted' in screen() and 'working ·' not in screen(), 'interruption')
            time.sleep(.3)
            before = conversation()
            leave()

            start('--resume', 'latest')
            after = conversation()
            if '--show' in sys.argv: print(everything())
            assert after == before, '\n'.join(difflib.unified_diff(before.splitlines(), after.splitlines(), 'before', 'resumed', lineterm='', n=2))
            assert all(text in after for text in ('line 59', '✻ Thought · ctrl+o', '⎿ ✗ Write failed', '▸ step 3', '✘ interrupted'))
            key('C-o')
            time.sleep(.6)
            assert 'Thought number 7.' in everything()
            key('C-o')
            time.sleep(.6)
            tm('resize-window', '-t', 'main', '-x', '70', '-y', '30')
            time.sleep(.5)
            tm('resize-window', '-t', 'main', '-x', '100', '-y', '40')
            time.sleep(.5)
            assert conversation() == before
            print('PASS: --resume shows the conversation as it was; ctrl+o and resizing work on it')
            leave()

            start()
            enter('/sessions')
            wait_for(lambda: '▸' in screen(), 'picker')
            key('Enter')
            wait_for(lambda: 'Resumed ' in screen(), 'resumed session')
            time.sleep(.4)
            assert conversation() == before
            key('C-t')
            wait_for(lambda: 'result ' in screen(), 'tool output viewer')
            key('q')
            print('PASS: the session picker shows it, too; ctrl+t opens its tool output')

            piped = subprocess.run([str(BINARY), '--resume', 'latest'], input='/quit\n', cwd=project, env=env, capture_output=True, text=True, timeout=20)
            assert 'line 59' not in piped.stdout + piped.stderr
            print('PASS: nothing is replayed into a pipe')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
