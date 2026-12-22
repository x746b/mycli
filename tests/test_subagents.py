#!/usr/bin/env python3
"""Helper agents: what they get, what they may do, and how they stop.

The mock model plays both the main agent and its helpers. Uses a private tmux
server; nothing touches the user's own terminals.
"""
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


class API(test_resize.API):
    """`server.jobs` is what the main agent hands out, `server.steps` what each helper does."""

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        messages = body['messages']
        system = ' '.join(str(m['content']) for m in messages if m['role'] == 'system')
        helper = 'You are a helper' in system
        self.server.requests.append((helper, body))
        done = sum(m['role'] == 'tool' for m in messages)
        job = next((str(m.get('content'))[4:] for m in messages if str(m.get('content')).startswith('JOB ')), '')
        steps = self.server.per_job.get(job, self.server.steps)
        calls, text = [], ('REPORT ' + job if job in self.server.per_job else 'HELPER REPORT') if helper else 'MAIN DONE'
        if helper and done < len(steps):
            calls = [steps[done]]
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
    server.per_job = {}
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
        config.write_text(config.read_text().replace('subagents = 2\n', ''))
        load([], jobs=())
        run('-y')
        assert 'Agent' in tools(bodies(False)[0]) and '- Agent: ' in bodies(False)[0]['messages'][0]['content'], 'on by default'
        load([], jobs=())
        env['MYCLI_BENCH_DISABLE_SKILLS'] = '1'
        run('-y')
        del env['MYCLI_BENCH_DISABLE_SKILLS']
        assert not {'Agent', 'TodoWrite'} & set(tools(bodies(False)[0])), 'benchmarks keep their tools'
        print('PASS: two at once by default, none in benchmark runs')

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

            def new_conversation(tier):
                key('C-u')  # the early key press went to the input line
                tm('send-keys', '-t', 'main', '-l', f'/tools {tier}')
                key('Enter')
                wait_for(lambda: f'Tools: {tier.capitalize()}' in screen().split('/tools')[-1], 'new conversation')
                time.sleep(.3)

            # Three jobs, two at a time. Each command waits for the other one, so
            # they only finish when they really run together.
            new_conversation('full')
            meet = 'touch {0}; for i in $(seq 80); do [ -e {1} ] && exit 0; sleep .05; done; exit 1'
            server.per_job = {'first': [('Bash', {'command': meet.format('a', 'b')})], 'second': [('Bash', {'command': meet.format('b', 'a')})],
                              'third': [('Bash', {'command': 'ls a b'})]}
            load([], jobs=('first', 'second', 'third'))
            go()
            wait_for(lambda: 'enter confirm' in screen(), 'first question')
            text = screen()
            assert text.count('enter confirm') == 1, 'one question at a time:\n' + text
            key('y', 'y')  # the second press comes too early for the next question
            time.sleep(.25)
            assert not (project / 'a').exists() or not (project / 'b').exists(), 'a double press must not answer two questions'
            wait_for(lambda: 'enter confirm' in screen(), 'second question')
            time.sleep(.5)
            text = screen()
            if '--show' in sys.argv: print(text)
            key('y')
            wait_for(lambda: 'Bash' in screen() and 'helper: third' in screen(), 'third question')
            key('y')
            finished()
            text = screen()
            if '--show' in sys.argv: print(text)
            new = text.split('/tools full')[-1]
            assert new.count('ctrl+t for the report') == 3 and new.count(' 1 step · ') == 3 and 'REPORT first' not in new, text
            key('C-t')
            wait_for(lambda: 'REPORT third' in screen(), 'report in the viewer')
            key('q')
            time.sleep(.3)
            messages = bodies(False)[-1]['messages']
            results = [m['content'] for m in messages if m['role'] == 'tool']
            assert results == ['REPORT first', 'REPORT second', 'REPORT third'], results
            assert [m['tool_call_id'] for m in messages if m['role'] == 'tool'] == ['c00', 'c01', 'c02']
            commands = json.dumps([body['messages'] for body in bodies(True)])
            assert 'Exit code 1' not in commands, commands
            assert text.index('◆ Agent  first') < text.index('◆ Agent  second') < text.index('◆ Agent  third')
            server.per_job = {}
            print('PASS: two helpers work at once, questions queue up, reports keep their order')

            # What helpers do is visible while they do it.
            slow = [('Bash', {'command': f'echo step{n}; sleep {pause}'}) for n, pause in ((1, 0), (2, 0), (3, 2.5))]
            server.per_job = {'slow one': slow, 'other': [('Read', {'file_path': 'facts.txt'}), ('Bash', {'command': 'sleep 1.5'})], 'late': []}
            load([], jobs=('slow one', 'other', 'late'))
            new_conversation('medium')
            go()
            wait_for(lambda: 'enter confirm' in screen(), 'question')
            time.sleep(.3)
            key('Right')
            key('Enter')  # Bash: don't ask again
            wait_for(lambda: '3 steps' in screen() and 'sleep 1.5' in screen(), 'both helpers')
            text = screen()
            if '--show' in sys.argv: print(text)
            block = text[text.rindex('◆ Agent  slow one'):text.rindex('working ·')]
            lines = [line.strip() for line in block.splitlines() if line.strip()]
            assert re.fullmatch(r'◆ Agent  slow one  running · \d+s · 3 steps', lines[0]), block
            assert lines[1].startswith('❯ Bash  echo step2') and lines[2].startswith('❯ Bash  echo step3'), block
            assert re.fullmatch(r'◆ Agent  other  running · \d+s · 2 steps', lines[3]) and lines[4].startswith('◇ Read  facts.txt'), block
            assert lines[6] == '◆ Agent  late  waiting', block
            tm('resize-window', '-t', 'main', '-x', '70', '-y', '30')
            time.sleep(.3)
            assert screen().split(' › go')[-1].count('◆ Agent') == 3, screen()
            tm('resize-window', '-t', 'main', '-x', '110', '-y', '45')
            finished()
            text = screen().split(' › go')[-1]
            assert '3 steps · ' in text and '0 steps · ' in text and 'echo step' not in text, text
            server.per_job = {}
            print('PASS: the latest steps of each helper show live, then one line stays')

            load([], jobs=[f'job {n}' for n in range(10)])
            new_conversation('medium')
            go()
            finished()
            results = [m['content'] for m in bodies(False)[-1]['messages'] if m['role'] == 'tool']
            assert len(results) == 10 and sum('Only 8 helpers' in r for r in results) == 2 and len(bodies(True)) == 8, results
            print('PASS: no more than eight helpers per answer')

            key('C-u')
            tm('send-keys', '-t', 'main', '-l', '/clear')
            key('Enter')
            time.sleep(.3)
            load([('Bash', {'command': 'touch began; sleep 3; touch ended'})])
            new_conversation('full')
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

            key('C-u')
            tm('send-keys', '-t', 'main', '-l', '/set subagents off')
            key('Enter')
            wait_for(lambda: 'subagents off (conversation kept)' in screen(), 'switched off')
            load([], jobs=())
            go()
            finished()
            assert 'Agent' not in tools(bodies(False)[0])
            print('PASS: /set switches helpers off and keeps the conversation')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
