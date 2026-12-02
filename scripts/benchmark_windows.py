#!/usr/bin/env python3
"""Measure the native Windows viewer and print timings to the terminal."""

import argparse
import json
import math
import os
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

from common import ROOT
from generate_fixtures import write_pdf


OCR_FIXTURE = ROOT / "tests/fixtures/P15-scanned-text.pdf"
METRICS = {
    "startup_ms": "Startup",
    "pdf_first_page_ms": "Open PDF to first page",
    "scroll_draw_ms": "Scroll draw",
    "scroll_present_ms": "Scroll present",
    "scroll_interval_ms": "Scroll interval between presents",
    "scroll_total_ms": "Scroll total",
    "translation_first_text_ms": "Translation to first text",
}
SCENARIO_FIELDS = (
    "tracy", "viewport", "display_refresh_ns", "pages", "zoom_percent",
    "scroll_events", "scroll_hz", "scroll_step_px",
)
TEXT_METRICS = {
    "ocr_open_ms": "Open scan to recognized status",
    "ocr_auto_ms": "Enable OCR (automatic) to text",
    "ocr_english_ms": "Select English OCR to text",
    "translation_cold_first_ms": "Translation, model unopened, to first text",
    "translation_cold_complete_ms": "Translation, model unopened, to completion",
    "translation_warm_first_ms": "Translation on a new page, model resident, to first text",
    "translation_warm_complete_ms": "Translation on a new page, model resident, to completion",
}
TEXT_FIELDS = ("tracy", "viewport", "display_refresh_ns", "text_fingerprints")


def fixture(path):
    """Generate 100 text pages with content across the scrollable viewport."""
    source = (
        "The library opens at nine in the morning.",
        "Visitors can read books by the large windows.",
        "Please return borrowed books to the front desk.",
        "The reading room is quiet in the afternoon.",
        "There are maps and newspapers on the second floor.",
        "A librarian can help you find the right shelf.",
    )
    pages = [
        [(48, 744, 18, f"Library guide, page {page:03d}")] +
        [(48, 700 - row * 24, 11, source[row % len(source)]) for row in range(27)]
        for page in range(1, 101)
    ]
    write_pdf(path, pages)


def translation_fixture(path):
    """Two distinct embedded-text pages, with a longer page for resident inference."""
    lines = (
        "The research team inspected the river after three days of heavy rain.",
        "They measured the water level at four stations along the eastern bank.",
        "Two stations reported readings above the safety threshold before dawn.",
        "The team repeated the measurements at noon using a second instrument.",
        "They kept the original data and marked the uncertain readings clearly.",
        "Local officials reopened the footpath after the water level fell.",
        "The report advises visitors to check the forecast before walking near the river.",
        "Residents can request a copy of the monitoring results from the town office.",
        "A follow-up survey will compare these measurements with records from last spring.",
        "The next inspection is scheduled for the first week of December.",
    )
    write_pdf(path, [
        [(48, 736, 18, "Benchmark warmup"),
         (48, 700, 11, "The device has three sensors and runs for twelve hours.")],
        [(48, 736, 18, "River monitoring report")] +
        [(48, 700 - row * 24, 11, line) for row, line in enumerate(lines)],
    ])


def parse_trial(stdout, stderr, status):
    if status:
        raise ValueError(f"Viewer exited with status {status}. {stderr.strip()}")
    try:
        return json.loads(stdout)
    except json.JSONDecodeError as error:
        raise ValueError(f"Viewer did not return a benchmark result. {stderr.strip()}") from error


def summarize(trials, metric):
    values = []
    for trial in trials:
        value = trial[metric]
        values.extend(value if isinstance(value, list) else [value])
    values.sort()
    return len(values), statistics.median(values), values[math.ceil(len(values) * 0.95) - 1]


def collect(args, viewer, pdf, env):
    command = [str(viewer), "--internal-benchmark", str(pdf), str(args.model)]
    fields = SCENARIO_FIELDS
    if args.scenario == "text":
        command.extend(("--scan", str(OCR_FIXTURE)))
        fields = TEXT_FIELDS
    conditions = None
    trials = []
    for index in range(args.warmup + args.samples):
        run = subprocess.run(command, capture_output=True, encoding="utf-8", timeout=55, env=env)
        trial = parse_trial(run.stdout, run.stderr, run.returncode)
        scenario = {key: trial.pop(key) for key in fields}
        if scenario["tracy"]:
            raise ValueError("Use a bench-support build without the tracy feature for timings.")
        if conditions is None:
            conditions = scenario
        elif conditions != scenario:
            raise ValueError("Viewer conditions changed between trials.")
        if index >= args.warmup:
            trials.append(trial)
        print(f"Trial {index + 1}/{args.warmup + args.samples}", file=sys.stderr, flush=True)
    return conditions, trials


def run_benchmark(args, directory):
    if sys.platform != "win32":
        raise ValueError("The native benchmark requires a Windows desktop session.")
    args.model = args.model.resolve(strict=True)
    viewer = args.viewer.resolve(strict=True)
    pdf = directory / "viewer.pdf"
    create_fixture = translation_fixture if args.scenario == "text" else fixture
    create_fixture(pdf)
    metrics = TEXT_METRICS if args.scenario == "text" else METRICS
    if args.baseline_viewer is None and args.baseline_threads is None:
        _, trials = collect(args, viewer, pdf, None)
        print("| Metric | Samples | Median (ms) | p95 (ms) |")
        print("|---|---:|---:|---:|")
        for metric, label in metrics.items():
            count, median, p95 = summarize(trials, metric)
            print(f"| {label} | {count} | {median:.3f} | {p95:.3f} |")
        return

    baseline = args.baseline_viewer.resolve(strict=True) if args.baseline_viewer else viewer
    env = dict(os.environ)
    if args.baseline_threads == "auto":
        env.pop("OPT_INFERENCE_THREADS", None)
    elif args.baseline_threads is not None:
        env["OPT_INFERENCE_THREADS"] = args.baseline_threads
    print(f"Baseline: {baseline} (threads: {env.get('OPT_INFERENCE_THREADS', 'auto')})", flush=True)
    left, before = collect(args, baseline, pdf, env)
    print(f"Candidate: {viewer} (threads: {os.environ.get('OPT_INFERENCE_THREADS', 'auto')})", flush=True)
    right, after = collect(args, viewer, pdf, None)
    if left != right:
        changed = [key for key in sorted(left) if left[key] != right[key]]
        raise ValueError(f"Run conditions differ: {', '.join(changed)}")

    def change(old, new):
        percent = f"{(new / old - 1) * 100:+.1f}%" if old else "n/a"
        return f"{old:.3f} -> {new:.3f} ({percent})"

    print("| Metric | Samples | Median (ms) | p95 (ms) |")
    print("|---|---:|---:|---:|")
    for metric, label in metrics.items():
        n1, median1, p95_1 = summarize(before, metric)
        n2, median2, p95_2 = summarize(after, metric)
        print(f"| {label} | {n1} -> {n2} | {change(median1, median2)} | {change(p95_1, p95_2)} |")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="operation", required=True)
    run = sub.add_parser("run", help="Print median and p95")
    run.add_argument("--viewer", type=Path, required=True)
    run.add_argument("--model", type=Path, required=True)
    run.add_argument("--scenario", choices=("viewer", "text"), default="viewer",
                     help="Run viewer timing or OCR and translation timing")
    run.add_argument("--samples", type=int, default=20)
    run.add_argument("--warmup", type=int, default=2)
    run.add_argument("--baseline-viewer", type=Path, help="Measure this executable first and compare")
    run.add_argument("--baseline-threads", help="Baseline inference thread count or auto")
    args = parser.parse_args()
    if args.samples < 1 or args.warmup < 0:
        run.error("--samples must be positive and --warmup must be nonnegative")
    if args.baseline_threads is not None:
        if args.scenario != "text":
            run.error("--baseline-threads requires the text scenario")
        if args.baseline_threads != "auto" and (
                not args.baseline_threads.isascii() or not args.baseline_threads.isdecimal()
                or not 1 <= int(args.baseline_threads) <= 64):
            run.error("--baseline-threads must be auto or an integer from 1 to 64")
    try:
        with tempfile.TemporaryDirectory(prefix="pdf-viewer-bench-") as temp:
            run_benchmark(args, Path(temp))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"benchmark: {error}\n")


if __name__ == "__main__":
    main()
