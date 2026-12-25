# Issue draft: HIP `--kv-offload` allocates a coherent host K/V

Status: draft, not filed. Kept untracked as a note.

## Title

`--kv-offload` on HIP allocates a coherent host K/V, costing ~3x on decode attention; `hipHostMallocNonCoherent` fixes it

## Environment

RX 7900 XTX (gfx1100), TheRock ROCm 7.17 on Windows 11, Qwen4-35B-A3B UD-IQ4_XS,
`--kv q8 --ctx 262144 --mtp 3 --kv-offload ram`.

## Observed

With `--kv-offload ram`, HIP decodes Qwen4 at roughly half of Vulkan (56.9 vs 109.8 tok/s in a real
262K chat). With everything in VRAM the ratio is only 0.75x (185 vs 245 tok/s), so the missing factor is
specific to the offload path. Per-kernel (208 launches each): `attn_decode_gqa_256` takes 433-461 us per
launch with the K/V in host RAM vs 86 us in VRAM, and the per-token `kv_store` write takes 1.9 ms vs 53 us.

## Cause

`alloc_host_buf` (HIP backend) allocates with `hipHostMallocPortable | hipHostMallocMapped`. On AMD that
forces a coherent/snooped mapping, so the GPU cannot cache the pages and every scattered K/V read goes to
system memory. The flag that allows caching is `hipHostMallocNonCoherent` - and `hipHostMallocMapped`
overrides it, so it has to be used *alone*.

## Suggested fix

Allocate the host K/V with `hipHostMallocNonCoherent`; fall back to `portable|mapped` if the runtime
rejects the flag, and use the coherent allocation when `STRATA_KV_HOST` is set (the CPU attention reads
that cache). No correctness change: the buffer is written and read by the GPU only.

## Measured effect of the change (interleaved A/B, same binary)

| | coherent (`portable|mapped`) | non-coherent |
|---|---|---|
| `attn_decode_gqa_256`, 4K ctx | 431.8 / 435.9 us | 152.9 / 152.7 us |
| `attn_decode_gqa_256`, 16K ctx | 461.3 us | 193.7 us |
| `kv_store` | 1888 us | 185 us |
| bench decode, pp 4096 / tg 256 | 92.2 / 92.1 tok/s | 101.1 / 107.5 |
| bench decode, pp 16384 / tg 256 | 90.8 / 94.6 tok/s | 98.2 / 98.1 |
| 262K chat | 56.9 tok/s | 82.6 tok/s |

With this, HIP's offload costs what Vulkan's does (0.75x the Vulkan decode, the VRAM-only ratio).

## Tried, no effect

- `hipHostRegister` over a 2 MB-aligned anonymous mapping (the `STRATA_KV_HOST` path): 438 vs 447 us.
- `__restrict__` on the attention K/V pointers: 450 vs 447 us.
- `HIP_HOST_COHERENT=0` vs `=1` with `hipHostMallocDefault`: identical (91.4 vs 92.4 tok/s) - the Windows
  driver ignores the env hint, the per-allocation flag is honoured.

## Related, separate issue

Upstream's Windows `candidates()` list tops out at `hiprtc0702.dll` and misses TheRock 7.17's
`hiprtc0717.dll`, so HIP fails to open with `HIP init: no hiprtc`. The branch's loader scans
`HIP_PATH\bin` / `<root>\lib` for versioned `hiprtc*`/`amdhip64*` names and loads full paths with
`LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR`.
