#!/usr/bin/env python3
"""Clicked file links inside herdr, with a private herdr server and home.

herdr runs in a private tmux, which passes the bytes of a Ctrl+click on. The
editor is a script that records its arguments. Nothing touches the user's herdr.
"""
import os
import re
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from test_sandbox import BINARY


def main():
    herdr = shutil.which('herdr')
    if not herdr or not shutil.which('tmux'): return print('SKIP: herdr or tmux unavailable')
    with tempfile.TemporaryDirectory(prefix='mycli-herdr-', dir='/var/tmp') as directory:
        root = Path(directory)
        home, project, tools = root / 'home', root / 'home/project', root / 'bin'
        for path in (project / 'src', tools, root / 'cfg/mycli', root / 'cfg/herdr', root / 'run'): path.mkdir(parents=True)
        (root / 'run').chmod(0o700)
        (project / 'src/main.rs').write_text('fn main() {}\n')
        (project / 'read me.md').write_text('# Opened in a tab\n\nSome text.\n')
        # Only the fake editor: never start a program on the user's desktop.
        for name in ('subl', 'notify-send', 'xdg-open', 'xdg-mime', 'konsole', 'krusader'):
            (tools / name).write_text(f'#!/bin/sh\necho "{name} $@" >> {root}/opened\n')
            (tools / name).chmod(0o755)
        (root / 'cfg/herdr/config.toml').write_text('onboarding = false\n')
        (root / 'cfg/mycli/config.toml').write_text('[open]\nfile = ["subl", "{target}"]\n')
        env = {'HOME': str(home), 'XDG_CONFIG_HOME': str(root / 'cfg'), 'XDG_DATA_HOME': str(root / 'data'), 'XDG_STATE_HOME': str(root / 'state'),
               'XDG_RUNTIME_DIR': str(root / 'run'), 'PATH': f'{tools}:{Path(herdr).parent}:/usr/bin:/bin', 'TERM': 'xterm-256color', 'SHELL': '/bin/sh', 'LANG': 'C.UTF-8'}
        socket = str(root / 'tmux.sock')

        def run(*args): return subprocess.run(args, env=env, cwd=project, text=True, capture_output=True, timeout=20)
        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(): return tm('capture-pane', '-pt', 'main')
        def opened(): return (root / 'opened').read_text() if (root / 'opened').exists() else ''

        def wait_for(check, what):
            for _ in range(200):
                if check(): return
                time.sleep(.03)
            raise AssertionError(f'No {what}:\n{screen()}\nopened: {opened()}\n{run(herdr, "plugin", "log", "list").stdout[-1500:]}')

        def click(text):
            """Ctrl+click on the last place that shows `text`."""
            rows = screen().split('\n')
            row = max(i for i, line in enumerate(rows) if text in line)
            column = rows[row].index(text) + 2
            for end in 'Mm': tm('send-keys', '-t', 'main', '-H', *(f'{byte:02x}' for byte in f'\x1b[<16;{column + 1};{row + 1}{end}'.encode()))

        for _ in range(2):  # Again, as after moving mycli.
            done = run(str(BINARY), '--setup-links')
            assert done.returncode == 0 and 'Linked the herdr plugin' in done.stdout, done
        assert '1 plugin installed' in run(herdr, 'plugin', 'list').stdout, run(herdr, 'plugin', 'list')
        tm('new-session', '-d', '-s', 'main', '-x', '120', '-y', '40', herdr)
        try:
            wait_for(lambda: re.search(r'[$#] ?', screen()), 'shell in herdr')
            time.sleep(.5)
            link = lambda path, query='': f'mycli://open{project}/{path.replace(" ", "%20")}{query}'
            page = root / 'page'
            page.write_text(''.join(f'\x1b]8;;{url}\x1b\\{label}\x1b]8;;\x1b\\\n' for url, label in (
                (link('src/main.rs', '?line=1&col=4&konsole=%3A1.61%2FWindows%2F1'), 'CODE-LINK'), (link('read me.md'), 'NOTE-LINK'), (link('gone.rs'), 'GONE-LINK'))))
            tm('send-keys', '-t', 'main', f'clear; cat {page}', 'Enter')
            wait_for(lambda: 'GONE-LINK' in screen() and 'cat ' not in screen(), 'links')
            click('CODE-LINK')
            wait_for(lambda: f'subl {project}/src/main.rs:1:4' in opened(), 'editor')
            print('PASS: ctrl+click opens a file at its line')
            click('NOTE-LINK')
            wait_for(lambda: 'Opened in a tab' in screen() and 'CODE-LINK' not in screen(), 'markdown in a herdr tab')
            assert 'konsole' not in opened(), opened()
            tm('send-keys', '-t', 'main', 'q')
            wait_for(lambda: 'CODE-LINK' in screen() and 'Opened in a tab' not in screen(), 'the first tab again')
            print('PASS: markdown opens in a herdr tab, which closes with the reader')
            click('GONE-LINK')
            wait_for(lambda: 'notify-send' in opened(), 'message about a missing file')
            assert opened().count('subl') == 1, opened()
            print('PASS: a missing file is reported, nothing is started')
        finally:
            run(herdr, 'server', 'stop')
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
