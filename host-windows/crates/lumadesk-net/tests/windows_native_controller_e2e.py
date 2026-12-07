"""Verify the Windows controller EXE against a private, read-only loopback host."""

import argparse
from contextlib import contextmanager
import csv
import json
import os
from pathlib import Path
import socket
import subprocess
from time import monotonic, perf_counter, sleep
from urllib.request import ProxyHandler, build_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright

from measure_controller_loopback import percentiles, test_executable


PAGE_ORIGIN = "https://strata-controller.localhost/"
HOST_TEST = "server::native_controller_loopback::paired_native_controller_server"
TIMINGS = ("click_to_painted_frame_ms", "click_to_confirmed_close_ms")
CHECK_PAINTED_FRAME = """() => {
    const canvas = document.getElementById('video');
    if (!canvas.classList.contains('ready') || canvas.width !== 640 || canvas.height !== 360) {
        return false;
    }
    const ctx = canvas.getContext('2d');
    const luma = (x, y) => ctx.getImageData(x, y, 1, 1).data[0];
    return luma(45, 12) - luma(12, 12) > 80 && luma(12, 42) - luma(12, 12) > 80;
}"""


@contextmanager
def isolated_process(command, env, log):
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = subprocess.SW_HIDE
    with log.open("wb") as output:
        process = subprocess.Popen(command, env=env, startupinfo=startup,
                                   creationflags=subprocess.CREATE_NO_WINDOW,
                                   stdout=output, stderr=subprocess.STDOUT)
        try:
            yield process
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)


def wait_for_process(process, check, label):
    deadline = monotonic() + 15
    while monotonic() < deadline:
        status = process.poll()
        if status is not None:
            raise RuntimeError(f"Process exited with {status} while waiting for {label}")
        if check():
            return
        sleep(0.05)
    raise RuntimeError(f"Timed out waiting for {label}")


@contextmanager
def controller_page(executable, profile, report, attempt):
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    env = dict(os.environ, APPDATA=str(profile / "appdata"), LOCALAPPDATA=str(profile / "localappdata"),
               TEMP=str(profile / "temp"), TMP=str(profile / "temp"),
               WEBVIEW2_USER_DATA_FOLDER=str(profile / "webview"),
               WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=(
                   f"--remote-debugging-address=127.0.0.1 --remote-debugging-port={port}"))
    endpoint = f"http://127.0.0.1:{port}"
    opener = build_opener(ProxyHandler({}))

    def controller_ready():
        try:
            with opener.open(endpoint + "/json/list", timeout=0.5) as response:
                return any(tab["url"].startswith(PAGE_ORIGIN) for tab in json.load(response))
        except OSError:
            return False

    with isolated_process([str(executable), "--controller"], env, report / f"viewer-{attempt}.log") as app:
        wait_for_process(app, controller_ready, "the native WebView2 page")
        with sync_playwright() as playwright:
            browser = playwright.chromium.connect_over_cdp(endpoint, timeout=5000)
            page = next(page for context in browser.contexts for page in context.pages
                        if page.url.startswith(PAGE_ORIGIN))
            assert page.evaluate('isSecureContext && typeof VideoDecoder === "function"')
            yield page


def connect_and_close(page, control):
    started = perf_counter()
    control.click(timeout=5000)
    page.wait_for_function(CHECK_PAINTED_FRAME, timeout=10000)
    first_frame_ms = (perf_counter() - started) * 1000
    expect(page.locator("#details")).to_contain_text("仅观看", timeout=5000)
    expect(page.locator("#text")).to_be_disabled()
    expect(page.get_by_role("button", name="本地标注", exact=True)).to_be_visible()

    started = perf_counter()
    page.get_by_role("button", name="断开", exact=True).click(timeout=5000)
    status = page.get_by_role("status")
    expect(status).to_contain_text("电脑已确认结束远控", timeout=5000)
    close_ms = (perf_counter() - started) * 1000
    expect(status).to_have_attribute("data-phase", "idle")
    expect(page.locator("#video")).to_be_hidden()
    return {"click_to_painted_frame_ms": round(first_frame_ms, 3),
            "click_to_confirmed_close_ms": round(close_ms, 3)}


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
        wait_for_process(host, invitation.is_file, "the host invitation")
        pairing = json.loads(invitation.read_text(encoding="utf-8"))
        with controller_page(executable, viewer_profile, report, 1) as page:
            expect(page.get_by_text("暂无配对记录")).to_be_visible()
            page.get_by_label("电脑地址").fill(pairing["address"])
            page.get_by_label("设备指纹").fill(pairing["fingerprint"])
            page.get_by_label("验证码").fill(pairing["pin"])
            paired = connect_and_close(page, page.get_by_role("button", name="配对并连接", exact=True))
            expect(page.get_by_role("button", name=pairing["name"], exact=True)).to_be_visible()

        (host_profile / "rotate-pin").touch()
        wait_for_process(host, (host_profile / "pin-rotated").is_file, "the host PIN rotation")
        with controller_page(executable, viewer_profile, report, 2) as page:
            expect(page.get_by_label("验证码")).to_have_value("")
            saved_device = page.get_by_role("button", name=pairing["name"], exact=True)
            reconnected = connect_and_close(page, saved_device)

        (host_profile / "viewer-finished").touch()
        status = host.wait(timeout=10)
        if status != 0:
            raise RuntimeError(f"The host failed its session cleanup check: {status}")
    return {"pin_pairing": paired, "saved_device_reconnect": reconnected}


def sample_runs(executable, fixture, report, samples):
    observations = {"pin_pairing": [], "saved_device_reconnect": []}
    with (report / "timings.csv").open("w", encoding="utf-8", newline="") as output:
        rows = csv.DictWriter(output, fieldnames=("run", "action", *TIMINGS))
        rows.writeheader()
        for index in range(1, samples + 1):
            attempt = report / f"sample-{index:02}"
            attempt.mkdir()
            result = run(executable, fixture, attempt)
            (attempt / "results.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
            for action, timing in result.items():
                rows.writerow({"run": index, "action": action, **timing})
                observations[action].append(timing)
            output.flush()
    return {
        action: {
            name: dict(zip(("p50", "p95"), percentiles([timing[name] for timing in timings])))
            for name in TIMINGS
        }
        for action, timings in observations.items()
    }


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("executable", type=Path)
    cli.add_argument("report", type=Path)
    cli.add_argument("--samples", type=int, default=1)
    args = cli.parse_args()
    if args.samples < 1:
        cli.error("--samples must be positive")
    executable = args.executable.resolve(strict=True)
    report = args.report.resolve() / "runs" / uuid4().hex[:10]
    report.mkdir(parents=True)
    print(f"Evidence: {report}", flush=True)
    workspace = Path(__file__).resolve().parents[3]
    fixture = test_executable(workspace, dict(os.environ))
    result = sample_runs(executable, fixture, report, args.samples)
    (report / "percentiles.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(f"PASS {args.samples} native WebView2 pairing and saved reconnect samples with decoded pixels and confirmed close")
    print(json.dumps(result, indent=2))
