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
commit-to-driver interval was 207 ms. In that build the idle scheduler polled for writes from
other connections with a maximum delay of 250 ms. [Scheduler](../../src/scheduler.rs)

## Waking the scheduler after commit

Wakefold at `a852d1c` signals the scheduler when a writer in the same process commits a
tool result. The scheduler still reads SQLite on startup and polls for writes from
other processes. The comparison used the previous polling build as its control. Both
used group commit, foreground checkpoints and SQLite WAL with `synchronous=FULL`.

Each run restarted from a fresh ext4 SD-card copy of the same 128-agent snapshot.
The preparer exited with code 73 while the database was open. The figures are medians
of three trials per build and wave size, with the run order varied between trials.
Receipt measures submission to acknowledgement by the writer. Resume measures
submission to the next scripted model call. Wall time covers all 128 completions.

| Results per wave | Scheduler | Receipt p95 | Resume p50 | Resume p95 | Wall time |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Polling | 30.2 ms | 257.8 ms | 269.5 ms | 43.73 s |
| 1 | Notify after commit | 31.2 ms | 53.1 ms | 70.5 ms | 18.06 s |
| 16 | Polling | 1,497.5 ms | 819.2 ms | 2,233.9 ms | 13.91 s |
| 16 | Notify after commit | 1,170.2 ms | 724.2 ms | 2,082.4 ms | 12.72 s |

Single-result p95 ranged from 265–271 ms with polling and 67–79 ms with notification.
For bursts the corresponding ranges were 2.19–2.28 s and 2.06–2.26 s. A separate process
reopened each timed database and verified all 2,560 tool results and 2,560 final replies.

In separate single-result traces, the median time from the writer's commit marker to
driver start fell from 207.5 ms to 2.3 ms. This interval was measurable for 127 of
128 results in each build. For the other result the scheduler had already seen the
committed row and started the driver before the writer logged its marker.
The result at total p95 in the notification trace took 78.3 ms. It spent 35.6 ms
from submission to the commit marker, 2.1 ms getting the driver started and 40.6 ms
opening the journal, restoring the run and entering the model.

## Why burst receipts sometimes take a second

The previous 1.17 s burst p95 came from three uninstrumented runs on one saved
history. We repeated the experiment on two newly prepared histories with the same
128 agents and 20 turns, one made by each scheduler build. Across three uninstrumented
trials per history, the current build's receipt p95 ranged from **89 to 98 ms**.
The original burst trials have aggregate timings only.

Separate traces timed queueing, SQLite write-lock acquisition, applying a batch,
commit, and receipt delivery. On the two fresh histories, the five foreground SD-card
trials with filesystem tracing had receipt p95 values from 86 to 412 ms. In the
412 ms sample, 353 ms went into syncing the write-ahead log (WAL). The two RAM
filesystem controls gave p95 values of 32 and 33 ms. Tracing changes thread scheduling
and batch sizes, so the uninstrumented runs above serve as the performance baseline.

To test whether a checkpoint could cause a longer stall, we advanced a disposable
copy's WAL from 479 to 995 frames with repeated writes of the existing SQLite schema
version. Its agent data stayed identical. The next burst crossed SQLite's default
1,000-frame checkpoint threshold. A checkpoint copies committed pages from the WAL
to the main database file. All trials used `synchronous=FULL`.

| Result writer on the same near-threshold copy | Receipt p95, trial 1 | Receipt p95, trial 2 |
| --- | ---: | ---: |
| Normal automatic checkpointing | 638.3 ms | 962.6 ms |
| Automatic checkpointing disabled only on the result writer | 95.8 ms | 152.5 ms |

In the 962.6 ms trace, the first burst split into transactions of 2 and 14 results.
The first spent **641 ms** syncing the main database. The p95 result belonged to the
second transaction. It spent 677.1 ms queued, 0.3 ms acquiring the write lock,
25.0 ms applying the transaction's changes, 260.0 ms committing and 0.2 ms receiving
the acknowledgement. Its commit included a **223 ms** main-database sync and 31 ms
of WAL syncs. All 16 receipts in that wave took over 500 ms. In the diagnostic
variant, other connections still performed checkpoints and each receipt still waited
for its durable WAL commit. Every trial reopened the database and checked all
2,560 tool results and final replies.

These measurements establish a mechanism for the earlier long tail. Its exact
breakdown cannot be recovered from the original aggregate timings.

## Grouped and individual receipts with scheduler notifications

Both uninstrumented builds used the scheduler at `a852d1c` and received 16 results
concurrently. The single-result build changed only the writer's `MAX_BATCH` from
16 to 1. Both used fully synchronous WAL commits and automatic checkpoints on the
same Pi 3 SD card. Each trial started with a fresh copy of the indicated snapshot.
The order of the two builds was reversed for the second trial on each snapshot.

| Starting snapshot | Results per transaction | Receipt p95, trial 1 | Receipt p95, trial 2 |
| --- | --- | ---: | ---: |
| Earlier preparer, as saved | Up to 16 | 386.4 ms | 117.8 ms |
| Earlier preparer, as saved | 1 | 614.3 ms | 607.5 ms |
| WAL positioned at 995 frames | Up to 16 | 635.4 ms | 652.3 ms |
| WAL positioned at 995 frames | 1 | 2,152.7 ms | 1,989.5 ms |

The grouped writer drains the results already available and starts the transaction
immediately, including when only one result is ready. Multiple receipts can share
one slow sync. Individual commits make queued results wait for each preceding
transaction's sync. All eight trials verified the 2,560 durable tool results and
2,560 final replies after reopening the database.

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

Use the Wakefold commits identified in each experiment to reproduce its measurements.
The result-writer experiments use the delivery modes present in those revisions.

Build the [matched benchmark adapters](README.md) and the file-sync variant using the
instructions in that guide. Prepare each native engine with `BENCH_AGENTS=128`,
`BENCH_TURNS=20`, `BENCH_WAVE=16`, and `BENCH_PHASE=prepare`. Use
`BENCH_DELIVERY=burst16` for Wakefold and `BENCH_INFINITY_STORE=json` for Infinity.
For each resume, copy the saved state after the preparer exits, including SQLite's WAL,
and set `BENCH_PHASE=resume`. Run with `BENCH_WAVE=16` and `BENCH_WAVE=1`. For
Wakefold use `BENCH_DELIVERY=burst16` and `BENCH_DELIVERY=sequential`, respectively.
Reuse the engine's external handoff file in each resume process.
