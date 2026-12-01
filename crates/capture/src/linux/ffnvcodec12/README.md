NVIDIA's NVENC API header, API 12.0, the first with AV1, as FFmpeg's
nv-codec-headers packages it: `include/ffnvcodec/nvEncodeAPI.h` of tag
n12.0.16.1 (commit 451da99614412a7f9526ef301a5ee0c7a6f9ad76) of
https://github.com/FFmpeg/nv-codec-headers, unchanged. MIT licensed (see its
notice).

Only AV1 recording uses it (`nvenc.c` built a second time with `HCNV_AV1`):
NVIDIA's drivers take API 12.0 from 520 on, and every card with an AV1
encoder (RTX 40-series and newer) needs at least that driver. H.264 stays on
API 11.1 (`../ffnvcodec/`), so older drivers still encode it. The loader and
CUDA headers are the same in both releases: the AV1 build includes this
header first, and its include guard keeps `../ffnvcodec/nvEncodeAPI.h` out.
