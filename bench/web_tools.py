"""Read-only web search and page fetch through the oMLX server, as function-calling tools.

Shared by tested models (open-book runs) and API judges, so both look things up the
same way. Nothing is executed; a page is only text for the model to read.
"""
import hashlib
import ipaddress
import json
import os
import re
import socket
import threading
import urllib.parse
import urllib.request
from pathlib import Path

PAGE_CHARS = 12000
LOCKS, LOCKS_LOCK = {}, threading.Lock()
NAT64 = ipaddress.ip_network("64:ff9b::/96")              # can embed a private IPv4 address
TOOLS = [
    {"type": "function", "function": {
        "name": "web_search", "description": "Search the web. Returns titles, URLs and snippets.",
        "parameters": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}}},
    {"type": "function", "function": {
        "name": "web_fetch",
        "description": "Read a public web page or raw source file as text. Long pages are cut; give `find` to get only the "
                       "lines around a word, such as an option name.",
        "parameters": {"type": "object", "properties": {"url": {"type": "string"}, "find": {"type": "string"}},
                       "required": ["url"]}}},
]


def public_ip(ip):
    return ip.is_global and not (ip.is_multicast or ip.is_reserved or ip in NAT64)


def public_url(url):
    """Only http(s) to public addresses: a model must not reach the LAN or the server's own admin API.

    The oMLX server checks this too, also for redirects it follows; this is the first of two locks.
    """
    try:
        parts = urllib.parse.urlsplit(url)
        if parts.scheme not in ("http", "https") or not parts.hostname or "\\" in url or "@" in parts.netloc:
            return False
        found = socket.getaddrinfo(parts.hostname, None, type=socket.SOCK_STREAM)
        return bool(found) and all(public_ip(ipaddress.ip_address(a[4][0].split("%")[0])) for a in found)
    except (OSError, ValueError):
        return False


def around(text, word, context=4):
    lines, keep = text.splitlines(), set()
    for i, line in enumerate(lines):
        if word.lower() in line.lower():
            keep.update(range(max(0, i - context), min(len(lines), i + context + 1)))
    return "\n".join(f"{i + 1}: {lines[i]}" for i in sorted(keep)) or f"{word!r} does not occur in this page ({len(lines)} lines)."


class WebTools:
    def __init__(self, base, key, cache=None):
        self.base, self.key, self.cache = base, key, Path(cache) if cache else None

    def _post(self, path, body):
        req = urllib.request.Request(self.base + path, data=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json", "Authorization": f"Bearer {self.key}"})
        with urllib.request.urlopen(req, timeout=60) as resp:
            return json.load(resp)

    def _cached(self, path, body):
        """Answer from disk when the same thing was asked before. Only successful results are kept."""
        if not self.cache:
            return self._post(path, body)
        name = hashlib.sha256(json.dumps([path, body], sort_keys=True).encode()).hexdigest()[:32]
        file = self.cache / f"{name}.json"
        with LOCKS_LOCK:
            lock = LOCKS.setdefault(str(file), threading.Lock())
        with lock:                                         # threads that ask the same thing wait for the first one
            try:
                return json.loads(file.read_text(encoding="utf-8"))["answer"]
            except (OSError, ValueError, KeyError):
                pass
            answer = self._post(path, body)
            if answer.get("ok"):
                self.cache.mkdir(parents=True, exist_ok=True)
                temp = file.with_suffix(f".{os.getpid()}.tmp")
                temp.write_text(json.dumps({"path": path, "asked": body, "answer": answer}, ensure_ascii=False), encoding="utf-8")
                temp.replace(file)
            return answer

    def call(self, name, arguments):
        """(what was asked, result text); errors come back as text so the model can go on."""
        try:
            args = json.loads(arguments or "{}")
            if name == "web_search":
                query = " ".join(str(args["query"]).split())
                data = self._cached("/v1/web/search", {"query": query})
                hits = [f"{h.get('title') or ''}\n{h.get('url') or ''}\n{re.sub('<[^>]+>', '', h.get('snippet') or '')}"
                        for h in data.get("results") or []]
                return f"search: {query}", "\n\n".join(hits) or f"No results. {data.get('error') or ''}"
            if name == "web_fetch":
                url, word = str(args["url"]), str(args.get("find") or "")
                label = f"read: {url}" + (f" (find {word})" if word else "")
                if not public_url(url):
                    return label, "Error: only public http(s) pages can be read."
                data = self._cached("/v1/web/fetch", {"url": url})
                text = str(data.get("content") or f"Error: {data.get('error') or 'empty page'}")
                text = around(text, word) if word and data.get("ok") else text
                return label, text[:PAGE_CHARS] + ("\n[cut]" if len(text) > PAGE_CHARS else "")
            return name, f"Error: unknown tool {name}"
        except (KeyError, TypeError, AttributeError, ValueError, OSError) as exc:
            return name, f"Error: {exc}"
