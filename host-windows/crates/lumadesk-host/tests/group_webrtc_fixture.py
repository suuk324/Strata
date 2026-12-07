"""Run an isolated, localhost GroupHub/Windows host/WebView2 WebRTC smoke test."""
from __future__ import annotations

import argparse
import base64
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
from time import monotonic, sleep
from urllib.request import ProxyHandler, build_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[4]
APP = "http://lumadesk.localhost/"
VIEWER = "https://strata-webrtc.localhost/"
WORKER = """
import { build } from 'esbuild';
import { Miniflare } from 'miniflare';
const {outputFiles:[file]} = await build({entryPoints:['src/index.ts'],format:'esm',bundle:true,write:false});
const runtime = new Miniflare({host:'127.0.0.1',port:Number(process.env.STRATA_HUB_PORT),
  modules:true,script:file.text,compatibilityDate:'2026-01-01',
  durableObjects:{GROUP_HUB:{className:'GroupHub',useSQLite:true},SIGNAL_ROOM:{className:'SignalRoom',useSQLite:true}}});
await runtime.ready;
"""


def free_port(kind=socket.SOCK_STREAM):
    with socket.socket(socket.AF_INET, kind) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def protect(data):
    class Blob(ctypes.Structure):
        _fields_ = [("size", wintypes.DWORD), ("pointer", ctypes.c_void_p)]

    source = ctypes.create_string_buffer(data)
    incoming = Blob(len(data), ctypes.addressof(source))
    outgoing = Blob()
    crypt = ctypes.windll.crypt32.CryptProtectData
    crypt.argtypes = [
        ctypes.POINTER(Blob), wintypes.LPCWSTR, ctypes.POINTER(Blob), ctypes.c_void_p,
        ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(Blob),
    ]
    if not crypt(ctypes.byref(incoming), None, None, None, None, 1, ctypes.byref(outgoing)):
        raise ctypes.WinError()
    try:
        return base64.b64encode(ctypes.string_at(outgoing.pointer, outgoing.size)).decode()
    finally:
        free = ctypes.windll.kernel32.LocalFree
        free.argtypes = [ctypes.c_void_p]
        free.restype = ctypes.c_void_p
        free(outgoing.pointer)


def profile(base, label, worker, code):
    root = base / label
    (root / "appdata" / "Strata").mkdir(parents=True)
    for segment in ("local", "temp"):
        (root / segment).mkdir()
    fields = {
        "host_id": str(uuid4()),
        "host_name": label,
        "pin": "420169",
        "paired_devices": [],
        "device_group": {"secret_dpapi": protect(code.encode()), "worker": worker, "allow_direct": True},
        "settings": {"media_port": free_port(socket.SOCK_DGRAM), "upnp_enabled": False,
                     "turn_mode": "off", "signaling_mode": "direct_only", "stun_servers": [],
                     "audio_enabled": True, "allow_input_control": False, "allow_remote_control": True,
                     "allow_clipboard": False, "max_fps": 25},
    }
    (root / "appdata" / "Strata" / "host_config.json").write_text(json.dumps(fields), encoding="utf-8")
    env = dict(os.environ, APPDATA=str(root / "appdata"), LOCALAPPDATA=str(root / "local"),
               TEMP=str(root / "temp"), TMP=str(root / "temp"),
               WEBVIEW2_USER_DATA_FOLDER=str(root / "webview"))
    return env


@contextmanager
def process(args, env, log_file, cwd=None):
    with log_file.open("wb") as log:
        child = subprocess.Popen(args, env=env, cwd=cwd, stdout=log, stderr=subprocess.STDOUT,
                                 creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=8)


def wait(http, url, predicate, child):
    end = monotonic() + 25
    while monotonic() < end and child.poll() is None:
        try:
            with http.open(url, timeout=0.5) as response:
                if predicate(response.read()):
                    return
        except OSError:
            pass
        sleep(0.15)
    raise RuntimeError(f"Wait failed for {url}, process exit status {child.poll()}")


def run(exe, report):
    http = build_opener(ProxyHandler({}))
    port = free_port()
    worker = f"http://127.0.0.1:{port}"
    cdp = free_port()
    debugging = f"http://127.0.0.1:{cdp}"
    code = "STRATA-GRP-" + secrets.token_urlsafe(32)
    host = profile(report, "Group Test Host", worker, code)
    viewer = profile(report, "Group Test Viewer", worker, code)
    viewer["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
        f"--remote-debugging-address=127.0.0.1 --remote-debugging-port={cdp}"
    )
    node = dict(os.environ, STRATA_HUB_PORT=str(port))
    with process(["node", "--input-type=module", "-e", WORKER], node, report / "worker.log", ROOT / "workers/signal-worker") as hub:
        wait(http, worker, lambda raw: b"Ready" in raw, hub)
        with process([str(exe), "--headless"], host, report / "host.log"),              process([str(exe)], viewer, report / "viewer.log") as app:
            wait(http, debugging + "/json/list", lambda raw: APP in raw.decode(), app)
            with sync_playwright() as playwright:
                browser = playwright.chromium.connect_over_cdp(debugging, timeout=5000)
                context = browser.contexts[0]
                main = next(page for page in context.pages if page.url.startswith(APP))
                button = main.get_by_role("button", name="WebRTC 极速连接")
                expect(button).to_be_enabled(timeout=20000)
                button.click()
                end = monotonic() + 12
                page = None
                while page is None and monotonic() < end:
                    page = next((tab for ctx in browser.contexts for tab in ctx.pages if tab.url.startswith(VIEWER)), None)
                    main.wait_for_timeout(200)
                assert page is not None, "Independent WebRTC native window did not open"
                assert page.evaluate("isSecureContext && typeof RTCPeerConnection === 'function'")
                expect(page.locator("#keyframe")).to_be_enabled(timeout=24000)
                end = monotonic() + 15
                rtc = None
                while rtc is None and monotonic() < end:
                    rtc = page.evaluate(r"""async () => {
                        if (document.querySelector('video').videoWidth <= 0) return null;
                        const stats = await pc.getStats();
                        const video = [...stats.values()].find(r => r.type === 'inbound-rtp' &&
                            r.kind === 'video' && r.framesDecoded > 0);
                        if (!video) return null;
                        return {codec:stats.get(video.codecId)?.mimeType,
                            audio:pc.getReceivers().some(receiver => receiver.track.kind === 'audio') &&
                                /opus\/48000\/2/i.test(pc.remoteDescription.sdp),
                            h264:/H264\/90000/i.test(pc.remoteDescription.sdp)};
                    }""")
                    if rtc is None:
                        page.wait_for_timeout(100)
                assert rtc is not None, "WebView2 did not decode an inbound video frame"
                assert rtc["codec"] in (None, "video/H264") and rtc["h264"] and rtc["audio"], rtc
                expect(page.locator("#status")).to_contain_text("P2P ", timeout=5000)
                page.locator("#keyframe").click()
                expect(page.locator("#sources option")).not_to_have_count(1, timeout=5000)
                page.evaluate("async () => { restarting = true; await offer(true); }")
                page.wait_for_function("() => !restarting && ['connected','completed'].includes(pc.iceConnectionState)", timeout=10000)
                print("PASS native WebView2 secure origin, authenticated DTLS/SCTP, H.264 media, Opus track, ICE restart and control")
                page.locator("#disconnect").click()
                expect(page.locator("#status")).to_have_text("连接已断开")
                assert not main.evaluate("document.getElementById('group-sync-code').value")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--exe", type=Path, default=ROOT / "host-windows/target/debug/lumadesk-host.exe")
    cli.add_argument("--report", type=Path, default=None)
    args = cli.parse_args()
    report = args.report or Path(tempfile.mkdtemp(prefix="strata-group-webrtc-"))
    report.mkdir(parents=True, exist_ok=True)
    print(f"WebRTC test logs: {report}", flush=True)
    run(args.exe.resolve(), report)
