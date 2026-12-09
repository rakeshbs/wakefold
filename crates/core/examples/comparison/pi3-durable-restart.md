# Durable restart performance on Raspberry Pi 3

Measured on 2026-12-09 on a Raspberry Pi 3 Model B Rev 1.2 with its ext4 SD-card partition.
The Wakefold build at `ac98728` used group commit, foreground checkpoints, and SQLite WAL
with `synchronous=FULL`. Infinity used the local daemon's JSON conversation and state
stores at `ade70feeaaca629edb79fdc93a1c03346ccd31f9`. A third build of Infinity
applied the [file-sync benchmark patch](infinity-file-sync.patch).

## Resume after process restart

Each engine prepared 128 agents with 19 completed user turns and one pending tool call per
agent on turn 20. The preparer exited with code 73 while the store was open. Each timed
process received fresh SD-card copies of the saved files and the same scripted tool results.
The Infinity builds used the same synced JSON snapshot. The OS page cache remained enabled.

Times are medians of three trials with engine order rotated at each wave size.
Resume latency starts immediately before each submission and ends at entry to the next
scripted model call. Wall time includes startup, all 128 completions, the fixture's 25 ms
hold per wave, its final 100 ms settle, and process exit. The wall clock was sampled from
Linux uptime at 10 ms resolution. Each timing group used the same holds.

| Results per wave | Engine | Resume p50 | Resume p95 | Wall time | Idle RSS | Closed state |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 16 | Wakefold | 780.5 ms | 2,159.3 ms | 13.68 s | 8.4 MiB | 38.8 MiB |
| 16 | Infinity native JSON | 119.2 ms | 232.0 ms | 2.39 s | 21.6 MiB | 9.6 MiB |
| 16 | Infinity file-sync variant | 580.9 ms | 1,305.3 ms | 10.87 s | 21.6 MiB | 9.6 MiB |
| 1 | Wakefold | 258.7 ms | 265.5 ms | 43.74 s | 7.5 MiB | 38.8 MiB |
| 1 | Infinity native JSON | 9.1 ms | 9.6 ms | 5.57 s | 21.5 MiB | 9.6 MiB |
| 1 | Infinity file-sync variant | 9.2 ms | 10.3 ms | 13.73 s | 21.6 MiB | 9.6 MiB |

Idle RSS was sampled after the final result wave. Closed state is allocated filesystem space
for the runtime, excluding the external delivery handoff. Wave size 1 completed one
result before submitting the next. With 16, all 16 were offered in a burst.
A separate process reopened the files and checked all 2,560 saved tool results and all
2,560 final replies after every trial.

Across the three burst trials, p95 resume ranged from 1.89–2.50 s for Wakefold,
0.231–0.234 s for native Infinity, and 1.16–1.34 s for the file-sync variant.
Wakefold took 1.65 times as long to reach the model at p95 and 1.26 times as long
to complete the burst workload as the file-sync variant.

## Single-result Wakefold trace

In a separate profiled trial, the result at p95 took 263 ms from submission to model
entry. The result committed after 17 ms. Another 211 ms elapsed before the driver
started, followed by 35 ms to reach the model. Across all 128 deliveries, the median
commit-to-driver interval was 207 ms. Wakefold's idle scheduler polls for writes from
other connections with a maximum delay of 250 ms. [Scheduler](../../src/scheduler.rs)

## Saving semantics

Wakefold returns a delivery receipt after the SQLite transaction commits. Stock Infinity
writes JSON through the OS page cache. The experimental variant syncs a temporary file,
renames it over its destination, and syncs the containing directory for each JSON save.
Conversation and runtime-state saves remain separate. Both Infinity builds return from
the sender when the in-process channel accepts a message. The experiment exercised process
restart on a running kernel. Device power-loss recovery requires a different test.

## Preparing the histories

The initial SD-card preparation was timed once for each native runtime. It completed
2,432 turns and parked the remaining 128 tool calls. Both Infinity resume builds reused
the native Infinity preparation.

- **Wakefold** took 469.39 s, with idle RSS of 9.1 MiB and 41.5 MiB of open state.
- **Infinity native JSON** took 47.04 s, with idle RSS of 35.7 MiB and 9.4 MiB of open state.

## Reproducing the comparison

Build the [matched benchmark adapters](README.md) and the file-sync variant using the
instructions in that guide. Prepare each native engine with `BENCH_AGENTS=128`,
`BENCH_TURNS=20`, `BENCH_WAVE=16`, and `BENCH_PHASE=prepare`. Use
`BENCH_DELIVERY=burst16` for Wakefold and `BENCH_INFINITY_STORE=json` for Infinity.
For each resume, copy the saved state after the preparer exits, including SQLite's WAL,
and set `BENCH_PHASE=resume`. Run with `BENCH_WAVE=16` and `BENCH_WAVE=1`. For
Wakefold use `BENCH_DELIVERY=burst16` and `BENCH_DELIVERY=sequential`, respectively.
Reuse the engine's external handoff file in each resume process.
