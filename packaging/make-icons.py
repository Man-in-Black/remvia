#!/usr/bin/env python3
"""Erzeugt die App-Icons aus der Logo-Geometrie (wie assets/remvia.svg).

    python3 packaging/make-icons.py

Ergebnis: packaging/windows/remvia.ico und packaging/macos/remvia.icns.
Benötigt Pillow. Gezeichnet wird 4-fach überabgetastet und dann verkleinert.
"""
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
TOP, BOTTOM = (0x7A, 0x92, 0xFF), (0x43, 0x62, 0xF0)
CURSOR = [(28, 18), (28, 35), (31.5, 32.7), (34.3, 38.6), (37.8, 36.3), (35, 30.4), (40.4, 30.4)]


def render(size: int, body: float, radius: float, shadow: bool = False) -> Image.Image:
    """Logo auf `size` Pixel; `body` = Kantenlänge der Kachel als Anteil."""
    ss = 4
    n = size * ss
    img = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    side = n * body
    x0 = (n - side) / 2
    y0 = x0

    if shadow:
        # Weicher Schatten unter der Kachel (macOS-Stil).
        from PIL import ImageFilter

        sh = Image.new("RGBA", (n, n), (0, 0, 0, 0))
        ImageDraw.Draw(sh).rounded_rectangle(
            (x0, y0 + n * 0.012, x0 + side, y0 + side + n * 0.012), side * radius, fill=(0, 0, 0, 90)
        )
        img = Image.alpha_composite(img, sh.filter(ImageFilter.GaussianBlur(n * 0.012)))

    # Kachel mit senkrechtem Verlauf.
    grad = Image.new("RGBA", (n, n))
    gd = ImageDraw.Draw(grad)
    for y in range(n):
        t = min(max((y - y0) / side, 0), 1)
        gd.line([(0, y), (n, y)], fill=tuple(round(a + (b - a) * t) for a, b in zip(TOP, BOTTOM)) + (255,))
    mask = Image.new("L", (n, n), 0)
    ImageDraw.Draw(mask).rounded_rectangle((x0, y0, x0 + side, y0 + side), side * radius, fill=255)
    img.paste(grad, (0, 0), mask)

    # Glyph im 64er-Raster; die Kachel entspricht dort 2..62.
    s = side / 60

    def p(x, y):
        return (x0 + (x - 2) * s, y0 + (y - 2) * s)

    d = ImageDraw.Draw(img)
    w = 4 * s
    a, b = p(13, 15), p(51, 42)
    d.rounded_rectangle((a[0] - w / 2, a[1] - w / 2, b[0] + w / 2, b[1] + w / 2), 7 * s, fill="white")
    d.rounded_rectangle((a[0] + w / 2, a[1] + w / 2, b[0] - w / 2, b[1] - w / 2), 3 * s, fill=(0, 0, 0, 0))
    # Innenfläche wieder mit dem Verlauf füllen (Loch statt Transparenz).
    inner = Image.new("L", (n, n), 0)
    ImageDraw.Draw(inner).rounded_rectangle((a[0] + w / 2, a[1] + w / 2, b[0] - w / 2, b[1] - w / 2), 3 * s, fill=255)
    img.paste(grad, (0, 0), inner)
    d = ImageDraw.Draw(img)
    d.rectangle((*p(30, 42), *p(34, 48)), fill="white")
    l, r = p(23, 49), p(41, 49)
    d.line([l, r], fill="white", width=round(w))
    for c in (l, r):
        d.ellipse((c[0] - w / 2, c[1] - w / 2, c[0] + w / 2, c[1] + w / 2), fill="white")
    d.polygon([p(x, y) for x, y in CURSOR], fill="white")

    return img.resize((size, size), Image.LANCZOS)


def main() -> None:
    # Windows: fast randlos wie das SVG.
    ico = [render(s, 60 / 64, 14 / 60) for s in (256, 64, 48, 32, 24, 16)]
    ico[0].save(HERE / "windows" / "remvia.ico", sizes=[(i.width, i.height) for i in ico], append_images=ico[1:])
    # macOS: Kachel 824/1024 mit Rand und Schatten (Apple-Raster).
    mac = render(1024, 824 / 1024, 0.225, shadow=True)
    mac.save(HERE / "macos" / "remvia.icns")
    mac.save(HERE / "macos" / "preview.png")
    print("ok")


if __name__ == "__main__":
    main()
