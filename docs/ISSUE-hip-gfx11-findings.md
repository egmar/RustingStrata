# Issue draft: HIP on gfx11 — non-coherent host K/V and GEMV flat_loads

Status: draft, not filed. Supersedes ISSUE-hip-noncoherent-kv.md.

## Title

HIP on gfx11: two findings worth a look — non-coherent host K/V for `--kv-offload`, and generic `flat_load` in the GEMV kernels

## How this came about

I've been running rustingstrata as the backend for a daily coding agent (Zed, Go projects, Qwen4-35B-A3B) on an RX
7900 XTX for a few days, and measuring it with `bench`, `STRATA_HIP_TIME`, `llama-benchy` and `llvm-objdump` on the
hiprtc output. Most of what I tried was noise, but two findings held up in same-session A/Bs and are large enough
that I'd rather they lived upstream than in my fork. I'm not reporting a bug and I don't assume you'll want either
change — this is the experience, with the numbers, and a question at the end.

## Environment

Windows 11 Pro (10.0.26100), 32 GB RAM. AMD Radeon RX 7900 XTX, `gfx1100`, wave32. ROCm/TheRock **10.2.0**
(`D:\Tools\AMD\TheRock`), HIP runtime 7.17.26434, hiprtc 9.0. rustingstrata 1.8.0, release build. Qwen4-35B-A3B
`UD-IQ4_XS` with the Q8_0 engram table, `--gpu --backend hip --ctx 204800 --kv q8 --mtp 4 --kv-offload ram
--kv-host-ram 8192 --cache-ram 0 --vram-margin 4096`. All numbers below are same-session A/Bs at 32K ctx / 16K
prefill / 512 decode unless stated.

## 1. The host K/V is allocated coherent; non-coherent is ~3x faster for the decode-attention reads

With `hipHostMallocPortable|Mapped`, `--kv-offload ram` costs ~37% of decode (Vulkan: ~5%): `attn_decode_gqa_256`
takes 433-461 us a launch against 86 us with the K/V in VRAM, and `kv_store` 1.9 ms. Allocating that buffer with
`hipHostMallocNonCoherent` **alone** - `hipHostMallocMapped` overrides it - gives 151-194 us and 185 us, +6-13% bench
decode, and 56.9 -> 82.6 tok/s in a real 262K chat. The buffer is written and read by the GPU only, so the lost
CPU/GPU coherence isn't observable; `STRATA_KV_HOST` (CPU attention) forces the coherent allocation back.

Ruled out: `hipHostRegister` over a 2 MB mapping, `__restrict__` on the attention pointers, and `HIP_HOST_COHERENT=0/1`
with default flags (ignored by the Windows driver).

## 2. Two pointer-provenance bugs make the GEMV kernels read weights with `flat_load`

`llvm-objdump` shows 160 flat loads in `gemvn_q6_k`, 50+50 in `gemvn_q8_0`, 22 in `gemv_*`, where Vulkan gets
`global_load`. Causes, both in the shared `kernels.cu`:

- `const signed char* xs = xq ? xq : sx` - a select between global and shared collapses to a generic pointer, making
  every activation/scale load flat.
- `ld8a2()` masks its pointer through `size_t` and casts back, dropping the address space for every Q6_K/Q3_K weight
  load.

Splitting the global/shared paths and doing the align offset as pointer arithmetic takes all of
`gemvn_*`/`gemv_*`/`gemvr_*` to 0 flat loads, `gemvn_q8_0` from 39.3 to 32.5 us a launch, and decode from 184.5 to
197.0 tok/s (`off`) / 176.8 to 189.4 (`ram`). Greedy output is byte-identical. (I also tried the same fix on the
prefill GEMMs via an addrspace(1) wrapper: it removed the flat loads and moved prefill by nothing - the hot `gemmi_*`
path hides the address work - so I reverted that part.)

## Question

Do you see either of these as a gap you'd want closed on your side? If yes I'm happy to send the patches - roughly
20 lines in `alloc_host_buf` for the first, and the GEMV split is contained in `kernels.cu`. The first is HIP-only,
and the second is HIP-specific codegen (a CUDA build shouldn't change), so neither should disturb the other backends.
If they're deliberate as they stand, that's a useful answer too and I'll keep them in the fork.
