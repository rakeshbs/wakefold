# Matched Wakefold and Infinity benchmark

Both adapters use `fixture.rs` for the model replies, tool calls, tool results,
workload sizes, and measurements. Each agent completes 20 user turns by
default. Each turn consists of a scripted model reply with a tool call, an
externally delivered tool result, and a second scripted model reply. The
adapters verify the number of previous user prompts and the tool-result text
seen by the model. They use the runtimes' regular admission and resume paths.

Within each wave, the host waits until every tool is pending. After the same
25 ms hold, it delivers the results in the same order. Resume latency begins
immediately before each result submission and ends at entry to the responding
model. It includes queueing, any storage writes on delivery, and history
loading. The 25 ms hold precedes the measurement. The model and tool are
simulated locally.

Each wave reports idle process RSS, peak process RSS, and allocated state
space from `du -sk`, including open SQLite sidecars. On Linux with glibc both
adapters trim unused allocator pages before taking the idle RSS sample. The
end of each run reports state space after closing the runtime. Wakefold uses
SQLite. Infinity defaults to the daemon's native conversation and state
stores, which save per-thread JSON files and keep loaded histories in
memory. Both write beneath `BENCH_STATE`. Set `BENCH_INFINITY_STORE=memory`
to use Infinity's embedded in-memory stores in the uninterrupted run.

Build Wakefold from the repository root on Linux.

```sh
cargo build --locked --release -p wakefold --example agent_comparison
```

Build Infinity by copying the adapter and the same fixture into a checkout of
`https://github.com/hydro-project/infinity` at revision
`ade70feeaaca629edb79fdc93a1c03346ccd31f9`. Set `INFINITY_CHECKOUT` to that
checkout's path and run these commands from the Wakefold repository root.

```sh
example="$INFINITY_CHECKOUT/crates/infinity-daemon/examples/agent_comparison"
mkdir -p "$example"
cp crates/core/examples/comparison/infinity.rs "$example/main.rs"
cp crates/core/examples/comparison/fixture.rs "$example/fixture.rs"
cargo build --manifest-path "$INFINITY_CHECKOUT/Cargo.toml" --locked --release \
    -p infinity-daemon --example agent_comparison
```

The pinned Infinity daemon writes thread history and runtime state with
`std::fs::write`. For a separate measurement of synchronous file saving, build
a second binary in a disposable copy of the same checkout with the benchmark
adapter installed. From the Wakefold repository root, run

```sh
patch_file="$PWD/crates/core/examples/comparison/infinity-file-sync.patch"
git -C "$INFINITY_SYNC_CHECKOUT" apply "$patch_file"
cargo build --manifest-path "$INFINITY_SYNC_CHECKOUT/Cargo.toml" --locked --release \
    -p infinity-daemon --example agent_comparison
```

This experimental build writes a temporary JSON file in the destination
directory, syncs the file, replaces the destination, and syncs its directory
on each save. A save covers one file. History and runtime state still have
separate save operations. Both Infinity builds accept deliveries through the
local runtime's in-memory input channel. Use time to the next model call as
the comparable latency metric across runtimes.

For each run, set `BENCH_STATE` to a fresh empty directory. Run the two
binaries separately with identical `BENCH_AGENTS`, `BENCH_TURNS`, and
`BENCH_WAVE`. Their defaults are 128 agents, 20 turns, and 16 agents per wave.
Set `BENCH_RESERVE_KIB` to the amount of space to leave free on the chosen
filesystem. The default is 24,576 KiB. For Wakefold, repeat with the state
directory on a different filesystem to measure its impact on latency.

## Process restart

[Pi 3 results for Wakefold, native Infinity, and file-synced Infinity](pi3-durable-restart.md)

Set `BENCH_HANDOFF` to a new file in a directory outside `BENCH_STATE`.
The harness uses that file to hold the external tool deliveries. Each
adapter uses its own handoff file and state directory.

Run the selected binary with `BENCH_PHASE=prepare`. It completes every turn
up to the last one, submits the final tool calls, writes their delivery
information to the handoff file, and exits with status 73 before closing
its stores. Run the same binary a second time with `BENCH_PHASE=resume`
and the same settings. The fresh process reopens the stores and submits
the pending results in the original waves. Both adapters check the restored
user history, pending tool call, result text, and number of completions.

```sh
status=0
BENCH_PHASE=prepare "$BENCH_BINARY" || status=$?
test "$status" -eq 73 || exit 1
BENCH_PHASE=resume "$BENCH_BINARY"
```

The two phases report resume latency separately. The preparation phase
measures warm turns with the earlier tool deliveries. The resume phase
measures the final delivery for every agent after process restart. Its
latency clock still starts at each submission. Storage samples cover the
runtime's own files. The handoff file models a separate tool sender that
survives the process restart, and the test stops each process after its
pending tool calls have been recorded.

For a matched comparison of Wakefold's SQLite checkpoint modes, use the same
binary and a fresh copy of the prepared database and WAL for each resume.
Set `BENCH_CHECKPOINTS=foreground` (the default) or
`BENCH_CHECKPOINTS=background`. Both modes use fully synchronous commits.
Alternate their order on the same storage device and sample the WAL during
each run to compare peak storage as well as resume latency.
The daemon enables this same worker when its JSON configuration contains
the top-level setting `"background_checkpoints": true` at startup.

For Wakefold result-writer comparisons, set `BENCH_DELIVERY=sequential` to
await each durable receipt before submitting the next result. Set
`BENCH_DELIVERY=burst16` for up to 16 outstanding receipts. These modes use a
sender independent of the scheduler and also report submission-to-receipt
latency (`ack`). Keep `BENCH_WAVE=16` for both modes. Leaving `BENCH_DELIVERY`
unset uses the original synchronous fixture for comparisons with Infinity.

## Profiling Wakefold resume

Set `BENCH_PROFILE=1` during Wakefold's resume phase to collect timing events
for result submission, scheduler dispatch, journal access, and model entry.
The harness buffers the events and writes them after the measured workload.

```sh
BENCH_PROFILE=1 BENCH_PHASE=resume "$BENCH_BINARY" > resume.log
python3 crates/core/examples/comparison/summarize_resume.py resume.log
```

The summary shows percentiles per stage and the stage breakdown of the actual
p95 result. To compare storage or delivery wave sizes, clone the prepared state
after the preparer has exited. Preserve the database and its WAL in each copy,
reuse the handoff file, and resume one copy per trial. Changing `BENCH_WAVE`
during resume changes the number of results submitted together.

## Raspberry Pi 3 group commit, 2026-12-09

The single-commit control (`6ba8716`) and group-commit build (`e1e6cc8`) used
the same asynchronous sender and SQLite writer thread. Each fresh process resumed
a copy of the same database and WAL on the Pi 3 Model B's ext4 SD-card partition.
The snapshot held 128 agents with 19 completed turns and a pending tool call on
turn 20. Each trial delivered the same 128 results in waves of 16 and verified
the restored history, result payload, final reply, and all 2,560 completed turns.

Both builds used SQLite WAL with `synchronous=FULL` and foreground checkpoints.
Each figure below is the median of four trials per build and delivery mode, run
in counterbalanced order. The p95 figures cover the time from result submission
to durable acknowledgement or entry to the next scripted model call. Elapsed
time covers the full resume phase, including the fixture's hold and settle times.

- **Sequential.** Durable acknowledgement p95 went from 0.253 s to 0.224 s. Model resume p95 went from 1.44 s to 1.48 s (trial ranges 1.37–1.57 s and 1.37–1.52 s). Elapsed time went from 17.20 s to 17.32 s.
- **Bursts of 16.** Durable acknowledgement p95 went from 2.351 s to 0.093 s. Model resume p95 went from 3.23 s to 2.30 s (trial ranges 3.19–3.57 s and 2.15–2.36 s). Elapsed time went from 17.37 s to 14.00 s.

Separate instrumented runs counted successful sync calls on the SQLite WAL
across the whole resume process. Sequential delivery used 460 and 463 calls
in the control and group builds. Bursts used 463 and 279, respectively.

On the same SD card, a separate process exited immediately after acknowledging
16 deliveries. Reopening the database and retrying those IDs preserved each
original payload, with one wake and one completion per run. Injecting a SQLite
error on the second matching wait rolled back the entire group. Retrying the
group after clearing the error recorded both results once.
