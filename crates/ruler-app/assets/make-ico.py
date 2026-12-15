#!/usr/bin/env python3
"""Draws screen-ruler.ico, the icon embedded in the Windows executable.

Run it from any directory after changing the drawing; it needs Pillow:

    python3 crates/ruler-app/assets/make-ico.py

The drawing is the one in screen-ruler.svg, and the numbers below are that
file's coordinates, in its 256 x 256 box: change both together.

An icon file holds one image per size because a small size is not the large
one reduced. Reduced, the cross would fall between pixels and turn into a
grey blur. So up to 48 px every stroke is placed on whole pixels, and the
only blended pixels are the tile's rounded corners and, at 48 px, the corners
of the caps; from 64 px the strokes land on whole pixels by themselves and
the drawing is rendered as it is.
"""

from pathlib import Path

from PIL import Image, ImageDraw

BOX = 256
TILE_MARGIN, TILE_RADIUS = 16, 48
STROKE = 16
NEAR, CROSSING, FAR = 40, 160, 220  # where the cross starts, crosses and ends
LONG_CAP, SHORT_CAP = 56, 48  # end caps of the long arms and of the short ones
DOT_DIAMETER = 28

PINK, WHITE, DARK = (0xE6, 0x19, 0x5E, 255), (255, 255, 255, 255), (0x1A, 0x1A, 0x1A, 255)

# 20 and 40 px are the 16 and 32 px icons at 125 % scaling.
FITTED_SIZES = (16, 20, 24, 32, 40, 48)
RENDERED_SIZES = (64, 256)

# How many times larger a blended shape is drawn before it is reduced.
OVERSAMPLING = 8


def tile(size, margin, radius):
    """The pink tile alone, with blended rounded corners."""
    n = OVERSAMPLING
    big = Image.new("RGBA", (size * n, size * n), (0, 0, 0, 0))
    ImageDraw.Draw(big).rounded_rectangle(
        [margin * n, margin * n, (size - margin) * n - 1, (size - margin) * n - 1],
        radius=round(radius * n),
        fill=PINK,
    )
    return big.resize((size, size), Image.BOX)


def fitted(size):
    """The icon at a small size, with the cross on whole pixels."""
    k = size / BOX
    margin = max(1, round(TILE_MARGIN * k))
    image = tile(size, margin, TILE_RADIUS * k)
    draw = ImageDraw.Draw(image)
    width = max(1, round(STROKE * k))

    def first_pixel(centre):
        return round(centre * k - width / 2)

    def bar(x0, y0, x1, y1):
        draw.rectangle([x0, y0, x1 - 1, y1 - 1], fill=WHITE)

    crossing = first_pixel(CROSSING)
    # One tile pixel stays between a cap and the tile's edge; rounding alone
    # loses it at the smallest sizes.
    near = max(first_pixel(NEAR), margin + 1)
    far = min(first_pixel(FAR), size - margin - 1 - width)
    bar(near, crossing, far + width, crossing + width)
    bar(crossing, near, crossing + width, far + width)

    def cap(position, length, across_the_horizontal_arm):
        half = max(1, round(length * k / 2))
        if across_the_horizontal_arm:
            box = (position, crossing - half, position + width, crossing + width + half)
        else:
            box = (crossing - half, position, crossing + width + half, position + width)
        bar(*box)
        # From 3 px wide at 48 px, a stroke's end reads as rounded with its
        # corner pixels half blended; a thinner stroke would only blur.
        if width >= 3 and size >= 48:
            x0, y0, x1, y1 = box
            blend = tuple((p + w) // 2 for p, w in zip(PINK, WHITE))
            for corner in ((x0, y0), (x1 - 1, y0), (x0, y1 - 1), (x1 - 1, y1 - 1)):
                image.putpixel(corner, blend)

    cap(near, LONG_CAP, True)
    cap(far, SHORT_CAP, True)
    cap(near, LONG_CAP, False)
    cap(far, SHORT_CAP, False)

    # The dot goes past the stroke only where the stroke is wide enough for
    # the cross to stay readable around it.
    past = 0 if width == 1 else max(0, round((DOT_DIAMETER * k - width) / 2))
    start, end = crossing - past, crossing + width + past - 1
    dot = [start, start, end, end]
    if size >= 32 and past >= 1:
        draw.ellipse(dot, fill=DARK)
    else:
        draw.rectangle(dot, fill=DARK)
    return image


def rendered(size):
    """The icon at a large size: the drawing itself, strokes with round ends."""
    n = OVERSAMPLING
    k = size * n / BOX
    big = Image.new("RGBA", (size * n, size * n), (0, 0, 0, 0))
    draw = ImageDraw.Draw(big)

    def disc(x, y, diameter, fill):
        # Pillow includes the last pixel of a box, hence the `- 1`.
        r = diameter * k / 2
        draw.ellipse([x * k - r, y * k - r, x * k + r - 1, y * k + r - 1], fill=fill)

    def stroke(x0, y0, x1, y1):
        # Horizontal or vertical, given from its lower coordinate up.
        r = STROKE * k / 2
        across, along = (r, 0) if y0 == y1 else (0, r)
        draw.rectangle(
            [x0 * k - along, y0 * k - across, x1 * k + along - 1, y1 * k + across - 1],
            fill=WHITE,
        )
        disc(x0, y0, STROKE, WHITE)
        disc(x1, y1, STROKE, WHITE)

    stroke(NEAR, CROSSING, FAR, CROSSING)
    stroke(CROSSING, NEAR, CROSSING, FAR)
    for position, length in ((NEAR, LONG_CAP), (FAR, SHORT_CAP)):
        half = length / 2
        stroke(position, CROSSING - half, position, CROSSING + half)
        stroke(CROSSING - half, position, CROSSING + half, position)
    disc(CROSSING, CROSSING, DOT_DIAMETER, DARK)

    cross = big.resize((size, size), Image.BOX)
    image = tile(size, round(TILE_MARGIN * size / BOX), TILE_RADIUS * size / BOX)
    image.alpha_composite(cross)
    return image


def main():
    images = [fitted(size) for size in FITTED_SIZES] + [rendered(size) for size in RENDERED_SIZES]
    target = Path(__file__).with_name("screen-ruler.ico")
    # Every size has its own image, which Pillow writes as it is. The largest
    # goes first because Pillow drops the sizes larger than the first image.
    images[-1].save(
        target,
        format="ICO",
        append_images=images[:-1],
        sizes=[image.size for image in images],
    )
    print(f"Wrote {target} ({', '.join(str(image.width) for image in images)} px)")


if __name__ == "__main__":
    main()
