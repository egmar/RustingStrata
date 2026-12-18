//! QSA KV block cache (`--kv-offload cache`): the QSA layers' K/V stay in host RAM while a small VRAM cache holds
//! the 4-cell blocks the indexer selects. `kv_gather.comp` plans the selected blocks and rewrites the cell lists;
//! `kv_gather_copy.comp` moves the misses. Both are per slot, so `--parallel` works.
use crate::backend::{Backend, Buf};
use super::{Layer, Mixer, QsaBufs, QSA_POOL};

/// One QSA layer's cache and its residency tables for one slot.
struct LayerCache {
    /// K and V blocks: `slots * QSA_POOL` positions, in the same row layout as the host caches.
    k: Buf,
    v: Buf,
    /// The descriptor the shaders read (host/cache addresses, table addresses, geometry).
    meta: Buf,
    /// block -> slot + 1 (0 = not resident).
    pt: Buf,
    /// slot -> block + 1 (0 = free).
    owner: Buf,
    /// The epoch that last selected a block, for eviction and deduplication.
    seen: Buf,
    /// (block | slot << 32) of the blocks to copy this forward.
    tasks: Buf,
    task_n: Buf,
    /// Round-robin eviction cursor.
    clock: Buf,
    /// A fresh selection epoch per gather.
    epoch: Buf,
    /// [fault, hits, misses].
    faults: Buf,
}

/// One slot's caches: one entry per layer of this part; `None` for non-QSA layers.
struct SlotCache {
    layers: Vec<Option<LayerCache>>,
}

pub(super) struct Cache {
    slots: Vec<SlotCache>,
    /// A zero block for invalidating page-table ranges with a device copy (no host copy, graph-safe).
    zero: Buf,
    /// Blocks a layer's cache holds.
    blocks: usize,
}

impl Cache {
    /// Allocate a cache for every QSA layer of every slot. `qsa` supplies the selection geometry (`top`, `nbs`,
    /// `sst`, `sel`), and `kv` the K/V values of one position. `slots` is the block count; it must exceed
    /// `qsa.top + 1` so every selected block can be resident at once.
    pub(super) fn new(gpu: &dyn Backend, layers: &[Layer], first: usize, ns: usize, qsa: &QsaBufs, slots: usize, kv: usize, hd: usize) -> anyhow::Result<Cache> {
        let k_row = gpu.kv_words(kv, hd) * 2;
        let v_row = gpu.kv_words_v(kv, hd) * 2;
        // The copy kernel moves a block in 8-byte words.
        anyhow::ensure!(k_row % 8 == 0 && v_row % 8 == 0, "KV offload cache: a row of {k_row}/{v_row} bytes is not 8-byte aligned");
        // A gather pins at most `top + 1` selected blocks (top full blocks plus a tail block), so `top + 2` slots
        // always leave one free or evictable slot per miss: a fault (every slot pinned) is impossible.
        anyhow::ensure!(slots > qsa.top + 1, "KV offload cache: {slots} slots for {} selected blocks", qsa.top + 1);
        anyhow::ensure!(slots <= 4096, "KV offload cache: {slots} slots exceed the shader's 4096-slot limit");
        let mut out = Vec::with_capacity(ns);
        for s in 0..ns {
            let mut cs: Vec<Option<LayerCache>> = (0..first + layers.len()).map(|_| None).collect();
            for (i, l) in layers.iter().enumerate() {
                let Mixer::Attn { kc, vc, qsa: Some(_), .. } = &l.mixer else { continue; };
                anyhow::ensure!(kc.len() == ns && vc.len() == ns, "KV offload cache: {ns} slots, {} K buffers", kc.len());
                let k = gpu.zeros::<u8>(slots * QSA_POOL * k_row)?;
                let v = gpu.zeros::<u8>(slots * QSA_POOL * v_row)?;
                let pt = gpu.zeros::<u32>(qsa.nbs)?;
                let owner = gpu.zeros::<u32>(slots)?;
                let seen = gpu.zeros::<u32>(qsa.nbs)?;
                let tasks = gpu.zeros::<u64>(slots)?;
                let task_n = gpu.zeros::<u32>(1)?;
                let clock = gpu.zeros::<u32>(1)?;
                let epoch = gpu.zeros::<u32>(1)?;
                let faults = gpu.zeros::<u32>(3)?;
                let meta = gpu.zeros::<u8>(120)?;
                // The shaders' `Meta`: twelve u64 addresses, then six u32 geometry fields (std430, 8-byte aligned).
                let addrs = [
                    kc[s].addr(), vc[s].addr(), k.addr(), v.addr(), pt.addr(), owner.addr(), seen.addr(),
                    tasks.addr(), task_n.addr(), clock.addr(), epoch.addr(), faults.addr(),
                ];
                let mut bytes = Vec::with_capacity(120);
                for a in addrs { bytes.extend_from_slice(&a.to_le_bytes()); }
                for x in [qsa.nbs, slots, qsa.top, qsa.sst, k_row, v_row] { bytes.extend_from_slice(&(x as u32).to_le_bytes()); }
                debug_assert_eq!(bytes.len(), 120);
                gpu.put(&bytes, &meta, 0)?;
                // The shaders read these with a 64-bit physical address; a wrong layout would fault at dispatch.
                let back = gpu.get::<u64>(&meta, 0, 12)?;
                anyhow::ensure!(back == addrs.to_vec(), "KV offload cache: meta descriptor did not round-trip");
                cs[first + i] = Some(LayerCache { k, v, meta, pt, owner, seen, tasks, task_n, clock, epoch, faults });
            }
            out.push(SlotCache { layers: cs });
        }
        Ok(Cache { slots: out, zero: gpu.zeros::<u8>(256)?, blocks: slots })
    }

    /// Gather layer `il` of `slot` for the row whose cell list is `sel` and position buffer is `step`. `None` when
    /// the layer has no cache or the backend cannot run the gather (then the caller reads the host K/V).
    pub(super) fn gather(&self, gpu: &dyn Backend, il: usize, slot: usize, sel: u64, step: u64) -> anyhow::Result<Option<(u64, u64)>> {
        let Some(l) = self.slots.get(slot).and_then(|s| s.layers.get(il)).and_then(Option::as_ref) else { return Ok(None) };
        if !gpu.qsa_cache(l.meta.addr(), sel, step)? { return Ok(None); }
        Ok(Some((l.k.addr(), l.v.addr())))
    }

    /// Forget the blocks written by a multi-row verify (MTP/draft/ngram) in `slot`. The gather does not run for
    /// `nt > 1`, so those blocks would otherwise stay resident with their old contents. The range is widened to
    /// cover both possible position bases.
    pub(super) fn invalidate(&self, gpu: &dyn Backend, slot: usize, pos: usize, nt: usize) -> anyhow::Result<()> {
        let first = pos.saturating_sub(nt) / QSA_POOL;
        let last = (pos + nt) / QSA_POOL;
        let Some(s) = self.slots.get(slot) else { return Ok(()) };
        for l in s.layers.iter().flatten() {
            let mut at = first * 4;
            let mut n = ((last + 1 - first) * 4).min(l.pt.len().saturating_sub(at));
            while n > 0 {
                let c = n.min(self.zero.len());
                gpu.dtod(&self.zero, 0, &l.pt, at, c)?;
                at += c;
                n -= c;
            }
        }
        Ok(())
    }

    /// Forget every block in every slot. Call when the host K/V was rewritten wholesale (prefill, reset, unpark).
    /// The block buffers need no clearing; a slot is read only after its block was copied.
    pub(super) fn clear(&self, gpu: &dyn Backend) -> anyhow::Result<()> {
        for s in &self.slots {
            for l in s.layers.iter().flatten() {
                for b in [&l.pt, &l.owner, &l.seen, &l.task_n, &l.clock, &l.epoch, &l.faults] { gpu.memset(b)?; }
            }
        }
        Ok(())
    }

    /// Non-zero when a shader could not find a slot (tests assert zero).
    pub(super) fn faults(&self, gpu: &dyn Backend) -> anyhow::Result<usize> {
        let mut n = 0u32;
        for s in &self.slots { for l in s.layers.iter().flatten() { n |= gpu.get::<u32>(&l.faults, 0, 1)?[0]; } }
        Ok(n as usize)
    }

    /// `(hits, misses)` over the selected blocks since load, for the profiling line.
    pub(super) fn stats(&self, gpu: &dyn Backend) -> anyhow::Result<(usize, usize)> {
        let (mut h, mut m) = (0usize, 0usize);
        for s in &self.slots {
            for l in s.layers.iter().flatten() {
                let v = gpu.get::<u32>(&l.faults, 1, 2)?;
                h += v[0] as usize;
                m += v[1] as usize;
            }
        }
        Ok((h, m))
    }

    pub(super) fn slots(&self) -> usize { self.blocks }

    /// Bytes of VRAM the caches, tables and descriptors take.
    pub(super) fn bytes(&self) -> usize {
        self.slots.iter().flat_map(|s| s.layers.iter().flatten()).map(|l| l.k.len() + l.v.len() + l.pt.len()
            + l.owner.len() + l.seen.len() + l.tasks.len() + l.task_n.len() + l.clock.len() + l.epoch.len()
            + l.faults.len() + l.meta.len()).sum()
    }
}
