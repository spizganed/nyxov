#!/usr/bin/env python3
"""Build site/faq.html and site/install.html from FAQ.md and docs/INSTALL.md.
Needs `pip install markdown`. Run from anywhere.
"""
import html
import json
import posixpath
import re
from pathlib import Path

import markdown

ROOT = Path(__file__).resolve().parent.parent
GH = "https://github.com/spizganed/nyxov/blob/main/"
SITE = "https://spizganed.github.io/nyxov/"

SITE_LINKS = {
    "FAQ.md": "faq.html",
    "docs/INSTALL.md": "install.html",
}


def slugify(value, separator):
    """GitHub anchors: lowercase, drop punctuation, spaces to '-'."""
    value = re.sub(r"[^\w\- ]", "", value.strip().lower())
    return value.replace(" ", separator)


def part(text, name):
    m = re.search(rf"<!-- {name} -->\n(.*?)<!-- /{name} -->", text, re.S)
    if not m:
        raise SystemExit(f"marker {name} missing in site/index.html")
    return m.group(1)


def make_fix_link(source_rel):
    base_dir = posixpath.dirname(source_rel)

    def fix_link(m):
        url = m.group(2)
        if url.startswith(SITE):
            rel = url[len(SITE):]
            if not rel or rel.startswith("#"):
                rel = "./" + rel
            return f'{m.group(1)}"{rel}"'
        if re.match(r"[a-z][a-z0-9+.-]*:|#|/|\./", url, re.I):
            return f'{m.group(1)}"{url}"'
        path_part, sep, frag = url.partition("#")
        if path_part.endswith(".html"):
            return f'{m.group(1)}"{url}"'
        norm = posixpath.normpath(posixpath.join(base_dir, path_part))
        if norm in SITE_LINKS:
            target = SITE_LINKS[norm] + (f"#{frag}" if sep else "")
            return f'{m.group(1)}"{target}"'
        if norm == "README.md" and frag == "install":
            return f'{m.group(1)}"install.html"'
        full = GH + norm + (f"#{frag}" if sep else "")
        return f'{m.group(1)}"{full}"'

    return fix_link


def build_page(source_rel, out_name, title, desc, header, footer, head_icon):
    md = markdown.Markdown(
        extensions=["toc", "tables", "fenced_code", "attr_list"],
        extension_configs={"toc": {"slugify": slugify}},
    )
    raw = (ROOT / source_rel).read_text(encoding="utf-8")
    # GitHub nests a list item indented 2-3 spaces; Python-Markdown needs 4.
    normalized = re.sub(r"^ {2,3}(?=[-*+] |\d+\. )", "    ", raw, flags=re.M)
    body = md.convert(normalized)
    body = re.sub(r'(href=)"([^"]*)"', make_fix_link(source_rel), body)

    url = f"{SITE}{out_name}"
    ld = json.dumps(
        {
            "@context": "https://schema.org",
            "@type": "WebPage",
            "name": title,
            "description": desc,
            "url": url,
            "isPartOf": {"@type": "WebSite", "name": "Nyxov", "url": SITE},
        },
        ensure_ascii=False,
    )
    esc_title = html.escape(title)
    esc_desc = html.escape(desc)
    page = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{esc_title}</title>
<meta name="description" content="{esc_desc}">
<meta name="theme-color" content="#000000" media="(prefers-color-scheme: dark)">
<meta name="theme-color" content="#fafafa" media="(prefers-color-scheme: light)">
<meta name="color-scheme" content="dark light">
<link rel="canonical" href="{url}">
{head_icon}
<link rel="apple-touch-icon" href="icon.png">
<meta property="og:type" content="website">
<meta property="og:site_name" content="Nyxov">
<meta property="og:title" content="{esc_title}">
<meta property="og:description" content="{esc_desc}">
<meta property="og:url" content="{url}">
<meta property="og:image" content="{SITE}og.jpg">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="The Nyxov clip library with saved game clips">
<meta name="twitter:card" content="summary_large_image">
<meta name="twitter:title" content="{esc_title}">
<meta name="twitter:description" content="{esc_desc}">
<meta name="twitter:image" content="{SITE}og.jpg">
<link rel="stylesheet" href="style.css">
<script type="application/ld+json">
{ld}
</script>
</head>
<body>
<a class="skip" href="#main">Skip to content</a>
{header}
<main id="main" class="faq">
{body}
</main>
{footer}
</body>
</html>
"""
    (ROOT / "site" / out_name).write_text(page, encoding="utf-8")


def main():
    index = (ROOT / "site/index.html").read_text(encoding="utf-8")
    # Index nav anchors point at the home page from subpages.
    nav = lambda s: re.sub(r'href="#([^"]*)"', r'href="./#\1"', s)
    header = nav(part(index, "site-header"))
    footer = nav(part(index, "site-footer"))
    head_icon = re.search(r'<link rel="icon"[^>]*>', index).group(0)

    pages = [
        (
            "FAQ.md",
            "faq.html",
            "Nyxov FAQ — Setup, Clips, Sound, Discord & Graphics Cards",
            "Answers on installing Nyxov on Windows 11 and Linux, sound tracks per app, Discord clip size, GPU support and game FPS impact.",
        ),
        (
            "docs/INSTALL.md",
            "install.html",
            "Install Nyxov — Windows 11, Linux Packages, Wayland & Config",
            "Install and set up Nyxov on Windows 11 and Linux (AppImage, .deb, .rpm, Arch PKGBUILD, tarball, Flatpak), verify checksums and configure save keys.",
        ),
    ]
    for source_rel, out_name, title, desc in pages:
        build_page(source_rel, out_name, title, desc, header, footer, head_icon)


if __name__ == "__main__":
    main()
