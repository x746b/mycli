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

        self.server.tools = [tool['function']['name'] for tool in body.get('tools', [])]
        last = body['messages'][-1]
        asked = next(m['content'] for m in reversed(body['messages']) if m['role'] == 'user')
        if 'PLAN' in str(asked):
            step = sum(m['role'] == 'tool' for m in body['messages'][max(i for i, m in enumerate(body['messages']) if m['role'] == 'user'):])
            calls = [('TodoWrite', {'todos': [{'content': f'step {n}', 'status': 'completed' if n < done else 'in_progress' if n == done else 'pending'}
                                              for n in range(7)]}) for done in (0, 3)]
            calls.append(('BackgroundList', {}))
            if 'FINISH' in str(asked): calls = [('TodoWrite', {'todos': [{'content': 'only', 'status': 'completed'}]})]
            if step:
                gate(f'step {step}')
            if step < len(calls):
                name, arguments = calls[step]
                send({'tool_calls': [{'index': 0, 'id': f'p{step}', 'type': 'function', 'function': {'name': name, 'arguments': json.dumps(arguments)}}]})
                send({}, 'tool_calls')
            else:
                say('PLAN-END\n')
                send({}, 'stop')
            self.wfile.write(b'data: [DONE]\n\n')
            return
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
        elif 'WRITE' in text:
            send({'reasoning_content': '\n'})
            for n in range(20): send({'reasoning_content': f'Thought number {n}.\n'})
            gate('thinking')
            say('I will write two files.\n')
            for index, name in enumerate(('one.py', 'two.py')):
                arguments = json.dumps({'file_path': name, 'content': CODE})
                send({'tool_calls': [{'index': index, 'id': f'w{index}', 'type': 'function', 'function': {'name': 'Write', 'arguments': ''}}]})
                half = arguments.index('line 40')
                for part, state in ((arguments[:half], 'half'), (arguments[half:], 'whole')):
                    for at in range(0, len(part), 50): send({'tool_calls': [{'index': index, 'function': {'arguments': part[at:at + 50]}}]})
                    gate(f'{name} {state}')
            send({}, 'tool_calls')
            self.wfile.write(b'data: [DONE]\n\n')
            return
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
            tm('send-keys', '-t', 'main', 'C-u')
            wait_for(lambda: 'typed' not in screen(), 'cleared input line')
            send('typed ahead')
            wait_for(lambda: '› typed ahead' in screen(), 'typed text')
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
            assert 'enter confirm' not in text and 'approval required' not in text and text.count('⎿ ✓') == 1
            assert text.count('echo TOOL-OUTPUT') == 1, 'the call must be on screen once:\n' + text
            print('PASS: the clock runs in silence; early keys never answer an approval; one block per call')

            tm('send-keys', '-t', 'main', 'C-u')
            enter('/clear')
            time.sleep(.3)
            enter('WRITE them')
            text = at('thinking')
            assert 'Thinking · ' in text and 'number 19' in text and 'number 14' in text and 'number 10.' not in text, text
            tm('send-keys', '-t', 'main', 'C-o')
            time.sleep(.4)
            assert 'number 8.' in screen(), screen()
            tm('send-keys', '-t', 'main', 'C-o')
            time.sleep(.4)
            go()
            text = at('one.py half')
            assert 'Thought for ' in text and 'number 19' not in text and 'I will write two files.' in text, text
            assert re.search(r'Write  one.py  writing · 41 lines', text) and 'line 39' in text and 'line 10' not in text, text
            dock(text)
            go()
            at('one.py whole')
            go()
            text = at('two.py half')
            assert re.search(r'one.py  waiting\n.*two.py  writing · 41 lines', text), text
            tm('resize-window', '-t', 'main', '-x', '70', '-y', '30')
            time.sleep(.5)
            dock(screen())
            go()
            at('two.py whole')
            go()
            for name, answer in (('one.py', 'y'), ('two.py', 'n')):
                wait_for(lambda: 'approval required' in screen() and name in screen().split('approval required')[0].split('╭')[-1], f'question for {name}')
                time.sleep(.2)
                if show: print(f'━━━ {name}?\n{screen().rstrip()}')
                tm('send-keys', '-t', 'main', answer)
                wait_for(lambda: f'Write  {name}' in everything() and 'enter confirm' not in screen().split(f'Write  {name}')[-1] or 'two.py' in screen(), f'{name} done')
            wait_for(lambda: 'TOOL-DONE' in screen() and 'working · ' not in screen(), 'end')
            text = everything()
            if show: print(f'━━━ written\n{text.rstrip()}')
            assert (project / 'one.py').read_text() == CODE and not (project / 'two.py').exists()
            assert text.count('Write  one.py') == 1 and text.count('Write  two.py') == 1 and 'approval required' not in text, text
            assert '⎿ ✓' in text and '⎿ ✗' in text
            tm('send-keys', '-t', 'main', 'C-o')
            time.sleep(.6)
            text = everything()
            assert all(f'Thought number {n}.' in text for n in range(20)) and text.count(' ›') == 2, text
            tm('send-keys', '-t', 'main', 'C-o')
            time.sleep(.6)
            assert 'Thought number' not in everything()
            print('PASS: files show while they are written, thinking folds, ctrl+o opens all of it')

            enter('WRITE again')
            at('thinking')
            go()
            at('one.py half')
            tm('send-keys', '-t', 'main', 'Escape')
            wait_for(lambda: 'interrupted' in screen() and 'working · ' not in screen(), 'interruption')
            time.sleep(.3)
            text = screen()
            if show: print(f'━━━ interrupted\n{text.rstrip()}')
            assert 'writing' not in text and text.rstrip().split('\n')[-4].startswith(' ›'), text
            for _ in range(4): go()
            time.sleep(.5)
            while server.gate.acquire(blocking=False): pass
            print('PASS: interrupting a write leaves nothing behind')

            assert 'TodoWrite' not in server.tools
            enter('/tools medium')
            wait_for(lambda: 'Tools: Medium' in screen(), 'medium tools')
            enter('PLAN it')
            text = at('step 1')
            assert 'TodoWrite' in server.tools
            assert re.search(r'  ▸ step 0\n    step 1\n    step 2\n    step 3\n    step 4\n\n  working · \d+s · 0 of 7 done', text), text
            dock(text)
            go()
            text = at('step 2')
            assert re.search(r'\n\n  ✓ step 2\n  ▸ step 3\n    step 4\n    step 5\n    step 6\n\n  working · \d+s · 3 of 7 done', text), text
            assert 'TodoWrite' not in text
            for size in (('60', '9'), ('100', '40')):
                tm('resize-window', '-t', 'main', '-x', size[0], '-y', size[1])
                time.sleep(.5)
                assert ' ›' in screen(), screen()
            go()
            text = at('step 3')
            assert '⎿ ✓ no background jobs' in text and '{' not in text, text
            go()
            wait_for(lambda: 'PLAN-END' in screen() and 'working · ' not in screen(), 'end of the plan')
            text = screen()
            if show: print(f'━━━ plan\n{text.rstrip()}')
            assert text.count('✓ step 1') == 1 and text.count('step 6') == 1
            enter('PLAN FINISH')
            text = at('step 1')
            assert ' done' not in text[text.rindex('PLAN FINISH'):], text
            go()
            wait_for(lambda: '✓ only' in screen() and 'working · ' not in screen(), 'finished list')
            enter('/set todos off')
            wait_for(lambda: 'todos off' in screen(), 'switch')
            enter('CODE')
            at('prose')
            assert 'TodoWrite' not in server.tools and 'Edit' in server.tools
            for _ in range(3): go()
            print('PASS: the to-do list updates in place, ends in the conversation, and can be switched off')
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
