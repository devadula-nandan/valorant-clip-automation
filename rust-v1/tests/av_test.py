"""A/V sync of the Rust build: a fullscreen window flashes white and a beep plays at the same instant
(beep placed on PortAudio's DAC clock) every second, while `ValorantClipper.exe --record` records.
Prints flash->beep offsets in the saved clip (ideal about -10 ms) and each stamp vs the schedule.
Usage: python tests/av_test_rs.py <ValorantClipper.exe>
"""
import os, subprocess, sys, time, tkinter as tk
import numpy as np
import pyaudiowpatch as pa
SR = 48000
BEEP = (20000 * np.sin(2 * np.pi * 1000 * np.arange(1440) / SR)).astype(np.int16)

EXE = sys.argv[1]
OUT = os.path.join(os.environ["TEMP"], "valclip_av_rs.mp4")
FF = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "vendor", "ffmpeg.exe")

p = pa.PyAudio()
st = {"next": None, "clock": 0.0}
def cb(data, frames, ti, status):
    out = np.zeros(frames, np.int16)
    if st["next"] is not None:
        i = int(round((st["next"] - ti["output_buffer_dac_time"] - st["clock"]) * SR))
        if i < frames:
            st["pending"], st["at"], st["next"] = BEEP, max(i, 0), None
    if st.get("pending") is not None:
        i, r = st.pop("at", 0), st["pending"]
        n = min(len(r), frames - i)
        out[i:i + n] = r[:n]
        st["pending"] = r[n:] if n < len(r) else None
    return (np.repeat(out, 2).tobytes(), pa.paContinue)
stream = p.open(format=pa.paInt16, channels=2, rate=SR, output=True, frames_per_buffer=480, stream_callback=cb)
offs = []
for _ in range(20):
    t1 = time.time(); s = stream.get_time(); t2 = time.time(); offs.append((t1 + t2) / 2 - s); time.sleep(0.01)
st["clock"] = float(np.median(offs))

def measure(f, t_file0=None, sched=None):
    """Flash onsets (video) vs beep onsets (audio) in one file -> offsets in ms (+ = sound late).
    With t_file0 (epoch of file time 0) and sched (scheduled instants) also prints absolute errors."""
    info = subprocess.run([FF, "-loglevel", "info", "-i", f, "-map", "0:v", "-vf", "scale=96:54,format=gray,showinfo",
                           "-f", "null", "-"], capture_output=True, text=True).stderr
    pts = np.array([float(l.split("pts_time:")[1].split()[0]) for l in info.splitlines() if "pts_time:" in l])
    raw = subprocess.run([FF, "-loglevel", "error", "-i", f, "-map", "0:v", "-vf", "scale=96:54,format=gray",
                          "-f", "rawvideo", "-"], capture_output=True).stdout
    m = np.frombuffer(raw, np.uint8).reshape(-1, 54, 96).mean(axis=(1, 2))[: len(pts)]
    ai = subprocess.run([FF, "-loglevel", "info", "-i", f, "-map", "0:a", "-af", "ashowinfo", "-frames:a", "1",
                         "-f", "null", "-"], capture_output=True, text=True).stderr
    a0 = float(ai.split("pts_time:")[1].split()[0])
    x = np.frombuffer(subprocess.run([FF, "-loglevel", "error", "-i", f, "-map", "0:a", "-ac", "1", "-ar", str(SR),
                                      "-f", "s16le", "-"], capture_output=True).stdout, np.int16).astype(float)
    env = np.abs(x[: len(x) // 48 * 48]).reshape(-1, 48).max(axis=1) > 3000
    beeps = [a0 + i / 1000 for i in range(1, len(env)) if env[i] and not env[i - 1]]
    beeps = [b for i, b in enumerate(beeps) if i == 0 or b - beeps[i - 1] > 0.3]
    flashes = [pts[i] for i in range(1, len(m)) if m[i] > 128 >= m[i - 1]]
    off = [round((min(beeps, key=lambda b: abs(b - v)) - v) * 1000) for v in flashes if beeps]
    if t_file0 is not None:
        near = lambda xs: [round((t_file0 + x - min(sched, key=lambda s: abs(s - t_file0 - x))) * 1000) for x in xs]
        print("   flash stamp - scheduled (ms):", near(flashes))
        print("   beep  stamp - scheduled (ms):", near(beeps))
    gaps = np.round(np.diff(pts) * 1000, 1)
    return off, dict(zip(*np.unique(gaps, return_counts=True)))



rec = subprocess.Popen([EXE, "--record", "16", OUT], stdout=subprocess.PIPE, text=True)
root = tk.Tk(); root.attributes("-fullscreen", True); root.configure(bg="black"); root.config(cursor="none"); root.update()
t0 = time.time(); nxt = t0 + 7.0; sched = []
while time.time() < t0 + 16:
    if time.time() >= nxt - 0.15 and st["next"] is None and not st.get("armed"):
        st["next"] = nxt; st["armed"] = True
    if time.time() >= nxt:
        root.configure(bg="white"); root.update(); time.sleep(0.1); root.configure(bg="black"); root.update()
        sched.append(nxt); nxt += 1.0; st["armed"] = False
    root.update(); time.sleep(0.001)
root.destroy(); stream.close(); p.terminate()
out = rec.communicate()[0]; print(out.strip().splitlines()[-1])
start = float(out.split("start_epoch=")[1].split()[0])
off, gaps = measure(OUT, start, sched)
print("flash->beep ms", off, "\nframe gaps(ms):count", gaps)
