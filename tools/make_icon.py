"""Draws vendor/icon.ico and ui/Assets/AppIcon.ico: a flat purple tile with a white
record dot inside a white ring ("clip / replay"). Needs Pillow.

    python tools/make_icon.py [preview.png]
"""
import os, sys
from PIL import Image, ImageDraw

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TILE = (124, 77, 255, 255)
MARK = (255, 255, 255, 255)
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]


def render(n):
    big = 1024
    k = big / 1024
    im = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle([24, 24, big - 24, big - 24], radius=210, fill=TILE)
    c = big / 2
    w = 90 if n <= 32 else 70             # thicker ring stays readable in the tray
    d.ellipse([c - 300, c - 300, c + 300, c + 300], outline=MARK, width=w)
    d.ellipse([c - 150, c - 150, c + 150, c + 150], fill=MARK)
    return im.resize((n, n), Image.LANCZOS)


def main():
    imgs = [render(n) for n in SIZES]
    for out in (os.path.join(ROOT, "vendor", "icon.ico"), os.path.join(ROOT, "ui", "Assets", "AppIcon.ico")):
        imgs[-1].save(out, format="ICO", sizes=[(n, n) for n in SIZES], append_images=imgs[:-1])
        print("wrote", out)
    if len(sys.argv) > 1:                 # preview on dark and light backgrounds
        show = [imgs[-1], imgs[6], imgs[5], imgs[3], imgs[0]]
        wdt = sum(i.width for i in show) + 24 * (len(show) + 1)
        prev = Image.new("RGBA", (wdt, 560))
        for row, bg in ((0, (32, 32, 32, 255)), (280, (243, 243, 243, 255))):
            prev.paste(Image.new("RGBA", (wdt, 280), bg), (0, row))
            x = 24
            for i in show:
                prev.paste(i, (x, row + 12), i)
                x += i.width + 24
        prev.save(sys.argv[1])


if __name__ == "__main__":
    main()
