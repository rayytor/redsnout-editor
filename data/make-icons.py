# Writes the SVGs in data/icons: python3 data/make-icons.py data/icons
"""Redsnout Editor's picture icons. The picture in each is GNOME's own image icon
(Adwaita image-x-generic-symbolic): a 14 x 14 rounded square frame, a sun at the top
left and a two-peak hill. The three text icons use the same picture at 8 x 8."""
import sys, os
out = sys.argv[1]
H = '<?xml version="1.0" encoding="UTF-8"?>\n<svg height="16px" viewBox="0 0 16 16" width="16px" xmlns="http://www.w3.org/2000/svg">\n'
F = 'fill="#2e3436"'
def g(v): return f"{round(v, 3):g}"
def p(d, extra=''): return f'    <path d="{d}" {F}{extra}/>\n'
def line(x, y, w, dim=False):
    return f'    <rect x="{x}" y="{y}" width="{w}" height="2" {F}{" opacity=\"0.35\"" if dim else ""}/>\n'

def picture(x, y, size):
    """GNOME's image icon (drawn from 1 to 15), scaled to size x size at (x, y)."""
    k = size / 14
    def P(a, b): return f"{g(x + (a - 1) * k)} {g(y + (b - 1) * k)}"
    def R(r): return f"{g(r * k)} {g(r * k)}"
    frame = (f"M {P(4, 1)} H {g(x + 11 * k)} A {R(3)} 0 0 1 {P(15, 4)} V {g(y + 11 * k)} "
             f"A {R(3)} 0 0 1 {P(12, 15)} H {g(x + 3 * k)} A {R(3)} 0 0 1 {P(1, 12)} V {g(y + 3 * k)} "
             f"A {R(3)} 0 0 1 {P(4, 1)} Z "
             f"M {P(4, 3)} A {R(1)} 0 0 0 {P(3, 4)} V {g(y + 11 * k)} A {R(1)} 0 0 0 {P(4, 13)} "
             f"H {g(x + 11 * k)} A {R(1)} 0 0 0 {P(13, 12)} V {g(y + 3 * k)} A {R(1)} 0 0 0 {P(12, 3)} Z")
    sun = f"M {P(6, 5)} A {R(1)} 0 0 0 {P(6, 7)} A {R(1)} 0 0 0 {P(6, 5)} Z"
    hill = (f"M {P(9.5, 8)} L {P(7.5, 10)} L {P(6, 9)} L {P(4, 11)} V {g(y + 10.5 * k)} "
            f"A {R(0.5)} 0 0 0 {P(4.5, 12)} H {g(x + 10.5 * k)} A {R(0.5)} 0 0 0 {P(12, 11.5)} "
            f"V {g(y + 9.5 * k)} Z")
    return p(frame, ' fill-rule="evenodd"') + p(sun) + p(hill)

# The full-size picture with its bottom-right corner cut away along the badge's own
# outline, 1 px out, so the badge stands clear of it. The plus and the cross are 2 px
# strokes with round ends around 12,12; 1 px out they become 4 px wide with round ends
# of radius 2, and the frame and the hill end on those curves.
SUN = p("M 6 5 A 1 1 0 0 0 6 7 A 1 1 0 0 0 6 5 Z")
OUTER = "H 4 A 3 3 0 0 1 1 12 V 4 A 3 3 0 0 1 4 1 H 12 A 3 3 0 0 1 15 4"
INNER = "V 4 A 1 1 0 0 0 12 3 H 4 A 1 1 0 0 0 3 4 V 12 A 1 1 0 0 0 4 13"
HILL = "M 9.5 8 L 7.5 10 L 6 9 L 4 11 V 11.5 A 0.5 0.5 0 0 0 4.5 12"
BIG_PLUS = p(f"M 10.27 15 {OUTER} V 10.27 A 2 2 0 0 0 14 10 A 2 2 0 0 0 13 8.27 {INNER} "
             "H 8.27 A 2 2 0 0 0 10 14 A 2 2 0 0 0 10.27 15 Z") + SUN \
    + p(f"{HILL} H 8 A 2 2 0 0 1 10 10 A 2 2 0 0 1 10.36 8.86 Z")
BIG_CROSS = p(f"M 8.27 15 {OUTER} V 8.27 A 2 2 0 0 0 13 8.27 {INNER} "
              "H 8.27 A 2 2 0 0 0 8.27 15 Z") + SUN \
    + p("M 8.09 9.41 L 7.5 10 L 6 9 L 4 11 V 11.5 A 0.5 0.5 0 0 0 4.5 12 H 9.17 L 9.3 11.87 "
        "A 2 2 0 0 1 8.09 9.41 Z")  # the cross hides the big peak; no thin sliver is left
PLUS = p("M 12 9 A 1 1 0 0 0 11 10 V 11 H 10 A 1 1 0 0 0 10 13 H 11 V 14 "
         "A 1 1 0 0 0 13 14 V 13 H 14 A 1 1 0 0 0 14 11 H 13 V 10 A 1 1 0 0 0 12 9 Z")
CROSS = p("M 10 9.29 A 1 1 0 0 0 9.29 11 L 10.29 12 L 9.29 13 A 1 1 0 0 0 10.71 14.41 "
          "L 11.71 13.41 L 12.71 14.41 A 1 1 0 0 0 14.13 13 L 13.13 12 L 14.13 11 "
          "A 1 1 0 0 0 12.71 9.59 L 11.71 10.59 L 10.71 9.59 A 1 1 0 0 0 10 9.29 Z")
icons = {
    "redsnout-picture-add-symbolic": BIG_PLUS + PLUS,
    "redsnout-picture-remove-symbolic": BIG_CROSS + CROSS,
    # Bring to Front: the picture lies on top; the text behind it is faint.
    "redsnout-picture-front-symbolic": line(1, 1, 14, True) + line(1, 5, 3, True) + line(12, 5, 3, True)
        + line(1, 9, 3, True) + line(12, 9, 3, True) + line(1, 13, 14, True) + picture(4, 4, 8),
    # Move Text Below: the picture above, the text under it.
    "redsnout-picture-text-below-symbolic": picture(4, 1, 8) + line(1, 10, 14) + line(1, 13, 14),
    # Wrap Text Around: the picture at the left, the text beside it and under it.
    "redsnout-picture-text-around-symbolic": picture(1, 1, 8) + line(10, 1, 5) + line(10, 4, 5)
        + line(10, 7, 5) + line(1, 10, 14) + line(1, 13, 14),
    # Text colour: the letter of GNOME's underline icon; the program draws the line under it
    # in the colour.
    "redsnout-text-color-symbolic": p("m 4 2 v 2 h 6 c 0.429688 0 1 0.613281 1 1 v 1 h -5 "
        "c -0.917969 0 -1.734375 0.378906 -2.25 0.964844 c -0.515625 0.585937 -0.742188 1.324218 "
        "-0.738281 2.046875 c 0.007812 0.71875 0.246093 1.445312 0.757812 2.027343 c 0.515625 "
        "0.578126 1.320313 0.960938 2.230469 0.960938 h 7 v -7 c 0 -1.632812 -1.320312 -3 -3 -3 z "
        "m 2 6 h 5 v 2 h -5 c -0.398438 0 -0.578125 -0.117188 -0.730469 -0.289062 c -0.152343 "
        "-0.167969 -0.253906 -0.441407 -0.257812 -0.722657 c 0 -0.277343 0.09375 -0.539062 "
        "0.238281 -0.703125 c 0.148438 -0.164062 0.328125 -0.285156 0.75 -0.285156 z"),
    # Line spacing: an arrow up and an arrow down beside three lines.
    "redsnout-line-spacing-symbolic": p("M 3.5 1 L 0.5 5 H 2.5 V 11 H 0.5 L 3.5 15 L 6.5 11 "
        "H 4.5 V 5 H 6.5 Z") + line(8, 2, 8) + line(8, 7, 8) + line(8, 12, 8),
}
for name, body in icons.items():
    with open(os.path.join(out, name + ".svg"), "w") as f:
        f.write(H + body + "</svg>\n")
