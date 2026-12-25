# PR 2 — HIP: the MTP head's K/V stays in VRAM under `STRATA_KV_HOST`

> **Superseded:** folded into PR 1 as commit `b4c8868` on `pr/hip-host-kv`. Keep this file only as a record of the
> separate-PR framing; do not post it.

> Branch `pr/hip-host-kv-head`, stacked on `pr/hip-host-kv` (PR 1). One commit.

## Title

`hip: keep the MTP head's K/V in VRAM under STRATA_KV_HOST`

## Problem

`STRATA_KV_HOST=N` selects every layer from N on, which includes the MTP head's layer (`n_layer`). The head's
cache was allocated in host RAM and `mtp_forward` decoded its verify rows on the CPU, reading the whole head cache
every step. The cost grows with the context and shows up as soon as `--mtp` is on:

| 16K depth, `--mtp 3` | Decode tok/s | vs in-VRAM |
|---|---:|---:|
| K/V in VRAM | 162.4 | — |
| `STRATA_KV_HOST=0` before this PR | 126.9 | **−21.7%** |
| `STRATA_KV_HOST=0` after this PR | 140.3 | **−5.3%** |

With `--mtp 0` (head not loaded) the same comparison was −6.2%, so the head accounted for the rest.

## Fix

- Allocate the head's K/V in VRAM in both head paths: the Eagle3 block and the `nextn` block built through
  `load_layer`.
- Decode the head on the GPU (`mtp_forward`); its verify rows no longer run `attn_host` over a host cache.
- Skip the head in the prefill staging pair (its cache is not on the host).

The head keeps ~34 MB of VRAM (one layer at `--ctx`); the host allocation still frees the 10 QSA layers (~306 MB at
32K ctx). Greedy output with and without the variable is identical (24 tokens, `--mtp 3`, 100% draft acceptance).

## Scope

This changes `STRATA_KV_HOST` semantics: the head's layer is no longer placed on the host even when `N` selects it.
It is one virtual layer beyond the trunk whose only reader is the GPU, and upstream docs now say so
(`docs/USAGE.md`, "KV cache in host RAM").

## Testing

- `cargo build --release`.
- Bench: 16K depth, `--mtp 3`, `--ctx 32768 --kv q8`: 162.4 (VRAM) vs 126.9 before, 140.3 after.
- Greedy output byte-identical with and without `STRATA_KV_HOST`.
- The full suite and parity were run on PR 1 (the base of this branch); this change does not touch the trunk forward.

## Stack

Depends on PR 1 (`hip: hipHostMalloc for STRATA_KV_HOST...`); review 1 first. Without this PR the variable works on
HIP but pays the head's CPU attention at long contexts whenever MTP is enabled.
