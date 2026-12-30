#!/usr/bin/env python3
"""Import of a Claude Code skill, with a mock model that also makes mistakes.

Single-shot runs and one in a private tmux. Own home and configuration.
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

import test_resize
from test_sandbox import BINARY

SKILL = '''---
name: release
description: Release with mcp__ci__run
argument-hint: <version>
---

# Release

1. Load `mcp__ci__run` with ToolSearch, then call it for $ARGUMENTS. Never release twice.
2. Arm the **build Monitor** and read `references/more.md`.
'''
MORE = 'Events arrive as notifications from the Monitor. Only then go on.\n'


class API(test_resize.API):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.requests.append(body)
        system, question = body['messages'][0]['content'], str(body['messages'][-1]['content'])
        if 'You compare two versions' in system: text = 'SAME'
        elif 'ToolSearch, then' in question and 'was rejected' not in question:
            text = '<translated>\n1. Call `run` for $ARGUMENTS with /etc/other.\n</translated>'
        elif 'ToolSearch, then' in question: text = '<translated>\n1. Call `run` for $ARGUMENTS. Never release twice.\n</translated>'
        elif 'You adapt one passage' in system:
            if self.server.slow: self.server.gate.wait(20)
            text = '<translated>\nCall BackgroundWait for the next event of the watch. Only then go on.\n</translated>'
        else: text = 'plain answer'
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        try:
            for choice in ({'delta': {'content': text}, 'finish_reason': None}, {'delta': {}, 'finish_reason': 'stop'}):
                self.wfile.write(('data: ' + json.dumps({'choices': [{'index': 0, **choice}]}) + '\n\n').encode())
            self.wfile.write(b'data: [DONE]\n\n')
        except BrokenPipeError: pass


def main():
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    server.requests, server.slow, server.gate = [], False, threading.Event()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-import-', dir='/var/tmp') as directory:
        root = Path(directory)
        home, project, config = root / 'home', root / 'home/project', root / 'xdg/mycli'
        source = home / '.claude/skills/release'
        for path in (project, config, source / 'references', home / '.claude/skills/.trash/old'): path.mkdir(parents=True)
        (source / 'SKILL.md').write_text(SKILL)
        (source / 'references/more.md').write_text(MORE)
        (home / '.claude/skills/.trash/old/SKILL.md').write_text('Deleted')
        (config / 'config.toml').write_text(test_resize.CONFIG % server.server_port)
        # A catalog from before the importer, as most users have.
        (config / 'skills-internal.toml').write_text('version=1\n[skills.echo]\ndescription="Echo"\nprompt="Echo $ARGUMENTS"\n')
        env = {k: v for k, v in os.environ.items() if not k.startswith(('MYCLI_', 'TMUX'))}
        env.update(HOME=str(home), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
        installed = config / 'skills/release'

        def run(prompt):
            done = subprocess.run([str(BINARY), prompt], cwd=project, env=env, capture_output=True, text=True, timeout=30, stdin=subprocess.DEVNULL)
            return done.returncode, re.sub(r'\x1b\[[0-9;]*m', '', done.stdout + done.stderr)

        code, text = run('/skill list')
        assert 'skill-importer' in text and 'echo' in text and 'release' not in text and 'Deleted' not in text, text
        print('PASS: Claude Code folders are not offered; the importer is there with an older catalog, too')

        code, text = run('/skill skill-importer release --check')
        assert code == 0 and '2 for the model' in text and 'SKILL.md:9 · ToolSearch' in text and 'MCP server ci, which is not switched on' in text, text
        assert not server.requests and not installed.exists()
        print('PASS: --check needs no model and writes nothing')

        code, text = run('/skill skill-importer release')
        assert code == 0 and '✓ 2/2' in text and 'Not installed' in text and not installed.exists(), text
        assert '- 1. Load `mcp__ci__run` with ToolSearch' in text and '+ 1. Call `run` for $ARGUMENTS. Never release twice.' in text, text
        asked = [r for r in server.requests if 'You adapt one passage' in r['messages'][0]['content']]
        assert len(asked) == 3 and all(not r.get('tools') and len(r['messages']) == 2 for r in server.requests)
        assert '/etc/other' not in str(asked[0]) and 'Not in the original' in str(asked[1]) and 'Never release twice.' in str(asked[1])
        print('PASS: each passage is asked for alone and without tools; a wrong answer goes back with the reason')

        count = len(server.requests)
        code, text = run('/skill skill-importer release --yes')
        assert code == 0 and len(server.requests) == count and 'known from last time' in text, text
        new = (installed / 'SKILL.md').read_text()
        assert 'requires-tier: "full"' in new and 'requires-mcp: "ci"' in new and '**build watch**' in new and '- **watch**:' in new, new
        assert (installed / 'references/more.md').read_text().startswith('Call BackgroundWait') and (installed / 'IMPORT.md').is_file()
        assert (source / 'SKILL.md').read_text() == SKILL
        code, text = run('/skill skill-importer release --yes')
        assert code != 0 and '--force' in text, text
        code, text = run('/skill skill-importer release --yes --force')
        assert code == 0 and len([p for p in installed.parent.iterdir() if p.name.startswith('.release.')]) == 1, text
        code, text = run('/skill release 1.2')
        assert 'release needs full tools' in text and 'release needs MCP server ci' in text and 'Call `run` for 1.2.' in str(server.requests[-1]['messages'][-1]), text
        print('PASS: known answers are reused, nothing is replaced without --force, and missing needs are named at the start')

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
        shutil.rmtree(config / 'skills')
        shutil.rmtree(config / '.skill-import')
        server.slow = True
        tm('new-session', '-d', '-s', 'main', '-x', '110', '-y', '40', str(BINARY))
        try:
            wait_for(lambda: 'sandbox o' in screen(), 'start')
            time.sleep(.3)
            enter('/skill skill-importer release')
            wait_for(lambda: '✓ 1/2' in screen() and 'working · ' in screen(), 'progress')
            tm('send-keys', '-t', 'main', 'Escape')
            wait_for(lambda: 'Import stopped' in screen() and 'working · ' not in screen(), 'stop')
            server.slow = False
            server.gate.set()
            count = len(server.requests)
            enter('/skill skill-importer release')
            wait_for(lambda: 'Install this skill?' in screen(), 'question')
            assert len(server.requests) == count + 2 and not installed.exists(), len(server.requests) - count
            enter('n')
            wait_for(lambda: 'Not installed' in screen(), 'no')
            enter('/skill skill-importer release')
            wait_for(lambda: screen().rstrip().split('Install this skill?')[-1].count('Not installed') == 0 and 'Install this skill?' in screen(), 'question again')
            time.sleep(.3)
            enter('y')
            wait_for(lambda: 'Installed ' in screen(), 'installation')
            enter('/skill list')
            wait_for(lambda: 'release <version>' in screen(), 'new skill without a restart')
            print('PASS: Esc keeps what is done; only y installs; the skill is there at once')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
