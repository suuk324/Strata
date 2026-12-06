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
    "file_save_dir": "Fixture", "media_port": 47990, "turn_mode": "off",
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
  route: async () => {
    for (const [name, connected, transport, route] of [
      ['direct_with_relay_available', true, 'direct', '会话线路：直连'],
      ['relay_in_use', true, 'relay', '会话线路：TURN 中继'],
      ['missing_transport', true, null, '会话线路：线路未识别'],
      ['disconnected', false, 'relay', ''],
    ]) {
      await changeFixture({ connected, transport, health: { turn_relay_active: true } });
      const strip = document.getElementById('heroLiveStrip');
      const label = document.getElementById('heroLiveRoute').textContent;
      if (label !== route || strip.classList.contains('show') !== connected ||
          document.getElementById('pillIpv6').textContent !== '外网未验证') {
        throw new Error(name + ': ' + label);
      }
      results.textContent += 'PASS route ' + name + '\n';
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
  selftest: async () => {
    const button = document.getElementById('btnNetSelfTest');
    const box = document.getElementById('netSelfTestBox');
    const report = {ok: true, lan_ipv4s: [], media_port: 47990};
    for (const [name, status, body, expected, hasReport] of [
      ['stun_only', 200, {...report, stun_public_addr: '192.0.2.10:47990', stun_reply_count: 2,
        nat_type: 'ConeDirect', turn_mode: 'off'}, '外网未验证', true],
      ['relay_only', 200, {...report, turn_mode: 'custom', turn_active: true,
        turn_relayed_addr: '192.0.2.20:5000'}, '外网未验证', true],
      ['no_reply', 200, {...report, stun_reply_count: 0, turn_mode: 'off'}, '外网未验证', true],
      ['reported_failure', 200, {ok: false, error: '本机探测未完成'}, '本机探测未完成', false],
      ['host_offline', 503, {ok: false, error: '宿主网络未就绪'}, '宿主网络未就绪', false],
      ['invalid_report', 200, {stun_public_addr: '192.0.2.10:47990'}, '宿主未返回有效自检结果', false],
      ['ok_without_report', 200, {ok: true}, '宿主未返回有效自检结果', false],
    ]) {
      await changeFixture({ selfTest: {status, body} });
      button.click();
      await expectWhen(() => !button.disabled, 'network self-test button did not reset');
      if (!box.textContent.includes(expected) ||
          box.textContent.includes('物理局域网网卡') !== hasReport ||
          box.textContent.includes('外网直连极佳') ||
          (hasReport && (!box.textContent.includes('试连') || box.style.background === 'var(--green-soft)')) ||
          (!hasReport && !box.textContent.includes('自检未完成'))) {
        throw new Error(name + ': ' + box.textContent);
      }
      results.textContent += 'PASS selftest ' + name + '\n';
    }
  },
  revoke: async () => {
    const target = {client_id: 'test-phone', client_name: 'Test iPhone'};
    const other = {client_id: 'other-phone', client_name: 'Other iPad'};
    const button = () => document.querySelector('#pairedGrid [data-revoke-device="test-phone"]');
    for (const [mode, expected, stillListed] of [
      ['save_failure', '未能保存设备撤销，请重试', true],
      ['unconfirmed', '宿主未确认撤销，请刷新设备列表核对', true],
      ['timeout', '等待宿主确认撤销超时，请刷新设备列表核对', true],
      ['confirmed', '已移除设备授权', false],
    ]) {
      await changeFixture({connected: true, paired_devices: [target, other], revoke: mode});
      button().click();
      if (!button().disabled || displayedToast() === '已移除设备授权') {
        throw new Error(mode + ': removal changed before host confirmation');
      }
      button().click();
      await expectWhen(() => !button() || !button().disabled, 'removal request did not settle');
      const observed = await fixtureObservation();
      if (Boolean(button()) !== stillListed || displayedToast() !== expected ||
          !document.querySelector('#pairedGrid [data-revoke-device="other-phone"]') ||
          observed.revokeRequests !== 1 ||
          (document.getElementById('heroDiscBtn').style.display !== 'none') !== stillListed) {
        throw new Error(mode + ': ' + displayedToast());
      }
      results.textContent += 'PASS revoke ' + mode + '\n';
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
  turn: async () => {
    openNetworkTurnSettings();
    const field = id => document.getElementById(id);
    const enter = (id, value) => {
      const input = field(id);
      input.focus();
      input.value = value;
      input.dispatchEvent(new Event('input', { bubbles: true }));
      if (id === 'sTurnMode') input.dispatchEvent(new Event('change', { bubbles: true }));
    };

    await changeFixture({ turnSaves: ['refused', 'ok'] });
    enter('sTurnMode', 'custom');
    enter('sTurnUrl', 'turn:relay.example:3478');
    await refreshAll(false);
    if (field('sTurnMode').value !== 'custom' || field('turnCustomFields').style.display === 'none') {
      throw new Error('a status refresh hid the selected relay form while typing');
    }
    enter('sTurnUser', 'fixture-user');
    enter('sTurnPass', 'fixture-password');
    await refreshAll(false);
    if (field('sTurnUrl').value !== 'turn:relay.example:3478' || field('sTurnUser').value !== 'fixture-user') {
      throw new Error('a status refresh replaced fields that had lost focus');
    }
    results.textContent += 'PASS turn custom_draft_across_status_refresh\n';

    await saveTurnConfig();
    if (displayedToast() !== '模拟中继保存失败' || field('sTurnPass').value !== 'fixture-password') {
      throw new Error('failed save did not preserve the draft');
    }
    await saveTurnConfig();
    await refreshAll(false);
    const custom = (await fixtureObservation()).settings;
    if (custom.turn_mode !== 'custom' || custom.turn_server_url !== 'turn:relay.example:3478' ||
        custom.turn_username !== 'fixture-user' || !custom.turn_credential_dpapi_b64 ||
        field('sTurnPass').value || field('turnCustomFields').style.display === 'none') {
      throw new Error('custom relay save or displayed data disagrees with the host');
    }
    results.textContent += 'PASS turn failed_save_and_retry\n';

    await changeFixture({ turnSaves: ['slow', 'ok'] });
    enter('sTurnMode', 'cloudflare');
    enter('sCfKeyId', 'fixture-key');
    enter('sCfApiToken', 'fixture-token');
    const firstSave = saveTurnConfig();
    await expectWhen(async () => (await fixtureObservation()).received === 1, 'relay save did not start');
    enter('sCfKeyId', 'new-fixture-key');
    enter('sCfApiToken', 'new-fixture-token');
    await firstSave;
    await refreshAll(false);
    if (field('turnCfFields').style.display === 'none' || field('sCfKeyId').value !== 'new-fixture-key' ||
        field('sCfApiToken').value !== 'new-fixture-token') {
      throw new Error('an older save response replaced the new Cloudflare draft');
    }
    await saveTurnConfig();
    await refreshAll(false);
    const cloudflare = (await fixtureObservation()).settings;
    if (cloudflare.turn_mode !== 'cloudflare' || cloudflare.cf_turn_key_id !== 'new-fixture-key' ||
        !cloudflare.cf_turn_api_token_dpapi_b64 || field('sCfApiToken').value) {
      throw new Error('Cloudflare relay save did not preserve the latest inputs');
    }
    results.textContent += 'PASS turn cloudflare_draft_during_save\n';

    await changeFixture({
      settings: { turn_mode: 'cloudflare', cf_turn_key_id: 'saved-key', cf_turn_api_token_dpapi_b64: 'fixture-secret-present' },
      health: { turn_relay_active: true, turn_relay_addr: '192.0.2.1:49000' },
      turnSaves: ['refused', 'slow', 'ok'],
    });
    enter('sTurnMode', 'off');
    await expectWhen(() => !field('btnTurnSave').disabled, 'automatic disable did not settle');
    if (field('sTurnMode').value !== 'cloudflare' || displayedToast() !== '模拟中继保存失败') {
      throw new Error('a failed disable did not restore the confirmed mode');
    }
    results.textContent += 'PASS turn disable_failure_restores_mode\n';

    enter('sCfKeyId', 'updated-saved-key');
    const pendingSave = saveTurnConfig();
    await expectWhen(async () => (await fixtureObservation()).received === 2, 'existing relay save did not start');
    enter('sTurnMode', 'off');
    await pendingSave;
    await expectWhen(() => !field('btnTurnSave').disabled, 'queued relay disable did not settle');
    await refreshAll(false);
    const disabled = await fixtureObservation();
    if (disabled.settings.turn_mode !== 'off' || disabled.settings.cf_turn_key_id !== 'updated-saved-key' ||
        !disabled.settings.cf_turn_api_token_dpapi_b64 || disabled.turnPatchKeys.join() !== 'turn_mode' ||
        field('sTurnMode').value !== 'off' || field('turnStatusTag').textContent !== '已关闭（仅直连）') {
      throw new Error('closing relay did not persist or retained a stale active badge');
    }
    results.textContent += 'PASS turn disable_applies_automatically_after_pending_save\n';
  },
  turn_reconcile: async () => {
    const field = id => document.getElementById(id);
    const enter = (id, value) => {
      field(id).value = value;
      field(id).dispatchEvent(new Event('input', { bubbles: true }));
    };
    const settle = () => expectWhen(() => !field('btnTurnSave').disabled, 'relay save did not settle');
    const saved = {turn_mode: 'custom', turn_server_url: 'turn:relay.example:3478'};
    for (const [scenario, expectedMode, expectedToast] of [
      ['write_then_error', 'off', '中继保存请求未确认，已同步宿主设置'],
      ['unchanged', 'custom', '中继配置未保存，已同步宿主设置'],
      ['unreadable', 'custom', '无法确认中继保存结果，暂用上次确认的设置'],
    ]) {
      await changeFixture({settings: saved, turnSaves: [scenario]});
      enter('sTurnMode', 'off');
      await settle();
      if (field('sTurnMode').value !== expectedMode || displayedToast() !== expectedToast) {
        throw new Error(scenario + ': ' + field('sTurnMode').value + ' / ' + displayedToast());
      }
      results.textContent += 'PASS turn_reconcile ' + scenario + '\n';
    }

    await changeFixture({settings: saved, turnSaves: ['write_then_error'], holdSettingsReadback: true});
    enter('sTurnMode', 'off');
    await expectWhen(async () => (await fixtureObservation()).settingsReadbackHeld, 'switch readback did not start');
    enter('sTurnMode', 'cloudflare');
    enter('sCfKeyId', 'newer-key');
    enter('sCfApiToken', 'newer-token');
    await settle();
    if (field('sTurnMode').value !== 'cloudflare' || field('sCfKeyId').value !== 'newer-key' ||
        field('sCfApiToken').value !== 'newer-token' || snapshot.settings.turn_mode !== 'off' ||
        displayedToast().includes('已同步宿主设置')) {
      throw new Error('an older relay readback replaced the newer draft or feedback');
    }
    results.textContent += 'PASS turn_reconcile newer_draft_while_readback_pending\n';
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
            if host.get("transport") is not None:
                telemetry["transport"] = host["transport"]
            self.json(200, {
                "device_code": "123456789", "host_name": "Strata 隔离验收", "gpu_name": "Fixture",
                "pin": "345678", "qr_svg": "", "displays": [], "paired_devices": host.get("paired_devices", []),
                "settings": {**DEFAULT_SETTINGS, **host.get("settings", {})},
                "network_health": health, "telemetry": telemetry,
            })
        elif url.path == "/api/settings":
            with LOCK:
                settings = {**DEFAULT_SETTINGS, **state.get("settings", {})}
                available = not state.get("settingsUnreadable", False)
                delay = state.pop("holdSettingsReadback", False)
                if delay:
                    state["settingsReadbackHeld"] = True
            if delay:
                time.sleep(0.6)
            if available:
                self.json(200, settings)
            else:
                self.json(503, {"ok": False})
        elif url.path == "/fixture/observed":
            with LOCK:
                values = {key: state.get(key, default) for key, default in (
                    ("statusHeld", False), ("received", 0), ("maxActive", 0), ("settings", {}),
                    ("turnPatchKeys", []), ("revokeRequests", 0), ("settingsReadbackHeld", False),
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
        elif self.path == "/api/net-self-test":
            with LOCK:
                response = state.get("selfTest", {"status": 503, "body": {"ok": False}})
            self.json(response["status"], response["body"])
        elif self.path == "/api/revoke":
            client_id = json.loads(data)["client_id"]
            with LOCK:
                mode = state["revoke"]
                state["revokeRequests"] = state.get("revokeRequests", 0) + 1
            if mode == "confirmed":
                time.sleep(0.35)
                with LOCK:
                    state["paired_devices"] = [
                        device for device in state["paired_devices"] if device["client_id"] != client_id
                    ]
                    if client_id == "test-phone":
                        state["connected"] = False
                self.json(200, {"ok": True, "revoked": True})
            elif mode == "save_failure":
                self.json(500, {"ok": False, "message": "未能保存设备撤销，请重试"})
            elif mode == "timeout":
                self.json(504, {"ok": False, "message": "等待宿主确认撤销超时，请刷新设备列表核对"})
            else:
                self.json(200, {"ok": True})
        elif self.path == "/api/turn-config":
            patch = json.loads(data)
            with LOCK:
                scenario = state["turnSaves"].pop(0)
                state["received"] = state.get("received", 0) + 1
                state["turnPatchKeys"] = sorted(patch)
            if scenario == "refused":
                self.json(500, {"ok": False, "message": "模拟中继保存失败"})
                return
            if scenario == "unchanged":
                self.json(200, {"ok": True, "message": "模拟中继已保存"})
                return
            if scenario == "unreadable":
                with LOCK:
                    state["settingsUnreadable"] = True
                self.json(500, {"ok": False, "message": "模拟中继保存失败"})
                return
            if scenario == "slow":
                time.sleep(0.6)
            with LOCK:
                settings = state.setdefault("settings", {})
                for key in ("turn_mode", "cf_turn_key_id", "turn_server_url", "turn_username"):
                    if key in patch:
                        settings[key] = patch[key]
                for submitted, stored in (("cf_api_token", "cf_turn_api_token_dpapi_b64"),
                                          ("turn_credential", "turn_credential_dpapi_b64")):
                    if patch.get(submitted):
                        settings[stored] = "fixture-secret-present"
            if scenario == "write_then_error":
                self.json(500, {"ok": False, "message": "模拟回执丢失"})
            else:
                self.json(200, {"ok": True, "message": "模拟中继已保存"})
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
