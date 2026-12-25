# Note: HIP `flat_load` in GEMV (paid) vs GEMM (didn't)

Status: working note, untracked. Written 2026-12-09 after chasing the last `flat_load`s on gfx1100 (RX 7900 XTX,
TheRock ROCm 7.17, Windows). Nothing here changed the code: the GEMM part was measured and reverted.

## What was measured

At `pp 16384 / tg 512 / reps 3`, `--ctx 32768 --vram-margin 4096`, Qwen4-35B-A3B UD-IQ4_XS, MTP 3, `--kv q8`,
same-session A/B:

| change | HIP `off` | HIP `ram` |
|---|---|---|
| before the GEMV work | 184.5 | 176.8 |
| `ld8a2` + `gemv_`/`gemvr_` provenance fixes (`14eb632`) | **197.0** | **189.4** |
| + the GEMM `addrspace(1)` route (this note) | 197.x | 189.x |

Prefill with the GEMM change: 2913 / 2922 tok/s; without it: 2902–2942. No effect.

## Why the GEMV fix paid

`ld8a2()` masked its pointer through `size_t` and cast it back. That int-to-pointer drops the address space, so
clang emitted `flat_load` for every Q6_K/Q3_K weight read (160 in `gemvn_q6_k`). The same happened wherever a
pointer was selected between the global `xq` and the shared `sx` (`const signed char* xs = xq ? xq : sx;`), which
made the decode GEMV's activation and scale loads generic too. Both were on the critical path of a bandwidth/issue
bound kernel, and fixing them moved decode ~7% at tg 512 and ~19% at pp 4096 / tg 256.

## Why the GEMM fix didn't

The GEMM's weight pointer is `GemmTile.w`, a pointer **loaded from the tile buffer** at run time: `tiles[blockIdx.y]`.
No cast at the call site can restore provenance to what the callee sees, so every weight read went out as
`flat_load` (72 in `gemm_q6_k`). The fix tried was a HIP-only address-space view:

```cuda
#if STRATA_HIP
typedef unsigned char u8_as1 __attribute__((address_space(1)));
typedef const u8_as1* g8p;
#endif
// overloads of ld16/ld32/ldh/ldu32/ld8a2 for g8p, deq8g<T> for Q8_0/Q4_K/Q5_K/Q6_K, and at the GEMM staging:
g8p blkg = (g8p)(tl.w + (size_t)(n0 + r) * ROWB(n64 * 64, SBB) + (size_t)sb * SBB);
```

It worked: `gemm_q6_k`, `gemm_q5_k`, `gemm_q4_k`, `gemm_q8_0` and `gemmm_*` went to **0 flat loads** (verified with
`llvm-objdump`). And it changed prefill by nothing. The reason is in the profile: the GEMMs that actually execute at
inference are the int8 `gemmi_*` family (`gemmi_q5_k` 628 ms, `gemmi_q8_0` 498, `gemmi_iq4_xs` 444, `gemmi_q6_k`
342 in a full prefill), which still carry 20 flat loads each and read their weights behind dp4a/WMMA arithmetic
that hides the address work. The `gemm_*` f16 kernels this fix targeted are the fallback and barely run.

The obvious follow-up was the hot family: the same wrapper applied to `gemmi_q`/`gemmi_qs` (`qig<8|12|13|14>`, a
cast of `wp` at the two staging sites) took `gemmi_q6_k`, `gemmi_q5_k`, `gemmi_q4_k`, `gemmi_q8_0` and `gemmis_q6_k`
from 20 flat loads each to **0**. Same-session prefill: 2955.2 / 2957.6 before, 2964.7 / 2954.0 after; decode 194.2 /
193.9 vs 194.5 / 193.5. Nothing. Reverted as well.

Conclusion, now measured on both GEMM families: the GEMV flat loads were a real cost; the GEMM ones are not, in
either the f16 fallback or the int8 path that actually runs. 60-90 lines of address-space plumbing buy <1%. Do not
retry.

## Audit: where flat loads remain (gfx1100, current build)

```
gemms_q6_k / gemmm_q6_k / gemm_q6_k        72 each     f16 GEMM, not on the hot path
gemm_q5_k / f8_e4m3 variants               32 each
gemm_q4_k / q3_k                           24-28
moe_gemv_q8_0(_p) / q5_k(_p) / q4_k(_p)    22-28       decode MoE, not chased
gemmi_q3_k / gemmis_q3_k                   20-22
gemvn_q6_k / gemvi* / gemv*                0           fixed in 14eb632
gemmi_q6_k / q5_k / q4_k / q8_0            0           with the reverted patch; 20 without
moe_gemv_iq4_xs                            10          decode MoE, the one that runs
```

`moe_gemv_iq4_xs` (the hot expert GEMV, ~143 ms in a profiled run) still has 10 flat loads; given the pattern above,
that is likely the only remaining place with a plausible payoff, and it is small.


## Occupancy / scheduling experiments (also negative)

After the cache and dispatch hypotheses were closed, the remaining HIP-vs-Vulkan gap (193-194 vs 249 tok/s) was
hypothesized to be occupancy. The metadata of the hot kernels (`.vgpr_count` in the `.amdgcn` notes):
`moe_gemv_iq4_xs` 147 (0 spills, 20 B private segment), `attn_decode_gqa_256` 164, `gemmi_q6_k` 256 with 256 B of
private memory, `gemvn_q8_0`/`q6_k` 90/97. With gfx11's 512-VGPR SIMD file, 147 already allows 3 waves/SIMD.

- **Launch-shape sweep, no rebuild** (`STRATA_GEMV_BLOCK_MOE` 128/512, `STRATA_RPW_MOE` 1/4): 191.5-194.8 tok/s
  against 194.5 for the defaults. The defaults are the measured optimum (the code comments in `gemv_cfg`/`rpw` come
  from earlier tuning).
- **`__launch_bounds__(256, 2)`** on the int `moe_gemv`, meant to cap VGPRs at 128 and admit a fourth wave: hiprtc's
  clang left `vgpr_count` at 147 and `vgpr_spill_count` at 0 (the min-blocks part of the attribute is not enforced
  for AMDGPU this way), and decode read 192.6/192.5. Reverted.

- **Decode-attention GQA grouping** (`STRATA_HIP_ATT_G`, added): the host picks G=8 at head_dim 256. G=4 measured
  195.8/196.2 against 194.0/194.3 at tg 512 and 202.2/202.3 against 200.6/201.0 at pp 4096 (4 of 4 interleaved
  comparisons, ~1-1.5%); G=2 is neutral and G=1 loses 2%. Below the 3% bar, so the default is untouched and the
  knob stays for tuning.
- **`gemmi_q6_k`'s 256 VGPRs + 256 B private segment** are the price of the int8 WMMA path: `STRATA_HIP_WMMA=0`
  (dp4a) drops prefill from 2971 to 1931 tok/s (-35%), while the f16 toggle (`STRATA_MMA_AMD=0`) is neutral. Cutting
  the register tile would be a rewrite of the WMMA GEMM for a family that is already 24% faster than Vulkan.

So neither the launch shape nor the register cap is the lever. What remains is the kernels' instruction mix itself,
which needs a profiler (RGP/rocprof are not in TheRock on Windows) rather than another env knob.

## Reusable tricks

- **Prove the codegen without touching the repo.** A small `.hip` file compiled by TheRock's clang shows the
  difference directly:
  `clang++ -x hip --offload-arch=gfx1100 -O3 -nogpulib -nogpuinc --cuda-device-only -S probe.hip` then grep for
  `global_load`/`flat_load`. A kernel-parameter pointer is already inferred global; a pointer *loaded from memory*
  is not, and compiles to `flat_load_d16_u8` — an `addrspace(1)` cast of the same address gives `global_load_d16_u8`
  with a scalar base (`s[0:1]` instead of `v[2:3]`).
- **Check what actually runs.** `hiprtc` caches the compiled module in `%LOCALAPPDATA%\rusting_strata\*.amdgcn`;
  `llvm-objdump -d --triple=amdgcn-amd-amdhsa --mcpu=gfx1100 <file>` and count `flat_load` per kernel. Then confirm
  with `STRATA_HIP_TIME=1 STRATA_HIP_GRAPH=0` that the kernel you are optimizing is high in the launch-time table.
  Optimizing `gemm_q6_k` was wasted effort because `gemmi_q6_k` is what runs.
- **Measure same-session only.** HIP has read ~30% low for an entire benchmark window while Vulkan stayed flat; see
  the variance note in the session memory. Interleave A/Bs and re-run before believing a delta.
