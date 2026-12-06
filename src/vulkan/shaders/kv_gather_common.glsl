// Shared by the QSA block-cache plan and copy kernels (`--kv-offload cache`).
#define MAXB 1024
layout(buffer_reference, std430, buffer_reference_align = 8) buffer Meta {
    uint64_t host_k; uint64_t host_v; uint64_t cache_k; uint64_t cache_v;
    uint64_t pt; uint64_t owner; uint64_t seen; uint64_t tasks; uint64_t task_n;
    uint64_t clock; uint64_t epoch; uint64_t faults; uint64_t sel; uint64_t step;
    uint nbs; uint slots; uint top; uint sst; uint k_row; uint v_row;
};
layout(buffer_reference, std430, buffer_reference_align = 8) buffer U64 { uint64_t v[]; };
