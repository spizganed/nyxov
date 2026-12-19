#!/usr/bin/env python3
"""Replay clip integrity check. Usage: integrity.py [--freeze] <clip.mkv>..."""
import json, os, re, subprocess, sys

VIDEO_MAX_GAP_MS = 35.0
VIDEO_WARN_GAP_MS = 20.0
AUDIO_MAX_GAP_MS = 25.0
AV_START_TOL_MS = 50.0
AV_LEN_TOL_MS = 50.0


def run(cmd):
    return subprocess.run(cmd, capture_output=True, text=True, errors="replace").stdout


def probe(path):
    streams = json.loads(run(["ffprobe", "-v", "error", "-show_streams", "-show_format",
                              "-of", "json", path]) or "{}")
    pk = json.loads(run(["ffprobe", "-v", "error", "-show_packets", "-show_entries",
                         "packet=stream_index,pts_time,duration_time,flags", "-of", "json",
                         path]) or "{}")
    by = {}
    for p in pk.get("packets", []):
        if "pts_time" in p:
            by.setdefault(p["stream_index"], []).append(
                (float(p["pts_time"]), float(p.get("duration_time") or 0), p.get("flags", "")))
    for v in by.values():
        v.sort()
    return streams, by


def holes_ms(pk):
    """Silence between packets: next start minus (start + duration) of the previous one.
    Container-independent: MP4 stores Opus priming in a longer first packet, which is no hole."""
    return [(b[0] - a[0] - (a[1] or 0)) * 1000 for a, b in zip(pk, pk[1:])]


def gaps_ms(pk):
    return [(b[0] - a[0]) * 1000 for a, b in zip(pk, pk[1:])]


def span(pk, fallback_dur):
    """(start, end) in s from first pts and last pts + last duration."""
    return pk[0][0], pk[-1][0] + (pk[-1][1] or fallback_dur)


def freezes(path):
    err = subprocess.run(["ffmpeg", "-nostats", "-i", path, "-map", "0:v:0", "-vf",
                          "freezedetect=n=0.001:d=0.1", "-f", "null", "-"],
                         capture_output=True, text=True, errors="replace").stderr
    return [float(x) for x in re.findall(r"freeze_start: ([\d.]+)", err)]


def check(path, do_freeze):
    info, by = probe(path)
    fails, lines = [], []
    st = info.get("streams", [])
    vs = [s for s in st if s.get("codec_type") == "video"]
    aus = [s for s in st if s.get("codec_type") == "audio"]
    if not vs:
        return ["no video stream"], ["no video stream found"]
    v = vs[0]
    vp = by.get(v["index"], [])
    if not vp:
        return ["no video packets"], ["no video packets"]
    rfr, afr = v.get("r_frame_rate"), v.get("avg_frame_rate")
    # Constant frame rate: the average must equal the declared rate (60, 144, 165...).
    def rate(fr):
        n, _, d = (fr or "0/0").partition("/")
        return float(n) / float(d) if d and float(d) else 0.0
    if not rate(rfr) or abs(rate(afr) - rate(rfr)) > 0.005 * rate(rfr):
        fails.append(f"fps r={rfr} avg={afr}")
    key = "K" in vp[0][2]
    if not key:
        fails.append("first video packet not keyframe")
    vg = gaps_ms(vp)
    # The last interval of a replay clip can be 2 frames long: the B-frames
    # before the newest P-frame were still in the encoder at the save.
    tail = vg.pop() if vg else 0
    vmax = max(vg, default=0)
    nbig = sum(g > VIDEO_WARN_GAP_MS for g in vg)
    if vmax >= VIDEO_MAX_GAP_MS:
        fails.append(f"video maxgap {vmax:.1f}ms")
    vs0, ve = span(vp, 1 / 60)
    vlen = ve - vs0
    size = os.path.getsize(path)
    mbit = size * 8 / vlen / 1e6 if vlen > 0 else 0
    lines.append(f"video {v.get('codec_name')} {v.get('width')}x{v.get('height')} {rfr} "
                 f"key-first={'yes' if key else 'no'} maxgap={vmax:.1f}ms (>{VIDEO_WARN_GAP_MS:.0f}ms: {nbig}) tail={tail:.0f}ms "
                 f"{vlen:.1f}s {mbit:.1f} Mbit/s {size / 1e6:.1f} MB")
    rng = v.get("color_range") or "missing"
    lines.append(f"colour {v.get('pix_fmt')} {rng} {v.get('color_space', '?')}/"
                 f"{v.get('color_primaries', '?')}/{v.get('color_transfer', '?')}")
    if rng in ("missing", "unknown"):
        fails.append("color_range missing/unknown")
    if do_freeze:
        fz = freezes(path)
        lines.append(f"freeze count={len(fz)}" + (" at " + ", ".join(f"{t:.1f}s" for t in fz[:10]) if fz else ""))
    parts = []
    for a in aus:
        title = a.get("tags", {}).get("title") or a.get("tags", {}).get("TITLE") or f"#{a['index']}"
        ap = by.get(a["index"], [])
        if not ap:
            fails.append(f"audio {title}: no packets")
            parts.append(f"{title} NO PACKETS")
            continue
        as0, ae = span(ap, 0.02)
        ds, dl = (as0 - vs0) * 1000, ((ae - as0) - vlen) * 1000
        ag = max(gaps_ms(ap), default=0)
        hole = max(holes_ms(ap), default=0)
        if abs(ds) > AV_START_TOL_MS:
            fails.append(f"audio {title} start {ds:+.0f}ms")
        if abs(dl) > AV_LEN_TOL_MS:
            fails.append(f"audio {title} len {dl:+.0f}ms")
        if hole >= AUDIO_MAX_GAP_MS - 20.0:
            fails.append(f"audio {title} hole {hole:.0f}ms")
        parts.append(f"{title} ({a.get('codec_name')}) start{ds:+.0f}ms len{dl:+.0f}ms maxgap={ag:.0f}ms")
    lines.append("audio " + (" | ".join(parts) if parts else "none"))
    return fails, lines


def main():
    args = sys.argv[1:]
    do_freeze = "--freeze" in args
    files = [a for a in args if a != "--freeze"]
    if not files:
        sys.exit(__doc__)
    nfail = 0
    for f in files:
        try:
            fails, lines = check(f, do_freeze)
        except Exception as e:
            fails, lines = [f"error: {e!r}"], []
        nfail += bool(fails)
        print(f"clip: {os.path.basename(f)}  {'FAIL' if fails else 'PASS'}")
        for l in lines:
            print("  " + l)
        for x in fails:
            print("  FAIL: " + x)
    print(f"summary: {len(files) - nfail} pass, {nfail} fail, {len(files)} total")
    sys.exit(1 if nfail else 0)


if __name__ == "__main__":
    main()
