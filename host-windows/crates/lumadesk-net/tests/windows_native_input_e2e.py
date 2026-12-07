"""Observe real Windows controller input at the authorized host worker without OS injection."""

import argparse
import json
import os
from pathlib import Path
from time import monotonic, perf_counter, sleep
from uuid import uuid4

from playwright.sync_api import expect

from measure_controller_loopback import test_executable
from windows_native_controller_e2e import (
    CHECK_PAINTED_FRAME, HOST_TEST, controller_page, isolated_process, wait_for_process,
)


def read_input(probe):
    return [event for line in probe.read_bytes().splitlines(keepends=True) if line.endswith(b"\n")
            for event in json.loads(line)]


def wait_for_input(probe, predicate):
    deadline = monotonic() + 3
    while monotonic() < deadline:
        events = read_input(probe)
        if predicate(events):
            return events
        sleep(0.01)
    raise AssertionError(f"Expected input did not reach the host worker. Received {read_input(probe)}")


def key(vk, down):
    return {"KeyEvent": {"vk": vk, "scancode": 0, "down": down, "extended": False}}


def button(down):
    return {"MouseButton": {"button": 1, "down": down}}


def exercise_controls(page, host_profile):
    probe = host_profile / "input.jsonl"
    canvas = page.locator("#video")
    text = page.get_by_label("向电脑输入文字")
    status = page.get_by_role("status")
    page.wait_for_function(CHECK_PAINTED_FRAME, timeout=10000)
    expect(text).to_be_enabled()
    canvas.focus()

    began = perf_counter()
    page.keyboard.down("Control")
    wait_for_input(probe, lambda events: key(162, True) in events)
    key_observed_ms = round((perf_counter() - began) * 1000, 3)
    page.keyboard.press("KeyC")

    box = canvas.bounding_box()
    assert box is not None
    x = box["x"] + box["width"] * 0.5
    y = box["y"] + box["height"] * 0.5
    page.mouse.move(x, y)
    page.mouse.down()
    page.mouse.move(x + 35, y + 22)

    def drag_after_press(events):
        if button(True) not in events:
            return False
        return any(obj["x_norm"] >= 35000 and obj["y_norm"] >= 35000
                   for event in events[events.index(button(True)) + 1:]
                   if (obj := event.get("MouseMoveAbs")) is not None)

    wait_for_input(probe, drag_after_press)

    # Leaving the canvas must deliver releases while both inputs are held.
    text.focus()
    wait_for_input(probe, lambda events: key(162, False) in events and button(False) in events)
    page.keyboard.up("Control")
    page.mouse.up()
    page.mouse.move(x, y)
    page.mouse.wheel(31, 100)

    message = "叠境输入，测试🙂"
    text.fill(message)
    page.get_by_role("button", name="发送", exact=True).click()
    expected = ({"MouseWheel": {"dx": -31, "dy": -100}}, {"UnicodeText": {"text": message}})
    events = wait_for_input(probe, lambda events: all(event in events for event in expected))
    assert [event for event in events if "KeyEvent" in event] == [
        key(162, True), key(67, True), key(67, False), key(162, False),
    ]
    assert [event for event in events if "MouseButton" in event] == [button(True), button(False)]

    (host_profile / "revoke-input").touch()
    expect(page.locator("#details")).to_contain_text("仅观看")
    expect(text).to_be_disabled()
    expect(canvas).to_be_visible()
    locked = read_input(probe)
    page.mouse.click(x, y)
    canvas.focus()
    page.keyboard.press("KeyV")
    page.get_by_role("button", name="断开", exact=True).click()
    expect(status).to_contain_text("电脑已确认结束远控")
    expect(canvas).to_be_hidden()
    assert read_input(probe) == locked, "input reached the host worker after revocation"
    return {"control_key_to_probe_ms": key_observed_ms, "worker_input_events": len(locked)}


def run(executable, fixture, report):
    host_profile = report / "host"
    viewer_profile = report / "viewer"
    host_profile.mkdir()
    for directory in ("appdata", "localappdata", "temp"):
        (viewer_profile / directory).mkdir(parents=True)
    env = dict(os.environ, APPDATA=str(host_profile), LOCALAPPDATA=str(host_profile),
               TEMP=str(host_profile), TMP=str(host_profile), STRATA_NATIVE_FIXTURE_DIR=str(host_profile),
               STRATA_NATIVE_INPUT_FIXTURE="1")
    with isolated_process([fixture, HOST_TEST, "--exact", "--ignored", "--nocapture", "--test-threads=1"],
                          env, report / "host.log") as host:
        invitation = host_profile / "invitation.json"
        wait_for_process(host, invitation.is_file, "the host invitation")
        pairing = json.loads(invitation.read_text(encoding="utf-8"))
        with controller_page(executable, viewer_profile, report, 1) as page:
            page.get_by_label("电脑地址").fill(pairing["address"])
            page.get_by_label("设备指纹").fill(pairing["fingerprint"])
            page.get_by_label("验证码").fill(pairing["pin"])
            page.get_by_role("button", name="配对并连接", exact=True).click()
            result = exercise_controls(page, host_profile)
        (host_profile / "viewer-finished").touch()
        assert host.wait(timeout=5) == 0
        return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("executable", type=Path)
    cli.add_argument("report", type=Path)
    args = cli.parse_args()
    executable = args.executable.resolve(strict=True)
    report = args.report.resolve() / "input-runs" / uuid4().hex[:10]
    report.mkdir(parents=True)
    print(f"Evidence: {report}", flush=True)
    fixture = test_executable(Path(__file__).resolve().parents[3], dict(os.environ))
    result = run(executable, fixture, report)
    (report / "results.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(f"PASS native Windows input, blur releases, Unicode and permission revocation: {result}")
