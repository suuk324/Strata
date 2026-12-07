"""Measure the existing isolated paired loopback on Windows."""

import argparse
import csv
import json
import math
import os
from pathlib import Path
import subprocess


SUITE = "server::loopback_tests::production_"
METRICS = ("first_encoded_frame_ms", "confirmed_close_ms", "remembered_reconnect_ms")


def test_executable(workspace, env):
    completed = subprocess.run(
        ["cargo", "test", "--locked", "--offline", "-p", "lumadesk-net", "--lib",
         "--no-run", "--message-format=json"],
        cwd=workspace, env=env, check=True, stdout=subprocess.PIPE, encoding="utf-8",
    )
    for line in completed.stdout.splitlines():
        message = json.loads(line)
        if (message.get("reason") == "compiler-artifact"
                and message["target"]["name"] == "lumadesk_net"
                and message["profile"]["test"] and message.get("executable")):
            return message["executable"]
    raise RuntimeError("Cargo did not produce the lumadesk-net test executable")


def samples(executable, workspace, env, count, log):
    for run in range(1, count + 1):
        completed = subprocess.run(
            [executable, SUITE, "--test-threads=1", "--nocapture"],
            cwd=workspace, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            encoding="utf-8", errors="replace", timeout=20,
        )
        log.write(f"Run {run}\n{completed.stdout}\n")
        log.flush()
        completed.check_returncode()
        values = {}
        for line in completed.stdout.splitlines():
            _, marker, record = line.partition("strata_timing,")
            if marker:
                metric, value = record.split(",", 1)
                if metric in values:
                    raise RuntimeError(f"run {run} reported {metric} twice")
                values[metric] = float(value)
        if values.keys() != set(METRICS):
            raise RuntimeError(f"run {run} did not produce all timing markers: {values.keys()}")
        yield (run, *[values[metric] for metric in METRICS])


def percentiles(values):
    ordered = sorted(values)
    return [ordered[math.ceil(len(ordered) * fraction) - 1] for fraction in (0.50, 0.95)]


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("report", type=Path)
    cli.add_argument("--samples", type=int, default=30)
    args = cli.parse_args()
    if args.samples < 1:
        cli.error("--samples must be positive")

    workspace = Path(__file__).resolve().parents[3]
    report = args.report.resolve()
    report.mkdir(parents=True, exist_ok=True)
    isolated = report / "profiles"
    isolated.mkdir(exist_ok=True)
    env = dict(os.environ, TEMP=str(isolated), TMP=str(isolated), STRATA_LOOPBACK_TIMINGS="1")
    env.pop("STRATA_ISOLATED_SESSION_TEST_PROFILE", None)
    exe = test_executable(workspace, env)
    with (report / "timings.log").open("w", encoding="utf-8") as log:
        results = list(samples(exe, workspace, env, args.samples, log))
    with (report / "timings.csv").open("w", newline="", encoding="utf-8") as output:
        rows = csv.writer(output)
        rows.writerow(("run", *METRICS))
        rows.writerows(results)
    for index, metric in enumerate(METRICS, start=1):
        p50, p95 = percentiles([result[index] for result in results])
        print(f"{metric}: P50 {p50:.3f} ms, P95 {p95:.3f} ms ({len(results)} samples)")
