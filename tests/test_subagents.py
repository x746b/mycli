#!/usr/bin/env python3
"""Helper agents: what they get, what they may do, and how they stop.

The mock model plays both the main agent and its helpers. Uses a private tmux
server; nothing touches the user's own terminals.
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
    """`server.jobs` is what the main agent hands out, `server.steps` what each helper does."""

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        messages = body['messages']
        system = ' '.join(str(m['content']) for m in messages if m['role'] == 'system')
        helper = 'You are a helper' in system
        self.server.requests.append((helper, body))
        done = sum(m['role'] == 'tool' for m in messages)
        calls, text = [], 'HELPER REPORT' if helper else 'MAIN DONE'
        if helper and done < len(self.server.steps):
            calls = [self.server.steps[done]]
        elif not helper and not done:
            calls = [('Agent', {'description': name, 'prompt': f'JOB {name}'}) for name in self.server.jobs]
        delta = {'content': text} if not calls else {'tool_calls': [
            {'index': i, 'id': f'c{done}{i}', 'type': 'function', 'function': {'name': name, 'arguments': json.dumps(arguments)}}
            for i, (name, arguments) in enumerate(calls)]}
        event = {'choices': [{'index': 0, 'delta': delta, 'finish_reason': 'tool_calls' if calls else 'stop'}],
                 'usage': {'prompt_tokens': 100, 'completion_tokens': 10}}
        data = ('data: ' + json.dumps(event) + '\n\ndata: [DONE]\n\n').encode()
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def main():
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-helpers-', dir='/var/tmp') as directory:
        root = Path(directory)
        home = root / 'home'
        project, config = home / 'project', root / 'xdg/mycli/config.toml'
        project.mkdir(parents=True)
        config.parent.mkdir(parents=True)
        (project / 'facts.txt').write_text('SECRET-SAUCE\n')
        env = {k: v for k, v in os.environ.items() if not k.startswith(('MYCLI_', 'TMUX'))}
        env.update(HOME=str(home), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')

        def configure(helpers=2, tier='medium'):
            config.write_text((test_resize.CONFIG % server.server_port).replace('"simple"', f'"{tier}"') + f'subagents = {helpers}\n')

        def load(steps, jobs=('look around',)):
            server.steps, server.jobs, server.requests = steps, list(jobs), []

        def run(*args):
            result = subprocess.run([str(BINARY), *args, 'go'], cwd=project, env=env, capture_output=True, text=True, timeout=40)
            assert result.returncode == 0, result.stderr
            return result

        def bodies(helper): return [body for is_helper, body in server.requests if is_helper == helper]
        def tools(body): return sorted(tool['function']['name'] for tool in body.get('tools', []))

        for helpers, tier, offered in ((0, 'medium', False), (2, 'simple', False), (2, 'medium', True), (2, 'full', True)):
            configure(helpers, tier)
            load([], jobs=())
            run('-y')
            assert ('Agent' in tools(bodies(False)[0])) == offered, (helpers, tier)
        print('PASS: offered with medium and full tools only, and not when switched off')

        configure()
        load([('Read', {'file_path': 'facts.txt'}), ('Bash', {'command': 'pwd; ls ~/.ssh /etc/shadow 2>&1 | head -3'})])
        run('-y')
        first, last = bodies(True)[0], bodies(True)[-1]
        assert tools(first) == ['Bash', 'Read', 'Write'], tools(first)
        system = first['messages'][0]['content']
        assert len(system) < 700 and str(project) in system, system
        assert [m['content'] for m in first['messages'][1:]] == ['JOB look around'], 'only its job'
        assert first['model'] == bodies(False)[0]['model']
        assert 'SECRET-SAUCE' in json.dumps(last['messages'])
        main = json.dumps(bodies(False)[-1]['messages'])
        assert 'HELPER REPORT' in main and 'SECRET-SAUCE' not in main and 'facts.txt' not in main
        assert 'Field: General coding' in system
        load([])
        run('-y', '-p', 'redteam')
        assert 'Field: Offensive security and CTF. The user is authorized' in bodies(True)[0]['messages'][0]['content']
        print('PASS: short prompt, simple tools, same model; only the report reaches the main conversation')

        escape = ('Bash', {'command': 'touch ../escaped.txt', 'unsandboxed': True, 'reason': 'x'})
        load([escape, ('Bash', {'command': 'touch ../sneaky.txt'}), ('Write', {'file_path': str(home / 'written.txt'), 'content': 'x'})])
        run('-y')
        assert "needs the user's approval" in json.dumps(bodies(True)[-1]['messages'])
        assert not any((home / name).exists() for name in ('escaped.txt', 'sneaky.txt', 'written.txt')), list(home.iterdir())
        print('PASS: the sandbox holds for helpers, and -y does not let them out')

        if not shutil.which('tmux'): return print('SKIP: tmux unavailable')
        socket = str(root / 'tmux.sock')

        def tm(*args): return subprocess.check_output(['tmux', '-f', '/dev/null', '-S', socket, *args], env=env, cwd=project, text=True)
        def screen(): return tm('capture-pane', '-pt', 'main')
        def key(*names): tm('send-keys', '-t', 'main', *names)

        def wait_for(check, what):
            for _ in range(200):
                if check(): return
                time.sleep(.03)
            raise AssertionError(f'No {what}:\n{screen()}')

        def go():
            tm('send-keys', '-t', 'main', '-l', 'go')
            key('Enter')

        def finished(): wait_for(lambda: 'MAIN DONE' in screen().split(' › go')[-1] and 'working ·' not in screen(), 'end')

        tm('new-session', '-d', '-s', 'main', '-x', '110', '-y', '45', str(BINARY))
        try:
            wait_for(lambda: '\n ›' in screen(), 'prompt')
            time.sleep(.4)
            load([('Bash', {'command': 'echo one > one.txt'}), escape, ('Write', {'file_path': 'two.txt', 'content': 'two'})])
            go()
            for text, answer in (('echo one > one.txt', 'n'), ('OUTSIDE the sandbox', 'n'), ('two.txt', 'y')):
                wait_for(lambda: text in screen() and 'enter confirm' in screen(), f'question about {text}')
                assert 'asked by the helper: look around' in screen(), screen()
                time.sleep(.3)
                assert not (project / 'two.txt').exists() and not (project / 'one.txt').exists()
                key(answer)
                time.sleep(.3)
            finished()
            assert (project / 'two.txt').read_text() == 'two'
            assert not (project / 'one.txt').exists() and not (home / 'escaped.txt').exists()
            print('PASS: every step of a helper asks the user, says who asks, and obeys the answer')

            key('C-u')
            tm('send-keys', '-t', 'main', '-l', '/clear')
            key('Enter')
            time.sleep(.3)
            load([('Bash', {'command': 'touch began; sleep 3; touch ended'})])
            # A new conversation would be cleaner; the mock only needs one without tool results.
            tm('send-keys', '-t', 'main', '-l', '/tools full')
            key('Enter')
            wait_for(lambda: 'Tools: Full' in screen(), 'new conversation')
            time.sleep(.3)
            go()
            wait_for(lambda: 'enter confirm' in screen(), 'question')
            time.sleep(.2)
            key('y')
            wait_for(lambda: (project / 'began').exists(), 'running command')
            key('Escape')
            wait_for(lambda: 'interrupted' in screen() and 'working ·' not in screen() and 'stopping' not in screen(), 'interruption')
            time.sleep(3.2)
            assert not (project / 'ended').exists()
            print('PASS: Esc stops a helper and its command')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
