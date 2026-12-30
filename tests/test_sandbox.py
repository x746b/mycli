#!/usr/bin/env python3
"""Offline sandbox check with a scripted model: python3 tests/test_sandbox.py [binary]."""

import http.server
import json
import os
from pathlib import Path
import pty
import select
import signal
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parent.parent
BINARY = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / 'target/debug/mycli'


class API(http.server.BaseHTTPRequestHandler):
    """Plays server.script, one tool call per request, and keeps the results."""
    def log_message(self, *args): pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.tools = {t['function']['name']: t['function'] for t in body.get('tools', [])}
        last = body['messages'][-1]
        if last['role'] == 'tool':
            self.server.results.append(last['content'])
        step = len(self.server.results)
        if step < len(self.server.script):
            name, arguments = self.server.script[step]
            delta = {'tool_calls': [{'index': 0, 'id': f'call_{step}', 'type': 'function',
                                     'function': {'name': name, 'arguments': json.dumps(arguments)}}]}
            stop = 'tool_calls'
        else:
            delta, stop = {'content': 'ALL DONE'}, 'stop'
        payload = ('data: ' + json.dumps({'choices': [{'index': 0, 'delta': delta, 'finish_reason': stop}]}) + '\n\ndata: [DONE]\n\n').encode()
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def sandbox_dirs():
    return set(Path('/var/tmp').glob('mycli-sandbox-*'))


def abandoned():
    """Directories whose process is gone; other sessions and tests may be running."""
    return {path for path in sandbox_dirs() if not Path('/proc', path.name.split('-')[2]).exists()}


def main():
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    # Outside /tmp, so that the sandbox's private /tmp is distinguishable.
    with tempfile.TemporaryDirectory(prefix='mycli-sbtest-', dir='/var/tmp') as directory:
        root = Path(directory)
        home, project, extra = root / 'home', root / 'home/project', root / 'home/extra'
        for path in (project, extra, home / '.ssh', root / 'xdg/mycli'): path.mkdir(parents=True)
        (home / '.ssh/id').write_text('SSH-SECRET')
        (project / 'a.txt').write_text('project file')
        (root / 'xdg/mycli/config.toml').write_text(f'''model="mock-model"
suggestions="off"
base_url="http://127.0.0.1:{server.server_port}/v1"
api_key="x"
context_window=40960
tool_tier="medium"
web_search=false
''')
        env = {k: v for k, v in os.environ.items() if not k.startswith('MYCLI_')}
        env.update(HOME=str(home), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1', TEST_API_KEY='ENV-SECRET')

        def load(script):
            server.script, server.results = script, []

        def run(script, *args):
            load(script)
            result = subprocess.run([str(BINARY), *args, '-y', 'go'], cwd=project, env=env, stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True, timeout=30)
            assert result.returncode == 0 and 'ALL DONE' in result.stdout, result.stdout + result.stderr
            assert len(server.results) == len(script)
            return server.results, result.stderr

        def bash(command, **more): return ('Bash', {'command': command, **more})

        secret = str(home / '.ssh/id')
        results, log = run([
            bash('echo made > b.txt; cat a.txt'),
            bash(f'cat {secret}'),
            ('Read', {'file_path': secret}),
            ('Write', {'file_path': str(home / 'note.txt'), 'content': 'x'}),
            ('Edit', {'file_path': '/etc/hosts', 'old_string': 'localhost', 'new_string': 'x'}),
            bash('echo "key=[$TEST_API_KEY]"; echo shared > /tmp/shared.txt'),
            ('Read', {'file_path': '/tmp/shared.txt'}),
            ('Glob', {'pattern': '/tmp/*.txt'}),
            ('Glob', {'pattern': str(home / '.ssh/*')}),
            ('Grep', {'pattern': 'SECRET', 'path': str(home / '.ssh')}),
            ('Grep', {'pattern': 'project', 'path': str(project)}),
            bash(f'kill -9 {os.getpid()}'),
            bash('head -c 100000 /dev/zero | tr "\\0" x'),
            bash('echo ESCAPED > ../escaped.txt', unsandboxed=True, reason='test'),
            ('BackgroundStart', {'command': 'true', 'description': 'd', 'unsandboxed': True}),
            bash('touch /etc/mycli-x'),
        ])
        assert (project / 'b.txt').read_text() == 'made\n' and 'project file' in results[0]
        assert not any('SSH-SECRET' in r or 'ENV-SECRET' in r for r in results), results
        assert 'hidden by the sandbox' in results[2] and '/sandbox allow' in results[3]
        assert not (home / 'note.txt').exists() and 'read only' in results[4]
        assert 'key=[]' in results[5] and 'shared' in results[6] and results[7].strip() == '/tmp/shared.txt'
        assert not Path('/tmp/shared.txt').exists()
        assert 'hidden' in results[8] and 'hidden' in results[9] and 'a.txt' in results[10]
        assert 'No such process' in results[11]
        assert "needs the user's approval" in results[13] and "needs the user's approval" in results[14]
        assert not (home / 'escaped.txt').exists()
        assert 'unsandboxed=true' in results[15], results[15]
        assert 'unsandboxed' in server.tools['Bash']['parameters']['properties'] and 'sandbox on' in log
        print('PASS: commands and file tools share one view; secrets hidden; -y cannot leave the sandbox')

        results, _ = run([bash(f'echo x > {extra}/ok && echo wrote')], '--allow', str(extra))
        assert 'wrote' in results[0] and (extra / 'ok').exists()
        results, log = run([bash(f'cat {secret}')], '--no-sandbox')
        assert 'SSH-SECRET' in results[0] and 'sandbox off' in log
        assert 'unsandboxed' not in server.tools['Bash']['parameters']['properties']
        results, _ = run([bash("tail -n +3 /proc/net/dev | grep -vc lo: || true"), bash('ping -c1 1.1.1.1')], '-p', 'blueteam')
        assert results[0].strip() == '0' and 'network is off' in results[1], results
        refused = subprocess.run([str(BINARY), '-y', 'go'], cwd=home, env=env, capture_output=True, text=True, timeout=20)
        assert refused.returncode != 0 and '--no-sandbox' in refused.stderr
        print('PASS: --allow, --no-sandbox, blueteam without network, refusal in the home directory')

        # Interactive: the escape dialog comes even after "don't ask again".
        before = sandbox_dirs()
        load([bash('echo one'), bash('echo OUT > ../approved.txt', unsandboxed=True, reason='needs to leave'),
              bash('echo OUT > ../denied.txt', unsandboxed=True, reason='again')])
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(project)
            os.execve(str(BINARY), [str(BINARY), 'go'], dict(env, TERM='xterm-256color'))
        seen = b''

        def expect(text, start=0):
            nonlocal seen
            deadline = time.time() + 15
            while text not in seen[start:]:
                assert time.time() < deadline, f'no {text!r} in {seen[start:]!r}'
                if select.select([fd], [], [], .2)[0]:
                    try: seen += os.read(fd, 65536)
                    except OSError: break
            return len(seen)

        mark = expect(b'enter confirm')
        assert b'OUTSIDE' not in seen
        os.write(fd, b's')
        mark2 = expect(b'enter confirm', mark)
        assert b'OUTSIDE the sandbox' in seen[mark:] and b'needs to leave' in seen[mark:]
        assert b"don't ask again" not in seen[seen.index(b'OUTSIDE'):]
        os.write(fd, b's')  # not offered here, so ignored
        time.sleep(.3)
        assert not (home / 'approved.txt').exists()
        os.write(fd, b'y')
        expect(b'enter confirm', mark2)
        os.write(fd, b'n')
        expect(b'ALL DONE', mark2)
        os.waitpid(pid, 0)
        assert (home / 'approved.txt').read_text() == 'OUT\n' and not (home / 'denied.txt').exists()
        print('PASS: leaving the sandbox is always asked, never remembered')

        # Keys typed before a dialog appears must not answer it, and are not lost.
        load([bash('sleep 1; echo first'), bash('echo SECOND > typed.txt')])
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(project)
            os.execve(str(BINARY), [str(BINARY), '--allow', str(extra)], dict(env, TERM='xterm-256color'))
        seen = b''
        expect(b'sandbox on')
        time.sleep(.5)
        os.write(fd, b'go\r')
        mark = expect(b'enter confirm')
        os.write(fd, b'y')
        time.sleep(.5)
        os.write(fd, b'yyyyyyyyyyyyyyyy')
        expect('typing · ←→'.encode(), mark)
        time.sleep(.5)
        assert not (project / 'typed.txt').exists(), seen
        os.write(fd, b'\x1b')  # letters go on with the message, Esc answers
        done = expect(b'ALL DONE', mark)
        os.write(fd, b'abcdefghijklmnop')  # a burst just as the answer ends
        # Shown while the answer ends, then handed to the line editor, which
        # turns on bracketed paste when it starts to read.
        expect(b'\x1b[?2004h', done)
        editor = seen.index(b'\x1b[?2004h', done)
        expect(b'yyyyyyyyyyyyyyyyabcdefghijklmnop', editor)
        os.write(fd, b'\x15/quit\r')
        expect(b'Keep this session', done)
        os.write(fd, b'n\r')
        os.waitpid(pid, 0)
        print('PASS: keys typed ahead never approve a command and reach the next prompt')

        # Programs that open the terminal must not be stopped by the kernel.
        for args in ([], ['--no-sandbox']):
            load([bash('stty sane < /dev/tty; echo finished', timeout=5000)])
            pid, fd = pty.fork()
            if pid == 0:
                os.chdir(project)
                os.execve(str(BINARY), [str(BINARY), '-y', *args, 'go'], dict(env, TERM='xterm-256color'))
            seen = b''
            expect(b'ALL DONE')
            os.waitpid(pid, 0)
            assert 'finished' in server.results[0], server.results
        print('PASS: commands have no terminal to hang on')

        # A closed terminal and a killed process leave nothing behind.
        for sig in (signal.SIGHUP, signal.SIGKILL):
            load([bash('sleep 30')])
            process = subprocess.Popen([str(BINARY), '-y', 'go'], cwd=project, env=env, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            for _ in range(100):
                if sandbox_dirs() - before: break
                time.sleep(.05)
            time.sleep(.5)
            process.send_signal(sig)
            process.wait(10)
        run([bash('true')])
        assert not abandoned() - before, abandoned()
        print('PASS: private directories are removed after exit, hangup and kill')

        # The same without a sandbox, where captured output is under /tmp.
        def outputs(): return {p for p in Path('/tmp').glob('mycli-output-*-*') if p.is_dir()}
        before = outputs()
        for sig in (signal.SIGHUP, signal.SIGTERM, signal.SIGINT, signal.SIGKILL, None):
            load([bash('echo captured; ' + ('sleep 30' if sig else 'true'))])
            process = subprocess.Popen([str(BINARY), '-y', '--no-sandbox', 'go'], cwd=project, env=env, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            if sig:
                for _ in range(100):
                    if outputs() - before: break
                    time.sleep(.05)
                assert outputs() - before, f'no output directory before {sig}'
                time.sleep(.3)
                process.send_signal(sig)
            process.wait(15)
            left = outputs() - before
            assert bool(left) == (sig == signal.SIGKILL), f'{sig}: {left}'
        print('PASS: captured output is removed after every kind of exit, after a kill by the next run')
    server.shutdown()


if __name__ == '__main__':
    main()
