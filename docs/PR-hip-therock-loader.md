# PR — HIP: versioned `hiprtc`/`amdhip64` names

> Branch `pr/hip-therock-loader`, one commit from `origin/main` (`6a41cfab`, v1.8.3).

## Title

`hip: find the versioned hiprtc/amdhip64 a fixed name list misses`

## Problem

On Windows the loader tries `hiprtc0702.dll` down to `hiprtc0601.dll`, then the bare names, then
`%HIP_PATH%\bin`. A TheRock tree ships **`hiprtc0717.dll`**, which is in neither list, so HIP fails to open:

```
error: hiprtc is required to compile the kernels: HIP init: no hiprtc: ...\hiprtc0702.dll: not loadable ...
```

The only workaround is `STRATA_HIPRTC=<full path>`.

## Fix

- Search the `bin` and `lib` folders of `ROCM_PATH`, `HIP_PATH`, `ROCM_HOME` and `HIP_ROOT` for files whose name
  starts with `hiprtc`, `amdhip64` or `hipblas` and ends with `.dll`/`.so`/`.dylib`, after the fixed names.
- Absolute paths already load with `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR`, so the tree's `amd_comgr.dll` and builtins
  resolve beside the library.
- `docs/HIP.md` says what Windows searches, and no longer says Windows is untested.

## Verification

RX 7900 XTX (gfx1100), TheRock 10.2.0, Windows 11, with only `HIP_PATH=D:\Tools\AMD\TheRock` and **no**
`STRATA_HIPRTC`:

```
hip: AMD Radeon RX 7900 XTX (gfx1100, wave32, 65536 B shared memory a block)
compiling HIP kernels for gfx1100 with hiprtc 9.0
```

`rustingstrata bench` loads and runs. Runtimes whose library names are in the fixed list search the same paths as
before (the scan only appends candidates), and `STRATA_HIP`/`STRATA_HIPRTC` still replace the search entirely.

## Testing

- `cargo build --release`.
- Manual bench on the setup above; no GPU-behaviour change.
