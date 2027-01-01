"""Draws assets/clippa.ico: crop marks around a red dot. Needs Pillow; the result is committed."""
from PIL import Image, ImageDraw
import os
S = 1024
def draw(size):
    im = Image.new("RGBA", (S, S), (0, 0, 0, 0)); d = ImageDraw.Draw(im)
    pad = 0 if size <= 24 else 40
    d.rounded_rectangle((pad, pad, S - pad, S - pad), 230, fill=(20, 20, 23, 255))
    w = {16: 120, 20: 110, 24: 100}.get(size, 76)
    a, b, l = 250, S - 250, 190
    white = (244, 244, 246, 255)
    for x, sx in ((a, 1), (b, -1)):
        for y, sy in ((a, 1), (b, -1)):
            for (x0, y0, x1, y1) in ((x, y, x + sx * l, y), (x, y, x, y + sy * l)):
                d.line((x0, y0, x1, y1), fill=white, width=w)
                for (cx, cy) in ((x0, y0), (x1, y1)):
                    d.ellipse((cx - w / 2, cy - w / 2, cx + w / 2, cy + w / 2), fill=white)
    r = 120 if size > 24 else 130
    d.ellipse((S / 2 - r, S / 2 - r, S / 2 + r, S / 2 + r), fill=(229, 72, 77, 255))
    return im.resize((size, size), Image.LANCZOS)
sizes = [256, 64, 48, 40, 32, 24, 20, 16]
ims = [draw(s) for s in sizes]
out = os.path.join(os.path.dirname(__file__), "..", "assets")
ims[0].save(os.path.join(out, "clippa.ico"), sizes=[(s, s) for s in sizes], append_images=ims[1:])
ims[0].save(os.path.join(out, "logo.png"))
