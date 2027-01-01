# oltp transfers from 0.5 GB to 10 GB (issue #74)

Library and harness at `cbadb01`; `v0.13.0` (`813ad02`) for the comparison
runs. Linux 6.18, x86_64, 4 vCPUs (Xeon @ 2.30 GHz), 16 GB RAM, cloud block
disk, full device flush. `oltp` scenario, Varlit only: 1000 transactions of
10 transfers (20 cell reads and 20 cell writes, one `sync`), uniform access.
Two runs per size, sizes in shuffled order (`scale.py --gate`). Each cell
lists the two runs.

## Uncapped (the file fits in the page cache)

| Data | 1000 txn s | txn p99 ms | checkpoints |
| --- | --- | --- | --- |
| 0.5 GB | 0.17 / 0.19 | 0.31 / 0.60 | 0 / 0 |
| 1 GB | 0.17 / 0.19 | 0.21 / 0.28 | 0 / 0 |
| 2 GB | 0.17 / 0.17 | 0.27 / 0.21 | 0 / 0 |
| 4 GB | 0.19 / 0.19 | 0.27 / 0.27 | 0 / 0 |
| 10 GB | 0.17 / 0.16 | 0.26 / 0.27 | 0 / 0 |

`v0.13.0` on the same machine: 1 GB 0.17 / 0.16 s, 10 GB 0.19 / 0.19 s.

## Under a 1 GiB memory cap (process and page cache, v1 cgroup)

| Data | 1000 txn s | txn p99 ms | 20k cold points s | checkpoints |
| --- | --- | --- | --- | --- |
| 1 GB | 0.30 / 0.30 | 0.56 / 0.51 | 0.82 / 0.96 | 0 / 0 |
| 4 GB | 1.06 / 1.14 | 1.46 / 2.09 | 0.92 / 0.97 | 0 / 0 |
| 10 GB | 1.22 / 1.18 | 2.26 / 1.56 | 1.01 / 1.02 | 0 / 0 |

## Reading

- With the file in the page cache, transfer time does not depend on the data
  size, in this build or in `v0.13.0`. The 0.32 s (1 GB) and 0.65 s (10 GB)
  in `results-10gb-0.13.0.md` came from two different passes (an A/B pass
  at 1 GB and the cross-format pass at 10 GB) on a disk whose speed varies
  between runs (the harness's disk probe read 0.09 to 0.21 s during these
  runs), not from the size.
- No run checkpointed: 1000 publications of 20 cells fit in the 16 MiB ring,
  so the checkpoint cost the issue suspected does not enter these numbers.
- When the file does not fit in memory, each transaction's 20 reads go to the
  disk. 20,000 cold reads take about 1.0 s here (about 50 µs each), and the
  1000 transactions take that plus their 0.17 s of syncs: 1.2 s. The time
  rises from 1 GB to 4 GB, where the file stops fitting under the cap, and
  barely from 4 GB to 10 GB: it is bounded by one disk read per cell read,
  not growing with the size.
