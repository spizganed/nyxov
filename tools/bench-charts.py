#!/usr/bin/env python3
"""Generate static SVG benchmark charts from tools/bench-data.json.

No third-party dependencies. Writes -dark.svg and -light.svg pairs to
docs/media/charts/ and copies the -dark.svg files to site/charts/ for
GitHub Pages (which only publishes site/).
"""

from __future__ import annotations

import html
import json
import shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA_PATH = ROOT / "tools" / "bench-data.json"
OUT_DOCS = ROOT / "docs" / "media" / "charts"
OUT_SITE = ROOT / "site" / "charts"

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


def render_player_history(data: dict, theme_name: str) -> str:
    t = THEMES[theme_name]
    hist = data["player_linux_history"]
    steps = hist["steps"]
    mpv = hist["mpv_cpu_pct"]
    title = "Linux player CPU over time (lower is better)"
    caption = hist["caption"]
    aria = (
        "Nyxov Linux player CPU for 1080p60 H.264 window dropped from 30% to 21%, "
        "12.7%, 11.4%, 7.7%, 6.5%, and 5.0% with the GPU-to-GPU path, vs mpv at 3%."
    )

    height = 310
    left = 54
    right = 34
    top = 82
    bottom = 246
    plot_w = WIDTH - left - right
    plot_h = bottom - top
    max_y = 35.0

    def x_at(i: int) -> float:
        return left + (i / (len(steps) - 1)) * plot_w

    def y_at(v: float) -> float:
        return bottom - (v / max_y) * plot_h

    lines = svg_open(WIDTH, height, title, aria)
    add_header(lines, t, title, caption)

    # Grid lines
    for yv in [0, 5, 10, 15, 20, 25, 30, 35]:
        gy = y_at(yv)
        lines.append(
            f'<line x1="{left}" y1="{gy:.1f}" x2="{WIDTH - right}" y2="{gy:.1f}" '
            f'stroke="{t["grid"]}" stroke-width="1"/>'
        )
        lines.append(
            f'<text x="{left - 8}" y="{gy + 4:.1f}" fill="{t["subtle"]}" '
            f'font-size="10.5" text-anchor="end">{yv}%</text>'
        )

    # mpv reference line
    my = y_at(mpv)
    lines.append(
        f'<line x1="{left}" y1="{my:.1f}" x2="{WIDTH - right}" y2="{my:.1f}" '
        f'stroke="{t["ref"]}" stroke-width="1.5" stroke-dasharray="5,4"/>'
    )
    lines.append(
        f'<text x="{WIDTH - right}" y="{my - 5:.1f}" fill="{t["ref_text"]}" '
        f'font-size="10.5" font-weight="600" text-anchor="end">mpv 0.41 (hwdec=auto): 3 %</text>'
    )

    # Area fill under Nyxov line
    pts = [(x_at(i), y_at(s["cpu_pct"])) for i, s in enumerate(steps)]
    area = [f"M {pts[0][0]:.1f} {bottom:.1f}"]
    area += [f"L {x:.1f} {y:.1f}" for x, y in pts]
    area.append(f"L {pts[-1][0]:.1f} {bottom:.1f} Z")
    lines.append(
        f'<path d="{" ".join(area)}" fill="{t["accent"]}" fill-opacity="0.12"/>'
    )

    # Nyxov line
    line_d = " ".join(
        f"{'M' if i == 0 else 'L'} {x:.1f} {y:.1f}" for i, (x, y) in enumerate(pts)
    )
    lines.append(
        f'<path d="{line_d}" fill="none" stroke="{t["accent"]}" stroke-width="2.5" '
        f'stroke-linejoin="round" stroke-linecap="round"/>'
    )

    # Points & labels
    for i, (s, (x, y)) in enumerate(zip(steps, pts)):
        r = 5 if i == len(steps) - 1 else 4
        lines.append(
            f'<circle cx="{x:.1f}" cy="{y:.1f}" r="{r}" fill="{t["accent"]}"/>'
        )
        anchor = "start" if i == 0 else ("end" if i == len(steps) - 1 else "middle")
        dx = 2 if i == 0 else (-2 if i == len(steps) - 1 else 0)
        # Keep label clear of line
        dy = -10
        if i == 2:
            dy = -11
        elif i == 3:
            dy = 17
        lines.append(
            f'<text x="{x + dx:.1f}" y="{y + dy:.1f}" fill="{t["text"]}" '
            f'font-size="11" font-weight="700" text-anchor="{anchor}">{esc(s["label_text"])}</text>'
        )
        lines.append(
            f'<text x="{x:.1f}" y="{bottom + 18}" fill="{t["muted"]}" '
            f'font-size="10.5" text-anchor="middle">{esc(s["short"])}</text>'
        )

    lines.append(
        f'<text x="20" y="{height - 14}" fill="{t["subtle"]}" font-size="10.5">'
        '*GPU-to-GPU (CUDA to Vulkan) measured on headless sway 1920x1080@60 (7.4 → 5.0 %). '
        'Other steps on KDE Plasma Wayland.'
        "</text>"
    )
    lines.append("</svg>")
    return "\n".join(lines) + "\n"


def render_player_modes(data: dict, theme_name: str) -> str:
    t = THEMES[theme_name]
    modes = data["player_linux_modes"]
    cases = modes["cases"]
    title = "Linux player CPU by mode (lower is better)"
    caption = modes["caption"]
    aria = (
        "Linux player CPU by resolution and mode: 1080p H.264 window 6.5% CPU-copy vs 5.0% GPU-to-GPU vs 3% mpv; "
        "1080p H.264 full screen 11.5% vs 4.9% vs 3%; 1440p HEVC window 6.7% vs 5.3% vs 3%; "
        "1440p HEVC full screen 13.7% vs 5.1%."
    )

    left = 192
    right = 92
    bar_w = WIDTH - left - right
    max_val = 16.0
    ticks = [0, 4, 8, 12, 16]

    bar_h = 13
    gap = 4
    case_gap = 18
    y = 94  # room for legend

    # Calculate height
    cy = y
    for c in cases:
        n = 3 if c["mpv"] is not None else 2
        cy += n * bar_h + (n - 1) * gap + case_gap
    height = cy + 36

    lines = svg_open(WIDTH, height, title, aria)
    add_header(lines, t, title, caption)

    # Legend
    lx = 20
    for lbl, color, opacity in [
        ("Nyxov (CPU-copy)", t["accent"], "0.45"),
        ("Nyxov (GPU-to-GPU)", t["accent"], "1"),
        ("mpv 0.41 (hwdec=auto)", t["ref"], "1"),
    ]:
        lines.append(
            f'<rect x="{lx}" y="62" width="12" height="10" rx="2" fill="{color}" fill-opacity="{opacity}"/>'
        )
        lines.append(
            f'<text x="{lx + 17}" y="71" fill="{t["muted"]}" font-size="11">{esc(lbl)}</text>'
        )
        lx += 160 if "mpv" not in lbl else 160

    grid_bottom = height - 42
    for tv in ticks:
        gx = left + (tv / max_val) * bar_w
        lines.append(
            f'<line x1="{gx:.1f}" y1="{y - 4}" x2="{gx:.1f}" y2="{grid_bottom}" '
            f'stroke="{t["grid"]}" stroke-width="1"/>'
        )
        lines.append(
            f'<text x="{gx:.1f}" y="{grid_bottom + 14}" fill="{t["subtle"]}" '
            f'font-size="10.5" text-anchor="middle">{tv}%</text>'
        )

    for c in cases:
        series = [
            (c["nyxov_cpu_copy"], t["accent"], "0.45", t["accent_text"], f'{c["nyxov_cpu_copy"]:.1f} %'),
            (c["nyxov_gpu_path"], t["accent"], "1", t["accent_text"], f'{c["nyxov_gpu_path"]:.1f} %'),
        ]
        if c["mpv"] is not None:
            series.append((c["mpv"], t["ref"], "1", t["ref_text"], f'{c["mpv"]:.0f} %'))

        block_h = len(series) * bar_h + (len(series) - 1) * gap
        label_y = y + block_h / 2 + 4
        lines.append(
            f'<text x="{left - 12}" y="{label_y:.1f}" fill="{t["text"]}" '
            f'font-size="12" font-weight="600" text-anchor="end">{esc(c["label"])}</text>'
        )
        if c.get("note"):
            lines.append(
                f'<text x="{left - 12}" y="{label_y + 13:.1f}" fill="{t["subtle"]}" '
                f'font-size="9.5" text-anchor="end">{esc(c["note"])}</text>'
            )

        for idx, (val, color, opacity, tcolor, vtxt) in enumerate(series):
            by = y + idx * (bar_h + gap)
            w = max(2.0, (val / max_val) * bar_w)
            lines.append(
                f'<rect x="{left}" y="{by}" width="{bar_w}" height="{bar_h}" rx="2.5" fill="{t["track"]}"/>'
            )
            lines.append(
                f'<rect x="{left}" y="{by}" width="{w:.1f}" height="{bar_h}" rx="2.5" '
                f'fill="{color}" fill-opacity="{opacity}"/>'
            )
            lines.append(
                f'<text x="{left + w + 7:.1f}" y="{by + 10.5}" fill="{tcolor}" '
                f'font-size="11" font-weight="600">{esc(vtxt)}</text>'
            )
        y += block_h + case_gap

    lines.append(
        f'<text x="20" y="{height - 10}" fill="{t["subtle"]}" font-size="10.5">'
        "GPU-to-GPU (CUDA to Vulkan) measured on headless sway 1920x1080@60 (A B B A, 2 passes each); "
        "CPU-copy and mpv from KDE Plasma Wayland table."
        "</text>"
    )
    lines.append("</svg>")
    return "\n".join(lines) + "\n"


def main() -> None:
    data = json.loads(DATA_PATH.read_text(encoding="utf-8"))
    meta = data["meta"]
    caption_cs2 = (
        f'{meta["pc"]} · HEVC NVENC CQP 22, p5, 30 s buffer, Opus, MKV · {meta["date"]}'
    )

    OUT_DOCS.mkdir(parents=True, exist_ok=True)
    OUT_SITE.mkdir(parents=True, exist_ok=True)

    charts: dict[str, dict[str, str]] = {}
    for theme in ("dark", "light"):
        charts[f"fps-cost-{theme}.svg"] = render_grouped_bars(
            data=data,
            theme_name=theme,
            title="In-game FPS cost vs no recorder (lower is better)",
            caption=caption_cs2,
            aria=(
                "In-game FPS cost vs no recorder. Windows 11 CS2: Nyxov 0.2.0 -8.7% (1% low -13.9%), "
                "OBS Studio 33 -9.2% (1% low -13.8%). Linux CS2: Nyxov 0.2.0 -10.0% (1% low -9.0%), "
                "OBS Studio 33 -15.0% (1% low -13.5%). Older Valorant round: Medal.tv -5.9%, "
                "NVIDIA App -6.7%, OBS Studio 33 -10.9%, SteelSeries GG Moments -18.2%."
            ),
            groups=["windows_cs2", "linux_cs2", "older_valorant"],
            value_fn=lambda r: abs(r["fps_cost_pct"]),
            label_fn=lambda r: f'{r["fps_cost_pct"]:.1f}%  (1% low {r["p1_cost_pct"]:.1f}%)',
            max_val=20.0,
            ticks=[0, 5, 10, 15, 20],
            tick_fmt=lambda v: f"-{v:.0f}%" if v else "0%",
            footnote="Difference under ~1% average FPS is a tie. Older Valorant round used a different game and background apps.",
        )

        charts[f"recorder-cpu-{theme}.svg"] = render_grouped_bars(
            data=data,
            theme_name=theme,
            title="Recorder CPU usage, % of one core (lower is better)",
            caption=caption_cs2,
            aria=(
                "Recorder CPU usage (% of one core). Windows 11 CS2: Nyxov 0.2.0 4-5%, OBS Studio 33 12%. "
                "Linux CS2: Nyxov 0.2.0 5%, OBS Studio 33 46%. Older Valorant round: NVIDIA App 6%, "
                "SteelSeries GG Moments 12%, OBS Studio 33 20%, Medal.tv 27%."
            ),
            groups=["windows_cs2", "linux_cs2", "older_valorant"],
            value_fn=lambda r: r["cpu_pct"],
            label_fn=lambda r: r["cpu_label"],
            max_val=50.0,
            ticks=[0, 10, 20, 30, 40, 50],
            tick_fmt=lambda v: f"{v:.0f}%",
            footnote="100% = one full CPU core (test CPU has 12 threads). Nyxov Windows 4-5% plotted at midpoint 4.5%.",
        )

        charts[f"recorder-ram-{theme}.svg"] = render_grouped_bars(
            data=data,
            theme_name=theme,
            title="Recorder peak memory usage (lower is better)",
            caption=caption_cs2,
            aria=(
                "Recorder peak RAM. Windows 11 CS2 (private): Nyxov 0.2.0 472 MB, OBS Studio 33 544 MB. "
                "Linux CS2 (PSS): Nyxov 0.2.0 389 MB, OBS Studio 33 590 MB. Older Valorant round: "
                "OBS Studio 33 495 MB, NVIDIA App 892 MB, Medal.tv 1525 MB, SteelSeries GG Moments 1897 MB."
            ),
            groups=["windows_cs2", "linux_cs2", "older_valorant"],
            value_fn=lambda r: r["ram_mb"],
            label_fn=lambda r: f'{r["ram_mb"]} MB',
            max_val=2000.0,
            ticks=[0, 500, 1000, 1500, 2000],
            tick_fmt=lambda v: f"{v:.0f} MB",
            footnote="Windows: private bytes. Linux: PSS. Both run in the tray (open Nyxov window adds ~120 MB).",
        )

        charts[f"player-history-{theme}.svg"] = render_player_history(data, theme)
        charts[f"player-modes-{theme}.svg"] = render_player_modes(data, theme)

    for name, content in charts.items():
        (OUT_DOCS / name).write_text(content, encoding="utf-8")
        if name.endswith("-dark.svg"):
            shutil.copy2(OUT_DOCS / name, OUT_SITE / name)

    print(f"Wrote {len(charts)} SVGs to {OUT_DOCS} and copied dark variants to {OUT_SITE}.")


if __name__ == "__main__":
    main()
