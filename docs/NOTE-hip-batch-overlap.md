# Note: HIP batch overlap (multi-stream) — measured loss, reverted

Status: working note, untracked. Written 2026-12-18 after implementing and measuring
`STRATA_HIP_BATCH_OVERLAP` on gfx1100 (RX 7900 XTX, TheRock ROCm 7.17, Windows). The code was
reverted; nothing here is in the tree.

## What was tried

HIP's `batch` is a no-op (everything runs sequentially on one stream) while Vulkan's submits a
group's command buffer without waiting, so independent kernels overlap. The forward already adapts
to `batch_overlaps()` (e.g. `gate_paired` at `src/gpu_model.rs:5378`), so HIP never engages those
paths. The experiment: a third stream + dedicated event ring, launches alternating main/batch
within each group, event joins at group boundaries, graphs forced off (single-stream capture).

## What was measured (same-session interleaved A/B, flag on vs off, same binary)

| workload | off | on | delta |
|---|---|---|---|
| raw decode (mtp 0) | 90.5 | 36.9 tok/s | −59% |
| direct greedy (mtp 5, ratio 67) | 218.1 | 137.1 tok/s | −37% |
| coding short (temp 0.7) | 122.3 | 80.3 tok/s | −34% |
| coding long (temp 0.7) | 95.2 | 60.7 tok/s | −36% |

The loss is a fixed ~14 ms **per forward** (raw pays it every token, verify amortizes it over
~3.5 accepted tokens — the measured deltas match that split exactly): ~150-200 batch groups x 4
event ops (2 marks + 2 waits) at ~20 us an op on Windows HIP. The event-join overhead dwarfs
anything the overlap recovers. Correctness was fine (8/8 qwen4exp model tests passed with the flag
on; the only backend failure was `graph_records_once_and_replays`, an artifact of graphs being
forced off).

## Conclusion

Do not retry host-side multi-stream overlap on Windows HIP with per-group event joins; the runtime
call cost is the wall. If overlap is ever revisited, it needs either far fewer, larger groups or
device-side synchronization (graphs with multi-stream capture), not per-group host events.

## Related measurements from the same session (all same-window interleaved)

- Graph on/off at raw decode: neutral (117.27 vs 117.10 tok/s) — host launch issue keeps up.
- Small-GEMV fixed cost: 2048x512 Q8_0 measures 8.1 us HIP vs 5.5 us Vulkan for ~1.5 us of
  bandwidth work; `deltanet_speed` 19.3 us a layer on both backends for ~12 us of state traffic.
  Per-launch fixed cost ~5 us is real but attacking it from the host side (above) loses.
- `moe_gemv_iq4_xs` flat loads: already 0 in the current build (llvm-objdump audit of the hiprtc
  cache); the 10 flat loads in NOTE-hip-flat-loads.md are gone since the IQ4_XS LUT commit.
- Fork raw decode vs upstream, same window: +4.75% (92.63 vs 88.43 tok/s, 3 reps each) — parity;
  an earlier −1.5% reading was window noise.

## Also measured dead this session (same-session interleaved A/B)

- `STRATA_GEMV_BLOCK` 128/256/512 (global, `_DENSE`, `_MOE`): all within noise. An early
  both-128 +3.7% raw reading did not replicate (moe128 vs default +0.04% raw, −0.31% direct over
  3 reps); dense-128 alone is slightly worse. The launch-shape defaults are already tuned.
- `STRATA_HIP_VERIFY_ROWS` 4 vs 8 on coding: 8 is the better default (short +10.1% vs +4.4% at
  m4p67); long roughly tied. No change.
- `STRATA_HIP_DPP=0` (ds_bpermute instead of `__shfl_xor`): −0.9% raw, −0.9% direct. Dead.
- MOE-block-128 on coding long looked like +12% vs upstream in one window; the reps against
  default were +2.2%/+13.7% while the upstream controls themselves spread 79.6-88.2 tok/s —
  window noise, not a lever.
