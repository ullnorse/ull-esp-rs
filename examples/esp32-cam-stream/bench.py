#!/usr/bin/env python3
"""ESP32-CAM benchmark: this firmware against Espressif's CameraWebServer.

    ./bench.py                    flash both, measure both, restore this firmware
    ./bench.py --only ours        measure the running Rust firmware, no flashing
    ./bench.py --only cws         flash and measure CameraWebServer, then restore
    ./bench.py --only ours --viewers 1,2,3,4    several clients stream at once

For each frame size and JPEG quality it streams for --secs and reports
frames per second, KB/s and average frame size, decoding every frame (Pillow,
if installed). With several viewers fps is per viewer, KB/s the total, and a
viewer refused or reset before its first frame counts as failed. For this firmware it also reports capture fps, RSSI and raw TCP
(/blast) with the camera on and off. Results are printed as a Markdown table
and saved as JSON next to this script under bench-results/.

CameraWebServer is the arduino-esp32 example built for the AI-Thinker pins
with the Wi-Fi from ~/.config/ull-esp/device.env (ARDUINO_CLI and
ARDUINO_CONFIG point at an arduino-cli with the esp32 core). --cws picks the
builds: `stock`, `drive1x` (one added line: OV3660 pad drive 0x302C[7:6] = 1x,
as this firmware sets it; at 4x the sensor's pixel bus deafens the radio, so
the stock build does not even see a -84 dBm access point) or `both`. Builds
live in ~/.local/share/ull-esp/camerawebserver/<variant> and are made only
when missing. A firmware that does not answer is reset and given three tries,
then recorded as not answering.
"""

import argparse, http.client, io, json, os, re, shutil, subprocess, threading, time, urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
ELF = REPO / "target/xtensa-esp32-none-elf/release/esp32-cam-stream"
CWS = Path.home() / ".local/share/ull-esp/camerawebserver"
SIZES = ["vga", "svga", "xga", "hd", "uxga"]
# esp32-camera `framesize_t` (driver/include/sensor.h).
CWS_SIZE = {"qvga": 6, "cif": 8, "vga": 10, "svga": 11, "xga": 12, "hd": 13, "sxga": 14, "uxga": 15, "qxga": 19}

try:
    from PIL import Image
except ImportError:
    Image = None


def get(host, path, port=80, timeout=15):
    with urllib.request.urlopen(f"http://{host}:{port}{path}", timeout=timeout) as r:
        return r.read()


def wait_up(host, path, reset, secs=60, tries=3):
    """Waits for `path` to answer, resetting the board between tries."""
    for _ in range(tries):
        end = time.time() + secs
        while time.time() < end:
            try:
                return get(host, path, timeout=5)
            except OSError:
                time.sleep(1)
        reset()
    return None


def stream(host, port, path, secs):
    """Reads an MJPEG stream for `secs`; returns rates and decode results."""
    # http.client undoes CameraWebServer's chunked transfer encoding.
    conn = http.client.HTTPConnection(host, port, timeout=15)
    conn.request("GET", path)
    body = conn.getresponse()
    buf, frames, bad, total, gap = b"", [], 0, 0, 0.0
    t0 = last = time.time()
    while time.time() < t0 + secs:
        try:
            d = body.read1(65536)
        except (TimeoutError, http.client.HTTPException):
            break
        if not d:
            break
        gap, last = max(gap, time.time() - last), time.time()
        total += len(d)
        buf += d
        while (m := re.search(rb"Content-Length: (\d+)\r\n(?:[^\r\n]*\r\n)*\r\n", buf)):
            n, start = int(m[1]), m.end()
            if len(buf) < start + n:
                break
            jpg, buf = buf[start:start + n], buf[start + n:]
            ok = jpg[:2] == b"\xff\xd8"
            if ok and Image:
                try:
                    Image.open(io.BytesIO(jpg)).load()
                except Exception:
                    ok = False
            bad += not ok
            frames.append(n)
    conn.close()
    dt = max(1e-9, time.time() - t0)
    return {
        "fps": round(len(frames) / dt, 2),
        "kB_s": round(total / 1000 / dt, 1),
        "avg_frame": int(sum(frames) / max(1, len(frames))),
        "frames": len(frames),
        "bad": bad,
        "max_gap_s": round(gap, 1),
    }


def viewers(host, n, secs):
    """`n` clients stream /stream at once; the rates of one row."""
    rows = [{"error": "no answer"}] * n
    def one(i):
        try:
            rows[i] = stream(host, 80, "/stream", secs)
        except (OSError, http.client.HTTPException) as e:
            rows[i] = {"error": type(e).__name__}
    threads = [threading.Thread(target=one, args=(i,)) for i in range(n)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    ok = [r for r in rows if r.get("frames")]
    return {"viewers": n, "failed": n - len(ok), "fps": "/".join(str(r["fps"]) for r in ok) or 0,
            "kB_s": round(sum(r["kB_s"] for r in ok), 1),
            "avg_frame": int(sum(r["avg_frame"] for r in ok) / max(1, len(ok))),
            "frames": sum(r["frames"] for r in ok), "bad": sum(r["bad"] for r in ok),
            "max_gap_s": max((r["max_gap_s"] for r in ok), default=0)}


def ours_stats(host):
    text = get(host, "/stats").decode()
    num = lambda key: int(re.search(rf"{key}: (\d+)", text)[1])
    rssi = re.search(r"rssi Some\((-?\d+)\)", text)
    return {k: num(k) for k in ("frames", "dropped", "overruns", "overflows", "truncated", "chunks", "isr_cycles")} | {
        "rssi": int(rssi[1]) if rssi else None, "t": time.time()}


def capture_rates(before, after):
    """Capture fps and the DMA handler's cost from two /stats readings."""
    dt = after["t"] - before["t"]
    cycles = after["isr_cycles"] - before["isr_cycles"]
    words = (after["chunks"] - before["chunks"]) * 1023
    return {"capture_fps": round((after["frames"] - before["frames"]) / dt, 1),
            "isr_cpu_pct": round(cycles / dt / 240e6 * 100, 1),
            "isr_cyc_per_byte": round(cycles / max(1, words), 1)}


def blast(host, kib):
    t = time.time()
    n = len(get(host, f"/blast?kib={kib}", timeout=300))
    return round(n / 1000 / (time.time() - t), 1)


def measure_ours(host, sizes, qualities, counts, secs, kib, reset):
    if wait_up(host, "/stats", reset) is None:
        return [{"fw": "ours", "error": "did not answer"}]
    rows = []
    for size in sizes:
        for q in qualities:
            get(host, f"/set?size={size}&q={q}")
            for n in counts:
                time.sleep(2)
                before = ours_stats(host)
                row = {"fw": "ours", "size": size, "q": q, **viewers(host, n, secs)}
                after = ours_stats(host)
                row.update(capture_rates(before, after))
                row.update({k: after[k] - before[k] for k in ("dropped", "overruns", "overflows", "truncated")})
                row["rssi"] = after["rssi"]
                rows.append(row)
                print(row, flush=True)
    if kib:
        get(host, "/set?size=svga&q=12")
        on = blast(host, kib)
        get(host, "/set?camera=off")
        off = blast(host, kib)
        get(host, "/set?camera=on")
        rows.append({"fw": "ours", "blast_kB_s_camera_on": on, "blast_kB_s_camera_off": off,
                     "rssi": ours_stats(host)["rssi"]})
        print(rows[-1], flush=True)
    return rows


def measure_cws(host, sizes, qualities, secs, variant, reset):
    fw = f"cws-{variant}"
    if wait_up(host, "/status", reset) is None:
        print(f"{fw} did not answer", flush=True)
        return [{"fw": fw, "error": "did not answer (no Wi-Fi or camera init failed)"}]
    rows = []
    for size in sizes:
        for q in qualities:
            get(host, f"/control?var=framesize&val={CWS_SIZE[size]}")
            get(host, f"/control?var=quality&val={q}")
            time.sleep(2)
            row = {"fw": fw, "size": size, "q": q, **stream(host, 81, "/stream", secs)}
            rows.append(row)
            print(row, flush=True)
    return rows


def run(*cmd, **kw):
    print("$", " ".join(map(str, cmd)), flush=True)
    subprocess.run(cmd, check=True, **kw)


def flash_ours(port):
    run("cargo", "build", "--release", cwd=HERE)
    run("espflash", "flash", "--chip", "esp32", "--port", port, "--non-interactive", ELF, cwd=HERE)


def build_cws(variant):
    out = CWS / variant
    if (out / "build/CameraWebServer.ino.merged.bin").exists():
        return out / "build/CameraWebServer.ino.merged.bin"
    cli = os.environ.get("ARDUINO_CLI", "arduino-cli")
    conf = ["--config-file", os.environ["ARDUINO_CONFIG"]] if "ARDUINO_CONFIG" in os.environ else []
    core = subprocess.run([cli, *conf, "config", "get", "directories.data"], check=True,
                          capture_output=True, text=True).stdout.strip()
    example = next(Path(core).glob("packages/esp32/hardware/esp32/*/libraries/ESP32/examples/Camera/CameraWebServer"))
    sketch = out / "CameraWebServer"
    shutil.rmtree(out, ignore_errors=True)
    shutil.copytree(example, sketch)
    env = dict(l.split("=", 1) for l in (Path.home() / ".config/ull-esp/device.env").read_text().splitlines()
               if "=" in l and not l.startswith("#"))
    board = sketch / "board_config.h"
    board.write_text(board.read_text().replace("\n#define CAMERA_MODEL_ESP_EYE", "\n//#define CAMERA_MODEL_ESP_EYE")
                     .replace("//#define CAMERA_MODEL_AI_THINKER", "#define CAMERA_MODEL_AI_THINKER"))
    ino = sketch / "CameraWebServer.ino"
    text = ino.read_text()
    for key in ("ssid", "password"):
        value = env["WIFI_SSID" if key == "ssid" else "WIFI_PASSWORD"].strip().strip('"')
        text = text.replace(f'const char *{key} = "**********";', f'const char *{key} = "{value}";')
    if variant == "drive1x":
        anchor = "  sensor_t *s = esp_camera_sensor_get();\n"
        assert anchor in text
        text = text.replace(anchor, anchor + "  s->set_reg(s, 0x302c, 0xc0, 0x00);  // OV3660 pad drive 1x\n")
    ino.write_text(text)
    ino.chmod(0o600)
    run(cli, *conf, "compile", "--fqbn", "esp32:esp32:esp32:PSRAM=enabled,PartitionScheme=huge_app,FlashMode=dio",
        "--output-dir", out / "build", sketch)
    return out / "build/CameraWebServer.ino.merged.bin"


def flash_cws(port, variant):
    run("espflash", "write-bin", "--chip", "esp32", "--port", port, "0x0", build_cws(variant))
    reset(port)


def reset(port):
    run("espflash", "reset", "--chip", "esp32", "--port", port)


def table(rows):
    out = ["| fw | size | q | viewers | failed | fps | KB/s | frame B | capture fps | dropped | overruns | ISR CPU % | ISR cyc/B | bad | max gap s | RSSI |",
           "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for r in rows:
        if "size" in r:
            out.append(f"| {r['fw']} | {r['size']} | {r['q']} | {r.get('viewers', 1)} | {r.get('failed', '')} | {r['fps']} | {r['kB_s']} | {r['avg_frame']} | "
                       f"{r.get('capture_fps', '')} | {r.get('dropped', '')} | {r.get('overruns', '')} | {r.get('isr_cpu_pct', '')} | {r.get('isr_cyc_per_byte', '')} | {r['bad']} | {r['max_gap_s']} | {r.get('rssi', '')} |")
    for r in rows:
        if "error" in r:
            out.append(f"\n{r['fw']}: {r['error']}")
        if "blast_kB_s_camera_on" in r:
            out.append(f"\nraw TCP (/blast): {r['blast_kB_s_camera_on']} KB/s camera on, "
                       f"{r['blast_kB_s_camera_off']} KB/s camera off, RSSI {r['rssi']} dBm")
    return "\n".join(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", default=os.environ.get("CAM", "192.168.100.22"))
    ap.add_argument("--port", default="/dev/ttyUSB0")
    ap.add_argument("--only", choices=["ours", "cws"])
    ap.add_argument("--sizes", default=",".join(SIZES))
    ap.add_argument("--qualities", default="10,12")
    ap.add_argument("--viewers", default="1", help="comma-separated counts of clients streaming at once")
    ap.add_argument("--secs", type=float, default=30)
    ap.add_argument("--blast-kib", type=int, default=1024)
    ap.add_argument("--cws", choices=["stock", "drive1x", "both"], default="both")
    a = ap.parse_args()
    sizes, qualities = a.sizes.split(","), [int(q) for q in a.qualities.split(",")]
    rows, again = [], lambda: reset(a.port)
    try:
        if a.only in (None, "ours"):
            if a.only is None:
                flash_ours(a.port)
            rows += measure_ours(a.host, sizes, qualities, [int(n) for n in a.viewers.split(",")], a.secs, a.blast_kib, again)
        if a.only in (None, "cws"):
            try:
                for variant in ["stock", "drive1x"] if a.cws == "both" else [a.cws]:
                    flash_cws(a.port, variant)
                    rows += measure_cws(a.host, sizes, qualities, a.secs, variant, again)
            finally:
                flash_ours(a.port)
    finally:
        save(rows)


def save(rows):
    results = HERE / "bench-results"
    results.mkdir(exist_ok=True)
    name = results / time.strftime("%Y%m%d-%H%M%S.json")
    name.write_text(json.dumps(rows, indent=1))
    print(table(rows))
    print(f"\nsaved {name}")


if __name__ == "__main__":
    main()
