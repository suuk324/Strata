"""Run the real host page against scripted responses on an ephemeral loopback port."""

import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Lock
from urllib.parse import urlsplit


ROOT = Path(__file__).resolve().parent.parent
PAGE = (ROOT / "src" / "ui.html").read_bytes()
ICON = (ROOT / "assets" / "strata_64.png").read_bytes()
LOCK = Lock()
DEFAULT_SETTINGS = {
    "theme": "light", "minimize_to_tray": True, "quality_preset": "balanced",
    "default_codec": "hevc", "max_fps": 60, "allow_remote_control": True,
    "allow_input_control": True, "audio_enabled": True, "privacy_mode": "off",
    "file_save_dir": "Fixture", "media_port": 47990,
}
state = {}

RUNNER = r"""
const results = document.getElementById('fixture-results');
async function expectWhen(predicate, reason, timeout = 9500) {
  const deadline = performance.now() + timeout;
  while (!await predicate()) {
    if (performance.now() >= deadline) throw new Error(reason);
    await new Promise(resolve => setTimeout(resolve, 25));
  }
}
function displayedToast() { return document.getElementById('toast').textContent; }
async function fixtureObservation() { return (await fetch('/fixture/observed')).json(); }
async function changeFixture(scenario) {
  const response = await fetch('/fixture/scenario', { method: 'POST', body: JSON.stringify(scenario) });
  if (!response.ok) throw new Error('fixture state rejected');
  await refreshAll(false);
  document.getElementById('toast').textContent = '';
}
const suites = {
  disconnect: async () => {
    const button = document.getElementById('heroDiscBtn');
    for (const [method, expected, connected] of [
      ['confirmed', '已断开当前远程连接', false],
      ['refused', '无法请求宿主断开，请重试', true],
      ['accepted', '宿主未确认已断开，请重试', true],
      ['host_timeout', '等待宿主确认断开超时，请核对连接状态后重试', true],
      ['client_timeout', '等待宿主确认断开超时，请核对连接状态后重试', true],
    ]) {
      await changeFixture({ connected: true, disconnect: method });
      if (button.style.display === 'none') throw new Error('disconnect button not visible');
      button.click();
      if (displayedToast() === '已断开当前远程连接') throw new Error('reported success before ack');
      await expectWhen(() => !button.disabled, 'disconnect button did not reset');
      await expectWhen(() => (button.style.display !== 'none') === connected, 'incorrect connection badge');
      if (displayedToast() !== expected) throw new Error(method + ': ' + displayedToast());
      results.textContent += 'PASS disconnect ' + method + '\n';
    }
  },
  wan: async () => {
    for (const [name, health, expected, detail] of [
      ['address_only', {has_global_ipv6: true}, '外网未验证', '公网 IPv6 地址'],
      ['no_address', {}, '外网未验证', '尚未发现'],
      ['relay_online', {turn_relay_active: true}, '外网未验证', '在线的自定义中继'],
      ['mesh_online', {mesh_ips: ['100.64.0.2']}, '外网未验证', '虚拟组网地址'],
      ['stun_mapped', {signaling_online: true, stun_public_addr: '192.0.2.1:47990'}, '外网未验证', 'STUN 映射地址'],
      ['trial_success', {wan_verification: 'verified'}, '外网已验证', '试连成功'],
      ['trial_failure', {has_global_ipv6: true, wan_verification: 'failed'}, '外网试连失败', '未成功'],
    ]) {
      await changeFixture({ health });
      const title = document.getElementById('wanReadyTitle').textContent;
      const description = document.getElementById('wanReadyDesc').textContent;
      const badge = document.getElementById('pillIpv6');
      const verified = health.wan_verification === 'verified';
      if (title !== expected || badge.textContent !== expected || !description.includes(detail) ||
          badge.classList.contains('ok') !== verified) {
        throw new Error(name + ': ' + title + ' / ' + description);
      }
      results.textContent += 'PASS wan ' + name + '\n';
    }
  },
  settings: async () => {
    const tray = document.getElementById('sTray');
    const fps = document.getElementById('sMaxFps');
    for (const [name, result, expected] of [
      ['persisted', 'ok', false],
      ['refused', 'refused', true],
      ['success_without_write', 'unchanged', true],
      ['readback_unavailable', 'unreadable', true],
      ['write_without_confirmation', 'write_then_error', false],
    ]) {
      await changeFixture({ saves: [result] });
      tray.click();
      await expectWhen(() => !settingsSaving, 'settings request did not settle');
      const expectedToast = result === 'ok' ? '设置已保存'
        : result === 'unreadable' ? '无法确认保存结果，暂用上次确认的设置'
        : result === 'write_then_error' ? '保存请求未确认，已同步宿主设置'
        : '设置未保存，已恢复宿主设置';
      if (tray.checked !== expected || displayedToast() !== expectedToast) {
        throw new Error(name + ': ' + tray.checked + ' / ' + displayedToast());
      }
      results.textContent += 'PASS settings ' + name + '\n';
    }

    await changeFixture({ saves: ['refused'] });
    fps.focus();
    fps.value = '120';
    fps.dispatchEvent(new Event('change', { bubbles: true }));
    await expectWhen(() => !settingsSaving, 'select did not settle');
    if (fps.value !== '60') throw new Error('focused select did not restore the host value');
    results.textContent += 'PASS settings focused_select_rollback\n';

    await changeFixture({ saves: ['slow', 'slow'] });
    await fetch('/fixture/hold-status', { method: 'POST' });
    const stalePoll = refreshAll(false);
    await expectWhen(async () => (await fixtureObservation()).statusHeld, 'stale status did not start');
    tray.click();
    await expectWhen(async () => (await fixtureObservation()).received === 1, 'first write not queued');
    tray.click();
    fps.value = '120';
    fps.dispatchEvent(new Event('change', { bubbles: true }));
    const interim = refreshAll(false);
    await expectWhen(async () => (await fixtureObservation()).received === 2, 'latest edit was not submitted');
    await interim;
    if (!tray.checked || fps.value !== '120') throw new Error('older write or poll replaced a pending edit');
    await expectWhen(() => !settingsSaving, 'queued settings did not settle');
    await stalePoll;
    const final = await fixtureObservation();
    if (final.maxActive !== 1 || final.settings.minimize_to_tray !== true || final.settings.max_fps !== 120 ||
        !tray.checked || fps.value !== '120' || displayedToast() !== '设置已保存') {
      throw new Error('rapid switch or stale status did not converge: ' + JSON.stringify(final));
    }
    results.textContent += 'PASS settings quick_changes_and_out_of_order_status\n';
  },
};
(async () => {
  try {
    await expectWhen(() => typeof snapshot !== 'undefined' && snapshot, 'initial host status unavailable');
    for (const name of (new URLSearchParams(location.search).get('stage') || 'disconnect').split(',')) {
      await suites[name]();
    }
    results.textContent += 'DONE';
  } catch (error) {
    results.textContent += 'FAIL ' + error.message;
  }
})();
"""


class FixtureHandler(BaseHTTPRequestHandler):
    def reply(self, status, content_type, payload):
        try:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(payload)
        except (ConnectionAbortedError, ConnectionResetError, BrokenPipeError):
            pass  # A browser timeout may close the request before the fixture replies.

    def json(self, status, payload):
        self.reply(status, "application/json", json.dumps(payload).encode("utf-8"))

    def do_GET(self):
        url = urlsplit(self.path)
        if url.path == "/":
            results = b'<pre id="fixture-results" style="position:fixed;z-index:9999;left:0;bottom:0;max-width:100%;background:white;color:black"></pre>'
            payload = PAGE.replace(b"</body>", results + b"<script>" + RUNNER.encode() + b"</script></body>")
            self.reply(200, "text/html; charset=utf-8", payload)
        elif url.path in ("/api/brand-icon.png", "/api/thumbnail.jpg"):
            self.reply(200, "image/png", ICON)
        elif url.path == "/api/status":
            with LOCK:
                host = dict(state)
                delay = state.pop("holdStatus", False)
                if delay:
                    state["statusHeld"] = True
            if delay:
                time.sleep(1.1)
            health = {"bonjour_active": True, "firewall_rule_ok": True, **host.get("health", {})}
            telemetry = {"connected": host.get("connected", False), "client_name": "Fixture",
                         "fps": 60, "bitrate_mbps": 10, "rtt_ms": 1, "encode_ms": 2}
            self.json(200, {
                "device_code": "123456789", "host_name": "Strata 隔离验收", "gpu_name": "Fixture",
                "pin": "345678", "qr_svg": "", "displays": [], "paired_devices": [],
                "settings": {**DEFAULT_SETTINGS, **host.get("settings", {})},
                "network_health": health, "telemetry": telemetry,
            })
        elif url.path == "/api/settings":
            with LOCK:
                settings = {**DEFAULT_SETTINGS, **state.get("settings", {})}
                available = not state.get("settingsUnreadable", False)
            if available:
                self.json(200, settings)
            else:
                self.json(503, {"ok": False})
        elif url.path == "/fixture/observed":
            with LOCK:
                values = {key: state.get(key, default) for key, default in (
                    ("statusHeld", False), ("received", 0), ("maxActive", 0), ("settings", {}),
                )}
            self.json(200, values)
        else:
            self.json(404, {"ok": False})

    def do_POST(self):
        data = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.path == "/fixture/scenario":
            with LOCK:
                state.clear()
                state.update(json.loads(data))
            self.json(200, {"ok": True})
        elif self.path == "/fixture/hold-status":
            with LOCK:
                state["holdStatus"] = True
            self.json(200, {"ok": True})
        elif self.path == "/api/settings":
            patch = json.loads(data)
            with LOCK:
                scenario = state["saves"].pop(0)
                state["received"] = state.get("received", 0) + 1
                state["active"] = state.get("active", 0) + 1
                state["maxActive"] = max(state.get("maxActive", 0), state["active"])
            if scenario == "slow":
                time.sleep(0.25)
            with LOCK:
                if scenario in ("ok", "slow", "write_then_error"):
                    state["settings"] = {**state.get("settings", {}), **patch}
                if scenario == "unreadable":
                    state["settingsUnreadable"] = True
                state["active"] -= 1
            if scenario in ("refused", "write_then_error"):
                self.json(500, {"ok": False})
            else:
                self.json(200, {"ok": True})
        elif self.path == "/api/disconnect":
            with LOCK:
                scenario = state.get("disconnect")
                if scenario == "confirmed":
                    state["connected"] = False
            if scenario == "confirmed":
                self.json(200, {"ok": True, "disconnected": True})
            elif scenario == "accepted":
                self.json(200, {"ok": True})
            elif scenario in ("host_timeout", "client_timeout"):
                if scenario == "client_timeout":
                    time.sleep(7)
                self.json(504, {"ok": False, "message": "等待宿主确认断开超时，请核对连接状态后重试"})
            else:
                self.json(503, {"ok": False, "message": "无法请求宿主断开，请重试"})
        else:
            self.json(404, {"ok": False})

    def log_message(self, *_):
        pass


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as fixture:
        print(f"http://127.0.0.1:{fixture.server_port}/", flush=True)
        try:
            fixture.serve_forever()
        except KeyboardInterrupt:
            pass
