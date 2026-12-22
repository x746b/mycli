#!/usr/bin/env python3
"""Live audit check: python3 tests/test_audit.py [binary]. Needs internet access and capture permission."""

import http.server
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_sandbox

BINARY = test_sandbox.BINARY


class API(test_sandbox.API):
    """Slow enough, as real models are, for the connection to be sampled."""
    def do_POST(self):
        time.sleep(.2)
        super().do_POST()


def main():
    try:
        socket.create_connection(('example.com', 443), 5).close()
    except OSError:
        return print('SKIP: no internet access')
    if not shutil.which('tshark') or subprocess.run(['dumpcap', '-D'], capture_output=True).returncode:
        return print('SKIP: tshark cannot capture here')

    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), API)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix='mycli-audit-', dir='/var/tmp') as directory:
        root = Path(directory)
        project = root / 'home/project'
        for path in (project, root / 'xdg/mycli'): path.mkdir(parents=True)
        (root / 'xdg/mycli/config.toml').write_text(f'''model="mock-model"
base_url="http://127.0.0.1:{server.server_port}/v1"
api_key="x"
context_window=32768
tool_tier="simple"
web_search=false
''')
        env = {k: v for k, v in os.environ.items() if not k.startswith('MYCLI_')}
        env.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(root / 'xdg'), NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')

        def run(script, lines, *args):
            server.script, server.results = [('Bash', {'command': c}) for c in script], []
            result = subprocess.run([str(BINARY), *args], cwd=project, env=env, input='\n'.join(lines) + '\n',
                                    capture_output=True, text=True, timeout=60)
            text = re.sub(r'\x1b\[[0-9;]*[A-Za-z]', '', result.stdout + result.stderr)
            assert result.returncode == 0, text
            return text

        def captures():
            return subprocess.run(['pgrep', '-x', 'dumpcap'], capture_output=True, text=True).stdout.split()

        before = captures()
        curl = 'curl -so /dev/null -m 10 '
        text = run([curl + 'https://example.com', curl + 'https://www.google.com', 'getent hosts api.openai.com; true'],
                   ['/audit on 0', 'go', '/audit', '/audit only example.com', '/audit except example.com', '/audit stop', '/quit', 'n'], '-y')
        first, only, except_, final = text.split('Audit since')[1:]
        left = first.split('LEFT THE LAB')[1].split('OTHER PROGRAMS')[0].split('NAMES LOOKED UP')[0]
        assert re.search(r'OTHER +example\.com:443', left) and re.search(r'GOOGLE +www\.google\.com:443', left), first
        assert 'by curl · curl -so /dev/null' in left and 'UNIDENTIFIED' not in left, first
        assert re.search(r'OPENAI +api\.openai\.com', first.split('NAMES LOOKED UP')[1]), first
        assert f'mycli -> 127.0.0.1:{server.server_port}' in first and 'INCOMPLETE' not in text, first
        assert 'example.com:443' in only and 'www.google.com:443' not in only and 'flagged' in only, only
        assert 'example.com:443' not in except_ and 'www.google.com:443' in except_, except_
        assert 'finished' in final
        print('PASS: short connections are captured, named and attributed; filters hide but count')

        text = run([curl + 'https://example.com; sleep 4'], ['/audit on 3s', 'go', '/audit', '/quit', 'n'], '-y')
        assert text.count('Audit since') == 2 and text.count('· finished') == 2, text
        assert 'example.com:443' in text.split('Audit since')[1], text
        text = run(['true'], [], '-y', '--audit', 'go')
        assert 'Nothing unexpected left the lab' in text and '· finished' in text, text
        time.sleep(.2)
        assert captures() == before
        print('PASS: time limit, --audit in single-shot mode, no capture left running')
    server.shutdown()


if __name__ == '__main__':
    main()
