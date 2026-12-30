#!/usr/bin/env python3
"""Draw a tmux pane as a PNG, for the pictures in docs/images.

    tmux capture-pane -ept <pane> | tools/screenshot.py out.png [--rows A:B]

Needs Pillow and the fonts Hack and DejaVu Sans Mono.
"""
import re
import sys
import unicodedata

from PIL import Image, ImageDraw, ImageFont

SIZE, PAD = 17, 14
FONTS = '/usr/share/fonts/truetype/'
BACK, FORE = (13, 14, 17), (214, 216, 220)
BASIC = [(40, 42, 46), (224, 92, 92), (92, 200, 110), (222, 190, 90), (100, 150, 240), (200, 120, 220), (90, 215, 225), (214, 216, 220),
         (110, 112, 118), (255, 120, 120), (120, 230, 140), (245, 215, 120), (130, 175, 255), (225, 150, 240), (130, 240, 250), (255, 255, 255)]


def color(n):
    if n < 16: return BASIC[n]
    if n >= 232: return (8 + (n - 232) * 10,) * 3
    n -= 16
    return tuple(0 if v == 0 else 55 + v * 40 for v in (n // 36, n // 6 % 6, n % 6))


def cells(text):
    """Rows of (character, color, background, bold, underlined)."""
    rows = []
    fore, back, bold, line, invert = FORE, None, False, False, False
    for row in text.split('\n'):
        out = []
        for part in re.split(r'(\x1b\[[0-9;:]*m|\x1b\]8;.*?\x1b\\)', row):
            if part.startswith('\x1b]'): continue
            if not part.startswith('\x1b['):
                out += [(c, (back or BACK) if invert else fore, fore if invert else back, bold, line) for c in part]
                continue
            codes = [int(c or 0) for c in re.split('[;:]', part[2:-1])]
            while codes:
                code = codes.pop(0)
                if code == 0: fore, back, bold, line, invert = FORE, None, False, False, False
                elif code == 1: bold = True
                elif code == 22: bold = False
                elif code == 4: line = True
                elif code == 24: line = False
                elif code == 7: invert = True
                elif code == 27: invert = False
                elif code == 39: fore = FORE
                elif code == 49: back = None
                elif 30 <= code <= 37 or 90 <= code <= 97: fore = BASIC[code - 30 if code < 90 else code - 82]
                elif 40 <= code <= 47 or 100 <= code <= 107: back = BASIC[code - 40 if code < 100 else code - 92]
                elif code in (38, 48) and codes:
                    kind = codes.pop(0)
                    value = color(codes.pop(0)) if kind == 5 else tuple(codes.pop(0) for _ in range(3))
                    if code == 38: fore = value
                    else: back = value
        rows.append(out)
    return rows


def main():
    rows = cells(sys.stdin.read().rstrip('\n'))
    if '--rows' in sys.argv:
        first, last = sys.argv[sys.argv.index('--rows') + 1].split(':')
        rows = rows[int(first or 0):int(last) if last else None]
    normal, strong = (ImageFont.truetype(f'{FONTS}hack/Hack-{name}.ttf', SIZE) for name in ('Regular', 'Bold'))
    other = ImageFont.truetype(f'{FONTS}dejavu/DejaVuSansMono.ttf', SIZE)
    known = set(__import__('fontTools.ttLib', fromlist=['TTFont']).TTFont(f'{FONTS}hack/Hack-Regular.ttf').getBestCmap())
    wide, high = normal.getlength('M'), SIZE + 5
    columns = max(sum(2 if unicodedata.east_asian_width(c[0]) in 'WF' else 1 for c in row) for row in rows)
    image = Image.new('RGB', (int(columns * wide) + 2 * PAD, len(rows) * high + 2 * PAD), BACK)
    draw = ImageDraw.Draw(image)
    for y, row in enumerate(rows):
        x, top = PAD, PAD + y * high
        for char, fore, back, bold, line in row:
            if back: draw.rectangle((x, top, x + wide - 1, top + high - 1), fill=back)
            middle, center = top + high // 2, x + wide / 2
            # Drawn rather than written, so that lines have no gaps.
            if char == '─': draw.line((x, middle, x + wide, middle), fill=fore)
            elif char == '│': draw.line((center, top, center, top + high), fill=fore)
            elif char != ' ': draw.text((x, top + 1), char, font=(strong if bold else normal) if ord(char) in known else other, fill=fore)
            if line: draw.line((x, top + high - 2, x + wide, top + high - 2), fill=fore)
            x += wide * (2 if unicodedata.east_asian_width(char) in 'WF' else 1)
    image.save(sys.argv[1], optimize=True)


if __name__ == '__main__':
    main()
