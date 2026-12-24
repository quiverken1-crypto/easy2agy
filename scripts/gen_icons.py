"""Generate authentic Google Antigravity 4-color glowing rounded-arch icons.

Outputs:
- assets/icon.ico     (16, 32, 48, 256 multi-resolution Windows icon)
- assets/tray.rgba    (32x32 raw RGBA for native window & tray icon)
- assets/icon_512.png (512x512 PNG for macOS .icns packaging)
"""
import math
import os
import struct
import zlib


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def smoothstep(edge0: float, edge1: float, x: float) -> float:
    t = max(0.0, min(1.0, (x - edge0) / (edge1 - edge0)))
    return t * t * (3.0 - 2.0 * t)


def sample_google_ag_mesh(nx: float, ny: float) -> tuple[float, float, float]:
    """Authentic Google Antigravity 4-color glowing gradient across the arch.

    Lower-left leg:  Google Red    #FC413D (252, 65, 61)
    Upper-left arc:  Google Yellow #FFE432 (255, 228, 50)
    Upper-right arc: Google Green  #00B95C (0, 185, 92)
    Lower-right leg: Google Blue   #3186FF (49, 134, 255)
    """
    # Map arch position using smooth radial/positional weights (nx, ny in [-1, 1])
    anchors = [
        ((-0.56,  0.52), (252.0,  65.0,  61.0), 0.56),  # Red (left foot)
        ((-0.26, -0.34), (255.0, 214.0,  46.0), 0.54),  # Yellow (upper-left)
        (( 0.24, -0.36), (  0.0, 194.0, 102.0), 0.54),  # Green (upper-right)
        (( 0.56,  0.50), ( 49.0, 134.0, 255.0), 0.62),  # Blue (right foot)
    ]
    w_sum = 0.0
    r = g = b = 0.0
    for (ax, ay), (cr, cg, cb), sigma in anchors:
        d2 = (nx - ax) ** 2 + (ny - ay) ** 2
        w = math.exp(-d2 / (2.0 * sigma * sigma))
        r += cr * w
        g += cg * w
        b += cb * w
        w_sum += w
    if w_sum > 1e-6:
        r /= w_sum
        g /= w_sum
        b /= w_sum
    # Gentle luminous boost near the crest for authentic Antigravity glow
    crest_boost = math.exp(-((nx * nx) / 0.22 + ((ny + 0.50) ** 2) / 0.25)) * 0.16
    r = min(255.0, r + (255.0 - r) * crest_boost)
    g = min(255.0, g + (255.0 - g) * crest_boost)
    b = min(255.0, b + (255.0 - b) * crest_boost)
    return (r, g, b)


def build_arch_spine() -> list[tuple[float, float, float]]:
    """Precompute dense spine samples (x, y, radius) of the iconic rounded Antigravity 'A' arch."""
    pts: list[tuple[float, float, float]] = []
    # Parametric inverted-U / A arch with subtle outward-flaring feet (s in [-1, 1])
    steps = 28
    for i in range(steps + 1):
        s = -1.0 + 2.0 * (i / steps)
        a = abs(s)
        # X flares gracefully outward towards the bottom feet
        x = math.copysign(0.56 * (a ** 0.90) + 0.05 * (a ** 3.0), s)
        # Y rises smoothly to a rounded crest at -0.54 and ends at +0.55
        y = -0.54 + 1.09 * (a ** 1.58)
        # Organic thickness: thick sculpted crest & legs, slightly rounded tapering feet
        rad = 0.165 - 0.018 * (a ** 2.2) + 0.022 * math.exp(-((a - 0.55) ** 2) / 0.08)
        pts.append((x, y, rad))
    return pts


ARCH_SPINE = build_arch_spine()


def arch_sdf(nx: float, ny: float) -> float:
    """Signed distance to the Antigravity rounded arch in normalized [-1, 1]^2 (< 0 inside)."""
    if abs(nx) > 0.96 or ny < -0.92 or ny > 0.94:
        return 0.5
    min_d = 1e9
    for i in range(len(ARCH_SPINE) - 1):
        x0, y0, r0 = ARCH_SPINE[i]
        x1, y1, r1 = ARCH_SPINE[i + 1]
        vx = x1 - x0
        vy = y1 - y0
        seg_len2 = vx * vx + vy * vy
        t = 0.0 if seg_len2 < 1e-9 else max(0.0, min(1.0, ((nx - x0) * vx + (ny - y0) * vy) / seg_len2))
        px = x0 + vx * t
        py = y0 + vy * t
        r = r0 + (r1 - r0) * t
        d = math.hypot(nx - px, ny - py) - r
        if d < min_d:
            min_d = d
    return min_d


def render_rgba(size: int) -> bytearray:
    out = bytearray()
    cx = cy = (size - 1) / 2.0
    half = size / 2.0
    aa = max(1.0 / max(size, 16), 0.014)
    offsets = (-0.25, 0.25)

    for y in range(size):
        for x in range(size):
            r_acc = g_acc = b_acc = a_acc = 0.0
            for oy in offsets:
                for ox in offsets:
                    px = x + ox
                    py = y + oy
                    dx = px - cx
                    dy = py - cy

                    # Sleek Antigravity obsidian squircle tile
                    rx = max(abs(dx) - size * 0.255, 0.0)
                    ry = max(abs(dy) - size * 0.255, 0.0)
                    tile_sdf = math.hypot(rx, ry) - size * 0.215
                    if tile_sdf > 0.8:
                        continue
                    tile_cov = 1.0 if tile_sdf < -0.5 else max(0.0, min(1.0, (0.8 - tile_sdf) / 1.3))

                    nx = dx / (half * 0.92)
                    ny = dy / (half * 0.92)

                    # Obsidian Antigravity surface (#181A20 -> #101115) with subtle top sheen
                    vt = max(0.0, min(1.0, py / size))
                    br = lerp(28.0, 15.0, vt)
                    bg = lerp(30.0, 16.0, vt)
                    bb = lerp(37.0, 21.0, vt)

                    # Subtle 1px rim highlight around squircle
                    if tile_sdf > -1.35:
                        rim = smoothstep(-1.35, -0.3, tile_sdf) * 0.45
                        br = lerp(br, 88.0, rim)
                        bg = lerp(bg, 96.0, rim)
                        bb = lerp(bb, 118.0, rim)

                    # Signed distance to the 4-color Antigravity arch
                    d = arch_sdf(nx, ny)
                    er, eg, eb = sample_google_ag_mesh(nx, ny)

                    # Soft colored ambient halo right around the arch
                    if d > -0.02 and d < 0.42:
                        glow = math.exp(-((max(0.0, d)) ** 2) / 0.038) * 0.28
                        br = min(255.0, br + er * glow)
                        bg = min(255.0, bg + eg * glow)
                        bb = min(255.0, bb + eb * glow)

                    # Solid crisp arch foreground with anti-aliased edge
                    cov = 1.0 - smoothstep(-aa, aa, d)
                    if cov > 0.0:
                        # Subtle inner specular light on top face of arch
                        inner_shine = smoothstep(-0.02, -0.13, d) * max(0.0, -ny * 0.5 + 0.45) * 0.14
                        fr = min(255.0, er + (255.0 - er) * inner_shine)
                        fg = min(255.0, eg + (255.0 - eg) * inner_shine)
                        fb = min(255.0, eb + (255.0 - eb) * inner_shine)
                        br = lerp(br, fr, cov)
                        bg = lerp(bg, fg, cov)
                        bb = lerp(bb, fb, cov)

                    r_acc += br * tile_cov
                    g_acc += bg * tile_cov
                    b_acc += bb * tile_cov
                    a_acc += 255.0 * tile_cov

            if a_acc > 0.01:
                inv = 255.0 / a_acc
                out.extend((
                    int(max(0, min(255, r_acc * inv))),
                    int(max(0, min(255, g_acc * inv))),
                    int(max(0, min(255, b_acc * inv))),
                    int(max(0, min(255, a_acc / 4.0))),
                ))
            else:
                out.extend((0, 0, 0, 0))
    return out


def encode_png(size: int, rgba: bytes) -> bytes:
    stride = size * 4
    rows = [b"\x00" + rgba[y * stride : (y + 1) * stride] for y in range(size)]
    raw = b"".join(rows)

    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def main() -> None:
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    assets = os.path.join(root, "assets")
    os.makedirs(assets, exist_ok=True)

    # 1. Multi-resolution Windows ICO (16, 32, 48, 256)
    sizes = [16, 32, 48, 256]
    pngs = []
    rgba32 = None
    for s in sizes:
        buf = bytes(render_rgba(s))
        if s == 32:
            rgba32 = buf
        pngs.append(encode_png(s, buf))

    header = struct.pack("<HHH", 0, 1, len(sizes))
    offset = 6 + 16 * len(sizes)
    entries = []
    for s, p in zip(sizes, pngs):
        w = 0 if s >= 256 else s
        entries.append(struct.pack("<BBBBHHII", w, w, 0, 0, 1, 32, len(p), offset))
        offset += len(p)

    with open(os.path.join(assets, "icon.ico"), "wb") as f:
        f.write(header + b"".join(entries) + b"".join(pngs))

    # 2. Raw 32x32 RGBA for tray & native window icon
    with open(os.path.join(assets, "tray.rgba"), "wb") as f:
        f.write(rgba32)

    # 3. 512px PNG for macOS .icns packaging
    png512 = encode_png(512, bytes(render_rgba(512)))
    with open(os.path.join(assets, "icon_512.png"), "wb") as f:
        f.write(png512)

    print("Generated authentic Google Antigravity 4-color arch icons (icon.ico, tray.rgba, icon_512.png)")


if __name__ == "__main__":
    main()
