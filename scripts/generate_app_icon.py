"""Generate the original dev-sidecar-gpui application icon.

The artwork is an original geometric mark (two opposing arrows on a rounded
blue gradient tile). It is not copied from the upstream project or any other
trademark. Run with Pillow installed:

    python scripts/generate_app_icon.py

Outputs:
    crates/ds-gpui/assets/app.ico   (16/24/32/48/64/128/256 px)
    crates/ds-gpui/assets/app.png   (256 px preview)
"""

from pathlib import Path

from PIL import Image, ImageDraw

MASTER = 1024
ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "crates" / "ds-gpui" / "assets"

START = (37, 99, 235)   # #2563EB
END = (15, 46, 107)     # #0F2E6B
ARROW = (255, 255, 255, 255)


def lerp(a, b, t):
    return tuple(round(a[i] + (b[i] - a[i]) * t) for i in range(3))


def build_master() -> Image.Image:
    gradient = Image.new("RGBA", (MASTER, MASTER))
    pixels = gradient.load()
    for y in range(MASTER):
        for x in range(MASTER):
            t = (x + y) / (2 * (MASTER - 1))
            pixels[x, y] = lerp(START, END, t) + (255,)

    tile_mask = Image.new("L", (MASTER, MASTER), 0)
    ImageDraw.Draw(tile_mask).rounded_rectangle(
        [0, 0, MASTER - 1, MASTER - 1], radius=int(MASTER * 0.22), fill=255
    )
    tile = Image.new("RGBA", (MASTER, MASTER), (0, 0, 0, 0))
    tile.paste(gradient, (0, 0), tile_mask)

    arrows = Image.new("RGBA", (MASTER, MASTER), (0, 0, 0, 0))
    draw = ImageDraw.Draw(arrows)
    m = MASTER

    # Top arrow: points right (proxy request going upstream).
    draw.rectangle([0.20 * m, 0.335 * m, 0.70 * m, 0.420 * m], fill=ARROW)
    draw.polygon(
        [
            (0.63 * m, 0.220 * m),
            (0.86 * m, 0.3775 * m),
            (0.63 * m, 0.535 * m),
        ],
        fill=ARROW,
    )

    # Bottom arrow: points left (response coming back).
    draw.rectangle([0.30 * m, 0.585 * m, 0.80 * m, 0.670 * m], fill=ARROW)
    draw.polygon(
        [
            (0.37 * m, 0.470 * m),
            (0.14 * m, 0.6275 * m),
            (0.37 * m, 0.785 * m),
        ],
        fill=ARROW,
    )

    return Image.alpha_composite(tile, arrows)


def main() -> None:
    ASSETS.mkdir(parents=True, exist_ok=True)
    master = build_master()
    preview = master.resize((256, 256), Image.LANCZOS)
    preview.save(ASSETS / "app.png", optimize=True)

    sizes = [16, 24, 32, 48, 64, 128, 256]
    frames = [master.resize((size, size), Image.LANCZOS) for size in sizes]
    frames[-1].save(
        ASSETS / "app.ico",
        format="ICO",
        sizes=[(size, size) for size in sizes],
        append_images=frames[:-1],
    )
    print(f"wrote {ASSETS / 'app.ico'} and {ASSETS / 'app.png'}")


if __name__ == "__main__":
    main()
