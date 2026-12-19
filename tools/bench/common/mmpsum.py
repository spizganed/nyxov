#!/usr/bin/env python3
"""mmpsum.py <file.mmp>...: VMMap snapshot -> private bytes by region type and top details (MB)."""
import re, sys, collections, xml.etree.ElementTree as ET

def summarize(path):
    root = ET.parse(path).getroot()
    regions = root.iter("Region")
    by_type, by_detail = collections.Counter(), collections.Counter()
    for r in regions:
        pb = int(r.get("PrivateBytes", 0))
        if not pb:
            continue
        t = r.get("Type", "?"); d = r.get("Details", "")
        by_type[t] += pb
        key = re.sub(r"\d+", "#", d)[:60] if d else "(none)"
        by_detail[f"{t}: {key}"] += pb
    mb = lambda b: f"{b / 2**20:8.1f}"
    print(f"== {path}  total private {mb(sum(by_type.values()))} MB")
    for t, b in by_type.most_common():
        print(f"  {mb(b)}  {t}")
    print("  top details:")
    for k, b in by_detail.most_common(12):
        print(f"    {mb(b)}  {k}")

for p in sys.argv[1:]:
    summarize(p)
