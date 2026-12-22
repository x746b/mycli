#!/usr/bin/env python3
"""Build crates/mycli/data/words.bin.gz, the word model for typing predictions.

    curl -O https://downloads.tatoeba.org/exports/per_language/eng/eng_sentences.tsv.bz2
    curl -LO https://huggingface.co/datasets/OpenAssistant/oasst2/resolve/main/2023-11-05_oasst2_ready.messages.jsonl.gz
    python3 tools/build-words.py eng_sentences.tsv.bz2 2023-11-05_oasst2_ready.messages.jsonl.gz [held-out.txt]

Sources: Tatoeba sentences, https://tatoeba.org, CC BY 2.0 FR; OpenAssistant
OASST2, Apache 2.0. The file holds word counts only, no text.

Format, gzip: "MYW1", then varints. Words are sorted by bytes and numbered in
that order. Lists of ids are ascending and stored as differences.
    number of words
    per word: length, bytes, count
    number of pairs contexts;  per context: id difference, n, n x (id difference, count)
    number of triple contexts; per context: first id difference, second id, n, n x (id difference, count)
"""
import bz2
import collections
import gzip
import json
import re
import sys
import zlib

TOKEN = re.compile(r"[A-Za-z]+(?:['’][A-Za-z]+)*|[^\sA-Za-z]+")
MAX_WORDS = 50_000
# Never offered, whatever their count.
BLOCKED = re.compile(r"(fuck|shit|nigg|cunt|faggot|whore|slut|rape|bitch|dick|cock|pussy|porn|penis|vagina|masturbat|orgasm|retard)")


def sentences(text):
    """Runs of words; anything but a comma or quote between them ends a run."""
    text = re.sub(r"```.*?(```|$)", "\n", text, flags=re.S)
    for line in re.split(r"[\n.!?:;()\[\]{}|<>=*#`]+", text):
        run = []
        for token in TOKEN.findall(line.replace("’", "'")):
            if token[0].isascii() and token[0].isalpha(): run.append(token)
            elif token.strip(",'\"“”-"): yield run; run = []
        yield run


def main():
    one, two, three = collections.Counter(), collections.Counter(), collections.Counter()
    capital, inner, asked = collections.Counter(), collections.Counter(), collections.Counter()

    def add(text, weight, prompt=False):
        for run in sentences(text):
            words = [w.lower() for w in run]
            for at, word in enumerate(words):
                one[word] += weight
                if prompt: asked[word] += 1
                if at:
                    inner[word] += 1
                    capital[word] += run[at][0].isupper()
                    two[words[at - 1], word] += weight
                if at > 1: three[words[at - 2], words[at - 1], word] += weight

    with bz2.open(sys.argv[1], "rt", encoding="utf-8") as file:
        for line in file: add(line.rstrip("\n").split("\t")[2], 1)
    held = open(sys.argv[3], "w") if len(sys.argv) > 3 else None
    with gzip.open(sys.argv[2], "rt", encoding="utf-8") as file:
        for line in file:
            message = json.loads(line)
            if message["lang"] != "en" or message.get("deleted"): continue
            prompt = message["role"] == "prompter"
            if prompt and zlib.crc32(message["text"].encode()) % 50 == 0:
                if held and len(message["text"]) < 400: held.write(" ".join(message["text"].split()) + "\n")
                continue
            add(message["text"], 6 if prompt else 1, prompt)

    def wanted(word):
        name = inner[word] and capital[word] / inner[word] > .6 and asked[word] < 5
        return len(word) < 25 and one[word] >= 8 and not name and not BLOCKED.search(word) and (len(word) > 1 or word in "ai")

    words = sorted(w for w, _ in [(w, c) for w, c in one.most_common() if wanted(w)][:MAX_WORDS])
    ids = {w: n for n, w in enumerate(words)}
    out = bytearray(b"MYW1")

    def number(value):
        while value > 127: out.append(value & 127 | 128); value >>= 7
        out.append(value)

    def followers(items):
        number(len(items))
        last = 0
        for word, count in sorted(items): number(word - last); number(count); last = word

    number(len(words))
    for word in words: number(len(word)); out.extend(word.encode()); number(one[word])
    pairs = collections.defaultdict(list)
    for (a, b), count in two.items():
        if count >= 4 and a in ids and b in ids: pairs[ids[a]].append((ids[b], count))
    number(len(pairs))
    last = 0
    for a in sorted(pairs): number(a - last); last = a; followers(pairs[a])
    triples = collections.defaultdict(list)
    for (a, b, c), count in three.items():
        if count >= 8 and a in ids and b in ids and c in ids: triples[ids[a], ids[b]].append((ids[c], count))
    number(len(triples))
    last = 0
    for a, b in sorted(triples): number(a - last); number(b); last = a; followers(triples[a, b])
    data = gzip.compress(bytes(out), 9, mtime=0)
    with open("crates/mycli/data/words.bin.gz", "wb") as file: file.write(data)
    print(f"{len(words)} words, {sum(map(len, pairs.values()))} pairs, {sum(map(len, triples.values()))} triples: "
          f"{len(out) / 1e6:.1f} MB, compressed {len(data) / 1e6:.2f} MB")


if __name__ == "__main__":
    main()
