#!/usr/bin/env python3
"""Measure the native Windows viewer, compare runs, or capture a Tracy trace."""

import argparse
import json
import math
import os
import platform
import statistics
import subprocess
import sys
from pathlib import Path

from common import ROOT, sha256
from generate_fixtures import write_pdf


FIXTURE = ROOT / "build/benchmarks/viewer-100-pages.pdf"
TRANSLATION_FIXTURE = ROOT / "build/benchmarks/viewer-translation.pdf"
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


def fixture():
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
    write_pdf(FIXTURE, pages)
    return FIXTURE


def translation_fixture():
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
    write_pdf(TRANSLATION_FIXTURE, [
        [(48, 736, 18, "Benchmark warmup"),
         (48, 700, 11, "The device has three sensors and runs for twelve hours.")],
        [(48, 736, 18, "River monitoring report")] +
        [(48, 700 - row * 24, 11, line) for row, line in enumerate(lines)],
    ])
    return TRANSLATION_FIXTURE


def viewer_command(args):
    if sys.platform != "win32":
        raise ValueError("The native benchmark requires a Windows desktop session.")
    viewer = args.viewer.resolve(strict=True)
    model = args.model.resolve(strict=True)
    pdf = translation_fixture() if args.scenario == "text" else fixture()
    command = [str(viewer), "--internal-benchmark", str(pdf), str(model)]
    if args.scenario == "text":
        command.extend(("--scan", str(OCR_FIXTURE)))
    return command, pdf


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


def record(args):
    if args.output.exists():
        raise ValueError(f"Result already exists: {args.output}")
    command, pdf = viewer_command(args)
    conditions = {
        "windows": platform.platform(),
        "cpu": platform.processor(),
        "pdf_sha256": sha256(pdf),
        "model_sha256": sha256(args.model),
        "warmup": args.warmup,
        "samples": args.samples,
    }
    fields, metrics = SCENARIO_FIELDS, METRICS
    if args.scenario == "text":
        fields, metrics = TEXT_FIELDS, TEXT_METRICS
        conditions.update(scenario="text", scan_sha256=sha256(OCR_FIXTURE),
                          inference_threads=os.environ.get("OPT_INFERENCE_THREADS", "auto"))
    viewer_sha256 = sha256(args.viewer)
    trials = []
    for index in range(args.warmup + args.samples):
        run = subprocess.run(command, capture_output=True, encoding="utf-8", timeout=55)
        trial = parse_trial(run.stdout, run.stderr, run.returncode)
        scenario = {key: trial.pop(key) for key in fields}
        if scenario["tracy"]:
            raise ValueError("Use a bench-support build without the tracy feature for comparisons.")
        if index == 0:
            conditions.update(scenario)
        elif any(conditions[key] != value for key, value in scenario.items()):
            raise ValueError("Viewer conditions changed between trials.")
        if index >= args.warmup:
            trials.append(trial)
        print(f"Trial {index + 1}/{args.warmup + args.samples}", file=sys.stderr, flush=True)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", encoding="utf-8") as output:
        json.dump({"version": 1, "conditions": conditions,
                   "viewer_sha256": viewer_sha256, "trials": trials}, output, indent=2)
        output.write("\n")
    print("| Metric | Samples | Median (ms) | p95 (ms) |")
    print("|---|---:|---:|---:|")
    for metric, label in metrics.items():
        count, median, p95 = summarize(trials, metric)
        print(f"| {label} | {count} | {median:.3f} | {p95:.3f} |")


def compare(args):
    before = json.loads(args.before.read_text(encoding="utf-8"))
    after = json.loads(args.after.read_text(encoding="utf-8"))
    if before["version"] != 1 or after["version"] != 1:
        raise ValueError("Unsupported benchmark result version.")
    left, right = before["conditions"], after["conditions"]
    if args.vary_inference_threads:
        if left.get("scenario") != "text" or right.get("scenario") != "text":
            raise ValueError("--vary-inference-threads requires two text pipeline results.")
        left_threads = left.pop("inference_threads")
        right_threads = right.pop("inference_threads")
        print(f"Inference threads: {left_threads} -> {right_threads}")
    if left != right:
        keys = left.keys() | right.keys()
        changed = [key for key in sorted(keys) if left.get(key) != right.get(key)]
        raise ValueError(f"Run conditions differ: {', '.join(changed)}")

    def change(old, new):
        percent = f"{(new / old - 1) * 100:+.1f}%" if old else "n/a"
        return f"{old:.3f} -> {new:.3f} ({percent})"

    print("| Metric | Samples | Median (ms) | p95 (ms) |")
    print("|---|---:|---:|---:|")
    metrics = TEXT_METRICS if left.get("scenario") == "text" else METRICS
    for metric, label in metrics.items():
        n1, median1, p95_1 = summarize(before["trials"], metric)
        n2, median2, p95_2 = summarize(after["trials"], metric)
        print(f"| {label} | {n1} -> {n2} | {change(median1, median2)} | {change(p95_1, p95_2)} |")


def profile(args):
    command, _ = viewer_command(args)
    command.append("--wait-for-tracy")
    capture = args.capture.resolve(strict=True)
    if args.output.exists():
        raise ValueError(f"Trace already exists: {args.output}")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          encoding="utf-8") as viewer:
        try:
            subprocess.run([str(capture), "-a", "127.0.0.1", "-o", str(args.output.resolve()),
                            "-s", str(args.seconds)], check=True, timeout=args.seconds + 25)
            stdout, stderr = viewer.communicate(timeout=20)
            parse_trial(stdout, stderr, viewer.returncode)
        finally:
            if viewer.poll() is None:
                viewer.kill()
    if not args.output.is_file() or not args.output.stat().st_size:
        raise ValueError("Tracy capture produced no trace.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="operation", required=True)
    run = sub.add_parser("run", help="Collect raw samples and print median and p95")
    trace = sub.add_parser("profile", help="Capture the same workload with Tracy")
    for command in (run, trace):
        command.add_argument("--viewer", type=Path, required=True)
        command.add_argument("--model", type=Path, required=True)
        command.add_argument("--output", type=Path, required=True)
        command.add_argument("--scenario", choices=("viewer", "text"), default="viewer",
                             help="Run viewer timing or OCR and translation timing")
    run.add_argument("--samples", type=int, default=20)
    run.add_argument("--warmup", type=int, default=2)
    trace.add_argument("--capture", type=Path, required=True, help="Path to tracy-capture.exe")
    trace.add_argument("--seconds", type=int, default=20, help="Capture length after connecting")
    diff = sub.add_parser("compare", help="Compare two results under matching conditions")
    diff.add_argument("before", type=Path)
    diff.add_argument("after", type=Path)
    diff.add_argument("--vary-inference-threads", action="store_true",
                      help="Allow only the thread setting to differ between text pipeline results")
    args = parser.parse_args()
    if args.operation == "run" and (args.samples < 1 or args.warmup < 0):
        parser.error("--samples must be positive and --warmup must be nonnegative")
    if args.operation == "profile" and not 1 <= args.seconds <= 120:
        parser.error("--seconds must be between 1 and 120")
    try:
        {"run": record, "compare": compare, "profile": profile}[args.operation](args)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"benchmark: {error}\n")


if __name__ == "__main__":
    main()
