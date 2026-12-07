"""Measure the Windows controller canvas on a private 1080p60 synthetic stream."""

import argparse
import json
import os
from pathlib import Path
import re
import struct
import subprocess
from uuid import uuid4

from playwright.sync_api import expect

from measure_controller_loopback import percentiles, test_executable
from windows_native_controller_e2e import HOST_TEST, controller_page, isolated_process, wait_for_process


FRAME_COUNT = 120
RETIRE_AFTER_MS = 500
RECORD_DRAW_CALLS = """() => {
    window.receivedFrames = [];
    window.drawnFrames = [];
    window.decoderInputs = [];
    window.decoderConfigurations = 0;
    const fetch = window.fetch;
    window.fetch = async function (resource, ...options) {
        const response = await fetch.call(this, resource, ...options);
        if (typeof resource !== 'string' || !resource.startsWith('/frames?')) return response;
        const arrayBuffer = response.arrayBuffer.bind(response);
        response.arrayBuffer = async function () {
            const bytes = await arrayBuffer();
            const now = performance.now();
            const view = new DataView(bytes);
            let offset = 8;
            while (offset + 13 <= view.byteLength) {
                const key = view.getUint8(offset) === 1;
                const timestamp = Number(view.getBigUint64(offset + 1, true));
                const length = view.getUint32(offset + 9, true);
                offset += 13;
                if (length > view.byteLength - offset) break;
                window.receivedFrames.push([now, timestamp, key]);
                offset += length;
            }
            return bytes;
        };
        return response;
    };
    const configure = VideoDecoder.prototype.configure;
    VideoDecoder.prototype.configure = function (settings) {
        const result = configure.call(this, settings);
        window.decoderConfigurations++;
        return result;
    };
    const decode = VideoDecoder.prototype.decode;
    VideoDecoder.prototype.decode = function (chunk) {
        const result = decode.call(this, chunk);
        window.decoderInputs.push([performance.now(), chunk.timestamp, chunk.type]);
        return result;
    };
    const draw = CanvasRenderingContext2D.prototype.drawImage;
    CanvasRenderingContext2D.prototype.drawImage = function (source, ...args) {
        const result = draw.call(this, source, ...args);
        if (this.canvas.id === 'video' && source instanceof VideoFrame) {
            window.drawnFrames.push([performance.now(), source.timestamp]);
        }
        return result;
    };
}"""


def prepare_clip(ffmpeg, path):
    clip = subprocess.check_output([
        ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=60",
        "-frames:v", str(FRAME_COUNT), "-c:v", "libx264", "-threads", "4", "-preset", "veryfast",
        "-tune", "zerolatency", "-x264-params", "keyint=60:min-keyint=60:scenecut=0:aud=1:repeat-headers=1",
        "-b:v", "12M", "-maxrate", "12M", "-bufsize", "24M", "-f", "h264", "pipe:1",
    ])
    boundaries = [match.start() for match in re.finditer(rb"\x00\x00(?:\x00)?\x01(?=\x09)", clip)]
    assert len(boundaries) == FRAME_COUNT and boundaries[0] == 0, boundaries
    boundaries.append(len(clip))
    with path.open("wb") as output:
        for start, end in zip(boundaries, boundaries[1:]):
            unit = clip[start:end]
            key = re.search(rb"\x00\x00(?:\x00)?\x01[\x25\x45\x65]", unit) is not None
            output.write(struct.pack("<BI", key, len(unit)))
            output.write(unit)


def make_profiles(report):
    host = report / "host"
    host.mkdir()
    viewer = report / "viewer"
    for name in ("appdata", "localappdata", "temp"):
        (viewer / name).mkdir(parents=True)
    return host, viewer


def observe(executable, fixture, report, seconds, ffmpeg, omit_interval, omit_keyframe, live_encoder):
    host_profile, viewer_profile = make_profiles(report)
    if not live_encoder:
        prepare_clip(ffmpeg, host_profile / "clip.bin")
    env = dict(os.environ, APPDATA=str(host_profile), LOCALAPPDATA=str(host_profile),
               TEMP=str(host_profile), TMP=str(host_profile), STRATA_NATIVE_FIXTURE_DIR=str(host_profile),
               STRATA_NATIVE_BENCHMARK_SECONDS=str(seconds))
    env.pop("STRATA_NATIVE_INPUT_FIXTURE", None)
    env.pop("STRATA_NATIVE_BENCHMARK_OMIT_INTERVAL", None)
    env.pop("STRATA_NATIVE_BENCHMARK_OMIT_KEYFRAME", None)
    env.pop("STRATA_NATIVE_BENCHMARK_LIVE_ENCODER", None)
    if omit_interval:
        env["STRATA_NATIVE_BENCHMARK_OMIT_INTERVAL"] = str(omit_interval)
    if omit_keyframe:
        env["STRATA_NATIVE_BENCHMARK_OMIT_KEYFRAME"] = str(omit_keyframe)
    if live_encoder:
        env["STRATA_NATIVE_BENCHMARK_LIVE_ENCODER"] = "1"
    command = [fixture, HOST_TEST, "--exact", "--ignored", "--nocapture", "--test-threads=1"]
    with isolated_process(command, env, report / "host.log") as host:
        invitation = host_profile / "invitation.json"
        wait_for_process(host, invitation.is_file, "the host invitation")
        pairing = json.loads(invitation.read_text(encoding="utf-8"))
        with controller_page(executable, viewer_profile, report, 1) as page:
            page.evaluate(RECORD_DRAW_CALLS)
            visibility = page.evaluate("document.visibilityState")
            page.get_by_label("画质").select_option("1080")
            page.get_by_label("电脑地址").fill(pairing["address"])
            page.get_by_label("设备指纹").fill(pairing["fingerprint"])
            page.get_by_label("验证码").fill(pairing["pin"])
            page.get_by_role("button", name="配对并连接", exact=True).click(timeout=5000)
            page.wait_for_function("""() => {
                const canvas = document.getElementById('video');
                return canvas.classList.contains('ready') && canvas.width === 1920 && canvas.height === 1080;
            }""", timeout=15000)
            expect(page.locator("#details")).to_contain_text("仅观看")
            # The host sends a finite stream. Allow the last queued frames to reach the canvas.
            page.wait_for_timeout(seconds * 1000 + RETIRE_AFTER_MS)
            host_timing = host_profile / "host-timing.json"
            wait_for_process(host, host_timing.is_file, "the sender timing log")
            page.wait_for_timeout(RETIRE_AFTER_MS)
            viewer_timing = page.evaluate("""() => ({
                received: window.receivedFrames, canvas: window.drawnFrames,
                inputs: window.decoderInputs, configurations: window.decoderConfigurations,
            })""")
            (report / "viewer-timing.json").write_text(json.dumps(viewer_timing), encoding="utf-8")
            page.get_by_role("button", name="断开", exact=True).click()
            expect(page.get_by_role("status")).to_contain_text("电脑已确认结束远控")
        (host_profile / "viewer-finished").touch()
        assert host.wait(timeout=5) == 0
    return viewer_timing, json.loads(host_timing.read_text(encoding="utf-8")), visibility


def summarize(viewer, host, visibility, seconds):
    frames = viewer["canvas"]
    sent = host["sent_at_us"]
    omitted_keyframe = host.get("omitted_keyframe")
    assert len(sent) == seconds * 60
    assert 1 < len(frames) <= len(sent), (len(frames), len(sent))
    host_elapsed = (sent[-1] - sent[0]) / 1_000_000
    draw_gaps = [float(after[0] - before[0]) for before, after in zip(frames, frames[1:])]
    p50, p95 = percentiles(draw_gaps)
    received_slots = {round(timestamp * 60 / 1_000_000) + 1 for _, timestamp, _ in viewer["received"]}
    missing = set(range(1, len(sent) + 1)) - received_slots
    ranges = []
    for slot in sorted(missing):
        if ranges and ranges[-1][1] + 1 == slot:
            ranges[-1][1] = slot
        else:
            ranges.append([slot, slot])
    recovered = None
    if omitted_keyframe:
        request = next((event for event in host["keyframe_request_observed_us"] if event[0] > omitted_keyframe), None)
        if request:
            recovery = next((event for event in host["keyframes_sent_us"] if event[0] >= request[0]), None)
            if recovery:
                recovered = {"request_observed_frame_slot": request[0], "keyframe_sent_slot": recovery[0],
                             "request_observed_to_keyframe_sent_ms": round((recovery[1] - request[1]) / 1000, 3)}
    return {
        "requested": "1920x1080 H.264 60fps", "visibility": visibility,
        "encoder": host.get("encoder", "x264 synthetic clip"),
        "frames_scheduled": len(sent), "frames_sent": len(host["sent_frame_slots"]),
        "frames_received_by_page": len(viewer["received"]), "frames_drawn": len(frames),
        "decoder_submissions": len(viewer["inputs"]), "decoder_configurations": viewer["configurations"],
        "omitted_data_shards": host.get("omitted_data_shards", 0),
        "omitted_keyframe": omitted_keyframe, "keyframe_request_slots": host.get("keyframe_request_slots", []),
        "encoded_keyframe_slots": host.get("encoded_keyframe_slots", []),
        "keyframe_recovery": recovered,
        "missing_page_frame_ranges": ranges,
        "not_drawn_percent": round(100 * (1 - len(frames) / len(sent)), 2),
        "sender_fps": round((len(sent) - 1) / host_elapsed, 2),
        "canvas_fps_across_sender_run": round(len(frames) / (host_elapsed + 1 / 60), 2),
        "canvas_fps_first_to_last": round(1000 * (len(frames) - 1) / sum(draw_gaps), 2),
        "payload_mbps": round(host["payload_bytes"] * 8 / host_elapsed / 1_000_000, 2),
        "sent_udp_mbps": round(host["datagram_bytes"] * 8 / host_elapsed / 1_000_000, 2),
        "canvas_gap_p50_ms": round(p50, 3), "canvas_gap_p95_ms": round(p95, 3),
        "canvas_gap_max_ms": round(max(draw_gaps), 3),
        "canvas_gaps_over_100ms": sum(gap > 100 for gap in draw_gaps),
    }


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("executable", type=Path)
    cli.add_argument("report", type=Path)
    cli.add_argument("--seconds", default=60, type=int)
    cli.add_argument("--ffmpeg", default="ffmpeg")
    cli.add_argument("--omit-data-shard-every", default=0, type=int)
    cli.add_argument("--omit-keyframe", type=int)
    cli.add_argument("--live-encoder", action="store_true")
    args = cli.parse_args()
    if not 1 <= args.seconds <= 600:
        cli.error("--seconds must be between 1 and 600")
    if args.omit_data_shard_every < 0:
        cli.error("--omit-data-shard-every must be zero or positive")
    if args.omit_keyframe and not 2 <= args.omit_keyframe <= args.seconds * 60 - 60:
        cli.error("--omit-keyframe must leave at least one second for the next keyframe")
    if args.live_encoder and (args.omit_keyframe is None or args.omit_data_shard_every):
        cli.error("--live-encoder requires a keyframe loss without scheduled shard loss")
    executable = args.executable.resolve(strict=True)
    report = args.report.resolve() / "video-benchmark-runs" / uuid4().hex[:10]
    report.mkdir(parents=True)
    print(f"Evidence: {report}", flush=True)
    fixture = test_executable(Path(__file__).resolve().parents[3], dict(os.environ))
    viewer, host, visibility = observe(executable, fixture, report, args.seconds, args.ffmpeg,
                                       args.omit_data_shard_every, args.omit_keyframe, args.live_encoder)
    result = summarize(viewer, host, visibility, args.seconds)
    if args.omit_data_shard_every:
        coincides = args.omit_keyframe is not None and args.omit_keyframe % args.omit_data_shard_every == 0
        assert result["omitted_data_shards"] == args.seconds * 60 // args.omit_data_shard_every - coincides
    summary = json.dumps(result, indent=2)
    (report / "results.json").write_text(summary + "\n", encoding="utf-8")
    print(summary)
