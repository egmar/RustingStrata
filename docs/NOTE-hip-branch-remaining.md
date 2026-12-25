# Remaining HIP work from the kv-cache-offloading branch

State as of 2026-12-14, after the rebase onto v1.8.5 (`13b9ffac`; the branch is 17 commits, from 18). PR 417 (HIP
host K/V allocation and the MTP head's VRAM placement) and PR 421 (the TheRock loader scan) are merged, so the
rebased branch drops the branch's own `471d4fcc` (non-coherent `alloc_host`, now upstream `alloc_host_gpu_reads`) and
`51622c16` (the loader rework, now upstream). The remaining work is split into the `--kv-offload`/block-cache
branches and the HIP decode-kernel commits.

## Not upstream, not in any PR

- **Qwen4 decode launch fusion** (`6e1e0210`): 1,266 → 1,077 launches a token (`gemvq2` for
  DeltaNet qkv+gate, shared `hc_mix_q`/`hc_write_norm`/`gemvq2_silu`, integer `gemvs_*` with SiLU). The old +4% at 16K
  does not reproduce cleanly on 1.8.5 (see the measurement note below); candidate for a "HIP decode kernels" PR
  together with the LUT, but the fusion alone looked neutral in the windows that were measurable.
- **Shared IQ4_XS dequant LUT** (`c843ac7b`): 256-entry shared byte-pair LUT for the GEMV.
  IQ4_XS GEMV 197 → 408 GB/s at 8192×2048 (Vulkan 448) and 524 → 633 at the vocab head (Vulkan 613); greedy
  identical. Same candidate PR as the fusion. The kernel-level numbers are pre-1.8.5 and the clock-state-limited
  microbench cannot confirm them now (see below).
- **`STRATA_HIP_ATT_G`** (`66cf7827`): GQA heads a decode block serves. Clean-window 1.8.5: G=4 +0.6–1% over the
  branch at pp 4096/tg 256 (was +1–1.5% at tg 512 on 1.8.3); G=2 neutral, G=1 −2%. Below the bar for changing a
  default, kept as an opt-in env knob; the script sets it.

### Decode-kernel measurement on 1.8.5 (2026-12-14)

- Base v1.8.5 vs branch (fusion + LUT), pp 4096/tg 256, MTP 3, 16K, interleaved and order-reversed in a clean
  high-clock window: base 222.3/220.9/220.1, branch 229.7/228.3/229.5 tok/s — **+3.7%**, prefill flat;
  `ATT_G=4` 231.2/230.6/230.0 (+4.3% over base).
- Fusion-only vs LUT could not be separated: later windows fell into HIP's decode-variance state (all three
  binaries ~120, then ~170, with wide per-rep ranges) and all differences vanished. At MTP 0 all three are equal
  (max 73.8 vs 74.0); the apparent −9% for the branch in one window was window noise (side-by-side graphs on/off
  identical).
- The `gemv_types_speed` microbench is unusable for deltas here: its timing loop is ~1 ms and does not hold boost
  clocks — base read 374 then 661 GB/s at 8192×2048, branch 621 then 425. Before posting the LUT numbers, pin the
  clocks or lengthen the loop, and re-quote the commit message's 197 → 408 GB/s.
- Take-away: the combined set is worth a +3–4% PR in clean conditions, but the fusion alone has no confirmed gain
  on 1.8.5 and `ATT_G` is an optional sub-1% knob. A controlled re-measure is needed before posting.
- **Duplicate-expert `moe_gemv` batching** (`98663e9`, `STRATA_HIP_MOE_NM=1`): shares one weight read across MTP verify
  rows that route to the same expert. Dropped in the 1.8.2 rebase because upstream rewrote the same macros
  (`b12a6a8`). **Re-ported onto `run(xq)/run(sx)` and re-measured 2026-12-13 — it no longer pays**: pp 4096/tg 256,
  MTP 3, IQ4_XS, decode 231.5 → 229.0 tok/s (−1%); per-kernel `moe_gemv_iq4_xs` 75 → 79 µs, `q4_k` 53 → 55 µs. With
  60% of the experts on the host (`--vram-margin 14000`) it was still −1%. The grouped path itself works
  (`moe_gemv_q5_k` 38.3 → 36.1 µs), but the per-block id scan costs more than the shared weight read saves once the
  duplicate read is an L2/decode-set hit. The old +8% was measured in the same commit as the flat-load GEMV fixes
  (now upstream `b12a6a8`), so it most likely belonged to those. The experiment is on local branch
  `exp/moe-nm-remeasure`; do not re-port unless the GEMV baseline changes.
- **Tools/parity UTF-8** (`a94ef80c`, `8b8b1447`, `afabf234`): `tools/parity.py` reads `tools/prompts.json` without an
  encoding and crashes on Windows; the branch fixes the encoding and adds `--ref-only`, and makes the console
  UTF-8. `python -I` also implies `-E`, so `PYTHONUTF8` is ignored; run with `-X utf8` until this lands.

## Already upstream

- GEMV `flat_load` fixes (`98663e9`/`14eb632`) — upstream `b12a6a8`; 0 flat loads in `gemv/gemvn/gemvr/moe_gemv`.
- Non-coherent host K/V allocation and the MTP head's VRAM placement — PR 417, merged into 1.8.4 (`84437637`,
  `b4c8868a`). The rebased branch uses upstream's `alloc_host` (coherent) / `alloc_host_gpu_reads` (non-coherent)
  split; `--kv-offload` QSA layers go through `alloc_host_gpu_reads`.
- TheRock loader scan — PR 421, merged into 1.8.4 (`76e82240`, `1b38a1c2`).
- `--kv-offload ram|cache`, the block cache and the CLI/API surface — the Vulkan/HIP `kv-offload` branches, rebased
  onto 1.8.5 in this branch; the local `pr/kv-offload-*` branches are still on v1.8.3.

## Checked, not reproducible

- **"Cache mode regression" after the v1.8.3 rebase** (2026-12-13): first runs showed `--kv-offload cache` at
  115–142 tok/s against `ram` 166 (4K prompt, MTP 3, HIP, graphs on, per-run spread 102–166). Rebuilding the same
  source and rerunning in clean windows: cache ≈ ram at 4K/MTP 3 (225.0 and 224.1 against 223.3 and 225.0), 16K/MTP 3
  (218.9 against 219.2) and 16K/MTP 0 (116.5 against 116.4), with tight ranges. No `hip: graph capture failed` in the
  logs; greedy output identical. Why parity is expected: with `nt > 1` (MTP verify) the block-cache gather is skipped
  and only the invalidation runs, so there is nothing for `cache` to save; at MTP 0 the gather does run (640
  `qsa_gather` + 640 `qsa_gather_copy` at ~30 µs for 64 tokens × 10 layers) but the non-coherent host reads are
  already cheap. The same binary read 162 and then 225 tok/s in different windows, so the earlier numbers are most
  likely GPU clock/power state, not a code path. If it reappears, capture `STRATA_HIP_TIME=1 STRATA_HIP_GRAPH=0` and
  the full log to catch a graph-capture fallback.

## Measured context

At 16K depth, Qwen4 IQ4_XS q8, pp 4096/tg 256, MTP 3 (2026-12-14, v1.8.5 rebase, runs interleaved):
HIP in-VRAM decode ~230 tok/s and prefill ~3,550; `--kv-offload ram` 219 (−4.5%), `cache` 217 (≈ `ram`). At MTP 0 all
three modes are ~90 tok/s (the first-window spread 84-116 is the known clock/power variance). Vulkan: in-VRAM 260,
`ram` 246 (−5.2%), prefill ~3,020. Offload no longer costs prefill: the staging pair runs for offloaded QSA layers
again (restored in the rebase). The block cache is at parity with `ram` on this machine because non-coherent host
reads are already cheap and the verify path skips the gather.
