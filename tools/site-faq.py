#!/usr/bin/env python3
"""Build site/faq.html from FAQ.md. Needs `pip install markdown`. Run from anywhere."""
import html
import re
from pathlib import Path

import markdown

ROOT = Path(__file__).resolve().parent.parent
GH = "https://github.com/spizganed/nyxov/blob/main/"
SITE = "https://spizganed.github.io/nyxov/"


def slugify(value, separator):
    """GitHub anchors: lowercase, drop punctuation, spaces to '-'."""
    value = re.sub(r"[^\w\- ]", "", value.strip().lower())
    return value.replace(" ", separator)


def part(text, name):
    m = re.search(rf"<!-- {name} -->\n(.*?)<!-- /{name} -->", text, re.S)
    if not m:
        raise SystemExit(f"marker {name} missing in site/index.html")
    return m.group(1)


def fix_link(m):
    url = m.group(2)
    if not re.match(r"[a-z][a-z0-9+.-]*:|#|/", url, re.I):
        url = GH + url
    return f'{m.group(1)}"{url}"'


index = (ROOT / "site/index.html").read_text(encoding="utf-8")
# Index nav anchors point at the home page from here.
nav = lambda s: re.sub(r'href="#([^"]*)"', r'href="./#\1"', s)
header = nav(part(index, "site-header"))
footer = nav(part(index, "site-footer"))
head = re.search(r'<link rel="icon"[^>]*>', index).group(0)

md = markdown.Markdown(
    extensions=["toc", "tables", "fenced_code", "attr_list"],
    extension_configs={"toc": {"slugify": slugify}},
)
# GitHub nests a list item indented 2-3 spaces; Python-Markdown needs 4.
faq = re.sub(r"^ {2,3}(?=[-*+] |\d+\. )", "    ", (ROOT / "FAQ.md").read_text(encoding="utf-8"), flags=re.M)
body = md.convert(faq)
body = re.sub(r'(href=)"([^"]*)"', fix_link, body)
body = body.replace("<p><strong>TL;DR:", '<p class="tldr"><strong>TL;DR:')

title = "Nyxov FAQ"
desc = "Answers about Nyxov, the open-source instant replay recorder for Linux and Windows 11."
page = f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<meta name="description" content="{html.escape(desc)}">
<meta name="theme-color" content="#000000">
<meta name="color-scheme" content="dark">
<link rel="canonical" href="{SITE}faq.html">
{head}
<link rel="apple-touch-icon" href="icon.png">
<meta property="og:type" content="website">
<meta property="og:site_name" content="Nyxov">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{html.escape(desc)}">
<meta property="og:url" content="{SITE}faq.html">
<meta property="og:image" content="{SITE}og.jpg">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="793">
<meta name="twitter:card" content="summary_large_image">
<meta name="twitter:title" content="{title}">
<meta name="twitter:description" content="{html.escape(desc)}">
<meta name="twitter:image" content="{SITE}og.jpg">
<link rel="stylesheet" href="style.css">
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
(ROOT / "site/faq.html").write_text(page, encoding="utf-8")
