# Store performance budgets

Run the release-mode gate on Linux.

```sh
cargo bench --locked -p fell --features bench-store --bench fell-bench
```

The benchmark builds a fresh SQLite mailbox of 100,000 distinct messages through `Store::apply_delta`. It uses synthetic threads of 1–80 messages, Sent/list copies, labels and text bodies of 0.5–20 KB. The fixture writer defers FTS updates until all copies are stored, then uses the store's normal rebuild to create the index and restore its triggers. Leave room for the database and its WAL under `$TMPDIR`. Measurements open fresh connections, and the writer runs in a child process so its allocations are outside the RSS measurement. An exclusive embedding-worker lock keeps the fixture idle during measurement.

The suite reports wall-clock p50 and p95 using nearest rank, with 31 samples per latency row by default. The first page and mid-folder cursor window each fetch 100 Inbox rows. Each window gets 10 untimed reads followed by 101 timed reads on the measurement connection. Its p95 is the sixth-slowest sample, so up to five slow outliers can exceed the limit without failing the row. The conversation benchmark warms 20 distinct 50-message threads on the measurement connection, then times five full cycles (100 samples). It calls the same read, body-state lookup and initial presentation code as the app. Timing stops before GPUI layout and paint or asynchronous HTML preparation. Store open creates a new connection over the seeded file with the OS page cache intact. RSS is sampled after the first open, after the first page, and after sequentially opening 20 threads while retaining the current conversation and the first page.

Keyword search runs all five query shapes with hybrid ranking disabled. If pinned MiniLM files are installed in Fell's model directory or in `$FELL_BENCH_MODEL_DIR`, the suite also measures hybrid ranking with real local query inference and 100,000 seeded vectors. It embeds the fixture's topic prefixes and adds deterministic jitter to their vectors to keep vector setup bounded. This models query cost and vector cardinality. The suite reads model files from local disk and reports a skip when the default installation is absent. CI sets `FELL_BENCH_INSTALL_MODEL=1` and passes an explicit model root. The benchmark calls Fell's installer in a child process before seeding, and a model setup or verification failure fails the job. To exercise the same hybrid benchmark locally, use `fell embeddings install` and set `FELL_BENCH_MODEL_DIR` to the model root reported by Fell.

## How the gate decides

Each row has two thresholds in [`budgets.toml`](budgets.toml).

- **Fail above.** A product target: the scope budgets in [docs/scope.md](../docs/scope.md) for threads, keyword search and memory, and 5 ms for a 100-row folder page, which leaves the rest of the 8 ms key-to-frame budget for layout and paint. Hybrid search is the exception: it fails at twice its 150 ms target (see below). A row above its fail limit fails the job. Hosted runners measure 2.5× or more below every store limit, and about 1.7× below the hybrid limit on the slowest MiniLM path seen, so a failure means Fell got slower, not that the runner did.
- **Watch.** A hosted-runner reference value plus 20%. A row above it is marked **Watch**, gets a GitHub warning annotation, and is listed under the table, but the job passes. Hosted runner CPUs differ by more than 20% (an AMD EPYC 7763 runner measured the Inbox middle page at 0.93 ms where Intel Xeon 8573C runners measure 0.62–0.66 ms), so a tight reference can only be a hint. Look at Watch rows when a PR touches the store, search, or presentation code.

The gate used to fail at the reference values. It flaked on runner hardware again and again (#220, #228, #247, and #278), so only product targets fail now. Store open is informational because the 300 ms product budget also covers app startup and rendering. The job publishes the table before returning a failure.

Reference measurements come from the original `ubuntu-latest` (Ubuntu 26.04 x64) calibration at commit `422d92a`, and hybrid measurements from the optimized hosted run linked below. [Calibration job](https://github.com/predmore/fell/actions/runs/44645540660/job/135987038248)

| Metric | Hosted Ubuntu p95 or RSS | Watch (reference + 20%) | Fail above |
| --- | ---: | ---: | ---: |
| Folder page p95 | 0.568 ms | 0.90 ms | 5 ms |
| 50-message thread p95 | 2.404 ms | 3.60 ms | 16 ms |
| Keyword search p95 | 19.285 ms | 30.00 ms | 50 ms |
| RSS | 13.365 MB | 21.60 MB | 250 MB |
| Hybrid search p95 per query | 14.862–16.633 ms | 150 ms | 300 ms |
| MiniLM graph p95 per query | 4.098–6.441 ms | 72 ms | — |
| Hybrid residual p95 difference per query | 9.474–11.250 ms | 90 ms | — |

- **Hybrid search.** The product target is 150 ms, which is the Watch value. The fail limit is twice that because some hosted CPUs take a MiniLM path about 30× slower than others and measured 172–179 ms end to end with no change to Fell ([Issue #228](https://github.com/predmore/fell/issues/228), [Issue #237](https://github.com/predmore/fell/issues/237)). The graph and residual rows only watch. Warm every query and its graph input, then collect 31 end-to-end and 31 standalone MiniLM samples per query. Hybrid setup time covers model load, vector seeding and search warmup. The report counts queries whose end-to-end p95 exceeds the 150 ms product target. [Optimized hosted job](https://github.com/predmore/fell/actions/runs/44856382153/job/136701473396)
- **CPU diagnostics.** Every report starts with the CPU model, logical CPUs, runtime x86 feature flags (avx, avx2, fma, f16c, avx512f), tract's thread count and the matrix kernels in the optimized MiniLM graph. Check them first when a row is marked Watch.

CI builds the benchmark executable in a prerequisite job and passes it to the budget job from the same run. The suite itself takes under ten minutes. Both jobs have extra time and apt retries because a slow Ubuntu mirror once took 20 minutes to install build dependencies.

## Verify the regression gate

In a detached local worktree, run the command above with the checked-in budgets. To check paging, temporarily add `std::thread::sleep(std::time::Duration::from_millis(6));` at the entry to `Store::folder_page` in `crates/fell-core/src/store.rs` and rerun. Both Inbox latency rows should fail. A 0.5 ms sleep should mark them Watch and still pass. Restore paging before running the search checks below.

Local aarch64 runs can exceed the 21.60 MB RSS watch value. That marks the RSS rows Watch and does not fail.

To check search, temporarily add these delays at the entry to `Store::search_with` in `crates/fell-core/src/store.rs` and rerun.

```rust
if !options.semantic
    && query == "warranty from:p10@bench.test in:inbox has:attachment after:2023-12-01"
{
    std::thread::sleep(std::time::Duration::from_millis(60));
}
if options.semantic && query == "in:Archive budget meeting" {
    std::thread::sleep(std::time::Duration::from_millis(300));
}
```

The keyword text-and-operators row and the filtered hybrid row should fail. A thread-read delay over 16 ms should fail that row. Remove the temporary worktree after the checks.

## Replay the inbox

Build the release app and seed the same synthetic mailbox used by the store benchmark. The database path for `--seed` must be new.

```sh
cargo bench --locked -p fell --features bench-store --bench fell-bench -- --seed /tmp/fell-100k.db
cargo build --locked --release -p fell --bin fell
python3 bench/inbox-replay.py target/release/fell /tmp/fell-100k.db /tmp/fell-ui-run
```

The replay needs Python 3, `xvfb-run`, Xvfb, xauth, xdotool, and Weston with its X11 backend and kiosk shell. Fell also needs a working Vulkan driver. The script starts a fresh X server and nested Wayland compositor, backs up the fixture into a disposable store, and uses separate XDG directories. Once Fell confirms it opened the store, the script sends 200 `j` keys, opens the conversation, scrolls with `Ctrl-d`, returns to the list, archives, and undoes. Add `--search` to send `/` and five query characters. The new output directory keeps the trace and both process logs. The fixture must be quiescent: no process may have it open, and it must be fully checkpointed, as `--seed` leaves it. The script reads it with SQLite's immutable mode, which takes no lock and ignores frames still in the WAL, so it refuses a fixture whose `-wal` file holds frames.

Startup is measured from entry to Fell's `main`. The trace reports window creation, first CPU paint, the first painted folder page, and the first confirmed Wayland presentation of each relevant stage. Presentation can be unavailable when the compositor lacks `wp_presentation` or uses an unsupported clock. The replay prints sample coverage, discarded feedback requests, and nearest-rank p95 for CPU paint and compositor presentation. Keyboard timing begins at the inbox handler. The synthetic store backup warms the OS page cache, and the nested compositor measures its own output.

For a standalone budget check, pass `--ci-factor FACTOR`. The command requires complete presentation feedback and fails when usable inbox presentation exceeds `300 ms × FACTOR` or key-to-presentation p95 exceeds `8 ms × FACTOR`. Use a native Wayland session with `fell --trace` for supported-hardware measurements.

### Inbox replay in CI

**100k-message inbox replay budgets** runs on PRs and pushes to `main`. CI builds the candidate and its fixture seeder in the shared performance benchmark job and builds the baseline release app in parallel. The baseline is the first parent of the tested PR merge or the previous `main` tip on a push. The replay job seeds one 100,000-message mailbox and runs the baseline and candidate in sequence on the same worker. Each replay gets a fresh profile, a private copy of the fixture, and a separate Weston session. Both releases need to be able to open the fixture produced by the candidate seeder.

The workflow selects Mesa's Lavapipe Vulkan driver. The `--software-ci` profile uses a 480 × 360 Weston viewport under Xvfb with Pixman, two Lavapipe raster threads, immediate presentation, and reduced motion. It spaces the 200 `j` keys 125 ms apart. Before each measured launch, a separate demo process primes Mesa's shader cache.

The candidate must present the usable inbox within **1,800 ms**. Overall key-to-presentation p50 can increase by at most **12 ms** over the baseline and must stay within **48 ms** in absolute terms. The absolute p95 ceiling is **96 ms**. On the two 9V74 failures in #435, presentation p95 reached 55.9 and 57.5 ms while p50 stayed between 32 and 33 ms. [#398 run](https://github.com/predmore/fell/actions/runs/46224704031), [#422 run](https://github.com/predmore/fell/actions/runs/46229115516)

The CI workload repeats conversation open, scroll and close, archive and undo, Sent and Inbox switches, and search seven times. Both traces must cover all 319 keys in order. For each of these actions, the replay subtracts the baseline latency at each matching occurrence and takes the median of those differences. It fails above **+10 ms** for conversation open and **+15 ms** for the other repeated actions, including opening search, typing each query character, and ending search. Pairing by occurrence accounts for differences such as conversation size. Overall p50 covers the navigation stream, and the `g` chord prefixes count toward aggregate coverage and latency. The reported timings cover the first presentation after each key. Folder and search results can load asynchronously after that frame.

Five clean pairs passed on hosted workers with the original workload, with p50 deltas from −0.25 to +0.17 ms. The EPYC 9V74 pair measured 32.52 ms at baseline and 32.69 ms for the candidate. Both throwaway 30 ms `j` stall jobs failed on the relative check with complete presentation feedback. Their p50 changed from 29.25 to 63.54 ms and from 29.61 to 63.57 ms. [Clean validation](https://github.com/predmore/fell/actions/runs/46230953094), [navigation fault-injection proof](https://github.com/predmore/fell/actions/runs/46230953297)

Across 14 archived clean pairs with the 319-key workload, the median paired change for conversation open ranged from −7.20 to +5.17 ms. The largest increase among the other actions was +6.77 ms. A throwaway 30 ms Enter stall raised the paired open median by +19.52 to +26.48 ms across ten jobs. Combining the clean timing differences with the observed fault increments by occurrence produced 112 synthetic cases. The weakest of those had a +12.92 ms open median. The highest clean p95 was 43.79 ms. The paired replays took about two minutes. [Expanded workload calibration](https://github.com/predmore/fell/actions/runs/46232958091), [matched fault injection](https://github.com/predmore/fell/actions/runs/46233302675), [PR replay](https://github.com/predmore/fell/actions/runs/46233461989), [fresh hosted validation](https://github.com/predmore/fell/actions/runs/46234916013)

To reproduce the comparison, run the baseline with `--software-ci --search --repeat-actions`, then run the candidate on the same fixture with `--software-ci --search --baseline-trace /path/to/baseline/trace.jsonl`. For a fault check, build the candidate with a 30 ms sleep for each Enter at the start of `Inbox::on_key_down`, immediately after the trace timer starts.

The job uploads both JSONL traces and process logs as `fell-inbox-replay`, including on budget failures. Native Wayland measurements on supported hardware are tracked by [#83](https://github.com/predmore/fell/issues/83).

### Headless Sway feedback

On Sway 1.11 with Pixman and Lavapipe, several buffer commits can be discarded before a later one is presented. The trace uses the compositor's timestamp on that later scene for the keys it covers. In the 640 × 480 hosted FIFO calibration with four Lavapipe threads, all 211 keys had presentation samples alongside 1,680 discarded feedback requests. One presentation covered 76 keys. The resulting p95 was 8,613 ms. The Weston run in the same calibration returned all 211 samples with zero discards. [Paired calibration](https://github.com/predmore/fell/actions/runs/46204004109)

In a local headless Sway demo run, all 100 completed feedback requests attached to a Mesa buffer commit. GPUI's frame-completion commit followed the buffer commit. Sway discarded 52 requests and presented 48. In a single-key run, a screenshot request that began 31 ms before the compositor timestamp showed the first row selected. The request that began 43 ms after it showed the second row selected. The hosted 100k-message replay uses Weston for its presentation gate. [Protocol trace and screenshots](https://github.com/predmore/fell/tree/ux-evidence/358)

To inspect a Sway run's ordering, add `WAYLAND_DEBUG=client` to the environment for the [calibration replay](https://github.com/predmore/fell/blob/44772b9/bench/inbox-replay.py). Match each `wp_presentation.feedback` request to the next `wl_surface.commit` for its surface, then match its feedback object to `presented` or `discarded`. Wayland can recycle feedback object IDs after completion.
