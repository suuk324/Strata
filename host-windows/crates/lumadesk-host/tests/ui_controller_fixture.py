"""Exercise the v5 native player floating control overlay (overlay.html) in headless Chromium."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from threading import Thread

from playwright.sync_api import sync_playwright


def check(chrome):
    html = (Path(__file__).parent.parent / "src" / "overlay.html").read_bytes()
    posted = []
    player_state = {
        "active": True,
        "peer_name": "测试宿主",
        "route": "P2P-5G",
        "rtt_ms": 28,
        "fps": 120,
        "bitrate_kbps": 18000,
        "loss_pct": 0.0,
        "fec_recovered": 3,
        "codec": "HEVC",
        "width": 2560,
        "height": 1440,
        "hdr10": False,
        "yuv444": False,
        "host_muted": False,
        "displays": [],
        "windows": [],
    }

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            if self.path in ("/", "/index.html"):
                body, mime = html, "text/html; charset=utf-8"
            elif self.path.startswith("/api/player/state"):
                body = json.dumps(player_state, ensure_ascii=False).encode()
                mime = "application/json"
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length > 0 else b"{}"
            try:
                payload = json.loads(raw.decode("utf-8"))
            except Exception:
                payload = {}
            posted.append((self.path, payload))
            body = json.dumps({"ok": True}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(
                    executable_path=chrome,
                    headless=True,
                    args=["--disable-background-networking"],
                )
                page = browser.new_page(viewport={"width": 1280, "height": 720})
                errors = []
                page.on("pageerror", lambda err: errors.append(str(err)))
                page.add_init_script("""
                    window.overlayIpc = [];
                    window.ipc = { postMessage: payload => overlayIpc.push(String(payload)) };
                """)
                page.goto(f"http://127.0.0.1:{server.server_port}/")
                page.locator("#pillBar").wait_for()

                # Exercise scene presets popover
                page.locator("#btnSceneQuick").click()
                page.locator("#scGame").click()
                page.wait_for_timeout(150)
                assert any(p == "/api/player/scene" and body.get("preset") == "game_120hz" for p, body in posted), posted

                # Exercise privacy popover and HUD toggle
                page.locator("#btnPrivacy").click()
                page.locator("#pvBlack").click()
                page.wait_for_timeout(150)
                assert any(p == "/api/player/control" and body.get("type") == "privacy" and body.get("mode") == "black" for p, body in posted), posted
                page.locator("#btnHud").click()

                # Exercise drawer open + IPC signal
                page.locator("#btnDrawer").click()
                assert page.evaluate("document.getElementById('drawer').classList.contains('open')"), "expected drawer open"
                assert page.evaluate("overlayIpc.includes('overlay_touch')"), "expected overlay_touch IPC"

                assert not errors, f"unexpected overlay page errors: {errors}"
                browser.close()
                print("PASS isolated v5 overlay fixture")
        finally:
            server.shutdown()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--chrome", required=True)
    args = parser.parse_args()
    check(args.chrome)


if __name__ == "__main__":
    main()
