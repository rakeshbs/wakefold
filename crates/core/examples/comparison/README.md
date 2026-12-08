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
end of each run reports state space after closing the runtime. Infinity's
embedded in-memory stores contribute to RSS. Wakefold's SQLite files reside
on the filesystem containing `BENCH_STATE`.

Build Wakefold from the repository root on Linux.

```sh
cargo build --locked --release -p wakefold --example agent_comparison
```

Build Infinity by copying the adapter and the same fixture into a checkout of
`https://github.com/hydro-project/infinity` at revision
`ade70feeaaca629edb79fdc93a1c03346ccd31f9`. Set `INFINITY_CHECKOUT` to that
checkout's path and run these commands from the Wakefold repository root.

```sh
example="$INFINITY_CHECKOUT/crates/infinity-agent-core/examples/agent_comparison"
mkdir -p "$example"
cp crates/core/examples/comparison/infinity.rs "$example/main.rs"
cp crates/core/examples/comparison/fixture.rs "$example/fixture.rs"
cargo build --manifest-path "$INFINITY_CHECKOUT/Cargo.toml" --locked --release \
    -p infinity-agent-core --example agent_comparison
```

For each run, set `BENCH_STATE` to a fresh empty directory. Run the two
binaries separately with identical `BENCH_AGENTS`, `BENCH_TURNS`, and
`BENCH_WAVE`. Their defaults are 128 agents, 20 turns, and 16 agents per wave.
Set `BENCH_RESERVE_KIB` to the amount of space to leave free on the chosen
filesystem. The default is 24,576 KiB. For Wakefold, repeat with the state
directory on a different filesystem to measure its impact on latency.
