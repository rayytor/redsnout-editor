# Writes nine of the SVGs in data/icons: python3 data/make-search-icons.py data/icons
"""Draws Redsnout Editor's nine search/spelling/library icons in GNOME Adwaita's symbolic style.
Letters, wave, check and grid tiles are Adwaita's own geometry (copied path data, only
moved); every line is a filled outline (no strokes)."""
import math, os, re, sys
OUT = sys.argv[1] if len(sys.argv) > 1 else "."
FILL = "#2e3436"
H = ('<?xml version="1.0" encoding="UTF-8"?>\n<svg height="16px" viewBox="0 0 16 16" '
     'width="16px" xmlns="http://www.w3.org/2000/svg">\n')

def g(v):
    v = round(v, 3)
    return f"{v:g}" if v != 0 else "0"

# ---------- moving Adwaita path data ----------
def move(d, dx, dy):
    toks = re.findall(r"[A-Za-z]|-?(?:\d+\.?\d*|\.\d+)(?:e-?\d+)?", d)
    out, i, cmd, first = [], 0, None, True
    nargs = dict(m=2, l=2, h=1, v=1, c=6, s=4, q=4, t=2, a=7, z=0)
    while i < len(toks):
        t = toks[i]
        if t.isalpha():
            cmd = t; out.append(t); i += 1
            if cmd in "zZ": continue
            continue
        n = nargs[cmd.lower()]
        args = [float(x) for x in toks[i:i + n]]; i += n
        absolute = cmd.isupper() or (first and cmd == "m")
        if absolute:
            if cmd.lower() == "h": args[0] += dx
            elif cmd.lower() == "v": args[0] += dy
            elif cmd.lower() == "a": args[5] += dx; args[6] += dy
            else:
                for k in range(0, n, 2): args[k] += dx; args[k + 1] += dy
        if first and cmd == "m":
            out[-1] = "M"; cmd = "l"  # following pairs are relative lines
            # keep subsequent implicit pairs relative
        first = False
        out.append(" ".join(g(a) for a in args))
    return " ".join(out)

# ---------- outlines of round-capped lines ----------
def area(pts):
    return sum(pts[i][0] * pts[i - 1][1] - pts[i - 1][0] * pts[i][1] for i in range(len(pts))) / 2

def orient(pts, positive=True):
    return pts if (area(pts) > 0) == positive else pts[::-1]

def arc_pts(cx, cy, r, a0, a1, step=10):
    n = max(2, int(abs(a1 - a0) / math.radians(step)) + 1)
    return [(cx + r * math.cos(a0 + (a1 - a0) * k / n), cy + r * math.sin(a0 + (a1 - a0) * k / n)) for k in range(n + 1)]

def seg(p, q, w=2):
    """A line from p to q, w wide, round ends."""
    r = w / 2
    a = math.atan2(q[1] - p[1], q[0] - p[0])
    pts = arc_pts(q[0], q[1], r, a - math.pi / 2, a + math.pi / 2) + \
          arc_pts(p[0], p[1], r, a + math.pi / 2, a + 3 * math.pi / 2)
    return orient(pts)

def dot(c, r):
    return orient(arc_pts(c[0], c[1], r, 0, 2 * math.pi)[:-1])

def polyline(pts, w=2):
    return [seg(pts[i], pts[i + 1], w) for i in range(len(pts) - 1)]

def bez(p0, p1, p2, p3, n=24):
    return [tuple((1 - t) ** 3 * p0[k] + 3 * (1 - t) ** 2 * t * p1[k] + 3 * (1 - t) * t * t * p2[k] + t ** 3 * p3[k] for k in (0, 1))
            for t in (i / n for i in range(n + 1))]

def curve(pts, w=2):
    """Outline of a smooth open centre line (no sharp corners), round ends."""
    r = w / 2
    L, R = [], []
    for i, p in enumerate(pts):
        a = pts[max(i - 1, 0)]; b = pts[min(i + 1, len(pts) - 1)]
        dx, dy = b[0] - a[0], b[1] - a[1]; l = math.hypot(dx, dy)
        nx, ny = -dy / l, dx / l
        L.append((p[0] + nx * r, p[1] + ny * r)); R.append((p[0] - nx * r, p[1] - ny * r))
    a0 = math.atan2(pts[1][1] - pts[0][1], pts[1][0] - pts[0][0])
    a1 = math.atan2(pts[-1][1] - pts[-2][1], pts[-1][0] - pts[-2][0])
    out = L + arc_pts(pts[-1][0], pts[-1][1], r, a1 + math.pi / 2, a1 - math.pi / 2)[1:-1] + R[::-1] + \
          arc_pts(pts[0][0], pts[0][1], r, a0 - math.pi / 2, a0 - 3 * math.pi / 2)[1:-1]
    return orient(out)

def poly(pts):
    return orient(pts)

def hole(pts):
    return orient(pts, False)

def d_of(polys):
    return " ".join("M " + " L ".join(f"{g(x)} {g(y)}" for x, y in p) + " Z" for p in polys)

def P(d, extra=""):
    return f'    <path d="{d}" fill="{FILL}"{extra}/>\n'

def shapes(*polys):
    return P(d_of(polys))

# ---------- Adwaita pieces ----------
# tools-check-spelling-symbolic: "a" (x 0.95-7, y 3-11) and "b" (x 8-14.05, y 2-11)
A_SMALL = ("m 3 3.011719 v 2 h 1.917969 c -0.054688 0 0.085937 0.160156 0.085937 0.082031 v 0.921875 h -1.003906 c -1.714844 0 -3.03125 1.128906 -3.054688 2.484375 c -0.011718 0.679688 0.304688 1.363281 0.859376 1.824219 c 0.558593 0.460937 1.316406 0.699219 2.195312 0.699219 h 3.003906 v -5.929688 c 0 -1.171875 -0.886718 -2.082031 -2.085937 -2.082031 z m 1 5.007812 h 1.003906 v 1.003907 h -1.003906 c -0.519531 0 -0.792969 -0.136719 -0.921875 -0.242188 c -0.125 -0.105469 -0.132813 -0.171875 -0.132813 -0.242188 c 0.003907 -0.144531 0.085938 -0.519531 1.054688 -0.519531 z")
B_SMALL = ("m 7.996094 2 v 9.023438 h 3.003906 c 0.9375 0 1.769531 -0.371094 2.296875 -0.960938 c 0.53125 -0.585938 0.765625 -1.335938 0.757813 -2.0625 c -0.011719 -0.730469 -0.261719 -1.46875 -0.789063 -2.042969 c -0.527344 -0.578125 -1.34375 -0.957031 -2.265625 -0.957031 h -1.003906 v -3 z m 2 5 h 1.003906 c 0.421875 0 0.625 0.125 0.785156 0.300781 c 0.164063 0.179688 0.265625 0.449219 0.269532 0.722657 c 0.003906 0.277343 -0.089844 0.53125 -0.242188 0.699218 c -0.148438 0.167969 -0.355469 0.300782 -0.8125 0.300782 h -1.003906 z")
def a_small(dx=0, dy=0): return P(move(A_SMALL, dx, dy))
def b_small(dx=0, dy=0): return P(move(B_SMALL, dx, dy))

def wave(x0, n, y_top=12, w=1.0):
    """Adwaita's spelling wave: a 45-degree zigzag, 1 px thick, sharp corners, round ends.
    Starts low at x0 (y_top+2) and has n segments of 2 px."""
    c = [(x0 + 2 * i, y_top + (2 if i % 2 == 0 else 0)) for i in range(n + 1)]
    h = w / 2 * math.sqrt(2)
    up = [(x, y - h) for x, y in c]; lo = [(x, y + h) for x, y in c]
    # end points: perpendicular offsets, round caps
    def endcap(p, q):  # cap around p, pointing away from q
        a = math.atan2(p[1] - q[1], p[0] - q[0])
        return arc_pts(p[0], p[1], w / 2, a + math.pi / 2, a - math.pi / 2)
    a = math.atan2(c[1][1] - c[0][1], c[1][0] - c[0][0]); r = w / 2
    upper = [(c[0][0] - r * math.sin(a) * -1, 0)]  # unused
    pts = []
    # walk along the top side from start to end, then back along the bottom
    def off(i, s):
        if i == 0 or i == len(c) - 1:
            p, q = (c[0], c[1]) if i == 0 else (c[-1], c[-2])
            dx, dy = q[0] - p[0], q[1] - p[1]; l = math.hypot(dx, dy)
            nx, ny = dy / l, -dx / l
            if i != 0: nx, ny = -nx, -ny
            return (p[0] + s * nx * r, p[1] + s * ny * r)
        return (c[i][0], c[i][1] - s * h)
    top = [off(i, 1) for i in range(len(c))]
    bot = [off(i, -1) for i in range(len(c))]
    # fix orientation of end offsets so 'top' really is the upper side
    def cap(p, a_from, a_to):
        return arc_pts(p[0], p[1], r, a_from, a_to)[1:-1]
    ta = [math.atan2(top[0][1] - c[0][1], top[0][0] - c[0][0]), math.atan2(top[-1][1] - c[-1][1], top[-1][0] - c[-1][0])]
    ba = [math.atan2(bot[0][1] - c[0][1], bot[0][0] - c[0][0]), math.atan2(bot[-1][1] - c[-1][1], bot[-1][0] - c[-1][0])]
    def sweep(a, b, outward):
        # go from angle a to b through 'outward'
        for k in (0, 1, -1):
            bb = b + 2 * math.pi * k
            lo_, hi_ = min(a, bb), max(a, bb)
            o = outward
            while o < lo_: o += 2 * math.pi
            while o > hi_: o -= 2 * math.pi
            if lo_ <= o <= hi_ and abs(bb - a) <= math.pi + 1e-6: return bb
        return b
    e_out = math.atan2(c[-1][1] - c[-2][1], c[-1][0] - c[-2][0])
    s_out = math.atan2(c[0][1] - c[1][1], c[0][0] - c[1][0])
    pts = top + cap(c[-1], ta[1], sweep(ta[1], ba[1], e_out)) + bot[::-1] + cap(c[0], ba[0], sweep(ba[0], ta[0], s_out))
    return orient(pts)

def chevron(tip, size=2, w=2):
    """go-next-symbolic's chevron: 2 px line, round ends and tip; arms 'size' long in x and y."""
    x, y = tip
    return polyline([(x - size, y - size), (x, y), (x - size, y + size)], w)

def check(pts):
    return polyline(pts)


def rpoly(pts, r=0.5):
    """Polygon with its corners rounded to radius r (like Adwaita's media triangles)."""
    pts = orient(pts); out = []
    n = len(pts)
    for i in range(n):
        p0, p1, p2 = pts[i - 1], pts[i], pts[(i + 1) % n]
        a = (p0[0] - p1[0], p0[1] - p1[1]); b = (p2[0] - p1[0], p2[1] - p1[1])
        la, lb = math.hypot(*a), math.hypot(*b)
        a = (a[0] / la, a[1] / la); b = (b[0] / lb, b[1] / lb)
        th = math.acos(max(-1, min(1, a[0] * b[0] + a[1] * b[1])))
        d = r / math.tan(th / 2)
        s0 = (p1[0] + a[0] * d, p1[1] + a[1] * d); s1 = (p1[0] + b[0] * d, p1[1] + b[1] * d)
        bis = (a[0] + b[0], a[1] + b[1]); lbis = math.hypot(*bis)
        c = (p1[0] + bis[0] / lbis * r / math.sin(th / 2), p1[1] + bis[1] / lbis * r / math.sin(th / 2))
        a0 = math.atan2(s0[1] - c[1], s0[0] - c[0]); a1 = math.atan2(s1[1] - c[1], s1[0] - c[0])
        da = a1 - a0
        while da > math.pi: da -= 2 * math.pi
        while da < -math.pi: da += 2 * math.pi
        out += arc_pts(c[0], c[1], r, a0, a0 + da, 15)
    return orient(out)

def tri_right(x0, x1, yc, h, r=0.5):
    return rpoly([(x0, yc - h / 2), (x1, yc), (x0, yc + h / 2)], r)

def tri_down(xc, y0, y1, w, r=0.5):
    return rpoly([(xc - w / 2, y0), (xc + w / 2, y0), (xc, y1)], r)

def rbar(x0, y0, x1, y1, r=0.5):
    return rpoly([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], r)

# ---------- the icons ----------
def cap_A(x0=0.0, x1=9.0, top=2.0, base=14.0, flat=2.0, bar=(9.0, 11.0), w=2.0):
    cx = (x0 + x1) / 2
    s = (x1 - (cx + flat / 2)) / (base - top)        # x per y of the outer edge
    wh = w * math.sqrt(1 + s * s)                    # leg width measured across
    xl = lambda y, k: x0 + s * (base - y) + k        # left leg edge (k=0 outer, wh inner)
    xr = lambda y, k: x1 - s * (base - y) - k
    outer = [(x0, base), (cx - flat / 2, top), (cx + flat / 2, top), (x1, base), (x1 - wh, base),
             (xr(bar[1], wh), bar[1]), (xl(bar[1], wh), bar[1]), (x0 + wh, base)]
    t = (cx - x0 - wh) / s                           # inner edges meet here (base - y)
    counter = [(cx, base - t), (xr(bar[0], wh), bar[0]), (xl(bar[0], wh), bar[0])]
    return P(d_of([poly(outer), hole(counter)]))

def bracket(x0, x1, y_top, y_bar):
    return shapes(*polyline([(x0, y_top), (x0, y_bar), (x1, y_bar), (x1, y_top)]))

def plus(c, arm=2):
    x, y = c
    return shapes(seg((x - arm, y), (x + arm, y)), seg((x, y - arm), (x, y + arm)))

TILE = "m {x} {y} c -0.554688 0 -1 0.445312 -1 1 v 4 c 0 0.554688 0.445312 1 1 1 h 4 c 0.554688 0 1 -0.445312 1 -1 v -4 c 0 -0.554688 -0.445312 -1 -1 -1 z"
def tile(x, y):  # view-grid-symbolic's 6x6 tile with its top-left corner at x, y
    return P(TILE.format(x=x + 1, y=y))

icons = {}

# 1 Match case: capital A built to the weights of Adwaita's letters + the spelling "a".
icons["redsnout-match-case-symbolic"] = cap_A(0, 9, 2, 14, 2, (9, 11)) + a_small(9, 3)

# 2 Whole words: the spelling "ab", a bracket under the word.
icons["redsnout-whole-word-symbolic"] = a_small(0, -1) + b_small(0, -1) + bracket(1, 14, 12, 14)

# 3/4 Replace / Replace all: "a" at the top left, "b" at the bottom right, and an arrow that
# bends from the "a" round onto the "b". Replace all has a second arrow on the other side.
ARROW_TOP = shapes(curve([(9, 2)] + bez((9, 2), (11, 2), (12.5, 2.2), (12.5, 4.5))[1:]), tri_down(12.5, 4.2, 7.2, 4.6))
ARROW_BOTTOM = shapes(curve([(3.5, 10)] + bez((3.5, 10), (3.5, 12), (3.7, 13), (5.5, 13))[1:]), tri_right(5.2, 8, 13, 4.6))
icons["redsnout-replace-symbolic"] = a_small(0, -3) + b_small(1, 4) + ARROW_TOP
icons["redsnout-replace-all-symbolic"] = a_small(0, -3) + b_small(1, 4) + ARROW_TOP + ARROW_BOTTOM

# 5/6 Ignore once / all: the spelling icon's "ab" and wave, the wave cut short to make room
# for media-skip-forward (once) or media-seek-forward (all), drawn small.
SPELL = a_small(0, -2) + b_small(0, -2)
icons["redsnout-spell-ignore-symbolic"] = SPELL + shapes(wave(1, 3, 11)) + shapes(tri_right(9.5, 13.5, 12.5, 5), rbar(14, 10, 15.5, 15, 0.5))
icons["redsnout-spell-ignore-all-symbolic"] = SPELL + shapes(wave(1, 3, 11)) + shapes(tri_right(8.5, 12, 12.5, 5), tri_right(12, 15.5, 12.5, 5))

# 7 Add to dictionary: an open book (2 px lines), right lower page left open for a plus.
def book_add():
    lt = bez((8, 4), (6, 2.4), (3, 2.2), (1, 3))
    lb = bez((1, 13), (3, 12.2), (6, 12.4), (8, 14))
    rt = bez((8, 4), (10, 2.4), (13, 2.2), (15, 3))
    left = curve(lt[::-1][:-1] + [(1, 3)])  # placeholder replaced below
    parts = [curve(lt), curve(lb), seg((1, 3), (1, 13)), seg((8, 4), (8, 14)), curve(rt), seg((15, 3), (15, 7))]
    return shapes(*parts) + plus((13, 12))
icons["redsnout-dictionary-add-symbolic"] = book_add()

# 8 Change all: two checks drawn like object-select-symbolic's (2 px, round ends), side by side.
icons["redsnout-spell-change-all-symbolic"] = shapes(*check([(1, 9), (3, 11), (7, 5)]), *check([(9, 9), (11, 11), (15, 5)]))

# 9 Select documents: view-grid's tiles, the last one a check.
icons["redsnout-select-documents-symbolic"] = tile(1, 1) + tile(9, 1) + tile(1, 9) + shapes(*check([(10, 12), (12, 14), (15, 10)]))

os.makedirs(OUT, exist_ok=True)
for name, body in icons.items():
    with open(os.path.join(OUT, name + ".svg"), "w") as f:
        f.write(H + body + "</svg>\n")
print("wrote", len(icons))
