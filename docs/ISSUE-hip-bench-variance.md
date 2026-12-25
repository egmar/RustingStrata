# HIP decode throughput drifts 30–45% between windows on an RX 7900 XTX; prefill does not

A description of the measurement anomaly for outside review. The numbers are ad-hoc session data, not a controlled
study; the point is to identify the cause and a clean way to measure.

## Environment

- AMD Radeon RX 7900 XTX (gfx1100, wave32, 24 GB), Windows 11 Pro 10.0.26100.
- TheRock ROCm/HIP 7.17 (`amdhip64_7.dll`, `hiprtc0717.dll`), no ROCm SDK on PATH; `HIP_PATH` set.
- Model: Qwen4-35B-A3B UD-IQ4_XS (10 QSA layers + 30 DeltaNet), q8 KV, MTP 3 unless stated.
- Command: `rustingstrata bench --model … --gpu --backend hip --mtp 3 --kv q8 --pp 4096 --tg 256 --reps 2..4
  --ctx 16384 --vram-margin 4096`, HIP graphs on by default. `bench` runs prefill then decode; the decode figure is
  a mean over reps, with the min–max range printed.
- For comparison: the same commands with `--backend vulkan`, and a GEMV microbenchmark (`gemv_types_speed`,
  `#[ignore]`, 60 reps per shape, ~1.2 ms of GPU work per shape).

## Observations

### 1. A whole evening (~2026-12-08 23:00–23:15) read ~30% low, HIP only

Same binary, same model/settings:

| | that window | next day, same binary |
|---|---:|---:|
| HIP `off` | 129.9 tok/s | 184.6 / 185.6 / 185.8 |
| HIP `ram` | 123.2 | 176.8 |
| Vulkan `off` | 249.4 | 245–249 (usual) |
| Vulkan `ram` | 231.2 | 231–232 (usual) |

Vulkan was normal in the same window. Three reruns the next day were tight.

### 2. 2026-12-14, one session, three successive states

Clean state (~20:44–20:47), tight ranges (e.g. 229.1–230.3 over reps):

| | decode | prefill |
|---|---:|---:|
| HIP `off` | 230.4 / 227.9 | ~3,530–3,580 |
| HIP `ram` | 218.9 / 218.7 | ~3,540 |
| HIP `cache` | 216.9 / 216.1 | ~3,560 |
| Vulkan `off` | 259.6 (first run 200.3, spread 140.8–259.9, discarded as warm-up) | ~3,000 |
| Vulkan `ram` | 245.5 / 246.8 | ~3,020 |

Minutes later, same binaries, all three of our HIP builds (base 1.8.5, fusion-only, feature branch) run
interleaved in the same order and reversed order:

| state | HIP decode (all binaries) | per-rep spread |
|---|---:|---|
| A | 155–170 tok/s | e.g. 140.5–169.1, 137.9–173.1 |
| B | ~120 tok/s | e.g. 111.0–129.2, 112.2–129.2 |

Prefill fell only to ~3,100–3,400 in those states. **All three binaries tied within each state**; the clean-state
+3.7% branch advantage disappeared entirely. Reversing the run order did not change that.

### 3. MTP 0 and the microbenchmark show the same state-dependence

- MTP 0: one window showed the branch 9% behind base; a later side-by-side check (graph on and graph off) gave
  67.9 vs 68.1 tok/s (max-of-reps 73.8 vs 74.0) — parity. The "regression" did not reproduce.
- `gemv_types_speed`, IQ4_XS 8192×2048: the **base** binary read 374 GB/s and then 661 GB/s across two runs; the
  branch read 621 and then 425. The measurement loop is ~1.2 ms per shape, so it cannot hold boost clocks.

## Experiment results (2026-12-14, degraded window ~22:03–22:07)

Window state: HIP `off` decode 158–174 tok/s (clean-window 227–230), prefill 3,450–3,530 tok/s (clean
3,530–3,580), expert residency 9,973/10,496 and hit rate 100% in both windows, MTP acceptance 100%, Windows
"High performance" power scheme.

1. **Pinned expert budget** (`STRATA_EXPERT_MB=1024`), two runs: decode 111.1 and 112.3 tok/s (ranges ±1 tok/s),
   residency 625/10,496, hit rate 63%. Stable, but slower — not a recovery. The unpinned residency was already
   identical to the clean window, so placement is not the window variable.
2. **Fixed large GEMV** (IQ4_XS 248320×2048, ~270 MB): 405.5 µs / 666 GB/s, against 672 GB/s in the clean window.
   Full bandwidth in the degraded window: MCLK/DRAM are not down.
3. **5.4 s heavy prefill, then decode in the same process** (16K tokens at 3,031 tok/s, decode follows within
   milliseconds): decode 159.0 tok/s (max 172.9), identical to the 1.2 s-prefill run (160.4, max 174.5). Forcing
   the card through sustained WMMA work does not rescue decode.
4. Side observations: GPU compute-engine utilization 74–90% during decode, 3D engines 0–2% (no other GPU client),
   CPU total 46–52% while the bench runs; 120 Hz display.

**Verdict on the proposed hypotheses.** Hypothesis 4 (VRAM sizing / WDDM paging) is rejected: residency is
unchanged and a pinned budget does not recover the rate. Hypotheses 1/2 as a simple DPM ramp are rejected: 5 s of
heavy prefill does not move decode, and the bandwidth-bound kernel reaches full speed. The state is decode-specific,
not a global core- or memory-clock throttle. Remaining plausible causes: a decode-only power/driver state (or a
per-kernel clock behavior that heavy work does not change), or host-side per-step cost — decode is
host-launch/sync bound while prefill is one long kernel, and the CPU sat at ~50% during the run (no clean-window CPU
baseline was captured).

## Instrumentation ready for the next window

`STRATA_HIP_STEP_TIME=1` (branch `exp/step-prof`, commit `1701287d`) records a timed event pair around every recorded-graph
replay, syncs it, and prints at exit:

```
hip step: 256 graph replays, 2279.3 ms of GPU time, 8.90 ms a replay
```

With `--mtp 0` there is exactly one replay a token, so the metric reads as GPU milliseconds a token; the decode rate
then gives the step's wall time. It syncs every replay, so throughput drops — compare replay milliseconds across
windows, not tok/s.

Baselines captured on 2026-12-14:

| state | normal decode | replays/token | GPU ms a replay | wall ms a token |
|---|---:|---:|---:|---:|
| MTP 0, clean (92.1 tok/s) | 92.1 | 1 | 8.90–8.94 | 10.9 |
| MTP 3, clean-ish (172.6 tok/s profiled) | — | 1 | 4.77 | — |
| MTP 3, degraded (normal 173.9–174.1) | 174 | 1 | 5.87 | 5.74 |

The replay time moved with the window (4.77 → 5.87 ms, +23%), the same direction as the throughput loss, which points
at the on-device replay stretching rather than only host submission. The comparison is not conclusive because the
4.77 ms baseline was captured while the window was in a mixed state; a profiled run during a full clean window
(normal ~229 tok/s) is still needed.

Repeated at 22:23–22:25, pairs in both orders:

| order | decode | GPU ms/replay |
|---|---:|---:|
| normal | 173.7–174.4 | — |
| profiled | 145.4–145.6 | 5.86–5.87 |
| normal (other state) | 146.5 | — |
| profiled (other state) | 172.7 | 4.79 |

The profiled rate is not comparable run to run — the per-replay sync changes which state the card settles into (the
two modes' rates were anti-correlated across pairs). The replay time is the usable signal: it varies 4.77 ↔ 5.87 ms
between windows, so the on-device replay does stretch. That the sync itself flips the state is further evidence for a
latch/power-state phenomenon, not steady host work.

Side checks in the same session: Defender real-time protection is on, but `MsMpEng` CPU did not move during a run
(delta 0 over ~6 s); the bench process ran at Normal priority; the `ProcessPowerThrottling` query failed on this
build (`GetProcessInformation` returned false), so EcoQoS is unverified; the Windows power scheme is High performance.
The window itself flipped between clean and degraded twice within ~15 minutes (MTP 0 92 → MTP 3 174 → MTP 0 92).

## What has been ruled out (or controlled)

- **A code change.** The same binary differs across windows; different binaries tie within a window; reversing
  binary order does not matter.
- **Graph capture.** A degraded window: graph on 68.1 vs graph off 68.2 tok/s. A clean window: 193.4 vs 191.4
  (~1%). No capture-failure lines in the logs.
- **Wave size.** Every kernel in the hiprtc-cached `.amdgcn` is wave32; the build rejects wave64.
- **Launch shape / register pressure** (from earlier work): `STRATA_GEMV_BLOCK_MOE` 128/512 and `STRATA_RPW_MOE`
  1/4 moved 191.5–194.8 against 194.5; `__launch_bounds__(256,2)` was neutral.
- **A single bad rep.** The reported mean shifts because an entire run's reps scatter; the max-of-reps is more
  stable but still moves with the state.
- **The benchmark's own warm-up.** Decode is measured after seconds of prefill; a cold-clock explanation has to
  persist across separate processes and tens of minutes, not just the first rep.
- **Expert placement / VRAM sizing / WDDM paging.** Residency was identical to the clean window; a pinned
  `STRATA_EXPERT_MB=1024` is stable but slower (see the experiment section).
- **Memory-clock throttle.** The ~270 MB GEMV reaches 666 GB/s in the degraded window.
- **A DPM ramp that heavy work would fix.** 5.4 s of prefill at full speed, decode immediately after, unchanged.

## Candidate causes, with the evidence for and against

1. **GPU DPM/DVFS state, workload-dependent (most likely).** Decode is a stream of small GEMV/MoE kernels
   (low occupancy, latency-bound); prefill is WMMA-dense and keeps the card busy. The governor may sit in a lower
   core/memory state for decode but not for prefill, and the state seems to persist for a whole window across
   processes. *For:* decode drops 45% while prefill drops 10%; the clean/bad states alternate in blocks of many
   minutes; Vulkan was stable in the Dec 8 window (different submission pattern may keep the card in a different
   state). *Against:* a process starting fresh after minutes should see the driver ramp up; no clock telemetry was
   captured.
2. **Memory-clock / Infinity-Cache state.** A bandwidth-bound kernel should suffer if mclk drops. *For:* the 2×
   GEMV microbench swing on a 9 MB (L2-resident) matrix. *Against:* the same swing on an L2-resident shape points
   more at core/L2 clock than at DRAM; prefill is also memory-heavy but held up.
3. **Host/CPU-side starvation.** Decode is host-launch and sync-heavy (even with graphs); prefill is one big
   kernel. A CPU power-plan change or background load (we ran benches right after `cargo build`) could starve the
   GPU in decode only. *For:* the per-rep scatter and the fact that decode, not prefill, is affected; Windows
   scheduling is opaque. *Against:* Vulkan decode is also host-driven and was stable on Dec 8.
4. **Expert-placement drift between runs.** `bench` sizes the expert cache from free VRAM and prints "plus N of
   10496 experts on the GPU". Desktop/other-app VRAM use (DWM reported ~7 GB in one session) can change N between
   windows; fewer resident experts slows decode, and prefill less so. *For:* it is exactly the kind of run-to-run
   confound that changes decode by tens of percent, and it is not pinned in these runs. *Against:* it should also
   move Vulkan, and the observed state changes happened within minutes. **This is the main untested confound —
   the "GPU memory:" line of every run should be captured.**
5. **Thermal/power-limit throttling after sustained benches.** The clean window came early; the degraded ones
   followed many runs. *For:* timing. *Against:* prefill only fell ~10%; a global power limit usually moves both.
6. **Driver/hiprtc state.** The kernel cache is content-addressed, so the same binary reuses identical kernels;
   unlikely.
7. **Other GPU clients (DWM, browser, Windows).** Would usually affect Vulkan too; not seen on Dec 8.

## Experiments that would decide it

- **Log the window state.** `amd-smi` / `rocm-smi` (or the Radeon overlay) sampling core clock, mclk, power and
  temperature during each run; correlate per-rep with the decode rate.
- **A fixed window sensor.** Run a long (10 s+) bandwidth or FMA kernel before and after each bench; its GB/s is a
  direct read of the current clock state.
- **Capture placement.** Record the "plus N of 10496 experts" line and the expert hit rate for every run, and pin
  `STRATA_EXPERT_MB=1024` for A/B runs to remove the confound.
- **Same-window Vulkan control.** Run Vulkan interleaved with HIP in every session; discard its first rep.
- **Power-plan control.** Windows High Performance, Radeon profiles/Chill off, browser closed; re-run the same
  matrix.
- **Check the trigger.** Alternate idle gaps vs back-to-back runs, and short vs long runs, to distinguish DVFS
  (state at process start) from thermal (state after sustained work).
- **Per-kernel timing.** `STRATA_HIP_TIME=1 STRATA_HIP_GRAPH=0`: if every kernel (including memsets/copies) is
  proportionally slower, it is clocks; if only the GEMV/MoE kernels are, it is contention or resource pressure.

## Working rules adopted from this

- Never compare HIP numbers across windows; A/B within one session, interleaved, ideally with the order reversed.
- Report max-of-reps (steady state) as well as the mean, and the min–max spread.
- Keep a same-window control (Vulkan, or a fixed kernel) and discard its first run.
- The only clean decode-kernel result so far is +3.7% at 16K/MTP 3 in the 2026-12-14 clean window; everything
  measured in a degraded window tied.
