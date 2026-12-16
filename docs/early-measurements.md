# Time to the first changed output

Recast produced the expected updated label on all 32 timed saves and kept
the live process in both workloads. The comparison uses warm incremental
Cargo builds of the same program with the same profile.

| Workload | Live save | Cargo run | Preview from checkpoint |
| --- | ---: | ---: | ---: |
| Dashboard | 39.9 ms (34.8–44.9) | 62.3 ms (60.2–64.8) | 35.3 ms (34.5–36.5) |
| Dashboard with 800 extra functions | 53.4 ms (47.1–64.2) | 78.6 ms (76.9–82.4) | 63.3 ms (61.3–65.5) |

Values are medians and ranges of 16 runs per cell after two warmups. The
median reduction in time to visible output was 36% and 32% respectively.
The live edit path includes filesystem event delivery, batching, parsing,
compilation, activation and the next app update. The Cargo path includes
checking the workspace, compiling, linking, launching and reading the new
label. Cold builds are outside this comparison.

| Workload | Live CPU per edit | Cargo CPU per edit | Preview CPU per run |
| --- | ---: | ---: | ---: |
| Dashboard | 20 ms (0–30) | 64.9 ms (62.4–66.1) | 19.3 ms (18.9–20.1) |
| Dashboard with 800 extra functions | 30 ms (20–40) | 81.5 ms (79.3–86.1) | 47.1 ms (44.5–48.9) |

Live CPU combines the watcher, application and reaped compiler children
from Linux process counters. Their 10 ms resolution makes these estimates
coarse. A zero means the sampled counters did not advance during that
interval. Cargo and preview CPU are measured from child resource usage. These
figures describe the timed operation only. They exclude steady-state idle
cost, time between edits, rendering a full game and work by unrelated
background services.

## Reproduce

On Linux, from the repository root, run the following with the pinned
toolchain active. The script uses the Python standard library and local
sources. It creates and removes throwaway copies of the demo.

```sh
cargo build --release --locked --bin cargo-recast
python3 tools/measure.py > timings.json
```

The [harness](../tools/measure.py) alternates both arms in ABBA order. An
atomic rename starts each timer. Every change uses a unique label. Each
receipt must identify exactly `view::title` and the new output must match
that edit. The larger case adds a generated module of 800 numeric functions
used at startup. Both use the development profile with debug information
off. Cargo's incremental cache is warm. All runs completed with zero errors.

The preview series runs separately, after the edits. Each preview requests
a checkpoint, changes position and volume in its own process, then exits.
A final movement in the original process checks that its position and
volume stayed independent. Preview timing ends after the private process
exits. It excludes time spent making a source edit.

## Measurement context

- Ryzen 9 9950X3D, 32 logical CPUs, Linux x86-64, Rust 1.98.1, mold 3.0.0
  and sccache 0.19.0. Sampled host CPU use stayed below 23%. Other desktop
  processes were running.
- The predetermined threshold was a 10% median difference with a two-sided
  permutation Mann–Whitney test at 5%. Both elapsed and CPU differences
  cleared it in both workloads (p = 0.00004 per comparison, 49,999
  permutations with seed 351). [Raw measurements](measurements.json) include
  each timed result.
- A separate trace on the preceding implementation of the larger case put
  compiler and linker
  elapsed time at roughly 20–23 ms for a revision and 67–69 ms for an
  incremental Cargo run. The watcher reported median preparation and
  activation times of 30 ms and 44 ms in the reported release run.
  Reading and parsing the source graph still costs time as the project grows.

An earlier version also generated private aliases from unchanged modules
and instantiated table publication in each edit. It measured 74.5 ms
against 78.5 ms on the larger case. That 5% gap was below the selected
threshold. These tables report a separate run after moving publication
into the resident binary, skipping untouched subtrees and preserving the
source tree for compilation. Runs from
different implementations were kept separate.

This single-machine comparison measures the included demo and one synthetic
scaling case. Dependency changes, large applications, cold starts and other
toolchains can have different costs.
