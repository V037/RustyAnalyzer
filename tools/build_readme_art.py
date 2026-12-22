"""Generates the animated SVG tiles in ../docs/readme used by README.md.

Run:  python tools/build_readme_art.py
Same hand-built style as the V037 profile tiles: plain SVG + CSS, no external services.
"""
import math
import random
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "docs" / "readme"

W = 1340
BG, PANEL, LINE = "#0B0E13", "#131820", "#232B36"
CYAN, CYAN_DIM = "#36C5D6", "#1b5a63"
TEXT, MUTED = "#E6EDF3", "#8B949E"
VIOLET, ORANGE, AMBER, GREEN, RED, YELLOW = "#A371F7", "#FF7A2F", "#F0A500", "#3FB950", "#F85149", "#E8D44D"
SANS = "'Segoe UI', 'Inter', 'Helvetica Neue', Arial, sans-serif"
MONO = "'Cascadia Code', 'Fira Code', Consolas, 'Courier New', monospace"


def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def svg(h, label, body, style=""):
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{h}" viewBox="0 0 {W} {h}" role="img" aria-label="{esc(label)}">
<style>
  .sans {{ font-family: {SANS}; }}
  .mono {{ font-family: {MONO}; }}
  @keyframes blink {{ 0%, 49% {{ opacity: 1 }} 50%, 100% {{ opacity: 0 }} }}
  @keyframes pulse {{ 0%, 100% {{ opacity: .25 }} 50% {{ opacity: 1 }} }}
  .trace {{ fill: none; stroke: {CYAN_DIM}; stroke-width: 2; }}
  .spark {{ fill: none; stroke: {CYAN}; stroke-width: 3; stroke-linecap: round; stroke-dasharray: 26 1400;
           animation: run linear infinite; filter: drop-shadow(0 0 4px {CYAN}); }}
  @keyframes run {{ from {{ stroke-dashoffset: 1426 }} to {{ stroke-dashoffset: 0 }} }}
{style}
  @media (prefers-reduced-motion: reduce) {{ * {{ animation: none !important; }} }}
</style>
<defs><pattern id="dots" width="16" height="16" patternUnits="userSpaceOnUse"><circle cx="1" cy="1" r="1" fill="{CYAN}" opacity=".08"/></pattern></defs>
<rect width="{W}" height="{h}" fill="{BG}"/>
<rect width="{W}" height="{h}" fill="url(#dots)"/>
{chr(10).join(body)}
<rect x=".5" y=".5" width="{W - 1}" height="{h - 1}" fill="none" stroke="{LINE}"/>
</svg>
"""


def text(x, y, s, size, fill=TEXT, cls="sans", weight=400, anchor="start", extra=""):
    return f'<text x="{x}" y="{y}" class="{cls}" font-size="{size}" font-weight="{weight}" fill="{fill}" text-anchor="{anchor}" {extra}>{s}</text>'


def heading(label, right=""):
    return [text(32, 40, f'<tspan fill="{CYAN}">//</tspan> {esc(label)}', 17, MUTED, "mono"),
            text(W - 32, 40, esc(right), 13, MUTED, "mono", anchor="end"),
            f'<line x1="0" y1="64" x2="{W}" y2="64" stroke="{LINE}"/>']


# ---------------------------------------------------------------- HEADER
# (verdict, why, colour, gpu %, main thread %, fps)
SCENES = [
    ("Your graphics card is the limit", "graphics card 97% busy, CPU has room", VIOLET, 97, 55, 47),
    ("The main CPU thread is the limit", "a faster graphics card would not help", ORANGE, 61, 93, 52),
    ("The CPU is waiting on RAM speed", "1 of 4 memory channels in use", CYAN, 55, 95, 44),
    ("Running at its frame limit", "58% to spare: raise the cap or quality", GREEN, 42, 38, 60),
]


def header():
    h, n, cyc = 420, len(SCENES), 16
    px, py, pw, ph = 748, 66, 528, 262
    traces = [("M0 74 H300 L330 104 H690 L712 126 H748", 5), ("M0 330 H210 L240 300 H640 L664 276 H748", 6),
              ("M1340 100 H1310 L1296 114 H1276", 3.5), ("M1340 290 H1310 L1296 276 H1276", 4),
              ("M860 0 V66", 3), ("M1164 0 V66", 3.4), ("M1012 366 V328", 3.2)]
    slot = 100 / n
    style = [f"  .s{i} {{ animation: s{i} {cyc}s linear infinite; }}\n  @keyframes s{i} {{ " +
             (f"0%, {slot - 2:.1f}% {{ opacity: 1 }} {slot:.1f}%, 97.9% {{ opacity: 0 }} 100% {{ opacity: 1 }}" if i == 0 else
              f"0%, {i * slot - .5:.1f}% {{ opacity: 0 }} {i * slot + 1.5:.1f}%, {(i + 1) * slot - 2:.1f}% {{ opacity: 1 }} {(i + 1) * slot:.1f}%, 100% {{ opacity: 0 }}")
             + " }" for i in range(n)]
    for name, col in (("gpu", 3), ("cpu", 4)):
        ks = "".join(f"{i * slot + 2:.1f}%, {(i + 1) * slot - 1:.1f}% {{ transform: scaleX({s[col] / 100}) }} " for i, s in enumerate(SCENES))
        style.append(f"  .{name} {{ transform-box: fill-box; transform-origin: 0 50%; transform: scaleX({SCENES[0][col] / 100}); animation: {name} {cyc}s ease-in-out infinite; }}\n  @keyframes {name} {{ {ks}}}")
    period = 670
    style.append(f"""  .cursor {{ animation: blink 1s step-end infinite; }}
  .led {{ animation: pulse 1.4s ease-in-out infinite; }}
  .wave {{ animation: scroll 9s linear infinite; }}
  @keyframes scroll {{ to {{ transform: translateX(-{period}px) }} }}
  .rise {{ animation: rise .9s ease-out both; }}
  @keyframes rise {{ from {{ opacity: 0; transform: translateY(10px) }} to {{ opacity: 1; transform: none }} }}""")
    b = []
    for i, (d, dur) in enumerate(traces):
        b += [f'<path class="trace" d="{d}"/>', f'<path class="spark" d="{d}" style="animation-duration:{dur}s;animation-delay:-{i * .7:.1f}s"/>']
    # title block
    b += [f'<g class="rise">{text(64, 150, "&gt; what is limiting my game?<tspan class=%scursor%s>_</tspan>" % (chr(34), chr(34)), 20, CYAN, "mono")}</g>',
          f'<g class="rise" style="animation-delay:.2s">{text(60, 228, "RustyAnalyzer", 80, TEXT, weight=700, extra="letter-spacing=%s-1%s" % (chr(34), chr(34)))}</g>',
          f'<g class="rise" style="animation-delay:.4s">{text(64, 268, "GPU · CPU · RAM · VRAM · STUTTERS", 18, MUTED, "mono", extra="letter-spacing=%s3%s" % (chr(34), chr(34)))}</g>']
    # chip pins + live panel
    for i in range(16):
        x = px + 26 + i * 31
        b += [f'<rect x="{x}" y="{py - 12}" width="10" height="12" fill="{CYAN_DIM}"/>', f'<rect x="{x}" y="{py + ph}" width="10" height="12" fill="{CYAN_DIM}"/>']
    b += [f'<rect x="{px}" y="{py}" width="{pw}" height="{ph}" rx="12" fill="{PANEL}" stroke="{CYAN_DIM}" stroke-width="2"/>',
          f'<circle class="led" cx="{px + 30}" cy="{py + 31}" r="6" fill="{RED}"/>', text(px + 46, py + 37, "REC", 16, RED, "mono", 700)]
    for i, (title, why, col, gpu, cpu, fps) in enumerate(SCENES):
        b.append(f'<g class="s{i}" opacity="{1 if i == 0 else 0}">'
                 f'<rect x="{px + 18}" y="{py + 56}" width="{pw - 36}" height="76" rx="8" fill="{col}" fill-opacity=".1" stroke="{col}" stroke-opacity=".7"/>'
                 + text(px + 34, py + 90, title, 25, col, weight=600) + text(px + 34, py + 117, why, 16, "#C9D1D9")
                 + text(px + pw - 24, py + 38, f"{fps} fps", 24, TEXT, "mono", 700, "end")
                 + text(px + pw - 24, py + 174, f"{gpu}%", 16, TEXT, "mono", anchor="end") + text(px + pw - 24, py + 220, f"{cpu}%", 16, TEXT, "mono", anchor="end") + "</g>")
    bx, bw = px + 154, 298
    for y, name, cls, col in ((py + 158, "Graphics card", "gpu", VIOLET), (py + 204, "Main thread", "cpu", ORANGE)):
        b += [text(px + 24, y + 16, name, 16, MUTED), f'<rect x="{bx}" y="{y}" width="{bw}" height="20" rx="4" fill="{BG}" stroke="{LINE}"/>',
              f'<rect class="{cls}" x="{bx}" y="{y}" width="{bw}" height="20" rx="4" fill="{col}"/>']
    # scrolling frame-time line with stutters; one period repeated so the loop is seamless
    rnd = random.Random(4)
    one = [(x, 392 + 3 * math.sin(x / period * 2 * math.pi * 9) + rnd.uniform(-2, 2)) for x in range(0, period, 6)]
    spikes = {30: 34, 78: 46}
    one = [(x, y - spikes.get(i, 0)) for i, (x, y) in enumerate(one)]
    pts = " ".join(f"{x + k * period},{y:.1f}" for k in range(3) for x, y in one)
    dots = "".join(f'<circle cx="{one[i][0] + k * period}" cy="{one[i][1]:.1f}" r="4" fill="{RED}"/>' for k in range(3) for i in spikes)
    b.append(f'<g class="wave"><polyline points="{pts}" fill="none" stroke="{CYAN}" stroke-width="2" stroke-linejoin="round" opacity=".9"/>{dots}</g>')
    return svg(h, "RustyAnalyzer: finds what is limiting your game", b, "\n".join(style))


# ---------------------------------------------------------------- DECISION ORDER
CHECKS = [  # thresholds mirror the constants in crates/analysis/src/lib.rs
    ("RAM space", AMBER, "over 200 disk page-ins/s", "by the game, sustained"),
    ("Graphics memory", AMBER, "VRAM at least 90% full", "and spilling into RAM"),
    ("Graphics card", VIOLET, "GPU at least 90% busy", "beats every CPU rule"),
    ("Frame limit", GREEN, "frames sit on a known cap", "GPU and CPU under 85%"),
    ("RAM speed", CYAN, "CPU thread at least 85% busy", "30%+ of it waiting on RAM"),
    ("Main CPU thread", ORANGE, "CPU thread at least 85% busy", "GPU under 80%"),
    ("All CPU cores", ORANGE, "whole CPU at least 90% busy", "background apps count too"),
    ("CPU chain", ORANGE, "threads wait on each other", "GPU under 70%"),
    ("Engine", MUTED, "GPU and CPU both idle a lot", "the game waits on itself"),
    ("Stutters", YELLOW, "slowest 1% over 2.5x typical", "at least 3 in 5 seconds"),
]


def decision():
    cols, ch = 5, 132
    h, cw, n = 64 + 2 * ch, W / 5, len(CHECKS)
    style = "  .hit { animation: hit 10s linear infinite; }\n  @keyframes hit { 0% { opacity: 0 } 2%, 8% { opacity: 1 } 14%, 100% { opacity: 0 } }"
    b = heading("how the verdict is picked", "checked every second, first match wins")
    for i, (name, col, l1, l2) in enumerate(CHECKS):
        x, y = (i % cols) * cw, 64 + (i // cols) * ch
        b += [f'<rect x="{x}" y="{y}" width="{cw}" height="{ch}" fill="none" stroke="{LINE}"/>',
              f'<g class="hit" opacity="0" style="animation-delay:{i * 10 / n:.1f}s"><rect x="{x + 1}" y="{y + 1}" width="{cw - 2}" height="{ch - 2}" fill="{col}" fill-opacity=".14"/><rect x="{x}" y="{y}" width="4" height="{ch}" fill="{col}"/></g>',
              text(x + 24, y + 34, f"{i + 1:02d}", 14, MUTED, "mono"), text(x + 24, y + 66, name, 22, col, weight=600),
              text(x + 24, y + 92, l1, 15, "#C9D1D9"), text(x + 24, y + 113, l2, 15, MUTED)]
    return svg(h, "How the verdict is picked: " + ", ".join(c[0] for c in CHECKS), b, style)


# ---------------------------------------------------------------- STUTTER GRAPH
def stutter():
    h, x0, x1, base, ms = 380, 90, W - 40, 320, 3.1  # px per millisecond
    y = lambda v: base - v * ms
    rnd = random.Random(11)
    n = 240
    v = [16.7 + rnd.uniform(-1.6, 1.6) for _ in range(n)]
    marks = [(48, 58, "disk read"), (126, 74, "another app used the CPU"), (196, 49, "memory paging")]
    for i, peak, _ in marks:
        v[i], v[i + 1] = peak, 24
    X = lambda i: x0 + i * (x1 - x0) / (n - 1)
    pts = " ".join(f"{X(i):.1f},{y(a):.1f}" for i, a in enumerate(v))
    style = f"""  .draw {{ stroke-dasharray: 1; stroke-dashoffset: 0; animation: draw 9s linear infinite; }}
  @keyframes draw {{ 0% {{ stroke-dashoffset: 1 }} 70%, 100% {{ stroke-dashoffset: 0 }} }}
""" + "\n".join(f"  .m{k} {{ animation: m{k} 9s linear infinite; }} @keyframes m{k} {{ 0%, {i / n * 70:.1f}% {{ opacity: 0 }} {i / n * 70 + 2:.1f}%, 100% {{ opacity: 1 }} }}" for k, (i, _, _) in enumerate(marks))
    b = heading("anatomy of a stutter", "illustration: 60 fps game, time per frame")
    for val, lab, col, dash in ((16.7, "16.7 ms", LINE, ""), (16.7 * 2.5, "2.5x", RED, "6 6")):
        b += [f'<line x1="{x0}" y1="{y(val):.1f}" x2="{x1}" y2="{y(val):.1f}" stroke="{col}" stroke-dasharray="{dash}" opacity=".8"/>', text(x0 - 12, y(val) + 5, lab, 14, RED if dash else MUTED, "mono", anchor="end")]
    b.append(f'<line x1="{x0}" y1="{base}" x2="{x1}" y2="{base}" stroke="{LINE}"/>')
    b.append(f'<polyline class="draw" pathLength="1" points="{pts}" fill="none" stroke="{CYAN}" stroke-width="2" stroke-linejoin="round"/>')
    for k, (i, peak, lab) in enumerate(marks):
        b.append(f'<g class="m{k}"><circle cx="{X(i):.1f}" cy="{y(peak):.1f}" r="6" fill="{RED}"/>' + text(X(i) + 16, y(peak) + 6, f'{peak} ms <tspan fill="{MUTED}">{lab}</tspan>', 17, TEXT) + "</g>")
    b.append(text(x0, 354, "A frame that takes more than 2.5 times as long as usual counts as a stutter. The report lists the worst ten with their likely cause.", 16, MUTED))
    return svg(h, "Frame time graph with three stutters above the 2.5x line", b, style)


# ---------------------------------------------------------------- HOW IT WORKS
def pipeline():
    h = 432
    src = [("Frame events", "when each frame is shown"), ("Graphics card load", "busy time and memory"), ("CPU counters", "work done, cache misses"),
           ("Paging and memory", "disk swaps, free RAM"), ("RAM latency probe", "delay measured live")]
    out = [("Live verdict", "what limits you now", CYAN), ("Overlay", "on top of the game", GREEN), ("Session report", "saved to History", ORANGE)]
    bw, bh, mid, cx, cw = 290, 54, 248, 530, 280
    b = heading("how it works", "once per second")
    boxes = []
    for i, (name, note) in enumerate(src):
        y = 84 + i * 68
        c = y + bh / 2
        d = f"M{32 + bw} {c} H400 C460 {c} 460 {mid} {cx} {mid}"
        b += [f'<path class="trace" d="{d}"/>', f'<path class="spark" d="{d}" style="animation-duration:1.8s;animation-delay:-{i * .37:.2f}s"/>']
        boxes += [f'<rect x="32" y="{y}" width="{bw}" height="{bh}" rx="8" fill="{PANEL}" stroke="{CYAN_DIM}"/>', text(50, y + 23, name, 17, TEXT, weight=600), text(50, y + 43, note, 14, MUTED)]
    for i, (name, note, col) in enumerate(out):
        y = 118 + i * 103
        c, x = y + bh / 2, W - 32 - bw
        d = f"M{cx + cw} {mid} C880 {mid} 880 {c} 940 {c} H{x}"
        b += [f'<path class="trace" d="{d}"/>', f'<path class="spark" d="{d}" style="stroke:{col};animation-duration:1.8s;animation-delay:-{i * .6:.1f}s"/>']
        boxes += [f'<rect x="{x}" y="{y}" width="{bw}" height="{bh}" rx="8" fill="{PANEL}" stroke="{col}" stroke-opacity=".7"/>', text(x + 18, y + 23, name, 17, col, weight=600), text(x + 18, y + 43, note, 14, MUTED)]
    boxes += [f'<rect x="{cx}" y="{mid - 62}" width="{cw}" height="124" rx="12" fill="{PANEL}" stroke="{CYAN}" stroke-width="2"/>',
              f'<circle class="led" cx="{cx + cw - 22}" cy="{mid - 40}" r="5" fill="{CYAN}"/>',
              text(cx + cw / 2, mid - 8, "Analysis", 28, TEXT, weight=700, anchor="middle"), text(cx + cw / 2, mid + 22, "ten checks, then smoothing", 15, MUTED, anchor="middle")]
    return svg(h, "Five data sources feed the analysis, which drives the live verdict, overlay and session report", b + boxes, """  .led { animation: pulse 1s ease-in-out infinite; }
  .spark { stroke-dasharray: 22 178; animation-name: hop; }
  @keyframes hop { from { stroke-dashoffset: 200 } to { stroke-dashoffset: 0 } }""")


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    for name, content in {"header.svg": header(), "decision.svg": decision(), "stutter.svg": stutter(), "pipeline.svg": pipeline()}.items():
        (OUT / name).write_text(content, encoding="utf-8", newline="\n")
        print("wrote", name, len(content), "bytes")
