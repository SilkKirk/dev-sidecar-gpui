"""Build the dev-sidecar-gpui application icon from the project artwork.

The source artwork (`crates/ds-gpui/assets/app-source.png`) is a 360x360
square crop of a user-provided illustration: it is cropped to focus on the
character's face and flower. This script adds a rounded, transparent-corner
mask so it reads well as a Windows icon and exports the multi-size ICO.

Run with Pillow installed:

    python scripts/generate_app_icon.py

Outputs:
    crates/ds-gpui/assets/app.png   (256 px preview)
    crates/ds-gpui/assets/app.ico   (16/24/32/48/64/128/256 px)
"""

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "crates" / "ds-gpui" / "assets"
SOURCE = ASSETS / "app-source.png"
SIZES = [16, 24, 32, 48, 64, 128, 256]
CORNER_RADIUS = 0.22


def rounded(image: Image.Image, radius_fraction: float = CORNER_RADIUS) -> Image.Image:
    """Apply a rounded-corner alpha mask; outside the mask stays transparent."""
    width, height = image.size
    mask = Image.new("L", (width, height), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [0, 0, width - 1, height - 1],
        radius=int(min(width, height) * radius_fraction),
        fill=255,
    )
    out = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    out.paste(image, (0, 0), mask)
    return out


def main() -> None:
    master = Image.open(SOURCE).convert("RGBA")
    if master.width != master.height:
        side = min(master.width, master.height)
        left = (master.width - side) // 2
        top = (master.height - side) // 2
        master = master.crop((left, top, left + side, top + side))

    frames = {
        size: rounded(master.resize((size, size), Image.LANCZOS)) for size in SIZES
    }
    frames[256].save(ASSETS / "app.png", optimize=True)
    # Pillow's ICO writer derives every requested size from the base image, so
    # the 256 px rounded frame yields proportionally rounded smaller frames.
    frames[256].save(
        ASSETS / "app.ico",
        format="ICO",
        sizes=[(size, size) for size in SIZES],
    )
    print(f"wrote {ASSETS / 'app.ico'} and {ASSETS / 'app.png'}")


if __name__ == "__main__":
    main()
