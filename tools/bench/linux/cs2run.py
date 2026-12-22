#!/usr/bin/env python3
"""cs2run.py <none|nyxov|obs> <tag>: one hands-off CS2 Dust2 benchmark pass on Linux.
Starts the recorder, launches CS2 on the benchmark map, measures recorder CPU/PSS and GPU temp
between "VProfLite started" and "FPS: Avg=", saves a clip, stops everything. Appends a CSV row.
Needs env.sh sourced and guard.sh clean done. Steam must be running."""
import argparse, csv, json, os, re, subprocess as sp, time
B = os.path.expanduser("~/nyxov-bench")
NX = os.environ.get("BIN") or f"{B}/bin"  # dir with nyxov + nyxov-daemon
LOG = os.path.expanduser("~/.local/share/Steam/steamapps/common/Counter-Strike Global Offensive/game/csgo/console.log")
ap = argparse.ArgumentParser(); ap.add_argument("app"); ap.add_argument("tag")
ap.add_argument("--csv", default=f"{B}/results/cs2.csv")
ap.add_argument("--env", action="append", default=[], help="K=V for the nyxov daemon (debug modes)")
ap.add_argument("--audio-apps", type=int, default=0, help="N named mpv audio apps into a silent null sink")
ap.add_argument("--midsave", type=float, default=0, help="nyxov: save a clip this many s into the map run")
ap.add_argument("--split", choices=["0", "1"], help="set nyxov audio_split for this run")
ap.add_argument("--software", action="store_true", help="nyxov: [encode] software = true (CPU encoder)")
a = ap.parse_args()
RUN = f"{B}/results/{a.tag}"; OUT = f"{RUN}/clips"; os.makedirs(OUT, exist_ok=True)
for _c in os.listdir(OUT): os.remove(f"{OUT}/{_c}")  # a reused tag starts with no clips
TCK = os.sysconf("SC_CLK_TCK")
def sh(c): return sp.run(c, shell=True, capture_output=True, text=True).stdout
def tree(pid):
    out, todo = set(), [pid]
    while todo:
        p = todo.pop(); out.add(p)
        try:
            for t in os.listdir(f"/proc/{p}/task"):
                todo += [int(c) for c in open(f"/proc/{p}/task/{t}/children").read().split()]
        except OSError: pass
    return out
def ticks(p):
    try: s = open(f"/proc/{p}/stat").read().rsplit(")", 1)[1].split(); return int(s[11]) + int(s[12])
    except OSError: return None
def pss(pids):
    out = sh("sudo -n cat " + " ".join(f"/proc/{p}/smaps_rollup" for p in pids) + " 2>/dev/null")
    return sum(int(l.split()[1]) for l in out.splitlines() if l.startswith("Pss:")) / 1024
def vram(pids):
    # Per-process "Used GPU Memory" (MiB) from nvidia-smi, summed over pids.
    tot, cur = 0, None
    for l in sh("nvidia-smi -q -d PIDS").splitlines():
        k, _, v = l.partition(":"); k, v = k.strip(), v.strip()
        if k == "Process ID": cur = int(v)
        elif k == "Used GPU Memory" and cur in pids and v.split()[0].isdigit(): tot += int(v.split()[0])
    return tot
def gpu():
    v = sh("nvidia-smi --query-gpu=temperature.gpu,utilization.gpu,utilization.encoder,clocks.mem,pstate --format=csv,noheader,nounits").split(",")
    return [float(x) for x in v[:4]] + [v[4].strip()]

env = dict(os.environ); proc = None; renv = None
GEN = [("Music", "anoisesrc=c=pink:a=0.3"), ("Voice", "sine=f=220,tremolo=f=4:d=0.9"),
       ("Browser", "anoisesrc=c=brown:a=0.3"), ("Chat", "sine=f=660,tremolo=f=6:d=0.8")]
gens = []
if a.audio_apps:
    if "nyxov_bench_sink" not in sh("pactl list short sinks"):
        sh("pactl load-module module-null-sink sink_name=nyxov_bench_sink")
    for name, src in GEN[:a.audio_apps]:
        gens.append(sp.Popen(["mpv", "--no-video", "--really-quiet", "--loop=inf", f"--audio-client-name={name}",
                              "--audio-device=pulse/nyxov_bench_sink", f"av://lavfi:{src}"]))
    time.sleep(2)
if a.app == "nyxov":
    cfg = f"{B}/nyxov-cfg"; t = open(f"{cfg}/nyxov/config.toml").read()
    # Portal restore tokens are single-use: borrow the owner's, hand the new one back at exit.
    owner_tok = os.path.expanduser("~/.config/nyxov/screencast-restore-token")
    if os.path.exists(owner_tok): sp.run(["cp", "-p", owner_tok, f"{cfg}/nyxov/"])
    import atexit
    atexit.register(lambda: os.path.exists(f"{cfg}/nyxov/screencast-restore-token")
                    and sp.run(["cp", "-p", f"{cfg}/nyxov/screencast-restore-token", owner_tok]))
    t = re.sub(r'(?m)^save_dir = .*$', f'save_dir = "{OUT}"', t)
    t = re.sub(r'(?m)^audio_split = .*$', f'audio_split = {"false" if a.split == "0" else "true"}', t)
    t = re.sub(r'(?m)^software = .*\n', '', t)
    if a.software:
        t = re.sub(r'(?m)^\[encode\]\n', '[encode]\nsoftware = true\n', t) if re.search(r'(?m)^\[encode\]', t) else t + "\n[encode]\nsoftware = true\n"
    open(f"{cfg}/nyxov/config.toml", "w").write(t)
    os.makedirs(f"{RUN}/rt", mode=0o700, exist_ok=True)
    renv = dict(env, XDG_CONFIG_HOME=cfg, XDG_STATE_HOME=f"{RUN}/state", XDG_RUNTIME_DIR=f"{RUN}/rt")
    renv.update(kv.split("=", 1) for kv in a.env)
    proc = sp.Popen([f"{NX}/nyxov-daemon"], env=renv, stdout=open(f"{RUN}/app.log", "w"), stderr=sp.STDOUT)
elif a.app == "obs":
    ini = os.path.expanduser("~/.config/obs-studio/basic/profiles/Bench/basic.ini"); t = open(ini).read()
    open(ini, "w").write(re.sub(r'(?m)^RecFilePath=.*$', f'RecFilePath={OUT}', t))
    proc = sp.Popen(["obs", "--startreplaybuffer", "--minimize-to-tray", "--disable-shutdown-check",
                     "--disable-updater", "--profile", "Bench", "--collection", "Bench"],
                    env=dict(env, QT_QPA_PLATFORM="wayland"), cwd="/usr/bin",
                    stdout=open(f"{RUN}/app.log", "w"), stderr=sp.STDOUT)
time.sleep(5 if proc else 0)
if proc and proc.poll() is not None: raise SystemExit(f"{a.app} exited early, see {RUN}/app.log")

start = os.path.getsize(LOG) if os.path.exists(LOG) else 0
TYPE_MAP = ("export YDOTOOL_SOCKET=/tmp/.ydotool_socket; xdotool windowactivate $(xdotool search --class cs2 | head -1);"
            " sleep 1; ydotool key 41:1 41:0; sleep 1; ydotool type 'map_workshop 3240880604 de_dust2';"
            " ydotool key 28:1 28:0; sleep 1; ydotool key 41:1 41:0")
reused = bool(sh("pgrep -x cs2"))
if reused:  # keep the game open: type the map command into the console (menu binds do not fire)
    sh(TYPE_MAP)
else:
    sp.run("systemctl --user reset-failed cs2-bench 2>/dev/null; systemctl --user stop cs2-bench 2>/dev/null", shell=True)
    sp.run(["systemd-run", "--user", "--unit=cs2-bench", f"{B}/scripts/cs2-launch.sh",
            "+map_workshop", "3240880604", "de_dust2"], capture_output=True)
def new_log():
    try:
        with open(LOG, "rb") as f:
            if os.path.getsize(LOG) < start: f.seek(0)  # CS2 rewrote the log
            else: f.seek(start)
            return f.read().decode(errors="replace")
    except OSError: return ""
last, acc, mem, vmem, temps, gutil, enc, memclk, pst = {}, 0, [], [], [], [], [], [], []
def threads(pid):
    out = {}
    try:
        for t in os.listdir(f"/proc/{pid}/task"):
            try:
                st = open(f"/proc/{pid}/task/{t}/stat").read(); name = st[st.index("(") + 1:st.rindex(")")]
                f = st.rsplit(")", 1)[1].split(); out[t] = (name, int(f[11]) + int(f[12]))
            except (OSError, ValueError): pass
    except OSError: pass
    return out
th0 = None
started = None; res = None; i = 0; midsaved = None; t_end = time.time() + 420
while time.time() < t_end:
    time.sleep(1); txt = new_log()
    m = re.search(r"FPS: Avg=([\d.]+), P1=([\d.]+)", txt)
    if m: res = (float(m[1]), float(m[2])); break
    if reused and started is None and i == 0 and time.time() > t_end - 400 and "Loading (de_dust2" not in txt:
        sh(TYPE_MAP); i = 1  # one retry: the console was open, so the first ` closed it
    if started is None and "VProfLite started" in txt:
        started = time.time(); th0 = threads(proc.pid) if proc else None
    if started is None: continue
    if a.midsave and a.app == "nyxov" and not midsaved and time.time() - started >= a.midsave:
        sp.run([f"{NX}/nyxov", "clip"], env=renv, capture_output=True, timeout=60); midsaved = time.time()
    for p in (tree(proc.pid) if proc else ()):
        v = ticks(p)
        if v is None: continue
        if p in last: acc += v - last[p]
        last[p] = v
    g = gpu(); temps.append(g[0]); gutil.append(g[1]); enc.append(g[2]); memclk.append(g[3]); pst.append(g[4])
    if proc and i % 10 == 0: t = set(tree(proc.pid)); mem.append(pss(t)); vmem.append(vram(t))
    i += 1
win = time.time() - started if started else 0
if proc and th0:
    th1, by = threads(proc.pid), {}
    for t, (name, v) in th1.items():
        by[name] = by.get(name, 0) + v - th0.get(t, (name, 0))[1]
    with open(f"{RUN}/threads.txt", "w") as f:
        for name, v in sorted(by.items(), key=lambda x: -x[1]):
            f.write(f"{100 * v / TCK / win:6.2f}%  {name}\n")
save = ""
if proc and res:
    if a.app == "nyxov":
        r = sp.run([f"{NX}/nyxov", "clip"], env=renv, capture_output=True, text=True, timeout=60)
        save = f"rc={r.returncode}"
    elif a.app == "obs":
        from websockets.sync.client import connect
        with connect("ws://127.0.0.1:4455") as w:
            json.loads(w.recv())
            w.send(json.dumps({"op": 1, "d": {"rpcVersion": 1}})); json.loads(w.recv())
            w.send(json.dumps({"op": 6, "d": {"requestType": "SaveReplayBuffer", "requestId": "s"}})); save = str(json.loads(w.recv())["d"]["requestStatus"]["result"])
    sizes, t_save = None, time.time() + 20  # wait until a clip exists and stops growing
    while time.time() < t_save:
        time.sleep(1)
        now = [os.path.getsize(f"{OUT}/{c}") for c in os.listdir(OUT)]
        if now and now == sizes: break
        sizes = now
time.sleep(2)  # back to the menu
if proc:
    if a.app == "nyxov": sp.run([f"{NX}/nyxov", "quit"], env=renv, capture_output=True, timeout=30)
    else: proc.terminate()
    try: proc.wait(timeout=20)
    except sp.TimeoutExpired: proc.kill(); proc.wait()
for g in gens: g.terminate()
row = dict(tag=a.tag, app=a.app, env=" ".join(a.env) + (" software" if a.software else ""), audio_apps=a.audio_apps, split=a.split or "", time=time.strftime("%F %T"),
           avg=res[0] if res else "", p1=res[1] if res else "",
           app_cpu_pct=round(100 * acc / TCK / win, 1) if proc and win else "",
           pss_mb=round(max(mem), 0) if mem else "", vram_mb=max(vmem) if vmem else "", gpu_util=round(sum(gutil) / len(gutil), 1) if gutil else "",
           nvenc_util=round(sum(enc) / len(enc), 1) if enc else "", temp_max=max(temps) if temps else "",
           mem_clk_avg=round(sum(memclk) / len(memclk)) if memclk else "", p0_share=round(pst.count("P0") / len(pst), 2) if pst else "",
           window_s=round(win, 1), clips=len(os.listdir(OUT)), save=save,
           clip_mb=round(sum(os.path.getsize(f"{OUT}/{c}") for c in os.listdir(OUT)) / 1e6, 1))
new = not os.path.exists(a.csv)
with open(a.csv, "a", newline="") as f:
    w = csv.DictWriter(f, fieldnames=list(row)); new and w.writeheader(); w.writerow(row)
print(json.dumps(row), flush=True)
