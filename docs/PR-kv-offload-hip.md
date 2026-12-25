# PR draft — HIP: non-coherent host K/V and the QSA block cache

> Companion to `PR-kv-offload-vulkan.md` (shared plumbing, flag, block-cache module). Builds on it.
> Two commits on purpose: the first is an independent fix for code already on main.

---

## Commit 1 — `hip: allocate GPU-read host K/V non-coherent`

### Title

`hip: a non-coherent host allocation for K/V the GPU reads and writes`

### What

`alloc_host` on HIP allocates mapped pinned memory with `hipHostMalloc(PORTABLE|MAPPED)`. For a cache the
GPU reads every token, that costs 433–461 µs per `attn_decode_gqa_256` launch against 86 µs with K/V in VRAM
(Qwen4-35B-A3B, `--kv-offload ram`, RX 7900 XTX, TheRock 10.2.0 / HIP 7.17.26434 / hiprtc 9.0). Allocating with
`hipHostMallocNonCoherent` alone brings the same launch to 151–194 µs and the same 262K-token chat from 56.9 to
82.6 tok/s; bench decode +6–13%.

This is not specific to `--kv-offload`: `STRATA_KV_HOST` on a Qwen4 model uses the same host read for its sparse
layers and pays the same cost today. The fix is per-layer coherence, because CPU attention must see GPU writes and
GPU-only caches must not pay for coherence:

- `alloc_host` stays coherent (`PORTABLE|MAPPED`) for a layer whose attention the CPU reads;
  `alloc_host_gpu_reads` allocates non-coherent (`hipHostMallocNonCoherent`) for GPU-only reads, falling back to
  `PORTABLE|MAPPED` when the runtime rejects the flag. `kv_alloc` picks per layer.

Ruled out on this driver: `hipHostRegister` over a 2 MB mapping, `__restrict__` on the attention kernels, and
`HIP_HOST_COHERENT=0/1` (the Windows driver ignores it). `hipHostMallocMapped` overrides `NonCoherent`, so the two
cannot be combined.

### Testing

Greedy output unchanged; QSA parity tests.

## Commit 2 — `hip: qsa_gather and qsa_gather_copy for the block cache`

### What

`qsa_cache` on HIP: `qsa_gather` plans the selected 4-cell blocks and rewrites the cell lists in place;
`qsa_gather_copy` copies the misses from host K/V into the VRAM block cache. Same semantics as the Vulkan shaders:
per slot, page table + epoch/LRU eviction, hit/miss counters in `/api/stats`.

### Measurements (RX 7900 XTX, Qwen4 IQ4_XS, q8, 32K ctx, 16K depth, MTP 3)

Before the non-coherent change above, decode was 185.2 (`off`), 117.0 (`ram`), 149.5 (`cache`) tok/s — the block
cache recovered about 28% of the host-read cost. After non-coherent the host read is ~2.5–3× cheaper, so the gap
between `ram` and `cache` narrows; the numbers need re-measuring on the rebased branch. Output is byte-identical in
all three modes.

### Testing

- `tests/gpu_model.rs` QSA offload parity, with expert placement pinned.
- `faults()` zero, including `--parallel` slots.
- `STRATA_HIP_MOE_NM` / gather ordering under graph capture.

## What changed

- `src/hip/mod.rs`: `alloc_host` / `alloc_host_gpu_reads` (coherent vs non-coherent host K/V), `qsa_cache`.
- `src/cuda/kernels.cu`: `qsa_gather`, `qsa_gather_copy` (compiled by hiprtc).
- `src/hip/ffi.rs`: host-malloc flags (`HOST_MALLOC_NONCOHERENT`), no other ABI changes.

## Not in this PR

- The flat-load GEMV fixes from issue #349 — already on main as `b12a6a8`.
- The TheRock DLL discovery (`c0a7b61`): Windows loader work, unrelated to KV.
- Vulkan: see the companion PR.
