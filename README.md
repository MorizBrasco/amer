<div align="center">

<img src="assets/amer-logo-v600.png" alt="AMER Logo" width="112" />

# AMER

Custom Windows compatibility layer and native launcher by Moriz Brasco.<br/>
Latest release: [**AMER v6.1.4**](https://github.com/MorizBrasco/amer/releases/tag/v6.1.4) — Stability hotfix for GPU crashes and RT OFF / Legacy lighting fixes (RT ON & RT OFF / Legacy). **No shader recompile needed from v6.1.0 – v6.1.3.**<br/>
Community & Support: [**Join AMER Fluxer Server**](https://fluxer.gg/NloyFNpm)

[English](#english) | [Bahasa Indonesia](#bahasa-indonesia) | [Performance](#performance) | [Build](#building-from-source) | [Fluxer](https://fluxer.gg/NloyFNpm) | [Credits](CREDITS.md) | [GPL-3.0](LICENSE)

<br/>

<img src="assets/launcher-dark-v602.png" alt="AMER Launcher v6.0.2" width="88%" />

<details>
<summary><b>See more screenshots (Setup, Settings &amp; Light Mode)</b></summary>
<br/>
<img src="assets/launcher-setup-v602.png" alt="AMER Launcher Setup v6.0.2" width="88%" />
<br/><br/>
<img src="assets/launcher-settings-v602.png" alt="AMER Launcher Settings v6.0.2" width="88%" />
<br/><br/>
<img src="assets/launcher-light-v602.png" alt="AMER Launcher Light Mode v6.0.2" width="88%" />
</details>

</div>

# English

## Requirements

| | Minimum (6 GB) | Recommended (8 GB+) |
|---|---|---|
| **OS** | Windows 10 / 11 64-bit | Windows 11 64-bit |
| **CPU** | x86-64-v3 (AVX2 required) | 6+ cores with AVX2 |
| **GPU** | RTX 20-series+ / RX 6000+ (DX12 SM 6.6, Mesh Shaders, DXR 1.1; 6 GB VRAM) | RTX 30/40/50 (8 GB+ VRAM) |
| **RAM** | 16 GB dual-channel + SSD pagefile | 16–32 GB |
| **Disk** | SSD (~20 GB free for shader cache) | NVMe SSD |

> **NVIDIA note:** drivers **616.92** and **617.42** are the most stable versions tested so far (**621.x** currently has known DXGI crash and Frame Generation issues).

### What's New in v6.1.4

- Fixed random GPU hung crashes (`0x887A0006`) during gameplay (RT ON & RT OFF / Legacy).
- Fixed overly bright TVs/indoor lights and shadow handling in **RT OFF / Legacy** mode.
- Launcher `v6.1.4` with cleaner `Stock Default` preset reset. *(No shader recompile needed from `v6.1.0` – `v6.1.3`.)*

<details>
<summary><b>Previous releases (v6.0.0 – v6.1.3)</b></summary>

### What's New in v6.1.3

- Fixed slow texture loading, especially on **4 GB GPUs**.
- Better VRAM headroom during long play sessions (RT ON & RT OFF / Legacy).
- Launcher `v6.1.3` with updated presets and smoother asset streaming. *(No shader recompile needed from `v6.1.0` – `v6.1.2`.)*

### What's New in v6.1.2

- General stability, visual, and gameplay improvements across all GPU tiers (RT ON & RT OFF / Legacy). *(No shader recompile needed from `v6.1.0` / `v6.1.1`.)*

### What's New in v6.1.1

- **Smoother Cutscenes & Gameplay:** Reduced mid-play/cutscene freezes and stutters.
- **Better Texture Loading (4 GB & 6 GB):** Steadier texture cache and safer **4 GB** launcher preset.
- **RT OFF / Legacy Updated:** Includes all `v6.1.0` & `v6.1.1` stability fixes. *(No shader recompile needed from `v6.1.0`.)*

### What's New in v6.1.0

- **Higher FPS & Smoother Gameplay (All GPUs, RT ON):** Better FPS and fewer stutters in busy areas.
- **Updated 4 GB / 6 GB & `FPS Boost` Modes:** Extra performance on 4 GB / 6 GB GPUs, plus an updated optional **`FPS Boost`** toggle for 8 GB+ GPUs.
- **`PLAY` & `PLAY + MODS`:** Launch clean with **`PLAY`**, or play with mods via **`PLAY + MODS`** (1-click auto-install for **ViceHook + Kerosene** if `mods\` is empty; **`F4`** opens the menu). *(From `v6.0.x`, run **`Compile Shaders`** once in RT ON mode.)*

### What's New in v6.0.4

- **Automatic Windows VRAM Reservation (4 GB / 6 GB / 8 GB GPUs):** Reserves dedicated GPU memory with Windows automatically so background apps do not shrink the game's VRAM budget during long sessions (both **Ray Tracing ON** and **RT OFF / Legacy**).
- **4 GB Texture Loading Adjustment:** Raised 4 GB texture streaming and cache limits from `v6.0.3` to reduce low-detail or delayed textures.
- **Reduced Background VRAM Work (All GPUs):** Cuts repeated texture compaction retries and GPU heap churn in busy areas, and gives 8 GB GPUs more room before trimming textures. **No shader recompile needed from v6.0.0–v6.0.3.**

### What's New in v6.0.3 (RT OFF / Legacy Hotfix)

- **Vehicle Reflection & Specular Cleanup (RT OFF / Legacy):** Fixed neon green/yellow reflection corruption on car windshields, side windows, and headlights plus glowing red specular dot grids on glossy car bodies in **No-RT (GTX 16xx / RT OFF)** and **Legacy (GTX 10xx)** mode. Zero impact on **Ray Tracing ON** and **no shader recompile needed from v6.0.0–v6.0.2**.

### What's New in v6.0.2

- **Lower VRAM Usage & Steadier Memory (All GPUs):** Reworked internal GPU buffer pooling and memory reclamation save roughly **~100–140 MB** of baseline VRAM across both Ray Tracing ON and RT OFF / Legacy builds, reduce wasted texture compaction churn, and expand automatic VRAM headroom on **8 GB GPUs** to cut streaming stutter (e.g. Series X profile).
- **4 GB VRAM Support:** Added a dedicated 4 GB VRAM tier with tighter VRAM budgets, safer texture headroom, and a matching 4 GB preset in `AmerLauncher.exe` (zero effect on 6 GB / 8 GB / 12 GB+ GPUs).
- **RT OFF / Legacy Visual Upgrades:** Improved ambient lighting, mirror reflections, and highlight cleanup for **No-RT (GTX 16xx / RT OFF)** and **Legacy (GTX 10xx)** players.
- **AmericasM, Mods, Ultimate Edition & Resolutions:** Added one-click **Export AmericasM** (`Settings -> Display & Upscaling`), upgraded **Settings -> Mods** (`.dll`/`.asi` loader, host name, synced In-Game Trainer), **Ultimate Edition & Vintage Vice City Pack** quick-toggle below **PLAY**, and **18 resolution presets + Custom (`WxH`)**. **No shader recompile needed from v6.0.0 / v6.0.1.**

### What's New in v6.0.1 (Launcher Hotfix)

- **Automatic Startup Prompts (Max 1 per Launch):** When a newer AMER release is available, `AmerLauncher.exe` opens the update prompt automatically (`Yes` = download, SHA-256 verify, and auto-update; `No` = later, never opens the browser). When up to date on an RTX GPU with Ray Tracing ON and `nvngx_dlss.dll` installed (but `nvngx_dlssd.dll` missing), it offers once to download `nvngx_dlssd.dll` (~46 MiB, skips verified files; `No` = don't ask again).
- **Optional Ray Reconstruction Notice & One-Click Download:** On RTX GPUs with Ray Tracing ON, **Setup -> Upscaler DLLs** now shows **`DLSS OK/NoRR`** (or **`NoFG/RR`**) in amber and switches the button to **`Download RR`** when only `nvngx_dlssd.dll` (~46 MiB) is missing (skips already-verified DLSS files; top status stays **`Ready`**).
- **Clickable `RR` Toggle & Cleaner Layout:** The **RR** toggle on **Play** and **Settings** now offers to download `nvngx_dlssd.dll` when clicked, the **Setup** status text no longer clips, and **Play** shows a subtle optional hint. No shader recompile needed from **v6.0.0**.

### What's New in v6.0.0

- **More FPS & Fixes (All GPUs):** Around **+8–15% higher FPS** in the city, steadier gameplay, **~100–250 MB lower VRAM usage**, faster/sharper texture loading, fixed rainbow glitches on car windows, fewer freezes, and clean **6 GB / 8 GB / 12 GB+** support (6 GB optimizer toggles fully ON or OFF).
- **Faster, Smaller Shader Cache:** Near-instant startup, uses less RAM and SSD space, stays safe after crashes, and keeps separate caches for **RT ON** and **RT OFF / Legacy**.
- **RT OFF / Legacy Updated:** **No-RT (GTX 16xx)** and **Legacy (GTX 10xx / RX 5xxx)** now include all v6.0.0 updates and features.
- **Frame Generation & Upscaling:** Fixed **XeSS `2x`** flicker/crashes, reduced car ghosting on **FSR / Frame Gen**, fixed **`3x–6x` Frame Gen**, and added optional **DLSS Ray Reconstruction**.
- **New In-Game Features (`F9` / `F10`):** Built-in **Game Filter** (`Off`–`Gold`), **Crowd & Traffic (`0%–150%`)**, individual **Visual Effect** toggles, cleaner **`F9`** overlay with specs & active Frame Gen, single map cursor, and auto-hiding cursor on Map/F10 close or controller use.
- **AMD Fixes & Launcher `v6.0.0`:** Better AMD stability (including fixed black phone photos), cleaner **Play** layout synced with **F10**, new **Settings -> Mods** tab, and safer auto-updates from v5.2.8.1.

</details>

### GPU Modes & Ray Tracing Toggle (updated in v6.0.0)

The **GPU Mode** dropdown on the **Play** page (default **Auto**, detected from your GPU) picks the appropriate runtime:

| Mode | For | Description | Status |
|---|---|---|---|
| `Standard (RTX / RX 6000+)` | RTX 20/30/40/50, RX 6000+ | Full Ray Tracing + Mesh Shaders | Verified on RTX 4050 |
| `No-RT (GTX 16xx)` | GTX 1650 / 1660 (or RTX with RT OFF) | Lighter lighting with Ray Tracing disabled (higher FPS) | Verified on RTX 4050; community GTX 16xx reports welcome |
| `Legacy (GTX 10xx)` | GTX 9xx / 10xx (Pascal / Maxwell / Volta) | No-RT mode with mesh-shader compatibility layer | Experimental; needs community reports |

Each mode keeps a separate shader cache, so switching modes never wipes the other. AMD RX 5000 and older are unverified.

## Setup Guide

### 1. Windows Pagefile Setup (12–16 GB RAM — Do First)

Recommended on 12–16 GB RAM PCs before compiling shaders or playing to avoid out-of-memory crashes (`AmerLauncher.exe` checks this automatically and provides a 1-click **Fix Pagefile** button):

1. Press `Win + R`, type `SystemPropertiesPerformance.exe`, and press **Enter**.
2. Open the **Advanced** tab, then click **Change...** under **Virtual memory**.
3. Uncheck **Automatically manage paging file size for all drives**.
4. Select an **SSD** with at least **35 GB** free, choose **Custom size**, and set **Initial:** `16384` (or `24576`) and **Maximum:** `32768` *(or select **System managed size** on your SSD)*.
5. Click **Set**, then **OK**, and restart Windows.

### 2. Download & Extract

1. Download the latest `AMER-*-Win64.zip` from [Releases](https://github.com/MorizBrasco/amer/releases) and verify it against `SHA256SUMS.txt`:

   ```powershell
   Get-FileHash -Algorithm SHA256 .\AMER-*-Win64.zip
   ```

2. Extract to an SSD folder (e.g. `D:\AMER`).
3. **DLSS / FSR / XeSS:** Official upscaler DLLs are not bundled in the ZIP. Copy them from an existing install or download verified official DLLs directly inside **`AmerLauncher.exe`** (**Play** prompt or **Setup -> Upscaler DLLs**).

### 3. First Launch

1. Run **`AmerLauncher.exe`** (~521 KB, `.NET 4.8` native). If Windows SmartScreen appears because the binary is unsigned, click **More info -> Run anyway**, or compile it yourself from `launcher/`.
2. Click **Select Game Folder** (or **Setup -> Fix Recommended**) and choose your game folder.
3. Adjust options on the **Play** page (all changes auto-save).
4. **Existing saves:** AMER never overwrites saves. Existing saves from previous installs are detected and carried over automatically. For saves stored elsewhere, use **Setup -> Import Saves...**.

### 4. Recommended Settings

| Setting | 6 GB GPU | 8 GB+ GPU |
|---|---|---|
| Resolution | Native (1920x1080) | Native (1080p / 1440p) |
| Frame Rate Cap | `30`, `60`, or `Uncap` | `60` or `Uncap` |
| Upscaler & Scale | `dlss` / `fsr` at `0.50` | `dlss` / `fsr` at `0.58` – `0.667` |
| Frame Generation | `off` (Native) or `2x` `dlss` | `off`, `2x` `dlss`, or `3x–4x` MFG |
| NVIDIA Reflex (`Settings`) | `Auto` | `Auto` |
| Texture Detail | `full` | `full` |
| VRAM Optimizer | **6 GB** (auto on <= 6 GB) | **8 GB** or **OFF** (12 GB+) |
| Console Profile (`Advanced`) | `series-s` | `series-x` or `series-s` |

- **VRAM Optimizer (`6 GB` / `8 GB`):** Automatically configures safe memory limits and scaling for smoother gameplay without visual downgrade.
- **`default` in Settings:** Uses the console profile's stock value. Changed options show a red dot, and a backup is saved automatically.

### 5. Compile Shaders & Play

1. On first setup or after a core update, click **`Compile Shaders`** once and wait for it to finish. *(Upgrading from v5.2.8.1 with low SSD space? Delete the old `cache\` folder first — always keep `data\` for your saves.)*
2. Click **`▶ PLAY`** (clean/vanilla) or **`▶ PLAY + MODS`** (with mods — auto-installs ViceHook + Kerosene if `mods\` is empty).

### 6. Controls & In-Game Menu

- Gamepads work out of the box. Change button icons in **Settings -> Controls -> Button Prompts**.
- Press **F9** for the performance overlay and **F10** for the in-game settings menu.

## Troubleshooting

- **FPS drops to ~15 FPS on 6 GB GPUs:** VRAM spilled into system RAM. Keep **6 GB VRAM Optimizer ON**, **Frame Generation OFF**, and **Console Profile** on `series-s`.
- **Optimus laptop using iGPU:** Open **Settings -> Advanced -> Set High-Perf GPU** (no admin required).
- **NVIDIA `0x887A0005` Device Lost crash:** Click **Fix Shader Heap** on the **Play** tab (or **Settings -> Advanced -> Set Shader Heap**).
- **Freezes or low memory headroom (12–16 GB RAM):** Click **Fix Pagefile** inside `AmerLauncher.exe` and restart Windows.
- **Crash or bad setting change:** Check the **Logs** tab (`logs\play.log`), or click **Restore Backup** in **Settings -> Advanced**.
- **Uneven 30/60 FPS pacing on 144 Hz laptops:** Enable **Temporary 60 Hz** in **Settings -> Advanced** (auto-restores 144 Hz on exit).

# Bahasa Indonesia

## Syarat Sistem

| | Minimal (6 GB) | Rekomendasi (8 GB+) |
|---|---|---|
| **OS** | Windows 10 / 11 64-bit | Windows 11 64-bit |
| **CPU** | x86-64-v3 (wajib AVX2) | 6+ core AVX2 |
| **GPU** | RTX 20-series+ / RX 6000+ (DX12 SM 6.6, Mesh Shaders, DXR 1.1; 6 GB VRAM) | RTX 30/40/50 (8 GB+ VRAM) |
| **RAM** | 16 GB dual-channel + pagefile SSD | 16–32 GB |
| **Disk** | SSD (sisa ~20 GB untuk cache shader) | NVMe SSD |

> **Catatan NVIDIA:** driver **616.92** dan **617.42** paling stabil sejauh ini (**621.x** masih sering kena crash DXGI dan masalah Frame Generation).

### Yang Baru di v6.1.4

- Perbaikan crash GPU acak (`0x887A0006`) saat bermain (RT ON & RT OFF / Legacy).
- Perbaikan TV/lampu ruangan terlalu silau serta bayangan di mode **RT OFF / Legacy**.
- Launcher `v6.1.4` dengan perbaikan reset preset `Stock Default`. *(Tidak perlu recompile shader dari `v6.1.0` – `v6.1.3`.)*

<details>
<summary><b>Rilis sebelumnya (v6.0.0 – v6.1.3)</b></summary>

### Yang Baru di v6.1.3

- Perbaikan loading tekstur, terutama di **GPU 4 GB**.
- VRAM lebih lega saat sesi main panjang (RT ON & RT OFF / Legacy).
- Launcher `v6.1.3` dengan pembaruan preset dan streaming aset lebih lancar. *(Tidak perlu recompile shader dari `v6.1.0` – `v6.1.2`.)*

### Yang Baru di v6.1.2

- Peningkatan stabilitas, visual, dan kenyamanan bermain untuk semua kelas GPU (RT ON & RT OFF / Legacy). *(Tidak perlu recompile shader dari `v6.1.0` / `v6.1.1`.)*

### Yang Baru di v6.1.1

- **Cutscene & Gameplay Lebih Mulus:** Mengurangi freeze dan stutter saat bermain maupun cutscene.
- **Load Tekstur Lebih Stabil (4 GB & 6 GB):** Cache tekstur lebih terjaga dan preset **4 GB** di launcher lebih aman.
- **RT OFF / Legacy Ikut Terbaru:** Sudah mencakup semua perbaikan stabilitas `v6.1.0` & `v6.1.1`. *(Tidak perlu recompile shader dari `v6.1.0`.)*

### Yang Baru di v6.1.0

- **FPS Lebih Tinggi & Lebih Mulus (Semua GPU, RT ON):** Performa lebih kencang dan lebih minim stutter di area padat.
- **Pembaruan Mode 4 GB / 6 GB & `FPS Boost`:** Performa ekstra untuk GPU 4 GB / 6 GB, plus pembaruan toggle opsional **`FPS Boost`** untuk GPU 8 GB+.
- **`PLAY` & `PLAY + MODS`:** Main bersih lewat **`PLAY`**, atau pakai mod lewat **`PLAY + MODS`** (1-klik pasang otomatis **ViceHook + Kerosene** jika `mods\` kosong; **`F4`** buka menu). *(Dari `v6.0.x`, jalankan **`Compile Shaders`** 1× di mode RT ON.)*

### Yang Baru di v6.0.4

- **Reservasi VRAM Windows Otomatis (GPU 4 GB / 6 GB / 8 GB):** Meminta reservasi VRAM dedicated ke Windows secara otomatis agar aplikasi latar belakang tidak menyusutkan budget VRAM game saat sesi bermain panjang (berlaku di **Ray Tracing ON** maupun **RT OFF / Legacy**).
- **Penyesuaian Load Tekstur 4 GB:** Menaikkan batas streaming dan cache tekstur 4 GB dari `v6.0.3` untuk mengurangi tekstur buram atau terlambat dimuat.
- **Pengurangan Kerja VRAM Latar Belakang (Semua GPU):** Mengurangi percobaan ulang compaction tekstur dan bongkar-pasang heap GPU di area ramai, serta memberi ruang lebih lega pada GPU 8 GB sebelum memangkas tekstur. **Tidak perlu recompile shader dari v6.0.0–v6.0.3.**

### Yang Baru di v6.0.3 (Hotfix RT OFF / Legacy)

- **Perbaikan Refleksi Kaca & Specular Mobil (RT OFF / Legacy):** Memperbaiki artefak warna hijau/kuning neon pada kaca depan, kaca samping, dan lampu mobil serta pola titik merah menyala pada bodi mobil mengilap di mode **No-RT (GTX 16xx / RT OFF)** dan **Legacy (GTX 10xx)**. Tidak berdampak pada **Ray Tracing ON** dan **tidak perlu recompile shader dari v6.0.0–v6.0.2**.

### Yang Baru di v6.0.2

- **VRAM Lebih Hemat & Stabil (Semua GPU):** Optimalisasi pooling buffer GPU dan reklamasi memori menghemat sekitar **~100–140 MB** VRAM dasar di build Ray Tracing ON maupun RT OFF / Legacy, mengurangi churn compaction tekstur, serta melonggarkan headroom VRAM otomatis pada **GPU 8 GB** agar streaming berat (seperti profil Series X) lebih minim stutter.
- **Dukungan VRAM 4 GB:** Menambahkan tier VRAM 4 GB tersendiri dengan batas VRAM lebih aman, ruang tekstur lebih terjaga, dan preset 4 GB di `AmerLauncher.exe` (tidak memengaruhi GPU 6 GB / 8 GB / 12 GB+).
- **Upgrade Visual RT OFF / Legacy:** Peningkatan pencahayaan ambient, pantulan cermin, dan pembersihan highlight/firefly untuk pengguna **No-RT (GTX 16xx / RT OFF)** dan **Legacy (GTX 10xx)**.
- **AmericasM, Mods, Ultimate Edition & Resolusi:** Tambah tombol **Export AmericasM** (`Settings -> Display & Upscaling`), peningkatan **Settings -> Mods** (loader `.dll`/`.asi`, nama host, sinkronisasi In-Game Trainer), toggle cepat **Ultimate Edition & Vintage Vice City Pack** di bawah **PLAY**, dan **18 preset resolusi + Custom (`WxH`)**. **Tidak perlu recompile shader dari v6.0.0 / v6.0.1.**

### Yang Baru di v6.0.1 (Hotfix Launcher)

- **Popup Otomatis Saat Startup (Maks 1× per Buka):** Saat ada rilis AMER baru, `AmerLauncher.exe` langsung menampilkan popup update (`Yes` = download, verifikasi SHA-256 & auto-update; `No` = nanti, tidak lagi membuka browser). Jika sudah versi terbaru di GPU RTX dengan Ray Tracing ON dan `nvngx_dlss.dll` sudah ada (tetapi `nvngx_dlssd.dll` belum ada), launcher menawarkan sekali untuk mengunduh `nvngx_dlssd.dll` (~46 MiB, file lain yang sudah cocok di-skip; `No` = jangan tanya lagi).
- **Peringatan Opsional Ray Reconstruction & Download 1 Klik:** Pada GPU RTX dengan Ray Tracing ON, **Setup -> Upscaler DLLs** kini menampilkan **`DLSS OK/NoRR`** (atau **`NoFG/RR`**) berwarna kuning dan mengubah tombol menjadi **`Download RR`** bila hanya `nvngx_dlssd.dll` (~46 MiB) yang belum ada (file DLSS yang sudah cocok otomatis di-skip; status atas tetap **`Ready`**).
- **Toggle `RR` Bisa Diklik & Layout Lebih Rapi:** Toggle **RR** di **Play** dan **Settings** kini menawarkan download `nvngx_dlssd.dll` saat diklik, teks status **Setup** tidak lagi terpotong, dan halaman **Play** menampilkan hint opsional singkat. Tidak perlu recompile shader dari **v6.0.0**.

### Yang Baru di v6.0.0

- **FPS Lebih Tinggi & Perbaikan (Semua GPU):** Sekitar **+8–15% FPS lebih tinggi** di kota, lebih mulus, **VRAM lebih hemat ~100–250 MB**, tekstur lebih cepat tajam, perbaikan glitch pelangi di kaca mobil, lebih minim freeze, dan dukungan penuh **6 GB / 8 GB / 12 GB+** (optimizer 6 GB bisa ON/OFF total).
- **Cache Shader Lebih Cepat & Ringkas:** Startup hampir instan, lebih hemat RAM & ruang SSD, tetap aman saat crash, dan cache terpisah untuk **RT ON** vs **RT OFF / Legacy**.
- **RT OFF / Legacy Ikut Terbaru:** **No-RT (GTX 16xx)** dan **Legacy (GTX 10xx / RX 5xxx)** kini sudah mendapat semua pembaruan & fitur v6.0.0.
- **Frame Generation & Upscaling:** Perbaikan flicker/crash **XeSS `2x`**, pengurangan ghosting mobil di **FSR / Frame Gen**, perbaikan mode **`3x–6x` Frame Gen**, serta opsi **DLSS Ray Reconstruction**.
- **Fitur Baru di Game (`F9` / `F10`):** **Game Filter** bawaan (`Off`–`Gold`), **Crowd & Traffic (`0%–150%`)**, saklar **Efek Visual** satuan, overlay **`F9`** lebih rapi (spek + status Frame Gen aktif), 1 kursor peta, dan kursor otomatis sembunyi saat tutup Map/F10 atau pakai stik.
- **Perbaikan AMD & Launcher `v6.0.0`:** Stabilitas AMD meningkat (termasuk perbaikan foto HP hitam), layout **Play** lebih rapi & sinkron **F10**, tab **Settings -> Mods**, serta auto-update v5.2.8.1 lebih aman.

</details>

### Mode GPU & Toggle Ray Tracing (diperbarui di v6.0.0)

Dropdown **GPU Mode** di halaman **Play** (default **Auto**, dideteksi otomatis dari GPU kamu):

| Mode | Untuk | Keterangan | Status |
|---|---|---|---|
| `Standard (RTX / RX 6000+)` | RTX 20/30/40/50, RX 6000+ | Ray Tracing penuh + Mesh Shaders | Teruji di RTX 4050 |
| `No-RT (GTX 16xx)` | GTX 1650 / 1660 (atau RTX dengan RT OFF) | Pencahayaan lebih ringan tanpa RT (FPS lebih tinggi) | Teruji di RTX 4050; laporan GTX 16xx sangat membantu |
| `Legacy (GTX 10xx)` | GTX 9xx / 10xx | Mode No-RT dengan lapisan kompatibilitas mesh shader | Eksperimental; butuh laporan komunitas |

Cache tiap mode terpisah, jadi pindah mode tidak merusak cache mode lain.

## Tutorial Instalasi & Pemakaian

### 1. Atur Pagefile Windows (RAM 12–16 GB — Lakukan Pertama)

Disarankan sebelum compile shader atau main supaya tidak crash kehabisan memori (`AmerLauncher.exe` juga menyediakan tombol 1-klik **Fix Pagefile**):

1. Tekan `Win + R`, ketik `SystemPropertiesPerformance.exe`, lalu **Enter**.
2. Buka tab **Advanced** → **Change...** di bagian **Virtual memory**.
3. Hilangkan centang **Automatically manage paging file size for all drives**.
4. Pilih drive **SSD** (sisa minimal **35 GB**), pilih **Custom size**, isi **Initial:** `16384` (atau `24576`) dan **Maximum:** `32768` *(atau pilih **System managed size** di SSD)*.
5. Klik **Set** → **OK**, lalu restart Windows.

### 2. Download & Ekstrak

1. Download `AMER-*-Win64.zip` terbaru di [Releases](https://github.com/MorizBrasco/amer/releases) dan cek hash-nya terhadap `SHA256SUMS.txt`.
2. Ekstrak ke folder di SSD (misal `D:\AMER`).
3. **DLSS / FSR / XeSS:** DLL resmi tidak ikut dibundel di ZIP. Salin dari instalasi lama atau download langsung versi resmi terverifikasi SHA-256 lewat **`AmerLauncher.exe`** (**Play** atau **Setup -> Upscaler DLLs**).

### 3. Jalankan Pertama Kali

1. Buka **`AmerLauncher.exe`** (~521 KB, native `.NET 4.8`). Jika Windows SmartScreen muncul karena file belum di-sign, klik **More info -> Run anyway**, atau compile sendiri dari `launcher/`.
2. Klik **Select Game Folder** (atau **Setup -> Fix Recommended**), lalu pilih folder game kamu.
3. Atur konfigurasi di halaman **Play** (tersimpan otomatis).
4. **Lanjut save lama:** AMER tidak menimpa save game. Save dari instalasi sebelumnya otomatis terdeteksi. Jika di folder lain, pakai **Setup -> Import Saves...**.

### 4. Rekomendasi Setting

| Setting | GPU 6 GB | GPU 8 GB+ |
|---|---|---|
| Resolution | Resolusi asli (1920x1080) | Resolusi asli (1080p / 1440p) |
| Frame Rate Cap | `30`, `60`, atau `Uncap` | `60` atau `Uncap` |
| Upscaler & Scale | `dlss` / `fsr` di `0.50` | `dlss` / `fsr` di `0.58` – `0.667` |
| Frame Generation | `off` (Native) atau `2x` `dlss` | `off`, `2x` `dlss`, atau `3x–4x` MFG |
| NVIDIA Reflex (`Settings`) | `Auto` | `Auto` |
| Texture Detail | `full` | `full` |
| VRAM Optimizer | **6 GB** (otomatis di <= 6 GB) | **8 GB** atau **OFF** (12 GB+) |
| Console Profile (`Advanced`) | `series-s` | `series-x` atau `series-s` |

### 5. Compile Shaders & Main

1. Saat pertama kali pasang atau setelah update inti, klik **`Compile Shaders`** sekali dan tunggu sampai selesai. *(Upgrade dari v5.2.8.1 tapi ruang SSD sempit? Hapus folder `cache\` lama dulu — folder `data\` tempat save tetap aman.)*
2. Klik **`▶ PLAY`** (bersih tanpa mod) atau **`▶ PLAY + MODS`** (dengan mod — otomatis tawarkan pasang ViceHook + Kerosene jika `mods\` kosong).

### 6. Stik & Menu In-Game

- Stik langsung jalan otomatis. Ikon tombol bisa diganti di **Settings -> Controls -> Button Prompts**.
- Tekan **F9** untuk overlay performa dan **F10** untuk menu pengaturan di dalam game.

## Troubleshooting

- **FPS anjlok ke ~15 FPS di GPU 6 GB:** VRAM penuh ke RAM. Pastikan **VRAM Optimizer 6 GB ON**, **Frame Generation OFF**, dan **Console Profile** di `series-s`.
- **Laptop Optimus jalan di iGPU:** Buka **Settings -> Advanced** → **Set High-Perf GPU** (tanpa perlu Admin).
- **Crash NVIDIA `0x887A0005`:** Klik **Fix Shader Heap** di tab **Play** (atau **Settings -> Advanced -> Set Shader Heap**).
- **Crash atau salah ubah setting:** Cek tab **Logs** (`logs\play.log`), atau klik **Restore Backup** di **Settings -> Advanced**.
- **30/60 FPS kurang rata di layar 144 Hz:** Aktifkan **Temporary 60 Hz** di **Settings -> Advanced** (otomatis balik ke 144 Hz saat keluar game).

## Performance

Reference range on **RTX 4050 Laptop 6 GB** + **16 GB RAM**, `1920x1080`, `DLSS Performance`, `Texture Detail = Full`:

| Mode | Typical City / Outdoor FPS | Notes |
|---|---|---|
| Native (RT ON, FG OFF) | `28 – 36 FPS` | Full Ray Tracing enabled |
| DLSS FG `2x` (RT ON) | `~55 – 65 FPS` displayed | Smooth 60 FPS target on 6 GB VRAM |
| No-RT Native (RT OFF) | `34 – 43 FPS` | Lighter lighting, higher native headroom |

Desktop GPUs and 8 GB+ VRAM cards achieve higher base FPS and render scales.

## Building From Source

**Launcher (`AmerLauncher.exe`)** — built-in Windows `.NET Framework 4.8` `csc.exe`:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\launcher\build-gui.ps1
```

## License & Credits

Copyright (C) 2026 **Moriz Brasco** ([MorizBrasco/amer](https://github.com/MorizBrasco/amer)).
Licensed under **GNU GPL v3.0 or later** ([LICENSE](LICENSE), [NOTICE](NOTICE)). Any fork, copy, or redistribution of AMER source code or binaries must preserve all copyright and attribution notices per GNU GPL v3.0 (Sections 4, 5 & 7b). Full upstream and community attributions are listed in [CREDITS.md](CREDITS.md).

No game files, copyrighted assets, or download links are included.
