"""Verify the Windows controller handles an authorized mobile owner stop under loss."""

import argparse
import json
import os
from pathlib import Path
from time import perf_counter
from uuid import uuid4

from playwright.sync_api import TimeoutError as PlaywrightTimeoutError, expect

from measure_controller_loopback import test_executable
from windows_native_controller_e2e import (
    CHECK_PAINTED_FRAME, controller_page, isolated_process, wait_for_process,
)


HOST_TEST = "server::native_controller_loopback::paired_native_mobile_stop_server"


def run(executable, fixture, report):
    host_profile = report / "host"
    viewer_profile = report / "viewer"
    host_profile.mkdir()
    for directory in ("appdata", "localappdata", "temp"):
        (viewer_profile / directory).mkdir(parents=True)
    env = dict(os.environ, APPDATA=str(host_profile), LOCALAPPDATA=str(host_profile),
               TEMP=str(host_profile), TMP=str(host_profile), STRATA_NATIVE_FIXTURE_DIR=str(host_profile))
    with isolated_process([fixture, HOST_TEST, "--exact", "--ignored", "--nocapture", "--test-threads=1"],
                          env, report / "host.log") as host:
        invitation = host_profile / "invitation.json"
        wait_for_process(host, invitation.is_file, "the mobile invitation")
        pairing = json.loads(invitation.read_text(encoding="utf-8"))
        with controller_page(executable, viewer_profile, report, 1) as page:
            page.get_by_label("电脑地址").fill(pairing["address"])
            page.get_by_label("设备指纹").fill(pairing["fingerprint"])
            page.get_by_label("验证码").fill(pairing["pin"])
            page.get_by_role("button", name="配对并连接", exact=True).click()
            status = page.get_by_role("status")
            expect(status).to_contain_text("等待机主批准本次协助", timeout=5000)
            expect(page.locator("#video")).to_be_hidden()

            (host_profile / "allow-view").touch()
            try:
                page.wait_for_function(CHECK_PAINTED_FRAME, timeout=10000)
            except PlaywrightTimeoutError:
                print(page.evaluate("""() => {
                    const canvas = document.getElementById('video');
                    return {status: document.getElementById('status').textContent,
                            width: canvas.width, height: canvas.height, classes: canvas.className};
                }"""), flush=True)
                raise
            expect(page.locator("#details")).to_contain_text("仅观看")
            expect(page.locator("#text")).to_be_disabled()
            expect(page.get_by_text("暂无配对记录")).to_be_visible()

            began = perf_counter()
            (host_profile / "stop-share").touch()
            expect(status).to_contain_text("机主已停止屏幕共享", timeout=2500)
            expect(status).to_have_attribute("data-phase", "idle")
            expect(page.locator("#video")).to_be_hidden()
            elapsed_ms = round((perf_counter() - began) * 1000, 3)
            assert host.wait(timeout=5) == 0
            return {"owner_stop_to_canvas_hidden_ms": elapsed_ms}


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("executable", type=Path)
    cli.add_argument("report", type=Path)
    args = cli.parse_args()
    executable = args.executable.resolve(strict=True)
    report = args.report.resolve() / "mobile-stop-runs" / uuid4().hex[:10]
    report.mkdir(parents=True)
    print(f"Evidence: {report}", flush=True)
    fixture = test_executable(Path(__file__).resolve().parents[3], dict(os.environ))
    result = run(executable, fixture, report)
    (report / "results.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(f"PASS native Windows viewer cleared mobile sharing after the owner stop: {result}")
