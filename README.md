<div align="center">

<img src="assets/amer-logo-v600.png" alt="AMER Logo" width="104" />

# AMER

Windows launcher and game runtime (**Native PC**, **Classic**, and **No-RT / Legacy**) by Moriz Brasco.<br/>
Latest: [**v7.0.6**](https://github.com/MorizBrasco/amer/releases/tag/v7.0.6) · Community: [**Fluxer**](https://fluxer.gg/kvPo2lIi)

[![Buy Me a Coffee](https://img.shields.io/badge/Ko--fi-Buy%20me%20a%20coffee-FF5E5B?style=for-the-badge&logo=ko-fi&logoColor=white)](https://ko-fi.com/morizbrasco)

[English](#english) · [Bahasa Indonesia](#bahasa-indonesia) · [Performance](#performance) · [Support](#support) · [Credits](CREDITS.md) · [GPL-3.0](LICENSE)

</div>

---

## English

### What's New in v7.0.6
- **VRAM & Stability:** **~220 MB lower GPU VRAM usage** (plus extra headroom on 4 GB GPUs) for smoother, more consistent performance across 4 GB and 6 GB GPUs (no full shader rebuild required).
- **Visual Fixes:** Fixed character clothing & building facade flickering on NVIDIA GPUs, plus indoor glare issues on `1360x768` (`1366x768`) displays.

<details>
<summary>Previous releases (v6.0.0 – v7.0.5)</summary>

- **v7.0.5:** Live **Yellow Filter** slider (`0%–100%`), cleaner lighting/visuals, Windows 10/11 stability improvements, and built-in **Discord Rich Presence**.

- **v7.0.4:** 1-click **Original / Natural / Next-Gen** presets (Native PC), built-in RTX 40 Multi Frame Gen (`3x–6x`), stronger 4 GB / 6 GB VRAM stability, cleaner F9 HUD, and a refreshed launcher layout.

- **v7.0.3:** Hotfix for smoother 4 GB VRAM memory handling (no shader preload required).
- **v7.0.2:** Better VRAM handling & pause map smoothness, improved Native DLSS Multi-Frame Generation, 4 GB mode & extra resolutions, Export/Import settings, and full DualSense controls in Native PC.
- **v7.0.1:** Smoother VRAM & gameplay in long sessions, extra crash protection, improved mouse map controls, `Keyboard & Mouse` toggle, and smarter system warnings.
- **v7.0.0:** New Native PC engine with 1-click setup, redesigned dark launcher, synced `F9` / `F10` in-game menus, built-in keybind editor, full Frame Generation across both engines, and cleaner mod management.
- **v6.1.4:** Fixed random GPU crashes and RT OFF lighting/shadow issues.
- **v6.1.1 – v6.1.3:** Faster texture loading on 4 GB GPUs and fewer cutscene freezes.
- **v6.0.0 – v6.1.0:** Higher FPS, faster shader cache, 4 GB / 6 GB / 8 GB modes, No-RT / Legacy support, Game Filter, Crowd/Traffic sliders, and `PLAY + MODS`.

</details>

### Requirements
- **OS:** Windows 10 / 11 64-bit
- **GPU:** RTX 20-series+ / RX 6000+ (6 GB+ VRAM) for **Native PC** & **Classic RT ON**; GTX 16xx / 10xx use **Classic No-RT / Legacy**
- **RAM / Disk:** 16 GB RAM (+ SSD pagefile) and ~25 GB free SSD space
- **NVIDIA driver:** `616.92` or `617.42` recommended (`621.x` has known crashes)

### Quick Setup
1. **Download / Update:** Get `AMER-v7.0.6-Win64.zip` from [Releases](https://github.com/MorizBrasco/amer/releases) and extract to an SSD, or accept the update inside `AmerLauncher.exe`.
2. **First Run:** Open `AmerLauncher.exe`, pick your game folder, and follow the **Setup** tab (including 1-click **Fix Pagefile** on 16 GB RAM PCs).
3. **Setup Native PC (1×):** Click **Native** (or **Setup → Setup Native PC**) once to set up the new engine from your own game folder.
4. **Play:** Click **Compile Shaders** once, then **PLAY** (or **PLAY + MODS**). Press **F9** for FPS overlay and **F10** for in-game settings.

### Troubleshooting
- **Low FPS (~15 FPS) on 6 GB GPU:** Keep **VRAM Mode `6 GB`**, **Profile `Series S`**, and **Tuning `Tuned`**.
- **Laptop using integrated GPU / crashes:** Use **Setup → Set High-Perf GPU** and **Set Shader Heap**.
- **Bad settings or crashes:** Check the **Logs** tab or click **Reset Graphics** in Settings.

---

## Bahasa Indonesia

### Yang Baru di v7.0.6
- **VRAM & Stabilitas:** **Hemat ~220 MB VRAM GPU** (ditambah headroom ekstra di GPU 4 GB) untuk performa lebih stabil dan konsisten di GPU 4 GB dan 6 GB (tanpa rebuild shader penuh).
- **Perbaikan Visual:** Perbaikan flicker baju karakter & dinding/fasad bangunan pada GPU NVIDIA, serta perbaikan glare interior pada layar `1360x768` (`1366x768`).

<details>
<summary>Rilis sebelumnya (v6.0.0 – v7.0.5)</summary>

- **v7.0.5:** Slider **Yellow Filter** (`0%–100%`), visual & pencahayaan lebih bersih, peningkatan stabilitas Windows 10/11, dan **Discord Rich Presence** bawaan.

- **v7.0.4:** Preset 1-klik **Original / Natural / Next-Gen** (Native PC), built-in RTX 40 Multi Frame Gen (`3x–6x`), stabilitas VRAM 4 GB / 6 GB lebih solid, overlay F9 baru, dan tampilan launcher lebih rapi.

- **v7.0.3:** Hotfix untuk penanganan VRAM 4 GB yang lebih stabil dan lancar (tanpa compile shader ulang).
- **v7.0.2:** Manajemen VRAM & pause map lebih mulus, DLSS Multi-Frame Generation Native PC lebih baik, mode 4 GB & resolusi tambahan, Export/Import setting, dan kontrol DualSense penuh di Native PC.
- **v7.0.1:** Manajemen VRAM & gameplay lebih mulus saat main lama, perlindungan crash tambahan, kursor map lebih nyaman, toggle `Keyboard & Mouse`, dan peringatan sistem lebih akurat.
- **v7.0.0:** Engine Native PC baru dengan setup 1-klik, tampilan launcher gelap baru, menu in-game `F9` & `F10` tersinkron, editor keybind bawaan, Frame Generation penuh di kedua engine, dan manajemen mod lebih rapi.
- **v6.1.4:** Perbaikan crash GPU acak serta pencahayaan/bayangan RT OFF.
- **v6.1.1 – v6.1.3:** Pemuatan tekstur lebih cepat di GPU 4 GB dan pengurangan freeze cutscene.
- **v6.0.0 – v6.1.0:** FPS lebih tinggi, cache shader lebih cepat, mode 4 GB / 6 GB / 8 GB, dukungan No-RT / Legacy, Game Filter, slider Crowd/Traffic, dan `PLAY + MODS`.

</details>

### Syarat Sistem
- **OS:** Windows 10 / 11 64-bit
- **GPU:** RTX 20-series+ / RX 6000+ (VRAM 6 GB+) untuk **Native PC** & **Classic RT ON**; GTX 16xx / 10xx pakai **Classic No-RT / Legacy**
- **RAM / Disk:** RAM 16 GB (+ pagefile SSD) dan sisa SSD ~25 GB
- **Driver NVIDIA:** disarankan `616.92` atau `617.42` (`621.x` sering crash)

### Cara Pasang
1. **Download / Update:** Unduh `AMER-v7.0.6-Win64.zip` di [Releases](https://github.com/MorizBrasco/amer/releases) lalu ekstrak ke SSD, atau terima auto-update di `AmerLauncher.exe`.
2. **Jalankan Pertama:** Buka `AmerLauncher.exe`, pilih folder game kamu, lalu ikuti tab **Setup** (termasuk 1-klik **Fix Pagefile** untuk RAM 16 GB).
3. **Setup Native PC (1×):** Klik **Native** (atau **Setup → Setup Native PC**) sekali untuk menyiapkan engine baru dari folder game kamu.
4. **Main:** Klik **Compile Shaders** 1×, lalu **PLAY** (atau **PLAY + MODS**). Tekan **F9** untuk overlay FPS dan **F10** untuk menu pengaturan.

### Masalah Umum
- **FPS turun (~15 FPS) di GPU 6 GB:** Pastikan **VRAM Mode `6 GB`**, **Profile `Series S`**, dan **Tuning `Tuned`**.
- **Laptop jalan di GPU bawaan / crash:** Klik **Setup → Set High-Perf GPU** dan **Set Shader Heap**.
- **Salah setting atau crash:** Cek tab **Logs** atau klik **Reset Graphics** di Settings.

---

## Performance

RTX 4050 Laptop 6 GB · 16 GB RAM · `1920x1080` · DLSS · Full Texture:

| Mode | Typical FPS |
|---|---|
| **Native PC** (RT ON, FG OFF) | `30 – 38 FPS` |
| **Native PC + Frame Gen `2x`** | `60 – 75 FPS` |
| **Classic** (RT ON, FG OFF) | `28 – 35 FPS` |
| **Classic No-RT** (RT OFF) | `34 – 43 FPS` |

---

## Support

If AMER helps you play smoother, you can support the project on Ko-fi (also linked inside `AmerLauncher.exe`):

[![Buy Me a Coffee](https://img.shields.io/badge/Ko--fi-Buy%20me%20a%20coffee-FF5E5B?style=for-the-badge&logo=ko-fi&logoColor=white)](https://ko-fi.com/morizbrasco)

---

## License & Credits

Copyright (C) 2026 **Moriz Brasco** ([MorizBrasco/amer](https://github.com/MorizBrasco/amer)) — **GNU GPL v3.0 or later** ([LICENSE](LICENSE), [NOTICE](NOTICE), [CREDITS.md](CREDITS.md)). No game files or copyrighted assets are included.
