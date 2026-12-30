#!/usr/bin/env python3
"""Messages sent while the model works: queued, sent into the work, /btw.

The mock model waits at gates. Uses a private tmux server and its own
configuration; nothing touches the user's own terminals or sessions.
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

NOTE = '[Sent while you were working.'


class API(test_resize.API):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()

        def send(delta, finish=None):
            self.wfile.write(('data: ' + json.dumps({'choices': [{'index': 0, 'delta': delta, 'finish_reason': finish}]}) + '\n\n').encode())
            self.wfile.flush()

        def gate(name):
            self.server.at = name
            self.server.gate.acquire(timeout=20)

        def tool(command):
            send({'tool_calls': [{'index': 0, 'id': f'c{len(body["messages"])}', 'type': 'function', 'function': {
                'name': 'Bash', 'arguments': json.dumps({'command': command})}}]})
            send({}, 'tool_calls')

        self.server.requests.append(body['messages'])
        last = str(body['messages'][-1]['content'])
        if '[Side question' in last:
            self.server.asides.acquire(timeout=20)
            send({'content': 'SIDE-ANSWER **bold** to ' + last.rsplit('\n', 1)[-1]})
            send({}, 'stop')
        elif body['messages'][-1]['role'] == 'user' and 'WORK' in last:
            gate('before tool')
            tool('echo ONE')
        elif body['messages'][-1]['role'] == 'user' and 'TALK' in last:
            send({'content': 'First paragraph.\n\nSecond para'})
            gate('talking')
            send({'content': 'graph ends.\n'})
            send({}, 'stop')
        elif body['messages'][-1]['role'] == 'user' and 'FAIL' in last:
            gate('failing')
            self.wfile.write(b'data: {"error": {"message": "server broke"}}\n\n')
            return
        else:
            gate('answer')
            send({'content': 'ANSWERED ' + last.rsplit('\n', 1)[-1] + '\n'})
            send({}, 'stop')
        self.wfile.write(b'data: [DONE]\n\n')


def main():
    if not shutil.which('tmux'): return print('SKIP: tmux unavailable')
    show = '--show' in sys.argv
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    server.gate, server.asides, server.at, server.requests = threading.Semaphore(0), threading.Semaphore(0), '', []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-steer-', dir='/var/tmp') as directory:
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
        def key(*names): tm('send-keys', '-t', 'main', *names)
        def send(text): key('-l', text)
        def enter(text): send(text); key('Enter')

        def wait_for(check, what):
            for _ in range(200):
                if check(): return
                time.sleep(.03)
            raise AssertionError(f'No {what}:\n{everything()}')

        def at(name):
            wait_for(lambda: server.at == name, f'gate {name}')
            time.sleep(.2)
            if show: print(f'━━━ {name}\n{screen().rstrip()}')

        def go():
            server.at = ''
            server.gate.release()

        def shown(what, text):
            if show: print(f'━━━ {what}\n{text.rstrip()}')
            return text

        def idle(): wait_for(lambda: 'working · ' not in screen(), 'end of the turn'); time.sleep(.2)
        def line(): return next(row for row in reversed(screen().split('\n')) if row.startswith(' ›')).rstrip()

        tm('new-session', '-d', '-s', 'main', '-x', '100', '-y', '40', str(BINARY), '-y')
        try:
            wait_for(lambda: 'sandbox o' in screen(), 'start')
            time.sleep(.3)

            enter('WORK please')
            at('before tool')
            send('use staging')
            wait_for(lambda: 'enter queues · ctrl+x sends' in screen(), 'hint')
            key('C-x')
            wait_for(lambda: 'next step  use staging' in screen() and line() == ' ›', 'steering row')
            enter('then the notes')
            wait_for(lambda: 'queued     then the notes' in screen(), 'queued row')
            shown('unsent', screen())
            before = len(server.requests)
            go()
            at('answer')
            request = server.requests[before]
            assert [m['role'] for m in request[-3:]] == ['assistant', 'tool', 'user'], request
            assert request[-1]['content'].startswith(NOTE) and request[-1]['content'].endswith('\nuse staging')
            text = screen()
            assert 'sent into the work' in text and 'next step' not in text and 'queued     then the notes' in text, text
            assert text.index('ONE') < text.index('sent into the work')
            go()
            at('answer')
            assert server.requests[-1][-1]['content'] == 'then the notes'
            go()
            idle()
            text = shown('after', everything())
            assert text.count('› then the notes') == 1 and 'queued' not in text and text.count('› use staging') == 1, text
            print('PASS: ctrl+x reaches the model after the running tool; enter waits for the end of the turn')

            enter('hold on')
            at('answer')
            send('one more')
            key('C-x')
            time.sleep(.2)
            before = len(server.requests)
            go()
            at('answer')
            assert server.requests[before][-1]['content'].endswith('\none more') and server.requests[before][-2]['role'] == 'assistant'
            go()
            idle()
            print('PASS: a message during the final answer extends the turn')

            enter('hold on')
            at('answer')
            enter('first'); enter('second')
            wait_for(lambda: screen().count('queued  ') == 2, 'two queued')
            key('Up')
            wait_for(lambda: line() == ' › second' and screen().count('queued  ') == 1, 'message back')
            key('Escape')
            idle()
            count = len(server.requests)
            wait_for(lambda: '› first' in screen() and 'second' in screen(), 'unsent text on the input line')
            time.sleep(.3)
            assert len(server.requests) == count, 'nothing may be sent after Esc'
            shown('after Esc', screen())
            go()
            key('C-u')
            time.sleep(.2)
            while server.gate.acquire(blocking=False): pass
            print('PASS: Esc sends nothing and gives the text back')

            enter('FAIL now')
            at('failing')
            enter('keep me')
            go()
            idle()
            wait_for(lambda: line() == ' › keep me', 'text after an error')
            key('C-u')
            print('PASS: an error gives the text back')

            enter('hold on')
            at('answer')
            tm('set-buffer', 'line one\nline two\n')
            tm('paste-buffer', '-p', '-t', 'main')
            wait_for(lambda: 'line one ⏎ line two' in screen(), 'paste on one line')
            assert 'queued  ' not in screen()
            key('C-x')
            time.sleep(.2)
            before = len(server.requests)
            go()
            at('answer')
            assert server.requests[before][-1]['content'].endswith('\nline one\nline two')
            go()
            idle()
            print('PASS: pasted lines are one message')

            enter('TALK to me')
            at('talking')
            before = len(server.requests)
            enter('/btw how far?')
            wait_for(lambda: 'how far? · asking' in screen(), 'open question')
            shown('asking', screen())
            question = server.requests[before]
            assert 'Second para' in question[-1]['content'] and question[-1]['content'].endswith('how far?')
            server.asides.release()
            wait_for(lambda: 'SIDE-ANSWER' in screen(), 'side answer')
            text = shown('side answer', screen())
            assert text.index('Second para') < text.index('SIDE-ANSWER') < text.index('working · '), text
            tm('resize-window', '-t', 'main', '-x', '70', '-y', '14')
            time.sleep(.5)
            shown('small', screen())
            assert ' ›' in screen()
            tm('resize-window', '-t', 'main', '-x', '100', '-y', '40')
            time.sleep(.5)
            go()
            idle()
            text = shown('printed', everything())
            assert 'Second paragraph ends.' in text and text.count('SIDE-ANSWER') == 1 and '**' not in text, text
            enter('next')
            at('answer')
            assert not any('SIDE-ANSWER' in str(m.get('content')) or 'how far' in str(m.get('content')) for m in server.requests[-1])
            server.asides.release()
            enter('/btw during it')
            wait_for(lambda: 'btw · during it' in screen() and 'working · ' in screen(), 'answer while nothing is written')
            go()
            idle()
            enter('/btw when idle')
            server.asides.release()
            wait_for(lambda: 'btw · when idle' in screen() and 'working · ' not in screen(), 'answer at the prompt')
            time.sleep(.3)
            assert line() == ' ›'
            print('PASS: /btw is answered during text, between steps and at the prompt, and leaves no trace')

            key('C-d')
            time.sleep(.5)
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)

        # Typing must not answer a question that appears meanwhile.
        server.requests.clear()
        tm('new-session', '-d', '-s', 'main', '-x', '100', '-y', '40', str(BINARY))
        try:
            wait_for(lambda: 'sandbox o' in screen(), 'start')
            time.sleep(.3)
            enter('WORK please')
            at('before tool')
            go()
            for letter in 'yes yes yes yes':
                send(letter)
                time.sleep(.08)
                assert 'esc deny' not in screen(), 'the question appeared under the fingers'
            wait_for(lambda: 'esc deny' in screen(), 'question after a pause')
            assert len(server.requests) == 1 and line() == ' › yes yes yes yes', screen()
            assert 'typing · ←→' in shown('question during a message', screen())
            send('y')
            key('Enter')
            time.sleep(.8)
            assert len(server.requests) == 1 and 'enter confirm' in screen() and line() == ' ›', 'a message approved the command:\n' + screen()
            tm('set-buffer', 'pasted')
            tm('paste-buffer', '-p', '-t', 'main')
            wait_for(lambda: line() == ' › pasted' and 'typing · ←→' in screen(), 'paste into the question')
            send('y')
            key('C-u')
            time.sleep(.8)
            assert len(server.requests) == 1 and 'enter confirm' in screen(), 'a paste approved the command:\n' + screen()
            key('y', 'y')  # The second one belongs to the answer.
            print('PASS: an approval waits for a typing pause, and the unfinished message keeps the keyboard')
            at('answer')
            assert line() == ' ›', 'left over from the answer: ' + line()
            assert server.requests[-1][-1]['content'].startswith('ONE')
            go()
            at('answer')
            assert server.requests[-1][-1]['content'] == 'yes yes yes yesy'
            go()
        finally:
            subprocess.run(['tmux', '-S', socket, 'kill-server'], env=env, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
