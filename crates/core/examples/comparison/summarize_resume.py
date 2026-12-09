"""Summarize benchmark phase timestamps from a Wakefold resume trace."""

import argparse
import math
from collections import defaultdict
from pathlib import Path
from statistics import median


def percentile(samples, percent):
    return sorted(samples)[math.ceil(len(samples) * percent / 100) - 1]


def fields(line):
    return dict(part.split("=", 1) for part in line.split()[1:])


def read_cases(lines):
    label = "resume"
    traces = []
    for line in lines:
        if line.startswith("case "):
            if traces:
                yield label, traces
            labels = fields(line)
            label = labels.get("label") or labels.get("engine") or labels.get("build", "resume")
            traces = []
        elif line.startswith("trace "):
            traces.append(fields(line))
    if traces:
        yield label, traces


def measurements(events):
    runs = defaultdict(dict)
    tags = defaultdict(dict)
    wave = []
    waves = []
    for event in events:
        stage = event["stage"]
        timestamp = int(event["ns"])
        tag, run = event["tag"], event["run_id"]
        if run != "0":
            runs[run].setdefault(stage, timestamp)
        if tag != "-":
            tags[tag][stage] = timestamp
        if stage == "run_tag":
            tags[tag]["run"] = run
        elif stage == "delivery_started":
            wave.append(tag)
        elif stage == "wave_submitted":
            waves.append((timestamp, wave))
            wave = []
    assert not wave and sum(len(group) for _, group in waves) == len(tags)

    # A poll can see a committed result while the writer is still returning.
    # Split a wave into serial phases only when every wave followed that order.
    overlapping = any(
        runs[tags[tag]["run"]]["driver_started"] < submitted
        for submitted, group in waves for tag in group
    )
    rows = []
    for submitted, group in waves:
        ordered = sorted(group, key=lambda tag: runs[tags[tag]["run"]]["driver_started"])
        first = runs[tags[ordered[0]]["run"]]["driver_started"]
        earlier_finishes = 0
        previous_end = first
        for position, tag in enumerate(ordered, start=1):
            timestamp = tags[tag]
            run = runs[timestamp["run"]]
            start, model = run["driver_started"], timestamp["model_entered"]
            if previous_end > start:
                earlier_finishes = None
            if overlapping:
                row = {"submission to driver start": start - timestamp["delivery_started"]}
            else:
                row = {
                    "result submission": run["wake_commit_end"] - timestamp["delivery_started"],
                    "rest of wave submitted": submitted - run["wake_commit_end"],
                    "scheduler to first driver": first - submitted,
                    "waiting behind wave peers": start - first,
                }
            row.update({
                "workspace and journal open": run["journal_read_begin"] - start,
                "journal read and decode": run["journal_read_end"] - run["journal_read_begin"],
                "apply journal and restore": run["replay_finished"] - run["journal_read_end"],
                "record request and enter model": model - run["replay_finished"],
            })
            total = model - timestamp["delivery_started"]
            assert sum(row.values()) == total and all(value >= 0 for value in row.values())
            rows.append({
                "tag": tag,
                "position": position,
                "total": total,
                "phases": row,
                "dispatch after commit": start - run["wake_commit_end"],
                "wake commit": run["wake_commit_end"] - run["wake_commit_begin"],
                "model request write": run["model_request_end"] - run["model_request_begin"],
                "own finish": run["driver_finished"] - model,
                "earlier finishes": earlier_finishes,
            })
            previous_end = run["driver_finished"]
            if earlier_finishes is not None:
                earlier_finishes += previous_end - model
    return rows


def print_summary(label, rows):
    print(f"\n{label} ({len(rows)} resumes)")
    print(f"{'Phase':31} {'p50 (ms)':>10} {'p95 (ms)':>10} {'At total p95 (ms)':>18}")
    tail = sorted(rows, key=lambda row: row["total"])[math.ceil(len(rows) * 0.95) - 1]
    for phase in tail["phases"]:
        values = [row["phases"][phase] for row in rows]
        print(f"{phase:31} {percentile(values, 50) / 1e6:10.2f} "
              f"{percentile(values, 95) / 1e6:10.2f} {tail['phases'][phase] / 1e6:18.2f}")
    totals = [row["total"] for row in rows]
    print(f"{'Total submission to model':31} {percentile(totals, 50) / 1e6:10.2f} "
          f"{tail['total'] / 1e6:10.2f} {tail['total'] / 1e6:18.2f}")
    print(f"Total p95 sample {tail['tag']}, starts #{tail['position']} in its wave.")
    gaps = [row["dispatch after commit"] for row in rows if row["dispatch after commit"] >= 0]
    if gaps:
        print(f"Writer commit marker to driver start: median {median(gaps) / 1e6:.2f} ms"
              f" for {len(gaps)} of {len(rows)} resumes.")
    if len(gaps) < len(rows):
        print(f"Resumes with driver start before the writer's commit marker: {len(rows) - len(gaps)}.")
    for key in ("wake commit", "model request write", "own finish"):
        values = [row[key] for row in rows]
        print(f"{key}: median {median(values) / 1e6:.2f} ms, p95 {percentile(values, 95) / 1e6:.2f} ms")
    if tail["earlier finishes"] is not None:
        print(f"Time in preceding drivers after their model entry: {tail['earlier finishes'] / 1e6:.2f} ms.")
    for position in sorted({1, max(row["position"] for row in rows)}):
        values = [row["total"] for row in rows if row["position"] == position]
        print(f"Position {position} median total: {median(values) / 1e6:.2f} ms.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path, help="Wakefold resume benchmark log")
    args = parser.parse_args()
    cases = list(read_cases(args.log.read_text().splitlines()))
    if not cases:
        parser.error("the log has no resume traces")
    for label, events in cases:
        print_summary(label, measurements(events))


if __name__ == "__main__":
    main()
