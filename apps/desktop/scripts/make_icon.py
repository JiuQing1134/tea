"""Generate the Tessera desktop icon: a simple light "Tea" letter-mark tile.

Concept: a calm, light product icon — rounded tile with a soft sky-blue
gradient and the letters "Tea" (Tessera) in the brand blue. Light palette,
no dark navy/black surfaces.

Usage: python apps/desktop/scripts/make_icon.py <out-dir>

Writes icon.ico (16/32/48/128/256), 32x32.png, 128x128.png, 128x128@2x.png,
icon.png and copies icon.png to <apps/desktop>/dist/icon.png (favicon).
Requires Pillow (PIL).
"""
import sys
from pathlib import Path

try:
    from PIL import Image, ImageDraw, ImageFont
except ImportError:  # pragma: no cover
    sys.exit("Pillow is required: python -m pip install pillow")

SIZE = 1024  # master render size, downsampled with LANCZOS

# Light palette (matches the desktop UI tokens).
TOP = (248, 252, 255)      # #F8FCFF
BOTTOM = (218, 237, 255)   # #DAEDFF
BORDER = (188, 219, 255)   # #BCDBFF
TEXT = (47, 139, 255)      # #2F8BFF
TEXT_SHADOW = (206, 231, 255)

FONT_CANDIDATES = [
    r"C:\Windows\Fonts\seguisb.ttf",   # Segoe UI Semibold
    r"C:\Windows\Fonts\segoeuib.ttf",  # Segoe UI Bold
    r"C:\Windows\Fonts\arialbd.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
]


def _load_font(size: int) -> ImageFont.FreeTypeFont:
    for path in FONT_CANDIDATES:
        try:
            return ImageFont.truetype(path, size)
        except OSError:
            continue
    return ImageFont.load_default()


def render_master() -> Image.Image:
    img = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    # Vertical gradient inside a rounded-square mask.
    grad = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    gd = ImageDraw.Draw(grad)
    for y in range(SIZE):
        t = y / (SIZE - 1)
        r = round(TOP[0] * (1 - t) + BOTTOM[0] * t)
        g = round(TOP[1] * (1 - t) + BOTTOM[1] * t)
        b = round(TOP[2] * (1 - t) + BOTTOM[2] * t)
        gd.line([(0, y), (SIZE, y)], fill=(r, g, b, 255))
    mask = Image.new("L", (SIZE, SIZE), 0)
    md = ImageDraw.Draw(mask)
    md.rounded_rectangle([0, 0, SIZE - 1, SIZE - 1], radius=236, fill=255)
    tile = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    tile.paste(grad, (0, 0), mask)

    # Soft glossy highlight in the top-left corner (subtle, light).
    hl = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    hd = ImageDraw.Draw(hl)
    hd.ellipse([-260, -420, SIZE + 160, 300], fill=(255, 255, 255, 120))
    hl.putalpha(Image.composite(hl.getchannel("A"), Image.new("L", (SIZE, SIZE), 0), mask))
    tile = Image.alpha_composite(tile, hl)
    tile.putalpha(mask)

    draw = ImageDraw.Draw(tile)
    # Inner border.
    inset = 10
    draw.rounded_rectangle(
        [inset, inset, SIZE - 1 - inset, SIZE - 1 - inset],
        radius=228,
        outline=BORDER,
        width=12,
    )

    # "Tea" wordmark, optically centered.
    text = "Tea"
    font = _load_font(430)
    bbox = draw.textbbox((0, 0), text, font=font)
    tw, th = bbox[2] - bbox[0], bbox[3] - bbox[1]
    x = (SIZE - tw) / 2 - bbox[0]
    y = (SIZE - th) / 2 - bbox[1] - 18  # optical lift
    # Soft light shadow for a gentle embossed look.
    draw.text((x, y + 14), text, font=font, fill=TEXT_SHADOW)
    draw.text((x, y), text, font=font, fill=TEXT)

    # Tiny mint accent dot (subtle, top-right of the word).
    dot_r = 34
    cx, cy = SIZE - 150, 170
    draw.ellipse([cx - dot_r, cy - dot_r, cx + dot_r, cy + dot_r], fill=(31, 182, 166, 255))

    return tile


def _resize(master: Image.Image, size: int) -> Image.Image:
    return master.resize((size, size), Image.Resampling.LANCZOS)


def main() -> None:
    if len(sys.argv) < 2:
        sys.exit("usage: python make_icon.py <out-dir>")
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    master = render_master()

    ico_sizes = [16, 32, 48, 128, 256]
    frames = [_resize(master, s) for s in ico_sizes]
    # Pillow writes all requested sizes into a single .ico.
    frames[-1].save(out / "icon.ico", format="ICO", sizes=[(s, s) for s in ico_sizes])

    _resize(master, 32).save(out / "32x32.png")
    _resize(master, 128).save(out / "128x128.png")
    _resize(master, 256).save(out / "128x128@2x.png")
    icon_png = _resize(master, 512)
    icon_png.save(out / "icon.png")

    # Copy the favicon next to the static frontend if the standard layout is used.
    dist = out.parent.parent / "dist"
    if dist.is_dir():
        _resize(master, 256).save(dist / "icon.png")
        print(f"favicon: {dist / 'icon.png'}")
    print(f"icons written to {out}")


if __name__ == "__main__":
    main()
