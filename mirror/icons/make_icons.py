#!/usr/bin/env python3
"""Draws the fallback window icons of the stream viewer (256x256 PNG), in the style of the
Smart Connect logo (packaging/dev.smartconnect.Linux.svg). Run from this directory:
    python3 make_icons.py
Needs Pillow. The PNGs are embedded in the viewer; this script only documents how they were made."""
from PIL import Image, ImageDraw

S = 8            # supersampling: the drawing grid is 128 units, drawn at 1024 px
OUT = 256
WHITE, BLUE, DARK = (255, 255, 255, 255), (28, 113, 216, 255), (26, 95, 180, 255)


def canvas():
    top, bottom = (98, 160, 234), (26, 95, 180)
    size = 128 * S
    grad = Image.new("RGBA", (size, size))
    px = grad.load()
    for y in range(size):
        t = y / (size - 1)
        c = tuple(round(top[i] + (bottom[i] - top[i]) * t) for i in range(3)) + (255,)
        for x in range(size):
            px[x, y] = c
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).rounded_rectangle([4 * S, 4 * S, 124 * S, 124 * S], radius=28 * S, fill=255)
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    img.paste(grad, (0, 0), mask)
    return img, ImageDraw.Draw(img, "RGBA")


def rr(d, box, r, fill, outline=None, width=0):
    x0, y0, x1, y1 = [v * S for v in box]
    d.rounded_rectangle([x0, y0, x1, y1], radius=r * S, fill=fill, outline=outline, width=width * S)


def circle(d, cx, cy, r, fill):
    d.ellipse([(cx - r) * S, (cy - r) * S, (cx + r) * S, (cy + r) * S], fill=fill)


def monitor(d, box=(18, 24, 110, 84)):
    x0, y0, x1, y1 = box
    rr(d, box, 8, WHITE)
    rr(d, (x0 + 6, y0 + 6, x1 - 6, y1 - 6), 3, BLUE)
    mid = (x0 + x1) // 2
    rr(d, (mid - 7, y1, mid + 7, y1 + 12), 1, WHITE)
    rr(d, (mid - 20, y1 + 10, mid + 20, y1 + 17), 3.5, WHITE)


def save(img, name):
    img.resize((OUT, OUT), Image.LANCZOS).save(name, optimize=True)


# app: the Smart Connect logo itself (an app stream whose own icon the phone did not provide)
img, d = canvas()
rr(d, (14, 30, 82, 78), 6, WHITE); rr(d, (20, 36, 76, 72), 2, BLUE)
rr(d, (42, 78, 54, 88), 0, WHITE); rr(d, (32, 88, 64, 94), 3, WHITE)
circle(d, 86, 60, 2.5, WHITE); circle(d, 92, 60, 2.5, WHITE)
rr(d, (96, 38, 118, 82), 5, WHITE); rr(d, (99, 43, 115, 74), 1.5, BLUE); circle(d, 107, 78, 1.8, BLUE)
save(img, "app.png")

# mirror: the phone's own screen shown on the PC (a phone inside a monitor)
img, d = canvas()
monitor(d)
rr(d, (52, 36, 76, 72), 4, WHITE); rr(d, (55, 40, 73, 66), 1.5, BLUE); circle(d, 64, 69, 1.6, BLUE)
save(img, "mirror.png")

# desktop: Mobile desktop (the phone as a PC desktop: windows and a taskbar)
img, d = canvas()
monitor(d)
rr(d, (24, 71, 104, 78), 0, DARK)
rr(d, (30, 38, 62, 66), 2, WHITE); rr(d, (30, 38, 62, 44), 2, (160, 200, 245, 255))
rr(d, (66, 44, 98, 66), 2, WHITE); rr(d, (66, 44, 98, 50), 2, (160, 200, 245, 255))
save(img, "desktop.png")

# phone: virtual phone (a second, separate phone with its own apps)
img, d = canvas()
rr(d, (46, 14, 98, 108), 12, (150, 192, 240, 255))            # the second phone behind it
rr(d, (30, 20, 82, 114), 12, WHITE)
rr(d, (36, 30, 76, 100), 3, BLUE)
for ix, x in enumerate((41, 59)):
    for y in (36, 56, 76):
        rr(d, (x, y, x + 14, y + 14), 3.5, WHITE)
rr(d, (47, 106, 65, 109), 1.5, BLUE)
save(img, "phone.png")
print("ok")
