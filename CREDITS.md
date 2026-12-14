# Credits

AMER is built on top of the work of upstream developers and community contributors. Full credit goes to all projects and authors listed below.

## Upstream

- **[larpcity/larp](https://github.com/larpcity/larp)** (GNU GPL v3.0)
  Core runtime, D3D12 backend, and DXIL shader translator. Original commit authorship is preserved in Git history.

## Upstream PRs & Contributors

Ported or adapted from `larpcity/larp`:

- **Memory, aliasing, and UI scaling:** `#443` (shoreline blue-fringe fix), `#5400` (unlocked heap creation & shared L0 shadow slab), `#5404` (reused copy heap), `#5690`, `#5693` (tile-by-tile `AliasPool`), `#5694` (`LARP_UI_HALF`), `#5963` (pager refusal backoff & texheap compaction).
- **Audio & XMA decoding:** `#4912` (full-precision XMA overlap carry), `#5534` (APU heap retention & bounds-checked step/notification writes), `#5577` (reject non-finite XMA carry samples).
- **Streaming, residency, and queue pacing:** `iPixzl` (async texture residency via `EnqueueMakeResident`, `#3261` bounded scalar table reads), `#1945` (mmap pipeline catalogs), `#3518` (`GetCachedBlob` guard), `#3635` (4-thread parallel texture detiling), `#3732` (epoch-safe `texevents` release), `#4764` (AVX2/BMI2 BCPack decoder), `#4910` (O(1) descriptor staging log), `#5071` (stale taken slot skip), `#5409` (batched fillclose checks), `#5484` (RT pre-copy UAV barriers), `#5706` (`LARP_SUBMIT_AHEAD`), `#5708` (quiet DXCache trim), `#6127` (DLSS 256-tile clamp).
- **Shader translator & fixes:**
  - `aptenstudio` (`#4426` sun-shadow min/max mip texel edge fix)
  - `BeegSchmooze` (`#3531` idle LDS read guards, carrying `#2404`, `#2410`)
  - `geektechniquestudios` (`#2998` atmospheric fog tile worklist bounds)
  - Other ported PRs: `#1998`, `#2004`, `#2805`, `#3260`, `#3656` (Native FP16), `#4293`, `#4326`, `#4409`, `#4871` (RT `TMin` clamp), `#4974`, `#5136`, `#5449`, `#5457`, `#5475`, `#5501`, `#5502`, `#5514`-`#5519`, `#5576`, `#5603`.

## Community Forks

- **[skuza-oss/vodka](https://github.com/skuza-oss/vodka)** (GNU GPL v3.0): Zero-GS `TOPO(19)` host expansion and vertex shaders, deferred thin command-list recording & COM pinning, waterfall eliminator ideas, DLSS-G `eWarnOutOfVRAM` handling, shader replacements, and launcher UX inspiration.
- **[VI-Ultrawide](https://github.com/outcome/VI-Ultrawide)** by outcome, via VODKA v0.7.1 (`0585b40`), with SixEyedVixen's 16:10 presets: native output and camera aspect patches adapted for AMER.
- **[flirsys/larp-fox](https://github.com/flirsys/larp-fox)** (GNU GPL v3.0): Hand-written shader replacements (`0184869d`, `3084ebdc`, `41a3abc0`).

## Legacy GPU Support (GTX 16xx / GTX 10xx)

The `bin\legacy\` binary (`larp-legacy.exe`) is built from `larpcity/larp` plus work ported from these community projects (all GPL-3.0):

- **[CheatoOfficial/pascalvodka](https://github.com/CheatoOfficial/pascalvodka)**: `LARP_RT_MISS` (substituted ray queries miss cleanly), `.miss.dxil` shader variants, the ambient-light stand-in (`ambient.rs`, credit to `beloooo`, `avatarmanz` and contributors named in its header), `meshemu.rs`, soft-shoulder exposure curve, and the no-RT skip list.
- **[cicicitroen/pascal-gtx10](https://github.com/cicicitroen/pascal-gtx10)**: Pascal pack, `d3d12.dll` mesh-shader proxy build and settings.
- **[paulotoddy234-coder/larp-pascal-gtx1050ti](https://github.com/paulotoddy234-coder/larp-pascal-gtx1050ti)** and **[cgz12345/larp-nomesh-patch](https://github.com/cgz12345/larp-nomesh-patch)**: GTX 10-series / no-mesh-shader research and reference configurations.
- **meshemu** (`bin\legacy\meshemu\`): mesh-shader emulation `d3d12.dll` by **JamieTheAnything** (FF7 Rebirth mesh-shaderless patch) and **JimmyMcThiccus**, GPL-3.0. Includes Microsoft DirectX Shader Compiler (`dxcompiler.dll`, LLVM/MIT/MS licenses in `meshemu\tools\dxc-licenses\`). Source and licenses are shipped beside the binaries.
- **Darp**: secondary LOD-bias research (`LARP_SECONDARY_BIAS`) used in the standard binary.

## Third-Party Libraries

- **SDL3** (`SDL3.dll`) - zlib License (https://libsdl.org/)
- **DirectX 12 Agility SDK** (`D3D12Core.dll`) - Microsoft Corporation
- **NVIDIA DLSS / AMD FSR** - Proprietary libraries owned by NVIDIA / AMD; not redistributed in AMER release archives.

If any attribution was missed, open an issue on [MorizBrasco/amer](https://github.com/MorizBrasco/amer) and it will be added right away.
