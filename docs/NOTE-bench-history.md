# Measured history of the kv-cache-offloading branch

Consolidated from the branch notes, PR drafts, memory files and commit messages on 2026-12-14. Nothing here was
re-measured for this file; every row names its source. No `bench --json-out` archive was ever kept — the numbers
below are the ones written into the notes/commits at the time.

Machine: RX 7900 XTX (gfx1100, wave32), TheRock ROCm/HIP 7.17 on Windows 11, Qwen4-35B-A3B UD-IQ4_XS (10 QSA
layers), q8 KV unless noted. Read [ISSUE-hip-bench-variance.md](ISSUE-hip-bench-variance.md) before comparing any
two rows that did not come from the same session.

## Dec 6–8 — non-coherent host K/V (issue #349)

Same-session per-kernel A/B:

| | portable\|mapped | `hipHostMallocNonCoherent` |
|---|---:|---:|
| `attn_decode_gqa_256`, 4K ctx | 431.8 / 435.9 µs | 152.9 / 152.7 µs |
| `attn_decode_gqa_256`, 16K ctx | 461.3 µs | 193.7 µs |
| `kv_store` | 1888 µs | 185 µs |
| bench pp 4096/tg 256 | 92.2 / 92.1 tok/s | 101.1 / 107.5 tok/s |
| bench pp 16384/tg 256 | 90.8 / 94.6 tok/s | 98.2 / 98.1 tok/s |
| real 262K chat | 56.9 tok/s | 82.6 tok/s |

Ruled out: `hipHostRegister` over a 2 MB mapping (438 vs 447 µs); `HIP_HOST_COHERENT=0/1` (identical).
Sources: `docs/ISSUE-hip-noncoherent-kv.md`, memory `hip-host-kv-noncoherent`, original commit `471d4fcc`
(dropped in the 1.8.5 rebase — PR 417 carries it upstream).

## Dec 7–8 — MTP update and the MTP head's placement

- Unsloth MTP update, 32K/16K prefill/512 decode: depth 3 HIP 112.1 → 138.5 tok/s (+24%), Vulkan 199.2 → 247.7;
  depth 2 HIP 122.2 → 133.2, Vulkan 225.1 → 237.9. Depth 4 adds nothing. Use `--mtp 3`.
  (memory `qwen4-mtp-update-2026-12`)
- PR 1 at 16K: Vulkan host K/V 232.1 (−5.5%); HIP coherent host K/V 117.0 (−37%); HIP non-coherent 159.6
  (−3.3%); MTP 0 host 87.4 (−6.3%); MTP 3 host 141.6 (−11.2%). With the head kept in VRAM: 140.3 vs 148.1
  (−5.3%); before that fix the same row was 126.9 vs 162.4 (−21.7%).
  (`docs/PR-hip-host-kv.md`, `docs/PR-hip-host-kv-head.md`)

## Dec 9 — GEMV `flat_load` fixes

- Decode 184.5 → 197.0 tok/s (`off`), 176.8 → 189.4 (`ram`) at 32K/16K/512; `gemvn_q8_0` 39.3 → 32.5 µs a launch;
  ~+7% at tg 512, ~+19% at pp 4096/tg 256. Greedy byte-identical.
- The same fix on the prefill GEMMs did nothing: 2913/2922 vs 2902–2942 tok/s; int8 `gemmi_*` 2955.2/2957.6 vs
  2964.7/2954.0. The `addrspace(1)` variant was reverted.
- Sources: `docs/NOTE-hip-flat-loads.md`, memory `flat-loads-gemv-vs-gemm`, commits `98663e9`/`14eb632`
  (upstream `b12a6a8`).

## Dec 9 — decode kernels and knobs

- Launch fusion, 16K: in-VRAM 82.5 → 85.7 tok/s (+4%), `ram` 76.1 → 78.5, `cache` 78.1 → 84.9; prefill unchanged.
- IQ4_XS LUT: GEMV 197 → 408 GB/s at 8192×2048 (Vulkan 448) and 524 → 633 at the vocab head (Vulkan 613).
- `STRATA_HIP_ATT_G=4`: 195.8/196.2 vs 194.0/194.3 at tg 512; 202.2 vs 200.6 at pp 4096/tg 256 (~1–1.5%);
  G=2 neutral, G=1 −2%.
- Dispatch/graphs: 193.4/193.2 with graph replay vs 191.4/192.4 without (~1%); every kernel wave32.
- Sources: commits `6e1e0210`, `c843ac7b`, `66cf7827`; memory `hip-dispatch-graphs`.

## Dec 6–12 — Vulkan `--kv-offload`

Documented 16K table (16K prefill + 256-token decode, 2 reps, `--mtp 0 --chunk 4096`):

| Backend | In VRAM (prefill/decode) | `ram` | `cache` |
|---|---|---|---|
| Vulkan | 2275 / 133.9 | 2275 / 118.9 | 2283 / 117.6 |
| HIP (pre-non-coherent) | 2499 / 82.5 | 2522 / 76.1 | 2513 / 78.1 |

- 8K (64-token decode, 3 reps): Vulkan in-VRAM 2638 / 133.8, `ram` 2598 / 118.9, `cache` 2630 / 119.8; block-cache
  hits 89–96% cold/warm, ~83% at 16K.
- Later 32K, pp 4096/tg 128, MTP 0, same session: in-VRAM 126.0/127.7; `STRATA_KV_HOST=0` 114.3 (−10%); `ram`
  113.5 (−10%); `cache` 123.5 (−3%). Prefill ~3100 in every mode; the cache costs 44 MB VRAM at 32K.
- Gather: `kv_gather` 193 µs a layer → plan 31 µs + copy 15 µs at 16K, 96.3% hits; decode 114.1 (`cache`) vs 118.9
  (`ram`) vs 133.8 (VRAM).
- HIP before the non-coherent change: 185.2 (`off`) / 117.0 (`ram`) / 149.5 (`cache`).
- Sources: `docs/PR-kv-offload-vulkan.md`, `docs/PR-kv-offload-hip.md`, the table added in commit `a787c90f`,
  commits `2f458f6a`/`d219fe7e`.

## Dec 13 — 1.8.3 rebase

- Cache vs ram recheck: 4K/MTP 3 225.0/224.1 vs 223.3/225.0; 16K/MTP 3 218.9 vs 219.2; 16K/MTP 0 116.5 vs 116.4.
  The earlier "cache regression" window (115–142 vs 166) was GPU clock state.
- Duplicate-expert MOE_NM re-port: −1% — decode 231.5 → 229.0; `moe_gemv_iq4_xs` 75 → 79 µs, `q4_k` 53 → 55;
  `q5_k` alone 38.3 → 36.1; still −1% with 60% of experts on host.
- Sources: `docs/NOTE-hip-branch-remaining.md`, memory `moe-nm-duplicate-experts-negative`.

## Dec 14 — 1.8.5 rebase

- 16K/MTP 3, pp 4096/tg 256: `off` 230.4/227.9; `ram` 218.9/218.7; `cache` 216.9/216.1; prefill ~3550. MTP 0:
  all modes ~90 once the window settles.
- Vulkan 16K: `off` 259.6 (first run, 200.3 with a 140.8–259.9 spread, is warmed up and discarded); `ram`
  245.5/246.8 (−5.2%); prefill ~3020.
- Decode-kernel A/B vs plain 1.8.5: base 222.3/220.9/220.1, branch (fusion + LUT) 229.7/228.3/229.5 (+3.7%),
  `ATT_G=4` 231.2/230.6/230.0 (+4.3%); prefill flat. MTP 0 parity (max 73.8 vs 74.0). In the throttled windows all
  binaries tie; fusion-vs-LUT is unresolved and the microbench is clock-limited.
- Sources: `docs/NOTE-hip-branch-remaining.md` (Measured context and "Decode-kernel measurement on 1.8.5").

## Cross-cutting facts

- **Bench variance:** HIP can read ~30% low for a whole window while Vulkan stays flat; on 2026-12-14 the swing
  reached ~45% (230 → 125 tok/s) and prefill fell only ~10%. Only same-session, interleaved A/B counts. See
  [ISSUE-hip-bench-variance.md](ISSUE-hip-bench-variance.md).
- **Exact offload parity needs a pinned expert budget:** `STRATA_EXPERT_MB=1024`; without it, placement alone moves
  logits (2,483,198 differing floats, max |Δ| 1.41).
- **`--kv-offload ram` ≡ `STRATA_KV_HOST=0` on Qwen4** within 1% — the 10 QSA layers are its only KV layers.
- **`cache` ≈ `ram` on this machine** once host reads are non-coherent, at both MTP 3 and MTP 0; the block cache is
  not a win here regardless of what the older tables show.
