# PR draft — Vulkan: `--kv-offload`, the per-load surface for host K/V, and the QSA block cache

> Target: `RustingStudio/RustingStrata:main`.
> Companion HIP PR stacks on this one (`PR-kv-offload-hip.md`) because the flag, `LoadOpts` and the block-cache
> module live here.

## What this does

`STRATA_KV_HOST` already keeps an attention layer's K/V in host RAM; on Vulkan that is a host-visible buffer the
GPU reads over PCIe. This adds:

- **`--kv-offload ram`** — the same placement for the sparse (QSA) layers only, chosen per load and budgeted
  against `--kv-host-ram` and the RAM actually available. It is also settable per model through `POST /api/load`
  and reported in `/api/stats` (`kv_host_bytes`), which an environment variable cannot do.
- **`--kv-offload cache`** — a VRAM cache of the 4-cell blocks the QSA indexer selects, with a page table and
  epoch/LRU eviction. `kv_gather` plans the selected blocks and rewrites the cell lists, `kv_gather_copy` moves the
  misses. This is the part with no upstream equivalent: `STRATA_KV_HOST` re-reads the selected rows from host every
  step.

## Relation to `STRATA_KV_HOST` (please read first)

`ram` is **not a second mechanism**. The layers land in the same `Backend::alloc_host` buffer, go through the same
prefill staging pair (one layer's K/V copied to VRAM for the chunk), and decode uses the same GPU attention over the
host-backed cache. `kv_alloc` is one function choosing between `alloc_host` and `alloc`
(`gpu_model.rs`), and the two are refused together at load because each would manage the same cache.

The flag differs in **selection and lifecycle**, not in memory strategy:

| | `STRATA_KV_HOST` | `--kv-offload` |
|---|---|---|
| Scope | process-wide env var | per load, `/api/load`, `/api/stats` |
| Layers | index suffix (`all`, `N..`) | sparse/QSA layers |
| Budget | none (docs warn to size `--ctx`) | `--kv-host-ram`, checked against available RAM |
| Block cache | no | `cache` mode |

On Qwen4 the layer selector happens to be a no-op: its only KV-bearing layers are the 10 QSA ones
(`blk.3, 7, 11, …, 39`; the DeltaNet layers hold recurrent state, not K/V), so **`STRATA_KV_HOST=0` and
`--kv-offload ram` move exactly the same buffers**. Measured within 1% (table below).

If you prefer one mechanism, this splits cleanly: the placement half could land as a `--kv-host N|all` flag over the
existing env var, and this PR reduce to the block cache. Say which you prefer and I will reshape it.

## Measurements (RX 7900 XTX, Vulkan, 2026-12-12)

Qwen4-35B-A3B UD-IQ4_XS, `--ctx 32768 --kv q8 --pp 4096 --tg 128 --mtp 0`, 2 reps, same session:

| Mode | decode tok/s | vs in-VRAM |
|---|---:|---:|
| K/V in VRAM (`--kv-offload off`) | 126.0 / 127.7 | — |
| `STRATA_KV_HOST=0` (upstream main) | 114.3 | −10% |
| `--kv-offload ram` | 113.5 | −10% |
| `--kv-offload cache` | **123.5** | **−3%** |

Prefill is ~3100 tok/s in every mode. The block cache costs 44 MB of VRAM (1034 slots a layer at 32K ctx) and
recovers ~9% of the host-read cost; the gap widens with context depth, and it is the mode that makes a context beyond
VRAM practical.

## What changed

- `src/backend.rs`: `qsa_cache(meta, sel, step)` (default `Ok(false)`).
- `src/gpu_model/kv_offload.rs`: per-slot block cache, page table, eviction, stats.
- `src/gpu_model.rs` / `gpu_model/prefill.rs`: host allocation for the QSA layers, prefill staging, gather call,
  reset/unpark invalidation, `LoadOpts`.
- `src/vulkan/mod.rs`: `alloc_host`, `qsa_cache`.
- `src/vulkan/shaders/kv_gather.comp`, `kv_gather_copy.comp`, `kv_gather_common.glsl` + SPIR-V.
- `src/main.rs`: `--kv-offload off|ram|cache`, `--kv-host-ram`, `--kv-vram-tokens`, `/api/load` options.
- `src/serve.rs`: `kv_host_bytes`, `kv_cache_hits_total`/`kv_cache_misses_total` in `/metrics` and `/api/stats`.
- Tests: QSA offload parity pins expert placement (`STRATA_EXPERT_MB`), `--parallel` slots, prefill staging.

## Not in this PR

- HIP: non-coherent host allocation and `qsa_gather`/`qsa_gather_copy`; companion PR.
- Multi-GPU splits: `--kv-offload` requires one GPU for now.
- `--cache-ram` parking copies host K/V into ordinary memory; long contexts do not park until that is reworked.

## Testing

- `cargo test --release`; Qwen4 parity tests when the model is present.
- Greedy output byte-identical across `off`, `ram` and `cache`.
- `faults()` asserted zero; `--parallel 2` shares the GPU between slots without faults.
