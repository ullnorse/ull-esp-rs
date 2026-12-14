#!/usr/bin/env python3
"""ESP32-CAM benchmark: this firmware against Espressif's CameraWebServer.

    ./bench.py                    flash both, measure both, restore this firmware
    ./bench.py --only ours        measure the running Rust firmware, no flashing
    ./bench.py --only cws         flash and measure CameraWebServer, then restore

For each frame size and JPEG quality it streams for --secs and reports
frames per second, KB/s and average frame size, decoding every frame (Pillow,
if installed). For this firmware it also reports capture fps, RSSI and raw TCP
(/blast) with the camera on and off. Results are printed as a Markdown table
and saved as JSON next to this script under bench-results/.

CameraWebServer is the arduino-esp32 example built for the AI-Thinker pins
with the Wi-Fi from ~/.config/ull-esp/device.env (ARDUINO_CLI and
ARDUINO_CONFIG point at an arduino-cli with the esp32 core). Its build lives
in ~/.local/share/ull-esp/camerawebserver; it is rebuilt only when missing.
"""

import argparse, io, json, os, re, shutil, socket, subprocess, sys, time, urllib.request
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


def wait_up(host, path, port=80, secs=60):
    end = time.time() + secs
    while time.time() < end:
        try:
            return get(host, path, port, timeout=5)
        except OSError:
            time.sleep(1)
    sys.exit(f"{host}:{port}{path} did not answer in {secs} s")


def stream(host, port, path, secs):
    """Reads an MJPEG stream for `secs`; returns rates and decode results."""
    s = socket.create_connection((host, port), timeout=15)
    s.sendall(f"GET {path} HTTP/1.1\r\nHost: cam\r\n\r\n".encode())
    buf, frames, bad, total, gap = b"", [], 0, 0, 0.0
    t0 = last = time.time()
    while time.time() < t0 + secs:
        try:
            d = s.recv(65536)
        except socket.timeout:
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
    s.close()
    dt = max(1e-9, time.time() - t0)
    return {
        "fps": round(len(frames) / dt, 2),
        "kB_s": round(total / 1000 / dt, 1),
        "avg_frame": int(sum(frames) / max(1, len(frames))),
        "frames": len(frames),
        "bad": bad,
        "max_gap_s": round(gap, 1),
    }


def ours_stats(host):
    text = get(host, "/stats").decode()
    num = lambda key: int(re.search(rf"{key}: (\d+)", text)[1])
    rssi = re.search(r"rssi Some\((-?\d+)\)", text)
    return {"frames": num("frames"), "overruns": num("overruns"), "overflows": num("overflows"),
            "truncated": num("truncated"), "rssi": int(rssi[1]) if rssi else None}


def blast(host, kib):
    t = time.time()
    n = len(get(host, f"/blast?kib={kib}", timeout=300))
    return round(n / 1000 / (time.time() - t), 1)


def measure_ours(host, sizes, qualities, secs, kib):
    wait_up(host, "/stats")
    rows = []
    for size in sizes:
        for q in qualities:
            get(host, f"/set?size={size}&q={q}")
            time.sleep(2)
            before, t = ours_stats(host), time.time()
            row = {"fw": "ours", "size": size, "q": q, **stream(host, 80, "/stream", secs)}
            after = ours_stats(host)
            row["capture_fps"] = round((after["frames"] - before["frames"]) / (time.time() - t), 1)
            row.update({k: after[k] for k in ("rssi", "overruns", "overflows", "truncated")})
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


def measure_cws(host, sizes, qualities, secs):
    wait_up(host, "/status")
    rows = []
    for size in sizes:
        for q in qualities:
            get(host, f"/control?var=framesize&val={CWS_SIZE[size]}")
            get(host, f"/control?var=quality&val={q}")
            time.sleep(2)
            row = {"fw": "cws", "size": size, "q": q, **stream(host, 81, "/stream", secs)}
            rows.append(row)
            print(row, flush=True)
    return rows


def run(*cmd, **kw):
    print("$", " ".join(map(str, cmd)), flush=True)
    subprocess.run(cmd, check=True, **kw)


def flash_ours(port):
    run("cargo", "build", "--release", cwd=HERE)
    run("espflash", "flash", "--chip", "esp32", "--port", port, "--non-interactive", ELF, cwd=HERE)


def build_cws():
    if (CWS / "build/CameraWebServer.ino.merged.bin").exists():
        return
    cli = os.environ.get("ARDUINO_CLI", "arduino-cli")
    conf = ["--config-file", os.environ["ARDUINO_CONFIG"]] if "ARDUINO_CONFIG" in os.environ else []
    core = subprocess.run([cli, *conf, "config", "get", "directories.data"], check=True,
                          capture_output=True, text=True).stdout.strip()
    example = next(Path(core).glob("packages/esp32/hardware/esp32/*/libraries/ESP32/examples/Camera/CameraWebServer"))
    sketch = CWS / "CameraWebServer"
    shutil.rmtree(CWS, ignore_errors=True)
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
    ino.write_text(text)
    ino.chmod(0o600)
    run(cli, *conf, "compile", "--fqbn", "esp32:esp32:esp32:PSRAM=enabled,PartitionScheme=huge_app,FlashMode=dio",
        "--output-dir", CWS / "build", sketch)


def flash_cws(port):
    build_cws()
    run("espflash", "write-bin", "--chip", "esp32", "--port", port, "0x0", CWS / "build/CameraWebServer.ino.merged.bin")
    run("espflash", "reset", "--chip", "esp32", "--port", port)


def table(rows):
    out = ["| fw | size | q | fps | KB/s | frame B | capture fps | bad | max gap s | RSSI |",
           "|---|---|---|---|---|---|---|---|---|---|"]
    for r in rows:
        if "size" in r:
            out.append(f"| {r['fw']} | {r['size']} | {r['q']} | {r['fps']} | {r['kB_s']} | {r['avg_frame']} | "
                       f"{r.get('capture_fps', '')} | {r['bad']} | {r['max_gap_s']} | {r.get('rssi', '')} |")
    for r in rows:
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
    ap.add_argument("--secs", type=float, default=30)
    ap.add_argument("--blast-kib", type=int, default=1024)
    a = ap.parse_args()
    sizes, qualities = a.sizes.split(","), [int(q) for q in a.qualities.split(",")]
    rows = []
    if a.only in (None, "ours"):
        if a.only is None:
            flash_ours(a.port)
        rows += measure_ours(a.host, sizes, qualities, a.secs, a.blast_kib)
    if a.only in (None, "cws"):
        flash_cws(a.port)
        try:
            rows += measure_cws(a.host, sizes, qualities, a.secs)
        finally:
            flash_ours(a.port)
    results = HERE / "bench-results"
    results.mkdir(exist_ok=True)
    name = results / time.strftime("%Y%m%d-%H%M%S.json")
    name.write_text(json.dumps(rows, indent=1))
    print(table(rows))
    print(f"\nsaved {name}")


if __name__ == "__main__":
    main()
