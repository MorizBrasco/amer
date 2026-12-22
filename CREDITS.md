# Credits & Copyright

## AMER Project

- **[MorizBrasco/amer](https://github.com/MorizBrasco/amer)** (GNU GPL v3.0 or later)
  Copyright (C) 2026 **Moriz Brasco**.
  Original AMER Launcher (`AmerLauncher.exe`), AMER shader/runtime optimizations, VRAM management, Frame Generation & Game Filter integrations, and release packaging.
  Any fork, copy, or redistribution of AMER code or binaries must preserve this attribution, `NOTICE`, `CREDITS.md`, and `LICENSE` per **GNU GPL v3.0 (Sections 4, 5 & 7b)**.

AMER is built on top of the work of upstream developers and community contributors. Full credit goes to the projects and authors below.

## Upstream

- **[larpcity/larp](https://github.com/larpcity/larp)** (GNU GPL v3.0)
  Core runtime, DirectX 12 backend, and shader translator. Original commit authorship is preserved in Git history.

## Community Projects

- **[skuza-oss/vodka](https://github.com/skuza-oss/vodka)** (GNU GPL v3.0) — Runtime optimizations, shader fixes, and launcher UX inspiration.
- **[flirsys/larp-fox](https://github.com/flirsys/larp-fox)** (GNU GPL v3.0) — Shader optimizations.
- **[CheatoOfficial/pascalvodka](https://github.com/CheatoOfficial/pascalvodka)**, **[cicicitroen/pascal-gtx10](https://github.com/cicicitroen/pascal-gtx10)**, **[DanShag/deVIant](https://github.com/DanShag/deVIant)**, **[paulotoddy234-coder/larp-pascal-gtx1050ti](https://github.com/paulotoddy234-coder/larp-pascal-gtx1050ti)**, and **[cgz12345/larp-nomesh-patch](https://github.com/cgz12345/larp-nomesh-patch)** (GNU GPL v3.0) — No-RT and legacy GTX GPU compatibility work (including contributors `beloooo` and `avatarmanz`).
- **meshemu** — Mesh-shader compatibility layer by **JamieTheAnything** and **JimmyMcThiccus** (GNU GPL v3.0), bundling Microsoft DirectX Shader Compiler (`dxcompiler.dll`, LLVM/MIT/Microsoft licenses included alongside the binary).

## Third-Party Libraries

- **SDL3** (`SDL3.dll`) — zlib License (https://libsdl.org/)
- **DirectX 12 Agility SDK** (`D3D12Core.dll`) — Microsoft Corporation
- **NVIDIA DLSS / AMD FSR / Intel XeSS** — Proprietary vendor libraries owned by NVIDIA, AMD, and Intel; downloaded on demand by the launcher with SHA-256 verification and not redistributed in release archives.
- **[dashdogy/MFG-Unlocker](https://github.com/dashdogy/MFG-Unlocker)** (MIT License) — Optional Multi-Frame Generation unlocker; downloaded on demand with SHA-256 verification and not redistributed in release archives.

If any attribution was missed, please open an issue on [MorizBrasco/amer](https://github.com/MorizBrasco/amer) and it will be added right away.
