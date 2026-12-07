"""Exercise the controller view with locally encoded test video and a simulated host state."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import struct
import subprocess
from threading import Thread
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import sync_playwright


def check(chrome, ffmpeg):
    html = (Path(__file__).parent.parent / "src" / "controller.html").read_bytes()
    def encode(color, size):
        return subprocess.check_output([
            ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            f"color=c={color}:s={size}:r=30", "-frames:v", "1", "-c:v",
            "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-f", "h264", "pipe:1",
        ])

    landscape = encode("green", "320x180")
    portrait = encode("blue", "180x320")
    state = dict(phase="idle", message="测试连接", host="", input=False, rtt_ms=None, generation=0)
    devices = [dict(name="已配对测试电脑", fingerprint="1122334455667788")]
    show_frame = True
    visible_status = None

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            nonlocal show_frame
            route = urlsplit(self.path)
            if route.path == "/":
                body, mime = html, "text/html; charset=utf-8"
            elif route.path == "/status":
                body = json.dumps(dict(status=visible_status or state, devices=devices), ensure_ascii=False).encode()
                mime = "application/json"
            elif route.path == "/frames":
                body = struct.pack("<Q", state["generation"])
                if show_frame and parse_qs(route.query).get("generation") == [str(state["generation"])]:
                    show_frame = False
                    sample = portrait if state["generation"] == 3 else landscape
                    body += struct.pack("<BQI", 1, 1000, len(sample)) + sample
                mime = "application/octet-stream"
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(
                    executable_path=chrome, headless=True, args=["--disable-background-networking"]
                )
                page = browser.new_page()
                page.add_init_script("""
                    window.controllerMessages = [];
                    window.ipc = {postMessage: payload => controllerMessages.push(JSON.parse(payload))};
                """)
                page.goto(f"http://127.0.0.1:{server.server_port}")
                page.get_by_label("电脑地址").fill("127.0.0.1:47990")
                page.get_by_label("设备指纹").fill("1122334455667788")
                page.get_by_label("验证码").fill("123456")
                page.get_by_role("button", name="配对并连接").click()
                assert page.evaluate("controllerMessages[0].action") == "connect"
                assert page.get_by_label("验证码").input_value() == ""

                state.update(phase="streaming", input=True, generation=1, host="隔离宿主", rtt_ms=30)
                page.locator("canvas.ready").wait_for()
                pixel = page.evaluate("Array.from(document.getElementById('video').getContext('2d').getImageData(10,10,1,1).data)")
                assert pixel[1] > 80 and pixel[1] > pixel[0] * 2, pixel
                page.locator("#video").click()
                page.keyboard.down("Control")
                page.locator("#text").focus()
                page.wait_for_function("""controllerMessages.some(message => message.events?.some(
                    event => event.KeyEvent?.vk === 162 && event.KeyEvent.down === false))""")
                assert page.evaluate("""controllerMessages.some(message => message.events?.some(
                    event => event.MouseButton?.down === true))""")
                state.update(input=False)
                page.get_by_text("仅观看 · 30 ms").wait_for()
                assert page.locator("#text").is_disabled()
                page.get_by_role("button", name="本地标注").click()
                annotation = page.locator("#annotation")
                stage = annotation.bounding_box()
                assert stage is not None
                x, y = stage["x"] + stage["width"] / 2, stage["y"] + stage["height"] / 2
                before = page.evaluate("controllerMessages.length")
                page.mouse.move(x, y)
                page.mouse.down()
                page.mouse.move(x + 24, y, steps=4)
                page.mouse.up()
                assert annotation.evaluate("(canvas, point) => canvas.getContext('2d').getImageData(point.x, point.y, 1, 1).data[3]",
                                           {"x": int(stage["width"]/2 + 12), "y": int(stage["height"]/2)}) > 0
                assert page.evaluate("controllerMessages.length") == before
                page.get_by_role("button", name="清除标注").click()
                assert annotation.evaluate("(canvas, point) => canvas.getContext('2d').getImageData(point.x, point.y, 1, 1).data[3]",
                                           {"x": int(stage["width"]/2 + 12), "y": int(stage["height"]/2)}) == 0
                state.update(phase="recovering", generation=2, input=False, message="正在重新连接")
                page.get_by_role("status").get_by_text("正在重新连接", exact=False).wait_for()
                page.locator("#video").wait_for(state="hidden")
                assert page.locator("#text").is_disabled()
                assert page.get_by_role("button", name="断开", exact=True).is_enabled()
                state.update(phase="streaming", input=True, message="已重新连接")
                show_frame = True
                page.locator("canvas.ready").wait_for()
                page.locator("#video").click()
                assert page.evaluate("""controllerMessages.some(message => message.action === "input"
                    && message.generation === 2 && message.events.some(event => event.MouseButton?.down))""")
                visible_status = state.copy()
                state.update(phase="waiting", generation=3, message="正在同步共享画面")
                show_frame = True
                assert page.evaluate("""async () => {
                    const bytes = await (await fetch('/frames?generation=2')).arrayBuffer();
                    return bytes.byteLength;
                }""") == 8
                assert show_frame, "a stale frame request must leave the new keyframe queued"
                show_frame = False
                visible_status = None
                page.get_by_role("status").get_by_text("正在同步共享画面", exact=False).wait_for()
                page.locator("#video").wait_for(state="hidden")
                assert page.locator("#text").is_disabled()
                show_frame = True
                state.update(phase="streaming", message="已连接")
                page.wait_for_function("""(() => {
                    const canvas = document.getElementById('video');
                    return canvas.classList.contains('ready') && canvas.width === 180 && canvas.height === 320;
                })()""")
                page.get_by_role("button", name="断开", exact=True).click()
                assert page.evaluate("controllerMessages.at(-1).action") == "disconnect"
                state.update(phase="idle", message="电脑已确认结束远控", input=False)
                page.get_by_role("status").get_by_text("电脑已确认结束远控", exact=False).wait_for()
                assert not page.locator("#video").is_visible()
                relay = page.get_by_role("checkbox", name="直连失败时使用电脑已有中继")
                assert not relay.is_checked()
                saved_device = page.get_by_role("button", name="已配对测试电脑", exact=True)
                saved_device.click()
                assert page.evaluate("controllerMessages.at(-1).action") == "reconnect"
                assert not page.evaluate("controllerMessages.at(-1).use_relay")
                relay.check()
                saved_device.click()
                assert page.evaluate("controllerMessages.at(-1).use_relay")
                browser.close()
        finally:
            server.shutdown()
            worker.join()
    print("PASS controller pairing, H.264 and stale frame requests, input and key release, local markup, recovery, disconnect, opt-in relay")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--chrome", required=True)
    parser.add_argument("--ffmpeg", default="ffmpeg")
    options = parser.parse_args()
    check(options.chrome, options.ffmpeg)
