# Time to the first changed output

The dashboard displayed a one-line label edit in a median of 40 ms.
With 8,000 extra functions in another file it took 48 ms. Putting
those functions in the edited file raised the median to 196 ms. All 64
timed saves produced the correct label in the original process within
300 ms.

These are warm edits on one Linux machine. The demo draws text and the
extra functions are generated arithmetic. First builds, rendering a large
scene and changes that require a new host are outside this comparison.

## Save to visible output

Each cell gives the median and full range in milliseconds for 16 measured
edits after two warmups. These runs used Recast `6d88dd4` and a warm
incremental `cargo run` of the same program. Each save changed only
`view::title`. The last column describes a separate operation that runs
the edited app in a private process from a live checkpoint.

| Extra functions | Live save | Cargo run | Checkpoint preview |
| --- | ---: | ---: | ---: |
| None | 40.1 (34.8–48.8) | 60.7 (57.6–66.2) | 34.2 (33.4–35.3) |
| 800 in another file | 41.1 (35.9–47.8) | 76.7 (73.3–79.0) | 36.1 (34.4–37.7) |
| 8,000 in another file | 48.2 (43.0–51.8) | 241.4 (235.3–248.7) | 49.8 (47.5–50.7) |
| 8,000 in the edited file | 195.6 (185.9–270.5) | 410.4 (401.8–627.9) | 201.8 (194.7–236.5) |

The timer starts at an atomic rename and stops at the first matching
output. This includes event delivery, batching, parsing, compilation,
activation and the next call into the edited code. The Cargo arm includes
launching the new executable. The watcher separately reported medians of
30, 31, 35 and 186.5 ms to prepare and install the revision.

### CPU time per operation

| Extra functions | Live save | Cargo run | Checkpoint preview |
| --- | ---: | ---: | ---: |
| None | 20 (10–30) | 63.3 (60.8–69.5) | 18.2 (17.5–18.7) |
| 800 in another file | 20 (0–30) | 80.9 (76.8–83.3) | 19.9 (18.6–21.0) |
| 8,000 in another file | 20 (10–30) | 241.8 (238.1–249.0) | 32.8 (31.8–33.3) |
| 8,000 in the edited file | 170 (150–250) | 432.8 (423.7–646.1) | 183.6 (177.0–209.9) |

A large unchanged module can reuse its host index. An edited file still
has to be parsed. Keeping unrelated code in separate modules made the
largest difference here. Compared with Cargo, median wall time fell by
34%, 46%, 80% and 52%. Elapsed time and CPU cleared the preset 10%
threshold in all four comparisons (p = 0.00004 each).

A separate process trace on the 8,000-function split workload showed
roughly 21–26 ms inside the revision compiler and linker. Warm Cargo
builds spent more than 200 ms in the compiler for the application. In the
single-file workload, parsing the edited file accounts for much of the
additional latency. The check comparison below isolates the cost of
repeating that work.

Raw samples cover the [dashboard and separate modules](measurements/local.json)
and the [large edited file](measurements/local-large-file.json).

## Working against a local Git branch

The two release binaries each followed a separate local `main`. For each
change, the harness checked a staged edit, ran a private preview from
the live checkpoint, then advanced the branch. It verified the function
name, accepted commit, output and process ID. Every preview walked from
position 49 to 51 and changed the volume from 81 to 5. The live app
remained at 49 with volume 81 on the same menu page.

Timing starts at command invocation. Merge timing starts at the local
Git ref update, after commit creation, and ends at the changed output.
Fetching a remote branch and merging conflicting source files are
outside that interval.

### Sharing active changes with checks

Previously, a check parsed both the last accepted source and the worker's
candidate. Storing the active function overrides with each accepted
snapshot removes the first parse. On the workload with 8,000 extra
functions in the edited file, the median check took **43% less time**
and consumed **44% less CPU** (p = 0.00004 for each comparison).
The slowest check took 189.1 ms on the new build.

| Operation | `6d88dd4` wall, ms | `e6e77bd` wall, ms | Median CPU, ms |
| --- | ---: | ---: | ---: |
| Worktree check | 320.7 (310.9–325.7) | 182.9 (181.0–189.1) | 311.6 → 175.0 |
| Checkpoint preview | 199.5 (196.9–205.4) | 196.4 (193.0–206.2) | 182.1 → 178.5 |
| Branch update | 195.9 (190.1–204.6) | 184.4 (174.4–188.3) | 170.9 → 150.7 |

The preview and branch update differences in wall time were both below
the 10% threshold. On the later build, the watcher reported a median
170.5 ms to prepare and install the change. Peak sampled host CPU
activity was 11.1%. [All 96 observations](measurements/follow-active.json)
include separate measurements of CPU and wall time.

### Earlier comparison of module reuse

A separate experiment compared `ad57d2e` with `6d88dd4`. That change
made the host index available to checks and previews. Each pair below
reports the earlier and later median in milliseconds.

| Workload | Check | Preview | Branch update |
| --- | ---: | ---: | ---: |
| [Dashboard](measurements/follow-small.json) | 25.2 → 24.3 | 36.1 → 35.4 | 42.7 → 45.1 |
| [8,000 in the edited file](measurements/follow-large-file.json) | 441.6 → 328.8 | 335.2 → 202.2 | 199.6 → 200.3 |

The small dashboard saw no 10% change. Its branch update was 5.5% slower
(p = 0.0036). In the large file both check and preview improved
(p = 0.00004 each), with no clear change to branch update time (p = 0.75).
The [separate 8,000-function module run](measurements/follow-busy.json)
verified the expected outputs but overlapped another compiler workload.
Host CPU activity reached 94.6%, above the preset 80% cutoff. Its timing
comparison is inconclusive. The runs are independent and were kept separate.

## Session growth and idle time

A Linux stress run on `e6e77bd` applied 512 valid changes to the label.
Before each group of eight edits, the harness introduced a missing name.
The watcher rejected all 64 errors and kept the previous revision active.
On the 513th valid edit, the watcher reported the session limit. The app
still accepted movement with the previous label, menu and volume intact.
Exiting removed the session directory.

| Sample | Start | After 512 updates |
| --- | ---: | ---: |
| App resident memory | 5,088 KiB | 14,432 KiB |
| Watcher resident memory | 6,872 KiB | 7,256 KiB |
| Session files | 12 | 12 |
| Latest successful status | 219 bytes | 235 bytes |
| Watcher output redirected to a file | 79 bytes | 79 bytes |

Recast retains loaded code while callbacks and active frames may still
reference it. Larger changes can consume more memory. Save state and
relaunch to reclaim it. Status is replaced on each update. Application
logs remain the application's responsibility.

In a separate idle observation with 8,008 ready functions, the watcher
used about 20 ms of CPU over 25 seconds and occupied 26,064 KiB. The
dashboard used 40 ms. No session file changed. These are single-run
observations on Linux. [Recorded samples](measurements/session.json)
include the interval checkpoints.

## Method and reproduction

- Ryzen 9 9950X3D, 32 logical CPUs, Linux 7.3.6 x86-64, Rust 1.98.1,
  mold 3.0.0 and sccache 0.19.0. The demo uses the development profile
  with debug information off. Desktop processes were active.
- The [save harness](../tools/measure.py) and [Git harness](../tools/measure_follow.py)
  alternate the two arms in ABBA order. Both use two warmups and 16
  observations per arm. Each local preview series follows its save series.
  Host CPU samples are taken roughly every 10 ms. The busiest measured
  local save or preview interval reached 29.8%.
- The 10% median difference threshold and two-sided permutation
  Mann–Whitney tests at 5% used 49,999 permutations with seed 351. These
  are per-comparison results on repeated edits within sessions. Sessions
  share hardware and caches, so the results describe these workloads.
- Linux process counters cover the watcher, the live app and their
  reaped compiler children. A 10 ms tick makes small CPU differences
  imprecise. Zero means the counters did not advance in the interval.
  Other commands use child resource usage. The Git update also counts
  the Git child. CPU figures exclude separate cache services and time
  between edits. Use the CPU figures to compare the same operation.
- The raw data contain the release binary hashes for later runs. The
  first local and busy Git runs predate that output field. They used
  the same builds as the large-file runs in their respective comparisons.

On Linux, run the following at the repository root with the pinned
toolchain. The measurement scripts use the Python standard library and
temporary copies of the demo. Build each baseline from its named commit
and keep the executable outside the target directory before rebuilding.
For the last Git comparison use `6d88dd4` as the baseline and `e6e77bd`
as the current release.

```sh
cargo build --release --locked --bin cargo-recast
python3 tools/measure.py --rules 0 800 8000 > local.json
python3 tools/measure.py --same-file --rules 8000 > local-large-file.json
python3 tools/measure_follow.py --baseline /path/to/earlier/cargo-recast \
  --same-file --rules 8000 > follow.json
```

The [initial experiment](early-measurements.md) measured a previous
implementation on the small and 800-function cases.
