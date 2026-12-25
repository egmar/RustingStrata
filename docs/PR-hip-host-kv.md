# PR 1 — HIP: `STRATA_KV_HOST` allocation

> Branch `pr/hip-host-kv` (1 commit, from `origin/main`).

## Title

`hip: hipHostMalloc for STRATA_KV_HOST, non-coherent where only the GPU reads`

## Problem

`STRATA_KV_HOST` on HIP allocates with `hipHostRegister(MAPPED | PORTABLE)` and asserts:

```rust
hipHostGetDevicePointer(&mut dev, h, ...)
ensure!(dev as usize == h, "mapped host memory has a device address other than its host one");
```

On TheRock 10.2 / Windows 11 / gfx1100 the device address differs from the host address, so the variable fails
the model load outright:

```
error: loading the model onto the GPU failed ...: mapped host memory has a device address other than its host one
```

Where the assertion holds, the allocation is also CPU-coherent, which the GPU pays for on every scattered read of a
sparse layer's cache: 433–461 µs a decode launch against 151–194 µs with a non-coherent allocation (issue #349).

## Fix

- Allocate with `hipHostMalloc` and use the device address the runtime returns; no host/device equality assumption.
- Choose coherence per layer, by the same test the decode path uses to pick CPU attention:
  - **Coherent** (`PORTABLE | MAPPED`): a dense layer the CPU decodes — not sparse (no indexer), no attention sinks,
    no sliding window, no KV window.
  - **Non-coherent** (`hipHostMallocNonCoherent`, with `PORTABLE | MAPPED` as the fallback on runtimes that reject
    it): a layer only the GPU reads. The GPU caches those pages, which is what makes the sparse reads cheap.
- The MTP head's layer stays in VRAM (both head paths) and decodes on the GPU: it is one virtual layer whose only
  reader is the GPU, and a host-backed head reads its whole cache on the CPU every draft step (see Measurements).
- `Backend::alloc_host_gpu_reads` defaults to `alloc_host`; only HIP overrides it. CUDA and Vulkan are unchanged.

## Measurements

All rows: RX 7900 XTX (gfx1100), TheRock 10.2.0 / hiprtc 9.0, Qwen4-35B-A3B UD-IQ4_XS,
`--ctx 32768 --kv q8 --pp 16384 --tg 512`.

| Backend | MTP | K/V placement | Build | Decode tok/s | vs in-VRAM |
|---|---:|---|---|---:|---:|
| Vulkan | 3 | VRAM | feature branch pre-rebase, `fb94afe` (2026-12-08) | 245.5 | — |
| Vulkan | 3 | host RAM | same build | 232.1 | −5.5% |
| HIP | 3 | VRAM | same build, **coherent** host alloc | 185.2 | — |
| HIP | 3 | host RAM | same build, **coherent** host alloc | 117.0 | **−37%** |
| HIP | 3 | VRAM | rebased `17afe80`, non-coherent via `--kv-offload` (2026-12-12) | 165.1 | — |
| HIP | 3 | host RAM (`--kv-offload ram`) | same build | 159.6 | **−3.3%** |
| HIP | 0 | VRAM | `origin/main` `ca1ec6f` (2026-12-13) | 92.9 | — |
| HIP | 3 | VRAM | `origin/main` `ca1ec6f` | 159.4 | — |
| HIP | 0 | host RAM (`STRATA_KV_HOST=0`) | `origin/main` `ca1ec6f` | **fails to load** | — |
| HIP | 3 | host RAM (`STRATA_KV_HOST=0`) | `origin/main` `ca1ec6f` | **fails to load** | — |
| HIP | 0 | VRAM | this PR (`b4c8868`) | 93.3 | — |
| HIP | 0 | host RAM (`STRATA_KV_HOST=0`) | this PR | **87.4** | **−6.3%** |
| HIP | 3 | VRAM | this PR (`b4c8868`) | 159.4 | — |
| HIP | 3 | host RAM (`STRATA_KV_HOST=0`) | this PR | **141.6** | **−11.2%** |

With the MTP head kept in VRAM (part of this PR), the host cost at 16K depth is −6.3% without drafts and −11.2%
with `--mtp 3`; before the head fix the same MTP 3 row decoded 126.9 tok/s against 162.4 in VRAM (−21.7%), because
the head's layer was selected by `STRATA_KV_HOST` and its verify rows read the whole cache on the CPU. The head now
holds ~34 MB of VRAM and decodes on the GPU. The remaining difference between the MTP 0 and MTP 3 rows is the
multi-row verify path over the host cache.

Kernel-level, same-session A/B on the sparse layers: `attn_decode_gqa_256` 433–461 µs with the coherent allocation
→ 151–194 µs non-coherent; a 262K-token chat 56.9 → 82.6 tok/s (issue #349).

Notes: the Vulkan and pre-fix/feature-branch rows come from sessions on 2026-12-08 and 2026-12-12; the main/PR rows
from one clean window on 2026-12-13. Decode varies with the GPU clock window, so compare within a group or as a
percentage of that group's in-VRAM number. Greedy output with and without the variable is identical (24 tokens,
MTP 3, 100% draft acceptance), and prefill is flat.

## Test

- `cargo build --release`.
- `cargo test --release` with `STRATA_MODEL=Qwen4-35B-A3B-UD-IQ4_XS`: 342 passed, 7 ignored, 1 failed —
  `hip::tests::drm_free_finds_the_device_by_its_pci_address`, which reads `/sys/class/drm` and fails identically on
  `origin/main` on Windows (pre-existing, platform-specific).
- `tests/backend.rs::host_cache_gpu_reads_round_trip`: every opened backend allocates 1 MiB with
  `alloc_host_gpu_reads`, copies in with `htod` and back with `dtoh`, and compares. The backend suite passes
  (13 tests).
- `tools/parity.py` against the stored Qwen4 llama.cpp reference (parity mode: `--kv f16 --llama-numerics
  --fixed-experts`): 610/640 = 95.31% strict. That is the same number the stored baseline results on this machine
  show (610/640 and 618/640) before this change; the 99% gate in the docs was measured on Qwen3.6 with the
  alternate llama.cpp-mode reference, which is not present for this model. This PR does not touch numerics, and the
  default run does not exercise `alloc_host_gpu_reads`; a run through the changed path (`STRATA_KV_HOST=0`, 5
  prompts) scored 155/160 against the default path's 154/160.

## Not in this PR

- `--kv-offload`, the QSA block cache, the CLI/API surface: separate PRs.
- CUDA: `cudaHostAlloc` has no non-coherent equivalent; its mapped allocation is unchanged.
