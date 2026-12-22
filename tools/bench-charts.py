#!/usr/bin/env python3
"""Write the benchmark charts from tools/bench-data.json: the SVG pair of the
README (docs/media/charts/) and the bars in site/index.html. No dependencies."""

from __future__ import annotations

import html
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA_PATH = ROOT / "tools" / "bench-data.json"
OUT_DOCS = ROOT / "docs" / "media" / "charts"
SITE = ROOT / "site" / "index.html"

FONT = 'system-ui, -apple-system, "Segoe UI", Roboto, Ubuntu, sans-serif'
WIDTH = 720

THEMES = {
    "dark": {
        "text": "#f4f4f5",
        "muted": "#a1a1aa",
        "subtle": "#71717a",
        "grid": "#27272a",
        "track": "#18181b",
        "other": "#52525b",
        "other_alt": "#3f3f46",
        "accent": "#ff453a",
        "accent_text": "#ff6961",
        "accent_soft": "#ff453a",
        "ref": "#22c55e",
        "ref_text": "#4ade80",
    },
    "light": {
        "text": "#18181b",
        "muted": "#52525b",
        "subtle": "#71717a",
        "grid": "#e4e4e7",
        "track": "#f4f4f5",
        "other": "#a1a1aa",
        "other_alt": "#cbd5e1",
        "accent": "#ff453a",
        "accent_text": "#c92a2a",
        "accent_soft": "#ff6b63",
        "ref": "#16a34a",
        "ref_text": "#15803d",
    },
}


def esc(text: str) -> str:
    return html.escape(str(text), quote=True)


def svg_open(width: int, height: int, title: str, aria: str) -> list[str]:
    return [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" '
        f'width="{width}" height="{height}" role="img" aria-label="{esc(aria)}">',
        f"<title>{esc(title)}</title>",
        f'<style>text{{font-family:{FONT};}}</style>',
    ]


def add_header(lines: list[str], t: dict, title: str, caption: str) -> int:
    lines.append(
        f'<text x="20" y="30" fill="{t["text"]}" font-size="16" font-weight="700">{esc(title)}</text>'
    )
    lines.append(
        f'<text x="20" y="48" fill="{t["muted"]}" font-size="11.5">{esc(caption)}</text>'
    )
    return 68


def render_grouped_bars(
    data: dict,
    theme_name: str,
    title: str,
    caption: str,
    aria: str,
    groups: list[str],
    value_fn,
    label_fn,
    max_val: float,
    ticks: list[float],
    tick_fmt,
    footnote: str | None = None,
) -> str:
    t = THEMES[theme_name]
    left = 210
    right = 158
    bar_w = WIDTH - left - right
    row_h = 30
    group_gap = 26
    y = 68

    # Compute height first
    total_y = y
    for gi, gkey in enumerate(groups):
        if gi > 0:
            total_y += group_gap - 12
        total_y += 22  # group heading
        total_y += len(data[gkey]["rows"]) * row_h
    total_y += 28  # axis ticks
    if footnote:
        total_y += 18
    height = total_y + 10

    lines = svg_open(WIDTH, height, title, aria)
    y = add_header(lines, t, title, caption)

    # Compute vertical grid bounds
    grid_top = y + 4
    grid_bottom = height - (44 if footnote else 28)

    for tv in ticks:
        gx = left + (tv / max_val) * bar_w
        lines.append(
            f'<line x1="{gx:.1f}" y1="{grid_top}" x2="{gx:.1f}" y2="{grid_bottom}" '
            f'stroke="{t["grid"]}" stroke-width="1"/>'
        )
        lines.append(
            f'<text x="{gx:.1f}" y="{grid_bottom + 14}" fill="{t["subtle"]}" '
            f'font-size="10.5" text-anchor="middle">{esc(tick_fmt(tv))}</text>'
        )

    for gi, gkey in enumerate(groups):
        g = data[gkey]
        if gi > 0:
            y += group_gap - 12
        lines.append(
            f'<text x="20" y="{y + 14}" fill="{t["muted"]}" font-size="11.5" '
            f'font-weight="600">{esc(g["label"])}</text>'
        )
        y += 22

        for row in g["rows"]:
            val = float(value_fn(row))
            w = max(2.0, (val / max_val) * bar_w)
            is_ny = row.get("is_nyxov", False)
            fill = t["accent"] if is_ny else t["other"]
            name_color = t["text"] if is_ny else t["muted"]
            name_weight = "700" if is_ny else "500"
            val_color = t["accent_text"] if is_ny else t["text"]
            val_weight = "700" if is_ny else "500"

            name = row["name"]
            note = row.get("note", "")
            lines.append(
                f'<text x="{left - 12}" y="{y + 12}" fill="{name_color}" '
                f'font-size="12" font-weight="{name_weight}" text-anchor="end">{esc(name)}</text>'
            )
            if note:
                lines.append(
                    f'<text x="{left - 12}" y="{y + 24}" fill="{t["subtle"]}" '
                    f'font-size="10" text-anchor="end">{esc(note)}</text>'
                )

            lines.append(
                f'<rect x="{left}" y="{y + 5}" width="{bar_w}" height="16" rx="3" fill="{t["track"]}"/>'
            )
            lines.append(
                f'<rect x="{left}" y="{y + 5}" width="{w:.1f}" height="16" rx="3" fill="{fill}"/>'
            )
            lines.append(
                f'<text x="{left + w + 8:.1f}" y="{y + 17}" fill="{val_color}" '
                f'font-size="11.5" font-weight="{val_weight}">{esc(label_fn(row))}</text>'
            )
            y += row_h

    if footnote:
        lines.append(
            f'<text x="20" y="{height - 10}" fill="{t["subtle"]}" font-size="10.5">{esc(footnote)}</text>'
        )

    lines.append("</svg>")
    return "\n".join(lines) + "\n"


def site_block(data: dict) -> str:
    """The bars of the site: every recorder we measured, one panel per system."""
    metrics = [
        ("FPS lost", lambda r: abs(r["fps_cost_pct"]), lambda r: r.get("fps_label") or f'{abs(r["fps_cost_pct"]):.1f} %'),
        ("CPU, share of one core", lambda r: r["cpu_pct"], lambda r: r["cpu_label"].replace("%", " %")),
        ("Memory", lambda r: r["ram_mb"], lambda r: f'{r["ram_mb"]} MB'),
        ("Video memory", lambda r: r["vram_mb"], lambda r: f'{r["vram_mb"]} MB'),
    ]
    out = ['<div class="panels">']
    for group, name in (("linux_cs2", "Linux"), ("windows_cs2", "Windows 11")):
        g = data[group]
        out.append(f'<div class="panel"><h3>{name}</h3>')
        for title, value, label in metrics:
            if title == "Video memory" and "vram_mb" not in g["rows"][0]:
                continue
            top = max(value(r) for r in g["rows"])
            out.append(f'<p class="metric">{title}</p><dl class="bars">')
            for r in g["rows"]:
                me = ' class="me"' if r["is_nyxov"] else ""
                out.append(
                    f'<div{me}><dt>{r["short"]}</dt><dd><i style="width:{100 * value(r) / top:.0f}%"></i></dd>'
                    f"<dd>{label(r)}</dd></div>"
                )
            out.append("</dl>")
        out.append(f'<p class="fine">Without a recorder: {g["baseline_fps"]} FPS.</p></div>')
    out.append("</div>")
    return "\n".join(out)


def main() -> None:
    data = json.loads(DATA_PATH.read_text(encoding="utf-8"))
    groups = ["linux_cs2", "windows_cs2"]
    OUT_DOCS.mkdir(parents=True, exist_ok=True)
    for theme in ("dark", "light"):
        svg = render_grouped_bars(
            data=data,
            theme_name=theme,
            title="CPU use of the recorder, % of one core (lower is better)",
            caption=data["meta"]["pc"] + " · Counter-Strike 2",
            aria="CPU use of the recorder, % of one core. "
            + ". ".join(
                f'{data[g]["section"]}: ' + ", ".join(f'{r["name"]} {r["cpu_label"]}' for r in data[g]["rows"])
                for g in groups
            ),
            groups=groups,
            value_fn=lambda r: r["cpu_pct"],
            label_fn=lambda r: r["cpu_label"],
            max_val=50.0,
            ticks=[0, 10, 20, 30, 40, 50],
            tick_fmt=lambda v: f"{v:.0f}%",
            footnote="All in the tray. Linux: same settings for both. Windows: 25 Mbit/s for all, GG 21.",
        )
        (OUT_DOCS / f"recorder-cpu-{theme}.svg").write_text(svg, encoding="utf-8")

    page = SITE.read_text(encoding="utf-8")
    page, n = re.subn(
        r"(<!-- BENCH:START -->\n).*?(<!-- BENCH:END -->)",
        lambda m: m[1] + site_block(data) + "\n" + m[2],
        page,
        flags=re.S,
    )
    if n != 1:
        raise SystemExit("BENCH markers missing in site/index.html")
    SITE.write_text(page, encoding="utf-8")


if __name__ == "__main__":
    main()
