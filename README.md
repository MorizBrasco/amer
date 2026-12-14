<div align="center">
  <img src="assets/amer-icon.png" alt="AMER" width="76" height="76" />
  <h1>AMER</h1>
  <p>Custom D3D12 fork of <a href="https://github.com/larpcity/larp">larpcity/larp</a> and native Windows launcher by Moriz Brasco.<br/>Tuned for 6 GB VRAM GPUs, faster on 8 GB+ too.</p>
  <p>
    <a href="#english">English</a> &nbsp;|&nbsp;
    <a href="#bahasa-indonesia">Bahasa Indonesia</a> &nbsp;|&nbsp;
    <a href="#benchmark">Benchmark</a> &nbsp;|&nbsp;
    <a href="#building-from-source">Build</a> &nbsp;|&nbsp;
    <a href="CREDITS.md">Credits</a> &nbsp;|&nbsp;
    <a href="LICENSE">GPL-3.0</a>
  </p>
</div>

<p align="center">
  <img src="assets/launcher-dark.png" alt="AMER Launcher" width="840" />
</p>

<details>
<summary>More screenshots (Settings &amp; Light Theme)</summary>
<br/>
<p align="center">
  <img src="assets/launcher-settings.png" alt="AMER Settings" width="820" />
  <br/><br/>
  <img src="assets/launcher-light.png" alt="AMER Light Theme" width="820" />
</p>
</details>

---

# English

## Requirements

| | Minimum (6 GB) | Recommended (8 GB+) |
| :--- | :--- | :--- |
| OS | Windows 10 / 11 64-bit | Windows 11 64-bit |
| CPU | x86-64-v3 (AVX2 required) | 6+ cores with AVX2 |
| GPU | RTX 20-series+ / RX 6000+ (DX12 SM 6.6, Mesh Shaders, DXR 1.1; 6 GB VRAM) | RTX 30/40/50 (8 GB+ VRAM) |
| RAM | 16 GB dual-channel + SSD pagefile | 16-32 GB |
| Disk | SSD (~20 GB free for shader cache) | NVMe SSD |

NVIDIA note: driver **616.92** is the most stable version tested so far (**621.x** currently has known DXGI crash and Frame Generation issues).

### GPU Modes (new in v5.2.5)

The **GPU Mode** dropdown on the **Play** page (default **Auto**, detected from your GPU) picks the runtime:

| Mode | For | What it runs | Status |
| :--- | :--- | :--- | :--- |
| `Standard (RTX / RX 6000+)` | RTX 20/30/40/50, RX 6000+ | `bin\larp.exe`, full ray tracing + mesh shaders | Tested on RTX 4050 |
| `No-RT (GTX 16xx)` | GTX 1650 / 1660 family (mesh shaders, no RT) | `bin\legacy\larp-legacy.exe`, ray queries miss cleanly + ambient-light stand-in (darker indirect lighting than RT) | Boots and runs on RTX 4050 with `LARP_RT_MISS=1` forced; **not yet tested on a real GTX 16xx** |
| `Legacy (GTX 10xx)` | GTX 9xx/10xx, Pascal/Maxwell/Volta | Same as No-RT plus the `meshemu` mesh-shader proxy (`d3d12.dll`) | **Untested on real hardware**; slow (mesh draws emulated), needs community reports |

Each mode keeps its own shader/pipeline cache (`cache\` vs `cache\legacy\`), so switching modes never invalidates the other. Standard-mode players are unaffected by the legacy files. AMD RX 5000 and older are unverified. Report results in Issues.

## Setup Guide

### 1. Windows Pagefile Setup (12-16 GB RAM - Do First)
Recommended on 12-16 GB RAM PCs before compiling shaders or playing, to prevent out-of-commit crashes/stalls (`AmerLauncher.exe` now checks this automatically and provides a 1-click **Fix Pagefile** button):
1. Press `Win + R`, type `SystemPropertiesPerformance.exe`, and press **Enter**.
2. Open the **Advanced** tab, then click **Change...** under **Virtual memory**.
3. Uncheck **Automatically manage paging file size for all drives**.
4. Select an **SSD** drive with at least **35 GB** free space, choose **Custom size**, and set:
   - **Initial size (MB):** `16384` (or `24576` if space allows)
   - **Maximum size (MB):** `32768`
   *(Alternatively, select **System managed size** on your SSD.)*
5. Click **Set**, then **OK**, and restart Windows so the new commit limit takes effect.

### 2. Download & Extract
1. Download the latest `AMER-*-Win64.zip` from [Releases](https://github.com/MorizBrasco/amer/releases) and verify it against `SHA256SUMS.txt`:
   ```powershell
   Get-FileHash -Algorithm SHA256 .\AMER-*-Win64.zip
   ```
2. Extract to an SSD folder (e.g. `D:\AMER`).
3. **DLSS / FSR:** NVIDIA DLSS and AMD FSR DLLs are not bundled in the ZIP. You can copy `bin\dlss\` and `bin\fsr\` from an existing install (for VODKA, copy its root `dlss\` and `fsr\` folders into `bin\`), or download official SHA-256 verified DLLs directly inside **`AmerLauncher.exe`** (**Play** prompt or **Setup -> Upscaler DLLs**).

### 3. First Launch
1. Run **`AmerLauncher.exe`** (~205 KB, `.NET 4.8` native, ~24 MB RAM, 0 MB VRAM).
   Because it is unsigned, Windows SmartScreen may ask first. Click **More info -> Run anyway**, or compile it yourself from `launcher/`.
2. Click **Select Game Folder** (or open **Setup -> Fix Recommended**) and choose the folder containing `game_scarlett_master.exe`.
3. Adjust your options on the **Play** tuning grid (everything auto-saves).
4. **Existing saves:** AMER never overwrites saves. Existing saves in `.\data\` or `%LOCALAPPDATA%\larp\data\` are detected and carried over automatically (original files stay untouched). For saves in another custom folder, use **Setup -> Import Saves...**.

**16:10 displays.** On Xbox Series build 1.0.2.1, select `1920x1200` or another 16:10 preset under **Play → Resolution & Ray Tracing** for native output. Under **Settings → Graphics → HUD Placement**, choose **centered** for a centered 16:9 HUD area or **screen edges** to use the full display. The same setting is in **F10 → Picture**. Restart the game to apply the layout.

### 4. Recommended Settings

| Setting | 6 GB GPU | 8 GB+ GPU |
| :--- | :--- | :--- |
| Resolution | Native (1920x1080) | Native (1080p / 1440p) |
| Frame Rate Cap | `30`, `60`, or `Uncap` | `60` or `Uncap` |
| Upscaler & Scale | `dlss` / `fsr` at `0.50` (auto with 6 GB opt) | `dlss` / `fsr` at `0.58` - `0.667` |
| Frame Generation | `off` (Native) or `2x` `dlss` (+224 MB VRAM) | `off` or `2x` `dlss` |
| NVIDIA Reflex (`Settings`) | `Auto` (ON with FG, OFF in Native) | `Auto` |
| Texture Detail | `full` | `full` |
| 6 GB VRAM Optimization | **ON** (auto on <= 6 GB) | **OFF** |
| Console Profile (`Advanced`) | `series-s` | `series-x` or `series-s` |

- **`6 GB VRAM Optimization`:** turns on Tier-A heap tuning (`LARP_TIER_A_TUNE=1`), 4K-to-1080p UI target scaling (`LARP_UI_HALF=1`, saves ~420 MB VRAM with 0% visual loss), `0.50` render scale, async residency, `series-s`, and `Auto` stream budget.
- **`default` in Settings:** leaves the key out of `settings.ini` so the console profile's stock value is used. Any changed option gets a red dot and a `settings.ini.launcher.bak` backup is saved automatically.

### 5. Compile Shaders & Play
1. On first setup (or after a compiler update), click **`Compile Shaders`** once and wait for it to finish. You do not need to run it again for the same build.
2. Click **`PLAY`**.

### 6. Controller & Controls
- Gamepads work out of the box via `bin\SDL3.dll`. Change button icons in **Settings -> Controls -> Button Prompts**.
- Click **Edit controls.ini** in **Settings -> Controls** to remap keyboard/mouse. Press **F10** in-game for the overlay menu.

## Troubleshooting

- **FPS drops to ~15 FPS on 6 GB GPUs:** VRAM spilled into system RAM over PCIe. Keep **6 GB VRAM Optimization ON**, **Frame Generation OFF**, and **Console Profile** on `series-s`.
- **Optimus laptop using iGPU:** open **Settings -> Advanced** and click **Set High-Perf GPU** (no admin required).
- **NVIDIA `0x887A0005` Device Lost crash:** click **Fix Shader Heap** on the **Play** tab (or **Settings -> Advanced -> Set Shader Heap**) to raise `larp.exe`'s NVIDIA Shader Heap from 512 MiB to `1024 MiB` (6 GB) / `2048 MiB` (8 GB+).
- **Game freezes/stalls or low commit headroom (`12-16 GB RAM`):** click **Fix Pagefile** inside `AmerLauncher.exe` (or **Settings -> Advanced -> Windows Pagefile**) to configure `24-32 GB`, then restart Windows.
- **Crash or bad `settings.ini` tweak:** check the **Logs** tab (`logs\play.log`), or click **Restore Backup** in **Settings -> Advanced**.
- **Uneven 30/60 FPS pacing on 144 Hz laptops:** enable **Temporary 60 Hz** in **Settings -> Advanced** (auto-restores 144 Hz on exit).

---

# Bahasa Indonesia

## Syarat Sistem

| | Minimal (6 GB) | Rekomendasi (8 GB+) |
| :--- | :--- | :--- |
| OS | Windows 10 / 11 64-bit | Windows 11 64-bit |
| CPU | x86-64-v3 (wajib AVX2) | 6+ core AVX2 |
| GPU | RTX 20-series+ / RX 6000+ (DX12 SM 6.6, Mesh Shaders, DXR 1.1; 6 GB VRAM) | RTX 30/40/50 (8 GB+ VRAM) |
| RAM | 16 GB dual-channel + pagefile SSD | 16-32 GB |
| Disk | SSD (sisa ~20 GB buat cache shader) | NVMe SSD |

Catatan NVIDIA: driver **616.92** paling stabil sejauh ini (**621.x** masih sering kena crash DXGI dan masalah Frame Generation).

### Mode GPU (baru di v5.2.5)

Dropdown **GPU Mode** di halaman **Play** (default **Auto**, dideteksi dari GPU kamu):

| Mode | Untuk | Menjalankan | Status |
| :--- | :--- | :--- | :--- |
| `Standard (RTX / RX 6000+)` | RTX 20/30/40/50, RX 6000+ | `bin\larp.exe`, ray tracing penuh | Teruji di RTX 4050 |
| `No-RT (GTX 16xx)` | GTX 1650 / 1660 | `bin\legacy\larp-legacy.exe`, RT dimatikan + ambient pengganti (cahaya tidak langsung lebih gelap) | Jalan di RTX 4050 dengan `LARP_RT_MISS=1` dipaksa; **belum dites di GTX 16xx asli** |
| `Legacy (GTX 10xx)` | GTX 9xx/10xx | Sama dengan No-RT + proxy `meshemu` (`d3d12.dll`) | **Belum dites di hardware asli**, lambat, butuh laporan komunitas |

Cache tiap mode terpisah (`cache\` vs `cache\legacy\`), jadi pindah mode tidak merusak cache mode lain. Pemakai Standard tidak terpengaruh file legacy.

## Tutorial Instalasi & Pemakaian

### 1. Atur Pagefile Windows (RAM 16 GB - Lakukan Pertama)
Sangat disarankan untuk PC/laptop RAM 16 GB sebelum compile shader atau main, supaya tidak crash kehabisan commit memory:
1. Tekan `Win + R`, ketik `SystemPropertiesPerformance.exe`, lalu tekan **Enter**.
2. Buka tab **Advanced**, lalu klik **Change...** di bagian **Virtual memory**.
3. Hilangkan centang **Automatically manage paging file size for all drives**.
4. Pilih drive **SSD** yang masih punya ruang kosong minimal **35 GB**, pilih **Custom size**, lalu isi:
   - **Initial size (MB):** `16384` (atau `24576` jika SSD masih lega)
   - **Maximum size (MB):** `32768`
   *(Atau pilih **System managed size** pada drive SSD tersebut.)*
5. Klik **Set**, klik **OK**, lalu restart Windows agar ukuran pagefile baru aktif.

### 2. Download & Ekstrak
1. Download `AMER-*-Win64.zip` terbaru di [Releases](https://github.com/MorizBrasco/amer/releases) dan cek hash-nya terhadap `SHA256SUMS.txt`:
   ```powershell
   Get-FileHash -Algorithm SHA256 .\AMER-*-Win64.zip
   ```
2. Ekstrak ke folder di SSD (misal `D:\AMER`).
3. **DLSS / FSR:** DLL resmi NVIDIA DLSS dan AMD FSR tidak ikut dibundel di ZIP. Kamu bisa menyalin folder `bin\dlss\` dan `bin\fsr\` dari instalasi Larp lama (kalau dari VODKA, salin folder `dlss\` dan `fsr\` ke dalam `bin\`), atau download langsung yang versi resmi terverifikasi SHA-256 lewat tombol di **`AmerLauncher.exe`** (tombol di **Play** atau **Setup -> Upscaler DLLs**).

### 3. Jalankan Pertama Kali
1. Buka **`AmerLauncher.exe`** (~205 KB, native `.NET 4.8`, ~24 MB RAM, 0 MB VRAM).
   Kalau Windows SmartScreen muncul karena file belum di-sign, klik **More info -> Run anyway**, atau compile sendiri dari `launcher/`.
2. Klik **Select Game Folder** (atau buka **Setup -> Fix Recommended**), lalu pilih folder yang berisi `game_scarlett_master.exe`.
3. Atur konfigurasi di grid **Play** (semua langsung tersimpan otomatis).
4. **Lanjut save-an lama:** AMER tidak menimpa save game. Save lama di `.\data\` maupun `%LOCALAPPDATA%\larp\data\` otomatis terdeteksi dan dilanjutkan (file asli tetap utuh). Jika save ada di folder lain, gunakan **Setup -> Import Saves...**.

### 4. Rekomendasi Setting

| Setting | GPU 6 GB | GPU 8 GB+ |
| :--- | :--- | :--- |
| Resolution | Resolusi asli (1920x1080) | Resolusi asli (1080p / 1440p) |
| Frame Rate Cap | `30`, `60`, atau `Uncap` | `60` atau `Uncap` |
| Upscaler & Scale | `dlss` / `fsr` di `0.50` (otomatis dengan opt 6 GB) | `dlss` / `fsr` di `0.58` - `0.667` |
| Frame Generation | `off` (Native) atau `2x` `dlss` (+224 MB VRAM) | `off` atau `2x` `dlss` |
| NVIDIA Reflex (`Settings`) | `Auto` (ON saat FG, OFF saat Native) | `Auto` |
| Texture Detail | `full` | `full` |
| 6 GB VRAM Optimization | **ON** (otomatis di <= 6 GB) | **OFF** |
| Console Profile (`Advanced`) | `series-s` | `series-x` atau `series-s` |

- **`6 GB VRAM Optimization`:** mengaktifkan tuning heap Tier-A (`LARP_TIER_A_TUNE=1`), target UI 4K ke 1080p (`LARP_UI_HALF=1`, hemat ~420 MB VRAM tanpa nurunin grafis game), render scale `0.50`, async residency, `series-s`, dan Stream Budget `Auto`.
- **`default` di Settings:** menghapus baris itu dari `settings.ini` supaya ikut bawaan asli profil konsol (`series-s` / `series-x`). Setting yang diubah ditandai titik merah dan backup `settings.ini.launcher.bak` dibuat otomatis.

### 5. Compile Shaders & Main
1. Saat pertama kali pasang (atau setelah update compiler), klik **`Compile Shaders`** sekali saja dan tunggu sampai selesai. Tidak perlu diulang lagi di build yang sama.
2. Setelah beres, klik **`PLAY`**.

### 6. Stik & Keyboard
- Stik langsung jalan lewat `bin\SDL3.dll`. Ikon tombol bisa diganti di **Settings -> Controls -> Button Prompts**.
- Untuk ubah tombol keyboard/mouse, klik **Edit controls.ini** di **Settings -> Controls**. Tekan **F10** di dalam game untuk buka menu overlay.

## Troubleshooting

- **FPS anjlok ke ~15 FPS di GPU 6 GB:** VRAM meluber ke RAM lewat PCIe. Pastikan **6 GB VRAM Optimization ON**, **Frame Generation OFF**, dan **Console Profile** di `series-s`.
- **Laptop Optimus jalan di iGPU Intel/AMD:** buka **Settings -> Advanced** -> klik **Set High-Perf GPU** (tanpa perlu Admin).
- **Crash NVIDIA `0x887A0005` (Device Lost):** klik **Fix Shader Heap** di tab **Play** (atau **Settings -> Advanced -> Set Shader Heap**) untuk menaikkan Shader Heap `larp.exe` dari 512 MiB menjadi `1024 MiB` (6 GB) / `2048 MiB` (8 GB+).
- **Crash atau salah ubah `settings.ini`:** cek tab **Logs** (`logs\play.log`), atau klik **Restore Backup** di **Settings -> Advanced**.
- **30/60 FPS terasa kurang rata di layar 144 Hz:** aktifkan **Temporary 60 Hz** di **Settings -> Advanced** (otomatis balik ke 144 Hz saat keluar game).

---

## Benchmark

Measured on **RTX 4050 Laptop 6 GB** (`5,152 MB` Windows WDDM budget) + **i7-13620H** + **16 GB DDR4-3200**, **v5.2.1 - v5.2.3**, `1920x1080`, `DLSS Preset M`, `texture_detail = full`, `series-s`, `6 GB VRAM Optimization = ON`:

| Mode | Scene Density (Draw Calls) | FPS | Notes |
| :--- | :--- | :--- | :--- |
| Native (`0.50`, FG OFF, Reflex `Auto` -> `off`) | 500 - 2,000 draws | `42.1 FPS` | Interior / light outdoor (`Prep 2.1 ms`) |
| Native (`0.50`, FG OFF, Reflex `Auto` -> `off`) | 2,000 - 3,500 draws | `36.2 FPS` | Outdoor (`Prep 2.2 ms`) |
| Native (`0.50`, FG OFF, Reflex `Auto` -> `off`) | 3,500 - 5,000 draws | `33.8 - 35.0 FPS` | Medium city (`Prep 2.8 ms`) |
| Native (`0.50`, FG OFF, Reflex `Auto` -> `off`) | 5,000 - 7,000 draws | `28.4 - 30.4 FPS` | Dense city (`~5,978` draws, peak `30.9`) |
| DLSS FG `2x` (`v5.2.3`, `0.50`, Reflex `on`) | 3,500 - 5,000 draws | `~64.4 FPS` displayed | `32.2 FPS` base (`j95 = 5.27 ms`, `~4,868` draws) |
| DLSS FG `2x` (`v5.2.3`, `0.50`, Reflex `on`) | 5,000 - 7,000 draws | `~61.7 FPS` displayed | `30.8 FPS` base (`j95 = 7.11 ms`, `~5,265` draws) |

- **VRAM 3D Peak (`v5.2.3`):** `4,509 / 5,152 MB` in Native (`643 MB` headroom) and `4,623 / 5,152 MB` with DLSS FG `2x` (`529 MB` headroom, `0` stream refusals, `0` PSO mid-play stalls, `0` errors)
- **Full Ray Tracing active:** RTGI, RT Reflections, and RT Shadows run by default on all RTX/RX cards; 8 GB+ and desktop GPUs achieve higher base FPS and render scales.

## Building From Source

**Runtime (`larp.exe`)** - Rust + MSVC + Windows 11 SDK (`x86-64-v3`):
```powershell
$env:RUSTFLAGS = "-C target-cpu=x86-64-v3"
cargo build --release --bin larp
```

**Launcher (`AmerLauncher.exe`)** - built-in Windows `.NET Framework 4.8` `csc.exe` (no extra SDK):
```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\launcher\build-gui.ps1
```

## License & Notice

Modified derivative work of [larpcity/larp](https://github.com/larpcity/larp), licensed under **GNU GPL v3.0** ([LICENSE](LICENSE)). Do not report AMER-specific bugs to upstream.

No game files, copyrighted assets, or download links are included. See [CREDITS.md](CREDITS.md) for full upstream and community attributions.
