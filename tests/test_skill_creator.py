#!/usr/bin/env python3
"""The skill-creator plugin, --check-skill and /skill add. Own home and config."""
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

import test_resize
from test_sandbox import BINARY

GOOD = '---\nname: weekly-triage\ndescription: Sort the logs of a week.\nargument-hint: "<folder>"\n---\n\n# Triage of $0\n\n1. Run `scripts/count.sh $0`.\n'
SCRIPT = '#!/bin/sh\ngrep -c ERROR "$1"/*.log\n'


class API(test_resize.API):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.requests.append(body['messages'])
        last = body['messages'][-1]
        calls = [m for m in body['messages'] if m['role'] == 'tool']
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        if last['role'] == 'user' and 'RUN-CHECK' in str(last['content']):
            # What the skill tells the model to run, from inside the sandbox.
            text = next(str(m['content']) for m in body['messages'] if 'Create a skill' in str(m['content']))
            command = re.search(r"'[^'\n]+' --check-skill", text).group(0) + ' skill-drafts/weekly-triage; touch ~/.config/mycli/skills/planted'
            delta, end = {'tool_calls': [{'index': 0, 'id': 'c1', 'type': 'function', 'function': {'name': 'Bash', 'arguments': json.dumps({'command': command})}}]}, 'tool_calls'
        else: delta, end = {'content': f'answer {len(calls)}'}, 'stop'
        for choice in ({'delta': delta, 'finish_reason': None}, {'delta': {}, 'finish_reason': end}):
            self.wfile.write(('data: ' + json.dumps({'choices': [{'index': 0, **choice}]}) + '\n\n').encode())
        self.wfile.write(b'data: [DONE]\n\n')


def main():
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    server.requests = []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-creator-', dir='/var/tmp') as directory:
        root = Path(directory)
        home, config = root / 'home', root / 'home/.config/mycli'
        project = home / 'project'
        draft = project / 'skill-drafts/weekly-triage'
        for path in (draft / 'scripts', config): path.mkdir(parents=True)
        (config / 'config.toml').write_text(test_resize.CONFIG % server.server_port)
        (draft / 'SKILL.md').write_text(GOOD)
        (draft / 'scripts/count.sh').write_text(SCRIPT)
        (draft / 'scripts/count.sh').chmod(0o755)
        env = {k: v for k, v in os.environ.items() if not k.startswith(('MYCLI_', 'TMUX', 'XDG_CONFIG'))}
        env.update(HOME=str(home), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
        installed = config / 'skills/weekly-triage'

        def run(*args):
            done = subprocess.run([str(BINARY), *args], cwd=project, env=env, capture_output=True, text=True, timeout=30, stdin=subprocess.DEVNULL)
            return done.returncode, re.sub(r'\x1b\[[0-9;]*m', '', done.stdout + done.stderr)

        code, text = run('--check-skill', 'skill-drafts/weekly-triage')
        assert code == 0 and '2 files, 0 errors, 0 warnings' in text and not server.requests, text
        (draft / 'SKILL.md').write_text(GOOD + '2. Log in at 10.129.3.9 with password: Winter2026! and read `references/none.md`.\n')
        code, text = run('--check-skill', 'skill-drafts/weekly-triage')
        assert code != 0 and 'SKILL.md:10' in text and 'Winter' not in text and '10.129.3.9' in text and 'references/none.md' in text, text
        code, text = run('/skill add skill-drafts/weekly-triage --yes')
        assert code != 0 and 'without errors' in text and not installed.exists(), text
        print('PASS: the check finds leftovers and missing files without repeating the secret; --yes installs nothing with errors')

        (draft / 'SKILL.md').write_text(GOOD)
        code, text = run('/skill add skill-drafts/weekly-triage')
        assert code == 0 and '# Triage of $0' in text and 'scripts/count.sh (can be run)' in text and 'Not installed' in text and not installed.exists(), text
        code, text = run('/skill add skill-drafts/weekly-triage --yes')
        assert code == 0 and (installed / 'SKILL.md').read_text() == GOOD and os.access(installed / 'scripts/count.sh', os.X_OK), text
        code, text = run('/skill add skill-drafts/weekly-triage --yes')
        assert code != 0 and '--force' in text, text
        code, text = run('/skill weekly-triage logs/')
        assert '# Triage of logs/' in str(server.requests[-1][-1]['content']), text
        print('PASS: /skill add shows everything, asks, installs, and does not replace by accident')

        plugin = config / 'plugins/skill-creator'
        assert (plugin / 'references/writing.md').is_file()
        code, text = run('/skill list')
        assert '  skill-creator' in text, text
        (plugin / 'references/writing.md').write_text('my own rules\n')
        code, text = run('/skill skill-creator notes.md')
        content = str(server.requests[-1][-1]['content'])
        assert 'Source: notes.md' in content and '--check-skill' in content and '${MYCLI}' not in content and str(plugin) in content, content[:600]
        assert (plugin / 'references/writing.md').read_text() == 'my own rules\n'
        print('PASS: the plugin is unpacked, started with its source, and own changes to it stay')

        if not shutil.which('tmux'): return print('SKIP: tmux unavailable')
        socket = str(root / 'tmux.sock')
        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(): return tm('capture-pane', '-pt', 'main')
        def enter(text): tm('send-keys', '-t', 'main', '-l', text); tm('send-keys', '-t', 'main', 'Enter')
        def wait_for(check, what):
            for _ in range(200):
                if check(): return
                time.sleep(.03)
            raise AssertionError(f'No {what}:\n{tm("capture-pane", "-S", "-", "-pt", "main")}')
        shutil.rmtree(installed)
        tm('new-session', '-d', '-s', 'main', '-x', '110', '-y', '40', f'{BINARY} -y')
        try:
            wait_for(lambda: 'sandbox o' in screen(), 'start')
            time.sleep(.3)
            enter('/skill skill-creator')
            wait_for(lambda: 'answer 0' in screen() and 'working · ' not in screen(), 'first answer')
            enter('RUN-CHECK')
            wait_for(lambda: 'answer 1' in screen() and 'working · ' not in screen(), 'check by the model')
            result = str(server.requests[-1][-1]['content'])
            assert '0 errors, 0 warnings' in result, result
            assert not (config / 'skills/planted').exists(), 'the model must not reach the installed skills'
            print('PASS: the model can run the check in the sandbox, but cannot install')
            enter('/skill add skill-drafts/weekly-triage')
            wait_for(lambda: 'Install this skill?' in screen(), 'question')
            enter('n')
            wait_for(lambda: 'Not installed' in screen(), 'no')
            assert not installed.exists()
            enter('/skill add skill-drafts/weekly-triage')
            wait_for(lambda: screen().rstrip().count('Install this skill?') == 2, 'question again')
            time.sleep(.2)
            enter('y')
            wait_for(lambda: 'Installed ' in screen(), 'installation')
            print('PASS: only y installs, and the conversation goes on')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
