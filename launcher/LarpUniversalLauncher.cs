// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
// ============================================================================
// LarpUniversalLauncher.cs — AMER Lightweight Universal Launcher (by Moriz Brasco)
// Native C# WinForms (.NET 4.8, 0 WebView2/Electron, single portable .exe)
// Clean gamer-first UX: Play, Settings (Auto-Save), Logs
// ============================================================================
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Text;
using System.Globalization;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Net;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;

[assembly: AssemblyTitle("AMER Launcher")]
[assembly: AssemblyDescription("AMER Universal Launcher — GNU GPL v3.0 or later")]
[assembly: AssemblyCompany("Moriz Brasco / AMER")]
[assembly: AssemblyProduct("AMER")]
[assembly: AssemblyCopyright("Copyright (C) 2026 Moriz Brasco — GNU GPL-3.0-or-later")]
[assembly: AssemblyVersion("6.1.4.0")]
[assembly: AssemblyFileVersion("6.1.4.0")]

namespace AmerLauncher
{
    static class Program
    {
        [DllImport("user32.dll")]
        private static extern bool SetProcessDPIAware();

        [STAThread]
        static void Main()
        {
            try { SetProcessDPIAware(); } catch { }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            Application.Run(new LauncherForm());
        }
    }

    // ========================================================================
    // Native Win32 / DXGI / DWM Interop
    // ========================================================================
    static class NativeApi
    {
        private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
        [DllImport("user32.dll")] private static extern bool EnumWindows(EnumWindowsProc cb, IntPtr lParam);
        [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
        [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hWnd);
        [DllImport("user32.dll")] private static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

        // Hides every visible top-level window of process `pid` (the game window of a
        // Compile Shaders run). Returns how many were hidden this call.
        public static int HideProcessWindows(int pid)
        {
            int hidden = 0;
            try
            {
                EnumWindows((h, l) =>
                {
                    uint owner;
                    GetWindowThreadProcessId(h, out owner);
                    if (owner == (uint)pid && IsWindowVisible(h)) { ShowWindow(h, 0 /* SW_HIDE */); hidden++; }
                    return true;
                }, IntPtr.Zero);
            }
            catch { }
            return hidden;
        }

        [DllImport("dwmapi.dll")]
        private static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int attrValue, int attrSize);

        [DllImport("uxtheme.dll", CharSet = CharSet.Unicode)]
        private static extern int SetWindowTheme(IntPtr hWnd, string pszSubAppName, string pszSubIdList);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern IntPtr SendMessage(IntPtr hWnd, int msg, IntPtr wParam, string lParam);

        public static void SetTitleBarTheme(IntPtr hwnd, bool dark)
        {
            if (hwnd == IntPtr.Zero) return;
            int val = dark ? 1 : 0;
            try
            {
                if (DwmSetWindowAttribute(hwnd, 20, ref val, sizeof(int)) != 0)
                    DwmSetWindowAttribute(hwnd, 19, ref val, sizeof(int));
            }
            catch { }
        }

        public static void SetDarkScrollbar(IntPtr hwnd, bool dark)
        {
            if (hwnd == IntPtr.Zero) return;
            try { SetWindowTheme(hwnd, dark ? "DarkMode_Explorer" : "Explorer", null); } catch { }
        }

        public static void SetCueBanner(TextBox tb, string placeholder)
        {
            if (tb == null || !tb.IsHandleCreated) return;
            try { SendMessage(tb.Handle, 0x1501, (IntPtr)1, placeholder); } catch { }
        }

        [DllImport("kernel32.dll")]
        private static extern bool SetProcessWorkingSetSize(IntPtr proc, IntPtr min, IntPtr max);

        public static void TrimWorkingSet()
        {
            try
            {
                GC.Collect();
                GC.WaitForPendingFinalizers();
                SetProcessWorkingSetSize(Process.GetCurrentProcess().Handle, (IntPtr)(-1), (IntPtr)(-1));
            }
            catch { }
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Auto)]
        public struct MEMORYSTATUSEX
        {
            public uint dwLength, dwMemoryLoad;
            public ulong ullTotalPhys, ullAvailPhys, ullTotalPageFile, ullAvailPageFile, ullTotalVirtual, ullAvailVirtual, ullAvailExtendedVirtual;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Auto, SetLastError = true)]
        public static extern bool GlobalMemoryStatusEx(ref MEMORYSTATUSEX lpBuffer);

        public static MEMORYSTATUSEX GetMemoryStatus()
        {
            MEMORYSTATUSEX ms = new MEMORYSTATUSEX { dwLength = (uint)Marshal.SizeOf(typeof(MEMORYSTATUSEX)) };
            GlobalMemoryStatusEx(ref ms);
            return ms;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        public struct DEVMODEW
        {
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmDeviceName;
            public ushort dmSpecVersion, dmDriverVersion, dmSize, dmDriverExtra;
            public uint dmFields;
            public int dmPositionX, dmPositionY;
            public uint dmDisplayOrientation, dmDisplayFixedOutput;
            public short dmColor, dmDuplex, dmYResolution, dmTTOption, dmCollate;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmFormName;
            public ushort dmLogPixels;
            public uint dmBitsPerPel, dmPelsWidth, dmPelsHeight, dmDisplayFlags, dmDisplayFrequency;
            public uint dmICMMethod, dmICMIntent, dmMediaType, dmDitherType, dmReserved1, dmReserved2, dmPanningWidth, dmPanningHeight;
        }

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern bool EnumDisplaySettingsW(string lpszDeviceName, int iModeNum, ref DEVMODEW lpDevMode);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern int ChangeDisplaySettingsExW(string lpszDeviceName, ref DEVMODEW lpDevMode, IntPtr hwnd, uint dwflags, IntPtr lParam);

        public static int GetCurrentHz()
        {
            DEVMODEW dm = new DEVMODEW { dmSize = (ushort)Marshal.SizeOf(typeof(DEVMODEW)) };
            return EnumDisplaySettingsW(null, -1, ref dm) ? (int)dm.dmDisplayFrequency : 60;
        }

        public static Size GetCurrentResolution()
        {
            DEVMODEW dm = new DEVMODEW { dmSize = (ushort)Marshal.SizeOf(typeof(DEVMODEW)) };
            if (EnumDisplaySettingsW(null, -1, ref dm) && dm.dmPelsWidth > 0 && dm.dmPelsHeight > 0)
                return new Size((int)dm.dmPelsWidth, (int)dm.dmPelsHeight);
            Rectangle b = Screen.PrimaryScreen.Bounds;
            return new Size(b.Width, b.Height);
        }

        public static bool SetTempHz(uint targetHz)
        {
            DEVMODEW dm = new DEVMODEW { dmSize = (ushort)Marshal.SizeOf(typeof(DEVMODEW)) };
            if (!EnumDisplaySettingsW(null, -1, ref dm)) return false;
            dm.dmDisplayFrequency = targetHz;
            dm.dmFields = 0x00400000;
            return ChangeDisplaySettingsExW(null, ref dm, IntPtr.Zero, 0x00000004, IntPtr.Zero) == 0;
        }

        public static void RestoreDefaultHz()
        {
            DEVMODEW dm = new DEVMODEW();
            ChangeDisplaySettingsExW(null, ref dm, IntPtr.Zero, 0, IntPtr.Zero);
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct DXGI_ADAPTER_DESC1
        {
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Description;
            public uint VendorId, DeviceId, SubSysId, Revision;
            public UIntPtr DedicatedVideoMemory, DedicatedSystemMemory, SharedSystemMemory;
            public ulong AdapterLuid;
            public uint Flags;
        }

        [DllImport("dxgi.dll")]
        private static extern int CreateDXGIFactory1(ref Guid riid, out IntPtr ppFactory);

        [UnmanagedFunctionPointer(CallingConvention.StdCall)]
        private delegate int EnumAdapters1Delegate(IntPtr factory, uint index, out IntPtr adapter);

        [UnmanagedFunctionPointer(CallingConvention.StdCall)]
        private delegate int GetDesc1Delegate(IntPtr adapter, out DXGI_ADAPTER_DESC1 desc);

        public class GpuInfo
        {
            public string Name = "Unknown GPU";
            public uint VendorId = 0;
            public ulong VramBytes = 0;
            public double VramGB { get { return VramBytes / (1024.0 * 1024.0 * 1024.0); } }
            public bool IsNvidia { get { return VendorId == 0x10DE; } }
            public bool IsAmd { get { return VendorId == 0x1002; } }
            public bool IsIntel { get { return VendorId == 0x8086; } }
            public bool IsNvidiaAdaOrNewer
            {
                get
                {
                    if (!IsNvidia || string.IsNullOrEmpty(Name)) return false;
                    return Regex.IsMatch(Name, @"\bRTX\s*(?:40|50|60)\d{2}\b|\bAda\b|\bBlackwell\b", RegexOptions.IgnoreCase);
                }
            }
            public bool IsGtx16
            {
                get
                {
                    if (!IsNvidia || string.IsNullOrEmpty(Name)) return false;
                    return Regex.IsMatch(Name, @"\bGTX\s*16\d{2}\b", RegexOptions.IgnoreCase);
                }
            }
            public bool IsLegacyNoMesh
            {
                get
                {
                    if (string.IsNullOrEmpty(Name)) return false;
                    if (IsNvidia)
                        return Regex.IsMatch(Name, @"\bGTX\s*(?:9\d{2}|10\d{2})\b|\bGT\s*10\d{2}\b|\bTITAN\s*(?:Xp|X|V)\b|\bQuadro\s*(?:P\d+|M\d+|GV100)\b|\bMX\s*\d{3}\b", RegexOptions.IgnoreCase);
                    if (IsAmd)
                        return Regex.IsMatch(Name, @"\bRX\s*(?:4\d{2}|5\d{2}|5\d{3})\b|\bRadeon\s*(?:VII|Vega)\b", RegexOptions.IgnoreCase);
                    return false;
                }
            }
            public string RecommendedGpuMode
            {
                get
                {
                    if (IsLegacyNoMesh) return "Legacy (GTX 10xx)";
                    if (IsGtx16) return "No-RT (GTX 16xx)";
                    return "Standard (RTX / RX 6000+)";
                }
            }
            public bool Is4GbVram { get { return VramBytes > 0 && VramBytes <= 4800UL * 1024UL * 1024UL; } }
            public bool IsLowVram { get { return VramBytes > 0 && VramBytes <= 6800UL * 1024UL * 1024UL; } }
            public bool Is8GbVram { get { return VramBytes > 6800UL * 1024UL * 1024UL && VramBytes <= 9200UL * 1024UL * 1024UL; } }
            public bool IsMidOrLowVram { get { return VramBytes > 0 && VramBytes <= 10800UL * 1024UL * 1024UL; } }
            public string RecommendedVramMode
            {
                get
                {
                    if (Is4GbVram) return "4 GB";
                    if (IsLowVram) return "6 GB";
                    if (Is8GbVram) return "8 GB";
                    return "Off";
                }
            }
        }

        public static GpuInfo DetectPrimaryGpu()
        {
            GpuInfo best = new GpuInfo();
            Guid iidFactory1 = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
            IntPtr factory = IntPtr.Zero;
            try
            {
                if (CreateDXGIFactory1(ref iidFactory1, out factory) != 0 || factory == IntPtr.Zero) return best;
                IntPtr vtbl = Marshal.ReadIntPtr(factory);
                EnumAdapters1Delegate enumAdapters = (EnumAdapters1Delegate)Marshal.GetDelegateForFunctionPointer(Marshal.ReadIntPtr(vtbl, 12 * IntPtr.Size), typeof(EnumAdapters1Delegate));
                for (uint i = 0; i < 16; i++)
                {
                    IntPtr adapter = IntPtr.Zero;
                    if (enumAdapters(factory, i, out adapter) != 0 || adapter == IntPtr.Zero) break;
                    try
                    {
                        IntPtr aVtbl = Marshal.ReadIntPtr(adapter);
                        GetDesc1Delegate getDesc = (GetDesc1Delegate)Marshal.GetDelegateForFunctionPointer(Marshal.ReadIntPtr(aVtbl, 10 * IntPtr.Size), typeof(GetDesc1Delegate));
                        DXGI_ADAPTER_DESC1 desc;
                        if (getDesc(adapter, out desc) == 0 && (desc.Flags & 2) == 0)
                        {
                            ulong vram = desc.DedicatedVideoMemory.ToUInt64();
                            if (vram > best.VramBytes || (best.VramBytes == 0 && !string.IsNullOrEmpty(desc.Description)))
                            {
                                best.Name = (desc.Description ?? "GPU").Trim();
                                best.VendorId = desc.VendorId;
                                best.VramBytes = vram;
                            }
                        }
                    }
                    finally { Marshal.Release(adapter); }
                }
            }
            catch { }
            finally { if (factory != IntPtr.Zero) Marshal.Release(factory); }
            return best;
        }
    }

    // ========================================================================
    // Premium Obsidian & Ruby Wine Palette (Dark & Light)
    // ========================================================================
    class Palette
    {
        public bool IsDark;
        public Color Bg, BgElevated, Surface, SurfaceHover, Border, BorderStrong;
        public Color Fg, FgMuted, FgSubtle, Accent, AccentHover, AccentLight, AccentDark, AccentFg, Ok, Warn, Danger;

        public static Palette Dark()
        {
            return new Palette
            {
                IsDark = true,
                Bg = Color.FromArgb(11, 10, 12),
                BgElevated = Color.FromArgb(20, 18, 22),
                Surface = Color.FromArgb(29, 25, 32),
                SurfaceHover = Color.FromArgb(40, 34, 44),
                Border = Color.FromArgb(43, 35, 42),
                BorderStrong = Color.FromArgb(106, 42, 58),
                Fg = Color.FromArgb(248, 246, 248),
                FgMuted = Color.FromArgb(168, 156, 164),
                FgSubtle = Color.FromArgb(108, 96, 106),
                Accent = Color.FromArgb(200, 30, 58),
                AccentHover = Color.FromArgb(223, 43, 73),
                AccentLight = Color.FromArgb(244, 92, 118),
                AccentDark = Color.FromArgb(156, 20, 44),
                AccentFg = Color.FromArgb(255, 255, 255),
                Ok = Color.FromArgb(74, 222, 128),
                Warn = Color.FromArgb(251, 191, 36),
                Danger = Color.FromArgb(239, 68, 68)
            };
        }

        public static Palette Light()
        {
            return new Palette
            {
                IsDark = false,
                Bg = Color.FromArgb(247, 245, 245),
                BgElevated = Color.FromArgb(255, 255, 255),
                Surface = Color.FromArgb(239, 234, 235),
                SurfaceHover = Color.FromArgb(230, 222, 224),
                Border = Color.FromArgb(224, 214, 217),
                BorderStrong = Color.FromArgb(196, 148, 160),
                Fg = Color.FromArgb(22, 18, 20),
                FgMuted = Color.FromArgb(102, 88, 94),
                FgSubtle = Color.FromArgb(148, 134, 140),
                Accent = Color.FromArgb(166, 24, 48),
                AccentHover = Color.FromArgb(142, 18, 40),
                AccentLight = Color.FromArgb(198, 42, 68),
                AccentDark = Color.FromArgb(128, 15, 35),
                AccentFg = Color.FromArgb(255, 255, 255),
                Ok = Color.FromArgb(22, 163, 74),
                Warn = Color.FromArgb(180, 118, 8),
                Danger = Color.FromArgb(220, 38, 38)
            };
        }
    }

    // ========================================================================
    // Verified settings.ini Definitions (matches crates/larp-game/src/settings.rs)
    // ========================================================================
    class SettingDef
    {
        public string Key, Label, About, Category;
        public string[] Choices;
        public SettingDef(string key, string label, string about, string category, string[] choices)
        {
            Key = key; Label = label; About = about; Category = category; Choices = choices;
        }
    }

    static class SettingsCatalog
    {
        private static readonly string[] QUALITY = { "default", "low", "medium", "high", "ultra" };
        private static readonly string[] SWITCH = { "default", "off", "on" };
        private static readonly string[] DIST = { "default", "0.25", "0.5", "0.75", "1", "1.5", "2", "4" };
        private static readonly string[] Z3 = { "default", "0", "1", "2", "3" };

        public static readonly Dictionary<string, string> RenamedKeys = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase)
        {
            { "lod_scale", "object_detail_distance" }, { "tex_lod_scale_global", "texture_distance_all" },
            { "tex_lod_scale_mat_high", "texture_distance_high_mat" }, { "tex_lod_scale_mat_med", "texture_distance_medium_mat" },
            { "tex_lod_scale_mat_low", "texture_distance_low_mat" }, { "tex_lod_scale_buildings", "texture_distance_buildings" },
            { "tex_lod_scale_objects", "texture_distance_objects" }, { "tex_lod_scale_hd", "texture_distance_hd_models" },
            { "tex_lod_scale_orphan_hd", "texture_distance_lone_hd" }, { "tex_lod_scale_lod", "texture_distance_distant" },
            { "tex_lod_scale_slod1", "texture_distance_far_1" }, { "tex_lod_scale_slod2", "texture_distance_far_2" },
            { "tex_lod_scale_slod3", "texture_distance_far_3" }, { "tex_lod_scale_slod4", "texture_distance_far_4" },
            { "max_tex_upgrades_per_frame", "texture_upgrades_a_frame" }, { "decoration_resolution_shift", "decoration_texture_shift" },
            { "manual_mip_bias", "texture_level_bias" }, { "ped_max_texture_quality", "people_texture_limit" },
            { "ped_prop_max_texture_quality", "people_props_texture_limit" }, { "vehicle_max_texture_quality", "vehicle_texture_limit" },
            { "weapon_max_texture_quality", "weapon_texture_limit" }
        };

        // Main Graphics tab: clean everyday player settings
        private static readonly string[] DENSITY = new[] { "default", "0%", "10%", "25%", "40%", "50%", "65%", "75%", "85%", "100%", "125%", "150%" };
        public static readonly SettingDef[] MainGraphicsDefs = new SettingDef[]
        {
            new SettingDef("texture_detail", "Texture Detail", "Lower steps reduce texture VRAM usage.", "Graphics", new[] { "default", "full", "1 level down", "2 levels down" }),
            new SettingDef("crowd_density", "Crowd Density", "Ambient pedestrian & scenario spawn density (0%-150%; helps 4-6 GB GPUs keep smooth VRAM & FPS).", "Graphics", DENSITY),
            new SettingDef("traffic_density", "Traffic Density", "Road & parked vehicle spawn density (0%-150%; helps 4-6 GB GPUs keep smooth VRAM & FPS).", "Graphics", DENSITY),
            new SettingDef("directional_shadow_quality", "Sun Shadows", "Primary sunlight shadow quality.", "Graphics", QUALITY),
            new SettingDef("shadow_soft_shadows", "Soft Shadows", "Shadow edge softness.", "Graphics", QUALITY),
            new SettingDef("local_shadow_quality", "Local Shadows", "Shadows from street and interior lights.", "Graphics", QUALITY),
            new SettingDef("global_illumination_quality", "Global Illumination", "Indirect bounced lighting quality.", "Graphics", QUALITY),
            new SettingDef("reflection_quality", "Reflections", "Environment and ray-traced reflections.", "Graphics", QUALITY),
            new SettingDef("volumetrics_quality", "Volumetrics", "Fog, clouds, and light shafts.", "Graphics", QUALITY),
            new SettingDef("water_quality", "Water Quality", "Ocean and water surface rendering.", "Graphics", QUALITY),
            new SettingDef("particle_quality", "Particles", "Smoke, sparks, and weather particles.", "Graphics", QUALITY),
            new SettingDef("object_detail_distance", "Object Detail Distance", "Draw distance for world detail.", "Graphics", DIST),
            new SettingDef("grass_lod", "Grass Distance", "Draw distance for grass foliage.", "Graphics", DIST),
            new SettingDef("depth_of_field", "Depth of Field (DoF)", "Camera background blur (live toggle, zero PSO rebuild).", "Graphics", SWITCH),
            new SettingDef("motion_blur", "Motion Blur", "Camera and movement motion blur.", "Graphics", SWITCH),
            new SettingDef("film_grain", "Film Grain", "Camera film grain noise overlay (live toggle).", "Graphics", SWITCH),
            new SettingDef("chromatic_aberration", "Chromatic Aberration", "RGB lens color fringing at screen edges (live toggle).", "Graphics", SWITCH),
            new SettingDef("vignette", "Vignette", "Darkened screen edges and screen gradients (live toggle).", "Graphics", SWITCH),
            new SettingDef("lens_flares", "Lens Flares", "Bright camera lens flares and glare halos (live toggle).", "Graphics", SWITCH),
            new SettingDef("color_filter", "Game Filter", "Built-in cinematic color filter (< 0.2 ms, HUD untouched, no ReShade).", "Graphics", new[] { "default", "Off", "Vice", "Noir", "Sunset", "Bleach", "Clean", "Neon", "Gold" }),
            new SettingDef("color_filter_strength", "Filter Strength", "Blend strength of the active Game Filter.", "Graphics", new[] { "default", "25%", "50%", "75%", "100%" }),
            new SettingDef("filter_vibrance", "Vibrance", "Skin-safe luminance-preserving color vibrance (-20% to +40%).", "Graphics", new[] { "default", "-20%", "-10%", "0%", "+10%", "+20%", "+30%", "+40%" }),
            new SettingDef("filter_contrast", "Contrast", "Filmic contrast with shadow/highlight protection.", "Graphics", new[] { "default", "-15%", "-10%", "-5%", "0%", "+5%", "+10%", "+15%", "+20%", "+25%" }),
            new SettingDef("filter_sharpen", "Sharpen", "Lightweight CAS-lite edge sharpening on scene plane only.", "Graphics", new[] { "default", "off", "0.1", "0.2", "0.3", "0.4", "0.5" }),
            new SettingDef("exposure", "Exposure (EV)", "Brightness adjustment in stops.", "Graphics", new[] { "default", "-2.0", "-1.5", "-1.0", "-0.75", "-0.5", "-0.25", "0.0", "+0.25", "+0.5", "+0.75", "+1.0", "+1.5", "+2.0" }),
            new SettingDef("gamma", "Gamma", "Display gamma (default 15).", "Graphics", new[] { "default", "0","1","2","3","4","5","6","7","8","9","10","11","12","13","14","15","16","17","18","19","20","21","22","23","24","25","26","27","28","29","30" }),
            new SettingDef("first_person", "First-Person View", "Enable first-person mode (or F7 in-game).", "Graphics", SWITCH),
            new SettingDef("hud_scale", "HUD Scale", "Radar and HUD scale.", "Graphics", new[] { "default", "50%", "75%", "100%", "125%", "150%" }),
            new SettingDef("hud_placement", "HUD Placement", "Radar placement on ultrawide screens.", "Graphics", new[] { "default", "centered", "screen edges" }),
            new SettingDef("language", "In-Game Menu Language", "Language for F10 menu and overlay.", "Graphics", new[] { "default", "en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW", "es", "pt-BR", "ru", "it" })
        };

        // Full Advanced engine settings (searchable & filterable)
        public static readonly SettingDef[] AdvancedGraphicsDefs = new SettingDef[]
        {
            new SettingDef("directional_screen_space_shadow_quality", "Sun Screen-Space Shadows", "Fine contact shadows for sunlight.", "Shadows", Z3),
            new SettingDef("world_height_shadow_quality", "Height-Map Shadows", "Distant terrain shadow quality.", "Shadows", Z3),
            new SettingDef("bvh_quality", "Ray-Tracing BVH Quality", "Ray-tracing acceleration structure detail.", "Shadows", QUALITY),
            new SettingDef("rt_directional_shadows", "Ray-Traced Sun Shadows", "Ray-traced sunlight shadow quality.", "Shadows", QUALITY),
            new SettingDef("rt_local_shadows", "Ray-Traced Local Shadows", "Ray-traced local light shadows.", "Shadows", QUALITY),
            new SettingDef("rt_lod_light_shadows", "Ray-Traced Distant Lights", "Shadows for distant LOD lights.", "Shadows", SWITCH),
            new SettingDef("rt_dynamic_shadows", "Ray-Traced Moving Shadows", "Shadows for moving objects.", "Shadows", SWITCH),
            new SettingDef("shadow_alpha_shadow_quality", "Foliage Shadow Quality", "Shadows through leaves and fences.", "Shadows", QUALITY),
            new SettingDef("shadow_alpha_tinted_shadows", "Tinted Transparent Shadows", "Color-tinted shadows through glass.", "Shadows", SWITCH),
            new SettingDef("shadow_grass_shadows", "Grass Shadows", "Shadows cast by grass.", "Shadows", QUALITY),
            new SettingDef("shadow_long_shadows", "Long Shadows", "Extended sunset/sunrise shadows.", "Shadows", SWITCH),
            new SettingDef("shadow_particle_shadows", "Particle Shadows", "Shadows cast by particles.", "Shadows", SWITCH),

            new SettingDef("lighting_quality", "Lighting Quality", "Overall scene lighting detail.", "Lighting", QUALITY),
            new SettingDef("mirror_quality", "Mirror Quality", "Mirror reflection resolution.", "Lighting", QUALITY),
            new SettingDef("ssro_sample_count", "Screen-Space Samples", "SSRO reflection/occlusion samples.", "Lighting", new[] { "default", "1", "2", "4", "8" }),
            new SettingDef("volumetrics_lighting_quality", "Volumetric Lighting", "Lighting inside fog volumes.", "Lighting", QUALITY),
            new SettingDef("volumetrics_raymarch_resolution_unclamped", "Volumetric Full Resolution", "Unclamped volumetric raymarching.", "Lighting", SWITCH),
            new SettingDef("subsurface_scatter_quality", "Subsurface Scattering", "Skin and foliage light scatter.", "Lighting", QUALITY),
            new SettingDef("alpha_transmission", "Thin Surface Translucency", "Light passing through leaves and cloth.", "Lighting", QUALITY),
            new SettingDef("lens_flares_screen_res_div_exponent", "Lens Flare Resolution Shift", "Higher values use lighter lens flares.", "Lighting", new[] { "default", "0", "1", "2", "3", "4" }),
            new SettingDef("timecycle_quality", "Time-of-Day Quality", "Atmospheric timecycle fidelity.", "Lighting", QUALITY),
            new SettingDef("water_lighting_quality", "Water Lighting", "Lighting and caustics on water.", "Lighting", QUALITY),
            new SettingDef("water_reflection_ssr", "Water SSR", "Screen-space reflections on water.", "Lighting", SWITCH),
            new SettingDef("water_reflection_res_x", "Water Reflection Width", "Planar water reflection width.", "Lighting", new[] { "default", "256", "512", "1024", "2048" }),
            new SettingDef("water_reflection_res_y", "Water Reflection Height", "Planar water reflection height.", "Lighting", new[] { "default", "128", "256", "512", "1024" }),
            new SettingDef("water_simulation_quality", "Water Simulation", "Fluid physics simulation quality.", "Lighting", QUALITY),
            new SettingDef("water_surface_wave_sim_quality", "Water Wave Simulation", "Wave surface simulation detail.", "Lighting", QUALITY),
            new SettingDef("water_tessellation_quality", "Water Tessellation", "Geometric water subdivision.", "Lighting", QUALITY),

            new SettingDef("tree_quality", "Tree Quality", "Tree geometry and shading detail.", "World", QUALITY),
            new SettingDef("tree_tessellation_enabled", "Tree Tessellation", "Hardware tessellation on trees.", "World", SWITCH),
            new SettingDef("imposter_quality", "Imposter Quality", "Distant tree/object stand-ins.", "World", QUALITY),
            new SettingDef("small_cull_threshold", "Small Object Cull Size", "Skip drawing tiny distant objects.", "World", new[] { "default", "0", "0.5", "1", "2", "4" }),
            new SettingDef("tessellation", "Terrain Tessellation", "Global surface tessellation.", "World", QUALITY),
            new SettingDef("deepsurface_quality", "Deep Surface Quality", "Deformable mud, sand, and snow.", "World", QUALITY),
            new SettingDef("decal_quality", "Decal Quality", "Tire marks and bullet impacts.", "World", QUALITY),
            new SettingDef("pom_quality", "Parallax Occlusion", "Surface depth illusion quality.", "World", QUALITY),
            new SettingDef("damage_models_enabled", "Damage Models", "Dynamic vehicle/object deformation.", "World", SWITCH),
            new SettingDef("hair_simulation_quality", "Hair Simulation", "Strand physics quality.", "World", QUALITY),
            new SettingDef("hair_gpu_memory_budget", "Hair Memory Budget", "VRAM tier for hair strands.", "World", QUALITY),
            new SettingDef("fur_display_quality", "Fur Quality", "Fur rendering quality.", "World", QUALITY),
            new SettingDef("vehicle_lod_bias", "Vehicle Detail Bias", "LOD distance bias for vehicles.", "World", new[] { "default", "-1", "-0.5", "0", "0.5", "1" }),
            new SettingDef("vehicle_hd_count", "High-Detail Vehicles", "Max simultaneous HD vehicles.", "World", new[] { "default", "0", "1", "2", "3", "4", "6", "8" }),

            new SettingDef("texture_streaming_quality", "Texture Streaming", "Texture streamer priority.", "Textures", QUALITY),
            new SettingDef("texture_upgrades_a_frame", "Texture Upgrades / Frame", "Max mip upgrades per frame.", "Textures", new[] { "default", "1", "2", "5", "10", "20", "40" }),
            new SettingDef("texture_level_bias", "Texture Mip Bias", "Negative = sharper, positive = softer.", "Textures", new[] { "default", "-2", "-1", "-0.5", "0", "0.5", "1" }),
            new SettingDef("decoration_texture_shift", "Decoration Texture Shift", "Downshift for minor props.", "Textures", Z3),
            new SettingDef("people_texture_limit", "Character Texture Limit", "Max texture quality for NPCs.", "Textures", QUALITY),
            new SettingDef("people_props_texture_limit", "Character Props Limit", "Max texture quality for NPC props.", "Textures", QUALITY),
            new SettingDef("vehicle_texture_limit", "Vehicle Texture Limit", "Max texture quality for vehicles.", "Textures", QUALITY),
            new SettingDef("weapon_texture_limit", "Weapon Texture Limit", "Max texture quality for weapons.", "Textures", QUALITY),
            new SettingDef("texture_distance_all", "Texture Distance: All", "Global texture distance scale.", "Textures", DIST),
            new SettingDef("texture_distance_high_mat", "Texture Distance: High Mat.", "High-detail materials distance.", "Textures", new[] { "default", "0.0625", "0.125", "0.1875", "0.25", "0.375", "0.5", "1" }),
            new SettingDef("texture_distance_medium_mat", "Texture Distance: Med Mat.", "Medium-detail materials distance.", "Textures", new[] { "default", "0.125", "0.25", "0.375", "0.5", "0.75", "1", "2" }),
            new SettingDef("texture_distance_low_mat", "Texture Distance: Low Mat.", "Low-detail materials distance.", "Textures", DIST),
            new SettingDef("texture_distance_buildings", "Texture Distance: Buildings", "Building facade distance.", "Textures", DIST),
            new SettingDef("texture_distance_objects", "Texture Distance: Objects", "World object distance.", "Textures", DIST),
            new SettingDef("texture_distance_hd_models", "Texture Distance: HD Models", "Hero HD model distance.", "Textures", DIST),
            new SettingDef("texture_distance_lone_hd", "Texture Distance: Lone HD", "Standalone HD model distance.", "Textures", DIST),
            new SettingDef("texture_distance_distant", "Texture Distance: Distant", "Distant LOD distance.", "Textures", new[] { "default", "0.5", "1", "1.5", "2", "3", "4", "8" }),
            new SettingDef("texture_distance_far_1", "Texture Distance: Far 1", "Super-LOD tier 1 distance.", "Textures", new[] { "default", "1", "2", "3", "4", "6", "8", "16" }),
            new SettingDef("texture_distance_far_2", "Texture Distance: Far 2", "Super-LOD tier 2 distance.", "Textures", new[] { "default", "2", "4", "6", "8", "12", "16", "32" }),
            new SettingDef("texture_distance_far_3", "Texture Distance: Far 3", "Super-LOD tier 3 distance.", "Textures", new[] { "default", "4", "8", "12", "16", "24", "32", "64" }),
            new SettingDef("texture_distance_far_4", "Texture Distance: Far 4", "Super-LOD tier 4 distance.", "Textures", new[] { "default", "8", "16", "24", "32", "48", "64", "128" }),

            new SettingDef("taa", "Title TAA", "Leave default when using DLSS/FSR.", "Textures", new[] { "default", "0", "1", "2" }),
            new SettingDef("scaling_mode", "Title Render Scale", "Used only when upscaler is Off.", "Textures", new[] { "default", "1/1", "1/2", "2/3", "3/4", "4/5", "5/6", "7/8", "9/10", "11/12", "14/15", "29/30" }),
            new SettingDef("motion_blur_limit", "Motion Blur Limit", "Max motion blur length.", "Textures", new[] { "default", "4", "8", "12", "16", "24", "32" }),
            new SettingDef("motion_blur_scale", "Motion Blur Scale", "Motion blur intensity.", "Textures", new[] { "default", "0.25", "0.5", "0.75", "1", "1.5", "2" }),
            new SettingDef("nvapi_cvv", "NVAPI CPU-Visible VRAM", "For ReBAR NVIDIA GPUs on older Windows.", "Textures", SWITCH),
            new SettingDef("sync_interval", "VSync Interval", "Applies only when FPS cap is 0.", "Textures", new[] { "default", "1", "2", "3", "4" }),
            new SettingDef("async_compute_enabled", "Async Compute", "Title async compute queue.", "Textures", SWITCH),
            new SettingDef("transfer_queues_enabled", "Transfer Queues", "Title dedicated copy queues.", "Textures", SWITCH),
            new SettingDef("vrs_enabled", "Variable-Rate Shading", "Title VRS flag.", "Textures", SWITCH),
            new SettingDef("map_msaa", "Map MSAA", "Pause map anti-aliasing.", "Textures", SWITCH)
        };
    }

    // ========================================================================
    // Clean Launcher Config (launcher-config.ini)
    // ========================================================================
    class LauncherConfig
    {
        public string Theme = "dark";
        public string GpuMode = "Auto";
        public string Console = "series-s";
        public string FpsCap = "30";
        public string Resolution = "Auto";
        public string DisplayMode = "borderless";
        public string Upscaler = "dlss";
        public string UpscalerScale = "0.50";
        public string DlssPreset = "M";
        public string FrameGen = "off";
        public string FrameGenerator = "Auto";
        public string Reflex = "Auto";
        public string Sharpening = "off";
        public string Prompts = "auto";
        public string ForceAf = "16";
        public string StreamBudget = "Auto";
        public string AfterLaunch = "minimize";

        public bool SkipIntro = true;
        public bool RayTracing = true;
        public const int CurrentPreset4GbVersion = 4;
        public string VramMode = "Auto";
        public int Preset4GbVersion = 0;
        public bool Optimize6GbVram = false;
        public string Pre6GbConsole = "";
        public string Pre6GbStreamBudget = "";
        public string Pre6GbUpscalerScale = "";
        public bool Force60Hz = false;
        public bool NoTearing = false;
        public bool HdrOutput = false;
        public bool StrictTiledAlias = false;
        public bool FpsBoost = false;
        public bool DualSense = false;
        public bool Trainer = false;
        public bool DlssRr = false;
        public string DlssRrPreset = "F";
        public bool RrPromptDismissed = false;
        public string DisabledMods = "";
        public bool UltimateEdition = false;
        public bool ViceCityPack = false;
        public bool ModsEnabled = true;
        public string ModHostName = "";

        public string BuildOwnedEnv()
        {
            List<string> ids = new List<string>();
            if (UltimateEdition) ids.Add("9PN4LLBR8RCH");
            if (ViceCityPack) ids.Add("9PLVSSH8849X");
            return string.Join(",", ids.ToArray());
        }

        public static string NormalizeVramMode(string v)
        {
            if (string.Equals(v, "4 GB", StringComparison.OrdinalIgnoreCase) || string.Equals(v, "4gb", StringComparison.OrdinalIgnoreCase)) return "4 GB";
            if (string.Equals(v, "6 GB", StringComparison.OrdinalIgnoreCase) || string.Equals(v, "6gb", StringComparison.OrdinalIgnoreCase)) return "6 GB";
            if (string.Equals(v, "8 GB", StringComparison.OrdinalIgnoreCase) || string.Equals(v, "8gb", StringComparison.OrdinalIgnoreCase)) return "8 GB";
            if (string.Equals(v, "Off", StringComparison.OrdinalIgnoreCase) || string.Equals(v, "0", StringComparison.OrdinalIgnoreCase)) return "Off";
            return "Auto";
        }

        public static LauncherConfig CreateAutoDefault(NativeApi.GpuInfo gpu, Size nativeRes)
        {
            LauncherConfig c = new LauncherConfig();
            c.Resolution = string.Format("{0}x{1}", nativeRes.Width, nativeRes.Height);
            if (gpu.IsNvidia && !gpu.IsGtx16 && !gpu.IsLegacyNoMesh)
            {
                c.Upscaler = "dlss";
                c.DlssPreset = gpu.IsNvidiaAdaOrNewer ? "M" : "E";
                c.Reflex = "Auto";
                c.FrameGenerator = "Auto";
            }
            else if (gpu.IsNvidia)
            {
                c.Upscaler = "fsr"; c.DlssPreset = "Default"; c.Reflex = "Auto"; c.FrameGenerator = "Auto";
            }
            else
            {
                c.Upscaler = "fsr"; c.DlssPreset = "Default"; c.Reflex = "off"; c.FrameGenerator = "fsr";
            }
            c.Console = (gpu.IsLowVram || gpu.Is8GbVram) ? "series-s" : "series-x";
            c.FpsCap = gpu.IsLowVram ? "30" : "60";
            // 8 GB and 12 GB+ GPUs keep full Quality (0.667) with zero 6 GB tuners.
            c.UpscalerScale = gpu.IsLowVram ? "0.50" : "0.667";
            c.RayTracing = !gpu.IsGtx16 && !gpu.IsLegacyNoMesh;
            c.VramMode = (gpu.IsLowVram || gpu.Is8GbVram) ? "Auto" : "Off";
            c.Optimize6GbVram = gpu.IsLowVram && !gpu.Is4GbVram;
            c.DlssRr = false;
            c.DlssRrPreset = "F";
            return c;
        }

        public static LauncherConfig Load(string path, NativeApi.GpuInfo gpu, Size nativeRes)
        {
            LauncherConfig c = CreateAutoDefault(gpu, nativeRes);
            if (!File.Exists(path)) return c;
            bool hasVramMode = false;
            try
            {
                foreach (string raw in File.ReadAllLines(path, Encoding.UTF8))
                {
                    string line = raw.Trim();
                    if (line.Length == 0 || line.StartsWith(";") || line.StartsWith("#") || line.StartsWith("[")) continue;
                    int idx = line.IndexOf('=');
                    if (idx <= 0) continue;
                    string k = line.Substring(0, idx).Trim().ToLowerInvariant();
                    string v = line.Substring(idx + 1).Trim();
                    bool b = v == "1" || v.Equals("true", StringComparison.OrdinalIgnoreCase);
                    switch (k)
                    {
                        case "theme": c.Theme = v; break;
                        case "gpu_mode": c.GpuMode = NormalizeGpuModeConfig(v); break;
                        case "console": c.Console = v; break;
                        case "fps_cap":
                        case "target_fps":
                            if (v == "30" || v == "40" || v == "60") c.FpsCap = v;
                            else if (v.Equals("uncap", StringComparison.OrdinalIgnoreCase) || v == "0" || v == "240" || v == "1000") c.FpsCap = "Uncap";
                            else
                            {
                                int customFps;
                                if (int.TryParse(v, NumberStyles.Integer, CultureInfo.InvariantCulture, out customFps) && customFps >= 15 && customFps <= 239)
                                    c.FpsCap = customFps.ToString(CultureInfo.InvariantCulture);
                            }
                            break;
                        case "resolution": c.Resolution = v; break;
                        case "display_mode": c.DisplayMode = v; break;
                        case "upscaler": c.Upscaler = v; break;
                        case "upscaler_scale": c.UpscalerScale = v; break;
                        case "dlss_preset": c.DlssPreset = v; break;
                        case "frame_gen": c.FrameGen = (v == "off" || v == "2x" || v == "3x" || v == "4x" || v == "5x" || v == "6x") ? v : "off"; break;
                        case "frame_generator": c.FrameGenerator = v; break;
                        case "reflex": c.Reflex = v.Equals("auto", StringComparison.OrdinalIgnoreCase) ? "Auto" : v.ToLowerInvariant(); break;
                        case "sharpening": c.Sharpening = (v == "0" ? "off" : (v == "1" ? "0.5" : v)); break;
                        case "prompts": c.Prompts = v; break;
                        case "force_af": c.ForceAf = v; break;
                        case "stream_budget": c.StreamBudget = v; break;
                        case "after_launch": c.AfterLaunch = v; break;
                        case "skip_intro": c.SkipIntro = b; break;
                        case "ray_tracing": c.RayTracing = b; break;
                        case "vram_mode": c.VramMode = NormalizeVramMode(v); hasVramMode = true; break;
                        case "preset_4gb_version":
                            int p4v;
                            if (int.TryParse(v, out p4v)) c.Preset4GbVersion = p4v;
                            break;
                        case "optimize_6gb_vram": c.Optimize6GbVram = b; break;
                        case "pre6gb_console": c.Pre6GbConsole = v; break;
                        case "pre6gb_stream_budget": c.Pre6GbStreamBudget = v; break;
                        case "pre6gb_upscaler_scale": c.Pre6GbUpscalerScale = v; break;
                        case "force_60hz": c.Force60Hz = b; break;
                        case "no_tearing": c.NoTearing = b; break;
                        case "hdr_output": c.HdrOutput = b; break;
                        case "strict_tiled_alias": c.StrictTiledAlias = b; break;
                        case "fps_boost": c.FpsBoost = b; break;
                        case "dualsense": c.DualSense = b; break;
                        case "trainer": c.Trainer = b; break;
                        case "dlss_rr": c.DlssRr = b; break;
                        case "dlss_rr_preset": c.DlssRrPreset = (v == "D" || v == "E" || v == "F") ? v : "F"; break;
                        case "rr_prompt_dismissed": c.RrPromptDismissed = b; break;
                        case "disabled_mods": c.DisabledMods = v; break;
                        case "ultimate_edition": c.UltimateEdition = b; break;
                        case "vice_city_pack": c.ViceCityPack = b; break;
                        case "mods_enabled": c.ModsEnabled = b; break;
                        case "mod_host_name": c.ModHostName = v; break;
                    }
                }
                if (!hasVramMode)
                {
                    c.VramMode = c.Optimize6GbVram ? "6 GB" : ((gpu.IsLowVram || gpu.Is8GbVram) ? "Auto" : "Off");
                }
            }
            catch { }
            return c;
        }

        public void Save(string path)
        {
            StringBuilder sb = new StringBuilder();
            sb.AppendLine("; AMER Launcher Config");
            sb.AppendLine("[launcher]");
            sb.AppendLine("theme = " + Theme);
            sb.AppendLine("gpu_mode = " + GpuMode);
            sb.AppendLine("console = " + Console);
            sb.AppendLine("fps_cap = " + FpsCap);
            sb.AppendLine("resolution = " + Resolution);
            sb.AppendLine("display_mode = " + DisplayMode);
            sb.AppendLine("upscaler = " + Upscaler);
            sb.AppendLine("upscaler_scale = " + UpscalerScale);
            sb.AppendLine("dlss_preset = " + DlssPreset);
            sb.AppendLine("frame_gen = " + FrameGen);
            sb.AppendLine("frame_generator = " + FrameGenerator);
            sb.AppendLine("reflex = " + Reflex);
            sb.AppendLine("sharpening = " + Sharpening);
            sb.AppendLine("prompts = " + Prompts);
            sb.AppendLine("force_af = " + ForceAf);
            sb.AppendLine("stream_budget = " + StreamBudget);
            sb.AppendLine("after_launch = " + AfterLaunch);
            sb.AppendLine("skip_intro = " + (SkipIntro ? "1" : "0"));
            sb.AppendLine("ray_tracing = " + (RayTracing ? "1" : "0"));
            sb.AppendLine("vram_mode = " + VramMode);
            sb.AppendLine("preset_4gb_version = " + Preset4GbVersion);
            sb.AppendLine("optimize_6gb_vram = " + (Optimize6GbVram ? "1" : "0"));
            sb.AppendLine("pre6gb_console = " + Pre6GbConsole);
            sb.AppendLine("pre6gb_stream_budget = " + Pre6GbStreamBudget);
            sb.AppendLine("pre6gb_upscaler_scale = " + Pre6GbUpscalerScale);
            sb.AppendLine("force_60hz = " + (Force60Hz ? "1" : "0"));
            sb.AppendLine("no_tearing = " + (NoTearing ? "1" : "0"));
            sb.AppendLine("hdr_output = " + (HdrOutput ? "1" : "0"));
            sb.AppendLine("strict_tiled_alias = " + (StrictTiledAlias ? "1" : "0"));
            sb.AppendLine("fps_boost = " + (FpsBoost ? "1" : "0"));
            sb.AppendLine("dualsense = " + (DualSense ? "1" : "0"));
            sb.AppendLine("trainer = " + (Trainer ? "1" : "0"));
            sb.AppendLine("dlss_rr = " + (DlssRr ? "1" : "0"));
            sb.AppendLine("dlss_rr_preset = " + DlssRrPreset);
            sb.AppendLine("rr_prompt_dismissed = " + (RrPromptDismissed ? "1" : "0"));
            sb.AppendLine("disabled_mods = " + DisabledMods);
            sb.AppendLine("ultimate_edition = " + (UltimateEdition ? "1" : "0"));
            sb.AppendLine("vice_city_pack = " + (ViceCityPack ? "1" : "0"));
            sb.AppendLine("mods_enabled = " + (ModsEnabled ? "1" : "0"));
            sb.AppendLine("mod_host_name = " + ModHostName);
            File.WriteAllText(path, sb.ToString(), new UTF8Encoding(false));
        }

        private static string NormalizeGpuModeConfig(string raw)
        {
            if (string.IsNullOrEmpty(raw)) return "Auto";
            if (raw.StartsWith("Standard", StringComparison.OrdinalIgnoreCase)) return "Standard (RTX / RX 6000+)";
            if (raw.StartsWith("No-RT", StringComparison.OrdinalIgnoreCase) || raw.Equals("nort", StringComparison.OrdinalIgnoreCase)) return "No-RT (GTX 16xx)";
            if (raw.StartsWith("Legacy", StringComparison.OrdinalIgnoreCase)) return "Legacy (GTX 10xx)";
            return "Auto";
        }
    }

    // ========================================================================
    // Auto-Save settings.ini Helper
    // ========================================================================
    static class GameSettingsIni
    {
        public static string GetPath(string larpRoot) { return Path.Combine(larpRoot, @"data\7952987A\settings.ini"); }

        public static Dictionary<string, string> Load(string iniPath)
        {
            Dictionary<string, string> map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            if (!File.Exists(iniPath)) return map;
            try
            {
                foreach (string raw in File.ReadAllLines(iniPath, Encoding.UTF8))
                {
                    string t = raw.Trim();
                    if (t.Length == 0 || t.StartsWith(";") || t.StartsWith("#") || t.StartsWith("[")) continue;
                    int eq = t.IndexOf('=');
                    if (eq <= 0) continue;
                    string k = t.Substring(0, eq).Trim();
                    string v = t.Substring(eq + 1);
                    int cmt = v.IndexOfAny(new[] { ';', '#' });
                    if (cmt >= 0) v = v.Substring(0, cmt);
                    v = v.Trim();
                    string renamed;
                    if (SettingsCatalog.RenamedKeys.TryGetValue(k, out renamed)) k = renamed;
                    if (k.Length > 0 && v.Length > 0) map[k] = v;
                }
            }
            catch { }
            return map;
        }

        public static void SetSingleKey(string iniPath, string key, string value)
        {
            var dict = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) { { key, value } };
            Save(iniPath, dict);
        }

        public static void Save(string iniPath, Dictionary<string, string> updates)
        {
            string dir = Path.GetDirectoryName(iniPath);
            if (!Directory.Exists(dir)) Directory.CreateDirectory(dir);
            string bakPath = iniPath + ".launcher.bak";
            if (File.Exists(iniPath) && !File.Exists(bakPath))
                File.Copy(iniPath, bakPath, false);

            HashSet<string> picSet = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
            {
                "language", "resolution", "frame_rate", "upscaler", "upscaler_mode", "upscaler_sharpening",
                "hud_placement", "hud_scale", "exposure", "frame_generation", "frame_generator", "reflex",
                "texture_detail", "nvapi_cvv", "first_person", "scaling_mode", "taa", "motion_blur",
                "motion_blur_limit", "motion_blur_scale", "gamma", "sync_interval",
                "crowd_density", "traffic_density", "depth_of_field", "vignette", "film_grain",
                "chromatic_aberration", "lens_flares", "color_filter", "color_filter_strength",
                "filter_vibrance", "filter_contrast", "filter_sharpen", "ray_reconstruction", "rr_preset"
            };

            Dictionary<string, string> merged = Load(iniPath);
            foreach (var kv in updates)
            {
                if (string.IsNullOrEmpty(kv.Value) || kv.Value.Equals("default", StringComparison.OrdinalIgnoreCase))
                    merged.Remove(kv.Key);
                else
                    merged[kv.Key] = kv.Value;
            }

            StringBuilder sb = new StringBuilder();
            sb.AppendLine("; Managed by AMER Launcher");
            sb.AppendLine("[picture]");
            foreach (var kv in merged.Where(p => picSet.Contains(p.Key))) sb.AppendLine(kv.Key + " = " + kv.Value);
            sb.AppendLine();
            sb.AppendLine("[untested]");
            foreach (var kv in merged.Where(p => !picSet.Contains(p.Key))) sb.AppendLine(kv.Key + " = " + kv.Value);
            File.WriteAllText(iniPath, sb.ToString(), new UTF8Encoding(false));
        }
    }

    // ========================================================================
    // Custom Vector Graphics & Premium Controls
    // ========================================================================
    static class Gfx
    {
        public static GraphicsPath RoundPath(RectangleF r, float rad)
        {
            GraphicsPath p = new GraphicsPath();
            float d = Math.Max(1f, Math.Min(rad * 2f, Math.Min(r.Width, r.Height)));
            p.AddArc(r.X, r.Y, d, d, 180, 90);
            p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
            p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90);
            p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
            p.CloseFigure();
            return p;
        }

        public static void FillRound(Graphics g, Brush b, RectangleF r, float rad)
        {
            using (GraphicsPath p = RoundPath(r, rad)) g.FillPath(b, p);
        }

        public static void DrawRound(Graphics g, Pen pen, RectangleF r, float rad)
        {
            using (GraphicsPath p = RoundPath(r, rad)) g.DrawPath(pen, p);
        }

        private static Image _cachedAmerLogo;
        private static bool _amerLogoLoaded;

        private static Image GetAmerLogo()
        {
            if (!_amerLogoLoaded)
            {
                _amerLogoLoaded = true;
                try
                {
                    using (Stream s = Assembly.GetExecutingAssembly().GetManifestResourceStream("amer_logo.png"))
                    {
                        if (s != null)
                        {
                            using (Image img = Image.FromStream(s))
                            {
                                _cachedAmerLogo = new Bitmap(img);
                            }
                        }
                    }
                }
                catch { }
            }
            return _cachedAmerLogo;
        }

        // Premium sculpted ruby wine glass emblem on brushed obsidian squircle (or embedded PNG logo)
        public static void DrawAmerEmblem(Graphics g, Rectangle bounds, Palette pal, float cornerRadius)
        {
            Image logo = GetAmerLogo();
            if (logo != null)
            {
                g.SmoothingMode = SmoothingMode.HighQuality;
                g.InterpolationMode = InterpolationMode.HighQualityBicubic;
                g.PixelOffsetMode = PixelOffsetMode.HighQuality;
                g.CompositingQuality = CompositingQuality.HighQuality;
                g.DrawImage(logo, bounds);
                return;
            }

            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            float x = bounds.X, y = bounds.Y, w = bounds.Width, h = bounds.Height, s = Math.Min(w, h);
            float cx = x + w * 0.50f;

            using (GraphicsPath clip = RoundPath(bounds, cornerRadius))
            {
                g.SetClip(clip);

                // 1. Brushed carbon-obsidian backdrop + deep ruby studio backlight glow
                using (LinearGradientBrush bg = new LinearGradientBrush(
                    new PointF(x, y), new PointF(x, y + h),
                    Color.FromArgb(32, 26, 31), Color.FromArgb(11, 10, 12)))
                {
                    g.FillRectangle(bg, x, y, w, h);
                }
                using (GraphicsPath glowPath = new GraphicsPath())
                {
                    glowPath.AddEllipse(x - s * 0.08f, y - s * 0.08f, s * 1.16f, s * 1.08f);
                    using (PathGradientBrush pgb = new PathGradientBrush(glowPath))
                    {
                        pgb.CenterPoint = new PointF(cx, y + s * 0.44f);
                        pgb.CenterColor = Color.FromArgb(82, 212, 28, 60);
                        pgb.SurroundColors = new[] { Color.FromArgb(0, 11, 10, 12) };
                        g.FillPath(pgb, glowPath);
                    }
                }

                // Subtle metallic ruby inner squircle ring
                float inset = s * 0.085f;
                RectangleF innerRect = new RectangleF(x + inset, y + inset, w - inset * 2f, h - inset * 2f);
                using (Pen innerRing = new Pen(Color.FromArgb(48, 224, 72, 102), Math.Max(0.8f, s * 0.014f)))
                {
                    DrawRound(g, innerRing, innerRect, Math.Max(2f, cornerRadius * 0.72f));
                }

                // 2. Soft floor reflection shadow under wine glass pedestal
                using (SolidBrush floorSh = new SolidBrush(Color.FromArgb(115, 0, 0, 0)))
                    g.FillEllipse(floorSh, cx - s * 0.19f, y + s * 0.805f, s * 0.38f, s * 0.065f);

                // 3. Crystal pedestal base & slender stem
                using (LinearGradientBrush baseGrad = new LinearGradientBrush(
                    new PointF(cx - s * 0.16f, y + s * 0.78f), new PointF(cx + s * 0.16f, y + s * 0.84f),
                    Color.FromArgb(220, 216, 222), Color.FromArgb(132, 122, 134)))
                {
                    g.FillEllipse(baseGrad, cx - s * 0.165f, y + s * 0.785f, s * 0.33f, s * 0.056f);
                }
                using (Pen baseRim = new Pen(Color.FromArgb(150, 255, 245, 248), Math.Max(0.9f, s * 0.014f)))
                    g.DrawArc(baseRim, cx - s * 0.165f, y + s * 0.785f, s * 0.33f, s * 0.056f, 190, 160);

                float stemW = Math.Max(1.8f, s * 0.044f);
                using (LinearGradientBrush stemGrad = new LinearGradientBrush(
                    new PointF(cx - stemW, y + s * 0.56f), new PointF(cx + stemW, y + s * 0.81f),
                    Color.FromArgb(242, 236, 240), Color.FromArgb(138, 126, 136)))
                {
                    g.FillRectangle(stemGrad, cx - stemW * 0.5f, y + s * 0.575f, stemW, s * 0.232f);
                }

                // 4. Sculpted Bordeaux tulip glass bowl
                using (GraphicsPath bowl = new GraphicsPath())
                {
                    float rimY = y + s * 0.185f;
                    float rimHalf = s * 0.175f;
                    float botY = y + s * 0.595f;
                    bowl.AddLine(cx - rimHalf, rimY, cx + rimHalf, rimY);
                    bowl.AddBezier(
                        cx + rimHalf, rimY,
                        cx + s * 0.245f, y + s * 0.375f,
                        cx + s * 0.210f, y + s * 0.560f,
                        cx, botY);
                    bowl.AddBezier(
                        cx, botY,
                        cx - s * 0.210f, y + s * 0.560f,
                        cx - s * 0.245f, y + s * 0.375f,
                        cx - rimHalf, rimY);
                    bowl.CloseFigure();

                    // Translucent crystal body fill
                    using (LinearGradientBrush crystalBg = new LinearGradientBrush(
                        new PointF(cx - s * 0.22f, rimY), new PointF(cx + s * 0.22f, botY),
                        Color.FromArgb(36, 255, 250, 252), Color.FromArgb(14, 190, 175, 185)))
                    {
                        g.FillPath(crystalBg, bowl);
                    }

                    // 5. Rich ruby-garnet red wine liquid clipped inside bowl
                    GraphicsState bowlClip = g.Save();
                    g.SetClip(bowl, CombineMode.Intersect);
                    float liqY = y + s * 0.375f;
                    using (LinearGradientBrush wineGrad = new LinearGradientBrush(
                        new PointF(cx, liqY), new PointF(cx, botY + s * 0.02f),
                        Color.FromArgb(240, 48, 82), Color.FromArgb(88, 6, 22)))
                    {
                        ColorBlend cb = new ColorBlend(3);
                        cb.Positions = new[] { 0.0f, 0.45f, 1.0f };
                        cb.Colors = new[]
                        {
                            Color.FromArgb(236, 44, 78),
                            Color.FromArgb(182, 18, 46),
                            Color.FromArgb(84, 6, 22)
                        };
                        wineGrad.InterpolationColors = cb;
                        g.FillRectangle(wineGrad, cx - s * 0.28f, liqY, s * 0.56f, botY - liqY + s * 0.04f);
                    }

                    // Ruby liquid top meniscus surface (glistening oval)
                    RectangleF menRect = new RectangleF(cx - s * 0.205f, liqY - s * 0.030f, s * 0.410f, s * 0.062f);
                    using (LinearGradientBrush menGrad = new LinearGradientBrush(
                        new PointF(menRect.Left, menRect.Top), new PointF(menRect.Right, menRect.Bottom),
                        Color.FromArgb(255, 118, 142), Color.FromArgb(172, 18, 46)))
                    {
                        g.FillEllipse(menGrad, menRect);
                    }
                    using (Pen menRim = new Pen(Color.FromArgb(165, 255, 198, 208), Math.Max(0.8f, s * 0.012f)))
                        g.DrawArc(menRim, menRect, 15, 150);

                    // Luminous ruby core glow inside lower bowl
                    using (GraphicsPath coreGlow = new GraphicsPath())
                    {
                        coreGlow.AddEllipse(cx - s * 0.13f, y + s * 0.43f, s * 0.22f, s * 0.14f);
                        using (PathGradientBrush cgb = new PathGradientBrush(coreGlow))
                        {
                            cgb.CenterPoint = new PointF(cx - s * 0.03f, y + s * 0.49f);
                            cgb.CenterColor = Color.FromArgb(110, 255, 92, 120);
                            cgb.SurroundColors = new[] { Color.FromArgb(0, 180, 16, 44) };
                            g.FillPath(cgb, coreGlow);
                        }
                    }

                    // Left crystal specular reflection curve
                    using (Pen glintPen = new Pen(Color.FromArgb(155, 255, 248, 250), Math.Max(1.3f, s * 0.026f)) { StartCap = LineCap.Round, EndCap = LineCap.Round })
                    {
                        g.DrawBezier(glintPen,
                            cx - s * 0.140f, y + s * 0.240f,
                            cx - s * 0.185f, y + s * 0.355f,
                            cx - s * 0.172f, y + s * 0.465f,
                            cx - s * 0.105f, y + s * 0.535f);
                    }
                    g.Restore(bowlClip);

                    // Crisp crystal bowl outline + subtle top rim ellipse
                    using (Pen bowlPen = new Pen(Color.FromArgb(185, 242, 232, 238), Math.Max(1.0f, s * 0.020f)))
                        g.DrawPath(bowlPen, bowl);
                    using (Pen rimHi = new Pen(Color.FromArgb(200, 255, 246, 250), Math.Max(0.9f, s * 0.015f)))
                        g.DrawEllipse(rimHi, cx - rimHalf, rimY - s * 0.022f, rimHalf * 2f, s * 0.044f);
                }

                g.ResetClip();
            }

            using (Pen border = new Pen(pal.IsDark ? Color.FromArgb(128, 48, 66) : pal.BorderStrong, 1.2f))
                DrawRound(g, border, bounds, cornerRadius);
        }
    }

    class ThemedMenuRenderer : ToolStripProfessionalRenderer
    {
        private readonly Palette _pal;
        public ThemedMenuRenderer(Palette pal) { _pal = pal; }
        protected override void OnRenderToolStripBackground(ToolStripRenderEventArgs e)
        {
            using (SolidBrush b = new SolidBrush(_pal.BgElevated)) e.Graphics.FillRectangle(b, e.AffectedBounds);
        }
        protected override void OnRenderToolStripBorder(ToolStripRenderEventArgs e)
        {
            using (Pen p = new Pen(_pal.BorderStrong, 1f)) e.Graphics.DrawRectangle(p, 0, 0, e.AffectedBounds.Width - 1, e.AffectedBounds.Height - 1);
        }
        protected override void OnRenderMenuItemBackground(ToolStripItemRenderEventArgs e)
        {
            Rectangle r = new Rectangle(3, 1, e.Item.Width - 6, e.Item.Height - 2);
            if (e.Item.Selected) { using (SolidBrush b = new SolidBrush(_pal.Accent)) Gfx.FillRound(e.Graphics, b, r, 4); }
            else { using (SolidBrush b = new SolidBrush(_pal.BgElevated)) e.Graphics.FillRectangle(b, e.Item.ContentRectangle); }
        }
        protected override void OnRenderItemText(ToolStripItemTextRenderEventArgs e)
        {
            e.TextColor = e.Item.Selected ? _pal.AccentFg : _pal.Fg;
            base.OnRenderItemText(e);
        }
    }

    class NavButton : Control
    {
        public bool Active { get; set; }
        public string Glyph { get; set; }
        public int BadgeCount { get; set; }
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        private bool _hover;

        public NavButton(string glyph, string text, float dpi, int widthPx = 104)
        {
            Glyph = glyph; Text = text; Dpi = dpi;
            Size = new Size((int)Math.Round(widthPx * dpi), (int)Math.Round(38 * dpi));
            Cursor = Cursors.Hand;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }
        protected override void OnMouseEnter(EventArgs e) { _hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { _hover = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            g.Clear(Pal.BgElevated);

            RectangleF pill = new RectangleF(1f, 1f, Width - 2f, Height - 2f);
            if (Active)
            {
                Color activeBg = Pal.IsDark ? Color.FromArgb(46, 17, 25) : Color.FromArgb(252, 234, 239);
                using (SolidBrush b = new SolidBrush(activeBg)) Gfx.FillRound(g, b, pill, 6 * Dpi);
                using (Pen bp = new Pen(Pal.Accent, 1.15f)) Gfx.DrawRound(g, bp, pill, 6 * Dpi);
            }
            else if (_hover)
            {
                using (SolidBrush b = new SolidBrush(Pal.SurfaceHover)) Gfx.FillRound(g, b, pill, 6 * Dpi);
                using (Pen bp = new Pen(Pal.BorderStrong, 1f)) Gfx.DrawRound(g, bp, pill, 6 * Dpi);
            }
            else
            {
                Color idleBg = Pal.IsDark ? Color.FromArgb(22, 22, 27) : Pal.Surface;
                using (SolidBrush b = new SolidBrush(idleBg)) Gfx.FillRound(g, b, pill, 6 * Dpi);
                using (Pen bp = new Pen(Pal.Border, 1f)) Gfx.DrawRound(g, bp, pill, 6 * Dpi);
            }

            Color tc = Active ? Pal.Fg : (_hover ? Pal.Fg : Pal.FgMuted);
            Color gc = Active ? Pal.Accent : (_hover ? Pal.Fg : Pal.FgSubtle);
            DrawVectorIcon(g, gc);

            float leftX = 33f * Dpi;
            float rightPad = BadgeCount > 0 ? (28f * Dpi) : (8f * Dpi);
            StringFormat sf = new StringFormat { Alignment = StringAlignment.Near, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap };
            using (Font tf = new Font("Segoe UI", 9.1f, Active ? FontStyle.Bold : FontStyle.Regular))
            using (SolidBrush tb = new SolidBrush(tc))
                g.DrawString(Text, tf, tb, new RectangleF(leftX, 0, Math.Max(20f, Width - leftX - rightPad), Height), sf);

            if (BadgeCount > 0)
            {
                string bTxt = BadgeCount > 9 ? "9+" : BadgeCount.ToString(CultureInfo.InvariantCulture);
                float bw = 17f * Dpi, bh = 16f * Dpi;
                RectangleF br = new RectangleF(Width - bw - 7f * Dpi, (Height - bh) * 0.5f, bw, bh);
                using (SolidBrush bb = new SolidBrush(Pal.Warn)) Gfx.FillRound(g, bb, br, bh * 0.5f);
                using (Font bf = new Font("Segoe UI", 7.3f, FontStyle.Bold))
                using (SolidBrush btb = new SolidBrush(Color.FromArgb(16, 14, 16)))
                    g.DrawString(bTxt, bf, btb, br, new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center });
            }
        }

        private void DrawVectorIcon(Graphics g, Color c)
        {
            float cx = 19f * Dpi, cy = Height * 0.5f, s = 5.0f * Dpi;
            using (Pen p = new Pen(c, Math.Max(1.4f, 1.45f * Dpi)) { StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round })
            using (SolidBrush b = new SolidBrush(c))
            {
                if (Glyph == "play")
                {
                    PointF[] tri = new[] { new PointF(cx - s * 0.6f, cy - s * 0.85f), new PointF(cx + s * 0.9f, cy), new PointF(cx - s * 0.6f, cy + s * 0.85f) };
                    g.FillPolygon(b, tri);
                }
                else if (Glyph == "setup")
                {
                    PointF[] sh = new[] {
                        new PointF(cx, cy - s * 1.05f),
                        new PointF(cx + s * 0.88f, cy - s * 0.65f),
                        new PointF(cx + s * 0.76f, cy + s * 0.3f),
                        new PointF(cx, cy + s * 1.05f),
                        new PointF(cx - s * 0.76f, cy + s * 0.3f),
                        new PointF(cx - s * 0.88f, cy - s * 0.65f)
                    };
                    g.DrawPolygon(p, sh);
                    g.DrawLines(p, new[] { new PointF(cx - s * 0.36f, cy + s * 0.02f), new PointF(cx - s * 0.08f, cy + s * 0.34f), new PointF(cx + s * 0.42f, cy - s * 0.30f) });
                }
                else if (Glyph == "settings")
                {
                    g.DrawLine(p, cx - s, cy - s * 0.42f, cx + s, cy - s * 0.42f);
                    g.DrawLine(p, cx - s, cy + s * 0.42f, cx + s, cy + s * 0.42f);
                    float r = 2.0f * Dpi;
                    g.FillEllipse(b, cx - s * 0.45f - r, cy - s * 0.42f - r, r * 2, r * 2);
                    g.FillEllipse(b, cx + s * 0.38f - r, cy + s * 0.42f - r, r * 2, r * 2);
                }
                else
                {
                    g.DrawRectangle(p, cx - s, cy - s * 0.78f, s * 2f, s * 1.56f);
                    g.DrawLines(p, new[] { new PointF(cx - s * 0.52f, cy - s * 0.28f), new PointF(cx - s * 0.14f, cy), new PointF(cx - s * 0.52f, cy + s * 0.28f) });
                    g.DrawLine(p, cx + s * 0.05f, cy + s * 0.28f, cx + s * 0.52f, cy + s * 0.28f);
                }
            }
        }
    }

    class AccentButton : Control
    {
        public bool Primary { get; set; }
        public bool DangerStyle { get; set; }
        public Palette Pal { get; set; }
        private bool _hover, _down;

        public AccentButton(string text, bool primary = false)
        {
            Text = text; Primary = primary; Cursor = Cursors.Hand;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }
        protected override void OnMouseEnter(EventArgs e) { _hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { _hover = false; _down = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnMouseDown(MouseEventArgs e) { _down = true; Invalidate(); base.OnMouseDown(e); }
        protected override void OnMouseUp(MouseEventArgs e) { _down = false; Invalidate(); base.OnMouseUp(e); }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            g.Clear(Parent != null ? Parent.BackColor : Pal.Bg);

            RectangleF r = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            Color fill, fg, border;
            if (!Enabled) { fill = Pal.Surface; fg = Pal.FgSubtle; border = Pal.Border; }
            else if (Primary)
            {
                fill = _down ? Pal.AccentDark : (_hover ? Pal.AccentHover : Pal.Accent);
                fg = Pal.AccentFg;
                border = _hover ? Pal.AccentLight : Pal.Accent;
            }
            else if (DangerStyle) { fill = _hover ? Color.FromArgb(185, 28, 28) : Color.FromArgb(148, 24, 24); fg = Color.White; border = fill; }
            else { fill = _hover ? Pal.SurfaceHover : Pal.Surface; fg = Pal.Fg; border = _hover ? Pal.BorderStrong : Pal.Border; }

            using (SolidBrush b = new SolidBrush(fill)) Gfx.FillRound(g, b, r, 6);
            using (Pen pen = new Pen(border, 1f)) Gfx.DrawRound(g, pen, r, 6);
            using (Font f = new Font("Segoe UI", Primary ? 9.6f : 8.8f, Primary ? FontStyle.Bold : FontStyle.Regular))
            using (SolidBrush tb = new SolidBrush(fg))
                g.DrawString(Text, f, tb, r, new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center });
        }
    }

    class ToggleSwitch : Control
    {
        private bool _checked, _hover;
        public Palette Pal { get; set; }
        public event EventHandler CheckedChanged;

        public bool Checked
        {
            get { return _checked; }
            set { if (_checked != value) { _checked = value; Invalidate(); if (CheckedChanged != null) CheckedChanged(this, EventArgs.Empty); } }
        }
        public ToggleSwitch(float dpi)
        {
            Size = new Size((int)Math.Round(46 * dpi), (int)Math.Round(24 * dpi));
            Cursor = Cursors.Hand;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }
        protected override void OnEnabledChanged(EventArgs e) { Cursor = Enabled ? Cursors.Hand : Cursors.Default; if (!Enabled) _hover = false; Invalidate(); base.OnEnabledChanged(e); }
        protected override void OnMouseEnter(EventArgs e) { if (!Enabled) return; _hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { _hover = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnClick(EventArgs e) { if (!Enabled) return; Checked = !Checked; base.OnClick(e); }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);
            RectangleF track = new RectangleF(1, 1, Width - 3, Height - 3);
            float rad = track.Height / 2f;
            Color bg, bd, thumbCol;
            if (!Enabled)
            {
                bg = Pal.Surface;
                bd = Pal.Border;
                thumbCol = Color.FromArgb(110, Pal.FgMuted);
            }
            else
            {
                bg = _checked ? (_hover ? Pal.AccentHover : Pal.Accent) : (_hover ? Pal.SurfaceHover : Pal.Surface);
                bd = _checked ? bg : (_hover ? Pal.BorderStrong : Pal.Border);
                thumbCol = _checked ? Pal.AccentFg : Pal.FgMuted;
            }
            using (SolidBrush b = new SolidBrush(bg)) Gfx.FillRound(g, b, track, rad);
            using (Pen p = new Pen(bd, 1f)) Gfx.DrawRound(g, p, track, rad);
            float pad = 3.5f, thumbD = track.Height - pad * 2f;
            float tx = _checked ? (track.Right - thumbD - pad) : (track.Left + pad);
            using (SolidBrush tb = new SolidBrush(thumbCol))
                g.FillEllipse(tb, tx, track.Top + pad, thumbD, thumbD);
        }
    }

    class ModernSlider : Control
    {
        private int _min = 0, _max = 10, _val = 8;
        private bool _hover, _dragging;
        public Palette Pal { get; set; }
        public event EventHandler ValueChanged;

        public int Minimum
        {
            get { return _min; }
            set { _min = value; if (_max < _min) _max = _min; if (_val < _min) _val = _min; Invalidate(); }
        }
        public int Maximum
        {
            get { return _max; }
            set { _max = Math.Max(_min, value); if (_val > _max) _val = _max; Invalidate(); }
        }
        public int Value
        {
            get { return _val; }
            set
            {
                int clamped = Math.Max(_min, Math.Min(_max, value));
                if (_val != clamped)
                {
                    _val = clamped;
                    Invalidate();
                    if (ValueChanged != null) ValueChanged(this, EventArgs.Empty);
                }
            }
        }
        public void SetValueSilent(int value)
        {
            int clamped = Math.Max(_min, Math.Min(_max, value));
            if (_val != clamped) { _val = clamped; Invalidate(); }
        }
        public ModernSlider(float dpi, int logicalW = 120)
        {
            Size = new Size((int)Math.Round(logicalW * dpi), (int)Math.Round(26 * dpi));
            Cursor = Cursors.Hand;
            TabStop = true;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw | ControlStyles.Selectable, true);
        }
        private int ValueFromX(int x)
        {
            float pad = Math.Max(8f, Height * 0.32f);
            float span = Math.Max(1f, Width - pad * 2f);
            float t = (x - pad) / span;
            if (t < 0f) t = 0f; else if (t > 1f) t = 1f;
            return _min + (int)Math.Round(t * (_max - _min));
        }
        protected override void OnEnabledChanged(EventArgs e) { Cursor = Enabled ? Cursors.Hand : Cursors.Default; if (!Enabled) { _hover = false; _dragging = false; } Invalidate(); base.OnEnabledChanged(e); }
        protected override void OnMouseEnter(EventArgs e) { if (!Enabled) return; _hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { _hover = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnMouseDown(MouseEventArgs e)
        {
            base.OnMouseDown(e);
            if (!Enabled || e.Button != MouseButtons.Left) return;
            Focus();
            _dragging = true;
            Capture = true;
            Value = ValueFromX(e.X);
            Invalidate();
        }
        protected override void OnMouseMove(MouseEventArgs e)
        {
            base.OnMouseMove(e);
            if (_dragging && Enabled) Value = ValueFromX(e.X);
        }
        protected override void OnMouseUp(MouseEventArgs e)
        {
            base.OnMouseUp(e);
            if (_dragging) { _dragging = false; Capture = false; Invalidate(); }
        }
        protected override void OnMouseWheel(MouseEventArgs e)
        {
            base.OnMouseWheel(e);
            if (!Enabled) return;
            if (e.Delta > 0) Value = _val + 1;
            else if (e.Delta < 0) Value = _val - 1;
        }
        protected override bool IsInputKey(Keys keyData)
        {
            if (keyData == Keys.Left || keyData == Keys.Right || keyData == Keys.Home || keyData == Keys.End) return true;
            return base.IsInputKey(keyData);
        }
        protected override void OnKeyDown(KeyEventArgs e)
        {
            base.OnKeyDown(e);
            if (!Enabled) return;
            if (e.KeyCode == Keys.Left) { Value = _val - 1; e.Handled = true; }
            else if (e.KeyCode == Keys.Right) { Value = _val + 1; e.Handled = true; }
            else if (e.KeyCode == Keys.Home) { Value = _min; e.Handled = true; }
            else if (e.KeyCode == Keys.End) { Value = _max; e.Handled = true; }
        }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);
            float pad = Math.Max(8f, Height * 0.32f);
            float trackH = Math.Max(4f, Height * 0.22f);
            float cy = Height / 2f;
            float span = Math.Max(1f, Width - pad * 2f);
            float frac = (_max > _min) ? (float)(_val - _min) / (_max - _min) : 0f;
            float thumbX = pad + frac * span;
            RectangleF trackRect = new RectangleF(pad, cy - trackH / 2f, span, trackH);
            using (SolidBrush bg = new SolidBrush(Pal.Surface)) Gfx.FillRound(g, bg, trackRect, trackH / 2f);
            using (Pen bd = new Pen(Pal.Border, 1f)) Gfx.DrawRound(g, bd, trackRect, trackH / 2f);
            float fillW = Math.Max(0f, thumbX - pad);
            if (fillW > 1f)
            {
                RectangleF fillRect = new RectangleF(pad, cy - trackH / 2f, fillW, trackH);
                Color ac = !Enabled ? Pal.FgMuted : ((_hover || _dragging) ? Pal.AccentHover : Pal.Accent);
                using (SolidBrush ab = new SolidBrush(ac)) Gfx.FillRound(g, ab, fillRect, trackH / 2f);
            }
            float thumbD = (_hover || _dragging) ? Math.Max(13f, Height * 0.56f) : Math.Max(11.5f, Height * 0.48f);
            RectangleF thumbRect = new RectangleF(thumbX - thumbD / 2f, cy - thumbD / 2f, thumbD, thumbD);
            Color ring = !Enabled ? Pal.Border : ((_hover || _dragging) ? Pal.AccentHover : Pal.Accent);
            using (SolidBrush tb = new SolidBrush(Enabled ? Pal.AccentFg : Pal.FgMuted)) g.FillEllipse(tb, thumbRect);
            using (Pen rp = new Pen(ring, 2f)) g.DrawEllipse(rp, thumbRect);
        }
    }

    class SegmentedControl : Control
    {
        public string[] Items { get; private set; }
        public Palette Pal { get; set; }
        public bool AlwaysFireLastClick { get; set; }
        private int _selected = 0, _hoverIdx = -1;
        public event EventHandler SelectedChanged;

        public int SelectedIndex
        {
            get { return _selected; }
            set
            {
                if (Items != null && value >= 0 && value < Items.Length && _selected != value)
                {
                    _selected = value;
                    Invalidate();
                }
            }
        }

        public void SetItemLabel(int idx, string label)
        {
            if (Items != null && idx >= 0 && idx < Items.Length)
            {
                Items[idx] = label;
                Invalidate();
            }
        }

        public string SelectedValue
        {
            get { return (Items != null && _selected >= 0 && _selected < Items.Length) ? Items[_selected] : ""; }
            set
            {
                if (Items == null) return;
                for (int i = 0; i < Items.Length; i++)
                {
                    if (string.Equals(Items[i], value, StringComparison.OrdinalIgnoreCase))
                    {
                        if (_selected != i) { _selected = i; Invalidate(); }
                        return;
                    }
                }
            }
        }

        public SegmentedControl(string[] items, float dpi)
        {
            Items = items; Cursor = Cursors.Hand;
            Height = (int)Math.Round(30 * dpi);
            int totalW = 0;
            foreach (string it in items) totalW += Math.Max(46, it.Length * 8 + 20);
            Width = (int)Math.Round(Math.Min(355, Math.Max(136, totalW)) * dpi);
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }
        private int HitIndex(int mx)
        {
            if (Items == null || Items.Length == 0) return -1;
            return Math.Max(0, Math.Min(Items.Length - 1, (int)((mx - 2f) / ((Width - 4f) / Items.Length))));
        }
        protected override void OnMouseMove(MouseEventArgs e) { int h = HitIndex(e.X); if (h != _hoverIdx) { _hoverIdx = h; Invalidate(); } base.OnMouseMove(e); }
        protected override void OnMouseLeave(EventArgs e) { _hoverIdx = -1; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnMouseClick(MouseEventArgs e)
        {
            int idx = HitIndex(e.X);
            if (idx >= 0 && (idx != _selected || (AlwaysFireLastClick && idx == Items.Length - 1)))
            {
                _selected = idx;
                Invalidate();
                if (SelectedChanged != null) SelectedChanged(this, EventArgs.Empty);
            }
            base.OnMouseClick(e);
        }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null || Items == null || Items.Length == 0) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);
            RectangleF outer = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            using (SolidBrush bg = new SolidBrush(Pal.Surface)) Gfx.FillRound(g, bg, outer, 6);
            using (Pen bd = new Pen(Pal.Border, 1f)) Gfx.DrawRound(g, bd, outer, 6);
            float segW = (Width - 6f) / Items.Length;
            StringFormat sf = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter };
            for (int i = 0; i < Items.Length; i++)
            {
                RectangleF sr = new RectangleF(3f + i * segW, 3f, segW, Height - 6f);
                bool active = (i == _selected);
                if (active) { using (SolidBrush ab = new SolidBrush(Pal.Accent)) Gfx.FillRound(g, ab, sr, 4.5f); }
                else if (i == _hoverIdx) { using (SolidBrush hb = new SolidBrush(Pal.SurfaceHover)) Gfx.FillRound(g, hb, sr, 4.5f); }
                Color fg = active ? Pal.AccentFg : (i == _hoverIdx ? Pal.Fg : Pal.FgMuted);
                using (Font f = new Font("Segoe UI", 8.2f, active ? FontStyle.Bold : FontStyle.Regular))
                using (SolidBrush tb = new SolidBrush(fg)) g.DrawString(Items[i], f, tb, sr, sf);
            }
        }
    }

    class ModernDropdown : Control
    {
        public List<string> Items { get; private set; }
        public bool AllowCustom { get; set; }
        public Palette Pal { get; set; }
        private string _value = "";
        private bool _hover;
        public event EventHandler SelectedChanged;

        public string SelectedValue
        {
            get { return _value; }
            set { if (_value != value) { _value = value ?? ""; Invalidate(); } }
        }
        public ModernDropdown(IEnumerable<string> items, float dpi, int logicalW = 175, bool allowCustom = false)
        {
            Items = new List<string>(items); AllowCustom = allowCustom;
            _value = Items.Count > 0 ? Items[0] : "";
            Size = new Size((int)Math.Round(logicalW * dpi), (int)Math.Round(30 * dpi));
            Cursor = Cursors.Hand;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }
        protected override void OnEnabledChanged(EventArgs e) { Cursor = Enabled ? Cursors.Hand : Cursors.Default; if (!Enabled) _hover = false; Invalidate(); base.OnEnabledChanged(e); }
        protected override void OnMouseEnter(EventArgs e) { if (!Enabled) return; _hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { _hover = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnClick(EventArgs e)
        {
            base.OnClick(e);
            if (!Enabled || Pal == null) return;
            ContextMenuStrip cms = new ContextMenuStrip { Renderer = new ThemedMenuRenderer(Pal), ShowImageMargin = false, Font = new Font("Segoe UI", 8.8f), MaximumSize = new Size(Math.Max(Width, 210), 340) };
            foreach (string opt in Items)
            {
                string captured = opt;
                bool isSel = string.Equals(opt, _value, StringComparison.OrdinalIgnoreCase);
                ToolStripMenuItem mi = new ToolStripMenuItem(isSel ? ("\u25CF  " + opt) : ("    " + opt));
                mi.Click += (s, ev) => { if (_value != captured) { _value = captured; Invalidate(); if (SelectedChanged != null) SelectedChanged(this, EventArgs.Empty); } };
                cms.Items.Add(mi);
            }
            if (AllowCustom)
            {
                cms.Items.Add(new ToolStripSeparator());
                ToolStripMenuItem ci = new ToolStripMenuItem("    Custom...");
                ci.Click += (s, ev) =>
                {
                    string entered = PromptCustom(FindForm(), _value, Pal);
                    if (entered != null && entered.Trim().Length > 0) { _value = entered.Trim(); Invalidate(); if (SelectedChanged != null) SelectedChanged(this, EventArgs.Empty); }
                };
                cms.Items.Add(ci);
            }
            cms.Show(this, new Point(0, Height + 2));
        }

        private static string PromptCustom(Form owner, string current, Palette pal)
        {
            using (Form dlg = new Form { Text = "Custom Value", FormBorderStyle = FormBorderStyle.FixedDialog, StartPosition = FormStartPosition.CenterParent, MaximizeBox = false, MinimizeBox = false, ClientSize = new Size(300, 114), BackColor = pal.BgElevated, ForeColor = pal.Fg, Font = new Font("Segoe UI", 9.2f) })
            {
                dlg.HandleCreated += (s, e) => NativeApi.SetTitleBarTheme(dlg.Handle, pal.IsDark);
                TextBox tb = new TextBox { Text = current, Location = new Point(16, 16), Size = new Size(268, 28), BackColor = pal.Surface, ForeColor = pal.Fg, BorderStyle = BorderStyle.FixedSingle };
                Button ok = new Button { Text = "Apply", DialogResult = DialogResult.OK, Location = new Point(124, 62), Size = new Size(76, 32), FlatStyle = FlatStyle.Flat, BackColor = pal.Accent, ForeColor = pal.AccentFg };
                ok.FlatAppearance.BorderSize = 0;
                Button cancel = new Button { Text = "Cancel", DialogResult = DialogResult.Cancel, Location = new Point(208, 62), Size = new Size(76, 32), FlatStyle = FlatStyle.Flat, BackColor = pal.Surface, ForeColor = pal.Fg };
                cancel.FlatAppearance.BorderColor = pal.Border;
                dlg.Controls.AddRange(new Control[] { tb, ok, cancel });
                dlg.AcceptButton = ok; dlg.CancelButton = cancel;
                return dlg.ShowDialog(owner) == DialogResult.OK ? tb.Text : null;
            }
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);
            RectangleF r = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            bool activeHover = Enabled && _hover;
            using (SolidBrush b = new SolidBrush(activeHover ? Pal.SurfaceHover : Pal.Surface)) Gfx.FillRound(g, b, r, 6);
            using (Pen p = new Pen(activeHover ? Pal.BorderStrong : Pal.Border, 1f)) Gfx.DrawRound(g, p, r, 6);
            using (Font f = new Font("Segoe UI", 8.8f))
            using (SolidBrush tb = new SolidBrush(Enabled ? Pal.Fg : Pal.FgMuted))
                g.DrawString(_value, f, tb, new RectangleF(10, 0, Width - 26, Height), new StringFormat { Alignment = StringAlignment.Near, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter });
            float cx = Width - 12f, cy = Height / 2f;
            using (Pen cp = new Pen(activeHover ? Pal.Accent : Pal.FgMuted, 1.6f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            { g.DrawLine(cp, cx - 3.5f, cy - 2f, cx, cy + 2.2f); g.DrawLine(cp, cx, cy + 2.2f, cx + 3.5f, cy - 2f); }
        }
    }

    class CardPanel : Panel
    {
        public Palette Pal { get; set; }
        public bool TopAccentBar { get; set; }
        public bool HeroGradient { get; set; }
        public CardPanel() { SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true); }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) { base.OnPaint(e); return; }
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(Parent != null ? Parent.BackColor : Pal.Bg);
            RectangleF r = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            using (GraphicsPath clip = Gfx.RoundPath(r, 8))
            {
                if (HeroGradient && Width > 10 && Height > 10)
                {
                    Color cLeft = Pal.IsDark ? Color.FromArgb(94, 18, 32) : Color.FromArgb(254, 236, 240);
                    Color cMid = Pal.IsDark ? Color.FromArgb(46, 15, 23) : Color.FromArgb(251, 244, 246);
                    Color cRight = Pal.IsDark ? Color.FromArgb(22, 16, 20) : Color.FromArgb(247, 247, 250);
                    using (LinearGradientBrush lgb = new LinearGradientBrush(r, cLeft, cRight, 0f))
                    {
                        ColorBlend cb = new ColorBlend(3);
                        cb.Colors = new[] { cLeft, cMid, cRight };
                        cb.Positions = new[] { 0f, 0.48f, 1f };
                        lgb.InterpolationColors = cb;
                        g.FillPath(lgb, clip);
                    }
                    Color heroBorder = Pal.IsDark ? Color.FromArgb(132, 34, 52) : Color.FromArgb(228, 178, 190);
                    using (Pen p = new Pen(heroBorder, 1.15f)) g.DrawPath(p, clip);
                }
                else
                {
                    using (SolidBrush b = new SolidBrush(Pal.BgElevated)) g.FillPath(b, clip);
                    if (TopAccentBar && Width > 10)
                    {
                        g.SetClip(clip);
                        using (SolidBrush bAcc = new SolidBrush(Pal.Accent))
                            g.FillRectangle(bAcc, 0, 0, Width, 2.5f);
                        g.ResetClip();
                    }
                    using (Pen p = new Pen(Pal.Border, 1f)) g.DrawPath(p, clip);
                }
            }
        }
    }

    class ModernProgressBar : Control
    {
        public Palette Pal { get; set; }
        public int Minimum { get; set; }
        public int Maximum { get; set; }
        public int MarqueeAnimationSpeed { get; set; }
        private int _value;
        private ProgressBarStyle _style = ProgressBarStyle.Continuous;
        private float _phase = 0f;
        private System.Windows.Forms.Timer _anim;

        public ProgressBarStyle Style
        {
            get { return _style; }
            set { if (_style != value) { _style = value; SyncAnim(); Invalidate(); } }
        }

        public int Value
        {
            get { return _value; }
            set
            {
                int clamped = Math.Max(Minimum, Math.Min(Maximum, value));
                if (_value != clamped) { _value = clamped; Invalidate(); }
            }
        }

        public ModernProgressBar()
        {
            Minimum = 0; Maximum = 100; MarqueeAnimationSpeed = 28;
            SetStyle(ControlStyles.SupportsTransparentBackColor | ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            BackColor = Color.Transparent;
        }

        protected override void OnVisibleChanged(EventArgs e) { SyncAnim(); base.OnVisibleChanged(e); }

        protected override void Dispose(bool disposing)
        {
            if (disposing && _anim != null) { _anim.Stop(); _anim.Dispose(); _anim = null; }
            base.Dispose(disposing);
        }

        private void SyncAnim()
        {
            bool run = Visible && _style == ProgressBarStyle.Marquee;
            if (run)
            {
                if (_anim == null)
                {
                    _anim = new System.Windows.Forms.Timer { Interval = 24 };
                    _anim.Tick += (s, e) => { _phase += 0.022f; if (_phase > 1.32f) _phase = -0.32f; Invalidate(); };
                }
                if (!_anim.Enabled) _anim.Start();
            }
            else if (_anim != null && _anim.Enabled)
            {
                _anim.Stop();
            }
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null || Width < 6 || Height < 4) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;

            RectangleF track = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            float rad = track.Height * 0.5f;
            using (GraphicsPath trackPath = Gfx.RoundPath(track, rad))
            {
                Color trackBg = Pal.IsDark ? Color.FromArgb(148, 12, 10, 14) : Color.FromArgb(36, 20, 20, 28);
                using (SolidBrush tb = new SolidBrush(trackBg)) g.FillPath(tb, trackPath);

                g.SetClip(trackPath);
                Color cStart = Pal.IsDark ? Color.FromArgb(186, 24, 54) : Pal.AccentDark;
                Color cEnd = Pal.IsDark ? Color.FromArgb(255, 88, 118) : Pal.AccentHover;

                if (_style == ProgressBarStyle.Marquee)
                {
                    float segW = Math.Max(28f, track.Width * 0.30f);
                    float sx = track.Left + _phase * track.Width;
                    RectangleF seg = new RectangleF(sx, track.Top, segW, track.Height);
                    using (LinearGradientBrush lgb = new LinearGradientBrush(seg, Color.FromArgb(0, cStart), Color.FromArgb(0, cEnd), 0f))
                    {
                        ColorBlend cb = new ColorBlend(4);
                        cb.Colors = new[] { Color.FromArgb(0, cStart), cStart, cEnd, Color.FromArgb(0, cEnd) };
                        cb.Positions = new[] { 0f, 0.25f, 0.75f, 1f };
                        lgb.InterpolationColors = cb;
                        g.FillRectangle(lgb, seg);
                    }
                }
                else
                {
                    float frac = (Maximum > Minimum) ? (float)(_value - Minimum) / (Maximum - Minimum) : 0f;
                    float fillW = track.Width * Math.Max(0f, Math.Min(1f, frac));
                    if (fillW > 2f)
                    {
                        RectangleF fillR = new RectangleF(track.Left, track.Top, Math.Max(track.Height, fillW), track.Height);
                        using (LinearGradientBrush lgb = new LinearGradientBrush(fillR, cStart, cEnd, 0f))
                            Gfx.FillRound(g, lgb, fillR, rad);
                        // Subtle top specular highlight
                        RectangleF hiR = new RectangleF(fillR.Left + 1f, fillR.Top + 0.8f, Math.Max(2f, fillR.Width - 2f), Math.Max(1.2f, fillR.Height * 0.35f));
                        using (SolidBrush hb = new SolidBrush(Color.FromArgb(52, 255, 255, 255)))
                            Gfx.FillRound(g, hb, hiR, hiR.Height * 0.5f);
                    }
                }
                g.ResetClip();

                Color bdCol = Pal.IsDark ? Color.FromArgb(72, 255, 200, 212) : Color.FromArgb(55, 0, 0, 0);
                using (Pen bp = new Pen(bdCol, 1f)) g.DrawPath(bp, trackPath);
            }
        }
    }

    class SettingRowPanel : Panel
    {
        public string SettingKey, Category, TitleText, DescText;
        public bool IsModified;
        public Palette Pal;
        public Control RightControl;
        public Func<string> GetValue;
        public Action<string> SetValue;
        private readonly float _dpi;

        public SettingRowPanel(string key, string category, string title, string desc, float dpi, bool compact = false)
        {
            SettingKey = key; Category = category; TitleText = title; DescText = desc; _dpi = dpi;
            Height = (int)Math.Round((compact ? 48 : 54) * dpi);
            Margin = new Padding(0);
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            Resize += (s, e) => PositionRightControl();
        }
        public void AttachControl(Control ctrl) { RightControl = ctrl; Controls.Add(ctrl); PositionRightControl(); }
        public void PositionRightControl()
        {
            if (RightControl == null) return;
            RightControl.Left = Math.Max((int)Math.Round(210 * _dpi), Width - RightControl.Width - (int)Math.Round(16 * _dpi));
            RightControl.Top = (Height - RightControl.Height) / 2;
        }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            g.Clear(Pal.BgElevated);
            int padL = (int)Math.Round(16 * _dpi);
            int rightLimit = RightControl != null ? (RightControl.Left - (int)Math.Round(14 * _dpi)) : (Width - padL);
            int textW = Math.Max(100, rightLimit - padL);
            int titleX = padL;
            bool hasDesc = !string.IsNullOrEmpty(DescText);
            float titleY = hasDesc ? (7f * _dpi) : ((Height - 20f * _dpi) / 2f);
            if (IsModified)
            {
                float d = 7f * _dpi;
                using (SolidBrush dot = new SolidBrush(Pal.Accent)) g.FillEllipse(dot, padL, titleY + 5f * _dpi, d, d);
                titleX += (int)Math.Round(13 * _dpi);
                textW -= (int)Math.Round(13 * _dpi);
            }
            StringFormat sf = new StringFormat { Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap };
            using (Font tf = new Font("Segoe UI", 9.1f, FontStyle.Bold))
            using (SolidBrush tb = new SolidBrush(Pal.Fg))
                g.DrawString(TitleText, tf, tb, new RectangleF(titleX, titleY, textW, 20f * _dpi), sf);
            if (hasDesc)
            {
                using (Font df = new Font("Segoe UI", 8.0f))
                using (SolidBrush db = new SolidBrush(Pal.FgMuted))
                    g.DrawString(DescText, df, db, new RectangleF(padL, 28f * _dpi, Math.Max(100, rightLimit - padL), 18f * _dpi), sf);
            }
            using (Pen div = new Pen(Pal.Border, 1f)) g.DrawLine(div, padL, Height - 1, Width - padL, Height - 1);
        }
    }

    // ========================================================================
    // Main AMER Launcher Form (Clean, Minimal, Gamer-First)
    // ========================================================================
    class LauncherForm : Form
    {
        private const string AppVersion = "6.1.4";
        private readonly string _larpRoot, _configPath;
        private readonly NativeApi.GpuInfo _gpu;
        private readonly Size _nativeRes;
        private readonly int _nativeHz, _logicalCores;
        private readonly float _dpi;

        private LauncherConfig _cfg;
        private Palette _pal;
        private string _gameDir = "";
        private bool _loadingUi = false;
        private bool _advancedBuilt = false;
        private string _advFilter = "All";

        private int S(int px) { return (int)Math.Round(px * _dpi); }
        private Point P(int x, int y) { return new Point(S(x), S(y)); }
        private Size Z(int w, int h) { return new Size(S(w), S(h)); }

        private Process _activeProc;
        private string _activeKind = "";
        // Compile Shaders: the game window is kept hidden, progress comes from the log
        // ("queued=N" once, then "(M being made)" every 5 s), and PLAY can follow it.
        private System.Windows.Forms.Timer _hideTimer;
        private long _preloadTotal;
        private bool _playAfterPreload, _playModsAfterPreload;
        private string _preloadFlagPath, _activeCacheSubDir, _activeExePath;
        private bool _downloadingRuntimes = false;
        private bool _checkingUpdates = false;
        private bool _startupUpdatePrompted = false;
        private bool _startupRrPrompted = false;
        private AppUpdater.ReleaseInfo _pendingUpdate = null;
        private string _missingAction = "";
        private int? _nvShaderHeapMb = null;
        private bool _pagefilePrompted = false;
        private bool _diskSuboptPrompted = false;
        private System.Windows.Forms.Timer _diskWatchTimer;
        private long _lastCheckedFreeDiskGb = -1;
        private bool _switchedTo60 = false;
        private int _origHz = 0;
        private StreamWriter _logWriter;
        private string _activeLogPath, _activeArchivePath;
        private readonly object _logLock = new object();

        // Top Bar & Bottom Status Bar (V3-B Minimalist Top-Nav + Live GPU Status Pill)
        private Panel _topBar, _bottomBar, _contentHost, _brandLogoPanel, _pnlHeaderGpuPill;
        private string _headerGpuText = "";
        private bool _headerGpuOk = true;
        private Label _lblBrandMain, _lblVersionCaption;
        private System.Windows.Forms.Timer _updateBlinkTimer;
        private bool _updateBlinkPhase;
        private NavButton _navPlay, _navSetup, _navSettings, _navLogs;
        private AccentButton _btnThemeToggle, _btnCheckUpdate;

        // Pages
        private Panel _pagePlay, _pageSetup, _pageSettings, _pageLogs;

        // Play Page (V3-B: Hero Banner + Quick Toggles Strip + Preset/VRAM Strip + 2x3 Bento Grid)
        private CardPanel _cardHero, _cardQuickToggles, _cardPresetVram;
        private TableLayoutPanel _bentoGrid;
        private Label _lblHeroStatus, _lblPreloadStat, _lblFactsBar, _lblReadinessPill, _lblFgTileDesc;
        private AccentButton _btnPlay, _btnPlayMods, _btnStop, _btnPreload, _btnMissingFix;
        private ModernProgressBar _progPreload;

        // Quick Settings on Play (synced live with Settings)
        private static readonly string[] DensitySteps = new[] { "0%", "10%", "25%", "40%", "50%", "65%", "75%", "85%", "100%", "125%", "150%" };
        private ModernDropdown _qRes, _qScale, _qRrPreset, _qTex, _qFilter, _qFilterStrength;
        private SegmentedControl _qFps, _qConsole, _qUpscaler, _qFg, _qVramSeg;
        private ModernDropdown _qFgBackend;
        private ToggleSwitch _qOpt4Gb, _qOpt6Gb, _qOpt8Gb, _qFpsBoost, _qRt, _qRr;
        private readonly List<Panel> _togglePills = new List<Panel>();
        private ModernSlider _qSlCrowd, _qSlTraffic;
        private Label _qLblCrowdVal, _qLblTrafficVal;
        private AccentButton _qBtnPresetStock, _qBtnPresetPs5Pro, _qBtnPresetHighEnd;
        private AccentButton _btnPreStock, _btnPrePs5Pro, _btnPreHighEnd;
        private ModernDropdown _qGpuMode, _ddGpuMode;
        private Label _lblGpuTileDesc, _lblResRtDesc;

        // PC Setup Page
        private Label _lblSetupSummary, _lblGpuPrefVal, _lblSavesVal, _lblCacheVal;
        private AccentButton _btnFixAllSetup;
        private Label _lblMfgVal;
        private AccentButton _btnDlMfg;

        // Settings Sub-tabs (5 clean tabs: Display & Upscaling, Graphics, Controls, Engine INI, Mods)
        private AccentButton _subBtnGfx, _subBtnUp, _subBtnCtrl, _subBtnAdv, _subBtnMods;
        private Panel _subGfx, _subUp, _subCtrl, _subAdv, _subMods;
        private FlowLayoutPanel _modsListHost;
        private Label _lblProxyScan;
        private AccentButton _btnInstallKerosene;
        private Label _lblAutoSaved;

        // Display & Upscaling Controls
        private SegmentedControl _segUpscaler, _segReflex;
        private ModernDropdown _ddRes, _ddScale, _ddDlssPreset, _ddFgGen, _ddFgBackend, _ddSharpening, _ddRrPreset;
        private ToggleSwitch _tgDlssRr, _qUltimateEd, _qViceCityPack, _tgUltimateEd, _tgViceCityPack, _tgModsEnabled, _tgModsTrainer;
        private ModernDropdown _ddModHostName;
        private AccentButton _btnExportAmericasM;
        private AccentButton _btnDlDlss, _btnDlFsr, _btnDlXess;
        private Label _lblUpscalerRuntimeState;
        private SettingRowPanel _upFgBackendRow;

        // Controls
        private SegmentedControl _segPrompts;
        private ToggleSwitch _tgDualSense;

        // Display & Launcher + Engine INI
        private FlowLayoutPanel _gfxListHost, _advListHost;
        private TextBox _txtAdvSearch;
        private readonly List<SettingRowPanel> _iniRows = new List<SettingRowPanel>();
        private readonly Dictionary<string, AccentButton> _advCatButtons = new Dictionary<string, AccentButton>();
        private SegmentedControl _segConsole, _segDisplayMode, _segForceAf, _segAfterLaunch;
        private ModernDropdown _ddStreamBudget;
        private ToggleSwitch _tgOpt4Gb, _tgOpt6Gb, _tgOpt8Gb, _tgFpsBoost, _tgRt, _tgSkipIntro, _tgHdr, _tgForce60, _tgNoTearing, _tgTrainer, _tgStrictAlias;
        private Label _lblGameDirVal, _lblNvHeapVal, _lblPagefileVal, _lblDiskVal, _lblAdvUpdateVal;
        private AccentButton _btnNvHeap, _btnPagefile, _btnAdvCheckUpdate;

        // Logs
        private TextBox _txtConsole;

        private readonly List<Label> _mutedLabels = new List<Label>();
        private readonly List<Label> _titleLabels = new List<Label>();
        private readonly ToolTip _toolTip = new ToolTip();
        private string _importedSaveNotice = "";

        public LauncherForm()
        {
            _larpRoot = ResolveLarpRoot();
            _configPath = Path.Combine(_larpRoot, "launcher-config.ini");
            _gpu = NativeApi.DetectPrimaryGpu();
            _nativeRes = NativeApi.GetCurrentResolution();
            _nativeHz = NativeApi.GetCurrentHz();
            _logicalCores = Environment.ProcessorCount;
            using (Graphics g = Graphics.FromHwnd(IntPtr.Zero)) { _dpi = Math.Max(1.0f, g.DpiX / 96.0f); }

            bool isFirstRun = !File.Exists(_configPath);
            _cfg = LauncherConfig.Load(_configPath, _gpu, _nativeRes);
            if (EffectiveVramMode() == "4 GB")
            {
                if (isFirstRun || _cfg.Preset4GbVersion < LauncherConfig.CurrentPreset4GbVersion)
                {
                    Apply4GbGraphicsPresetToIni(true);
                    _cfg.Preset4GbVersion = LauncherConfig.CurrentPreset4GbVersion;
                    SaveConfigSilent();
                }
            }
            else if (isFirstRun && EffectiveVramMode() == "6 GB")
            {
                Apply6GbGraphicsPresetToIni(true);
                SaveConfigSilent();
            }
            _pal = _cfg.Theme == "light" ? Palette.Light() : Palette.Dark();
            _gameDir = LoadGameDir();
            TryAutoImportAppDataSaves();

            AutoScaleMode = AutoScaleMode.None;
            Text = "AMER v" + AppVersion;
            Size = Z(980, 740);
            MinimumSize = Z(920, 690);
            StartPosition = FormStartPosition.CenterScreen;
            Font = new Font("Segoe UI", 9.1f);
            try { Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath); } catch { }

            BuildLayout();
            PopulateControls();
            LoadIniRows();
            RefreshReadiness();
            ApplyTheme();
            SwitchPage("Play");

            Shown += (s, e) => { _btnPlay.Focus(); StartNvHeapCheckAsync(); CheckForUpdatesAsync(false); };
            Activated += (s, e) => { if (GetFreeDiskGb(_larpRoot) != _lastCheckedFreeDiskGb) RefreshReadiness(); };
            FormClosing += (s, e) => { StopHidingPreloadWindow(); StopDiskWatchTimer(); if (_activeKind == "preload" && _activeProc != null) { try { if (!_activeProc.HasExited) StopActiveProcess(); } catch { } } RestoreDisplayIfSwitched(); CloseLogWriter(); };
        }

        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            NativeApi.SetTitleBarTheme(Handle, _pal.IsDark);
        }

        private static bool HasAnyStandardExe(string dir)
        {
            return File.Exists(Path.Combine(dir, @"bin\AmerAsli.exe")) || File.Exists(Path.Combine(dir, @"bin\larp.exe"));
        }

        private static string ResolveStandardExe(string larpRoot)
        {
            string amerAsli = Path.Combine(larpRoot, @"bin\AmerAsli.exe");
            if (File.Exists(amerAsli)) return amerAsli;
            return Path.Combine(larpRoot, @"bin\larp.exe");
        }

        private static string ResolveStandardShaderReplaceDir(string larpRoot, string exePath)
        {
            if (!string.IsNullOrEmpty(exePath) && string.Equals(Path.GetFileName(exePath), "AmerAsli.exe", StringComparison.OrdinalIgnoreCase))
            {
                string hybridDir = Path.Combine(larpRoot, @"bin\shader-replace-hybrid");
                if (Directory.Exists(hybridDir)) return hybridDir;
            }
            return Path.Combine(larpRoot, @"bin\shader-replace");
        }

        private static string ResolveLarpRoot()
        {
            string exeDir = AppDomain.CurrentDomain.BaseDirectory.TrimEnd('\\');
            if (HasAnyStandardExe(exeDir)) return exeDir;
            string parent = Directory.GetParent(exeDir) != null ? Directory.GetParent(exeDir).FullName : exeDir;
            if (HasAnyStandardExe(parent)) return parent;
            return exeDir;
        }

        private string LoadGameDir()
        {
            string f = Path.Combine(_larpRoot, "game-dir.txt");
            if (!File.Exists(f)) return "";
            try
            {
                foreach (string line in File.ReadAllLines(f, Encoding.UTF8))
                {
                    string t = line.Trim().Trim('"').TrimEnd('\\');
                    if (t.Length > 0) return t;
                }
            }
            catch { }
            return "";
        }

        private string FormatShortGpuName()
        {
            string raw = (_gpu != null && !string.IsNullOrEmpty(_gpu.Name)) ? _gpu.Name.Trim() : "GPU";
            string s = raw
                .Replace("NVIDIA GeForce ", "")
                .Replace("NVIDIA ", "")
                .Replace("AMD Radeon ", "")
                .Replace("Intel(R) ", "")
                .Replace("Intel ", "")
                .Replace(" Laptop GPU", "")
                .Replace(" Graphics", "")
                .Trim();
            if (s.Length > 14) s = s.Substring(0, 14).Trim();
            return string.IsNullOrEmpty(s) ? "GPU" : s;
        }

        private void DrawMicroIcon(Graphics g, string kind, float x, float y, float sz, Color c)
        {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            float stroke = Math.Max(1.3f, 1.35f * _dpi);
            using (Pen p = new Pen(c, stroke) { StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round })
            using (SolidBrush b = new SolidBrush(c))
            {
                if (kind == "sliders")
                {
                    g.DrawLine(p, x, y + sz * 0.28f, x + sz, y + sz * 0.28f);
                    g.DrawLine(p, x, y + sz * 0.72f, x + sz, y + sz * 0.72f);
                    float r = sz * 0.14f;
                    g.FillEllipse(b, x + sz * 0.30f - r, y + sz * 0.28f - r, r * 2, r * 2);
                    g.FillEllipse(b, x + sz * 0.70f - r, y + sz * 0.72f - r, r * 2, r * 2);
                }
                else if (kind == "deck")
                {
                    g.DrawRectangle(p, x, y + sz * 0.14f, sz, sz * 0.72f);
                    g.DrawLine(p, x, y + sz * 0.42f, x + sz, y + sz * 0.42f);
                    g.FillEllipse(b, x + sz * 0.20f, y + sz * 0.56f, sz * 0.16f, sz * 0.16f);
                    g.FillEllipse(b, x + sz * 0.46f, y + sz * 0.56f, sz * 0.16f, sz * 0.16f);
                }
                else if (kind == "monitor")
                {
                    g.DrawRectangle(p, x, y + sz * 0.08f, sz, sz * 0.64f);
                    g.DrawLine(p, x + sz * 0.5f, y + sz * 0.72f, x + sz * 0.5f, y + sz * 0.92f);
                    g.DrawLine(p, x + sz * 0.26f, y + sz * 0.92f, x + sz * 0.74f, y + sz * 0.92f);
                }
                else if (kind == "fps")
                {
                    g.DrawArc(p, x, y + sz * 0.12f, sz, sz * 0.88f, 180, 180);
                    g.DrawLine(p, x + sz * 0.5f, y + sz * 0.60f, x + sz * 0.78f, y + sz * 0.30f);
                    g.FillEllipse(b, x + sz * 0.42f, y + sz * 0.52f, sz * 0.16f, sz * 0.16f);
                }
                else if (kind == "chip")
                {
                    float m = sz * 0.20f;
                    g.DrawRectangle(p, x + m, y + m, sz - 2 * m, sz - 2 * m);
                    g.DrawLine(p, x + sz * 0.36f, y, x + sz * 0.36f, y + m);
                    g.DrawLine(p, x + sz * 0.64f, y, x + sz * 0.64f, y + m);
                    g.DrawLine(p, x + sz * 0.36f, y + sz - m, x + sz * 0.36f, y + sz);
                    g.DrawLine(p, x + sz * 0.64f, y + sz - m, x + sz * 0.64f, y + sz);
                    g.DrawLine(p, x, y + sz * 0.36f, x + m, y + sz * 0.36f);
                    g.DrawLine(p, x, y + sz * 0.64f, x + m, y + sz * 0.64f);
                    g.DrawLine(p, x + sz - m, y + sz * 0.36f, x + sz, y + sz * 0.36f);
                    g.DrawLine(p, x + sz - m, y + sz * 0.64f, x + sz, y + sz * 0.64f);
                }
                else if (kind == "frames")
                {
                    g.DrawRectangle(p, x, y + sz * 0.24f, sz * 0.68f, sz * 0.64f);
                    g.DrawRectangle(p, x + sz * 0.30f, y + sz * 0.08f, sz * 0.68f, sz * 0.64f);
                }
                else if (kind == "texture")
                {
                    g.DrawRectangle(p, x, y + sz * 0.08f, sz, sz * 0.84f);
                    g.DrawLine(p, x + sz * 0.33f, y + sz * 0.08f, x + sz * 0.33f, y + sz * 0.92f);
                    g.DrawLine(p, x + sz * 0.67f, y + sz * 0.08f, x + sz * 0.67f, y + sz * 0.92f);
                    g.DrawLine(p, x, y + sz * 0.38f, x + sz, y + sz * 0.38f);
                    g.DrawLine(p, x, y + sz * 0.66f, x + sz, y + sz * 0.66f);
                }
                else if (kind == "crowd")
                {
                    float r = sz * 0.16f;
                    g.DrawEllipse(p, x + sz * 0.28f - r, y + sz * 0.12f, r * 2, r * 2);
                    g.DrawArc(p, x + sz * 0.04f, y + sz * 0.48f, sz * 0.48f, sz * 0.56f, 180, 180);
                    g.DrawEllipse(p, x + sz * 0.72f - r * 0.85f, y + sz * 0.18f, r * 1.7f, r * 1.7f);
                    g.DrawArc(p, x + sz * 0.50f, y + sz * 0.52f, sz * 0.44f, sz * 0.50f, 180, 180);
                }
            }
        }

        // ====================================================================
        // Main Shell: V3-B Minimalist Top-Nav + Live GPU Pill + Bottom Bar
        // ====================================================================
        private void BuildLayout()
        {
            _topBar = new Panel { Dock = DockStyle.Top, Height = S(76) };
            _topBar.Paint += (s, e) =>
            {
                using (SolidBrush botAcc = new SolidBrush(_pal.Accent))
                    e.Graphics.FillRectangle(botAcc, 0, _topBar.Height - Math.Max(2, S(2)), _topBar.Width, Math.Max(2, S(2)));
            };

            _brandLogoPanel = new Panel { Location = P(14, 7), Size = Z(60, 60) };
            _brandLogoPanel.Paint += (s, e) => Gfx.DrawAmerEmblem(e.Graphics, new Rectangle(0, 0, _brandLogoPanel.Width, _brandLogoPanel.Height), _pal, S(13));

            _lblBrandMain = new Label { Text = "AMER", Location = P(84, 14), AutoSize = true, Visible = false, Font = new Font("Segoe UI", 12.2f, FontStyle.Bold) };
            _titleLabels.Add(_lblBrandMain);

            _lblVersionCaption = new Label
            {
                Text = "v" + AppVersion,
                Location = P(84, 48),
                AutoSize = true,
                Visible = false,
                Tag = "brand_gold",
                Cursor = Cursors.Hand,
                Font = new Font("Segoe UI", 10.5f, FontStyle.Bold)
            };
            _lblVersionCaption.Click += (s, e) => OnCheckUpdateClicked();
            FormClosed += (s, e) =>
            {
                if (_updateBlinkTimer != null)
                {
                    _updateBlinkTimer.Stop();
                    _updateBlinkTimer.Dispose();
                    _updateBlinkTimer = null;
                }
            };

            _navPlay = new NavButton("play", "Play", _dpi, 84) { Location = P(88, 18) };
            _navSetup = new NavButton("setup", "Setup", _dpi, 102) { Location = P(178, 18) };
            _navSettings = new NavButton("settings", "Settings", _dpi, 102) { Location = P(286, 18) };
            _navLogs = new NavButton("logs", "Logs", _dpi, 84) { Location = P(394, 18) };

            _navPlay.Click += (s, e) => SwitchPage("Play");
            _navSetup.Click += (s, e) => { RefreshReadiness(); SwitchPage("Setup"); };
            _navSettings.Click += (s, e) => SwitchPage("Settings");
            _navLogs.Click += (s, e) => SwitchPage("Logs");

            _headerGpuText = FormatShortGpuName() + " \u00B7 Ready";
            _pnlHeaderGpuPill = new Panel { Location = P(590, 22), Size = Z(162, 30), Cursor = Cursors.Hand };
            _pnlHeaderGpuPill.Click += (s, e) => { RefreshReadiness(); SwitchPage("Setup"); };
            _pnlHeaderGpuPill.Paint += (s, e) =>
            {
                Graphics g = e.Graphics;
                g.SmoothingMode = SmoothingMode.AntiAlias;
                g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
                g.Clear(_pal.BgElevated);
                RectangleF r = new RectangleF(0.5f, 0.5f, _pnlHeaderGpuPill.Width - 1.5f, _pnlHeaderGpuPill.Height - 1.5f);
                Color dotCol = _headerGpuOk ? _pal.Ok : _pal.Warn;
                Color bgCol = _pal.IsDark
                    ? (_headerGpuOk ? Color.FromArgb(18, 38, 28) : Color.FromArgb(44, 34, 16))
                    : (_headerGpuOk ? Color.FromArgb(232, 248, 238) : Color.FromArgb(254, 246, 224));
                Color bdCol = _pal.IsDark
                    ? (_headerGpuOk ? Color.FromArgb(36, 98, 62) : Color.FromArgb(128, 96, 30))
                    : (_headerGpuOk ? Color.FromArgb(148, 214, 172) : Color.FromArgb(228, 184, 88));
                using (SolidBrush b = new SolidBrush(bgCol)) Gfx.FillRound(g, b, r, 6 * _dpi);
                using (Pen p = new Pen(bdCol, 1f)) Gfx.DrawRound(g, p, r, 6 * _dpi);
                float d = 7f * _dpi;
                using (SolidBrush db = new SolidBrush(dotCol))
                    g.FillEllipse(db, 10f * _dpi, (_pnlHeaderGpuPill.Height - d) * 0.5f, d, d);
                StringFormat sf = new StringFormat { Alignment = StringAlignment.Near, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap };
                using (Font tf = new Font("Segoe UI", 8.2f, FontStyle.Bold))
                using (SolidBrush tb = new SolidBrush(_pal.IsDark ? Color.FromArgb(228, 236, 230) : _pal.Fg))
                    g.DrawString(_headerGpuText, tf, tb, new RectangleF(23f * _dpi, 0, _pnlHeaderGpuPill.Width - 30f * _dpi, _pnlHeaderGpuPill.Height), sf);
            };

            _btnCheckUpdate = new AccentButton("Update") { Location = P(760, 22), Size = Z(86, 30) };
            _btnCheckUpdate.Click += (s, e) => OnCheckUpdateClicked();
            _btnThemeToggle = new AccentButton("Dark") { Location = P(854, 22), Size = Z(78, 30) };
            _btnThemeToggle.Click += (s, e) =>
            {
                _cfg.Theme = _pal.IsDark ? "light" : "dark";
                _pal = _cfg.Theme == "light" ? Palette.Light() : Palette.Dark();
                SaveConfigSilent();
                ApplyTheme();
            };

            _topBar.Controls.AddRange(new Control[] { _brandLogoPanel, _lblBrandMain, _lblVersionCaption, _navPlay, _navSetup, _navSettings, _navLogs, _pnlHeaderGpuPill, _btnCheckUpdate, _btnThemeToggle });
            _topBar.Resize += (s, e) =>
            {
                int rightMargin = S(18);
                _btnThemeToggle.Left = Math.Max(S(740), _topBar.ClientSize.Width - _btnThemeToggle.Width - rightMargin);
                _btnCheckUpdate.Left = _btnThemeToggle.Left - _btnCheckUpdate.Width - S(8);
                int pillRight = _btnCheckUpdate.Left - S(10);
                int pillMinLeft = _navLogs.Right + S(12);
                int availPillW = Math.Max(S(136), Math.Min(S(184), pillRight - pillMinLeft));
                _pnlHeaderGpuPill.Width = availPillW;
                _pnlHeaderGpuPill.Left = Math.Max(pillMinLeft, pillRight - availPillW);
                _pnlHeaderGpuPill.Invalidate();
            };

            _bottomBar = new Panel { Dock = DockStyle.Bottom, Height = S(32), Padding = new Padding(S(18), 0, S(18), 0) };
            _bottomBar.Paint += (s, e) =>
            {
                using (Pen p = new Pen(_pal.Border, 1)) e.Graphics.DrawLine(p, 0, 0, _bottomBar.Width, 0);
            };
            _lblFactsBar = new Label { Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft, AutoEllipsis = true, Font = new Font("Segoe UI", 8.1f) };
            _lblReadinessPill = new Label { Dock = DockStyle.Right, Width = S(235), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f, FontStyle.Bold), Cursor = Cursors.Hand, Tag = "status_ok", Text = "\u25CF  Ready" };
            _lblReadinessPill.Click += (s, e) => { RefreshReadiness(); SwitchPage("Setup"); };
            _mutedLabels.Add(_lblFactsBar);
            _bottomBar.Controls.Add(_lblFactsBar);
            _bottomBar.Controls.Add(_lblReadinessPill);

            _contentHost = new Panel { Dock = DockStyle.Fill, Padding = new Padding(S(20), S(12), S(20), S(12)) };
            BuildPlayPage();
            BuildSetupPage();
            BuildSettingsPage();
            BuildLogsPage();

            _contentHost.Controls.AddRange(new Control[] { _pagePlay, _pageSetup, _pageSettings, _pageLogs });
            Controls.Add(_contentHost);
            Controls.Add(_bottomBar);
            Controls.Add(_topBar);
        }

        private CardPanel MakeBentoTile(string iconKind, string title, string desc, Control ctrl, out Label descLbl)
        {
            CardPanel tile = new CardPanel { Dock = DockStyle.Fill, Margin = new Padding(S(5)), Padding = new Padding(S(14), S(10), S(14), S(10)), Pal = _pal };
            Panel headerRow = new Panel { Dock = DockStyle.Top, Height = S(22), BackColor = Color.Transparent };
            Panel iconBox = new Panel { Location = P(0, 3), Size = Z(16, 16), BackColor = Color.Transparent };
            iconBox.Paint += (s, e) => DrawMicroIcon(e.Graphics, iconKind, 1f, 1f, Math.Min(iconBox.Width, iconBox.Height) - 2f, _pal.Accent);
            Label lblTitle = new Label { Text = title, UseMnemonic = false, Location = P(22, 1), AutoSize = true, Font = new Font("Segoe UI", 9.6f, FontStyle.Bold) };
            _titleLabels.Add(lblTitle);
            headerRow.Controls.Add(iconBox);
            headerRow.Controls.Add(lblTitle);

            descLbl = new Label { Text = desc, UseMnemonic = false, Dock = DockStyle.Top, Height = S(18), Padding = new Padding(S(22), 0, 0, 0), Font = new Font("Segoe UI", 8.0f), AutoEllipsis = true };
            _mutedLabels.Add(descLbl);
            Panel ctrlHost = new Panel { Dock = DockStyle.Fill, BackColor = Color.Transparent };
            ctrl.Location = P(0, 6);
            ctrlHost.Controls.Add(ctrl);
            ctrlHost.Resize += (s, e) => { ctrl.Top = Math.Max(0, (ctrlHost.ClientSize.Height - ctrl.Height) / 2); };
            tile.Controls.Add(ctrlHost);
            tile.Controls.Add(descLbl);
            tile.Controls.Add(headerRow);
            return tile;
        }

        private List<string> BuildResolutionList()
        {
            List<string> items = new List<string>
            {
                string.Format("{0}x{1}", _nativeRes.Width, _nativeRes.Height),
                "1280x720",
                "1280x800",
                "1366x768",
                "1440x900",
                "1600x900",
                "1664x936",
                "1680x1050",
                "1920x1080",
                "1920x1200",
                "2560x1080",
                "2560x1440",
                "2560x1600",
                "3440x1440",
                "3840x1080",
                "3840x1600",
                "3840x2160",
                "5120x1440"
            };
            if (!string.IsNullOrEmpty(_cfg.Resolution) && !_cfg.Resolution.Equals("Auto", StringComparison.OrdinalIgnoreCase))
            {
                items.Insert(0, _cfg.Resolution);
            }
            List<string> unique = items.Distinct(StringComparer.OrdinalIgnoreCase).ToList();
            unique.Add("Custom...");
            return unique;
        }

        private static bool TryParseResolution(string raw, out string normalized)
        {
            normalized = "";
            if (string.IsNullOrWhiteSpace(raw)) return false;
            string s = raw.Trim().ToLowerInvariant().Replace(" ", "").Replace("*", "x").Replace("\u00D7", "x");
            string[] parts = s.Split('x');
            if (parts.Length != 2) return false;
            int w, h;
            if (!int.TryParse(parts[0], out w) || !int.TryParse(parts[1], out h)) return false;
            if (w < 640 || w > 7680 || h < 480 || h > 4320) return false;
            normalized = string.Format("{0}x{1}", w, h);
            return true;
        }

        private string PromptCustomText(string title, string prompt, string initialValue)
        {
            using (Form dlg = new Form())
            {
                dlg.Text = title;
                dlg.FormBorderStyle = FormBorderStyle.FixedDialog;
                dlg.StartPosition = FormStartPosition.CenterParent;
                dlg.MinimizeBox = false;
                dlg.MaximizeBox = false;
                dlg.ClientSize = new Size(S(340), S(128));
                dlg.BackColor = _pal.BgElevated;
                dlg.ForeColor = _pal.Fg;

                Label lbl = new Label { Text = prompt, Location = P(14, 12), Size = Z(312, 32), Font = new Font("Segoe UI", 9.0f), ForeColor = _pal.Fg };
                TextBox txt = new TextBox { Text = initialValue ?? "", Location = P(14, 48), Size = Z(312, 24), Font = new Font("Segoe UI", 9.5f), BackColor = _pal.Surface, ForeColor = _pal.Fg };
                Button btnOk = new Button { Text = "OK", DialogResult = DialogResult.OK, Location = P(162, 86), Size = Z(78, 28) };
                Button btnCancel = new Button { Text = "Cancel", DialogResult = DialogResult.Cancel, Location = P(248, 86), Size = Z(78, 28) };
                dlg.Controls.AddRange(new Control[] { lbl, txt, btnOk, btnCancel });
                dlg.AcceptButton = btnOk;
                dlg.CancelButton = btnCancel;
                return dlg.ShowDialog(this) == DialogResult.OK ? txt.Text.Trim() : null;
            }
        }

        private void ApplyResolutionSelection(string val)
        {
            if (string.Equals(val, "Custom...", StringComparison.OrdinalIgnoreCase))
            {
                string cur = string.IsNullOrEmpty(_cfg.Resolution) ? string.Format("{0}x{1}", _nativeRes.Width, _nativeRes.Height) : _cfg.Resolution;
                string input = PromptCustomText("Custom Resolution", "Enter resolution as WidthxHeight (e.g. 1728x972, 1600x900):", cur);
                string norm;
                if (input != null && TryParseResolution(input, out norm))
                {
                    _cfg.Resolution = norm;
                }
                else if (input != null)
                {
                    MessageBox.Show(this, "Invalid resolution format. Use WidthxHeight between 640x480 and 7680x4320 (e.g. 1728x972).", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            }
            else if (!string.IsNullOrWhiteSpace(val))
            {
                _cfg.Resolution = val.Trim();
            }

            _loadingUi = true;
            try
            {
                string active = string.IsNullOrEmpty(_cfg.Resolution) ? string.Format("{0}x{1}", _nativeRes.Width, _nativeRes.Height) : _cfg.Resolution;
                if (_qRes != null) _qRes.SelectedValue = active;
                if (_ddRes != null) _ddRes.SelectedValue = active;
            }
            finally { _loadingUi = false; }
            SaveConfigSilent();
        }

        private void SyncOwnedContentControls()
        {
            _loadingUi = true;
            try
            {
                if (_qUltimateEd != null) _qUltimateEd.Checked = _cfg.UltimateEdition;
                if (_qViceCityPack != null) _qViceCityPack.Checked = _cfg.ViceCityPack;
                if (_tgUltimateEd != null) _tgUltimateEd.Checked = _cfg.UltimateEdition;
                if (_tgViceCityPack != null) _tgViceCityPack.Checked = _cfg.ViceCityPack;
            }
            finally { _loadingUi = false; }
        }

        private Panel MakeTogglePill(string labelText, ToggleSwitch sw, string tooltip)
        {
            Panel pill = new Panel { Height = S(30), Cursor = Cursors.Hand, Tag = "toggle_pill" };
            Label lbl = new Label
            {
                Text = labelText,
                UseMnemonic = false,
                AutoSize = true,
                Location = P(10, 6),
                Cursor = Cursors.Hand,
                BackColor = Color.Transparent,
                Font = new Font("Segoe UI", 8.3f, FontStyle.Bold)
            };
            _titleLabels.Add(lbl);
            sw.Top = Math.Max(1, (pill.Height - sw.Height) / 2);
            pill.Controls.Add(lbl);
            pill.Controls.Add(sw);
            pill.Paint += (s, e) =>
            {
                Graphics g = e.Graphics;
                g.SmoothingMode = SmoothingMode.AntiAlias;
                g.Clear(_pal.BgElevated);
                RectangleF r = new RectangleF(0.5f, 0.5f, pill.Width - 1.5f, pill.Height - 1.5f);
                Color bg = _pal.IsDark ? Color.FromArgb(20, 20, 25) : _pal.Surface;
                Color bd = (sw.Enabled && sw.Checked) ? Color.FromArgb(_pal.IsDark ? 120 : 170, _pal.Accent) : _pal.Border;
                using (SolidBrush b = new SolidBrush(bg)) Gfx.FillRound(g, b, r, 7 * _dpi);
                using (Pen p = new Pen(bd, 1f)) Gfx.DrawRound(g, p, r, 7 * _dpi);
            };
            sw.CheckedChanged += (s, e) => pill.Invalidate();
            pill.Click += (s, e) => { if (sw.Enabled) sw.Checked = !sw.Checked; };
            lbl.Click += (s, e) => { if (sw.Enabled) sw.Checked = !sw.Checked; };
            pill.Resize += (s, e) =>
            {
                sw.Left = Math.Max(lbl.Right + S(6), pill.ClientSize.Width - sw.Width - S(8));
                sw.Top = Math.Max(1, (pill.ClientSize.Height - sw.Height) / 2);
                lbl.Top = Math.Max(1, (pill.ClientSize.Height - lbl.Height) / 2);
            };
            if (!string.IsNullOrEmpty(tooltip))
            {
                _toolTip.SetToolTip(pill, tooltip);
                _toolTip.SetToolTip(lbl, tooltip);
                _toolTip.SetToolTip(sw, tooltip);
            }
            _togglePills.Add(pill);
            return pill;
        }

        // ====================================================================
        // Page 1: PLAY (V3-B Hero Banner + 2 Action Strips + 2x3 Bento Grid)
        // ====================================================================
        private void BuildPlayPage()
        {
            _pagePlay = new Panel { Dock = DockStyle.Fill };

            // 1. Hero Banner (Obsidian-to-Crimson Gradient)
            _cardHero = new CardPanel { Dock = DockStyle.Top, Height = S(84), HeroGradient = true, Pal = _pal };

            Label lblHero = new Label { Text = "GRAND THEFT AUTO VI", Location = P(20, 10), AutoSize = true, BackColor = Color.Transparent, Tag = "hero_title", Font = new Font("Segoe UI", 14.2f, FontStyle.Bold) };
            _titleLabels.Add(lblHero);

            _lblHeroStatus = new Label { Text = "", Location = P(20, 38), Size = Z(300, 19), AutoEllipsis = true, BackColor = Color.Transparent, Tag = "hero_sub", Font = new Font("Segoe UI", 8.5f) };
            _lblPreloadStat = new Label { Text = "", Location = P(330, 38), Size = Z(190, 19), TextAlign = ContentAlignment.MiddleRight, AutoEllipsis = true, BackColor = Color.Transparent, Tag = "hero_title", Font = new Font("Segoe UI", 8.3f, FontStyle.Bold), Visible = false };
            _progPreload = new ModernProgressBar { Location = P(20, 62), Size = Z(420, 9), Style = ProgressBarStyle.Continuous, Pal = _pal, Visible = false };
            _mutedLabels.Add(_lblHeroStatus);

            _btnMissingFix = new AccentButton("Fix Setup") { Location = P(350, 24), Size = Z(116, 34), Visible = false };
            _btnMissingFix.Click += (s, e) => HandleMissingFixClick();

            _btnPreload = new AccentButton("Compile Shaders") { Location = P(476, 24), Size = Z(128, 34) };
            _btnPreload.Click += (s, e) => LaunchGame(true, false);
            _toolTip.SetToolTip(_btnPreload, "Fast Compile Shaders (pre-compile pipeline cache in background).");

            _btnPlayMods = new AccentButton("\u25B6  PLAY + MODS") { Location = P(612, 22), Size = Z(138, 38) };
            _btnPlayMods.Click += (s, e) => OnPlayWithModsClicked();
            _toolTip.SetToolTip(_btnPlayMods, "Play with mods enabled (ViceHook + Kerosene / custom .dll & .asi in mods\\). Auto-installs Kerosene if mods\\ is empty.");

            _btnPlay = new AccentButton("\u25B6  PLAY", true) { Location = P(758, 22), Size = Z(116, 38) };
            _btnPlay.Click += (s, e) => LaunchGame(false, false);
            _toolTip.SetToolTip(_btnPlay, "Play clean without mods (Vanilla).");

            _btnStop = new AccentButton("\u25A0  STOP") { Location = P(758, 22), Size = Z(116, 38), DangerStyle = true, Visible = false };
            _btnStop.Click += (s, e) => StopActiveProcess();

            _cardHero.Controls.AddRange(new Control[] { lblHero, _lblHeroStatus, _lblPreloadStat, _progPreload, _btnMissingFix, _btnPreload, _btnPlayMods, _btnPlay, _btnStop });
            Action layoutHero = () =>
            {
                int r = _cardHero.ClientSize.Width - S(18);
                int midY = (_cardHero.ClientSize.Height - _btnPlay.Height) / 2;
                _btnPlay.Left = r - _btnPlay.Width;
                _btnPlay.Top = midY;
                _btnStop.Left = _btnPlay.Left;
                _btnStop.Top = midY;
                _btnPlayMods.Left = _btnPlay.Left - _btnPlayMods.Width - S(8);
                _btnPlayMods.Top = midY;
                _btnPreload.Left = _btnPlayMods.Left - _btnPreload.Width - S(8);
                _btnPreload.Top = (_cardHero.ClientSize.Height - _btnPreload.Height) / 2;
                _btnMissingFix.Left = _btnPreload.Left - _btnMissingFix.Width - S(8);
                _btnMissingFix.Top = _btnPreload.Top;
                int leftLimit = _btnMissingFix.Visible ? _btnMissingFix.Left : _btnPreload.Left;
                int barW = Math.Max(S(240), leftLimit - S(38));
                _progPreload.Width = barW;
                int statW = S(185);
                _lblPreloadStat.Left = _progPreload.Left + barW - statW;
                _lblPreloadStat.Width = statW;
                _lblHeroStatus.Width = _lblPreloadStat.Visible
                    ? Math.Max(S(140), _lblPreloadStat.Left - _lblHeroStatus.Left - S(8))
                    : barW;
            };
            _cardHero.Resize += (s, e) => layoutHero();
            _lblPreloadStat.VisibleChanged += (s, e) => layoutHero();
            _btnMissingFix.VisibleChanged += (s, e) => layoutHero();

            // 2. Strip 1: QUICK TOGGLES (5 Pill Switches — Zero Clipping at Any DPI)
            _cardQuickToggles = MakeCard(false, S(46));
            _cardQuickToggles.Dock = DockStyle.Top;

            Panel qtIcon = new Panel { Location = P(14, 15), Size = Z(15, 15), BackColor = Color.Transparent };
            qtIcon.Paint += (s, e) => DrawMicroIcon(e.Graphics, "sliders", 1f, 1f, Math.Min(qtIcon.Width, qtIcon.Height) - 2f, _pal.Accent);
            Label lblQtTitle = new Label { Text = "QUICK TOGGLES", UseMnemonic = false, Location = P(34, 15), AutoSize = true, Font = new Font("Segoe UI", 8.0f, FontStyle.Bold) };
            _mutedLabels.Add(lblQtTitle);

            _qFpsBoost = new ToggleSwitch(_dpi);
            _qRt = new ToggleSwitch(_dpi);
            _qRr = new ToggleSwitch(_dpi);
            _qViceCityPack = new ToggleSwitch(_dpi);
            _qUltimateEd = new ToggleSwitch(_dpi);

            Panel pillFpsBoost = MakeTogglePill("FPS Boost", _qFpsBoost, "ON: Instant engine lighting, volumetric & foliage boost for all GPUs (already included in 4 GB & 6 GB modes) + adaptive crowd/LOD protection under heavy drops (default OFF).");
            Panel pillRt = MakeTogglePill("Ray Tracing", _qRt, "Hardware DXR 1.1 Ray Tracing (ON = full lighting, OFF = ambient stand-in).");
            Panel pillRr = MakeTogglePill("DLSS RR", _qRr, "DLSS Ray Reconstruction (Opt-in, default OFF). Requires RTX GPU + bin\\dlss\\nvngx_dlssd.dll.");
            Panel pillVc = MakeTogglePill("Vice City Pack", _qViceCityPack, "Enable Vintage Vice City Pack durable content via LARP_OWNED (9PLVSSH8849X).");
            Panel pillUe = MakeTogglePill("Ultimate Edition", _qUltimateEd, "Enable Ultimate Edition Upgrade durable content via LARP_OWNED (9PN4LLBR8RCH).");

            _cardQuickToggles.Controls.AddRange(new Control[] { qtIcon, lblQtTitle, pillFpsBoost, pillRt, pillRr, pillVc, pillUe });
            _cardQuickToggles.Resize += (s, e) =>
            {
                int startX = S(132);
                int endX = _cardQuickToggles.ClientSize.Width - S(14);
                int gap = S(7);
                int totalAvail = Math.Max(S(500), endX - startX);
                // Weighted widths proportional to label length so no text ever clips
                int[] weights = new[] { 17, 19, 17, 23, 24 };
                Panel[] pills = new[] { pillFpsBoost, pillRt, pillRr, pillVc, pillUe };
                int usableW = totalAvail - gap * (pills.Length - 1);
                int x = startX;
                int py = (_cardQuickToggles.ClientSize.Height - pills[0].Height) / 2;
                for (int i = 0; i < pills.Length; i++)
                {
                    int w = (i == pills.Length - 1) ? (endX - x) : (usableW * weights[i] / 100);
                    pills[i].Bounds = new Rectangle(x, py, Math.Max(S(96), w), pills[i].Height);
                    x += pills[i].Width + gap;
                }
            };

            // 3. Strip 2: PRESET & VRAM DECK
            _cardPresetVram = MakeCard(false, S(46));
            _cardPresetVram.Dock = DockStyle.Top;

            Panel pvIcon = new Panel { Location = P(14, 15), Size = Z(15, 15), BackColor = Color.Transparent };
            pvIcon.Paint += (s, e) => DrawMicroIcon(e.Graphics, "deck", 1f, 1f, Math.Min(pvIcon.Width, pvIcon.Height) - 2f, _pal.Accent);
            Label lblPvTitle = new Label { Text = "PRESET & VRAM", UseMnemonic = false, Location = P(34, 15), AutoSize = true, Font = new Font("Segoe UI", 8.0f, FontStyle.Bold) };
            _mutedLabels.Add(lblPvTitle);

            _qBtnPresetStock = new AccentButton("Stock") { Size = Z(74, 28) };
            _qBtnPresetPs5Pro = new AccentButton("PS5 Pro") { Size = Z(80, 28) };
            _qBtnPresetHighEnd = new AccentButton("High-End") { Size = Z(86, 28) };
            _qBtnPresetStock.Click += (s, e) => ApplyGraphicsPreset("stock");
            _qBtnPresetPs5Pro.Click += (s, e) => ApplyGraphicsPreset("ps5pro");
            _qBtnPresetHighEnd.Click += (s, e) => ApplyGraphicsPreset("highend");
            _toolTip.SetToolTip(_qBtnPresetStock, "Reset graphics settings to exact stock defaults.");
            _toolTip.SetToolTip(_qBtnPresetPs5Pro, "Series X + High RT/shadows/volumetrics + Quality 0.667 + 0% 6 GB tuners (12 GB+ VRAM).");
            _toolTip.SetToolTip(_qBtnPresetHighEnd, "Series X + Ultra RT/shadows/LOD 1.5x + 125% crowd/traffic + 0.77 scale (16 GB+ VRAM).");

            Label lblVramDeck = new Label { Text = "VRAM", UseMnemonic = false, AutoSize = true, Font = new Font("Segoe UI", 8.0f, FontStyle.Bold) };
            _mutedLabels.Add(lblVramDeck);

            _qVramSeg = new SegmentedControl(new[] { "Off", "4GB", "6GB", "8GB" }, _dpi);
            _qVramSeg.Width = S(228);
            _qVramSeg.Height = S(28);
            _toolTip.SetToolTip(_qVramSeg, "VRAM optimization tier: Off (no VRAM limiter), 4GB (2880 MiB tier + 50% pop), 6GB (Stream Auto + scale <=0.50), 8GB (Series S + Quality 0.667).");
            _qVramSeg.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                string v = _qVramSeg.SelectedValue;
                if (v == "4GB") ApplyVramModeChange("4 GB");
                else if (v == "6GB") ApplyVramModeChange("6 GB");
                else if (v == "8GB") ApplyVramModeChange("8 GB");
                else ApplyVramModeChange("Off");
            };

            Panel pvDivider = new Panel { Size = new Size(1, S(22)), Tag = "strip_divider" };

            _cardPresetVram.Controls.AddRange(new Control[] { pvIcon, lblPvTitle, _qBtnPresetStock, _qBtnPresetPs5Pro, _qBtnPresetHighEnd, pvDivider, lblVramDeck, _qVramSeg });
            _cardPresetVram.Resize += (s, e) =>
            {
                int cy = _cardPresetVram.ClientSize.Height / 2;
                int px = S(132);
                _qBtnPresetStock.Location = new Point(px, cy - _qBtnPresetStock.Height / 2);
                _qBtnPresetPs5Pro.Location = new Point(_qBtnPresetStock.Right + S(6), cy - _qBtnPresetPs5Pro.Height / 2);
                _qBtnPresetHighEnd.Location = new Point(_qBtnPresetPs5Pro.Right + S(6), cy - _qBtnPresetHighEnd.Height / 2);

                _qVramSeg.Location = new Point(_cardPresetVram.ClientSize.Width - _qVramSeg.Width - S(14), cy - _qVramSeg.Height / 2);
                lblVramDeck.Location = new Point(_qVramSeg.Left - lblVramDeck.Width - S(10), cy - lblVramDeck.Height / 2);

                int divX = (_qBtnPresetHighEnd.Right + lblVramDeck.Left) / 2;
                pvDivider.Location = new Point(divX, cy - pvDivider.Height / 2);
            };

            // Hidden legacy fields kept non-null so existing helper methods stay 100% compatible
            _qOpt4Gb = new ToggleSwitch(_dpi) { Visible = false };
            _qOpt6Gb = new ToggleSwitch(_dpi) { Visible = false };
            _qOpt8Gb = new ToggleSwitch(_dpi) { Visible = false };

            // 4. 2x3 Bento Grid (1 Single Row of Controls Per Card — 100% DPI-Safe)
            _bentoGrid = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                ColumnCount = 2,
                RowCount = 3,
                Padding = new Padding(0),
                Margin = new Padding(0)
            };
            _bentoGrid.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 50f));
            _bentoGrid.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 50f));
            _bentoGrid.RowStyles.Add(new RowStyle(SizeType.Percent, 33.333f));
            _bentoGrid.RowStyles.Add(new RowStyle(SizeType.Percent, 33.333f));
            _bentoGrid.RowStyles.Add(new RowStyle(SizeType.Percent, 33.334f));

            List<string> resItems = BuildResolutionList();
            _qRes = new ModernDropdown(resItems, _dpi, 134, true);
            _qConsole = new SegmentedControl(new[] { "Series S", "Series X" }, _dpi);
            _qConsole.Width = S(140);
            _qRrPreset = new ModernDropdown(new[] { "F", "E", "D" }, _dpi, 54);
            _toolTip.SetToolTip(_qRrPreset, "DLSS Ray Reconstruction render preset (F default, E, or D). Active when DLSS RR is ON.");

            _qFps = new SegmentedControl(new[] { "30", "40", "60", "Uncap", "Custom" }, _dpi) { AlwaysFireLastClick = true };
            _qFps.Width = S(248);
            _toolTip.SetToolTip(_qFps, "Target FPS cap (30 / 40 / 60 / Uncap, or click Custom to enter any FPS between 15 and 239).");
            _qGpuMode = new ModernDropdown(new[] { "Auto", "Standard (RTX / RX 6000+)", "No-RT (GTX 16xx)", "Legacy (GTX 10xx)" }, _dpi, 144) { Pal = _pal };
            _qGpuMode.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyGpuModeChange(_qGpuMode.SelectedValue, true); };

            _qUpscaler = new SegmentedControl(new[] { "dlss", "fsr", "xess", "dittosr", "off" }, _dpi);
            _qScale = new ModernDropdown(new[] { "0.50", "0.5333", "0.58", "0.667", "0.77", "1.00" }, _dpi, 118, true);

            _qFg = new SegmentedControl(new[] { "off", "2x", "3x", "4x", "5x", "6x" }, _dpi);
            _qFgBackend = new ModernDropdown(new[] { "Auto", "dlss", "dlss-mfg", "mvfg", "fsr", "xess", "ditto" }, _dpi, 114);

            _qTex = new ModernDropdown(new[] { "full", "1 level down", "2 levels down" }, _dpi, 136);
            _qFilter = new ModernDropdown(new[] { "Off", "Vice", "Noir", "Sunset", "Bleach", "Clean", "Neon", "Gold" }, _dpi, 116);
            _qFilterStrength = new ModernDropdown(new[] { "100%", "75%", "50%", "25%" }, _dpi, 84);

            // Tile (0,0): Resolution, Console & Ray Reconstruction
            Label lblRrPresetQuick = new Label { Text = "RR Preset", UseMnemonic = false, AutoSize = true, Font = new Font("Segoe UI", 8.4f, FontStyle.Bold) };
            _titleLabels.Add(lblRrPresetQuick);
            int rrLblW = lblRrPresetQuick.PreferredWidth;
            int resRowW = _qRes.Width + S(8) + _qConsole.Width + S(8) + rrLblW + S(5) + _qRrPreset.Width;
            Panel resConsoleBox = new Panel { Size = new Size(resRowW, _qConsole.Height), BackColor = Color.Transparent };
            _qRes.Location = P(0, 1);
            _qConsole.Location = new Point(_qRes.Width + S(8), 0);
            lblRrPresetQuick.Location = new Point(_qConsole.Right + S(8), Math.Max(0, (_qConsole.Height - lblRrPresetQuick.PreferredHeight) / 2));
            _qRrPreset.Location = new Point(lblRrPresetQuick.Left + rrLblW + S(5), S(1));
            resConsoleBox.Controls.AddRange(new Control[] { _qRes, _qConsole, lblRrPresetQuick, _qRrPreset });

            // Tile (1,0): Frame Rate Cap & GPU Mode
            Panel fpsGpuBox = new Panel { Size = new Size(_qFps.Width + _qGpuMode.Width + S(8), _qFps.Height), BackColor = Color.Transparent };
            _qFps.Location = new Point(0, 0);
            _qGpuMode.Location = new Point(_qFps.Width + S(8), S(1));
            fpsGpuBox.Controls.AddRange(new Control[] { _qFps, _qGpuMode });

            // Tile (0,1): Upscaler & Scale
            Panel upBox = new Panel { Size = new Size(_qUpscaler.Width + _qScale.Width + S(8), _qUpscaler.Height), BackColor = Color.Transparent };
            _qUpscaler.Location = new Point(0, 0);
            _qScale.Location = new Point(_qUpscaler.Width + S(8), 0);
            upBox.Controls.AddRange(new Control[] { _qUpscaler, _qScale });

            // Tile (1,1): Frame Generation
            Panel fgBox = new Panel { Size = new Size(_qFg.Width + _qFgBackend.Width + S(8), _qFg.Height), BackColor = Color.Transparent };
            _qFg.Location = new Point(0, 0);
            _qFgBackend.Location = new Point(_qFg.Width + S(8), 0);
            fgBox.Controls.AddRange(new Control[] { _qFg, _qFgBackend });

            // Tile (0,2): Texture & Game Filter
            Panel texFilterBox = new Panel { Size = Z(396, 32), BackColor = Color.Transparent };
            _qTex.Location = P(0, 1);
            Label lblFilterQuick = new Label { Text = "Filter", UseMnemonic = false, AutoSize = false, Size = Z(40, 30), Location = P(140, 1), TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.8f, FontStyle.Bold) };
            _titleLabels.Add(lblFilterQuick);
            _qFilter.Location = P(184, 1);
            _qFilterStrength.Location = P(304, 1);
            _toolTip.SetToolTip(_qTex, "In-game texture mip level (full recommended).");
            _toolTip.SetToolTip(_qFilter, "Built-in cinematic Game Filter (< 0.2 ms, HUD untouched, synced with F10).");
            _toolTip.SetToolTip(_qFilterStrength, "Blend intensity of the active Game Filter (25%-100%).");
            texFilterBox.Controls.AddRange(new Control[] { _qTex, lblFilterQuick, _qFilter, _qFilterStrength });

            // Tile (1,2): Crowd & Traffic
            Panel popBox = new Panel { Size = Z(396, 32), BackColor = Color.Transparent };
            Label lblCrowdQuick = new Label { Text = "Crowd", UseMnemonic = false, AutoSize = false, Size = Z(44, 24), Location = P(0, 4), TextAlign = ContentAlignment.MiddleLeft, Font = new Font("Segoe UI", 8.6f, FontStyle.Bold) };
            _titleLabels.Add(lblCrowdQuick);
            _qSlCrowd = new ModernSlider(_dpi, 102) { Location = P(46, 3), Minimum = 0, Maximum = DensitySteps.Length - 1 };
            _qSlCrowd.SetValueSilent(8);
            _qLblCrowdVal = new Label { Text = "100%", UseMnemonic = false, AutoSize = false, Size = Z(40, 24), Location = P(150, 4), TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI Semibold", 8.4f) };
            _titleLabels.Add(_qLblCrowdVal);
            Label lblTrafficQuick = new Label { Text = "Traffic", UseMnemonic = false, AutoSize = false, Size = Z(44, 24), Location = P(202, 4), TextAlign = ContentAlignment.MiddleLeft, Font = new Font("Segoe UI", 8.6f, FontStyle.Bold) };
            _titleLabels.Add(lblTrafficQuick);
            _qSlTraffic = new ModernSlider(_dpi, 102) { Location = P(248, 3), Minimum = 0, Maximum = DensitySteps.Length - 1 };
            _qSlTraffic.SetValueSilent(8);
            _qLblTrafficVal = new Label { Text = "100%", UseMnemonic = false, AutoSize = false, Size = Z(42, 24), Location = P(352, 4), TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI Semibold", 8.4f) };
            _titleLabels.Add(_qLblTrafficVal);
            _toolTip.SetToolTip(_qSlCrowd, "Ambient pedestrian & scenario density (0%-150%, synced live with settings.ini & F10).");
            _toolTip.SetToolTip(_qSlTraffic, "Road & parked vehicle density (0%-150%, synced live with settings.ini & F10).");
            popBox.Controls.AddRange(new Control[] { lblCrowdQuick, _qSlCrowd, _qLblCrowdVal, lblTrafficQuick, _qSlTraffic, _qLblTrafficVal });

            Label d3, d5, dPop;
            _bentoGrid.Controls.Add(MakeBentoTile("monitor", "Resolution, Console & Ray Reconstruction", GetRtSummaryDesc(), resConsoleBox, out _lblResRtDesc), 0, 0);
            _bentoGrid.Controls.Add(MakeBentoTile("fps", "Frame Rate Cap & GPU Mode", GetGpuModeSummaryDesc(), fpsGpuBox, out _lblGpuTileDesc), 1, 0);
            _bentoGrid.Controls.Add(MakeBentoTile("chip", "Upscaler & Render Scale", "0.50 Performance \u00B7 0.58 Balanced \u00B7 0.667 Quality", upBox, out d3), 0, 1);
            _bentoGrid.Controls.Add(MakeBentoTile("frames", "Frame Generation", GetFgSummaryDesc(), fgBox, out _lblFgTileDesc), 1, 1);
            _bentoGrid.Controls.Add(MakeBentoTile("texture", "Texture & Game Filter", "Texture mip level \u00B7 Built-in cinematic filter (< 0.2 ms, HUD-safe)", texFilterBox, out d5), 0, 2);
            _bentoGrid.Controls.Add(MakeBentoTile("crowd", "Crowd & Traffic", "Live NPC & vehicle spawn scale (0%-150%, saves VRAM/CPU)", popBox, out dPop), 1, 2);

            // Event wiring
            _qFpsBoost.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.FpsBoost = _qFpsBoost.Checked;
                _loadingUi = true;
                if (_tgFpsBoost != null) _tgFpsBoost.Checked = _cfg.FpsBoost;
                _loadingUi = false;
                SaveConfigSilent();
            };
            _qViceCityPack.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.ViceCityPack = _qViceCityPack.Checked;
                SyncOwnedContentControls();
                SaveConfigSilent();
            };
            _qUltimateEd.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.UltimateEdition = _qUltimateEd.Checked;
                SyncOwnedContentControls();
                SaveConfigSilent();
            };
            _qRes.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyResolutionSelection(_qRes.SelectedValue); };
            _qFps.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                if (_qFps.SelectedIndex == 4)
                {
                    string cur = (_cfg.FpsCap != "30" && _cfg.FpsCap != "40" && _cfg.FpsCap != "60" && !string.Equals(_cfg.FpsCap, "Uncap", StringComparison.OrdinalIgnoreCase)) ? _cfg.FpsCap : "48";
                    string input = PromptCustomText("Custom Frame Rate Cap", "Enter target FPS (15–239, e.g. 36, 45, 48, 72, 90, 120, 144):", cur);
                    if (string.IsNullOrWhiteSpace(input)) { SyncFpsCapControl(); return; }
                    int parsed;
                    if (!int.TryParse(input.Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out parsed) || parsed < 15 || parsed > 239)
                    {
                        MessageBox.Show("Please enter a whole number between 15 and 239 (or use Uncap).", "AMER — Frame Rate Cap", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                        SyncFpsCapControl();
                        return;
                    }
                    _cfg.FpsCap = parsed.ToString(CultureInfo.InvariantCulture);
                    SyncFpsCapControl();
                    SaveConfigSilent();
                    return;
                }
                _cfg.FpsCap = _qFps.SelectedValue;
                SyncFpsCapControl();
                SaveConfigSilent();
            };
            _qConsole.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.Console = string.Equals(_qConsole.SelectedValue, "Series X", StringComparison.OrdinalIgnoreCase) ? "series-x" : "series-s";
                _loadingUi = true;
                if (_segConsole != null) _segConsole.SelectedValue = _cfg.Console;
                _loadingUi = false;
                RefreshGpuTileDesc();
                RefreshPresetButtons();
                SaveConfigSilent();
                RefreshReadiness();
            };
            _qUpscaler.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.Upscaler = _qUpscaler.SelectedValue;
                _loadingUi = true;
                _segUpscaler.SelectedValue = _cfg.Upscaler;
                SyncRrControls();
                _loadingUi = false;
                RefreshGpuTileDesc();
                SaveConfigSilent();
                RefreshReadiness();
            };
            _qScale.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.UpscalerScale = _qScale.SelectedValue; _ddScale.SelectedValue = _cfg.UpscalerScale; RefreshGpuTileDesc(); SaveConfigSilent(); } };
            _qFg.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.FrameGen = _qFg.SelectedValue;
                NormalizeFgBackend();
                RefreshFgBackendItems();
                _loadingUi = true;
                _ddFgGen.SelectedValue = _cfg.FrameGen;
                _ddFgBackend.SelectedValue = _cfg.FrameGenerator;
                _qFgBackend.SelectedValue = _cfg.FrameGenerator;
                _loadingUi = false;
                SaveConfigSilent();
                RefreshReadiness();
                if (IsMultiFg(_cfg.FrameGen)) NotifyMissingFgDlls();
            };
            _qFgBackend.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                bool selDlss = string.Equals(_qFgBackend.SelectedValue, "dlss", StringComparison.OrdinalIgnoreCase);
                if (selDlss && IsMultiFg(_cfg.FrameGen))
                    _cfg.FrameGenerator = "dlss-mfg";
                else
                    _cfg.FrameGenerator = _qFgBackend.SelectedValue;
                _loadingUi = true;
                _qFgBackend.SelectedValue = _cfg.FrameGenerator;
                _ddFgBackend.SelectedValue = _cfg.FrameGenerator;
                _loadingUi = false;
                SaveConfigSilent();
                RefreshReadiness();
                NotifyMissingFgDlls();
            };
            _qTex.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), "texture_detail", _qTex.SelectedValue);
                LoadIniRows();
            };
            _qFilter.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                string v = _qFilter.SelectedValue;
                string iniVal = (string.IsNullOrEmpty(v) || v.Equals("Off", StringComparison.OrdinalIgnoreCase)) ? "default" : v;
                _qFilterStrength.Enabled = (iniVal != "default");
                GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), "color_filter", iniVal);
                LoadIniRows();
            };
            _qFilterStrength.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                string v = _qFilterStrength.SelectedValue;
                string iniVal = (string.IsNullOrEmpty(v) || v == "100%") ? "default" : v;
                GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), "color_filter_strength", iniVal);
                LoadIniRows();
            };
            _qOpt4Gb.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyVramToggle("4 GB", _qOpt4Gb.Checked); };
            _qOpt6Gb.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyVramToggle("6 GB", _qOpt6Gb.Checked); };
            _qOpt8Gb.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyVramToggle("8 GB", _qOpt8Gb.Checked); };
            _qRt.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyRayTracingToggle(_qRt.Checked); };
            _qRr.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyDlssRrToggle(_qRr.Checked); };
            _qRrPreset.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyDlssRrPreset(_qRrPreset.SelectedValue); };
            _qSlCrowd.ValueChanged += (s, e) => { if (!_loadingUi) ApplyQuickDensity("crowd_density", _qSlCrowd.Value); };
            _qSlTraffic.ValueChanged += (s, e) => { if (!_loadingUi) ApplyQuickDensity("traffic_density", _qSlTraffic.Value); };

            // Dock order (bottom-up for DockStyle.Top stacking): Grid Fill -> Spacer -> Strip2 -> Spacer -> Strip1 -> Spacer -> Hero
            _pagePlay.Controls.Add(_bentoGrid);
            _pagePlay.Controls.Add(MakeSpacer(S(6)));
            _pagePlay.Controls.Add(_cardPresetVram);
            _pagePlay.Controls.Add(MakeSpacer(S(8)));
            _pagePlay.Controls.Add(_cardQuickToggles);
            _pagePlay.Controls.Add(MakeSpacer(S(8)));
            _pagePlay.Controls.Add(_cardHero);
        }

        // ====================================================================
        // Page 2: PC SETUP (Dedicated System Readiness, Runtimes & Maintenance)
        // ====================================================================
        private void BuildSetupPage()
        {
            _pageSetup = new Panel { Dock = DockStyle.Fill, Visible = false };

            CardPanel topCard = MakeCard(true, S(84));
            topCard.Dock = DockStyle.Top;
            Label lblTitle = new Label { Text = "PC Setup & Readiness", UseMnemonic = false, Location = P(20, 14), AutoSize = true, Font = new Font("Segoe UI", 12.0f, FontStyle.Bold) };
            _titleLabels.Add(lblTitle);
            _lblSetupSummary = new Label { Text = "Checking system configuration...", Location = P(20, 42), Size = Z(520, 22), AutoEllipsis = true, Font = new Font("Segoe UI", 8.6f) };
            _mutedLabels.Add(_lblSetupSummary);
            _btnFixAllSetup = new AccentButton("Fix Recommended", true) { Location = P(510, 24), Size = Z(168, 34) };
            _btnFixAllSetup.Click += (s, e) => FixAllRecommendedSetup();
            topCard.Controls.AddRange(new Control[] { lblTitle, _lblSetupSummary, _btnFixAllSetup });
            topCard.Resize += (s, e) =>
            {
                _btnFixAllSetup.Left = Math.Max(S(360), topCard.ClientSize.Width - _btnFixAllSetup.Width - S(18));
                _lblSetupSummary.Width = Math.Max(S(240), _btnFixAllSetup.Left - S(32));
            };

            CardPanel listCard = MakeCard(false, S(380));
            listCard.Dock = DockStyle.Fill;
            listCard.Padding = new Padding(S(4));
            FlowLayoutPanel flp = MakeRowsHost(listCard);

            Panel folderBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblGameDirVal = new Label { Text = _gameDir, Location = P(0, 6), Size = Z(194, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblGameDirVal);
            AccentButton bBrowse = new AccentButton("Browse...") { Location = P(202, 0), Size = Z(88, 30) };
            bBrowse.Click += (s, e) => BrowseGameFolder();
            folderBox.Controls.AddRange(new Control[] { _lblGameDirVal, bBrowse });

            Panel rtBox = new Panel { Size = Z(548, 30), BackColor = Color.Transparent };
            _lblUpscalerRuntimeState = new Label { Text = "", Location = P(0, 6), Size = Z(222, 18), TextAlign = ContentAlignment.MiddleRight, AutoEllipsis = true, Font = new Font("Segoe UI", 8.0f) };
            _mutedLabels.Add(_lblUpscalerRuntimeState);
            _btnDlDlss = new AccentButton("Download DLSS") { Location = P(228, 0), Size = Z(104, 30) };
            _btnDlFsr = new AccentButton("Download FSR") { Location = P(338, 0), Size = Z(98, 30) };
            _btnDlXess = new AccentButton("Download XeSS") { Location = P(442, 0), Size = Z(106, 30) };
            _btnDlDlss.Click += (s, e) => PromptAndDownloadDlss();
            _btnDlFsr.Click += (s, e) => StartRuntimeDownload(false, false, true, false);
            _btnDlXess.Click += (s, e) => StartRuntimeDownload(false, false, false, true);
            rtBox.Controls.AddRange(new Control[] { _lblUpscalerRuntimeState, _btnDlDlss, _btnDlFsr, _btnDlXess });

            Panel mfgBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblMfgVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblMfgVal);
            _btnDlMfg = new AccentButton("Download MFG") { Location = P(142, 0), Size = Z(148, 30) };
            _btnDlMfg.Click += (s, e) => StartRuntimeDownload(!HasDlssCore(), !HasDlssFg() || !HasStreamline(), false, false, true);
            mfgBox.Controls.AddRange(new Control[] { _lblMfgVal, _btnDlMfg });

            Panel gpuBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblGpuPrefVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblGpuPrefVal);
            AccentButton bGpuPref = new AccentButton("Set High-Perf GPU") { Location = P(142, 0), Size = Z(148, 30) };
            bGpuPref.Click += (s, e) => ApplyWindowsHighPerfGpuPref();
            gpuBox.Controls.AddRange(new Control[] { _lblGpuPrefVal, bGpuPref });

            Panel nvHeapBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblNvHeapVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblNvHeapVal);
            _btnNvHeap = new AccentButton("Set Shader Heap") { Location = P(142, 0), Size = Z(148, 30) };
            _btnNvHeap.Click += (s, e) => ApplyNvShaderHeap();
            nvHeapBox.Controls.AddRange(new Control[] { _lblNvHeapVal, _btnNvHeap });

            Panel pagefileBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblPagefileVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblPagefileVal);
            _btnPagefile = new AccentButton("Fix Pagefile") { Location = P(142, 0), Size = Z(148, 30) };
            _btnPagefile.Click += (s, e) => ApplyPagefileFix();
            pagefileBox.Controls.AddRange(new Control[] { _lblPagefileVal, _btnPagefile });

            Panel diskBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblDiskVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(194, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblDiskVal);
            AccentButton bOpenRoot = new AccentButton("Open Folder") { Location = P(202, 0), Size = Z(88, 30) };
            bOpenRoot.Click += (s, e) => { try { Process.Start("explorer.exe", _larpRoot); } catch { } };
            diskBox.Controls.AddRange(new Control[] { _lblDiskVal, bOpenRoot });

            Panel savesBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblSavesVal = new Label { Text = "", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblSavesVal);
            AccentButton bImportSaves = new AccentButton("Import Saves...") { Location = P(142, 0), Size = Z(148, 30) };
            bImportSaves.Click += (s, e) => ImportSavesFromFolder();
            savesBox.Controls.AddRange(new Control[] { _lblSavesVal, bImportSaves });

            Panel cacheBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblCacheVal = new Label { Text = "", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblCacheVal);
            AccentButton bClearCache = new AccentButton("Clear Shader Cache") { Location = P(142, 0), Size = Z(148, 30) };
            bClearCache.Click += (s, e) => { ClearCompiledShaderCache(); RefreshReadiness(); };
            cacheBox.Controls.AddRange(new Control[] { _lblCacheVal, bClearCache });

            Panel updateBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblAdvUpdateVal = new Label { Text = _pendingUpdate != null ? ("New: " + _pendingUpdate.TagName) : ("v" + AppVersion), Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            _mutedLabels.Add(_lblAdvUpdateVal);
            _btnAdvCheckUpdate = new AccentButton(_pendingUpdate != null ? "Update Now" : "Check Update") { Location = P(142, 0), Size = Z(148, 30) };
            _btnAdvCheckUpdate.Click += (s, e) => OnCheckUpdateClicked();
            updateBox.Controls.AddRange(new Control[] { _lblAdvUpdateVal, _btnAdvCheckUpdate });

            AddRow(flp, "Game Directory", "Folder containing game_scarlett_master.exe.", folderBox);
            AddRow(flp, "Upscaler DLLs", "SHA-256 verified DLSS, FSR & XeSS DLLs in bin\\.", rtBox);
            if (_gpu.IsNvidia && NeedsExternalMfg()) AddRow(flp, "MFG Unlocker (RTX 30/20)", "SHA-256 verified Universal MFG Unlocker (bin\\mfg\\winmm.dll).", mfgBox);
            AddRow(flp, "Windows GPU Preference", "Force discrete GPU (High Performance) for AMER.", gpuBox);
            if (_gpu.IsNvidia) AddRow(flp, "NVIDIA Shader Heap", "Raise driver shader heap (1024+ MiB) to prevent 0x887A0005 crashes.", nvHeapBox);
            AddRow(flp, "Windows Pagefile", "Virtual memory commit limit (>= 28 GB total recommended on <= 16 GB RAM).", pagefileBox);
            AddRow(flp, "Drive Space (Cache)", "Free space on AMER's drive for rolling streaming cache (>= 10 GB recommended).", diskBox);
            AddRow(flp, "Import Saves", "Copy saves from another install folder (auto-backups current saves).", savesBox);
            AddRow(flp, "Shader Cache", "Delete old compiled shaders & driver PSO blobs (keeps saves & settings).", cacheBox);
            AddRow(flp, "AMER Updates", "Check GitHub releases for new AMER builds (preserves saves & settings).", updateBox);

            _pageSetup.Controls.Add(listCard);
            _pageSetup.Controls.Add(MakeSpacer(S(14)));
            _pageSetup.Controls.Add(topCard);
        }

        // ====================================================================
        // Page 3: SETTINGS (4 Focused Tabs + Instant Auto-Save)
        // ====================================================================
        private void BuildSettingsPage()
        {
            _pageSettings = new Panel { Dock = DockStyle.Fill, Visible = false };

            Panel subBar = new Panel { Dock = DockStyle.Top, Height = S(42) };
            _subBtnUp = new AccentButton("Display & Upscaling") { Location = P(0, 4), Size = Z(144, 32) };
            _subBtnGfx = new AccentButton("Graphics") { Location = P(150, 4), Size = Z(90, 32) };
            _subBtnCtrl = new AccentButton("Controls") { Location = P(246, 4), Size = Z(88, 32) };
            _subBtnAdv = new AccentButton("Engine INI") { Location = P(340, 4), Size = Z(96, 32) };
            _subBtnMods = new AccentButton("Mods") { Location = P(442, 4), Size = Z(80, 32) };

            _lblAutoSaved = new Label { Text = "\u25CF  Auto-saved", Tag = "status_ok", Location = P(560, 11), Size = Z(110, 20), TextAlign = ContentAlignment.MiddleRight, Font = new Font("Segoe UI", 8.2f) };
            subBar.Resize += (s, e) => { _lblAutoSaved.Left = Math.Max(S(530), subBar.ClientSize.Width - _lblAutoSaved.Width); };

            _subBtnUp.Click += (s, e) => SwitchSettingsSub("up");
            _subBtnGfx.Click += (s, e) => { LoadIniRows(); SwitchSettingsSub("gfx"); };
            _subBtnCtrl.Click += (s, e) => SwitchSettingsSub("ctrl");
            _subBtnAdv.Click += (s, e) => { EnsureAdvancedBuilt(); LoadIniRows(); SwitchSettingsSub("adv"); };
            _subBtnMods.Click += (s, e) => { RefreshModsList(); SwitchSettingsSub("mods"); };

            subBar.Controls.AddRange(new Control[] { _subBtnUp, _subBtnGfx, _subBtnCtrl, _subBtnAdv, _subBtnMods, _lblAutoSaved });

            Panel host = new Panel { Dock = DockStyle.Fill, Padding = new Padding(0, S(8), 0, 0) };
            BuildSubUpscaling();
            BuildSubGraphics();
            BuildSubControls();
            BuildSubAdvanced();
            BuildSubMods();

            host.Controls.AddRange(new Control[] { _subUp, _subGfx, _subCtrl, _subAdv, _subMods });
            _pageSettings.Controls.Add(host);
            _pageSettings.Controls.Add(subBar);
        }

        private void BuildSubGraphics()
        {
            _subGfx = new Panel { Dock = DockStyle.Fill, Visible = false };

            // Top Preset Bar: Stock Default, PS5 Pro (12 GB+ Series X), High-End PC (16 GB+ Series X)
            Panel presetBar = new Panel { Dock = DockStyle.Top, Height = S(44) };
            Label lblPre = new Label { Text = "Graphics Preset:", Location = P(2, 11), Size = Z(108, 22), Font = new Font("Segoe UI Semibold", 8.8f) };
            _btnPreStock = new AccentButton("Stock Default") { Location = P(114, 5), Size = Z(114, 30) };
            _btnPrePs5Pro = new AccentButton("PS5 Pro (12 GB+)") { Location = P(236, 5), Size = Z(134, 30) };
            _btnPreHighEnd = new AccentButton("High-End PC (16 GB+)") { Location = P(378, 5), Size = Z(156, 30) };
            _btnPreStock.Click += (s, e) => ApplyGraphicsPreset("stock");
            _btnPrePs5Pro.Click += (s, e) => ApplyGraphicsPreset("ps5pro");
            _btnPreHighEnd.Click += (s, e) => ApplyGraphicsPreset("highend");
            presetBar.Controls.AddRange(new Control[] { lblPre, _btnPreStock, _btnPrePs5Pro, _btnPreHighEnd });

            CardPanel card = MakeCard(false, S(440));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            _gfxListHost = MakeRowsHost(card);
            foreach (SettingDef def in SettingsCatalog.MainGraphicsDefs)
            {
                SettingRowPanel row = CreateAutoSaveIniRow(def);
                _iniRows.Add(row);
                _gfxListHost.Controls.Add(row);
            }
            _subGfx.Controls.Add(card);
            _subGfx.Controls.Add(presetBar);
        }

        private void ApplyGraphicsPreset(string preset)
        {
            if ((preset == "ps5pro" || preset == "highend") && (_gpu.IsLowVram || _gpu.Is8GbVram))
            {
                string need = preset == "ps5pro" ? "12 GB+" : "16 GB+";
                DialogResult dr = MessageBox.Show(
                    string.Format("This preset targets Series X with {0} VRAM (detected: {1} {2:F1} GB).\nApply anyway?", need, _gpu.Name, _gpu.VramGB),
                    "AMER — Graphics Preset", MessageBoxButtons.YesNo, MessageBoxIcon.Warning);
                if (dr != DialogResult.Yes) return;
            }
            var updates = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            if (preset == "stock")
            {
                if (EffectiveVramMode() == "4 GB")
                {
                    DialogResult dr = MessageBox.Show(
                        string.Format("Stock Default restores Full textures and stock shadows, which can exceed 4 GB VRAM ({0} {1:F1} GB) and cause severe paging or crashes.\nApply anyway?", _gpu.Name, _gpu.VramGB),
                        "AMER — Graphics Preset", MessageBoxButtons.YesNo, MessageBoxIcon.Warning);
                    if (dr != DialogResult.Yes) return;
                }
                foreach (SettingDef d in SettingsCatalog.MainGraphicsDefs)
                    updates[d.Key] = "default";
                updates["bvh_quality"] = "default";
                updates["rt_lod_light_shadows"] = "default";
                updates["hair_gpu_memory_budget"] = "default";
                updates["people_texture_limit"] = "default";
                updates["people_props_texture_limit"] = "default";
                updates["vehicle_texture_limit"] = "default";
                updates["weapon_texture_limit"] = "default";
                updates["vehicle_hd_count"] = "default";
                GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), updates);
                LoadIniRows();
                RefreshPresetButtons();
                return;
            }
            bool ultra = (preset == "highend");
            string q = ultra ? "ultra" : "high";
            updates["texture_detail"] = "full";
            updates["directional_shadow_quality"] = q;
            updates["shadow_soft_shadows"] = q;
            updates["local_shadow_quality"] = q;
            updates["global_illumination_quality"] = q;
            updates["reflection_quality"] = q;
            updates["volumetrics_quality"] = q;
            updates["water_quality"] = q;
            updates["particle_quality"] = q;
            updates["object_detail_distance"] = ultra ? "1.5" : "1.0";
            updates["grass_lod"] = ultra ? "1.5" : "1.0";
            updates["crowd_density"] = ultra ? "125%" : "100%";
            updates["traffic_density"] = ultra ? "125%" : "100%";
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), updates);

            _loadingUi = true;
            try
            {
                _cfg.Console = "series-x";
                _cfg.VramMode = "Off";
                _cfg.Optimize6GbVram = false;
                _cfg.UpscalerScale = ultra ? "0.77" : "0.667";
                _cfg.StreamBudget = "Auto";
                PopulateControls();
            }
            finally { _loadingUi = false; }
            SaveConfigSilent();
            LoadIniRows();
            RefreshPresetButtons();
            RefreshReadiness();
        }

        private string DetectActiveGraphicsPreset(Dictionary<string, string> map)
        {
            string ds = map.ContainsKey("directional_shadow_quality") ? map["directional_shadow_quality"] : "";
            string gi = map.ContainsKey("global_illumination_quality") ? map["global_illumination_quality"] : "";
            string refQ = map.ContainsKey("reflection_quality") ? map["reflection_quality"] : "";
            string vol = map.ContainsKey("volumetrics_quality") ? map["volumetrics_quality"] : "";
            string obj = map.ContainsKey("object_detail_distance") ? map["object_detail_distance"] : "";
            bool isSeriesX = string.Equals(_cfg.Console, "series-x", StringComparison.OrdinalIgnoreCase);

            if (isSeriesX && string.Equals(ds, "ultra", StringComparison.OrdinalIgnoreCase)
                && string.Equals(gi, "ultra", StringComparison.OrdinalIgnoreCase)
                && string.Equals(refQ, "ultra", StringComparison.OrdinalIgnoreCase)
                && string.Equals(obj, "1.5", StringComparison.OrdinalIgnoreCase))
                return "highend";
            if (isSeriesX && string.Equals(ds, "high", StringComparison.OrdinalIgnoreCase)
                && string.Equals(gi, "high", StringComparison.OrdinalIgnoreCase)
                && string.Equals(refQ, "high", StringComparison.OrdinalIgnoreCase)
                && string.Equals(vol, "high", StringComparison.OrdinalIgnoreCase))
                return "ps5pro";

            bool anyCoreOverride = false;
            foreach (string k in new[] { "directional_shadow_quality", "shadow_soft_shadows", "local_shadow_quality", "global_illumination_quality", "reflection_quality", "volumetrics_quality", "water_quality", "particle_quality", "object_detail_distance", "grass_lod" })
            {
                string v;
                if (map.TryGetValue(k, out v) && !string.IsNullOrEmpty(v) && !string.Equals(v, "default", StringComparison.OrdinalIgnoreCase))
                {
                    anyCoreOverride = true;
                    break;
                }
            }
            return anyCoreOverride ? "custom" : "stock";
        }

        private void RefreshPresetButtons(Dictionary<string, string> mapOpt = null)
        {
            Dictionary<string, string> map = mapOpt ?? GameSettingsIni.Load(GameSettingsIni.GetPath(_larpRoot));
            string active = DetectActiveGraphicsPreset(map);
            if (_qBtnPresetStock != null) { _qBtnPresetStock.Primary = (active == "stock"); _qBtnPresetStock.Invalidate(); }
            if (_qBtnPresetPs5Pro != null) { _qBtnPresetPs5Pro.Primary = (active == "ps5pro"); _qBtnPresetPs5Pro.Invalidate(); }
            if (_qBtnPresetHighEnd != null) { _qBtnPresetHighEnd.Primary = (active == "highend"); _qBtnPresetHighEnd.Invalidate(); }
            if (_btnPreStock != null) { _btnPreStock.Primary = (active == "stock"); _btnPreStock.Invalidate(); }
            if (_btnPrePs5Pro != null) { _btnPrePs5Pro.Primary = (active == "ps5pro"); _btnPrePs5Pro.Invalidate(); }
            if (_btnPreHighEnd != null) { _btnPreHighEnd.Primary = (active == "highend"); _btnPreHighEnd.Invalidate(); }
        }

        private static int DensityIndexFromIni(string v)
        {
            if (string.IsNullOrEmpty(v) || v.Equals("default", StringComparison.OrdinalIgnoreCase)) return 8;
            int found = Array.FindIndex(DensitySteps, x => string.Equals(x, v.Trim(), StringComparison.OrdinalIgnoreCase));
            return found >= 0 ? found : 8;
        }

        private void ApplyQuickDensity(string key, int idx)
        {
            int clamped = Math.Max(0, Math.Min(DensitySteps.Length - 1, idx));
            string picked = DensitySteps[clamped];
            string iniVal = (picked == "100%") ? "default" : picked;
            if (key == "crowd_density" && _qLblCrowdVal != null) _qLblCrowdVal.Text = picked;
            if (key == "traffic_density" && _qLblTrafficVal != null) _qLblTrafficVal.Text = picked;
            GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), key, iniVal);
            _loadingUi = true;
            try
            {
                foreach (SettingRowPanel row in _iniRows)
                {
                    if (string.Equals(row.SettingKey, key, StringComparison.OrdinalIgnoreCase))
                        row.SetValue(iniVal);
                }
            }
            finally { _loadingUi = false; }
            RefreshPresetButtons();
        }

        private void BuildSubUpscaling()
        {
            _subUp = new Panel { Dock = DockStyle.Fill };
            CardPanel card = MakeCard(false, S(440));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            FlowLayoutPanel flp = MakeRowsHost(card);

            _ddGpuMode = new ModernDropdown(new[] { "Auto", "Standard (RTX / RX 6000+)", "No-RT (GTX 16xx)", "Legacy (GTX 10xx)" }, _dpi, 224);
            _segUpscaler = new SegmentedControl(new[] { "dlss", "fsr", "xess", "dittosr", "off" }, _dpi);
            _ddScale = new ModernDropdown(new[] { "0.333", "0.50", "0.5333", "0.58", "0.667", "0.77", "1.00" }, _dpi, 155, true);
            _ddDlssPreset = new ModernDropdown(new[] { "M", "K", "L", "J", "E", "Default" }, _dpi, 140);
            _tgDlssRr = new ToggleSwitch(_dpi);
            _ddRrPreset = new ModernDropdown(new[] { "F", "E", "D" }, _dpi, 110);
            _ddFgGen = new ModernDropdown(new[] { "off", "2x", "3x", "4x", "5x", "6x" }, _dpi, 140);
            _ddFgBackend = new ModernDropdown(new[] { "Auto", "dlss", "dlss-mfg", "mvfg", "fsr", "xess", "ditto" }, _dpi, 155);
            _segReflex = new SegmentedControl(new[] { "Auto", "off", "on", "boost" }, _dpi);
            _ddSharpening = new ModernDropdown(new[] { "off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1.0" }, _dpi, 140);

            _segConsole = new SegmentedControl(new[] { "series-s", "series-x" }, _dpi);
            _segDisplayMode = new SegmentedControl(new[] { "borderless", "fullscreen", "windowed" }, _dpi);
            _ddRes = new ModernDropdown(BuildResolutionList(), _dpi, 224);
            _segForceAf = new SegmentedControl(new[] { "16", "8", "4", "0" }, _dpi);
            _segAfterLaunch = new SegmentedControl(new[] { "minimize", "close", "keep" }, _dpi);
            _ddStreamBudget = new ModernDropdown(new[] { "Auto", "2048", "2560", "3072", "3584", "4096" }, _dpi, 140, true);
            _tgOpt4Gb = new ToggleSwitch(_dpi);
            _tgOpt6Gb = new ToggleSwitch(_dpi);
            _tgOpt8Gb = new ToggleSwitch(_dpi);
            _tgFpsBoost = new ToggleSwitch(_dpi);
            _tgRt = new ToggleSwitch(_dpi);
            _tgSkipIntro = new ToggleSwitch(_dpi);
            _tgHdr = new ToggleSwitch(_dpi);
            _tgForce60 = new ToggleSwitch(_dpi);
            _tgNoTearing = new ToggleSwitch(_dpi);
            _tgTrainer = new ToggleSwitch(_dpi);
            _tgStrictAlias = new ToggleSwitch(_dpi);
            _tgUltimateEd = new ToggleSwitch(_dpi);
            _tgViceCityPack = new ToggleSwitch(_dpi);
            _btnExportAmericasM = new AccentButton("Export AmericasM") { Size = Z(160, 30) };

            AddRow(flp, "GPU Mode", "Auto picks Standard (RTX/RX 6000+), No-RT (GTX 16xx), or Legacy (GTX 10xx + meshemu).", _ddGpuMode);
            AddRow(flp, "Ray Tracing", "ON: full DXR 1.1 ray tracing. OFF: No-RT mode (higher FPS, lighter lighting/reflection fidelity).", _tgRt);
            AddRow(flp, "Upscaler", "NVIDIA DLSS, AMD FSR, Intel XeSS, DittoSR, or Off.", _segUpscaler);
            AddRow(flp, "Render Scale", "0.50 Performance, 0.58 Balanced, 0.667 Quality, 1.00 Native.", _ddScale);
            AddRow(flp, "DLSS Preset", _gpu.IsNvidia ? "DLSS model preset (M for RTX 40/50, E recommended on RTX 20/30)." : "NVIDIA RTX only (auto-guarded on AMD/Intel GPUs).", _ddDlssPreset);
            bool rrHwCapable = IsRtxHardwareCapable() && IsEffectiveRtOn();
            bool hasRrDll = HasDlssRrDll();
            bool rrCapable = rrHwCapable && hasRrDll;
            _tgDlssRr.Enabled = rrHwCapable;
            _ddRrPreset.Enabled = rrCapable;
            _ddDlssPreset.Enabled = IsRtxHardwareCapable();
            _segReflex.Enabled = _gpu.IsNvidia;
            AddRow(flp, "DLSS Ray Reconstruction (Opt-in)", rrCapable ? "Default OFF. Uses nvngx_dlssd.dll (NGX feature 13); uses extra VRAM on 6 GB GPUs, falls back to DLSS SR." : (rrHwCapable ? "Optional (~46 MiB nvngx_dlssd.dll missing). Toggle ON to download; auto-falls back to DLSS SR." : (_gpu.IsNvidia ? "Requires RT ON on RTX GPU (auto-falls back to DLSS SR)." : "NVIDIA RTX only (auto-guarded on AMD/Intel GPUs).")), _tgDlssRr);
            AddRow(flp, "DLSS RR Preset", "DLSS Ray Reconstruction render preset (D, E, or F; default F).", _ddRrPreset);
            AddRow(flp, "Frame Generation", "2x = standard FG, 3x-6x = Multi-Frame Gen (MVFG, DLSS MFG, or XeSS MFG Unlocker).", _ddFgGen);
            _upFgBackendRow = new SettingRowPanel("", "", "Frame Generator", "Auto: 2x=DLSS (RTX 40/50) or FSR (AMD/older), 3x-6x=MVFG (any GPU). Manual selection available.", _dpi) { Width = S(680), Pal = _pal };
            _upFgBackendRow.AttachControl(_ddFgBackend);
            flp.Controls.Add(_upFgBackendRow);
            AddRow(flp, "NVIDIA Reflex", _gpu.IsNvidia ? "Auto = ON with Frame Gen, OFF in Native (avoids frametime jitter)." : "NVIDIA only (auto-disabled on AMD/Intel GPUs).", _segReflex);
            AddRow(flp, "Sharpening", "Post-upscale sharpening strength.", _ddSharpening);

            AddRow(flp, "4 GB VRAM Optimization", "ON: Series S + Stream Budget Auto (2880 MiB engine tier) + scale <=0.50 + texture 2 levels down + 50% crowd/traffic + half-res UI.", _tgOpt4Gb);
            AddRow(flp, "6 GB VRAM Optimization", "ON: Series S + Stream Budget Auto + scale <=0.50 + half-res UI + tuned lighting, volumetric & foliage boost (turns 4/8 GB OFF).", _tgOpt6Gb);
            AddRow(flp, "8 GB VRAM Optimization", "ON: Series S + Quality 0.667 + native 8 GB headroom & mip cache (zero 6 GB tuners; full UI & BVH; turns 4/6 GB OFF).", _tgOpt8Gb);
            AddRow(flp, "FPS Boost", "ON: Instant engine lighting, volumetric & foliage boost for all GPUs (already included in 4 GB & 6 GB modes) + adaptive crowd/LOD protection under heavy drops (default OFF).", _tgFpsBoost);
            AddRow(flp, "Console Profile", "Emulated console target (Series X default on >= 12 GB VRAM; Series S on 6-8 GB).", _segConsole);
            AddRow(flp, "Display Mode", "Borderless, fullscreen, or windowed.", _segDisplayMode);
            AddRow(flp, "Resolution", "Output resolution across 16:9, 16:10, 21:9, 32:9, or Custom WxH (synced with Play tab).", _ddRes);
            AddRow(flp, "Anisotropic Filtering", "Texture sharpness at oblique angles (0 = default).", _segForceAf);
            AddRow(flp, "HDR Output", "Enable HDR10 on HDR displays.", _tgHdr);
            AddRow(flp, "Temporary 60 Hz", "Switch high-Hz display to 60 Hz while playing, auto-restore on exit.", _tgForce60);
            AddRow(flp, "No Tearing (VSync)", "Disable DXGI tearing (LARP_NO_TEARING=1); eliminates mid-screen tear on 60 Hz.", _tgNoTearing);
            AddRow(flp, "Skip Intro Video", "Boot straight to the title screen.", _tgSkipIntro);
            AddRow(flp, "On Launch", "What AMER does after launching the game.", _segAfterLaunch);
            AddRow(flp, "In-Game Trainer", "Enable trainer menu in F10 overlay.", _tgTrainer);
            AddRow(flp, "Stream Budget (MB)", "Streaming memory limit (Auto adapts dynamically).", _ddStreamBudget);
            AddRow(flp, "Water Halo Alias Fix", "Strict tiled memory aliasing for beach/water artifacts (uses more VRAM).", _tgStrictAlias);
            AddRow(flp, "Ultimate Edition Upgrade", "Unlocks Ultimate Edition durable content via LARP_OWNED (9PN4LLBR8RCH).", _tgUltimateEd);
            AddRow(flp, "Vintage Vice City Pack", "Unlocks Vintage Vice City Pack durable content via LARP_OWNED (9PLVSSH8849X).", _tgViceCityPack);
            AddRow(flp, "AmericasM Multiplayer Config", "Writes americasm-hosts.toml next to AmerLauncher.exe so AmericasM uses your AMER settings.", _btnExportAmericasM);

            EventHandler sync = (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.Upscaler = _segUpscaler.SelectedValue;
                _cfg.UpscalerScale = _ddScale.SelectedValue;
                _cfg.DlssPreset = _ddDlssPreset.SelectedValue;
                _cfg.FrameGen = _ddFgGen.SelectedValue;
                bool selDlss = string.Equals(_ddFgBackend.SelectedValue, "dlss", StringComparison.OrdinalIgnoreCase);
                _cfg.FrameGenerator = (selDlss && IsMultiFg(_cfg.FrameGen)) ? "dlss-mfg" : _ddFgBackend.SelectedValue;
                RefreshFgBackendItems();

                _cfg.Console = _segConsole.SelectedValue;
                _cfg.DisplayMode = _segDisplayMode.SelectedValue;
                _cfg.ForceAf = _segForceAf.SelectedValue;
                _cfg.AfterLaunch = _segAfterLaunch.SelectedValue;
                _cfg.StreamBudget = _ddStreamBudget.SelectedValue;
                _cfg.SkipIntro = _tgSkipIntro.Checked;
                _cfg.HdrOutput = _tgHdr.Checked;
                _cfg.Force60Hz = _tgForce60.Checked;
                _cfg.NoTearing = _tgNoTearing.Checked;
                _cfg.Trainer = _tgTrainer.Checked;
                _cfg.StrictTiledAlias = _tgStrictAlias.Checked;
                _cfg.FpsBoost = _tgFpsBoost.Checked;
                _cfg.Reflex = _segReflex.SelectedValue;
                _cfg.Sharpening = _ddSharpening.SelectedValue;

                _loadingUi = true;
                _ddFgBackend.SelectedValue = _cfg.FrameGenerator;
                _qFgBackend.SelectedValue = _cfg.FrameGenerator;
                _qUpscaler.SelectedValue = _cfg.Upscaler;
                _qScale.SelectedValue = _cfg.UpscalerScale;
                _qFg.SelectedValue = _cfg.FrameGen;
                if (_qConsole != null) _qConsole.SelectedValue = string.Equals(_cfg.Console, "series-x", StringComparison.OrdinalIgnoreCase) ? "Series X" : "Series S";
                if (_tgModsTrainer != null) _tgModsTrainer.Checked = _cfg.Trainer;
                if (_qFpsBoost != null) _qFpsBoost.Checked = _cfg.FpsBoost;
                SyncRrControls();
                _loadingUi = false;
                RefreshGpuTileDesc();
                RefreshPresetButtons();

                SaveConfigSilent();
                RefreshReadiness();
                if (s == _ddFgBackend || (s == _ddFgGen && IsMultiFg(_cfg.FrameGen))) NotifyMissingFgDlls();
            };
            _ddGpuMode.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyGpuModeChange(_ddGpuMode.SelectedValue, true); };
            _segUpscaler.SelectedChanged += sync;
            _ddScale.SelectedChanged += sync;
            _ddDlssPreset.SelectedChanged += sync;
            _tgDlssRr.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyDlssRrToggle(_tgDlssRr.Checked); };
            _ddRrPreset.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyDlssRrPreset(_ddRrPreset.SelectedValue); };
            _ddFgGen.SelectedChanged += sync;
            _ddFgBackend.SelectedChanged += sync;
            _segReflex.SelectedChanged += sync;
            _ddSharpening.SelectedChanged += sync;
            _tgOpt4Gb.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyVramToggle("4 GB", _tgOpt4Gb.Checked); };
            _tgOpt6Gb.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyVramToggle("6 GB", _tgOpt6Gb.Checked); };
            _tgOpt8Gb.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyVramToggle("8 GB", _tgOpt8Gb.Checked); };
            _tgRt.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyRayTracingToggle(_tgRt.Checked); };
            _segConsole.SelectedChanged += sync;
            _segDisplayMode.SelectedChanged += sync;
            _ddRes.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyResolutionSelection(_ddRes.SelectedValue); };
            _segForceAf.SelectedChanged += sync;
            _segAfterLaunch.SelectedChanged += sync;
            _ddStreamBudget.SelectedChanged += sync;
            _tgSkipIntro.CheckedChanged += sync;
            _tgHdr.CheckedChanged += sync;
            _tgForce60.CheckedChanged += sync;
            _tgNoTearing.CheckedChanged += sync;
            _tgTrainer.CheckedChanged += sync;
            _tgStrictAlias.CheckedChanged += sync;
            _tgFpsBoost.CheckedChanged += sync;
            _tgUltimateEd.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.UltimateEdition = _tgUltimateEd.Checked;
                SyncOwnedContentControls();
                SaveConfigSilent();
            };
            _tgViceCityPack.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.ViceCityPack = _tgViceCityPack.Checked;
                SyncOwnedContentControls();
                SaveConfigSilent();
            };
            _btnExportAmericasM.Click += (s, e) => ExportAmericasMHostsToml();

            _subUp.Controls.Add(card);
        }

        private void BuildSubControls()
        {
            _subCtrl = new Panel { Dock = DockStyle.Fill, Visible = false };
            CardPanel card = MakeCard(false, S(340));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            FlowLayoutPanel flp = MakeRowsHost(card);

            _segPrompts = new SegmentedControl(new[] { "auto", "playstation", "xbox", "keys" }, _dpi);
            _tgDualSense = new ToggleSwitch(_dpi);
            AccentButton btnIni = new AccentButton("Edit controls.ini") { Size = Z(142, 30) };
            btnIni.Click += (s, e) => OpenControlsIni();

            AddRow(flp, "Button Prompts", "Controller or keyboard button icons shown in-game.", _segPrompts);
            AddRow(flp, "DualSense Triggers & Haptics", "PS5 DualSense adaptive triggers and vibration. While ON, SDL pads (Switch Pro, generic) are not read; Xbox and DualSense/DS4 still work.", _tgDualSense);
            AddRow(flp, "Keybindings & Sensitivity", "Open controls.ini to customize mouse & keyboard keys.", btnIni);

            _segPrompts.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.Prompts = _segPrompts.SelectedValue; SaveConfigSilent(); } };
            _tgDualSense.CheckedChanged += (s, e) => { if (!_loadingUi) { _cfg.DualSense = _tgDualSense.Checked; SaveConfigSilent(); } };

            _subCtrl.Controls.Add(card);
        }

        private void BuildSubAdvanced()
        {
            _subAdv = new Panel { Dock = DockStyle.Fill, Visible = false };

            Panel bar = new Panel { Dock = DockStyle.Top, Height = S(78) };
            _txtAdvSearch = new TextBox { Location = P(0, 4), Size = Z(310, 28), BorderStyle = BorderStyle.FixedSingle, Font = new Font("Segoe UI", 9f) };
            _txtAdvSearch.HandleCreated += (s, e) => NativeApi.SetCueBanner(_txtAdvSearch, "Search engine settings...");
            _txtAdvSearch.TextChanged += (s, e) => FilterAdvanced();

            AccentButton bReset = new AccentButton("Reset Graphics") { Location = P(320, 2), Size = Z(116, 32) };
            AccentButton bRestore = new AccentButton("Restore Backup") { Location = P(444, 2), Size = Z(120, 32) };
            bReset.Click += (s, e) => ResetAllIniDefaults();
            bRestore.Click += (s, e) => RestoreIniBackup();

            string[] cats = { "All", "Shadows", "Lighting", "World", "Textures", "Modified" };
            int cx = 0;
            foreach (string cat in cats)
            {
                string cap = cat;
                int bw = Math.Max(64, cat.Length * 7 + 22);
                AccentButton b = new AccentButton(cat) { Location = P(cx, 42), Size = Z(bw, 28), Primary = (cat == "All") };
                b.Click += (s, e) =>
                {
                    _advFilter = cap;
                    foreach (var kv in _advCatButtons) { kv.Value.Primary = (kv.Key == cap); kv.Value.Invalidate(); }
                    FilterAdvanced();
                };
                _advCatButtons[cat] = b;
                bar.Controls.Add(b);
                cx += bw + 6;
            }
            bar.Controls.AddRange(new Control[] { _txtAdvSearch, bReset, bRestore });

            CardPanel card = MakeCard(false, S(380));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            _advListHost = MakeRowsHost(card);

            _subAdv.Controls.Add(card);
            _subAdv.Controls.Add(bar);
        }

        private static readonly HashSet<string> BlockedProxyDllNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
        {
            "d3d12.dll", "d3d12core.dll", "dxgi.dll", "d3d11.dll", "d3d9.dll",
            "nvapi64.dll", "nvngx_dlss.dll", "nvngx_dlssg.dll", "nvngx_dlssd.dll",
            "sl.interposer.dll", "sl.common.dll", "sl.dlss_g.dll",
            "dinput8.dll", "xinput1_3.dll", "xinput1_4.dll", "version.dll", "winmm.dll", "dbghelp.dll", "bcrypt.dll"
        };

        private void BuildSubMods()
        {
            _subMods = new Panel { Dock = DockStyle.Fill, Visible = false };
            Panel bar = new Panel { Dock = DockStyle.Top, Height = S(44) };
            AccentButton bRefresh = new AccentButton("Refresh Mods") { Location = P(0, 5), Size = Z(104, 30) };
            AccentButton bAddMod = new AccentButton("Add Mod (.dll/.asi)") { Location = P(110, 5), Size = Z(140, 30) };
            AccentButton bOpen = new AccentButton("Open mods\\") { Location = P(256, 5), Size = Z(102, 30) };
            _btnInstallKerosene = new AccentButton("Install Kerosene", true) { Location = P(364, 5), Size = Z(136, 30) };
            _lblProxyScan = new Label { Location = P(508, 11), Size = Z(330, 22), Font = new Font("Segoe UI", 8.6f), Tag = "status_ok", Text = "Proxy DLL Guard: Clean" };
            bRefresh.Click += (s, e) => RefreshModsList();
            bAddMod.Click += (s, e) => AddModFileDialog();
            bOpen.Click += (s, e) => { string d = Path.Combine(_larpRoot, "mods"); try { Directory.CreateDirectory(d); } catch { } OpenFolder(d); };
            _btnInstallKerosene.Click += (s, e) => StartKeroseneInstall(false);
            _toolTip.SetToolTip(_btnInstallKerosene, "Download & install latest official ViceHook + Kerosene Mod Menu into mods\\ (SHA-256 verified, F4 menu hotkey).");
            bar.Controls.AddRange(new Control[] { bRefresh, bAddMod, bOpen, _btnInstallKerosene, _lblProxyScan });

            CardPanel cfgCard = MakeCard(false, S(186));
            cfgCard.Dock = DockStyle.Top;
            cfgCard.Padding = new Padding(S(4));
            FlowLayoutPanel cfgFlp = MakeRowsHost(cfgCard);

            _tgModsEnabled = new ToggleSwitch(_dpi);
            _ddModHostName = new ModernDropdown(new[] { "Default", "larp.exe", "GTA6.exe", "Custom..." }, _dpi, 170);
            _tgModsTrainer = new ToggleSwitch(_dpi);

            AddRow(cfgFlp, "Enable Mods Loader (AmericasM)", "Default mod loader state for AmericasM export. On the Play tab, use PLAY (clean) or PLAY + MODS.", _tgModsEnabled);
            AddRow(cfgFlp, "Host Process Name", "Sets LARP_HOST_NAME for external trainers/mods that detect host process name.", _ddModHostName);
            AddRow(cfgFlp, "In-Game Trainer", "Enable built-in trainer menu in F10 overlay (synced with Display & Upscaling).", _tgModsTrainer);

            _tgModsEnabled.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.ModsEnabled = _tgModsEnabled.Checked;
                SaveConfigSilent();
            };
            _ddModHostName.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                ApplyModHostNameSelection(_ddModHostName.SelectedValue);
            };
            _tgModsTrainer.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.Trainer = _tgModsTrainer.Checked;
                _loadingUi = true;
                try { if (_tgTrainer != null) _tgTrainer.Checked = _cfg.Trainer; }
                finally { _loadingUi = false; }
                SaveConfigSilent();
            };

            Panel spacer = new Panel { Dock = DockStyle.Top, Height = S(8) };

            CardPanel card = MakeCard(false, S(300));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            _modsListHost = MakeRowsHost(card);

            _subMods.Controls.Add(card);
            _subMods.Controls.Add(spacer);
            _subMods.Controls.Add(cfgCard);
            _subMods.Controls.Add(bar);
        }

        private void ApplyModHostNameSelection(string val)
        {
            if (string.Equals(val, "Default", StringComparison.OrdinalIgnoreCase))
            {
                _cfg.ModHostName = "";
            }
            else if (string.Equals(val, "Custom...", StringComparison.OrdinalIgnoreCase))
            {
                string initial = string.IsNullOrWhiteSpace(_cfg.ModHostName) ? "GTA6.exe" : _cfg.ModHostName;
                string input = PromptCustomText("Custom Host Process Name", "Enter LARP_HOST_NAME value (e.g. GTA6.exe, or leave blank for Default):", initial);
                if (input != null)
                {
                    _cfg.ModHostName = input.Trim();
                }
            }
            else if (!string.IsNullOrWhiteSpace(val))
            {
                _cfg.ModHostName = val.Trim();
            }

            _loadingUi = true;
            try
            {
                string display = string.IsNullOrWhiteSpace(_cfg.ModHostName) ? "Default" : _cfg.ModHostName;
                if (_ddModHostName != null) _ddModHostName.SelectedValue = display;
            }
            finally { _loadingUi = false; }
            SaveConfigSilent();
        }

        private void AddModFileDialog()
        {
            using (OpenFileDialog ofd = new OpenFileDialog())
            {
                ofd.Title = "Add Mod (.dll or .asi)";
                ofd.Filter = "Mods (*.dll;*.asi)|*.dll;*.asi|All files (*.*)|*.*";
                ofd.Multiselect = true;
                if (ofd.ShowDialog(this) != DialogResult.OK || ofd.FileNames == null || ofd.FileNames.Length == 0) return;

                string modsDir = Path.Combine(_larpRoot, "mods");
                try { Directory.CreateDirectory(modsDir); } catch { }

                int copied = 0;
                List<string> blocked = new List<string>();
                List<string> errors = new List<string>();
                foreach (string src in ofd.FileNames)
                {
                    string name = Path.GetFileName(src);
                    if (string.IsNullOrEmpty(name)) continue;
                    if (BlockedProxyDllNames.Contains(name))
                    {
                        blocked.Add(name);
                        continue;
                    }
                    try
                    {
                        File.Copy(src, Path.Combine(modsDir, name), true);
                        copied++;
                    }
                    catch (Exception ex)
                    {
                        errors.Add(name + ": " + ex.Message);
                    }
                }

                RefreshModsList();
                if (blocked.Count > 0 || errors.Count > 0)
                {
                    StringBuilder sb = new StringBuilder();
                    if (copied > 0) sb.AppendLine("Added " + copied + " mod file(s) to mods\\.");
                    if (blocked.Count > 0) sb.AppendLine("Blocked unsafe system proxy DLL(s): " + string.Join(", ", blocked.ToArray()));
                    if (errors.Count > 0) sb.AppendLine("Errors:\n" + string.Join("\n", errors.ToArray()));
                    MessageBox.Show(this, sb.ToString().Trim(), "AMER — Mods", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            }
        }

        private HashSet<string> GetDisabledModsSet()
        {
            var set = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            if (!string.IsNullOrEmpty(_cfg.DisabledMods))
            {
                foreach (string s in _cfg.DisabledMods.Split(new[] { ',', ';' }, StringSplitOptions.RemoveEmptyEntries))
                {
                    string t = s.Trim();
                    if (t.Length > 0) set.Add(t);
                }
            }
            return set;
        }

        private void SaveDisabledModsSet(HashSet<string> set)
        {
            _cfg.DisabledMods = string.Join(";", set.OrderBy(x => x, StringComparer.OrdinalIgnoreCase));
            SaveConfigSilent();
        }

        private void RefreshModsList()
        {
            if (_modsListHost == null) return;
            _modsListHost.SuspendLayout();
            _modsListHost.Controls.Clear();
            string modsDir = Path.Combine(_larpRoot, "mods");
            try { Directory.CreateDirectory(modsDir); } catch { }

            var disabled = GetDisabledModsSet();
            int proxyCount = 0;
            List<string> files = new List<string>();
            try
            {
                files = Directory.GetFiles(modsDir)
                    .Where(p => p.EndsWith(".dll", StringComparison.OrdinalIgnoreCase) || p.EndsWith(".asi", StringComparison.OrdinalIgnoreCase))
                    .OrderBy(p => Path.GetFileName(p), StringComparer.OrdinalIgnoreCase)
                    .ToList();
            }
            catch { }

            if (files.Count == 0)
            {
                Label empty = new Label
                {
                    Text = "No .dll or .asi mods found in mods\\. Drop safe mods (e.g. ViceHook.dll + *.asi) into mods\\ and click Refresh.",
                    Size = Z(640, 44),
                    Padding = new Padding(S(10), S(12), S(10), 0),
                    Font = new Font("Segoe UI", 9f),
                    Tag = "muted"
                };
                _modsListHost.Controls.Add(empty);
            }
            else
            {
                foreach (string fullPath in files)
                {
                    string file = Path.GetFileName(fullPath);
                    bool isProxy = BlockedProxyDllNames.Contains(file);
                    if (isProxy) proxyCount++;
                    string desc = isProxy
                        ? "BLOCKED BY PROXY PROTECTION: System/graphics proxy DLLs in mods\\ are blocked automatically to prevent crashes."
                        : (file.EndsWith(".asi", StringComparison.OrdinalIgnoreCase) ? "ASI plugin in mods\\ (non-destructive toggle via LARP_MODS_DISABLED)." : "Native DLL mod in mods\\ (non-destructive toggle via LARP_MODS_DISABLED).");
                    ToggleSwitch tg = new ToggleSwitch(_dpi)
                    {
                        Checked = !isProxy && !disabled.Contains(file),
                        Enabled = !isProxy
                    };
                    string capFile = file;
                    tg.CheckedChanged += (s, e) =>
                    {
                        if (_loadingUi) return;
                        var cur = GetDisabledModsSet();
                        if (tg.Checked) cur.Remove(capFile); else cur.Add(capFile);
                        SaveDisabledModsSet(cur);
                    };
                    AddRow(_modsListHost, file + (isProxy ? "  [BLOCKED PROXY]" : ""), desc, tg);
                }
            }

            if (proxyCount > 0)
            {
                _lblProxyScan.Text = string.Format("Proxy DLL Guard: {0} unsafe proxy DLL(s) blocked in mods\\", proxyCount);
                _lblProxyScan.Tag = "status_warn";
                _lblProxyScan.ForeColor = _pal.Warn;
            }
            else
            {
                _lblProxyScan.Text = string.Format("Proxy DLL Guard: Clean ({0} mod(s) scanned)", files.Count);
                _lblProxyScan.Tag = "status_ok";
                _lblProxyScan.ForeColor = _pal.Ok;
            }

            if (_btnInstallKerosene != null)
            {
                _btnInstallKerosene.Text = HasKeroseneInstalled() ? "Update Kerosene" : "Install Kerosene";
                _btnInstallKerosene.Invalidate();
            }

            _modsListHost.ResumeLayout(true);
            ResizeFlowChildren(_modsListHost);
            ApplyThemeRecursive(_modsListHost);
        }

        private bool HasKeroseneInstalled()
        {
            string modsDir = Path.Combine(_larpRoot, "mods");
            return File.Exists(Path.Combine(modsDir, "ViceHook.dll"))
                && File.Exists(Path.Combine(modsDir, "Kerosene.asi"));
        }

        private int CountActiveModsInFolder()
        {
            string modsDir = Path.Combine(_larpRoot, "mods");
            if (!Directory.Exists(modsDir)) return 0;
            var disabled = GetDisabledModsSet();
            int count = 0;
            try
            {
                foreach (string fullPath in Directory.GetFiles(modsDir))
                {
                    if (!fullPath.EndsWith(".dll", StringComparison.OrdinalIgnoreCase) &&
                        !fullPath.EndsWith(".asi", StringComparison.OrdinalIgnoreCase)) continue;
                    string file = Path.GetFileName(fullPath);
                    if (BlockedProxyDllNames.Contains(file)) continue;
                    if (disabled.Contains(file)) continue;
                    count++;
                }
            }
            catch { }
            return count;
        }

        private void OnPlayWithModsClicked()
        {
            if (_downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited)) return;

            if (CountActiveModsInFolder() > 0)
            {
                LaunchGame(false, true);
                return;
            }

            string modsDir = Path.Combine(_larpRoot, "mods");
            bool hasDisabledFiles = false;
            try
            {
                if (Directory.Exists(modsDir))
                {
                    hasDisabledFiles = Directory.GetFiles(modsDir).Any(p =>
                        (p.EndsWith(".dll", StringComparison.OrdinalIgnoreCase) || p.EndsWith(".asi", StringComparison.OrdinalIgnoreCase))
                        && !BlockedProxyDllNames.Contains(Path.GetFileName(p)));
                }
            }
            catch { }

            string msg = hasDisabledFiles
                ? "All mods in mods\\ are currently disabled in Settings \u2192 Mods.\n\n" +
                  "Auto-install / enable ViceHook + Kerosene Mod Menu (official GitHub, SHA-256 verified) and launch now?\n\n" +
                  "Yes = Install / Enable Kerosene & Play\nNo = Open Settings \u2192 Mods\nCancel = Back"
                : "No mods are installed in mods\\ yet.\n\n" +
                  "Auto-install ViceHook + Kerosene Mod Menu from official GitHub (SHA-256 verified, F4 menu hotkey) and launch with mods?\n\n" +
                  "Yes = Auto-Install Kerosene & Play\nNo = Open Settings \u2192 Mods\nCancel = Back";

            DialogResult dr = MessageBox.Show(this, msg, "AMER \u2014 Play + Mods", MessageBoxButtons.YesNoCancel, MessageBoxIcon.Question);
            if (dr == DialogResult.Yes)
            {
                if (HasKeroseneInstalled())
                {
                    var dis = GetDisabledModsSet();
                    dis.Remove("ViceHook.dll");
                    dis.Remove("Kerosene.asi");
                    SaveDisabledModsSet(dis);
                    RefreshModsList();
                    LaunchGame(false, true);
                }
                else
                {
                    StartKeroseneInstall(true);
                }
            }
            else if (dr == DialogResult.No)
            {
                SwitchPage("Settings");
                RefreshModsList();
                SwitchSettingsSub("mods");
            }
        }

        private void StartKeroseneInstall(bool launchAfter)
        {
            if (_downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited)) return;
            SetDownloadUiState(true, "Fetching latest Kerosene + ViceHook release...");
            Thread t = new Thread(() =>
            {
                string err = null;
                KeroseneModInstaller.InstallResult res = null;
                try
                {
                    Action<int, string> report = (pct, msg) =>
                    {
                        if (!IsHandleCreated || IsDisposed) return;
                        try
                        {
                            BeginInvoke(new Action(() =>
                            {
                                int clamped = Math.Max(0, Math.Min(100, pct));
                                _progPreload.Value = clamped;
                                _lblPreloadStat.Text = clamped + "%";
                                _lblHeroStatus.Text = msg;
                            }));
                        }
                        catch { }
                    };
                    res = KeroseneModInstaller.Install(_larpRoot, BlockedProxyDllNames, report);
                }
                catch (Exception ex) { err = ex.Message; }

                if (!IsHandleCreated || IsDisposed) return;
                try
                {
                    BeginInvoke(new Action(() =>
                    {
                        SetDownloadUiState(false, "");
                        if (err != null)
                        {
                            MessageBox.Show(this, "Kerosene auto-install failed:\n" + err, "AMER \u2014 Play + Mods", MessageBoxButtons.OK, MessageBoxIcon.Error);
                            return;
                        }

                        var dis = GetDisabledModsSet();
                        dis.Remove("ViceHook.dll");
                        dis.Remove("Kerosene.asi");
                        SaveDisabledModsSet(dis);
                        RefreshModsList();

                        string tag = res != null && !string.IsNullOrEmpty(res.TagName) ? res.TagName : "latest";
                        _lblHeroStatus.Text = string.Format("Kerosene {0} ready in mods\\ (press F4 in-game).", tag);
                        if (launchAfter)
                        {
                            LaunchGame(false, true);
                        }
                        else
                        {
                            MessageBox.Show(
                                this,
                                string.Format("Installed ViceHook + Kerosene {0} into mods\\ ({1} files, SHA-256 verified).\n\nPress F4 in-game to open the Kerosene menu, and use PLAY + MODS on the Play tab to launch with mods.", tag, res != null ? res.FilesExtracted : 0),
                                "AMER \u2014 Kerosene Installed",
                                MessageBoxButtons.OK,
                                MessageBoxIcon.Information);
                        }
                    }));
                }
                catch { }
            }) { IsBackground = true };
            t.Start();
        }

        private void EnsureAdvancedBuilt()
        {
            if (_advancedBuilt) return;
            _advancedBuilt = true;
            _advListHost.SuspendLayout();

            foreach (SettingDef def in SettingsCatalog.AdvancedGraphicsDefs)
            {
                SettingRowPanel row = CreateAutoSaveIniRow(def);
                _iniRows.Add(row);
                _advListHost.Controls.Add(row);
            }

            _advListHost.ResumeLayout(true);
            ResizeFlowChildren(_advListHost);
            ApplyThemeRecursive(_advListHost);
        }

        private SettingRowPanel CreateAutoSaveIniRow(SettingDef def)
        {
            SettingRowPanel row = new SettingRowPanel(def.Key, def.Category, def.Label, def.About, _dpi) { Width = S(680), Pal = _pal };
            bool useSeg = def.Choices.Length <= 5 && def.Choices.Sum(c => c.Length) <= 34;

            Action<string> persist = (val) =>
            {
                if (_loadingUi) return;
                GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), def.Key, val);
                if (def.Key.Equals("texture_detail", StringComparison.OrdinalIgnoreCase))
                    _qTex.SelectedValue = val == "default" ? "full" : val;
                else if (def.Key.Equals("color_filter", StringComparison.OrdinalIgnoreCase) && _qFilter != null)
                {
                    string norm = NormalizeFilterName(val);
                    _qFilter.SelectedValue = norm;
                    if (_qFilterStrength != null) _qFilterStrength.Enabled = !norm.Equals("Off", StringComparison.OrdinalIgnoreCase);
                }
                else if (def.Key.Equals("color_filter_strength", StringComparison.OrdinalIgnoreCase) && _qFilterStrength != null)
                {
                    _qFilterStrength.SelectedValue = (string.IsNullOrEmpty(val) || val.Equals("default", StringComparison.OrdinalIgnoreCase)) ? "100%" : val;
                }
                else if (def.Key.Equals("crowd_density", StringComparison.OrdinalIgnoreCase) && _qSlCrowd != null)
                {
                    int idx = DensityIndexFromIni(val);
                    _qSlCrowd.SetValueSilent(idx);
                    if (_qLblCrowdVal != null) _qLblCrowdVal.Text = DensitySteps[idx];
                }
                else if (def.Key.Equals("traffic_density", StringComparison.OrdinalIgnoreCase) && _qSlTraffic != null)
                {
                    int idx = DensityIndexFromIni(val);
                    _qSlTraffic.SetValueSilent(idx);
                    if (_qLblTrafficVal != null) _qLblTrafficVal.Text = DensitySteps[idx];
                }
                RefreshPresetButtons();
            };

            bool isDensitySlider = def.Key.Equals("crowd_density", StringComparison.OrdinalIgnoreCase)
                || def.Key.Equals("traffic_density", StringComparison.OrdinalIgnoreCase);

            if (isDensitySlider)
            {
                string[] steps = DensitySteps;
                Panel box = new Panel { Size = Z(220, 32), BackColor = Color.Transparent };
                ModernSlider sl = new ModernSlider(_dpi, 162)
                {
                    Location = P(0, 3),
                    Minimum = 0,
                    Maximum = steps.Length - 1,
                    Pal = _pal
                };
                sl.SetValueSilent(8);
                Label valLbl = new Label
                {
                    Location = P(166, 5),
                    Size = Z(52, 22),
                    Text = "100%",
                    TextAlign = ContentAlignment.MiddleRight,
                    Font = new Font("Segoe UI Semibold", 8.8f)
                };
                sl.ValueChanged += (s, e) =>
                {
                    string picked = steps[sl.Value];
                    valLbl.Text = picked;
                    string iniVal = (picked == "100%") ? "default" : picked;
                    row.IsModified = (iniVal != "default");
                    row.Invalidate();
                    persist(iniVal);
                };
                box.Controls.AddRange(new Control[] { sl, valLbl });
                row.GetValue = () => steps[sl.Value] == "100%" ? "default" : steps[sl.Value];
                row.SetValue = (v) =>
                {
                    int idx = DensityIndexFromIni(v);
                    sl.SetValueSilent(idx);
                    valLbl.Text = steps[idx];
                    row.IsModified = (idx != 8);
                    row.Invalidate();
                };
                row.AttachControl(box);
            }
            else if (useSeg)
            {
                SegmentedControl seg = new SegmentedControl(def.Choices, _dpi) { Pal = _pal };
                seg.SelectedChanged += (s, e) =>
                {
                    row.IsModified = !string.Equals(seg.SelectedValue, "default", StringComparison.OrdinalIgnoreCase);
                    row.Invalidate();
                    persist(seg.SelectedValue);
                };
                row.GetValue = () => seg.SelectedValue;
                row.SetValue = (v) => { seg.SelectedValue = string.IsNullOrEmpty(v) ? "default" : v; row.IsModified = !string.Equals(seg.SelectedValue, "default", StringComparison.OrdinalIgnoreCase); row.Invalidate(); };
                row.AttachControl(seg);
            }
            else
            {
                ModernDropdown dd = new ModernDropdown(def.Choices, _dpi, 165) { Pal = _pal };
                dd.SelectedChanged += (s, e) =>
                {
                    row.IsModified = !string.Equals(dd.SelectedValue, "default", StringComparison.OrdinalIgnoreCase);
                    row.Invalidate();
                    persist(dd.SelectedValue);
                };
                row.GetValue = () => dd.SelectedValue;
                row.SetValue = (v) => { dd.SelectedValue = string.IsNullOrEmpty(v) ? "default" : v; row.IsModified = !string.Equals(dd.SelectedValue, "default", StringComparison.OrdinalIgnoreCase); row.Invalidate(); };
                row.AttachControl(dd);
            }
            return row;
        }

        private void FilterAdvanced()
        {
            if (!_advancedBuilt) return;
            string q = (_txtAdvSearch.Text ?? "").Trim().ToLowerInvariant();
            _advListHost.SuspendLayout();
            foreach (Control c in _advListHost.Controls)
            {
                SettingRowPanel row = c as SettingRowPanel;
                if (row == null) continue;
                bool catOk = _advFilter == "All"
                    || (_advFilter == "Modified" && row.IsModified)
                    || string.Equals(row.Category, _advFilter, StringComparison.OrdinalIgnoreCase);
                bool txtOk = q.Length == 0
                    || row.TitleText.ToLowerInvariant().Contains(q)
                    || row.SettingKey.ToLowerInvariant().Contains(q)
                    || row.DescText.ToLowerInvariant().Contains(q);
                row.Visible = catOk && txtOk;
            }
            _advListHost.ResumeLayout(true);
        }

        // ====================================================================
        // Page 3: LOGS
        // ====================================================================
        private void BuildLogsPage()
        {
            _pageLogs = new Panel { Dock = DockStyle.Fill, Visible = false };
            Panel bar = new Panel { Dock = DockStyle.Top, Height = S(42) };
            AccentButton bClr = new AccentButton("Clear") { Location = P(0, 4), Size = Z(82, 32) };
            AccentButton bCpy = new AccentButton("Copy") { Location = P(90, 4), Size = Z(82, 32) };
            AccentButton bDir = new AccentButton("Open Logs Folder") { Location = P(180, 4), Size = Z(140, 32) };
            bClr.Click += (s, e) => _txtConsole.Clear();
            bCpy.Click += (s, e) => { if (_txtConsole.TextLength > 0) Clipboard.SetText(_txtConsole.Text); };
            bDir.Click += (s, e) => OpenFolder(Path.Combine(_larpRoot, "logs"));
            bar.Controls.AddRange(new Control[] { bClr, bCpy, bDir });

            _txtConsole = new TextBox
            {
                Dock = DockStyle.Fill, Multiline = true, ReadOnly = true, ScrollBars = ScrollBars.Vertical,
                WordWrap = false, BorderStyle = BorderStyle.FixedSingle, Font = new Font("Consolas", 8.8f)
            };
            _pageLogs.Controls.Add(_txtConsole);
            _pageLogs.Controls.Add(bar);
        }

        // ====================================================================
        // Helpers, Theme & Sync
        // ====================================================================
        private CardPanel MakeCard(bool topAccentBar, int height) { return new CardPanel { Width = S(700), Height = height, TopAccentBar = topAccentBar, Pal = _pal }; }
        private Panel MakeSpacer(int h) { return new Panel { Dock = DockStyle.Top, Height = h, BackColor = Color.Transparent }; }

        private FlowLayoutPanel MakeRowsHost(Control parent)
        {
            FlowLayoutPanel flp = new FlowLayoutPanel { Dock = DockStyle.Fill, FlowDirection = FlowDirection.TopDown, WrapContents = false, AutoScroll = true, Padding = new Padding(0, 0, S(6), S(8)) };
            flp.HandleCreated += (s, e) => NativeApi.SetDarkScrollbar(flp.Handle, _pal.IsDark);
            flp.Resize += (s, e) => ResizeFlowChildren(flp);
            parent.Controls.Add(flp);
            return flp;
        }

        private void ResizeFlowChildren(FlowLayoutPanel flp)
        {
            int w = Math.Max(S(460), flp.ClientSize.Width - S(18));
            flp.SuspendLayout();
            foreach (Control c in flp.Controls) if (c.Width != w) c.Width = w;
            flp.ResumeLayout(false);
        }

        private void AddRow(FlowLayoutPanel host, string title, string desc, Control rightCtrl, bool compact = false)
        {
            SettingRowPanel row = new SettingRowPanel("", "", title, desc, _dpi, compact) { Width = S(680), Pal = _pal };
            row.AttachControl(rightCtrl);
            host.Controls.Add(row);
        }

        private void SwitchPage(string name)
        {
            _pagePlay.Visible = name == "Play";
            _pageSetup.Visible = name == "Setup";
            _pageSettings.Visible = name == "Settings";
            _pageLogs.Visible = name == "Logs";
            _navPlay.Active = name == "Play";
            _navSetup.Active = name == "Setup";
            _navSettings.Active = name == "Settings";
            _navLogs.Active = name == "Logs";
            _navPlay.Invalidate(); _navSetup.Invalidate(); _navSettings.Invalidate(); _navLogs.Invalidate();
            if (name == "Settings") SwitchSettingsSub("up");
        }

        private void SwitchSettingsSub(string sub)
        {
            _subUp.Visible = sub == "up";
            _subGfx.Visible = sub == "gfx";
            _subCtrl.Visible = sub == "ctrl";
            _subAdv.Visible = sub == "adv";
            if (_subMods != null) _subMods.Visible = sub == "mods";
            _subBtnUp.Primary = sub == "up";
            _subBtnGfx.Primary = sub == "gfx";
            _subBtnCtrl.Primary = sub == "ctrl";
            _subBtnAdv.Primary = sub == "adv";
            if (_subBtnMods != null) _subBtnMods.Primary = sub == "mods";
            _subBtnUp.Invalidate(); _subBtnGfx.Invalidate(); _subBtnCtrl.Invalidate(); _subBtnAdv.Invalidate();
            if (_subBtnMods != null) _subBtnMods.Invalidate();
        }

        private void ApplyTheme()
        {
            BackColor = _pal.Bg; ForeColor = _pal.Fg;
            _topBar.BackColor = _pal.BgElevated;
            _bottomBar.BackColor = _pal.BgElevated;
            _contentHost.BackColor = _pal.Bg;
            _pagePlay.BackColor = _pal.Bg; _pageSetup.BackColor = _pal.Bg; _pageSettings.BackColor = _pal.Bg; _pageLogs.BackColor = _pal.Bg;
            if (_bentoGrid != null) _bentoGrid.BackColor = _pal.Bg;
            _btnThemeToggle.Text = _pal.IsDark ? "Dark" : "Light";
            NativeApi.SetTitleBarTheme(Handle, _pal.IsDark);
            ApplyThemeRecursive(this);
            _topBar.Invalidate();
            _bottomBar.Invalidate();
            _brandLogoPanel.Invalidate();
            if (_pnlHeaderGpuPill != null) _pnlHeaderGpuPill.Invalidate();
            foreach (Panel p in _togglePills) p.Invalidate();
        }

        private void ApplyThemeRecursive(Control root)
        {
            foreach (Control c in root.Controls)
            {
                if (c is NavButton) { ((NavButton)c).Pal = _pal; c.Invalidate(); }
                else if (c is AccentButton) { ((AccentButton)c).Pal = _pal; c.Invalidate(); }
                else if (c is ToggleSwitch) { ((ToggleSwitch)c).Pal = _pal; c.Invalidate(); }
                else if (c is ModernSlider) { ((ModernSlider)c).Pal = _pal; c.Invalidate(); }
                else if (c is ModernProgressBar) { ((ModernProgressBar)c).Pal = _pal; c.Invalidate(); }
                else if (c is SegmentedControl) { ((SegmentedControl)c).Pal = _pal; c.Invalidate(); }
                else if (c is ModernDropdown) { ((ModernDropdown)c).Pal = _pal; c.Invalidate(); }
                else if (c is CardPanel)
                {
                    CardPanel cp = (CardPanel)c;
                    cp.Pal = _pal;
                    cp.BackColor = cp.HeroGradient ? (_pal.IsDark ? Color.FromArgb(22, 16, 20) : Color.FromArgb(247, 247, 250)) : _pal.BgElevated;
                    cp.Invalidate();
                }
                else if (c is SettingRowPanel) { ((SettingRowPanel)c).Pal = _pal; c.BackColor = _pal.BgElevated; c.Invalidate(); }
                else if (c is TableLayoutPanel) { c.BackColor = _pal.Bg; }
                else if (c is TextBox) { c.BackColor = _pal.Surface; c.ForeColor = _pal.Fg; if (c.IsHandleCreated) NativeApi.SetDarkScrollbar(c.Handle, _pal.IsDark); }
                else if (c is FlowLayoutPanel) { c.BackColor = (c.Parent is CardPanel) ? _pal.BgElevated : _pal.Bg; if (c.IsHandleCreated) NativeApi.SetDarkScrollbar(c.Handle, _pal.IsDark); }
                else if (c is Label)
                {
                    string tag = c.Tag as string;
                    if (tag == "status_ok") c.ForeColor = _pal.Ok;
                    else if (tag == "status_warn") c.ForeColor = _pal.Warn;
                    else if (tag == "brand_gold") c.ForeColor = _pal.IsDark ? Color.FromArgb(245, 206, 84) : Color.FromArgb(184, 134, 11);
                    else if (tag == "hero_title") { c.ForeColor = _pal.IsDark ? Color.White : _pal.Fg; c.BackColor = Color.Transparent; }
                    else if (tag == "hero_sub") { c.ForeColor = _pal.IsDark ? Color.FromArgb(218, 198, 204) : _pal.FgMuted; c.BackColor = Color.Transparent; }
                    else if (_mutedLabels.Contains((Label)c)) c.ForeColor = _pal.FgMuted;
                    else c.ForeColor = _pal.Fg;
                }
                else if (c is Panel && c != _topBar && c != _bottomBar && c != _brandLogoPanel && c != _pnlHeaderGpuPill)
                {
                    string ptag = c.Tag as string;
                    if (ptag == "strip_divider") { c.BackColor = _pal.Border; }
                    else if (ptag == "toggle_pill") { c.BackColor = _pal.IsDark ? Color.FromArgb(20, 20, 25) : _pal.Surface; c.Invalidate(); }
                    else
                    {
                        bool elevated = (c.Parent == _topBar || c.Parent == _bottomBar || c.Parent is CardPanel || c.Parent is SettingRowPanel || (c.Parent != null && c.Parent.BackColor == _pal.BgElevated));
                        c.BackColor = elevated ? _pal.BgElevated : _pal.Bg;
                    }
                }
                ApplyThemeRecursive(c);
            }
        }

        private void NormalizeFgBackend()
        {
            if (string.Equals(_cfg.FrameGenerator, "dlss", StringComparison.OrdinalIgnoreCase) && IsMultiFg(_cfg.FrameGen))
                _cfg.FrameGenerator = "dlss-mfg";
        }

        private static bool IsMultiFg(string frameGen) { return frameGen == "3x" || frameGen == "4x" || frameGen == "5x" || frameGen == "6x"; }

        // Frame Generator list follows the frame count: 2x = single-frame backends, 3x-6x = multi-frame backends (all GPUs unlocked).
        private static string[] FgBackendItemsFor(string frameGen)
        {
            if (frameGen == "2x") return new[] { "Auto", "dlss", "dlss-mfg", "fsr", "xess", "mvfg", "ditto" };
            if (IsMultiFg(frameGen)) return new[] { "dlss-mfg", "xess", "mvfg" };
            return new[] { "Auto", "dlss", "dlss-mfg", "mvfg", "fsr", "xess", "ditto" };
        }

        // Warns when the active FG backend lacks required vendor DLLs (mvfg needs no vendor files).
        private void NotifyMissingFgDlls()
        {
            string fb = EffectiveFgBackend();
            if (fb == "dlss-mfg" && NeedsExternalMfg() && (!HasExternalMfgDll() || !HasDlssFg() || !HasStreamline()))
            {
                MessageBox.Show(
                    "DLSS MFG on RTX 30/20 needs bin\\mfg\\winmm.dll + Streamline DLLs.\nUse the \"Download MFG Unlocker\" button on the Play page (1-click auto-install), or pick mvfg / fsr / xess.\n\n---\nDLSS MFG di RTX 30/20 butuh bin\\mfg\\winmm.dll + DLL Streamline. Tekan \"Download MFG Unlocker\" di halaman Play (otomatis 1 klik), atau pilih mvfg / fsr / xess.",
                    "AMER ? Frame Generation", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            if ((fb == "dlss" || fb == "dlss-mfg") && !HasDlssFg())
            {
                MessageBox.Show(string.Format(
                    "Frame generator \"{0}\" needs bin\\dlss\\nvngx_dlssg.dll, which is missing.\nUse the \"Download DLSS FG\" button on the Play page, or pick mvfg (no extra files).\n\n---\nFile bin\\dlss\\nvngx_dlssg.dll untuk \"{0}\" belum ada. Tekan \"Download DLSS FG\" di halaman Play, atau pilih mvfg.",
                    fb), "AMER — Frame Generation", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            if (fb == "xess" && !HasXessFg())
            {
                MessageBox.Show(
                    "Frame generator \"xess\" needs bin\\xess\\libxess_fg.dll and libxell.dll, which are missing.\nUse the \"Download XeSS\" button on the Play page or Setup page.\n\n---\nFile bin\\xess\\libxess_fg.dll & libxell.dll belum ada. Tekan \"Download XeSS\" di halaman Play atau Setup.",
                    "AMER — Frame Generation", MessageBoxButtons.OK, MessageBoxIcon.Warning);
            }
        }

        // Swaps the dropdown items (Play + Settings) and resets an unlisted backend to the multiplier default. Raises no events.
        private void RefreshFgBackendItems()
        {
            string[] items = FgBackendItemsFor(_cfg.FrameGen);
            if (!items.Any(x => string.Equals(x, _cfg.FrameGenerator, StringComparison.OrdinalIgnoreCase)))
                _cfg.FrameGenerator = IsMultiFg(_cfg.FrameGen) ? (_gpu.IsNvidiaAdaOrNewer ? "dlss-mfg" : "mvfg") : "Auto";
            foreach (ModernDropdown dd in new[] { _qFgBackend, _ddFgBackend })
            {
                if (dd == null) continue;
                dd.Items.Clear();
                dd.Items.AddRange(items);
                dd.SelectedValue = _cfg.FrameGenerator;
                dd.Invalidate();
            }
        }

        // "dlss-mfg": DLSS Frame Generation (NGX) + built-in MFG Unlocker (2x-6x, unlocked across GPUs).
        private bool IsDlssMfg()
        {
            return string.Equals(_cfg.FrameGenerator, "dlss-mfg", StringComparison.OrdinalIgnoreCase);
        }

        private string RawBaseGpuMode()
        {
            string v = string.IsNullOrEmpty(_cfg.GpuMode) ? "Auto" : _cfg.GpuMode;
            if (string.Equals(v, "Auto", StringComparison.OrdinalIgnoreCase)) v = _gpu.RecommendedGpuMode;
            if (v.StartsWith("Legacy", StringComparison.OrdinalIgnoreCase)) return "Legacy";
            if (v.StartsWith("No-RT", StringComparison.OrdinalIgnoreCase)) return "No-RT";
            return "Standard";
        }

        private string EffectiveGpuMode()
        {
            string baseMode = RawBaseGpuMode();
            if (baseMode == "Standard" && !_cfg.RayTracing) return "No-RT";
            return baseMode;
        }

        private bool IsEffectiveRtOn()
        {
            return EffectiveGpuMode() == "Standard";
        }

        private bool IsRtxHardwareCapable()
        {
            return _gpu.IsNvidia && !_gpu.IsGtx16 && !_gpu.IsLegacyNoMesh;
        }

        private bool IsDlssRrCapable()
        {
            return IsRtxHardwareCapable() && HasDlssRrDll() && IsEffectiveRtOn();
        }

        private bool CanOfferDlssRrDownload()
        {
            return IsRtxHardwareCapable() && IsEffectiveRtOn() && !HasDlssRrDll();
        }

        private string GetRtSummaryDesc()
        {
            if (!IsEffectiveRtOn())
                return "RT OFF (No-RT ambient) \u00B7 DLSS RR disabled";
            if (!IsRtxHardwareCapable())
                return "RT ON (Full DXR) \u00B7 DLSS RR NVIDIA RTX only";
            if (!HasDlssRrDll())
                return "RT ON \u00B7 RR DLL missing \u2014 click RR or Setup \u2192 Download RR";
            if (_cfg.DlssRr)
            {
                if (!string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase))
                    return "RT ON \u00B7 DLSS RR ON (select DLSS upscaler to activate)";
                return string.Format("RT ON \u00B7 DLSS RR ON (Preset {0})", string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset);
            }
            return "RT ON (Full DXR) \u00B7 DLSS RR OFF (nvngx_dlssd.dll ready)";
        }

        private string GetRtShortStatus()
        {
            if (IsEffectiveRtOn()) return "ON (Full RT)";
            string baseMode = RawBaseGpuMode();
            if (baseMode == "Legacy") return "OFF (Legacy)";
            if (baseMode == "No-RT") return "OFF (No-RT)";
            return "OFF (Ambient)";
        }

        private void SyncRrControls()
        {
            bool canToggle = IsRtxHardwareCapable() && IsEffectiveRtOn();
            bool hasRrDll = HasDlssRrDll();
            bool rrOn = canToggle && hasRrDll && _cfg.DlssRr;
            string rrPreset = string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset;
            if (_qRr != null) { _qRr.Enabled = canToggle; _qRr.Checked = rrOn; }
            if (_tgDlssRr != null) { _tgDlssRr.Enabled = canToggle; _tgDlssRr.Checked = rrOn; }
            if (_qRrPreset != null) { _qRrPreset.Enabled = rrOn; _qRrPreset.SelectedValue = rrPreset; }
            if (_ddRrPreset != null) { _ddRrPreset.Enabled = rrOn; _ddRrPreset.SelectedValue = rrPreset; }
            string rrTip = !IsRtxHardwareCapable()
                ? "DLSS Ray Reconstruction requires an NVIDIA RTX GPU."
                : (!IsEffectiveRtOn()
                    ? "DLSS Ray Reconstruction requires Ray Tracing ON."
                    : (hasRrDll
                        ? "DLSS Ray Reconstruction (Opt-in, default OFF). Uses extra VRAM on 6 GB GPUs; falls back to DLSS SR."
                        : "Optional nvngx_dlssd.dll (~46 MiB) is missing. Click to download it now (skips verified DLSS files)."));
            if (_qRr != null) _toolTip.SetToolTip(_qRr, rrTip);
            if (_tgDlssRr != null) _toolTip.SetToolTip(_tgDlssRr, rrTip);
        }

        private void SyncRtControls()
        {
            bool rtOn = IsEffectiveRtOn();
            if (_qRt != null) _qRt.Checked = rtOn;
            if (_tgRt != null) _tgRt.Checked = rtOn;
            SyncRrControls();
            if (_lblResRtDesc != null) _lblResRtDesc.Text = GetRtSummaryDesc();
        }

        private void ApplyDlssRrToggle(bool enabled)
        {
            _loadingUi = true;
            try
            {
                if (enabled)
                {
                    if (!_gpu.IsNvidia || _gpu.IsGtx16 || _gpu.IsLegacyNoMesh)
                    {
                        _cfg.DlssRr = false;
                    }
                    else if (!HasDlssRrDll())
                    {
                        _cfg.DlssRr = false;
                        DialogResult dl = MessageBox.Show(
                            "DLSS Ray Reconstruction requires bin\\dlss\\nvngx_dlssd.dll (~46 MiB, optional, default OFF).\n" +
                            "Note: uses extra VRAM on 6 GB GPUs and auto-falls back to DLSS SR if unavailable.\n\n" +
                            "Download nvngx_dlssd.dll now? (Already-verified DLSS files are skipped.)",
                            "AMER \u2014 DLSS Ray Reconstruction", MessageBoxButtons.YesNo, MessageBoxIcon.Question);
                        if (dl == DialogResult.Yes && IsHandleCreated && !IsDisposed)
                            BeginInvoke(new Action(() => StartRuntimeDownload(true, false, false)));
                    }
                    else if (!IsEffectiveRtOn())
                    {
                        _cfg.DlssRr = false;
                    }
                    else
                    {
                        _cfg.DlssRr = true;
                        if (!string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase))
                        {
                            _cfg.Upscaler = "dlss";
                            if (_qUpscaler != null) _qUpscaler.SelectedValue = "dlss";
                            if (_segUpscaler != null) _segUpscaler.SelectedValue = "dlss";
                        }
                    }
                }
                else
                {
                    _cfg.DlssRr = false;
                }
                SyncRrControls();
                RefreshGpuTileDesc();
            }
            finally { _loadingUi = false; }

            var iniUpdates = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            iniUpdates["ray_reconstruction"] = _cfg.DlssRr ? "on" : "default";
            if (_cfg.DlssRr) iniUpdates["rr_preset"] = string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset;
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), iniUpdates);
            SaveConfigSilent();
            RefreshReadiness();
        }

        private void ApplyDlssRrPreset(string preset)
        {
            string p = (preset == "D" || preset == "E" || preset == "F") ? preset : "F";
            _cfg.DlssRrPreset = p;
            _loadingUi = true;
            try
            {
                if (_qRrPreset != null) _qRrPreset.SelectedValue = p;
                if (_ddRrPreset != null) _ddRrPreset.SelectedValue = p;
                RefreshGpuTileDesc();
            }
            finally { _loadingUi = false; }
            GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), "rr_preset", p);
            SaveConfigSilent();
        }

        private string GetGpuModeSummaryDesc()
        {
            string eff = EffectiveGpuMode();
            string prefix = string.Equals(_cfg.GpuMode, "Auto", StringComparison.OrdinalIgnoreCase) ? "Auto \u2192 " : "";
            string opt = Get6GbSummary();
            // 6 GB status first: the tile description is one line with ellipsis.
            if (eff == "Legacy") return opt + " \u00B7 " + prefix + "meshemu + No-RT (GTX 10xx)";
            if (eff == "No-RT") return opt + " \u00B7 " + prefix + (!_cfg.RayTracing && RawBaseGpuMode() == "Standard" ? "RT OFF (No-RT + Ambient)" : "No-RT + Ambient (GTX 16xx)");
            return opt + " \u00B7 " + prefix + "Full RT + Mesh";
        }

        private static double ParseScale(string v)
        {
            double d;
            return double.TryParse(v, NumberStyles.Float, CultureInfo.InvariantCulture, out d) ? d : 0.0;
        }

        private string EffectiveVramMode()
        {
            if (string.Equals(_cfg.VramMode, "4 GB", StringComparison.OrdinalIgnoreCase)) return "4 GB";
            if (string.Equals(_cfg.VramMode, "6 GB", StringComparison.OrdinalIgnoreCase)) return "6 GB";
            if (string.Equals(_cfg.VramMode, "8 GB", StringComparison.OrdinalIgnoreCase)) return "8 GB";
            if (string.Equals(_cfg.VramMode, "Off", StringComparison.OrdinalIgnoreCase)) return "Off";
            return _gpu.RecommendedVramMode;
        }

        private bool Is6GbPackageIntact()
        {
            double sc = ParseScale(_cfg.UpscalerScale);
            return string.Equals(_cfg.Console, "series-s", StringComparison.OrdinalIgnoreCase)
                && string.Equals(_cfg.StreamBudget, "Auto", StringComparison.OrdinalIgnoreCase)
                && sc > 0.0 && sc <= 0.5001;
        }

        private bool Is8GbPackageIntact()
        {
            double sc = ParseScale(_cfg.UpscalerScale);
            return string.Equals(_cfg.Console, "series-s", StringComparison.OrdinalIgnoreCase)
                && string.Equals(_cfg.StreamBudget, "Auto", StringComparison.OrdinalIgnoreCase)
                && sc > 0.0 && sc <= 0.6701;
        }

        private string Get6GbSummary()
        {
            string eff = EffectiveVramMode();
            string autoTag = string.Equals(_cfg.VramMode, "Auto", StringComparison.OrdinalIgnoreCase) ? "Auto \u2192 " : "";
            if (eff == "Off") return autoTag + "VRAM Opt OFF";
            string scale = string.IsNullOrEmpty(_cfg.UpscalerScale) ? "?" : _cfg.UpscalerScale;
            string cons = string.Equals(_cfg.Console, "series-x", StringComparison.OrdinalIgnoreCase) ? "Series X" : "Series S";
            if (eff == "4 GB")
            {
                string s4 = autoTag + "4 GB: " + cons + " \u00B7 Stream " + _cfg.StreamBudget + " \u00B7 " + scale;
                return Is6GbPackageIntact() ? s4 : s4 + " (custom)";
            }
            if (eff == "8 GB")
            {
                string s8 = autoTag + "8 GB: " + cons + " \u00B7 Stream " + _cfg.StreamBudget + " \u00B7 " + scale;
                return Is8GbPackageIntact() ? s8 : s8 + " (custom)";
            }
            string s6 = autoTag + "6 GB: " + cons + " \u00B7 Stream " + _cfg.StreamBudget + " \u00B7 " + scale;
            return Is6GbPackageIntact() ? s6 : s6 + " (custom)";
        }

        private string Get6GbShortStatus()
        {
            string eff = EffectiveVramMode();
            if (eff == "Off") return "OFF";
            string cons = string.Equals(_cfg.Console, "series-x", StringComparison.OrdinalIgnoreCase) ? "Series X" : "Series S";
            string scale = string.IsNullOrEmpty(_cfg.UpscalerScale) ? "?" : _cfg.UpscalerScale;
            if (eff == "8 GB")
            {
                return cons + " \u00B7 " + _cfg.StreamBudget + "\r\nScale " + scale + (Is8GbPackageIntact() ? "" : " *");
            }
            return cons + " \u00B7 " + _cfg.StreamBudget + "\r\nScale " + scale + (Is6GbPackageIntact() ? "" : " *");
        }

        private void RefreshGpuTileDesc()
        {
            if (_lblGpuTileDesc != null) _lblGpuTileDesc.Text = GetGpuModeSummaryDesc();
            if (_lblResRtDesc != null) _lblResRtDesc.Text = GetRtSummaryDesc();
        }

        private void ApplyRayTracingToggle(bool enabled)
        {
            _loadingUi = true;
            try
            {
                if (enabled)
                {
                    if (_gpu.IsGtx16 || _gpu.IsLegacyNoMesh)
                    {
                        _cfg.RayTracing = false;
                        MessageBox.Show(
                            "Hardware Ray Tracing requires a DXR 1.1 GPU (RTX 20xx+ or Radeon RX 6000+).\n" +
                            "Detected GPU: " + _gpu.Name + ".",
                            "AMER — Ray Tracing", MessageBoxButtons.OK, MessageBoxIcon.Information);
                    }
                    else
                    {
                        _cfg.RayTracing = true;
                        if (RawBaseGpuMode() != "Standard")
                        {
                            _cfg.GpuMode = "Auto";
                            if (_qGpuMode != null) _qGpuMode.SelectedValue = _cfg.GpuMode;
                            if (_ddGpuMode != null) _ddGpuMode.SelectedValue = _cfg.GpuMode;
                        }
                    }
                }
                else
                {
                    _cfg.RayTracing = false;
                }
                SyncRtControls();
                RefreshGpuTileDesc();
            }
            finally { _loadingUi = false; }
            SaveConfigSilent();
            RefreshReadiness();
        }

        private void ApplyGpuModeChange(string mode, bool fromUser)
        {
            _loadingUi = true;
            try
            {
                _cfg.GpuMode = string.IsNullOrEmpty(mode) ? "Auto" : mode;
                if (fromUser && mode != null && mode.StartsWith("Standard", StringComparison.OrdinalIgnoreCase))
                    _cfg.RayTracing = true;
                if (_qGpuMode != null) _qGpuMode.SelectedValue = _cfg.GpuMode;
                if (_ddGpuMode != null) _ddGpuMode.SelectedValue = _cfg.GpuMode;
                SyncRtControls();
                RefreshGpuTileDesc();
                if (fromUser && (_gpu.IsGtx16 || _gpu.IsLegacyNoMesh) && string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase))
                {
                    _cfg.Upscaler = "fsr";
                    if (_qUpscaler != null) _qUpscaler.SelectedValue = "fsr";
                    if (_segUpscaler != null) _segUpscaler.SelectedValue = "fsr";
                }
            }
            finally { _loadingUi = false; }
            SaveConfigSilent();
            RefreshReadiness();
        }

        private string GetFgSummaryDesc()
        {
            if (_cfg.FrameGen == "off") return "Off (Native FPS).";
            string b = EffectiveFgBackend();
            if (b == "dlss-mfg")
            {
                if (!NeedsExternalMfg())
                    return string.Format("Active: DLSS FG {0} + built-in MFG Unlocker.", _cfg.FrameGen);
                return HasExternalMfgDll()
                    ? string.Format("Active: DLSS FG {0} + Universal MFG Unlocker (winmm.dll).", _cfg.FrameGen)
                    : string.Format("DLSS FG {0} (RTX 30/20) \u2014 click Download MFG Unlocker.", _cfg.FrameGen);
            }
            if (b == "xess")
                return IsMultiFg(_cfg.FrameGen)
                    ? string.Format("Active: XeSS FG {0} + built-in XeSS MFG Unlocker (XeLL).", _cfg.FrameGen)
                    : "Active: XeSS FG 2x (XeLL latency reduction).";
            if (IsMultiFg(_cfg.FrameGen))
                return string.Format("Active: {0} {1} (any GPU).", b.ToUpperInvariant(), _cfg.FrameGen);
            return string.Format("Active: {0} 2x.", b == "dlss" ? "DLSS FG" : b.ToUpperInvariant());
        }

        private void SyncFpsCapControl()
        {
            if (_qFps == null) return;
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                string cap = string.IsNullOrEmpty(_cfg.FpsCap) ? "30" : _cfg.FpsCap.Trim();
                if (cap == "30" || cap == "40" || cap == "60" || string.Equals(cap, "Uncap", StringComparison.OrdinalIgnoreCase))
                {
                    _qFps.SetItemLabel(4, "Custom");
                    _qFps.SelectedValue = string.Equals(cap, "Uncap", StringComparison.OrdinalIgnoreCase) ? "Uncap" : cap;
                }
                else
                {
                    _qFps.SetItemLabel(4, cap);
                    _qFps.SelectedIndex = 4;
                }
            }
            finally { _loadingUi = prev; }
        }

        private void PopulateControls()
        {
            _loadingUi = true;
            try
            {
                NormalizeFgBackend();
                RefreshFgBackendItems();
                string res = (_cfg.Resolution == "Auto" || string.IsNullOrEmpty(_cfg.Resolution))
                    ? string.Format("{0}x{1}", _nativeRes.Width, _nativeRes.Height) : _cfg.Resolution;
                _qRes.SelectedValue = res;
                if (_ddRes != null) _ddRes.SelectedValue = res;
                SyncFpsCapControl();
                if (_qConsole != null) _qConsole.SelectedValue = string.Equals(_cfg.Console, "series-x", StringComparison.OrdinalIgnoreCase) ? "Series X" : "Series S";
                _qUpscaler.SelectedValue = _cfg.Upscaler;
                _qScale.SelectedValue = _cfg.UpscalerScale;
                _qFg.SelectedValue = (_cfg.FrameGen == "2x" || IsMultiFg(_cfg.FrameGen)) ? _cfg.FrameGen : "off";
                _qFgBackend.SelectedValue = _cfg.FrameGenerator;
                string effVramSync = EffectiveVramMode();
                if (_qVramSeg != null)
                {
                    _qVramSeg.SelectedValue = (effVramSync == "4 GB") ? "4GB" : (effVramSync == "6 GB") ? "6GB" : (effVramSync == "8 GB") ? "8GB" : "Off";
                }
                _qOpt4Gb.Checked = (effVramSync == "4 GB");
                _qOpt6Gb.Checked = (effVramSync == "6 GB");
                _qOpt8Gb.Checked = (effVramSync == "8 GB");
                if (_qGpuMode != null) _qGpuMode.SelectedValue = _cfg.GpuMode;
                if (_ddGpuMode != null) _ddGpuMode.SelectedValue = _cfg.GpuMode;
                SyncRtControls();
                RefreshGpuTileDesc();

                _segUpscaler.SelectedValue = _cfg.Upscaler;
                _ddScale.SelectedValue = _cfg.UpscalerScale;
                _ddDlssPreset.SelectedValue = _cfg.DlssPreset;
                SyncRrControls();
                _ddFgGen.SelectedValue = _cfg.FrameGen;
                _ddFgBackend.SelectedValue = _cfg.FrameGenerator;
                _segReflex.SelectedValue = _cfg.Reflex;
                _ddSharpening.SelectedValue = _cfg.Sharpening;

                _tgOpt4Gb.Checked = (effVramSync == "4 GB");
                _tgOpt6Gb.Checked = (effVramSync == "6 GB");
                _tgOpt8Gb.Checked = (effVramSync == "8 GB");
                _segConsole.SelectedValue = _cfg.Console;
                _segDisplayMode.SelectedValue = _cfg.DisplayMode;
                _segForceAf.SelectedValue = _cfg.ForceAf;
                _segAfterLaunch.SelectedValue = _cfg.AfterLaunch;
                _ddStreamBudget.SelectedValue = _cfg.StreamBudget;
                _tgSkipIntro.Checked = _cfg.SkipIntro;
                _tgHdr.Checked = _cfg.HdrOutput;
                _tgForce60.Checked = _cfg.Force60Hz;
                _tgNoTearing.Checked = _cfg.NoTearing;
                _tgTrainer.Checked = _cfg.Trainer;
                _tgStrictAlias.Checked = _cfg.StrictTiledAlias;
                _tgFpsBoost.Checked = _cfg.FpsBoost;
                if (_qFpsBoost != null) _qFpsBoost.Checked = _cfg.FpsBoost;
                if (_qUltimateEd != null) _qUltimateEd.Checked = _cfg.UltimateEdition;
                if (_qViceCityPack != null) _qViceCityPack.Checked = _cfg.ViceCityPack;
                if (_tgUltimateEd != null) _tgUltimateEd.Checked = _cfg.UltimateEdition;
                if (_tgViceCityPack != null) _tgViceCityPack.Checked = _cfg.ViceCityPack;
                if (_tgModsEnabled != null) _tgModsEnabled.Checked = _cfg.ModsEnabled;
                if (_tgModsTrainer != null) _tgModsTrainer.Checked = _cfg.Trainer;
                if (_ddModHostName != null)
                {
                    string hn = string.IsNullOrWhiteSpace(_cfg.ModHostName) ? "Default" : _cfg.ModHostName.Trim();
                    _ddModHostName.SelectedValue = hn;
                }

                _segPrompts.SelectedValue = _cfg.Prompts;
                _tgDualSense.Checked = _cfg.DualSense;
            }
            finally { _loadingUi = false; }
        }

        private static string NormalizeFilterName(string raw)
        {
            if (string.IsNullOrEmpty(raw)) return "Off";
            string t = raw.Trim();
            if (t.Equals("default", StringComparison.OrdinalIgnoreCase) || t.Equals("off", StringComparison.OrdinalIgnoreCase) || t == "0") return "Off";
            if (t.Equals("vice_35mm", StringComparison.OrdinalIgnoreCase) || t.Equals("vice", StringComparison.OrdinalIgnoreCase) || t == "1") return "Vice";
            if (t.Equals("miami_noir", StringComparison.OrdinalIgnoreCase) || t.Equals("noir", StringComparison.OrdinalIgnoreCase) || t == "2") return "Noir";
            if (t.Equals("golden_coast", StringComparison.OrdinalIgnoreCase) || t.Equals("sunset", StringComparison.OrdinalIgnoreCase) || t == "3") return "Sunset";
            if (t.Equals("bleach_bypass", StringComparison.OrdinalIgnoreCase) || t.Equals("bleach", StringComparison.OrdinalIgnoreCase) || t == "4") return "Bleach";
            if (t.Equals("clean_realistic", StringComparison.OrdinalIgnoreCase) || t.Equals("clean", StringComparison.OrdinalIgnoreCase) || t == "5") return "Clean";
            if (t.Equals("tokyo_midnight", StringComparison.OrdinalIgnoreCase) || t.Equals("neon", StringComparison.OrdinalIgnoreCase) || t == "6") return "Neon";
            if (t.Equals("analog_gold", StringComparison.OrdinalIgnoreCase) || t.Equals("gold", StringComparison.OrdinalIgnoreCase) || t == "7") return "Gold";
            return "Off";
        }

        private void LoadIniRows()
        {
            _loadingUi = true;
            try
            {
                Dictionary<string, string> map = GameSettingsIni.Load(GameSettingsIni.GetPath(_larpRoot));
                foreach (SettingRowPanel row in _iniRows)
                {
                    string v;
                    string rawVal = map.TryGetValue(row.SettingKey, out v) ? v : "default";
                    if (row.SettingKey.Equals("color_filter", StringComparison.OrdinalIgnoreCase) && !rawVal.Equals("default", StringComparison.OrdinalIgnoreCase))
                        rawVal = NormalizeFilterName(rawVal);
                    row.SetValue(rawVal);
                }
                string texVal;
                _qTex.SelectedValue = map.TryGetValue("texture_detail", out texVal) ? texVal : "full";

                string filterVal;
                string normFilter = NormalizeFilterName(map.TryGetValue("color_filter", out filterVal) ? filterVal : "default");
                if (_qFilter != null) _qFilter.SelectedValue = normFilter;
                string filterStrVal;
                string normStrength = (map.TryGetValue("color_filter_strength", out filterStrVal) && !string.IsNullOrEmpty(filterStrVal) && !filterStrVal.Equals("default", StringComparison.OrdinalIgnoreCase))
                    ? filterStrVal.Trim() : "100%";
                if (_qFilterStrength != null)
                {
                    _qFilterStrength.SelectedValue = normStrength;
                    _qFilterStrength.Enabled = !normFilter.Equals("Off", StringComparison.OrdinalIgnoreCase);
                }

                string crowdVal;
                int crowdIdx = DensityIndexFromIni(map.TryGetValue("crowd_density", out crowdVal) ? crowdVal : "default");
                if (_qSlCrowd != null) _qSlCrowd.SetValueSilent(crowdIdx);
                if (_qLblCrowdVal != null) _qLblCrowdVal.Text = DensitySteps[crowdIdx];

                string trafficVal;
                int trafficIdx = DensityIndexFromIni(map.TryGetValue("traffic_density", out trafficVal) ? trafficVal : "default");
                if (_qSlTraffic != null) _qSlTraffic.SetValueSilent(trafficIdx);
                if (_qLblTrafficVal != null) _qLblTrafficVal.Text = DensitySteps[trafficIdx];

                string rrIniVal;
                if (map.TryGetValue("ray_reconstruction", out rrIniVal) && !string.IsNullOrEmpty(rrIniVal))
                {
                    bool iniRrOn = rrIniVal.Equals("on", StringComparison.OrdinalIgnoreCase) || rrIniVal == "1" || rrIniVal.Equals("true", StringComparison.OrdinalIgnoreCase);
                    if (_cfg.DlssRr != iniRrOn) { _cfg.DlssRr = iniRrOn; }
                }
                string rrPreIni;
                if (map.TryGetValue("rr_preset", out rrPreIni) && !string.IsNullOrEmpty(rrPreIni))
                {
                    string up = rrPreIni.Trim().ToUpperInvariant();
                    if (up == "D" || up == "E" || up == "F") _cfg.DlssRrPreset = up;
                }
                SyncRrControls();
                RefreshGpuTileDesc();
                RefreshPresetButtons(map);
            }
            finally { _loadingUi = false; }
        }

        private void ResetAllIniDefaults()
        {
            var updates = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            foreach (SettingDef d in SettingsCatalog.MainGraphicsDefs.Concat(SettingsCatalog.AdvancedGraphicsDefs))
                updates[d.Key] = "default";
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), updates);
            LoadIniRows();
        }

        private void RestoreIniBackup()
        {
            string ini = GameSettingsIni.GetPath(_larpRoot), bak = ini + ".launcher.bak";
            if (!File.Exists(bak)) { MessageBox.Show("No backup exists yet.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information); return; }
            File.Copy(bak, ini, true);
            LoadIniRows();
        }

        private bool HasDlssCore() { return File.Exists(Path.Combine(_larpRoot, @"bin\dlss\nvngx_dlss.dll")); }
        private bool HasDlssRrDll() { return File.Exists(Path.Combine(_larpRoot, @"bin\dlss\nvngx_dlssd.dll")); }
        private bool HasDlssFg() { return File.Exists(Path.Combine(_larpRoot, @"bin\dlss\nvngx_dlssg.dll")); }
        private bool HasStreamline() { return File.Exists(Path.Combine(_larpRoot, @"bin\streamline\sl.interposer.dll")) && File.Exists(Path.Combine(_larpRoot, @"bin\streamline\sl.dlss_g.dll")); }
        private bool HasFsr()
        {
            return File.Exists(Path.Combine(_larpRoot, @"bin\fsr\amd_fidelityfx_loader_dx12.dll"))
                && File.Exists(Path.Combine(_larpRoot, @"bin\fsr\amd_fidelityfx_upscaler_dx12.dll"))
                && File.Exists(Path.Combine(_larpRoot, @"bin\fsr\amd_fidelityfx_framegeneration_dx12.dll"));
        }
        private bool HasXessCore() { return File.Exists(Path.Combine(_larpRoot, @"bin\xess\libxess.dll")); }
        private bool HasXessFg()
        {
            return File.Exists(Path.Combine(_larpRoot, @"bin\xess\libxess_fg.dll"))
                && File.Exists(Path.Combine(_larpRoot, @"bin\xess\libxell.dll"));
        }
        private bool HasExternalMfgDll()
        {
            return File.Exists(Path.Combine(_larpRoot, @"bin\mfg\winmm.dll"))
                || File.Exists(Path.Combine(_larpRoot, @"bin\mfg\MFGUnlocker.dll"))
                || File.Exists(Path.Combine(_larpRoot, @"mfg\winmm.dll"))
                || File.Exists(Path.Combine(_larpRoot, @"bin\winmm.dll"));
        }
        private bool NeedsExternalMfg() { return !_gpu.IsNvidiaAdaOrNewer; }

        private string EffectiveFgBackend()
        {
            if (_cfg.FrameGen == "off") return "off";
            if (IsDlssMfg()) return "dlss-mfg";
            if (!string.Equals(_cfg.FrameGenerator, "Auto", StringComparison.OrdinalIgnoreCase))
            {
                if (string.Equals(_cfg.FrameGenerator, "dlss", StringComparison.OrdinalIgnoreCase) && _cfg.FrameGen != "2x")
                    return "dlss-mfg";
                return _cfg.FrameGenerator;
            }
            if (_gpu.IsNvidia)
            {
                if (_cfg.FrameGen == "2x") return _gpu.IsNvidiaAdaOrNewer ? "dlss" : "fsr";
                return "mvfg";
            }
            return _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
        }

        private static bool HasHighPerfGpuPref(string larpExe)
        {
            try
            {
                using (RegistryKey k = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\DirectX\UserGpuPreferences"))
                {
                    if (k == null) return false;
                    string v = k.GetValue(Path.GetFullPath(larpExe)) as string;
                    return !string.IsNullOrEmpty(v) && v.IndexOf("GpuPreference=2", StringComparison.OrdinalIgnoreCase) >= 0;
                }
            }
            catch { return false; }
        }

        private void SetSetupStatusTag(Label lbl, bool? hasIssue)
        {
            if (lbl == null) return;
            if (!hasIssue.HasValue) { lbl.Tag = null; lbl.ForeColor = _pal.FgMuted; return; }
            lbl.Tag = hasIssue.Value ? "status_warn" : "status_ok";
            lbl.ForeColor = hasIssue.Value ? _pal.Warn : _pal.Ok;
        }

        private void RefreshReadiness()
        {
            var ms = NativeApi.GetMemoryStatus();
            double freeRamGb = ms.ullAvailPhys / (1024.0 * 1024.0 * 1024.0);
            _lblFactsBar.Text = string.Format("{0} ({1:F1} GB)  \u00B7  {2} Threads  \u00B7  {3}x{4} {5}Hz  \u00B7  {6:F1} GB RAM free  \u00B7  {7}",
                _gpu.Name.Replace("NVIDIA GeForce ", ""), _gpu.VramGB, _logicalCores, _nativeRes.Width, _nativeRes.Height, _nativeHz, freeRamGb, _larpRoot);

            if (_lblFgTileDesc != null) _lblFgTileDesc.Text = GetFgSummaryDesc();
            RefreshGpuTileDesc();

            string effMode = EffectiveGpuMode();
            bool isLegacyBin = effMode != "Standard";
            string larpExe = isLegacyBin ? Path.Combine(_larpRoot, @"bin\legacy\larp-legacy.exe") : ResolveStandardExe(_larpRoot);
            bool hasExe = File.Exists(larpExe);
            bool hasMeshemu = effMode != "Legacy" || File.Exists(Path.Combine(_larpRoot, @"bin\legacy\meshemu\d3d12.dll"));
            bool hasGame = !string.IsNullOrEmpty(_gameDir) && File.Exists(Path.Combine(_gameDir, "game_scarlett_master.exe"));
            bool hasDlss = HasDlssCore();
            bool hasDlssRr = HasDlssRrDll();
            bool hasDlssFg = HasDlssFg();
            bool hasStreamline = HasStreamline();
            bool hasFsr = HasFsr();
            bool hasXess = HasXessCore();
            bool hasXessFg = HasXessFg();
            bool hasMfg = HasExternalMfgDll();
            bool hasGpuPref = hasExe && HasHighPerfGpuPref(larpExe);

            if (_lblGameDirVal != null) _lblGameDirVal.Text = hasGame ? _gameDir : "Not set";
            if (_lblGpuPrefVal != null) _lblGpuPrefVal.Text = hasGpuPref ? "High-Perf (OK)" : "Default (Not set)";
            if (_lblMfgVal != null) _lblMfgVal.Text = hasMfg ? "Installed (OK)" : "Not installed";
            bool offerRrDl = CanOfferDlssRrDownload() && hasDlss;
            bool rrOnlyMissing = offerRrDl && hasDlssFg && hasStreamline;
            if (_lblUpscalerRuntimeState != null)
            {
                string dlssTag = !hasDlss ? "No"
                    : (hasDlssRr && hasDlssFg ? "OK+RR"
                    : (hasDlssFg ? (offerRrDl ? "OK/NoRR" : "OK")
                    : (hasDlssRr ? "RR/NoFG" : (offerRrDl ? "NoFG/RR" : "NoFG"))));
                _lblUpscalerRuntimeState.Text = string.Format("DLSS {0} \u00B7 FSR {1} \u00B7 XeSS {2}",
                    dlssTag,
                    hasFsr ? "OK" : "No",
                    (hasXess && hasXessFg) ? "OK" : (hasXess ? "NoFG" : "No"));
            }
            if (_btnDlDlss != null)
            {
                string dlBtnText = rrOnlyMissing ? "Download RR" : "Download DLSS";
                if (_btnDlDlss.Text != dlBtnText) { _btnDlDlss.Text = dlBtnText; _btnDlDlss.Invalidate(); }
                _toolTip.SetToolTip(_btnDlDlss, rrOnlyMissing
                    ? "Download optional nvngx_dlssd.dll (~46 MiB) for DLSS Ray Reconstruction. Already-verified DLLs are skipped."
                    : "Download SHA-256 verified DLSS SR, Ray Reconstruction (nvngx_dlssd.dll), and optional Frame Generation DLLs.");
            }
            if (_lblNvHeapVal != null)
            {
                _lblNvHeapVal.Text = !_gpu.IsNvidia ? "N/A"
                    : (_nvShaderHeapMb.HasValue
                        ? (_nvShaderHeapMb.Value >= 1024 ? _nvShaderHeapMb.Value + " MiB (OK)" : _nvShaderHeapMb.Value + " MiB (Default)")
                        : "Checking...");
            }
            if (_lblSavesVal != null)
                _lblSavesVal.Text = HasAnyFile(Path.Combine(_larpRoot, @"data\7952987A\saves")) ? "Saves present" : "Empty";
            string cacheSubDir = isLegacyBin ? @"cache\legacy" : "cache";
            bool warmCache = HasWarmPipelineCache(cacheSubDir);
            bool needsPreload = hasExe && (!warmCache || HasNeedsPreloadFlag(cacheSubDir) || NeedsExePreload(larpExe, cacheSubDir));
            if (_lblCacheVal != null)
                _lblCacheVal.Text = needsPreload ? (warmCache ? "Update needed" : "Not compiled") : "Ready (Warm)";

            bool pfMissing, pfLowCommit;
            long pfTotalPhysMb, pfCommitLimitMb, pfSizeMb;
            string pfSummary, pfHeroMsg;
            QueryPagefileStatus(out pfMissing, out pfLowCommit, out pfTotalPhysMb, out pfCommitLimitMb, out pfSizeMb, out pfSummary, out pfHeroMsg);
            if (_lblPagefileVal != null) _lblPagefileVal.Text = pfSummary;

            long freeDiskGb = GetFreeDiskGb(_larpRoot);
            _lastCheckedFreeDiskGb = freeDiskGb;
            double freeDiskExact = GetFreeDiskGbExact(_larpRoot);
            int dstorageCapPreview = ComputeDstorageCapGb(freeDiskGb);
            bool lowDiskCrit = freeDiskGb < 6;
            bool lowDiskSubopt = !lowDiskCrit && freeDiskGb < 10;
            if (!lowDiskCrit && !lowDiskSubopt) _diskSuboptPrompted = false;
            SyncDiskWatchTimer(lowDiskCrit || lowDiskSubopt);
            string rootDriveLabel = Path.GetPathRoot(Path.GetFullPath(_larpRoot));
            if (_lblDiskVal != null)
            {
                _lblDiskVal.Text = lowDiskCrit
                    ? string.Format(CultureInfo.InvariantCulture, "{0:F1} GB (Low \u2014 Free 10+ GB)", freeDiskExact)
                    : (lowDiskSubopt
                        ? string.Format(CultureInfo.InvariantCulture, "{0:F1} GB (Tight \u2014 Free 10+ GB)", freeDiskExact)
                        : string.Format(CultureInfo.InvariantCulture, "{0:F1} GB (OK \u00B7 {1} GB cache)", freeDiskExact, dstorageCapPreview));
            }

            string fgBack = EffectiveFgBackend();
            bool needDlss = string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase) && !hasDlss;
            bool needFsr = (string.Equals(_cfg.Upscaler, "fsr", StringComparison.OrdinalIgnoreCase) || fgBack == "fsr") && !hasFsr;
            bool needMfg = fgBack == "dlss-mfg" && NeedsExternalMfg() && !hasMfg;
            bool needFgDll = (fgBack == "dlss" || fgBack == "dlss-mfg") && (!hasDlssFg || (fgBack == "dlss-mfg" && NeedsExternalMfg() && !hasStreamline)); // mvfg = the layer's own FG (mvfg.rs): no vendor runtime
            bool needXess = string.Equals(_cfg.Upscaler, "xess", StringComparison.OrdinalIgnoreCase) && !hasXess;
            bool needXessFg = string.Equals(fgBack, "xess", StringComparison.OrdinalIgnoreCase) && !hasXessFg;
            bool needNvHeap = _gpu.IsNvidia && _nvShaderHeapMb.HasValue && _nvShaderHeapMb.Value < 1024;

            List<string> issueNames = new List<string>();
            if (!hasGame) issueNames.Add("Game Folder");
            if (needDlss || needFsr || needFgDll || needXess || needXessFg || needMfg)
                issueNames.Add(needDlss ? "DLSS DLL" : (needMfg ? "MFG Unlocker (winmm.dll)" : (needFgDll ? "DLSS FG DLL" : (needFsr ? "FSR DLLs" : "XeSS DLLs"))));
            if (!hasGpuPref) issueNames.Add("High-Perf GPU");
            if (needNvHeap) issueNames.Add("NVIDIA Shader Heap");
            if (pfMissing || pfLowCommit) issueNames.Add("Windows Pagefile");
            if (lowDiskCrit || lowDiskSubopt) issueNames.Add("Low Disk Space");
            if (needsPreload) issueNames.Add("Compile Shaders");
            int issues = issueNames.Count;

            SetSetupStatusTag(_lblGameDirVal, !hasGame);
            SetSetupStatusTag(_lblUpscalerRuntimeState, needDlss || needFsr || needFgDll || needXess || needXessFg || offerRrDl);
            SetSetupStatusTag(_lblMfgVal, needMfg ? (bool?)true : (hasMfg ? (bool?)false : null));
            SetSetupStatusTag(_lblGpuPrefVal, !hasGpuPref);
            SetSetupStatusTag(_lblNvHeapVal, _gpu.IsNvidia && _nvShaderHeapMb.HasValue ? (bool?)needNvHeap : null);
            SetSetupStatusTag(_lblPagefileVal, pfMissing || pfLowCommit);
            SetSetupStatusTag(_lblDiskVal, (lowDiskCrit || lowDiskSubopt) ? (bool?)true : (bool?)false);
            SetSetupStatusTag(_lblCacheVal, hasExe ? (bool?)needsPreload : null);

            if (_navSetup != null && _navSetup.BadgeCount != issues) { _navSetup.BadgeCount = issues; _navSetup.Invalidate(); }
            if (_lblSetupSummary != null)
                _lblSetupSummary.Text = issues == 0
                    ? "All recommended checks passed."
                    : string.Format("{0} setup item(s) need attention: {1}.", issues, string.Join(", ", issueNames));
            if (_btnFixAllSetup != null) _btnFixAllSetup.Enabled = issues > 0 && !_downloadingRuntimes;

            string tipText = issues == 0
                ? "All recommended setup checks passed."
                : "Needs attention:\n- " + string.Join("\n- ", issueNames) + "\n\nClick to open Setup.";
            if (_navSetup != null) _toolTip.SetToolTip(_navSetup, tipText);
            if (_lblReadinessPill != null)
            {
                _lblReadinessPill.Text = issues == 0
                    ? "\u25CF  Ready"
                    : string.Format("\u25CF  Setup ({0}): {1}{2}", issues, issueNames[0], issues > 1 ? " +" + (issues - 1) : "");
                _lblReadinessPill.Tag = issues == 0 ? "status_ok" : "status_warn";
                _lblReadinessPill.ForeColor = issues == 0 ? _pal.Ok : _pal.Warn;
                _toolTip.SetToolTip(_lblReadinessPill, tipText);
            }
            if (_pnlHeaderGpuPill != null)
            {
                _headerGpuOk = (issues == 0);
                _headerGpuText = issues == 0
                    ? FormatShortGpuName() + " \u00B7 Ready"
                    : string.Format("{0} \u00B7 Setup ({1})", FormatShortGpuName(), issues);
                _toolTip.SetToolTip(_pnlHeaderGpuPill, tipText);
                _pnlHeaderGpuPill.Invalidate();
            }

            _missingAction = "";
            if (!hasGame) { _missingAction = "game"; _btnMissingFix.Text = "Select Game Folder"; }
            else if (needDlss) { _missingAction = "dlss"; _btnMissingFix.Text = "Download DLSS"; }
            else if (string.Equals(_cfg.Upscaler, "fsr", StringComparison.OrdinalIgnoreCase) && !hasFsr) { _missingAction = "fsr"; _btnMissingFix.Text = "Download FSR"; }
            else if (needXess || needXessFg) { _missingAction = "xess"; _btnMissingFix.Text = "Download XeSS"; }
            else if (needMfg) { _missingAction = "mfg_unlocker"; _btnMissingFix.Text = "Download MFG Unlocker"; }
            else if (needFgDll) { _missingAction = "dlss_fg"; _btnMissingFix.Text = "Download DLSS FG"; }
            else if (fgBack == "fsr" && !hasFsr) { _missingAction = "fsr"; _btnMissingFix.Text = "Download FSR"; }
            else if (pfMissing) { _missingAction = "pagefile_missing"; _btnMissingFix.Text = "Fix Pagefile"; }
            else if (needNvHeap) { _missingAction = "nv_heap"; _btnMissingFix.Text = "Fix Shader Heap"; }
            else if (pfLowCommit) { _missingAction = "pagefile_low"; _btnMissingFix.Text = "Fix Pagefile"; }
            else if (!hasGpuPref) { _missingAction = "gpu_pref"; _btnMissingFix.Text = "Set High-Perf GPU"; }
            else if (lowDiskCrit || lowDiskSubopt) { _missingAction = "disk_low"; _btnMissingFix.Text = "Clean Disk Space"; }
            else if (needsPreload) { _missingAction = "preload"; }

            bool busy = _downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited);
            _btnMissingFix.Visible = !busy && !string.IsNullOrEmpty(_missingAction) && _missingAction != "preload";

            if (busy) return;
            if (!hasExe) _lblHeroStatus.Text = "Missing " + (isLegacyBin ? @"bin\legacy\larp-legacy.exe" : @"bin\larp.exe") + " in " + _larpRoot;
            else if (!hasMeshemu) _lblHeroStatus.Text = "Missing bin\\legacy\\meshemu\\d3d12.dll for Legacy GPU mode.";
            else if (_missingAction == "game") _lblHeroStatus.Text = "Select your GTA VI game folder to get started.";
            else if (_missingAction == "dlss") _lblHeroStatus.Text = "DLSS files are missing \u2014 click Download DLSS.";
            else if (_missingAction == "fsr") _lblHeroStatus.Text = "FSR files are missing \u2014 click Download FSR.";
            else if (_missingAction == "xess") _lblHeroStatus.Text = "XeSS files are missing \u2014 click Download XeSS.";
            else if (_missingAction == "mfg_unlocker") _lblHeroStatus.Text = "RTX 30/20 DLSS MFG needs MFG Unlocker \u2014 click Download MFG Unlocker.";
            else if (_missingAction == "dlss_fg") _lblHeroStatus.Text = "Frame Gen files are missing \u2014 click " + _btnMissingFix.Text + ".";
            else if (_missingAction == "pagefile_missing" || _missingAction == "pagefile_low") _lblHeroStatus.Text = pfHeroMsg;
            else if (_missingAction == "nv_heap") _lblHeroStatus.Text = "NVIDIA Shader Cache limit is too low (512 MB) \u2014 click Fix Shader Heap.";
            else if (_missingAction == "gpu_pref") _lblHeroStatus.Text = "High-Performance GPU is not set yet \u2014 click Set High-Perf GPU.";
            else if (_missingAction == "disk_low")
                _lblHeroStatus.Text = lowDiskCrit
                    ? string.Format(CultureInfo.InvariantCulture, "Disk {0} is low ({1:F1} GB free). Free 10+ GB to enable streaming cache.", rootDriveLabel, freeDiskExact)
                    : string.Format(CultureInfo.InvariantCulture, "Disk {0} is tight ({1:F1} GB free). Free 10+ GB for smoother streaming.", rootDriveLabel, freeDiskExact);
            else if (_missingAction == "preload")
                _lblHeroStatus.Text = warmCache
                    ? "New update detected \u2014 click Fast Compile Shaders before playing."
                    : "Shaders are not compiled yet \u2014 click Fast Compile Shaders before playing.";
            else if (_pendingUpdate != null) _lblHeroStatus.Text = "Update available: AMER " + _pendingUpdate.TagName + " \u2014 click Check Update in the top bar.";
            else if (offerRrDl && string.IsNullOrEmpty(_importedSaveNotice)) _lblHeroStatus.Text = "Optional: Ray Reconstruction DLL missing \u2014 click RR or Setup \u2192 " + (rrOnlyMissing ? "Download RR." : "Download DLSS.");
            else _lblHeroStatus.Text = _importedSaveNotice;
        }

        private void SyncDiskWatchTimer(bool needWatch)
        {
            if (!needWatch) { StopDiskWatchTimer(); return; }
            if (_diskWatchTimer != null) return;
            _diskWatchTimer = new System.Windows.Forms.Timer { Interval = 2500 };
            _diskWatchTimer.Tick += (s, e) =>
            {
                try
                {
                    if (IsDisposed || !IsHandleCreated) return;
                    if (GetFreeDiskGb(_larpRoot) != _lastCheckedFreeDiskGb) RefreshReadiness();
                }
                catch { }
            };
            _diskWatchTimer.Start();
        }

        private void StopDiskWatchTimer()
        {
            if (_diskWatchTimer == null) return;
            try { _diskWatchTimer.Stop(); _diskWatchTimer.Dispose(); } catch { }
            _diskWatchTimer = null;
        }

        private void FixAllRecommendedSetup()
        {
            if (_downloadingRuntimes) return;
            string larpExe = ResolveStandardExe(_larpRoot);
            string legacyExe = Path.Combine(_larpRoot, @"bin\legacy\larp-legacy.exe");
            bool hasGame = !string.IsNullOrEmpty(_gameDir) && File.Exists(Path.Combine(_gameDir, "game_scarlett_master.exe"));
            if (!hasGame) { BrowseGameFolder(); return; }
            if (File.Exists(larpExe) && !HasHighPerfGpuPref(larpExe)) EnsureHighPerfGpuSilent(larpExe);
            if (File.Exists(legacyExe) && !HasHighPerfGpuPref(legacyExe)) EnsureHighPerfGpuSilent(legacyExe);
            if (_gpu.IsNvidia && _nvShaderHeapMb.HasValue && _nvShaderHeapMb.Value < 1024) ApplyNvShaderHeap();
            bool pfMissing, pfLowCommit; long a, b, c; string d, eMsg;
            QueryPagefileStatus(out pfMissing, out pfLowCommit, out a, out b, out c, out d, out eMsg);
            if (pfMissing || pfLowCommit) ApplyPagefileFix();
            RefreshReadiness();
            if (_missingAction == "dlss" || _missingAction == "dlss_fg" || _missingAction == "mfg_unlocker" || _missingAction == "fsr" || _missingAction == "xess" || _missingAction == "disk_low") HandleMissingFixClick();
        }

        private void HandleMissingFixClick()
        {
            if (_missingAction == "game") { BrowseGameFolder(); return; }
            if (_missingAction == "dlss") { PromptAndDownloadDlss(); return; }
            if (_missingAction == "mfg_unlocker") { StartRuntimeDownload(!HasDlssCore(), !HasDlssFg() || !HasStreamline(), false, false, true); return; }
            if (_missingAction == "dlss_fg") { StartRuntimeDownload(!HasDlssCore(), true, false, false, EffectiveFgBackend() == "dlss-mfg" && NeedsExternalMfg() && !HasExternalMfgDll()); return; }
            if (_missingAction == "fsr") { StartRuntimeDownload(false, false, true, false); return; }
            if (_missingAction == "xess") { StartRuntimeDownload(false, false, false, true); return; }
            if (_missingAction == "nv_heap") { ApplyNvShaderHeap(); return; }
            if (_missingAction == "pagefile_missing" || _missingAction == "pagefile_low") { ApplyPagefileFix(); return; }
            if (_missingAction == "gpu_pref") { ApplyWindowsHighPerfGpuPref(); return; }
            if (_missingAction == "disk_low") { OpenDiskCleanupHelper(); return; }
            if (_missingAction == "preload") { LaunchGame(true); return; }
        }

        private void OpenDiskCleanupHelper()
        {
            try
            {
                string rootDrive = Path.GetPathRoot(Path.GetFullPath(_larpRoot));
                string driveLetter = (!string.IsNullOrEmpty(rootDrive) && char.IsLetter(rootDrive[0]))
                    ? rootDrive[0].ToString() : "C";
                Process.Start(new ProcessStartInfo("cleanmgr.exe", "/d " + driveLetter) { UseShellExecute = true });
            }
            catch
            {
                try { Process.Start("explorer.exe", Path.GetPathRoot(Path.GetFullPath(_larpRoot))); } catch { }
            }
        }

        private void PromptAndDownloadDlss()
        {
            if (_downloadingRuntimes) return;
            bool needFg = !HasDlssFg() || !HasStreamline();
            if (!needFg) { StartRuntimeDownload(true, false, false); return; }
            DialogResult dr = MessageBox.Show(
                "Include NVIDIA DLSS Frame Generation (Streamline SDK 2.14.16)?\n\n" +
                "Yes = DLSS SR + Ray Reconstruction (nvngx_dlssd.dll) + Frame Generation (~367 MB)\n" +
                "No = DLSS SR + Ray Reconstruction only (~104 MB)",
                "AMER — Download DLSS",
                MessageBoxButtons.YesNoCancel,
                MessageBoxIcon.Question);
            if (dr == DialogResult.Cancel) return;
            StartRuntimeDownload(true, dr == DialogResult.Yes, false, false, dr == DialogResult.Yes && NeedsExternalMfg() && !HasExternalMfgDll());
        }

        private void ApplyVramToggle(string tier, bool enabled)
        {
            string target = enabled ? tier : "Off";
            ApplyVramModeChange(target);
        }

        private void Apply4GbGraphicsPresetToIni(bool enable)
        {
            var updates = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            updates["texture_detail"] = enable ? "2 levels down" : "default";
            updates["crowd_density"] = enable ? "50%" : "default";
            updates["traffic_density"] = enable ? "50%" : "default";
            updates["directional_shadow_quality"] = enable ? "medium" : "default";
            updates["shadow_soft_shadows"] = enable ? "low" : "default";
            updates["local_shadow_quality"] = enable ? "low" : "default";
            updates["global_illumination_quality"] = "default";
            updates["reflection_quality"] = enable ? "low" : "default";
            updates["bvh_quality"] = enable ? "low" : "default";
            updates["rt_lod_light_shadows"] = enable ? "off" : "default";
            updates["volumetrics_quality"] = "default";
            updates["water_quality"] = "default";
            updates["particle_quality"] = enable ? "low" : "default";
            updates["grass_lod"] = enable ? "0.5" : "default";
            updates["object_detail_distance"] = enable ? "0.5" : "default";
            updates["hair_gpu_memory_budget"] = enable ? "low" : "default";
            updates["people_texture_limit"] = enable ? "low" : "default";
            updates["people_props_texture_limit"] = enable ? "low" : "default";
            updates["vehicle_texture_limit"] = enable ? "low" : "default";
            updates["weapon_texture_limit"] = enable ? "low" : "default";
            updates["vehicle_hd_count"] = enable ? "1" : "default";
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), updates);
        }

        private void Apply6GbGraphicsPresetToIni(bool enable)
        {
            var updates = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            updates["directional_shadow_quality"] = enable ? "medium" : "default";
            updates["particle_quality"] = enable ? "low" : "default";
            updates["grass_lod"] = enable ? "0.5" : "default";
            updates["object_detail_distance"] = enable ? "0.75" : "default";
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), updates);
        }

        private void ApplyVramModeChange(string mode)
        {
            string prevEff = EffectiveVramMode();
            string newEff = prevEff;
            _loadingUi = true;
            try
            {
                _cfg.VramMode = LauncherConfig.NormalizeVramMode(mode);
                newEff = EffectiveVramMode();
                _cfg.Optimize6GbVram = (newEff == "6 GB");
                if (newEff != "Off" && prevEff == "Off")
                {
                    // Remember current values so switching back to Off can restore them.
                    _cfg.Pre6GbConsole = _cfg.Console;
                    _cfg.Pre6GbStreamBudget = _cfg.StreamBudget;
                    _cfg.Pre6GbUpscalerScale = _cfg.UpscalerScale;
                }
                if (newEff == "4 GB" || newEff == "6 GB")
                {
                    _cfg.Console = "series-s";
                    _cfg.StreamBudget = "Auto";
                    // Only lower the render scale; never raise a scale the user already set lower.
                    double sc = ParseScale(_cfg.UpscalerScale);
                    if (sc <= 0.0 || sc > 0.5001) _cfg.UpscalerScale = "0.50";
                }
                else if (newEff == "8 GB")
                {
                    // 8 GB gets ZERO 6 GB tuners: preserve Quality scale (0.667) or user's chosen scale;
                    // never force scale down to 0.58/0.50.
                    _cfg.Console = "series-s";
                    _cfg.StreamBudget = "Auto";
                    double sc = ParseScale(_cfg.UpscalerScale);
                    if (sc <= 0.0) _cfg.UpscalerScale = "0.667";
                }
                else if (prevEff != "Off")
                {
                    _cfg.Console = !string.IsNullOrEmpty(_cfg.Pre6GbConsole)
                        ? _cfg.Pre6GbConsole
                        : (_gpu.IsLowVram ? "series-s" : "series-x");
                    _cfg.StreamBudget = !string.IsNullOrEmpty(_cfg.Pre6GbStreamBudget) ? _cfg.Pre6GbStreamBudget : "Auto";
                    _cfg.UpscalerScale = !string.IsNullOrEmpty(_cfg.Pre6GbUpscalerScale) ? _cfg.Pre6GbUpscalerScale : "0.667";
                    _cfg.Pre6GbConsole = "";
                    _cfg.Pre6GbStreamBudget = "";
                    _cfg.Pre6GbUpscalerScale = "";
                }
                if (_qVramSeg != null)
                {
                    _qVramSeg.SelectedValue = (newEff == "4 GB") ? "4GB" : (newEff == "6 GB") ? "6GB" : (newEff == "8 GB") ? "8GB" : "Off";
                }
                if (_qOpt4Gb != null) _qOpt4Gb.Checked = (newEff == "4 GB");
                if (_qOpt6Gb != null) _qOpt6Gb.Checked = (newEff == "6 GB");
                if (_qOpt8Gb != null) _qOpt8Gb.Checked = (newEff == "8 GB");
                if (_tgOpt4Gb != null) _tgOpt4Gb.Checked = (newEff == "4 GB");
                if (_tgOpt6Gb != null) _tgOpt6Gb.Checked = (newEff == "6 GB");
                if (_tgOpt8Gb != null) _tgOpt8Gb.Checked = (newEff == "8 GB");
                if (_qConsole != null) _qConsole.SelectedValue = string.Equals(_cfg.Console, "series-x", StringComparison.OrdinalIgnoreCase) ? "Series X" : "Series S";
                if (_segConsole != null) _segConsole.SelectedValue = _cfg.Console;
                if (_ddStreamBudget != null) _ddStreamBudget.SelectedValue = _cfg.StreamBudget;
                if (_qScale != null) _qScale.SelectedValue = _cfg.UpscalerScale;
                if (_ddScale != null) _ddScale.SelectedValue = _cfg.UpscalerScale;
                RefreshGpuTileDesc();
            }
            finally { _loadingUi = false; }
            if (prevEff == "4 GB" && newEff != "4 GB")
            {
                Apply4GbGraphicsPresetToIni(false);
            }
            else if (prevEff == "6 GB" && newEff != "6 GB")
            {
                Apply6GbGraphicsPresetToIni(false);
            }
            if (newEff == "4 GB")
            {
                Apply4GbGraphicsPresetToIni(true);
                _cfg.Preset4GbVersion = LauncherConfig.CurrentPreset4GbVersion;
            }
            else if (newEff == "6 GB")
            {
                Apply6GbGraphicsPresetToIni(true);
            }
            if (prevEff != newEff)
            {
                LoadIniRows();
                RefreshPresetButtons();
            }
            SaveConfigSilent();
            RefreshReadiness();
        }

        private void SaveConfigSilent() { try { _cfg.Save(_configPath); } catch { } }

        // ====================================================================
        // Launch Engine (Silent Universal Best Practices Under the Hood)
        // ====================================================================
        private void LaunchGame(bool precompile, bool withMods = false)
        {
            if (_downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited)) return;

            string effMode = EffectiveGpuMode();
            bool isLegacyBin = effMode != "Standard";
            string larpExe = isLegacyBin ? Path.Combine(_larpRoot, @"bin\legacy\larp-legacy.exe") : ResolveStandardExe(_larpRoot);
            if (!File.Exists(larpExe)) { MessageBox.Show((isLegacyBin ? @"bin\legacy\larp-legacy.exe" : @"bin\AmerAsli.exe / bin\larp.exe") + " not found in " + _larpRoot, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error); return; }

            string legacyDir = Path.Combine(_larpRoot, @"bin\legacy");
            string legacyD3d12 = Path.Combine(legacyDir, "d3d12.dll");
            if (effMode == "Legacy")
            {
                string meshProxy = Path.Combine(legacyDir, @"meshemu\d3d12.dll");
                if (!File.Exists(meshProxy))
                {
                    MessageBox.Show("Legacy GPU mode requires bin\\legacy\\meshemu\\d3d12.dll, which was not found.", "AMER — Legacy GPU Mode", MessageBoxButtons.OK, MessageBoxIcon.Error);
                    return;
                }
                try { File.Copy(meshProxy, legacyD3d12, true); }
                catch (Exception ex)
                {
                    MessageBox.Show("Failed to activate mesh-shader proxy bin\\legacy\\d3d12.dll:\n" + ex.Message, "AMER — Legacy GPU Mode", MessageBoxButtons.OK, MessageBoxIcon.Error);
                    return;
                }
            }
            else if (effMode == "No-RT")
            {
                if (File.Exists(legacyD3d12))
                {
                    try { File.Delete(legacyD3d12); }
                    catch (Exception ex)
                    {
                        MessageBox.Show("Failed to clear bin\\legacy\\d3d12.dll for No-RT GPU mode:\n" + ex.Message, "AMER — No-RT GPU Mode", MessageBoxButtons.OK, MessageBoxIcon.Error);
                        return;
                    }
                }
            }

            string gameExe = string.IsNullOrEmpty(_gameDir) ? "" : Path.Combine(_gameDir, "game_scarlett_master.exe");
            if (!File.Exists(gameExe)) { BrowseGameFolder(); return; }

            RefreshReadiness();
            if (!precompile && (_missingAction == "dlss" || _missingAction == "fsr" || _missingAction == "dlss_fg" || _missingAction == "xess"))
            {
                string missingVendor = _missingAction == "fsr" ? "AMD FSR" : (_missingAction == "xess" ? "Intel XeSS" : "NVIDIA DLSS");
                DialogResult dr = MessageBox.Show(
                    "Required " + missingVendor + " DLLs are missing in bin\\.\n" +
                    "Download official SHA-256 verified DLLs now?\n\n" +
                    "Yes = Download now\nNo = Launch anyway",
                    "AMER",
                    MessageBoxButtons.YesNoCancel,
                    MessageBoxIcon.Warning);
                if (dr == DialogResult.Cancel) return;
                if (dr == DialogResult.Yes) { HandleMissingFixClick(); return; }
            }
            else if (!precompile && _missingAction == "nv_heap")
            {
                DialogResult dr = MessageBox.Show(
                    "NVIDIA Shader Heap is at the 512 MiB driver default, which can cause 0x887A0005 Device Lost crashes.\n" +
                    "Raise it for AMER now (1 Admin UAC prompt)?\n\n" +
                    "Yes = Fix now\nNo = Launch anyway",
                    "AMER — NVIDIA Shader Heap",
                    MessageBoxButtons.YesNoCancel,
                    MessageBoxIcon.Warning);
                if (dr == DialogResult.Cancel) return;
                if (dr == DialogResult.Yes) { ApplyNvShaderHeap(); }
            }
            else if (!precompile && (_missingAction == "pagefile_missing" || (_missingAction == "pagefile_low" && !_pagefilePrompted)))
            {
                bool isMissing = _missingAction == "pagefile_missing";
                _pagefilePrompted = true;
                var msCheck = NativeApi.GetMemoryStatus();
                long physMb = (long)(msCheck.ullTotalPhys >> 20);
                long commitMb = (long)(msCheck.ullTotalPageFile >> 20);
                if (isMissing || physMb <= 13312)
                {
                    DialogResult dr = MessageBox.Show(
                        (isMissing
                            ? "No Windows Paging File is active. AMER needs virtual memory commit headroom and will crash or freeze without a pagefile.\n\n"
                            : string.Format("Your PC has {0:F1} GB RAM and a {1:F1} GB Windows commit limit. Low commit headroom (< 28 GB) can cause shader-compile stalls or OOM.\n\n", physMb / 1024.0, commitMb / 1024.0)) +
                        "Configure a 24–32 GB Windows Paging File now (1 Admin UAC prompt; restart required afterwards)?\n\n" +
                        "Yes = Fix Pagefile\nNo = Launch anyway",
                        "AMER — Windows Paging File",
                        MessageBoxButtons.YesNoCancel,
                        MessageBoxIcon.Warning);
                    if (dr == DialogResult.Cancel) return;
                    if (dr == DialogResult.Yes) { ApplyPagefileFix(); }
                }
            }

            string cacheSubDir = isLegacyBin ? @"cache\legacy" : "cache";
            string srDir = isLegacyBin ? Path.Combine(_larpRoot, @"bin\legacy\shader-replace") : ResolveStandardShaderReplaceDir(_larpRoot, larpExe);
            InvalidateWarmManifestIfShaderReplaceChanged(srDir, cacheSubDir);
            bool needExePre = NeedsExePreload(larpExe, cacheSubDir);
            if (!precompile && (!HasWarmPipelineCache(cacheSubDir) || HasNeedsPreloadFlag(cacheSubDir) || needExePre))
            {
                DialogResult drShader = MessageBox.Show(
                    (needExePre
                        ? "A new update was detected \u2014 shaders should be compiled first.\n\n"
                        : "Shaders are not compiled yet.\n\n") +
                    "Playing without compiling can cause heavy stuttering.\n" +
                    "Compiling runs in the background, then the game starts automatically.\n\n" +
                    "Yes = Compile & Play (Recommended)\nNo = Play anyway\nCancel = Back",
                    "AMER \u2014 Compile Shaders",
                    MessageBoxButtons.YesNoCancel,
                    MessageBoxIcon.Warning);
                if (drShader == DialogResult.Cancel) return;
                if (drShader == DialogResult.Yes) { LaunchGame(true, withMods); if (_activeKind == "preload" && _activeProc != null) { _playAfterPreload = true; _playModsAfterPreload = withMods; } return; }
            }

            if (!CheckFreeRamBeforeLaunch(precompile)) return;

            long freeGbPre = GetFreeDiskGb(_larpRoot);
            if (!precompile && freeGbPre < 6)
            {
                double freeExactPre = GetFreeDiskGbExact(_larpRoot);
                string rootDrive = Path.GetPathRoot(Path.GetFullPath(_larpRoot));
                DialogResult drDisk = MessageBox.Show(
                    string.Format(CultureInfo.InvariantCulture,
                        "Drive {0} only has {1:F1} GB free.\n\n" +
                        "Streaming cache is OFF, which can cause stuttering.\n" +
                        "Free up at least 10 GB for smooth gameplay.\n\n" +
                        "Yes = Play anyway\nNo = Clean Disk Space\nCancel = Back",
                        rootDrive, freeExactPre),
                    "AMER \u2014 Low Disk Space",
                    MessageBoxButtons.YesNoCancel,
                    MessageBoxIcon.Warning);
                if (drDisk == DialogResult.No) { OpenDiskCleanupHelper(); return; }
                if (drDisk != DialogResult.Yes) return;
            }
            else if (!precompile && freeGbPre < 10 && !_diskSuboptPrompted)
            {
                _diskSuboptPrompted = true;
                double freeExactPre = GetFreeDiskGbExact(_larpRoot);
                string rootDrive = Path.GetPathRoot(Path.GetFullPath(_larpRoot));
                int capPre = ComputeDstorageCapGb(freeGbPre);
                DialogResult drDisk = MessageBox.Show(
                    string.Format(CultureInfo.InvariantCulture,
                        "Drive {0} only has {1:F1} GB free.\n\n" +
                        "Streaming cache is limited to {2} GB.\n" +
                        "Free up at least 10 GB for smoother city loading.\n\n" +
                        "Yes = Play anyway\nNo = Clean Disk Space\nCancel = Back",
                        rootDrive, freeExactPre, capPre),
                    "AMER \u2014 Low Disk Space",
                    MessageBoxButtons.YesNoCancel,
                    MessageBoxIcon.Warning);
                if (drDisk == DialogResult.No) { OpenDiskCleanupHelper(); return; }
                if (drDisk != DialogResult.Yes) return;
            }

            foreach (string sub in new[] { cacheSubDir, cacheSubDir + @"\pipelines", "data", "logs", "mods" })
                Directory.CreateDirectory(Path.Combine(_larpRoot, sub));

            // Ensure High-Perf GPU preference silently for the selected binary (no Admin needed)
            EnsureHighPerfGpuSilent(larpExe);
            EnsurePipelineSeedAndSync(cacheSubDir);
            TrimDrawnPipelines(cacheSubDir);

            Dictionary<string, string> env = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            List<string> args = new List<string>();
            string res = (_cfg.Resolution == "Auto" || string.IsNullOrEmpty(_cfg.Resolution))
                ? string.Format("{0}x{1}", _nativeRes.Width, _nativeRes.Height) : _cfg.Resolution;

            env["LARP_GAME_DIR"] = _gameDir;
            env["LARP_CACHE_DIR"] = Path.Combine(_larpRoot, cacheSubDir);
            env["LARP_DATA_DIR"] = Path.Combine(_larpRoot, "data");
            env["LARP_DLSS_PATH"] = Path.Combine(_larpRoot, @"bin\dlss");
            env["LARP_FSR_PATH"] = Path.Combine(_larpRoot, @"bin\fsr");
            env["LARP_STREAMLINE_DIR"] = Path.Combine(_larpRoot, @"bin\streamline");
            env["LARP_SDL_PATH"] = Path.Combine(_larpRoot, "bin");
            if (Directory.Exists(srDir)) env["LARP_SHADER_REPLACE"] = srDir;
            env["LARP_RESOLUTION"] = res;

            long freeGb = GetFreeDiskGb(_larpRoot);
            int dstorageCap = ComputeDstorageCapGb(freeGb);
            env["MIMALLOC_PURGE_DELAY"] = "10";
            env["LARP_DSTORAGE_CACHE_GB"] = dstorageCap.ToString(CultureInfo.InvariantCulture);
            env["LARP_DSTORAGE_WORKERS"] = ComputeDstorageWorkers(_logicalCores).ToString(CultureInfo.InvariantCulture);
            env["LARP_DSTORAGE_STAGING_MB"] = "32";
            env["LARP_KEEP_WORLD_LOAD"] = "1";
            env["LARP_XMA_PRIORITY"] = "1";
            env["LARP_TITLE_WATCHDOG"] = "0";
            env["LARP_SEND_AS_PREPARED"] = "0";
            env["LARP_HOST_FLOAT"] = "1";
            env["LARP_DRIVER_CACHE_QUIET"] = "1";
            env["LARP_ASYNC_RESIDENT"] = "1";
            env["LARP_DEFER_BARRIERS"] = "0";
            env["LARP_THIN_EARLY_PRIORITY"] = "0";
            env["LARP_PSO_LRU"] = "0";
            string effVram = EffectiveVramMode();
            if (effVram == "4 GB" || effVram == "6 GB")
            {
                // 4 GB / 6 GB toggle ON: automatically enable Tier-A RT/BVH tuner + half-res 1080p UI.
                // On < 5 GiB GPUs, AmerAsli.exe also auto-activates its native 4 GB VRAM tier.
                env["LARP_TIER_A_TUNE"] = "1";
                env["LARP_EXTREME_TUNE"] = "0";
                env["LARP_UI_HALF"] = "1";
            }
            else if (effVram == "8 GB")
            {
                // 8 GB: ZERO 6 GB RT/BVH tuners (1200m BVH, full stock visuals) while keeping
                // native kept-mips cache, cardmem.rs elastic cap (6400 MiB), and output-aware
                // UI_HALF (auto-halves 4K UI to 1080p ONLY when output <= 1080p; 1440p/4K/UW stay 4K).
                env["LARP_PONGO_RT_TUNE"] = "0";
                env["LARP_TIER_A_TUNE"] = "0";
                env["LARP_EXTREME_TUNE"] = "0";
                env["LARP_UI_HALF"] = "1";
            }
            else
            {
                // 12 GB+ / Off: ZERO tuners at all, pure stock/Series X visuals.
                env["LARP_PONGO_RT_TUNE"] = "0";
                env["LARP_TIER_A_TUNE"] = "0";
                env["LARP_EXTREME_TUNE"] = "0";
                env["LARP_UI_HALF"] = "0";
            }
            bool enableMods = !precompile && withMods;
            if (!enableMods) env["LARP_NO_MODS"] = "1";
            if (!string.IsNullOrWhiteSpace(_cfg.ModHostName)) env["LARP_HOST_NAME"] = _cfg.ModHostName.Trim();
            if (!string.IsNullOrWhiteSpace(_cfg.DisabledMods))
                env["LARP_MODS_DISABLED"] = _cfg.DisabledMods;
            string ownedEnv = _cfg.BuildOwnedEnv();
            if (!string.IsNullOrEmpty(ownedEnv)) env["LARP_OWNED"] = ownedEnv;
            if (_cfg.StrictTiledAlias) env["LARP_TILED_STRICT_ALIAS"] = "1";
            bool rage9Boost = (effVram == "4 GB" || effVram == "6 GB" || _cfg.FpsBoost);
            env["LARP_RT_ICB_TUNE"] = rage9Boost ? "1" : "0";
            env["LARP_RTGI_RAY_BUDGET"] = rage9Boost ? "0.80" : "0";
            env["LARP_VOL_RAYMARCH_LOW"] = rage9Boost ? "1" : "0";
            env["LARP_ALPHA_TRANS_LOW"] = rage9Boost ? "1" : "0";
            env["LARP_DYNAMIC_GUARD"] = _cfg.FpsBoost ? "1" : "0";
            if (_cfg.HdrOutput) env["LARP_HDR"] = "1";
            if (_cfg.NoTearing) env["LARP_NO_TEARING"] = "1";
            if (_cfg.Trainer) env["LARP_TRAINER"] = "1";

            int af;
            if (int.TryParse(_cfg.ForceAf, out af) && af > 0) env["LARP_FORCE_AF"] = af.ToString(CultureInfo.InvariantCulture);

            env["LARP_PROMPTS"] = _cfg.Prompts;
            if (!_cfg.DualSense) { env["LARP_DUALSENSE"] = "0"; env["LARP_DS_TRIGGERS"] = "0"; env["LARP_DS_HAPTICS"] = "0"; }
            else { env["LARP_DS_TRIGGERS"] = "1"; env["LARP_DS_HAPTICS"] = "1"; string sdlOff = Path.Combine(_larpRoot, @"bin\sdl-off"); try { Directory.CreateDirectory(sdlOff); string stray = Path.Combine(sdlOff, "SDL3.dll"); if (File.Exists(stray)) File.Delete(stray); } catch { } env["LARP_SDL_PATH"] = sdlOff; } // SDL3 found = SDL owns pads and the HID PlayStation reader (adaptive triggers, light bar) never runs (gameinput.rs:1085)

            env["LARP_DISPLAY_MODE"] = _cfg.DisplayMode;
            if (_cfg.DisplayMode == "borderless") env["LARP_BORDERLESS_EXACT"] = "1";
            string effUpscaler = (!_gpu.IsNvidia && string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase)) ? "fsr" : _cfg.Upscaler;
            env["LARP_UPSCALER"] = effUpscaler;
            env["LARP_XESS_PATH"] = Path.Combine(_larpRoot, @"bin\xess");
            env["LARP_DITTOSR_PATH"] = Path.Combine(_larpRoot, @"bin\dittosr");
            env["LARP_SHARPENING"] = _cfg.Sharpening == "off" ? "0" : _cfg.Sharpening;
            string effReflex = "off";
            if (_gpu.IsNvidia)
            {
                effReflex = string.Equals(_cfg.Reflex, "Auto", StringComparison.OrdinalIgnoreCase)
                    ? (_cfg.FrameGen != "off" ? "on" : "off")
                    : _cfg.Reflex;
            }
            env["LARP_REFLEX"] = effReflex;
            if (_gpu.IsNvidia && effUpscaler == "dlss" && _cfg.DlssPreset != "Default")
                env["LARP_DLSS_PRESET"] = _cfg.DlssPreset;
            bool rrActive = _gpu.IsNvidia && !_gpu.IsGtx16 && !_gpu.IsLegacyNoMesh && IsEffectiveRtOn() && effUpscaler == "dlss" && _cfg.DlssRr && HasDlssRrDll();
            if (rrActive)
            {
                env["LARP_RR"] = "1";
                env["LARP_RR_PRESET"] = string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset;
            }
            else
            {
                env["LARP_RR"] = "0";
            }
            // Keep settings.ini aligned with launcher RR toggle so ASKED_OVERRIDE never conflicts with LARP_RR.
            var rrIniSync = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            rrIniSync["ray_reconstruction"] = rrActive ? "on" : "default";
            if (rrActive) rrIniSync["rr_preset"] = env["LARP_RR_PRESET"];
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), rrIniSync);
            if (effUpscaler != "off") env["LARP_UPSCALER_SCALE"] = _cfg.UpscalerScale;
            else if (_cfg.UpscalerScale != "1.00") env["LARP_RENDER_SCALE"] = _cfg.UpscalerScale;

            if (isLegacyBin)
            {
                env["LARP_RT_MISS"] = "1";
                env["LARP_AMBIENT"] = "0.65";
                env["LARP_AMBIENT_ONCE"] = "0";
                env["LARP_AMBIENT_ASIDE"] = "1";
                env["LARP_RAYMISS_KEEP"] = "0";
                env["LARP_SKIP_PIPELINES"] = "f22a76fcb967ee59,b58eb3ca6ee46427,f607780aa8e502d0,3592426e3e9142d8,6d7fe7745ab9c6d8";
                env["LARP_AMBIENT_SPECULAR"] = "0.25,0";
                env["LARP_AMBIENT_SPECULAR_BOUND"] = "1";
                env["LARP_AMBIENT_REFLECTION"] = "0.35";
                env["LARP_AMBIENT_CHROMA_SCRUB"] = "1";
                env["LARP_AMBIENT_AIR"] = "0.8";
            }

            env["LARP_FRAME_RATE"] = string.Equals(_cfg.FpsCap, "Uncap", StringComparison.OrdinalIgnoreCase) ? "240" : _cfg.FpsCap;
            env["LARP_FRAME_GENERATION"] = _cfg.FrameGen;
            if (_cfg.FrameGen != "off")
            {
                string fgBack = EffectiveFgBackend();
                if (!_gpu.IsNvidia && (fgBack == "dlss" || fgBack == "dlss-mfg"))
                    fgBack = _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
                env["LARP_FRAME_GENERATOR"] = fgBack;
                // Explicitly select FG backend so menu_style.ini's fg_backend=streamline
                // can NEVER hijack MVFG (2x-6x), FSR (2x), Ditto, XeSS, or RTX 40/50 NGX DLSS MFG (3x-6x).
                env["LARP_FG_BACKEND"] = (fgBack == "dlss" && _gpu.IsNvidia && _cfg.FrameGen == "2x") ? "streamline" : "ngx";
                // Keep dedicated present queue NVIDIA-only even with FG ON (prevents AMD Adrenalin stalls).
                env["LARP_PRESENT_QUEUE"] = _gpu.IsNvidia ? "1" : "0";
                if (fgBack == "mvfg") env["LARP_FG_TURN_RESET"] = "8";
                if (string.Equals(fgBack, "xess", StringComparison.OrdinalIgnoreCase))
                {
                    env["LARP_XESS_FG"] = _cfg.FrameGen.TrimEnd('x', 'X');
                    if (_cfg.FrameGen != "2x") env["LARP_MFG_UNLOCKER"] = "1";
                }
                if (_cfg.FrameGen != "2x" && (fgBack == "dlss" || fgBack == "dlss-mfg")) env["LARP_MFG_UNLOCKER"] = "1"; // mfg.rs only patches nvngx_dlssg
                if (fgBack == "dlss-mfg")
                {
                    // RTX 40/50: DLSS FG over NGX with larp's built-in unlocker (log: "ngx_mfg_gate patched").
                    // RTX 30/20: Universal MFG Unlocker (bin\mfg\winmm.dll) via Streamline; sync Streamline DLLs into bin\dlss\ to prevent 0xBAD00004.
                    env["LARP_FRAME_GENERATOR"] = "dlss";
                    env["LARP_MFG_UNLOCKER"] = "1";
                    env["LARP_FG_BACKEND"] = "ngx";
                    if (effReflex == "off") env["LARP_REFLEX"] = "on";
                    if (NeedsExternalMfg() && HasExternalMfgDll())
                    {
                        string slSrcDir = Path.Combine(_larpRoot, @"bin\streamline");
                        string dlssDir = Path.Combine(_larpRoot, @"bin\dlss");
                        string[] slDlls = new[] { "sl.interposer.dll", "sl.common.dll", "sl.dlss_g.dll", "sl.reflex.dll", "sl.pcl.dll" };
                        try
                        {
                            Directory.CreateDirectory(dlssDir);
                            foreach (string dll in slDlls)
                            {
                                string srcDll = Path.Combine(slSrcDir, dll);
                                string dstDll = Path.Combine(dlssDir, dll);
                                if (File.Exists(srcDll) && !File.Exists(dstDll)) File.Copy(srcDll, dstDll, false);
                            }
                        }
                        catch { }
                        env["LARP_STREAMLINE_DIR"] = dlssDir;
                        env["LARP_FG_BACKEND"] = "streamline";
                    }
                }
            }
            else
            {
                env["LARP_FG_BACKEND"] = "ngx";
                env["LARP_PRESENT_QUEUE"] = _gpu.IsNvidia ? "1" : "0";
            }

            args.Add("run");
            args.Add("\"" + gameExe + "\"");
            args.Add("--console");
            args.Add(_cfg.Console);
            args.Add("--execute");
            // Let cardmem.rs elastic_cap_for() manage the 8 GB safety headroom
            // (min(budget - 384 MiB, 6400 MiB)) without cramping f.target() via --card-budget.

            int streamMb;
            if (_cfg.StreamBudget != "Auto" && int.TryParse(_cfg.StreamBudget, out streamMb) && streamMb > 0)
            { args.Add("--stream-budget"); args.Add(streamMb.ToString(CultureInfo.InvariantCulture)); }

            if (_cfg.SkipIntro) { args.Add("--"); args.Add("-skipToIIS"); }

            _playAfterPreload = false;
            _playModsAfterPreload = false;
            _preloadTotal = 0;
            _activeCacheSubDir = cacheSubDir;
            _activeExePath = larpExe;
            _preloadFlagPath = Path.Combine(_larpRoot, cacheSubDir + @"\pipelines\amer-needs-preload.flag");
            if (precompile)
            {
                env["LARP_PRELOAD"] = "1";
                env["LARP_CORES"] = "free";
                env["LARP_PIPELINE_HOLD_PRIORITY"] = "normal";
                env["LARP_PRELOAD_FLUSH_S"] = "120";
                var msPre = NativeApi.GetMemoryStatus();
                long ramGb = (long)(msPre.ullTotalPhys >> 30);
                long availCommitGb = (long)(msPre.ullAvailPageFile >> 30);
                double freePhysGb = msPre.ullAvailPhys / (1024.0 * 1024.0 * 1024.0);
                int maxPreload = ramGb <= 12
                    ? ((availCommitGb >= 14 && freePhysGb >= 6.0) ? 6 : 4)
                    : (ramGb <= 16
                        ? ((availCommitGb >= 12 && freePhysGb >= 6.5) ? 12 : 8)
                        : 16);
                env["LARP_PRELOAD_THREADS"] = Math.Max(2, Math.Min(maxPreload, _logicalCores - 2)).ToString(CultureInfo.InvariantCulture);
            }

            string argLine = string.Join(" ", args);
            string logDir = Path.Combine(_larpRoot, "logs");
            _activeLogPath = Path.Combine(logDir, "play.log");
            _activeArchivePath = Path.Combine(logDir, string.Format("play-{0}.log", DateTime.Now.ToString("yyyyMMdd-HHmmss")));

            bool useTemp60 = _cfg.Force60Hz && !precompile;
            if (_cfg.AfterLaunch == "close" && !precompile && !useTemp60)
            {
                ProcessStartInfo dpsi = new ProcessStartInfo { FileName = "cmd.exe", Arguments = string.Format("/c \"\"{0}\" {1} > \"{2}\" 2>&1\"", larpExe, argLine, _activeLogPath), WorkingDirectory = _larpRoot, UseShellExecute = false, CreateNoWindow = true };
                ScrubAndSetEnv(dpsi, env);
                Process.Start(dpsi);
                Application.Exit();
                return;
            }

            _switchedTo60 = false;
            if (useTemp60)
            {
                _origHz = NativeApi.GetCurrentHz();
                if (_origHz > 65 && NativeApi.SetTempHz(60)) _switchedTo60 = true;
            }

            try
            {
                _txtConsole.Clear();
                _logWriter = new StreamWriter(_activeLogPath, false, new UTF8Encoding(false)) { AutoFlush = true };
                ProcessStartInfo psi = new ProcessStartInfo { FileName = larpExe, Arguments = argLine, WorkingDirectory = _larpRoot, UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
                ScrubAndSetEnv(psi, env);

                _activeKind = precompile ? "preload" : "play";
                _activeProc = new Process { StartInfo = psi, EnableRaisingEvents = true };
                _activeProc.OutputDataReceived += OnProcessOutput;
                _activeProc.ErrorDataReceived += OnProcessOutput;
                _activeProc.Exited += OnProcessExited;
                _activeProc.Start();
                _activeProc.BeginOutputReadLine();
                _activeProc.BeginErrorReadLine();

                SetRunningUiState(true, precompile);
                if (precompile) StartHidingPreloadWindow();
                if (_cfg.AfterLaunch == "minimize" && !precompile) { WindowState = FormWindowState.Minimized; NativeApi.TrimWorkingSet(); }
            }
            catch (Exception ex)
            {
                RestoreDisplayIfSwitched(); CloseLogWriter();
                MessageBox.Show("Failed to launch:\n" + ex.Message, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private static readonly HashSet<string> AmericasMIgnoredEnvKeys = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
        {
            "LARP_GAME_DIR",
            "LARP_DATA_DIR",
            "LARP_CACHE_DIR",
            "LARP_FRAME_RATE",
            "LARP_DLSS_PATH",
            "LARP_FSR_PATH",
            "LARP_MODS_DIR",
            "LARP_MP",
            "LARP_LMB_MELEE",
            "LARP_SERIES_S",
            "LARP_PROMPTS",
            "LARP_DS_TRIGGERS"
        };

        private static string TomlEscape(string s)
        {
            if (string.IsNullOrEmpty(s)) return "";
            return s.Replace("\\", "\\\\").Replace("\"", "\\\"");
        }

        private string BuildAmericasMHostsTomlContent()
        {
            string effMode = EffectiveGpuMode();
            bool isLegacyBin = effMode != "Standard";
            string larpExe = isLegacyBin ? Path.Combine(_larpRoot, @"bin\legacy\larp-legacy.exe") : ResolveStandardExe(_larpRoot);
            string exeName = isLegacyBin ? "larp-legacy.exe" : "larp.exe";
            string srDir = isLegacyBin ? Path.Combine(_larpRoot, @"bin\legacy\shader-replace") : ResolveStandardShaderReplaceDir(_larpRoot, larpExe);

            Dictionary<string, string> env = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            string res = (_cfg.Resolution == "Auto" || string.IsNullOrEmpty(_cfg.Resolution))
                ? string.Format("{0}x{1}", _nativeRes.Width, _nativeRes.Height) : _cfg.Resolution;

            env["LARP_STREAMLINE_DIR"] = Path.Combine(_larpRoot, @"bin\streamline");
            env["LARP_SDL_PATH"] = _cfg.DualSense ? Path.Combine(_larpRoot, @"bin\sdl-off") : Path.Combine(_larpRoot, "bin");
            if (Directory.Exists(srDir)) env["LARP_SHADER_REPLACE"] = srDir;
            env["LARP_RESOLUTION"] = res;

            long freeGb = GetFreeDiskGb(_larpRoot);
            int dstorageCap = ComputeDstorageCapGb(freeGb);
            env["LARP_DSTORAGE_CACHE_GB"] = dstorageCap.ToString(CultureInfo.InvariantCulture);
            env["LARP_DSTORAGE_WORKERS"] = ComputeDstorageWorkers(_logicalCores).ToString(CultureInfo.InvariantCulture);
            env["LARP_DSTORAGE_STAGING_MB"] = "32";
            env["LARP_KEEP_WORLD_LOAD"] = "1";
            env["LARP_XMA_PRIORITY"] = "1";
            env["LARP_TITLE_WATCHDOG"] = "0";
            env["LARP_SEND_AS_PREPARED"] = "0";
            env["LARP_HOST_FLOAT"] = "1";
            env["LARP_DRIVER_CACHE_QUIET"] = "1";
            env["LARP_ASYNC_RESIDENT"] = "1";
            env["LARP_DEFER_BARRIERS"] = "0";
            env["LARP_THIN_EARLY_PRIORITY"] = "0";
            env["LARP_PSO_LRU"] = "0";

            string effVram = EffectiveVramMode();
            if (effVram == "4 GB" || effVram == "6 GB")
            {
                env["LARP_TIER_A_TUNE"] = "1";
                env["LARP_EXTREME_TUNE"] = "0";
                env["LARP_UI_HALF"] = "1";
            }
            else if (effVram == "8 GB")
            {
                env["LARP_PONGO_RT_TUNE"] = "0";
                env["LARP_TIER_A_TUNE"] = "0";
                env["LARP_EXTREME_TUNE"] = "0";
                env["LARP_UI_HALF"] = "1";
            }
            else
            {
                env["LARP_PONGO_RT_TUNE"] = "0";
                env["LARP_TIER_A_TUNE"] = "0";
                env["LARP_EXTREME_TUNE"] = "0";
                env["LARP_UI_HALF"] = "0";
            }

            if (!_cfg.ModsEnabled) env["LARP_NO_MODS"] = "1";
            if (!string.IsNullOrWhiteSpace(_cfg.ModHostName)) env["LARP_HOST_NAME"] = _cfg.ModHostName.Trim();
            if (!string.IsNullOrWhiteSpace(_cfg.DisabledMods)) env["LARP_MODS_DISABLED"] = _cfg.DisabledMods;
            string ownedEnv = _cfg.BuildOwnedEnv();
            if (!string.IsNullOrEmpty(ownedEnv)) env["LARP_OWNED"] = ownedEnv;
            if (_cfg.StrictTiledAlias) env["LARP_TILED_STRICT_ALIAS"] = "1";
            bool rage9Boost = (effVram == "4 GB" || effVram == "6 GB" || _cfg.FpsBoost);
            env["LARP_RT_ICB_TUNE"] = rage9Boost ? "1" : "0";
            env["LARP_RTGI_RAY_BUDGET"] = rage9Boost ? "0.80" : "0";
            env["LARP_VOL_RAYMARCH_LOW"] = rage9Boost ? "1" : "0";
            env["LARP_ALPHA_TRANS_LOW"] = rage9Boost ? "1" : "0";
            env["LARP_DYNAMIC_GUARD"] = _cfg.FpsBoost ? "1" : "0";
            if (_cfg.HdrOutput) env["LARP_HDR"] = "1";
            if (_cfg.NoTearing) env["LARP_NO_TEARING"] = "1";
            if (_cfg.Trainer) env["LARP_TRAINER"] = "1";

            int af;
            if (int.TryParse(_cfg.ForceAf, out af) && af > 0) env["LARP_FORCE_AF"] = af.ToString(CultureInfo.InvariantCulture);

            if (!_cfg.DualSense) { env["LARP_DUALSENSE"] = "0"; env["LARP_DS_HAPTICS"] = "0"; }
            else { env["LARP_DS_HAPTICS"] = "1"; }

            env["LARP_DISPLAY_MODE"] = _cfg.DisplayMode;
            if (_cfg.DisplayMode == "borderless") env["LARP_BORDERLESS_EXACT"] = "1";

            string effUpscaler = (!_gpu.IsNvidia && string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase)) ? "fsr" : _cfg.Upscaler;
            env["LARP_UPSCALER"] = effUpscaler;
            env["LARP_XESS_PATH"] = Path.Combine(_larpRoot, @"bin\xess");
            env["LARP_DITTOSR_PATH"] = Path.Combine(_larpRoot, @"bin\dittosr");
            env["LARP_SHARPENING"] = _cfg.Sharpening == "off" ? "0" : _cfg.Sharpening;

            string effReflex = "off";
            if (_gpu.IsNvidia)
            {
                effReflex = string.Equals(_cfg.Reflex, "Auto", StringComparison.OrdinalIgnoreCase)
                    ? (_cfg.FrameGen != "off" ? "on" : "off")
                    : _cfg.Reflex;
            }
            env["LARP_REFLEX"] = effReflex;
            if (_gpu.IsNvidia && effUpscaler == "dlss" && _cfg.DlssPreset != "Default")
                env["LARP_DLSS_PRESET"] = _cfg.DlssPreset;

            bool rrActive = _gpu.IsNvidia && !_gpu.IsGtx16 && !_gpu.IsLegacyNoMesh && IsEffectiveRtOn() && effUpscaler == "dlss" && _cfg.DlssRr && HasDlssRrDll();
            if (rrActive)
            {
                env["LARP_RR"] = "1";
                env["LARP_RR_PRESET"] = string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset;
            }
            else
            {
                env["LARP_RR"] = "0";
            }

            if (effUpscaler != "off") env["LARP_UPSCALER_SCALE"] = _cfg.UpscalerScale;
            else if (_cfg.UpscalerScale != "1.00") env["LARP_RENDER_SCALE"] = _cfg.UpscalerScale;

            if (isLegacyBin)
            {
                env["LARP_RT_MISS"] = "1";
                env["LARP_AMBIENT"] = "0.65";
                env["LARP_AMBIENT_ONCE"] = "0";
                env["LARP_AMBIENT_ASIDE"] = "1";
                env["LARP_RAYMISS_KEEP"] = "0";
                env["LARP_SKIP_PIPELINES"] = "f22a76fcb967ee59,b58eb3ca6ee46427,f607780aa8e502d0,3592426e3e9142d8,6d7fe7745ab9c6d8";
                env["LARP_AMBIENT_SPECULAR"] = "0.25,0";
                env["LARP_AMBIENT_SPECULAR_BOUND"] = "1";
                env["LARP_AMBIENT_REFLECTION"] = "0.35";
                env["LARP_AMBIENT_CHROMA_SCRUB"] = "1";
                env["LARP_AMBIENT_AIR"] = "0.8";
            }

            env["LARP_FRAME_GENERATION"] = _cfg.FrameGen;
            if (_cfg.FrameGen != "off")
            {
                string fgBack = EffectiveFgBackend();
                if (!_gpu.IsNvidia && (fgBack == "dlss" || fgBack == "dlss-mfg"))
                    fgBack = _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
                env["LARP_FRAME_GENERATOR"] = fgBack;
                env["LARP_FG_BACKEND"] = (fgBack == "dlss" && _gpu.IsNvidia && _cfg.FrameGen == "2x") ? "streamline" : "ngx";
                env["LARP_PRESENT_QUEUE"] = _gpu.IsNvidia ? "1" : "0";
                if (fgBack == "mvfg") env["LARP_FG_TURN_RESET"] = "8";
                if (string.Equals(fgBack, "xess", StringComparison.OrdinalIgnoreCase))
                {
                    env["LARP_XESS_FG"] = _cfg.FrameGen.TrimEnd('x', 'X');
                    if (_cfg.FrameGen != "2x") env["LARP_MFG_UNLOCKER"] = "1";
                }
                if (_cfg.FrameGen != "2x" && (fgBack == "dlss" || fgBack == "dlss-mfg")) env["LARP_MFG_UNLOCKER"] = "1";
                if (fgBack == "dlss-mfg")
                {
                    env["LARP_FRAME_GENERATOR"] = "dlss";
                    env["LARP_MFG_UNLOCKER"] = "1";
                    env["LARP_FG_BACKEND"] = "ngx";
                    if (effReflex == "off") env["LARP_REFLEX"] = "on";
                    if (NeedsExternalMfg() && HasExternalMfgDll())
                    {
                        env["LARP_STREAMLINE_DIR"] = Path.Combine(_larpRoot, @"bin\dlss");
                        env["LARP_FG_BACKEND"] = "streamline";
                    }
                }
            }
            else
            {
                env["LARP_FG_BACKEND"] = "ngx";
                env["LARP_PRESENT_QUEUE"] = _gpu.IsNvidia ? "1" : "0";
            }

            List<string> launchArgs = new List<string> { "run", "{game_exe}", "--console", _cfg.Console, "--execute" };
            int streamMb;
            if (_cfg.StreamBudget != "Auto" && int.TryParse(_cfg.StreamBudget, out streamMb) && streamMb > 0)
            {
                launchArgs.Add("--stream-budget");
                launchArgs.Add(streamMb.ToString(CultureInfo.InvariantCulture));
            }
            if (_cfg.SkipIntro)
            {
                launchArgs.Add("--");
                launchArgs.Add("-skipToIIS");
            }

            List<string> extraEnv = new List<string>();
            foreach (KeyValuePair<string, string> kv in env.OrderBy(k => k.Key, StringComparer.OrdinalIgnoreCase))
            {
                if (!kv.Key.StartsWith("LARP_", StringComparison.OrdinalIgnoreCase)) continue;
                if (AmericasMIgnoredEnvKeys.Contains(kv.Key)) continue;
                extraEnv.Add(kv.Key + "=" + kv.Value);
            }

            StringBuilder sb = new StringBuilder();
            sb.AppendLine("[[host]]");
            sb.AppendLine("name = \"larp\"");
            sb.AppendLine("exe = \"" + TomlEscape(exeName) + "\"");
            sb.AppendLine("env_prefix = \"LARP\"");
            sb.Append("launch_args = [");
            for (int i = 0; i < launchArgs.Count; i++)
            {
                if (i > 0) sb.Append(", ");
                sb.Append("\"").Append(TomlEscape(launchArgs[i])).Append("\"");
            }
            sb.AppendLine("]");
            sb.Append("extra_env = [");
            for (int i = 0; i < extraEnv.Count; i++)
            {
                if (i > 0) sb.Append(", ");
                sb.Append("\"").Append(TomlEscape(extraEnv[i])).Append("\"");
            }
            sb.AppendLine("]");
            return sb.ToString();
        }

        private void ExportAmericasMHostsToml()
        {
            string targetPath = Path.Combine(_larpRoot, "americasm-hosts.toml");
            if (File.Exists(targetPath))
            {
                DialogResult dr = MessageBox.Show(
                    this,
                    "americasm-hosts.toml already exists in:\n" + _larpRoot + "\n\nOverwrite it with your current AMER settings?",
                    "AMER — Export AmericasM Config",
                    MessageBoxButtons.YesNo,
                    MessageBoxIcon.Question);
                if (dr != DialogResult.Yes) return;
            }

            try
            {
                string content = BuildAmericasMHostsTomlContent();
                File.WriteAllText(targetPath, content, new UTF8Encoding(false));
                MessageBox.Show(
                    this,
                    "Exported AmericasM host config to:\n" + targetPath + "\n\nAmericasM will now launch larp.exe with your current AMER settings while keeping AmericasM's own multiplayer variables intact.",
                    "AMER — Export AmericasM Config",
                    MessageBoxButtons.OK,
                    MessageBoxIcon.Information);
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, "Failed to write americasm-hosts.toml:\n" + ex.Message, "AMER — Export AmericasM Config", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private static void ScrubAndSetEnv(ProcessStartInfo psi, Dictionary<string, string> env)
        {
            List<string> rm = new List<string>();
            foreach (string k in psi.EnvironmentVariables.Keys)
                if (k.StartsWith("LARP_", StringComparison.OrdinalIgnoreCase) || k.Equals("MIMALLOC_PURGE_DELAY", StringComparison.OrdinalIgnoreCase)) rm.Add(k);
            foreach (string k in rm) psi.EnvironmentVariables.Remove(k);
            foreach (var kv in env) psi.EnvironmentVariables[kv.Key] = kv.Value;
        }

        private static readonly Regex RxPreloadQueued = new Regex(@"earlier runs are queued.*?\bqueued=(\d+)", RegexOptions.Compiled);
        private static readonly Regex RxPreloadBeingMade = new Regex(@"\((\d+) being made\)", RegexOptions.Compiled);

        private void OnProcessOutput(object sender, DataReceivedEventArgs e)
        {
            if (e.Data == null) return;
            string line = e.Data;
            lock (_logLock) { if (_logWriter != null) { try { _logWriter.WriteLine(line); } catch { } } }
            if (IsHandleCreated && !IsDisposed)
            {
                try
                {
                    BeginInvoke(new Action(() =>
                    {
                        if (_txtConsole.TextLength > 180000) _txtConsole.Text = _txtConsole.Text.Substring(_txtConsole.TextLength - 90000);
                        _txtConsole.AppendText(line + Environment.NewLine);
                        if (_activeKind == "preload")
                        {
                            long n;
                            Match q = RxPreloadQueued.Match(line);
                            if (q.Success && long.TryParse(q.Groups[1].Value, out n) && n > 0) _preloadTotal = n;
                            Match b = RxPreloadBeingMade.Match(line);
                            if (b.Success && long.TryParse(b.Groups[1].Value, out n))
                            {
                                if (n > _preloadTotal) _preloadTotal = n;
                                if (_preloadTotal > 0)
                                {
                                    long done = Math.Max(0, _preloadTotal - n);
                                    int pct = (int)Math.Max(0, Math.Min(100, (done * 100L) / _preloadTotal));
                                    if (_progPreload.Style != ProgressBarStyle.Continuous) _progPreload.Style = ProgressBarStyle.Continuous;
                                    _progPreload.Value = pct;
                                    _lblPreloadStat.Text = string.Format("{0:N0} / {1:N0} ({2}%)", done, _preloadTotal, pct);
                                }
                            }
                        }
                    }));
                }
                catch { }
            }
        }

        internal static bool ShouldClearPreloadFlag(string endedKind, int exitCode, bool hasWarmCache)
        {
            if (endedKind == "preload") return exitCode == 0;
            return endedKind == "play" && exitCode == 0 && hasWarmCache;
        }

        private void OnProcessExited(object sender, EventArgs e)
        {
            int code = -1;
            try { if (_activeProc != null) code = _activeProc.ExitCode; } catch { }
            CloseLogWriter();
            try { if (File.Exists(_activeLogPath) && !string.IsNullOrEmpty(_activeArchivePath)) File.Copy(_activeLogPath, _activeArchivePath, true); } catch { }
            RestoreDisplayIfSwitched();
            if (IsHandleCreated && !IsDisposed)
            {
                try
                {
                    string endedKind = _activeKind;
                    BeginInvoke(new Action(() =>
                    {
                        StopHidingPreloadWindow();
                        bool preloadOk = endedKind == "preload" && code == 0;
                        bool warmNow = !string.IsNullOrEmpty(_activeCacheSubDir) && HasWarmPipelineCache(_activeCacheSubDir);
                        if (ShouldClearPreloadFlag(endedKind, code, warmNow))
                        {
                            if (!string.IsNullOrEmpty(_preloadFlagPath)) { try { if (File.Exists(_preloadFlagPath)) File.Delete(_preloadFlagPath); } catch { } }
                            if (!string.IsNullOrEmpty(_activeExePath) && !string.IsNullOrEmpty(_activeCacheSubDir))
                                SaveExePreloadStamp(_activeExePath, _activeCacheSubDir);
                        }
                        bool playNext = preloadOk && _playAfterPreload;
                        bool playModsNext = _playModsAfterPreload;
                        _playAfterPreload = false; _playModsAfterPreload = false; _preloadFlagPath = null; _activeCacheSubDir = null; _activeExePath = null;
                        Process endedProc = _activeProc;
                        _activeProc = null;
                        try { if (endedProc != null) endedProc.Dispose(); } catch { }
                        SetRunningUiState(false, false);
                        if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
                        LoadIniRows();
                        RefreshReadiness();
                        if (code != 0) _lblHeroStatus.Text = string.Format("Exited with code {0} (see Logs)", code);
                        if (playNext) LaunchGame(false, playModsNext);
                    }));
                }
                catch { }
            }
        }

        private void SetRunningUiState(bool running, bool precompile)
        {
            _btnPlay.Enabled = !running;
            _btnPlay.Visible = !running;
            if (_btnPlayMods != null) { _btnPlayMods.Enabled = !running; _btnPlayMods.Visible = !running; }
            _btnPreload.Enabled = !running;
            _btnStop.Visible = running;
            if (running) _btnStop.BringToFront();
            _progPreload.Visible = running && precompile;
            _lblPreloadStat.Visible = running && precompile;
            if (running)
            {
                _progPreload.Style = precompile ? ProgressBarStyle.Marquee : ProgressBarStyle.Continuous;
                if (precompile) _progPreload.MarqueeAnimationSpeed = 28;
                _progPreload.Value = 0;
                _lblPreloadStat.Text = precompile ? "Preparing..." : "";
                _lblHeroStatus.Text = precompile ? "Compiling shaders in background..." : "Running...";
            }
            else
            {
                _progPreload.Style = ProgressBarStyle.Continuous;
                _progPreload.Value = 0;
            }
        }

        private void StartHidingPreloadWindow()
        {
            StopHidingPreloadWindow();
            _hideTimer = new System.Windows.Forms.Timer { Interval = 100 };
            _hideTimer.Tick += (s, e) =>
            {
                try
                {
                    if (_activeProc == null || _activeProc.HasExited || _activeKind != "preload") { StopHidingPreloadWindow(); return; }
                    NativeApi.HideProcessWindows(_activeProc.Id);
                }
                catch { }
            };
            _hideTimer.Start();
        }

        private void StopHidingPreloadWindow()
        {
            if (_hideTimer == null) return;
            try { _hideTimer.Stop(); _hideTimer.Dispose(); } catch { }
            _hideTimer = null;
        }

        private bool HasNeedsPreloadFlag(string cacheSubDir)
        {
            try { return File.Exists(Path.Combine(_larpRoot, cacheSubDir + @"\pipelines\amer-needs-preload.flag")); }
            catch { return false; }
        }

        private static string ComputeExeStamp(string exePath)
        {
            try
            {
                if (string.IsNullOrEmpty(exePath) || !File.Exists(exePath)) return "";
                FileInfo fi = new FileInfo(exePath);
                return string.Format(CultureInfo.InvariantCulture, "{0}|{1}", fi.Length, fi.LastWriteTimeUtc.Ticks);
            }
            catch { return ""; }
        }

        private bool NeedsExePreload(string exePath, string cacheSubDir)
        {
            try
            {
                string current = ComputeExeStamp(exePath);
                if (string.IsNullOrEmpty(current)) return false;
                string stampPath = Path.Combine(_larpRoot, cacheSubDir + @"\exe-preload.stamp");
                if (!File.Exists(stampPath))
                {
                    if (HasWarmPipelineCache(cacheSubDir)) SaveExePreloadStamp(exePath, cacheSubDir);
                    return false;
                }
                string prev = File.ReadAllText(stampPath, Encoding.UTF8).Trim();
                return !string.Equals(prev, current, StringComparison.Ordinal);
            }
            catch { return false; }
        }

        private void SaveExePreloadStamp(string exePath, string cacheSubDir)
        {
            try
            {
                string current = ComputeExeStamp(exePath);
                if (string.IsNullOrEmpty(current)) return;
                string cacheDir = Path.Combine(_larpRoot, cacheSubDir);
                Directory.CreateDirectory(cacheDir);
                File.WriteAllText(Path.Combine(cacheDir, "exe-preload.stamp"), current, new UTF8Encoding(false));
            }
            catch { }
        }

        private void StopActiveProcess() { _playAfterPreload = false; _playModsAfterPreload = false; try { if (_activeProc != null && !_activeProc.HasExited) _activeProc.Kill(); } catch { } }
        private void CloseLogWriter() { lock (_logLock) { if (_logWriter != null) { try { _logWriter.Flush(); _logWriter.Dispose(); } catch { } _logWriter = null; } } }
        private void RestoreDisplayIfSwitched() { if (!_switchedTo60) return; _switchedTo60 = false; try { if (_origHz > 0) NativeApi.SetTempHz((uint)_origHz); else NativeApi.RestoreDefaultHz(); } catch { } }

        private static void EnsureHighPerfGpuSilent(string larpExe)
        {
            try
            {
                using (RegistryKey k = Registry.CurrentUser.CreateSubKey(@"Software\Microsoft\DirectX\UserGpuPreferences"))
                    k.SetValue(Path.GetFullPath(larpExe), "GpuPreference=2;SwapEffectUpgradeEnable=1;", RegistryValueKind.String);
            }
            catch { }
        }

        private void ApplyWindowsHighPerfGpuPref()
        {
            string stdExe = ResolveStandardExe(_larpRoot);
            if (File.Exists(stdExe)) EnsureHighPerfGpuSilent(stdExe);
            string baseExe = Path.Combine(_larpRoot, @"bin\larp.exe");
            if (File.Exists(baseExe) && !string.Equals(stdExe, baseExe, StringComparison.OrdinalIgnoreCase)) EnsureHighPerfGpuSilent(baseExe);
            string legacyExe = Path.Combine(_larpRoot, @"bin\legacy\larp-legacy.exe");
            if (File.Exists(legacyExe)) EnsureHighPerfGpuSilent(legacyExe);
            RefreshReadiness();
            MessageBox.Show("Windows High-Performance GPU preference applied for AMER binaries.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information);
        }

        private void StartNvHeapCheckAsync()
        {
            if (!_gpu.IsNvidia) return;
            Thread t = new Thread(() =>
            {
                int? mb = QueryNvShaderHeapSync();
                if (!IsHandleCreated || IsDisposed) return;
                try
                {
                    BeginInvoke(new Action(() =>
                    {
                        _nvShaderHeapMb = mb;
                        RefreshReadiness();
                    }));
                }
                catch { }
            }) { IsBackground = true };
            t.Start();
        }

        private int? QueryNvShaderHeapSync()
        {
            string larpExe = ResolveStandardExe(_larpRoot);
            if (!_gpu.IsNvidia || !File.Exists(larpExe)) return null;
            try
            {
                ProcessStartInfo psi = new ProcessStartInfo
                {
                    FileName = larpExe,
                    Arguments = "nv-profile",
                    WorkingDirectory = _larpRoot,
                    UseShellExecute = false,
                    CreateNoWindow = true,
                    RedirectStandardOutput = true,
                    RedirectStandardError = true
                };
                using (Process p = Process.Start(psi))
                {
                    string stdout = p.StandardOutput.ReadToEnd();
                    p.WaitForExit(3000);
                    Match m = Regex.Match(stdout, @"shader heap\s+(\d+)\s+MiB", RegexOptions.IgnoreCase);
                    if (m.Success)
                    {
                        int parsed;
                        if (int.TryParse(m.Groups[1].Value, out parsed)) return parsed;
                    }
                    if (stdout.IndexOf("not set", StringComparison.OrdinalIgnoreCase) >= 0 || stdout.IndexOf("512 MiB", StringComparison.OrdinalIgnoreCase) >= 0)
                        return 512;
                }
            }
            catch { }
            return null;
        }

        private void ApplyNvShaderHeap()
        {
            if (!_gpu.IsNvidia) return;
            string larpExe = ResolveStandardExe(_larpRoot);
            if (!File.Exists(larpExe)) { MessageBox.Show("bin\\AmerAsli.exe / bin\\larp.exe not found.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error); return; }

            int targetMb = _gpu.IsMidOrLowVram ? 1024 : 2048;
            try
            {
                ProcessStartInfo psi = new ProcessStartInfo
                {
                    FileName = larpExe,
                    Arguments = "nv-profile --mb " + targetMb.ToString(CultureInfo.InvariantCulture),
                    WorkingDirectory = _larpRoot,
                    UseShellExecute = true,
                    Verb = "runas",
                    WindowStyle = ProcessWindowStyle.Hidden
                };
                using (Process p = Process.Start(psi))
                {
                    if (p != null) p.WaitForExit(15000);
                }
            }
            catch (System.ComponentModel.Win32Exception ex)
            {
                if (ex.NativeErrorCode == 1223) return; // User cancelled UAC
                MessageBox.Show("Failed to set NVIDIA Shader Heap:\n" + ex.Message, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }
            catch (Exception ex)
            {
                MessageBox.Show("Failed to set NVIDIA Shader Heap:\n" + ex.Message, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }

            _nvShaderHeapMb = QueryNvShaderHeapSync();
            RefreshReadiness();
            if (_nvShaderHeapMb.HasValue && _nvShaderHeapMb.Value >= 1024)
                MessageBox.Show(string.Format("NVIDIA Shader Heap set to {0} MiB for AMER.", _nvShaderHeapMb.Value), "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information);
            else
                MessageBox.Show("NVIDIA Shader Heap was not updated. Please ensure you accepted the Administrator prompt.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Warning);
        }

        private bool HasWarmPipelineCache(string cacheSubDir)
        {
            try
            {
                string pipeDir = Path.Combine(_larpRoot, cacheSubDir + @"\pipelines");
                if (!Directory.Exists(pipeDir)) return false;
                if (!File.Exists(Path.Combine(pipeDir, "created-pipelines.bin"))) return false;
                foreach (string blobDir in Directory.EnumerateDirectories(pipeDir, "blobs-*"))
                {
                    foreach (string mf in Directory.EnumerateFiles(blobDir, "warm-manifest-v1*.bin"))
                    {
                        if (new FileInfo(mf).Length > 0) return true;
                    }
                    string pack0 = Path.Combine(blobDir, "pack-0.amri");
                    if (File.Exists(pack0) && new FileInfo(pack0).Length > 0) return true;
                    if (Directory.EnumerateDirectories(blobDir).Take(16).Count() >= 16) return true;
                }
            }
            catch { }
            return false;
        }

        private bool CheckFreeRamBeforeLaunch(bool precompile)
        {
            while (true)
            {
                var ms = NativeApi.GetMemoryStatus();
                double totalPhysGb = ms.ullTotalPhys / (1024.0 * 1024.0 * 1024.0);
                double freeRamGb = ms.ullAvailPhys / (1024.0 * 1024.0 * 1024.0);
                double availCommitGb = ms.ullAvailPageFile / (1024.0 * 1024.0 * 1024.0);

                bool isSmallRam = totalPhysGb <= 13.0;
                double minFreeRamGb = precompile ? (isSmallRam ? 6.5 : 10.0) : (isSmallRam ? 6.0 : 9.0);
                double minAvailCommitGb = precompile ? (isSmallRam ? 12.0 : 14.0) : 10.0;

                if (freeRamGb >= minFreeRamGb && availCommitGb >= minAvailCommitGb)
                    return true;

                string topApps = GetTopMemoryAppsText(5);
                DialogResult dr = ShowLowRamDialog(precompile, totalPhysGb, freeRamGb, minFreeRamGb, availCommitGb, minAvailCommitGb, topApps);
                if (dr == DialogResult.Ignore) return true;
                if (dr != DialogResult.Retry) return false;
                RefreshReadiness();
            }
        }

        private static string GetTopMemoryAppsText(int maxItems)
        {
            HashSet<string> sys = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
            {
                "Idle", "System", "Registry", "Memory Compression", "smss", "csrss",
                "wininit", "services", "lsass", "svchost", "dwm", "fontdrvhost",
                "sihost", "ctfmon", "taskhostw", "SearchIndexer", "SecurityHealthService",
                "MsMpEng", "NisSrv", "audiodg", "spoolsv", "WmiPrvSE", "AmerLauncher"
            };
            Dictionary<string, long> memByName = new Dictionary<string, long>(StringComparer.OrdinalIgnoreCase);
            Dictionary<string, int> countByName = new Dictionary<string, int>(StringComparer.OrdinalIgnoreCase);
            try
            {
                Process[] procs = Process.GetProcesses();
                for (int i = 0; i < procs.Length; i++)
                {
                    Process p = procs[i];
                    try
                    {
                        string name = p.ProcessName;
                        if (string.IsNullOrEmpty(name) || sys.Contains(name)) continue;
                        long ws = p.WorkingSet64;
                        if (ws <= 0) continue;
                        long prevMem;
                        memByName[name] = (memByName.TryGetValue(name, out prevMem) ? prevMem : 0L) + ws;
                        int prevCnt;
                        countByName[name] = (countByName.TryGetValue(name, out prevCnt) ? prevCnt : 0) + 1;
                    }
                    catch { }
                    finally
                    {
                        try { p.Dispose(); } catch { }
                    }
                }
            }
            catch { }

            List<KeyValuePair<string, long>> top = memByName
                .Where(kv => kv.Value >= (100L << 20))
                .OrderByDescending(kv => kv.Value)
                .Take(maxItems)
                .ToList();

            if (top.Count == 0)
                return "  (No large background apps detected above 100 MB)";

            StringBuilder sb = new StringBuilder();
            for (int i = 0; i < top.Count; i++)
            {
                string n = top[i].Key;
                double mb = top[i].Value / (1024.0 * 1024.0);
                int cnt = countByName.ContainsKey(n) ? countByName[n] : 1;
                if (i > 0) sb.AppendLine();
                if (cnt > 1)
                    sb.AppendFormat(CultureInfo.InvariantCulture, "  \u2022  {0} ({1} proc): {2:N0} MB", n, cnt, mb);
                else
                    sb.AppendFormat(CultureInfo.InvariantCulture, "  \u2022  {0}: {1:N0} MB", n, mb);
            }
            return sb.ToString();
        }

        private DialogResult ShowLowRamDialog(bool precompile, double totalPhysGb, double freeRamGb, double minFreeRamGb, double availCommitGb, double minAvailCommitGb, string topApps)
        {
            string actionName = precompile ? "Compile Shaders" : "Play GTA VI";
            string msg = string.Format(
                CultureInfo.InvariantCulture,
                "Free system memory is low before {0}:\n" +
                "  \u2022  Free RAM: {1:F1} / {2:F1} GB  (recommended >= {3:F1} GB)\n" +
                "  \u2022  Available commit: {4:F1} GB  (recommended >= {5:F1} GB)\n\n" +
                "Low free RAM can trigger Windows paging, heavy shader-compile slowdowns, or stutters.\n\n" +
                "Heaviest running apps (close these first if possible):\n{6}",
                actionName, freeRamGb, totalPhysGb, minFreeRamGb, availCommitGb, minAvailCommitGb, topApps);

            using (Form dlg = new Form
            {
                Text = "AMER — Low Free RAM Warning",
                FormBorderStyle = FormBorderStyle.FixedDialog,
                StartPosition = FormStartPosition.CenterParent,
                MaximizeBox = false,
                MinimizeBox = false,
                ClientSize = new Size(490, 290),
                BackColor = _pal.BgElevated,
                ForeColor = _pal.Fg,
                Font = new Font("Segoe UI", 9.0f)
            })
            {
                dlg.HandleCreated += (s, e) => NativeApi.SetTitleBarTheme(dlg.Handle, _pal.IsDark);
                Label lbl = new Label
                {
                    Text = msg,
                    UseMnemonic = false,
                    Location = new Point(18, 16),
                    Size = new Size(454, 212),
                    ForeColor = _pal.Fg
                };
                Button btnRetry = new Button
                {
                    Text = "Check Again",
                    DialogResult = DialogResult.Retry,
                    Location = new Point(18, 240),
                    Size = new Size(124, 34),
                    FlatStyle = FlatStyle.Flat,
                    BackColor = _pal.Accent,
                    ForeColor = _pal.AccentFg
                };
                btnRetry.FlatAppearance.BorderSize = 0;
                Button btnAnyway = new Button
                {
                    Text = "Launch Anyway",
                    DialogResult = DialogResult.Ignore,
                    Location = new Point(230, 240),
                    Size = new Size(134, 34),
                    FlatStyle = FlatStyle.Flat,
                    BackColor = _pal.Surface,
                    ForeColor = _pal.Fg
                };
                btnAnyway.FlatAppearance.BorderColor = _pal.Border;
                Button btnCancel = new Button
                {
                    Text = "Cancel",
                    DialogResult = DialogResult.Cancel,
                    Location = new Point(374, 240),
                    Size = new Size(98, 34),
                    FlatStyle = FlatStyle.Flat,
                    BackColor = _pal.Surface,
                    ForeColor = _pal.Fg
                };
                btnCancel.FlatAppearance.BorderColor = _pal.Border;
                dlg.Controls.AddRange(new Control[] { lbl, btnRetry, btnAnyway, btnCancel });
                dlg.AcceptButton = btnRetry;
                dlg.CancelButton = btnCancel;
                return dlg.ShowDialog(this);
            }
        }

        private static void QueryPagefileStatus(out bool missing, out bool lowCommit, out long totalPhysMb, out long commitLimitMb, out long pageFileMb, out string summary, out string heroMsg)
        {
            var ms = NativeApi.GetMemoryStatus();
            totalPhysMb = (long)(ms.ullTotalPhys >> 20);
            commitLimitMb = (long)(ms.ullTotalPageFile >> 20);
            pageFileMb = Math.Max(0L, commitLimitMb - totalPhysMb);

            bool hasExistingReg = false;
            try
            {
                using (RegistryKey k = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management"))
                {
                    if (k != null)
                    {
                        string[] ex = k.GetValue("ExistingPageFiles") as string[];
                        if (ex != null && ex.Any(s => !string.IsNullOrWhiteSpace(s))) hasExistingReg = true;
                    }
                }
            }
            catch { hasExistingReg = pageFileMb >= 1024; }

            missing = !hasExistingReg || pageFileMb < 1024;
            lowCommit = !missing && ((totalPhysMb <= 17408 && commitLimitMb < 28672) || commitLimitMb < 24576);

            double pfGb = pageFileMb / 1024.0;
            double commitGb = commitLimitMb / 1024.0;
            if (missing)
            {
                summary = "Missing! (0 GB)";
                heroMsg = "No Windows Paging File detected (causes OOM crashes/stalls) — click Fix Pagefile.";
            }
            else if (lowCommit)
            {
                summary = string.Format(CultureInfo.InvariantCulture, "Low ({0:F0}G PF / {1:F0}G)", pfGb, commitGb);
                heroMsg = string.Format(CultureInfo.InvariantCulture, "Low Windows Pagefile / Commit Limit ({0:F0} GB) — click Fix Pagefile (24-32 GB recommended).", commitGb);
            }
            else
            {
                summary = string.Format(CultureInfo.InvariantCulture, "{0:F0}G PF / {1:F0}G OK", pfGb, commitGb);
                heroMsg = "";
            }
        }

        private void ApplyPagefileFix()
        {
            DriveInfo bestDrive = null;
            try
            {
                string larpDriveRoot = Path.GetPathRoot(_larpRoot) ?? "";
                var fixedDrives = DriveInfo.GetDrives().Where(d => d.DriveType == DriveType.Fixed && d.IsReady).ToList();
                bestDrive = fixedDrives.FirstOrDefault(d => string.Equals(d.Name, larpDriveRoot, StringComparison.OrdinalIgnoreCase) && d.AvailableFreeSpace >= 38L * 1024 * 1024 * 1024)
                    ?? fixedDrives.OrderByDescending(d => d.AvailableFreeSpace).FirstOrDefault();
            }
            catch { }

            if (bestDrive == null)
            {
                MessageBox.Show("Could not detect a ready local drive for pagefile.sys.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }

            long freeGb = bestDrive.AvailableFreeSpace / (1024L * 1024L * 1024L);
            int initMb = freeGb >= 40 ? 24576 : (freeGb >= 28 ? 16384 : 0);
            int maxMb  = freeGb >= 40 ? 32768 : (freeGb >= 28 ? 24576 : 0);
            if (initMb == 0)
            {
                MessageBox.Show(string.Format("Drive {0} only has {1} GB free (at least 28 GB free is recommended for a 16-24 GB pagefile).", bestDrive.Name, freeGb),
                    "AMER — Windows Paging File", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }

            string pfPath = bestDrive.Name.TrimEnd('\\') + "\\pagefile.sys";
            DialogResult confirm = MessageBox.Show(
                string.Format("Configure Windows Paging File on {0} ({1}–{2} MB; {3} GB free)?\n\nRequires 1 Administrator UAC prompt and a Windows restart afterwards to take effect.",
                    pfPath, initMb, maxMb, freeGb),
                "AMER — Fix Windows Paging File",
                MessageBoxButtons.YesNo,
                MessageBoxIcon.Question);
            if (confirm != DialogResult.Yes) return;

            string psScript = string.Format(CultureInfo.InvariantCulture,
                "$ErrorActionPreference='Stop'; " +
                "$cs=Get-CimInstance Win32_ComputerSystem; " +
                "if($cs.AutomaticManagedPagefile){{ Set-CimInstance -InputObject $cs -Property @{{AutomaticManagedPagefile=$false}} }}; " +
                "Get-CimInstance Win32_PageFileSetting -ErrorAction SilentlyContinue | Remove-CimInstance -ErrorAction SilentlyContinue; " +
                "New-CimInstance -ClassName Win32_PageFileSetting -Property @{{Name='{0}';InitialSize={1};MaximumSize={2}}} | Out-Null",
                pfPath.Replace("'", "''"), initMb, maxMb);
            string encoded = Convert.ToBase64String(Encoding.Unicode.GetBytes(psScript));

            try
            {
                ProcessStartInfo psi = new ProcessStartInfo
                {
                    FileName = "powershell.exe",
                    Arguments = "-NoProfile -ExecutionPolicy Bypass -EncodedCommand " + encoded,
                    UseShellExecute = true,
                    Verb = "runas",
                    WindowStyle = ProcessWindowStyle.Hidden
                };
                using (Process p = Process.Start(psi))
                {
                    if (p != null) p.WaitForExit(20000);
                    if (p == null || p.ExitCode != 0)
                    {
                        MessageBox.Show("Windows Paging File update did not complete (exit code " + (p != null ? p.ExitCode.ToString(CultureInfo.InvariantCulture) : "?") + ").",
                            "AMER", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                        return;
                    }
                }
            }
            catch (System.ComponentModel.Win32Exception ex)
            {
                if (ex.NativeErrorCode == 1223) return;
                MessageBox.Show("Failed to configure Windows Paging File:\n" + ex.Message, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }
            catch (Exception ex)
            {
                MessageBox.Show("Failed to configure Windows Paging File:\n" + ex.Message, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }

            RefreshReadiness();
            MessageBox.Show(string.Format("Windows Paging File configured ({0}: {1}–{2} MB).\nPlease restart Windows so the new virtual memory commit limit becomes active.", pfPath, initMb, maxMb),
                "AMER — Restart Recommended", MessageBoxButtons.OK, MessageBoxIcon.Information);
        }

        private static List<string> ReadEmbeddedGzipLines(string resourceName)
        {
            List<string> lines = new List<string>();
            try
            {
                using (Stream raw = Assembly.GetExecutingAssembly().GetManifestResourceStream(resourceName))
                {
                    if (raw == null) return lines;
                    using (GZipStream gz = new GZipStream(raw, CompressionMode.Decompress))
                    using (StreamReader sr = new StreamReader(gz, Encoding.UTF8))
                    {
                        string line;
                        while ((line = sr.ReadLine()) != null)
                        {
                            string t = line.Trim();
                            if (t.Length == 32) lines.Add(t);
                        }
                    }
                }
            }
            catch { }
            return lines;
        }

        private void MergePipelineKeyFile(string targetPath, string siblingPath, string embeddedResourceName, int maxEntries)
        {
            try
            {
                HashSet<string> seen = new HashSet<string>(StringComparer.Ordinal);
                List<string> merged = new List<string>();
                int initialCount = 0;

                if (File.Exists(targetPath))
                {
                    foreach (string rawLine in File.ReadAllLines(targetPath, Encoding.UTF8))
                    {
                        string t = rawLine.Trim();
                        if (t.Length > 0 && seen.Add(t))
                        {
                            merged.Add(t);
                            initialCount++;
                        }
                    }
                }

                if (!string.IsNullOrEmpty(siblingPath) && File.Exists(siblingPath))
                {
                    foreach (string rawLine in File.ReadAllLines(siblingPath, Encoding.UTF8))
                    {
                        if (merged.Count >= maxEntries) break;
                        string t = rawLine.Trim();
                        if (t.Length > 0 && seen.Add(t)) merged.Add(t);
                    }
                }

                if (merged.Count < maxEntries)
                {
                    foreach (string hash in ReadEmbeddedGzipLines(embeddedResourceName))
                    {
                        if (merged.Count >= maxEntries) break;
                        if (seen.Add(hash)) merged.Add(hash);
                    }
                }

                if (merged.Count > initialCount || (!File.Exists(targetPath) && merged.Count > 0))
                {
                    string dir = Path.GetDirectoryName(targetPath);
                    if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
                    File.WriteAllLines(targetPath, merged, new UTF8Encoding(false));
                }
            }
            catch { }
        }

        private void EnsurePipelineSeedAndSync(string cacheSubDir)
        {
            string siblingSubDir = string.Equals(cacheSubDir, @"cache\legacy", StringComparison.OrdinalIgnoreCase)
                ? "cache"
                : @"cache\legacy";
            string targetDir = Path.Combine(_larpRoot, cacheSubDir + @"\pipelines");
            string siblingDir = Path.Combine(_larpRoot, siblingSubDir + @"\pipelines");
            MergePipelineKeyFile(
                Path.Combine(targetDir, "drawn-pipelines.txt"),
                Path.Combine(siblingDir, "drawn-pipelines.txt"),
                "amer_seed_drawn.txt.gz",
                8192);
            MergePipelineKeyFile(
                Path.Combine(targetDir, "quad-pipelines.txt"),
                Path.Combine(siblingDir, "quad-pipelines.txt"),
                "amer_seed_quad.txt.gz",
                4096);
        }

        private void TrimDrawnPipelines(string cacheSubDir)
        {
            string f = Path.Combine(_larpRoot, cacheSubDir + @"\pipelines\drawn-pipelines.txt");
            if (!File.Exists(f)) return;
            try
            {
                string[] raw = File.ReadAllLines(f, Encoding.UTF8).Select(l => l.Trim()).Where(l => l.Length > 0).ToArray();
                if (raw.Length <= 8192) return;
                HashSet<string> seen = new HashSet<string>(StringComparer.Ordinal);
                List<string> kept = new List<string>(8192);
                int head = Math.Min(2048, raw.Length);
                for (int i = 0; i < head; i++) if (seen.Add(raw[i])) kept.Add(raw[i]);
                List<string> tail = new List<string>();
                for (int i = raw.Length - 1; i >= head && (kept.Count + tail.Count) < 8192; i--) if (seen.Add(raw[i])) tail.Add(raw[i]);
                tail.Reverse(); kept.AddRange(tail);
                File.WriteAllLines(f, kept, new UTF8Encoding(false));
            }
            catch { }
        }

        private string ComputeShaderReplaceStamp(string srDir)
        {
            if (!Directory.Exists(srDir)) return "none";
            try
            {
                string[] files = Directory.GetFiles(srDir)
                    .Where(f => f.EndsWith(".dxil", StringComparison.OrdinalIgnoreCase)
                        || f.EndsWith(".views", StringComparison.OrdinalIgnoreCase)
                        || f.EndsWith(".interface", StringComparison.OrdinalIgnoreCase))
                    .ToArray();
                Array.Sort(files, StringComparer.OrdinalIgnoreCase);
                StringBuilder sb = new StringBuilder();
                foreach (string f in files)
                {
                    FileInfo fi = new FileInfo(f);
                    sb.Append(fi.Name).Append('|').Append(fi.Length).Append('|').Append(fi.LastWriteTimeUtc.Ticks).Append(';');
                }
                using (SHA256 sha = SHA256.Create())
                {
                    byte[] hash = sha.ComputeHash(Encoding.UTF8.GetBytes(sb.ToString()));
                    return files.Length.ToString(CultureInfo.InvariantCulture) + ":" + BitConverter.ToString(hash).Replace("-", "");
                }
            }
            catch { return "err"; }
        }

        private void InvalidateWarmManifestIfShaderReplaceChanged(string srDir, string cacheSubDir)
        {
            string cacheDir = Path.Combine(_larpRoot, cacheSubDir);
            string stampPath = Path.Combine(cacheDir, "shader-replace.stamp");
            string current = ComputeShaderReplaceStamp(srDir);
            try
            {
                Directory.CreateDirectory(cacheDir);
                if (!File.Exists(stampPath))
                {
                    File.WriteAllText(stampPath, current, new UTF8Encoding(false));
                    return;
                }
                string prev = File.ReadAllText(stampPath, Encoding.UTF8).Trim();
                if (!string.Equals(prev, current, StringComparison.Ordinal))
                {
                    AppUpdater.DeleteWarmManifestsInCacheDir(cacheDir);
                    string pipeDir = Path.Combine(cacheDir, "pipelines");
                    if (Directory.Exists(pipeDir))
                    {
                        try { File.WriteAllText(Path.Combine(pipeDir, "amer-needs-preload.flag"), current, new UTF8Encoding(false)); } catch { }
                    }
                    File.WriteAllText(stampPath, current, new UTF8Encoding(false));
                }
            }
            catch { }
        }

        private static long DeleteDirSafe(string dir)
        {
            if (!Directory.Exists(dir)) return 0;
            long freed = 0;
            try
            {
                foreach (string f in Directory.GetFiles(dir, "*", SearchOption.AllDirectories))
                {
                    try { freed += new FileInfo(f).Length; } catch { }
                }
                Directory.Delete(dir, true);
            }
            catch { }
            return freed;
        }

        private static bool IsGameProcessRunning()
        {
            return Process.GetProcessesByName("AmerAsli").Length > 0
                || Process.GetProcessesByName("larp").Length > 0
                || Process.GetProcessesByName("larp-legacy").Length > 0;
        }

        private void ClearCompiledShaderCache()
        {
            if ((_activeProc != null && !_activeProc.HasExited) || IsGameProcessRunning())
            {
                MessageBox.Show("Please close the game before clearing the shader cache.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            DialogResult dr = MessageBox.Show(
                "Clear compiled shader cache & driver pipeline blobs?\n\n" +
                "Deletes: cache\\shaders\\ and blobs-windows-* (warm-manifest) in Standard & Legacy caches.\n" +
                "Preserves: saves (data\\), settings.ini, DirectStorage cache, and pipeline list.\n\n" +
                "Run 'Compile Shaders' once after clearing for smooth gameplay.",
                "AMER — Clear Shader Cache",
                MessageBoxButtons.YesNo,
                MessageBoxIcon.Question);
            if (dr != DialogResult.Yes) return;

            long freedBytes = 0;
            foreach (string relCache in new[] { "cache", @"cache\legacy" })
            {
                string cacheDir = Path.Combine(_larpRoot, relCache);
                if (!Directory.Exists(cacheDir)) continue;
                string shadersDir = Path.Combine(cacheDir, "shaders");
                freedBytes += DeleteDirSafe(shadersDir);
                Directory.CreateDirectory(shadersDir);

                foreach (string parent in new[] { cacheDir, Path.Combine(cacheDir, "pipelines") })
                {
                    if (!Directory.Exists(parent)) continue;
                    try
                    {
                        foreach (string blobDir in Directory.GetDirectories(parent, "blobs-windows-*"))
                            freedBytes += DeleteDirSafe(blobDir);
                    }
                    catch { }
                }
                try
                {
                    foreach (string sName in new[] { "shader-replace.stamp", "exe-preload.stamp" })
                    {
                        string stampPath = Path.Combine(cacheDir, sName);
                        if (File.Exists(stampPath)) File.Delete(stampPath);
                    }
                    foreach (string mfName in new[] { "amer-preloaded.txt", "amer-needs-preload.flag" })
                    {
                        string mfPath = Path.Combine(cacheDir, @"pipelines\" + mfName);
                        if (File.Exists(mfPath)) File.Delete(mfPath);
                    }
                }
                catch { }
            }

            RefreshReadiness();
            double mb = freedBytes / (1024.0 * 1024.0);
            string sizeStr = mb >= 1024.0 ? string.Format("{0:F2} GB", mb / 1024.0) : string.Format("{0:F1} MB", mb);
            MessageBox.Show(
                string.Format("Cleared {0} of compiled shader & pipeline cache.\nClick 'Compile Shaders' before pressing PLAY.", sizeStr),
                "AMER",
                MessageBoxButtons.OK,
                MessageBoxIcon.Information);
        }

        private static int ComputeDstorageCapGb(long freeGb)
        {
            var ms = NativeApi.GetMemoryStatus();
            double totalRamGb = ms.ullTotalPhys / (1024.0 * 1024.0 * 1024.0);
            int diskCap = freeGb >= 22 ? 12
                : freeGb >= 14 ? 6
                : freeGb >= 10 ? 4
                : freeGb >= 6 ? 2
                : 0;
            int ramCap = totalRamGb > 18.0 ? 12
                : totalRamGb > 13.0 ? 6
                : totalRamGb > 10.0 ? 4
                : 2;
            return Math.Min(diskCap, ramCap);
        }

        private static int ComputeDstorageWorkers(int logicalCores)
        {
            return Math.Max(2, Math.Min(4, logicalCores / 3));
        }

        private static long GetFreeDiskGb(string path)
        {
            try { return new DriveInfo(Path.GetPathRoot(Path.GetFullPath(path))).AvailableFreeSpace / (1024L * 1024L * 1024L); }
            catch { return 0; }
        }

        private static double GetFreeDiskGbExact(string path)
        {
            try { return new DriveInfo(Path.GetPathRoot(Path.GetFullPath(path))).AvailableFreeSpace / (1024.0 * 1024.0 * 1024.0); }
            catch { return 0.0; }
        }

        private void BrowseGameFolder()
        {
            using (FolderBrowserDialog fbd = new FolderBrowserDialog { Description = "Select folder containing game_scarlett_master.exe" })
            {
                if (!string.IsNullOrEmpty(_gameDir) && Directory.Exists(_gameDir)) fbd.SelectedPath = _gameDir;
                if (fbd.ShowDialog() == DialogResult.OK)
                {
                    string picked = fbd.SelectedPath.TrimEnd('\\');
                    if (!File.Exists(Path.Combine(picked, "game_scarlett_master.exe")))
                    { MessageBox.Show("game_scarlett_master.exe was not found in that folder.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Warning); return; }
                    _gameDir = picked;
                    if (_lblGameDirVal != null) _lblGameDirVal.Text = _gameDir;
                    try { File.WriteAllText(Path.Combine(_larpRoot, "game-dir.txt"), _gameDir + Environment.NewLine, new UTF8Encoding(false)); } catch { }
                    RefreshReadiness();
                }
            }
        }

        private static bool HasAnyFile(string dir)
        {
            if (string.IsNullOrEmpty(dir) || !Directory.Exists(dir)) return false;
            try { return Directory.EnumerateFiles(dir, "*", SearchOption.AllDirectories).Any(); }
            catch { return false; }
        }

        private static void CopyDirectory(string srcDir, string dstDir)
        {
            Directory.CreateDirectory(dstDir);
            foreach (string file in Directory.GetFiles(srcDir))
                File.Copy(file, Path.Combine(dstDir, Path.GetFileName(file)), true);
            foreach (string sub in Directory.GetDirectories(srcDir))
                CopyDirectory(sub, Path.Combine(dstDir, Path.GetFileName(sub)));
        }

        private static string ResolveSavesFolder(string picked)
        {
            string[] candidates = new[]
            {
                Path.Combine(picked, @"data\7952987A\saves"),
                Path.Combine(picked, @"7952987A\saves"),
                Path.Combine(picked, "saves"),
                picked
            };
            foreach (string c in candidates)
            {
                if (HasAnyFile(c))
                {
                    // Guard against accidentally picking an unrelated root folder: must look like saves folder
                    if (c.Equals(picked, StringComparison.OrdinalIgnoreCase))
                    {
                        string leaf = Path.GetFileName(c.TrimEnd('\\')) ?? "";
                        if (!leaf.Equals("saves", StringComparison.OrdinalIgnoreCase) && !Directory.Exists(Path.Combine(c, "0009000000000001")))
                            continue;
                    }
                    return c;
                }
            }
            return null;
        }

        private void TryAutoImportAppDataSaves()
        {
            try
            {
                string localSaves = Path.Combine(_larpRoot, @"data\7952987A\saves");
                if (HasAnyFile(localSaves)) return;
                string appData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
                if (string.IsNullOrEmpty(appData)) return;
                string srcSaves = Path.Combine(appData, @"larp\data\7952987A\saves");
                if (!HasAnyFile(srcSaves)) return;
                if (string.Equals(Path.GetFullPath(srcSaves).TrimEnd('\\'), Path.GetFullPath(localSaves).TrimEnd('\\'), StringComparison.OrdinalIgnoreCase)) return;
                CopyDirectory(srcSaves, localSaves);
                _importedSaveNotice = "Existing saves imported automatically from %LOCALAPPDATA%\\larp\\data.";
            }
            catch { }
        }

        private void ImportSavesFromFolder()
        {
            using (FolderBrowserDialog fbd = new FolderBrowserDialog { Description = "Select an existing install, data, or saves folder" })
            {
                if (fbd.ShowDialog() != DialogResult.OK) return;
                string picked = fbd.SelectedPath.TrimEnd('\\');
                string srcSaves = ResolveSavesFolder(picked);
                if (string.IsNullOrEmpty(srcSaves))
                {
                    MessageBox.Show("No valid save files (7952987A\\saves) were found in that folder.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    return;
                }
                string localSaves = Path.Combine(_larpRoot, @"data\7952987A\saves");
                if (string.Equals(Path.GetFullPath(srcSaves).TrimEnd('\\'), Path.GetFullPath(localSaves).TrimEnd('\\'), StringComparison.OrdinalIgnoreCase))
                {
                    MessageBox.Show("That is already AMER's active saves folder.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information);
                    return;
                }
                try
                {
                    string backupNote = "";
                    if (HasAnyFile(localSaves))
                    {
                        string bak = Path.Combine(_larpRoot, @"data\7952987A\saves.before-import-" + DateTime.Now.ToString("yyyyMMdd-HHmmss") + ".bak");
                        CopyDirectory(localSaves, bak);
                        backupNote = "\nPrevious saves backed up to:\n" + bak;
                    }
                    CopyDirectory(srcSaves, localSaves);
                    RefreshReadiness();
                    MessageBox.Show("Saves imported successfully from:\n" + srcSaves + backupNote, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information);
                }
                catch (Exception ex)
                {
                    MessageBox.Show("Failed to import saves:\n" + ex.Message, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
                }
            }
        }

        private void OpenControlsIni()
        {
            string p = Path.Combine(_larpRoot, "controls.ini");
            if (!File.Exists(p)) { string ex = Path.Combine(_larpRoot, "controls.example.ini"); if (File.Exists(ex)) File.Copy(ex, p); }
            if (File.Exists(p)) Process.Start("notepad.exe", "\"" + p + "\"");
        }

        private static void OpenFolder(string dir) { if (!Directory.Exists(dir)) Directory.CreateDirectory(dir); Process.Start("explorer.exe", "\"" + dir + "\""); }

        // ====================================================================
        // Official Upscaler Runtime Downloader (SHA-256 Verified)
        // ====================================================================
        private void SetDownloadUiState(bool active, string statusText)
        {
            _downloadingRuntimes = active;
            _btnPlay.Enabled = !active;
            if (_btnPlayMods != null) _btnPlayMods.Enabled = !active;
            _btnPreload.Enabled = !active;
            if (_btnInstallKerosene != null) _btnInstallKerosene.Enabled = !active;
            if (_btnDlDlss != null) _btnDlDlss.Enabled = !active;
            if (_btnDlFsr != null) _btnDlFsr.Enabled = !active;
            if (_btnDlXess != null) _btnDlXess.Enabled = !active;
            if (_btnDlMfg != null) _btnDlMfg.Enabled = !active;
            if (_btnFixAllSetup != null && active) _btnFixAllSetup.Enabled = false;
            if (_btnCheckUpdate != null) _btnCheckUpdate.Enabled = !active;
            if (_btnAdvCheckUpdate != null) _btnAdvCheckUpdate.Enabled = !active;
            _progPreload.Visible = active;
            _lblPreloadStat.Visible = active;
            if (active)
            {
                _btnMissingFix.Visible = false;
                _progPreload.Style = ProgressBarStyle.Continuous;
                _progPreload.Value = 0;
                _lblPreloadStat.Text = "0%";
                _lblHeroStatus.Text = statusText;
                SwitchPage("Play");
            }
            else
            {
                RefreshReadiness();
            }
        }

        private void OnCheckUpdateClicked()
        {
            if (_downloadingRuntimes || _checkingUpdates) return;
            if (_activeProc != null && !_activeProc.HasExited)
            {
                MessageBox.Show("Please close the running game before checking/installing updates.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information);
                return;
            }
            if (_pendingUpdate != null && AppUpdater.IsNewer(_pendingUpdate.TagName, AppVersion))
            {
                PromptAndInstallUpdate(_pendingUpdate);
                return;
            }
            CheckForUpdatesAsync(true);
        }

        private void CheckForUpdatesAsync(bool interactive)
        {
            if (_checkingUpdates || _downloadingRuntimes) return;
            _checkingUpdates = true;
            if (_btnCheckUpdate != null) _btnCheckUpdate.Text = "Checking...";
            if (_btnAdvCheckUpdate != null) _btnAdvCheckUpdate.Text = "Checking...";
            if (_lblAdvUpdateVal != null) _lblAdvUpdateVal.Text = "Checking...";

            Thread t = new Thread(() =>
            {
                AppUpdater.ReleaseInfo rel = null;
                string err = null;
                try { rel = AppUpdater.FetchLatestRelease(AppVersion); }
                catch (Exception ex) { err = ex.Message; }

                if (!IsHandleCreated || IsDisposed) return;
                try
                {
                    BeginInvoke(new Action(() =>
                    {
                        _checkingUpdates = false;
                        if (err != null)
                        {
                            UpdateCheckUiLabels(null);
                            if (interactive)
                            {
                                DialogResult dr = MessageBox.Show(
                                    "Could not check GitHub releases:\n" + err + "\n\nOpen the GitHub Releases page in your browser?",
                                    "AMER — Check Update",
                                    MessageBoxButtons.YesNo,
                                    MessageBoxIcon.Warning);
                                if (dr == DialogResult.Yes) AppUpdater.OpenReleasesPage();
                            }
                            return;
                        }

                        bool newer = rel != null && AppUpdater.IsNewer(rel.TagName, AppVersion);
                        _pendingUpdate = newer ? rel : null;
                        UpdateCheckUiLabels(rel);
                        RefreshReadiness();

                        if (interactive)
                        {
                            if (newer)
                            {
                                PromptAndInstallUpdate(rel);
                            }
                            else
                            {
                                string latestLabel = rel != null && !string.IsNullOrEmpty(rel.TagName) ? rel.TagName : ("v" + AppVersion);
                                MessageBox.Show(
                                    string.Format("You are up to date.\n\nInstalled: v{0}\nLatest GitHub Release: {1}", AppVersion, latestLabel),
                                    "AMER — Up to Date",
                                    MessageBoxButtons.OK,
                                    MessageBoxIcon.Information);
                            }
                        }
                        else
                        {
                            bool busy = _downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited);
                            if (ShouldPromptUpdateOnStartup(newer, _startupUpdatePrompted, busy, Visible && !IsDisposed))
                            {
                                _startupUpdatePrompted = true;
                                PromptAndInstallUpdate(rel);
                            }
                            else if (!newer)
                            {
                                MaybePromptMissingRrOnStartup();
                            }
                        }
                    }));
                }
                catch { _checkingUpdates = false; }
            }) { IsBackground = true };
            t.Start();
        }

        private void UpdateCheckUiLabels(AppUpdater.ReleaseInfo rel)
        {
            bool newer = _pendingUpdate != null && AppUpdater.IsNewer(_pendingUpdate.TagName, AppVersion);
            if (_btnCheckUpdate != null)
            {
                _btnCheckUpdate.Text = newer ? ("Update: " + _pendingUpdate.TagName) : "Check Update";
                _btnCheckUpdate.Primary = newer;
                _btnCheckUpdate.Invalidate();
            }
            if (_btnAdvCheckUpdate != null)
            {
                _btnAdvCheckUpdate.Text = newer ? "Update Now" : "Check Update";
                _btnAdvCheckUpdate.Primary = newer;
                _btnAdvCheckUpdate.Invalidate();
            }
            if (_lblAdvUpdateVal != null)
            {
                if (newer) _lblAdvUpdateVal.Text = "New: " + _pendingUpdate.TagName;
                else if (rel != null && !string.IsNullOrEmpty(rel.TagName)) _lblAdvUpdateVal.Text = "Up to date (" + rel.TagName + ")";
                else _lblAdvUpdateVal.Text = "v" + AppVersion;
            }
            if (_lblVersionCaption != null)
            {
                if (newer)
                {
                    if (_updateBlinkTimer == null)
                    {
                        _updateBlinkTimer = new System.Windows.Forms.Timer { Interval = 520 };
                        _updateBlinkTimer.Tick += (s, e) =>
                        {
                            if (_lblVersionCaption == null || _lblVersionCaption.IsDisposed) return;
                            _updateBlinkPhase = !_updateBlinkPhase;
                            Color goldBright = _pal.IsDark ? Color.FromArgb(255, 224, 102) : Color.FromArgb(212, 152, 12);
                            Color goldDim = _pal.IsDark ? Color.FromArgb(128, 96, 26) : Color.FromArgb(130, 96, 24);
                            _lblVersionCaption.ForeColor = _updateBlinkPhase ? goldBright : goldDim;
                        };
                    }
                    if (!_updateBlinkTimer.Enabled)
                    {
                        _updateBlinkPhase = true;
                        _updateBlinkTimer.Start();
                    }
                }
                else
                {
                    if (_updateBlinkTimer != null && _updateBlinkTimer.Enabled) _updateBlinkTimer.Stop();
                    _lblVersionCaption.ForeColor = _pal.IsDark ? Color.FromArgb(245, 206, 84) : Color.FromArgb(184, 134, 11);
                }
            }
        }

        internal static bool ShouldPromptUpdateOnStartup(bool newer, bool alreadyPrompted, bool busy, bool visible)
        {
            return newer && !alreadyPrompted && !busy && visible;
        }

        internal static bool ShouldPromptRrOnStartup(bool rtxHw, bool rtOn, bool hasDlssCore, bool hasRrDll, bool dismissed, bool alreadyPrompted, bool busy, bool visible)
        {
            return rtxHw && rtOn && hasDlssCore && !hasRrDll && !dismissed && !alreadyPrompted && !busy && visible;
        }

        private void MaybePromptMissingRrOnStartup()
        {
            bool busy = _downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited);
            if (!ShouldPromptRrOnStartup(IsRtxHardwareCapable(), IsEffectiveRtOn(), HasDlssCore(), HasDlssRrDll(), _cfg.RrPromptDismissed, _startupRrPrompted, busy, Visible && !IsDisposed))
                return;
            _startupRrPrompted = true;
            DialogResult dr = MessageBox.Show(
                "Optional DLSS Ray Reconstruction DLL (nvngx_dlssd.dll, ~46 MiB) is not installed yet.\n\n" +
                "Note: Ray Reconstruction stays OFF by default and uses extra VRAM on 6 GB GPUs.\n\n" +
                "Yes = Download nvngx_dlssd.dll now (skips already-verified DLSS files)\n" +
                "No = Don't ask again (still available in Setup \u2192 Download RR or RR toggle)\n" +
                "Cancel = Remind me next time",
                "AMER \u2014 Optional DLSS Ray Reconstruction",
                MessageBoxButtons.YesNoCancel,
                MessageBoxIcon.Question);
            if (dr == DialogResult.Yes)
            {
                StartRuntimeDownload(true, false, false);
            }
            else if (dr == DialogResult.No)
            {
                _cfg.RrPromptDismissed = true;
                SaveConfigSilent();
            }
        }

        private void PromptAndInstallUpdate(AppUpdater.ReleaseInfo rel)
        {
            if (rel == null || _downloadingRuntimes) return;
            string notes = AppUpdater.SummarizeNotes(rel.Body, 450);
            string sizeInfo = rel.ZipSize > 0
                ? string.Format(CultureInfo.InvariantCulture, " ({0:F1} MB)", rel.ZipSize / 1048576.0)
                : "";
            bool hasZip = !string.IsNullOrEmpty(rel.ZipUrl);

            if (!hasZip)
            {
                DialogResult openDr = MessageBox.Show(
                    string.Format("AMER {0} is available (installed: v{1}).\n\n{2}\n\nOpen the GitHub release page to download?",
                        rel.TagName, AppVersion, notes),
                    "AMER — Update Available",
                    MessageBoxButtons.YesNo,
                    MessageBoxIcon.Information);
                if (openDr == DialogResult.Yes) AppUpdater.OpenReleaseUrl(rel.HtmlUrl);
                return;
            }

            DialogResult dr = MessageBox.Show(
                string.Format(
                    "AMER {0}{1} is available (installed: v{2}).\n\n{3}\n\n" +
                    "Yes = Download, SHA-256 verify & auto-update now (saves & settings preserved)\n" +
                    "No = Later",
                    rel.TagName, sizeInfo, AppVersion, notes),
                "AMER — Update Available",
                MessageBoxButtons.YesNo,
                MessageBoxIcon.Question);

            if (dr != DialogResult.Yes) return;

            StartAppUpdateDownload(rel);
        }

        private void StartAppUpdateDownload(AppUpdater.ReleaseInfo rel)
        {
            if (_downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited)) return;
            SetDownloadUiState(true, "Downloading AMER " + rel.TagName + "...");
            Thread t = new Thread(() =>
            {
                string err = null;
                AppUpdater.StagedUpdate staged = null;
                try
                {
                    Action<int, string> report = (pct, msg) =>
                    {
                        if (!IsHandleCreated || IsDisposed) return;
                        try
                        {
                            BeginInvoke(new Action(() =>
                            {
                                int clamped = Math.Max(0, Math.Min(100, pct));
                                _progPreload.Value = clamped;
                                _lblPreloadStat.Text = clamped + "%";
                                _lblHeroStatus.Text = msg;
                            }));
                        }
                        catch { }
                    };
                    staged = AppUpdater.DownloadAndStage(_larpRoot, rel, report);
                }
                catch (Exception ex) { err = ex.Message; }

                if (!IsHandleCreated || IsDisposed) return;
                try
                {
                    BeginInvoke(new Action(() =>
                    {
                        if (err != null)
                        {
                            SetDownloadUiState(false, "");
                            MessageBox.Show("Update failed:\n" + err, "AMER — Update", MessageBoxButtons.OK, MessageBoxIcon.Error);
                            return;
                        }
                        _lblHeroStatus.Text = "Restarting AMER to finish update...";
                        try
                        {
                            AppUpdater.LaunchSwapperAndRestart(staged);
                            Application.Exit();
                        }
                        catch (Exception ex)
                        {
                            SetDownloadUiState(false, "");
                            MessageBox.Show("Update files were prepared, but launcher restart failed:\n" + ex.Message, "AMER — Update", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                        }
                    }));
                }
                catch { }
            }) { IsBackground = true };
            t.Start();
        }

        private void StartRuntimeDownload(bool dlssCore, bool dlssFg, bool fsr, bool xess = false, bool mfgUnlocker = false)
        {
            if (_downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited)) return;
            SetDownloadUiState(true, "Preparing download...");
            Thread t = new Thread(() =>
            {
                string err = null;
                int installed = 0;
                try
                {
                    Action<int, string> report = (pct, msg) =>
                    {
                        if (!IsHandleCreated || IsDisposed) return;
                        try
                        {
                            BeginInvoke(new Action(() =>
                            {
                                int clamped = Math.Max(0, Math.Min(100, pct));
                                _progPreload.Value = clamped;
                                _lblPreloadStat.Text = clamped + "%";
                                _lblHeroStatus.Text = msg;
                            }));
                        }
                        catch { }
                    };
                    installed = RuntimeDownloader.Install(_larpRoot, dlssCore, dlssFg, fsr, xess, mfgUnlocker, report);
                }
                catch (Exception ex) { err = ex.Message; }

                if (!IsHandleCreated || IsDisposed) return;
                try
                {
                    BeginInvoke(new Action(() =>
                    {
                        SetDownloadUiState(false, "");
                        SyncRrControls();
                        RefreshGpuTileDesc();
                        RefreshReadiness();
                        if (err != null)
                        {
                            MessageBox.Show("Download failed:\n" + err, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
                        }
                        else
                        {
                            _lblHeroStatus.Text = installed > 0
                                ? string.Format("Installed and verified {0} upscaler file(s).", installed)
                                : "All selected upscaler DLLs are already verified.";
                            MessageBox.Show(
                                installed > 0
                                    ? string.Format("Downloaded and SHA-256 verified {0} file(s) into bin\\.", installed)
                                    : "All selected upscaler DLLs are already present and SHA-256 verified.",
                                "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information);
                        }
                    }));
                }
                catch { }
            }) { IsBackground = true };
            t.Start();
        }
    }

    static class RuntimeDownloader
    {
        private class FileItem
        {
            public string Url, SubDir, FileName, Sha256;
            public FileItem(string url, string subDir, string fileName, string sha256)
            {
                Url = url; SubDir = subDir; FileName = fileName; Sha256 = sha256;
            }
        }

        private class ZipExtractItem
        {
            public string EntryPath, SubDir, FileName, Sha256;
            public ZipExtractItem(string entryPath, string subDir, string fileName, string sha256)
            {
                EntryPath = entryPath; SubDir = subDir; FileName = fileName; Sha256 = sha256;
            }
        }

        private const string DlssBase = "https://github.com/NVIDIA/DLSS/raw/9981c6350dc58c0ce21f024fd65e31e851c31689";
        private const string FsrBase = "https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/raw/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX";
        private const string StreamlineUrl = "https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip";
        private const string StreamlineZipSha = "32041E51DB0CAB709A271B72A352281B690C2ABBD669A827809401A5DD23956B";
        private const string XessUrl = "https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip";
        private const string XessZipSha = "88B8A373F30E33F3558A77A93E634F11B8132FC3047EA1A8EDEEAD32B8471990";
        private const string MfgUnlockerUrl = "https://github.com/dashdogy/MFG-Unlocker/releases/download/v1.7.3/MFGUnlocker-v1.7.3.zip";
        private const string MfgUnlockerZipSha = "004A22747FD00AA0EA906B5D9A6F2F7EF35578631B7F3849DA73CBA811CD1222";

        private static readonly FileItem[] DlssItems = new[]
        {
            new FileItem(DlssBase + "/lib/Windows_x86_64/rel/nvngx_dlss.dll", @"bin\dlss", "nvngx_dlss.dll", "D00B5B0AB29C3CA101B70C3A5ECB3A01B7EF33766A3383A28A18623083E6123E"),
            new FileItem(DlssBase + "/lib/Windows_x86_64/rel/nvngx_dlssd.dll", @"bin\dlss", "nvngx_dlssd.dll", "B49435AE346F227FEAFE7BBE937D88277EA0EE7323975EC06488F377FDB46CEE"),
            new FileItem(DlssBase + "/LICENSE.txt", @"bin\dlss", "LICENSE.txt", "D4216E39EBEF5F9B50A6712EBB37BEEB5379862A67733A9999C651F21592AAF0")
        };

        private static readonly FileItem[] FsrItems = new[]
        {
            new FileItem(FsrBase + "/signedbin/amd_fidelityfx_loader_dx12.dll", @"bin\fsr", "amd_fidelityfx_loader_dx12.dll", "E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB"),
            new FileItem(FsrBase + "/signedbin/amd_fidelityfx_upscaler_dx12.dll", @"bin\fsr", "amd_fidelityfx_upscaler_dx12.dll", "AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE"),
            new FileItem(FsrBase + "/signedbin/amd_fidelityfx_framegeneration_dx12.dll", @"bin\fsr", "amd_fidelityfx_framegeneration_dx12.dll", "E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6"),
            new FileItem(FsrBase + "/docs/license.md", @"bin\fsr", "LICENSE.md", "32357259B965D6A8001E9E508BA60EDA6034027C5923A7D226FFBAFF813C2BFB")
        };

        private static readonly ZipExtractItem[] StreamlineItems = new[]
        {
            new ZipExtractItem("bin/x64/nvngx_dlssg.dll", @"bin\dlss", "nvngx_dlssg.dll", "8D59D49B36410DD6B62FEF2503A5871D347415BD85D943FA0848563A95DD50C7"),
            new ZipExtractItem("bin/x64/sl.interposer.dll", @"bin\streamline", "sl.interposer.dll", "B1D7395AEBD7B9722841D64DCF7433680020B6A8E421F851C16D5BA0C2182EDF"),
            new ZipExtractItem("bin/x64/sl.common.dll", @"bin\streamline", "sl.common.dll", "38EEA3B4209AFC455636EA372B5933D65FCC13BECEC6C84D101DCFC4D8648F75"),
            new ZipExtractItem("bin/x64/sl.dlss_g.dll", @"bin\streamline", "sl.dlss_g.dll", "3ED9538DF724993BEA8A050195A6A78B9C8C8A566D5B05ADE477AAB3C390E90F"),
            new ZipExtractItem("bin/x64/sl.reflex.dll", @"bin\streamline", "sl.reflex.dll", "443577E869352436FF7EC8F4D9C90418D3E95368436CE219261E0F4F07A38122"),
            new ZipExtractItem("bin/x64/sl.pcl.dll", @"bin\streamline", "sl.pcl.dll", "5698C38E722318681F215C9FE68E45B9BEDD51378ACC699D8EEE26E961E57770"),
            new ZipExtractItem("license.txt", @"bin\streamline", "license.txt", "7B6F23E7D6F3AD6292F9308D2B42CDC3D82AE4E9B2ABB55F230279D83BEDD43D")
        };

        private static readonly ZipExtractItem[] XessItems = new[]
        {
            new ZipExtractItem("bin/libxess.dll", @"bin\xess", "libxess.dll", "251659DD84A3E84DE67C886A4186E01F3ECA49B00641906FE38BB6B807E5D5B7"),
            new ZipExtractItem("bin/libxess_fg.dll", @"bin\xess", "libxess_fg.dll", "EC5E0C65E075570C6EDE72618BB666D0BE0C2E10B2EA9762C0FE8CB8E375AB27"),
            new ZipExtractItem("bin/libxell.dll", @"bin\xess", "libxell.dll", "D2030DCD694FDA8F2EC7E044B13E6DB8F0B56D4BA9113A5EFAD334E3F3DED8C7"),
            new ZipExtractItem("LICENSE.txt", @"bin\xess", "LICENSE.txt", "784BE42C39A4A4D03CF85D88E15E59D75828FCA773CE45B8DBFFFBD7EAF208DF")
        };

        private static readonly ZipExtractItem[] MfgUnlockerItems = new[]
        {
            new ZipExtractItem("MFGUnlocker.dll", @"bin\mfg", "winmm.dll", "AE31D1D40AD47C017E7A61C94B40EE828475EBC544BF4A84711C70B7FA46DB7C")
        };

        public static int Install(string larpRoot, bool dlssCore, bool dlssFg, bool fsr, bool xess, bool mfgUnlocker, Action<int, string> report)
        {
            ServicePointManager.SecurityProtocol |= (SecurityProtocolType)3072;
            int updated = 0;

            List<FileItem> directQueue = new List<FileItem>();
            if (dlssCore) directQueue.AddRange(DlssItems);
            if (fsr) directQueue.AddRange(FsrItems);

            List<FileItem> pendingDirect = new List<FileItem>();
            foreach (FileItem item in directQueue)
            {
                string dst = Path.Combine(larpRoot, Path.Combine(item.SubDir, item.FileName));
                if (!MatchesSha256(dst, item.Sha256)) pendingDirect.Add(item);
            }

            List<ZipExtractItem> pendingZip = new List<ZipExtractItem>();
            if (dlssFg)
            {
                foreach (ZipExtractItem item in StreamlineItems)
                {
                    string dst = Path.Combine(larpRoot, Path.Combine(item.SubDir, item.FileName));
                    if (!MatchesSha256(dst, item.Sha256)) pendingZip.Add(item);
                }
            }

            List<ZipExtractItem> pendingXess = new List<ZipExtractItem>();
            if (xess)
            {
                foreach (ZipExtractItem item in XessItems)
                {
                    string dst = Path.Combine(larpRoot, Path.Combine(item.SubDir, item.FileName));
                    if (!MatchesSha256(dst, item.Sha256)) pendingXess.Add(item);
                }
            }

            List<ZipExtractItem> pendingMfg = new List<ZipExtractItem>();
            if (mfgUnlocker)
            {
                foreach (ZipExtractItem item in MfgUnlockerItems)
                {
                    string dst = Path.Combine(larpRoot, Path.Combine(item.SubDir, item.FileName));
                    if (!MatchesSha256(dst, item.Sha256)) pendingMfg.Add(item);
                }
            }

            int totalSteps = pendingDirect.Count + (pendingZip.Count > 0 ? 1 : 0) + (pendingXess.Count > 0 ? 1 : 0) + (pendingMfg.Count > 0 ? 1 : 0);
            if (totalSteps == 0) { report(100, "All selected DLLs verified."); return 0; }

            int stepIdx = 0;
            foreach (FileItem item in pendingDirect)
            {
                string dstDir = Path.Combine(larpRoot, item.SubDir);
                Directory.CreateDirectory(dstDir);
                string dst = Path.Combine(dstDir, item.FileName);
                string tmp = dst + ".download.tmp";
                try
                {
                    int curStep = stepIdx;
                    DownloadAndVerify(item.Url, tmp, item.Sha256, (p, txt) =>
                    {
                        int overall = (int)Math.Round(((curStep + p / 100.0) / totalSteps) * 100.0);
                        report(overall, item.FileName + " " + txt);
                    });
                    if (File.Exists(dst)) File.Delete(dst);
                    File.Move(tmp, dst);
                    updated++;
                }
                finally { SafeDelete(tmp); }
                stepIdx++;
            }

            if (pendingZip.Count > 0)
            {
                string tmpZip = Path.Combine(Path.GetTempPath(), "amer-streamline-" + Guid.NewGuid().ToString("N") + ".zip");
                try
                {
                    int curStep = stepIdx;
                    DownloadAndVerify(StreamlineUrl, tmpZip, StreamlineZipSha, (p, txt) =>
                    {
                        int overall = (int)Math.Round(((curStep + p / 100.0) / totalSteps) * 100.0);
                        report(overall, "Streamline SDK " + txt);
                    });

                    report(98, "Extracting Streamline & nvngx_dlssg.dll...");
                    using (ZipArchive zip = ZipFile.OpenRead(tmpZip))
                    {
                        foreach (ZipExtractItem item in pendingZip)
                        {
                            ZipArchiveEntry entry = zip.Entries.FirstOrDefault(e =>
                                string.Equals(e.FullName.Replace('\\', '/'), item.EntryPath, StringComparison.OrdinalIgnoreCase));
                            if (entry == null) throw new InvalidDataException("Missing archive entry: " + item.EntryPath);

                            string dstDir = Path.Combine(larpRoot, item.SubDir);
                            Directory.CreateDirectory(dstDir);
                            string dst = Path.Combine(dstDir, item.FileName);
                            string tmpFile = dst + ".extract.tmp";
                            try
                            {
                                entry.ExtractToFile(tmpFile, true);
                                string actual = ComputeSha256(tmpFile);
                                if (!string.Equals(actual, item.Sha256, StringComparison.OrdinalIgnoreCase))
                                    throw new InvalidDataException("SHA-256 mismatch for " + item.FileName);
                                if (File.Exists(dst)) File.Delete(dst);
                                File.Move(tmpFile, dst);
                                updated++;
                            }
                            finally { SafeDelete(tmpFile); }
                        }
                    }
                }
                finally { SafeDelete(tmpZip); }
                stepIdx++;
            }

            if (pendingXess.Count > 0)
            {
                string tmpZip = Path.Combine(Path.GetTempPath(), "amer-xess-" + Guid.NewGuid().ToString("N") + ".zip");
                try
                {
                    int curStep = stepIdx;
                    DownloadAndVerify(XessUrl, tmpZip, XessZipSha, (p, txt) =>
                    {
                        int overall = (int)Math.Round(((curStep + p / 100.0) / totalSteps) * 100.0);
                        report(overall, "XeSS SDK 3.0.2 " + txt);
                    });

                    report(98, "Extracting Intel XeSS & XeLL DLLs...");
                    using (ZipArchive zip = ZipFile.OpenRead(tmpZip))
                    {
                        foreach (ZipExtractItem item in pendingXess)
                        {
                            ZipArchiveEntry entry = zip.Entries.FirstOrDefault(e =>
                            {
                                string norm = e.FullName.Replace('\\', '/');
                                return string.Equals(norm, item.EntryPath, StringComparison.OrdinalIgnoreCase)
                                    || norm.EndsWith("/" + item.EntryPath, StringComparison.OrdinalIgnoreCase);
                            });
                            if (entry == null) throw new InvalidDataException("Missing archive entry: " + item.EntryPath);

                            string dstDir = Path.Combine(larpRoot, item.SubDir);
                            Directory.CreateDirectory(dstDir);
                            string dst = Path.Combine(dstDir, item.FileName);
                            string tmpFile = dst + ".extract.tmp";
                            try
                            {
                                entry.ExtractToFile(tmpFile, true);
                                string actual = ComputeSha256(tmpFile);
                                if (!string.Equals(actual, item.Sha256, StringComparison.OrdinalIgnoreCase))
                                    throw new InvalidDataException("SHA-256 mismatch for " + item.FileName);
                                if (File.Exists(dst)) File.Delete(dst);
                                File.Move(tmpFile, dst);
                                updated++;
                            }
                            finally { SafeDelete(tmpFile); }
                        }
                    }
                }
                finally { SafeDelete(tmpZip); }
                stepIdx++;
            }

            if (pendingMfg.Count > 0)
            {
                string tmpZip = Path.Combine(Path.GetTempPath(), "amer-mfg-" + Guid.NewGuid().ToString("N") + ".zip");
                try
                {
                    int curStep = stepIdx;
                    DownloadAndVerify(MfgUnlockerUrl, tmpZip, MfgUnlockerZipSha, (p, txt) =>
                    {
                        int overall = (int)Math.Round(((curStep + p / 100.0) / totalSteps) * 100.0);
                        report(overall, "MFG Unlocker v1.7.3 " + txt);
                    });

                    report(98, "Extracting Universal MFG Unlocker (winmm.dll)...");
                    using (ZipArchive zip = ZipFile.OpenRead(tmpZip))
                    {
                        foreach (ZipExtractItem item in pendingMfg)
                        {
                            ZipArchiveEntry entry = zip.Entries.FirstOrDefault(e =>
                            {
                                string norm = e.FullName.Replace('\\', '/');
                                return string.Equals(norm, item.EntryPath, StringComparison.OrdinalIgnoreCase)
                                    || norm.EndsWith("/" + item.EntryPath, StringComparison.OrdinalIgnoreCase);
                            });
                            if (entry == null) throw new InvalidDataException("Missing archive entry: " + item.EntryPath);

                            string dstDir = Path.Combine(larpRoot, item.SubDir);
                            Directory.CreateDirectory(dstDir);
                            string dst = Path.Combine(dstDir, item.FileName);
                            string tmpFile = dst + ".extract.tmp";
                            try
                            {
                                entry.ExtractToFile(tmpFile, true);
                                string actual = ComputeSha256(tmpFile);
                                if (!string.Equals(actual, item.Sha256, StringComparison.OrdinalIgnoreCase))
                                    throw new InvalidDataException("SHA-256 mismatch for " + item.FileName);
                                if (File.Exists(dst)) File.Delete(dst);
                                File.Move(tmpFile, dst);
                                updated++;
                            }
                            finally { SafeDelete(tmpFile); }
                        }
                    }
                }
                finally { SafeDelete(tmpZip); }
            }

            report(100, "Verified.");
            return updated;
        }

        private static void DownloadAndVerify(string url, string destPath, string expectedSha256, Action<int, string> onProgress)
        {
            HttpWebRequest req = (HttpWebRequest)WebRequest.Create(url);
            req.UserAgent = "AMER-Launcher/1.0";
            req.AllowAutoRedirect = true;
            req.Timeout = 30000;
            req.ReadWriteTimeout = 30000;

            using (HttpWebResponse resp = (HttpWebResponse)req.GetResponse())
            using (Stream input = resp.GetResponseStream())
            using (FileStream output = new FileStream(destPath, FileMode.Create, FileAccess.Write, FileShare.None, 65536))
            {
                long total = resp.ContentLength;
                byte[] buf = new byte[65536];
                long received = 0;
                int lastPct = -1;
                long lastTick = 0;
                int read;
                while ((read = input.Read(buf, 0, buf.Length)) > 0)
                {
                    output.Write(buf, 0, read);
                    received += read;
                    long now = Environment.TickCount;
                    int pct = total > 0 ? (int)Math.Min(99, (received * 100L) / total) : 50;
                    if (pct != lastPct || (now - lastTick) >= 150)
                    {
                        lastPct = pct;
                        lastTick = now;
                        string detail = total > 0
                            ? string.Format(CultureInfo.InvariantCulture, "({0:F1} / {1:F1} MB)", received / 1048576.0, total / 1048576.0)
                            : string.Format(CultureInfo.InvariantCulture, "({0:F1} MB)", received / 1048576.0);
                        onProgress(pct, detail);
                    }
                }
            }

            onProgress(99, "Verifying SHA-256...");
            string actual = ComputeSha256(destPath);
            if (!string.Equals(actual, expectedSha256, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("SHA-256 mismatch for " + Path.GetFileName(destPath) + "\nExpected: " + expectedSha256 + "\nActual: " + actual);
        }

        private static bool MatchesSha256(string path, string expected)
        {
            if (!File.Exists(path)) return false;
            try { return string.Equals(ComputeSha256(path), expected, StringComparison.OrdinalIgnoreCase); }
            catch { return false; }
        }

        private static string ComputeSha256(string path)
        {
            using (SHA256 sha = SHA256.Create())
            using (FileStream fs = File.OpenRead(path))
            {
                byte[] hash = sha.ComputeHash(fs);
                return BitConverter.ToString(hash).Replace("-", "");
            }
        }

        private static void SafeDelete(string path)
        {
            try { if (File.Exists(path)) File.Delete(path); } catch { }
        }
    }

    static class AppUpdater
    {
        private const string ReleasesApiUrl = "https://api.github.com/repos/MorizBrasco/amer/releases/latest";
        private const string ReleasesPageUrl = "https://github.com/MorizBrasco/amer/releases";

        public sealed class ReleaseInfo
        {
            public string TagName = "";
            public string HtmlUrl = ReleasesPageUrl;
            public string Body = "";
            public string ZipUrl = "";
            public string ZipName = "";
            public long ZipSize = 0;
            public string ShaUrl = "";
        }

        public sealed class StagedUpdate
        {
            public string LarpRoot = "";
            public string ExePath = "";
            public string NewExePath = "";
            public string TempRoot = "";
        }

        public static void OpenReleasesPage() { OpenReleaseUrl(ReleasesPageUrl); }

        public static void OpenReleaseUrl(string url)
        {
            try
            {
                string target = string.IsNullOrEmpty(url) ? ReleasesPageUrl : url;
                if (target.StartsWith("https://", StringComparison.OrdinalIgnoreCase))
                    Process.Start(new ProcessStartInfo(target) { UseShellExecute = true });
            }
            catch { }
        }

        public static bool IsNewer(string remoteTag, string currentVersion)
        {
            Version r, c;
            if (!TryParseVersion(remoteTag, out r) || !TryParseVersion(currentVersion, out c)) return false;
            return r > c;
        }

        public static bool TryParseVersion(string raw, out Version ver)
        {
            ver = null;
            if (string.IsNullOrWhiteSpace(raw)) return false;
            string s = raw.Trim();
            if (s.StartsWith("v", StringComparison.OrdinalIgnoreCase)) s = s.Substring(1);
            int dash = s.IndexOf('-');
            if (dash >= 0) s = s.Substring(0, dash);
            string[] parts = s.Split('.');
            if (parts.Length < 2 || parts.Length > 4) return false;
            int[] nums = new int[4];
            for (int i = 0; i < parts.Length; i++)
            {
                int n;
                if (!int.TryParse(parts[i], NumberStyles.Integer, CultureInfo.InvariantCulture, out n) || n < 0) return false;
                nums[i] = n;
            }
            ver = new Version(nums[0], nums[1], nums[2], nums[3]);
            return true;
        }

        public static string SummarizeNotes(string body, int maxChars)
        {
            if (string.IsNullOrWhiteSpace(body)) return "See GitHub release page for details.";
            StringBuilder sb = new StringBuilder();
            foreach (string rawLine in body.Replace("\r\n", "\n").Split('\n'))
            {
                string line = rawLine.Trim();
                if (line.Length == 0) continue;
                if (line.StartsWith("```")) break;
                if (line.StartsWith("### SHA-256", StringComparison.OrdinalIgnoreCase)) break;
                line = Regex.Replace(line, @"^#{1,6}\s*", "");
                line = line.Replace("**", "").Replace("`", "");
                if (sb.Length + line.Length + 1 > maxChars)
                {
                    if (sb.Length == 0) sb.Append(line.Substring(0, Math.Min(line.Length, maxChars)));
                    sb.Append("\n...");
                    break;
                }
                if (sb.Length > 0) sb.Append('\n');
                sb.Append(line);
            }
            return sb.Length > 0 ? sb.ToString() : "See GitHub release page for details.";
        }

        public static ReleaseInfo FetchLatestRelease(string currentVersion)
        {
            ServicePointManager.SecurityProtocol |= (SecurityProtocolType)3072;
            HttpWebRequest req = (HttpWebRequest)WebRequest.Create(ReleasesApiUrl);
            req.UserAgent = "AMER-Launcher/" + currentVersion;
            req.Accept = "application/vnd.github+json";
            req.AllowAutoRedirect = true;
            req.Timeout = 15000;
            req.ReadWriteTimeout = 15000;

            string json;
            using (HttpWebResponse resp = (HttpWebResponse)req.GetResponse())
            using (StreamReader sr = new StreamReader(resp.GetResponseStream(), Encoding.UTF8))
                json = sr.ReadToEnd();

            Dictionary<string, object> root = MiniJson.Parse(json) as Dictionary<string, object>;
            if (root == null) throw new InvalidDataException("Invalid JSON response from GitHub.");

            ReleaseInfo info = new ReleaseInfo
            {
                TagName = MiniJson.GetStr(root, "tag_name"),
                HtmlUrl = MiniJson.GetStr(root, "html_url"),
                Body = MiniJson.GetStr(root, "body")
            };
            if (string.IsNullOrEmpty(info.HtmlUrl)) info.HtmlUrl = ReleasesPageUrl;

            List<object> assets = MiniJson.GetList(root, "assets");
            if (assets != null)
            {
                foreach (object o in assets)
                {
                    Dictionary<string, object> a = o as Dictionary<string, object>;
                    if (a == null) continue;
                    string name = MiniJson.GetStr(a, "name");
                    string url = MiniJson.GetStr(a, "browser_download_url");
                    long sz = MiniJson.GetLong(a, "size");
                    if (string.IsNullOrEmpty(name) || string.IsNullOrEmpty(url)) continue;

                    if (name.Equals("SHA256SUMS.txt", StringComparison.OrdinalIgnoreCase))
                    {
                        info.ShaUrl = url;
                    }
                    else if (name.EndsWith(".zip", StringComparison.OrdinalIgnoreCase) &&
                             (name.IndexOf("Win64", StringComparison.OrdinalIgnoreCase) >= 0 || string.IsNullOrEmpty(info.ZipUrl)))
                    {
                        info.ZipName = name;
                        info.ZipUrl = url;
                        info.ZipSize = sz;
                    }
                }
            }
            return info;
        }

        public static StagedUpdate DownloadAndStage(string larpRoot, ReleaseInfo rel, Action<int, string> report)
        {
            if (Process.GetProcessesByName("larp").Length > 0 || Process.GetProcessesByName("larp-legacy").Length > 0 || Process.GetProcessesByName("AmerAsli").Length > 0)
                throw new InvalidOperationException("AMER is currently running. Please close the game first.");

            ServicePointManager.SecurityProtocol |= (SecurityProtocolType)3072;
            string tempRoot = Path.Combine(Path.GetTempPath(), "amer-update-" + Guid.NewGuid().ToString("N"));
            string zipPath = Path.Combine(tempRoot, string.IsNullOrEmpty(rel.ZipName) ? "update.zip" : rel.ZipName);
            string extractDir = Path.Combine(tempRoot, "extracted");
            Directory.CreateDirectory(tempRoot);

            try
            {
                DownloadFile(rel.ZipUrl, zipPath, (p, detail) =>
                {
                    int pct = (int)Math.Round(p * 0.75);
                    report(pct, "Downloading " + rel.TagName + " " + detail);
                });

                if (!string.IsNullOrEmpty(rel.ShaUrl))
                {
                    report(77, "Verifying SHA-256...");
                    string shaText = DownloadString(rel.ShaUrl);
                    string expected = FindShaForAsset(shaText, rel.ZipName);
                    if (!string.IsNullOrEmpty(expected))
                    {
                        string actual = ComputeSha256(zipPath);
                        if (!string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase))
                            throw new InvalidDataException("SHA-256 mismatch on " + rel.ZipName + "\nExpected: " + expected + "\nActual: " + actual);
                    }
                }

                report(82, "Extracting update package...");
                ZipFile.ExtractToDirectory(zipPath, extractDir);

                string bundleRoot = ResolveBundleRoot(extractDir);
                string newLauncher = Path.Combine(bundleRoot, "AmerLauncher.exe");
                string newLarpExe = Path.Combine(bundleRoot, @"bin\larp.exe");
                if (!File.Exists(newLauncher) || !File.Exists(newLarpExe))
                    throw new InvalidDataException("Downloaded archive is missing AmerLauncher.exe or bin\\larp.exe.");

                report(90, "Installing updated binaries & shaders...");
                InstallBundlePreservingUserData(bundleRoot, larpRoot);

                string stagedLauncher = Path.Combine(larpRoot, "AmerLauncher.exe.new");
                File.Copy(newLauncher, stagedLauncher, true);

                report(100, "Ready to restart.");
                return new StagedUpdate
                {
                    LarpRoot = larpRoot,
                    ExePath = Application.ExecutablePath,
                    NewExePath = stagedLauncher,
                    TempRoot = tempRoot
                };
            }
            catch
            {
                try { if (Directory.Exists(tempRoot)) Directory.Delete(tempRoot, true); } catch { }
                throw;
            }
        }

        public static void LaunchSwapperAndRestart(StagedUpdate staged)
        {
            int pid = Process.GetCurrentProcess().Id;
            string ps = string.Format(
                "$ErrorActionPreference='SilentlyContinue'\r\n" +
                "try {{ Wait-Process -Id {0} -Timeout 15 }} catch {{}}\r\n" +
                "Start-Sleep -Milliseconds 300\r\n" +
                "$exe = '{1}'\r\n" +
                "$new = '{2}'\r\n" +
                "$bak = $exe + '.bak'\r\n" +
                "for ($i = 0; $i -lt 25; $i++) {{\r\n" +
                "  try {{\r\n" +
                "    if (Test-Path -LiteralPath $exe) {{ Copy-Item -LiteralPath $exe -Destination $bak -Force }}\r\n" +
                "    Move-Item -LiteralPath $new -Destination $exe -Force\r\n" +
                "    break\r\n" +
                "  }} catch {{ Start-Sleep -Milliseconds 250 }}\r\n" +
                "}}\r\n" +
                "Remove-Item -LiteralPath '{3}' -Recurse -Force\r\n" +
                "if (Test-Path -LiteralPath $exe) {{ Start-Process -FilePath $exe -WorkingDirectory '{4}' }}\r\n",
                pid,
                EscapePsSingle(staged.ExePath),
                EscapePsSingle(staged.NewExePath),
                EscapePsSingle(staged.TempRoot),
                EscapePsSingle(staged.LarpRoot));

            string encoded = Convert.ToBase64String(Encoding.Unicode.GetBytes(ps));
            Process.Start(new ProcessStartInfo
            {
                FileName = "powershell.exe",
                Arguments = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -EncodedCommand " + encoded,
                UseShellExecute = false,
                CreateNoWindow = true,
                WindowStyle = ProcessWindowStyle.Hidden
            });
        }

        private static string EscapePsSingle(string s) { return (s ?? "").Replace("'", "''"); }

        private static string ResolveBundleRoot(string extractDir)
        {
            if (File.Exists(Path.Combine(extractDir, "AmerLauncher.exe"))) return extractDir;
            foreach (string sub in Directory.GetDirectories(extractDir))
            {
                if (File.Exists(Path.Combine(sub, "AmerLauncher.exe"))) return sub;
            }
            return extractDir;
        }

        private static void InstallBundlePreservingUserData(string bundleRoot, string larpRoot)
        {
            // Backup current bin\larp.exe & bin\legacy\larp-legacy.exe once before replacing
            foreach (string binRel in new[] { @"bin\larp.exe", @"bin\legacy\larp-legacy.exe" })
            {
                string dstBin = Path.Combine(larpRoot, binRel);
                if (File.Exists(dstBin))
                {
                    try { File.Copy(dstBin, dstBin + ".before-update.bak", true); } catch { }
                }
            }

            // Replace validated .dxil + .views/.interface shader-replace set cleanly (never touch shader-replace-disabled)
            foreach (string srRel in new[] { @"bin\shader-replace", @"bin\legacy\shader-replace" })
            {
                string srcShaders = Path.Combine(bundleRoot, srRel);
                if (!Directory.Exists(srcShaders)) continue;
                string dstShaders = Path.Combine(larpRoot, srRel);
                Directory.CreateDirectory(dstShaders);
                string[] exts = new[] { "*.dxil", "*.views", "*.interface" };
                foreach (string ext in exts)
                {
                    foreach (string oldFile in Directory.GetFiles(dstShaders, ext))
                    {
                        try { File.Delete(oldFile); } catch { }
                    }
                    foreach (string srcFile in Directory.GetFiles(srcShaders, ext))
                    {
                        File.Copy(srcFile, Path.Combine(dstShaders, Path.GetFileName(srcFile)), true);
                    }
                }
                foreach (string subRel in new[] { "heap-2097152", "nvidia-od", @"nvidia-od\heap-2097152" })
                {
                    string srcSub = Path.Combine(srcShaders, subRel);
                    string dstSub = Path.Combine(dstShaders, subRel);
                    if (Directory.Exists(dstSub))
                    {
                        foreach (string oldFile in Directory.GetFiles(dstSub, "*.dxil"))
                        {
                            try { File.Delete(oldFile); } catch { }
                        }
                    }
                    if (Directory.Exists(srcSub))
                    {
                        Directory.CreateDirectory(dstSub);
                        foreach (string srcFile in Directory.GetFiles(srcSub, "*.dxil"))
                        {
                            File.Copy(srcFile, Path.Combine(dstSub, Path.GetFileName(srcFile)), true);
                        }
                    }
                }
            }

            CopyFilteredFiles(bundleRoot, bundleRoot, larpRoot);
            DeleteWarmManifests(larpRoot);
            try
            {
                foreach (string relStamp in new[] { @"cache\shader-replace.stamp", @"cache\legacy\shader-replace.stamp", @"cache\pipelines\amer-preloaded.txt", @"cache\legacy\pipelines\amer-preloaded.txt" })
                {
                    string stampPath = Path.Combine(larpRoot, relStamp);
                    if (File.Exists(stampPath)) File.Delete(stampPath);
                }
                foreach (string relPipe in new[] { @"cache\pipelines", @"cache\legacy\pipelines" })
                {
                    string pipeDir = Path.Combine(larpRoot, relPipe);
                    if (Directory.Exists(pipeDir)) File.WriteAllText(Path.Combine(pipeDir, "amer-needs-preload.flag"), "update", new UTF8Encoding(false));
                }
            }
            catch { }
        }

        public static void DeleteWarmManifests(string larpRoot)
        {
            DeleteWarmManifestsInCacheDir(Path.Combine(larpRoot, "cache"));
            DeleteWarmManifestsInCacheDir(Path.Combine(larpRoot, @"cache\legacy"));
        }

        public static void DeleteWarmManifestsInCacheDir(string cacheDir)
        {
            if (string.IsNullOrEmpty(cacheDir) || !Directory.Exists(cacheDir)) return;
            foreach (string parent in new[] { cacheDir, Path.Combine(cacheDir, "pipelines") })
            {
                if (!Directory.Exists(parent)) continue;
                try
                {
                    foreach (string blobDir in Directory.GetDirectories(parent, "blobs-windows-*"))
                    {
                        foreach (string mf in Directory.GetFiles(blobDir, "warm-manifest-v1*.bin"))
                        {
                            try { File.Delete(mf); } catch { }
                        }
                    }
                }
                catch { }
            }
        }

        private static void CopyFilteredFiles(string root, string currentDir, string larpRoot)
        {
            foreach (string file in Directory.GetFiles(currentDir))
            {
                string rel = GetRelativePath(root, file);
                if (IsProtectedOrHandledRelPath(rel)) continue;
                string dst = Path.Combine(larpRoot, rel);
                string dstDir = Path.GetDirectoryName(dst);
                if (!string.IsNullOrEmpty(dstDir)) Directory.CreateDirectory(dstDir);
                File.Copy(file, dst, true);
            }
            foreach (string dir in Directory.GetDirectories(currentDir))
            {
                string rel = GetRelativePath(root, dir);
                if (IsProtectedOrHandledRelPath(rel + @"\")) continue;
                CopyFilteredFiles(root, dir, larpRoot);
            }
        }

        private static bool IsProtectedOrHandledRelPath(string rel)
        {
            string norm = rel.Replace('/', '\\').TrimStart('\\');
            if (norm.Equals("AmerLauncher.exe", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.StartsWith(@"bin\shader-replace\", StringComparison.OrdinalIgnoreCase) || norm.Equals(@"bin\shader-replace", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.StartsWith(@"bin\legacy\shader-replace\", StringComparison.OrdinalIgnoreCase) || norm.Equals(@"bin\legacy\shader-replace", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.Equals(@"bin\legacy\d3d12.dll", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.StartsWith(@"data\", StringComparison.OrdinalIgnoreCase) || norm.Equals("data", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.StartsWith(@"logs\", StringComparison.OrdinalIgnoreCase) || norm.Equals("logs", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.StartsWith(@"mods\", StringComparison.OrdinalIgnoreCase) || norm.Equals("mods", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.StartsWith(@"cache\", StringComparison.OrdinalIgnoreCase) || norm.Equals("cache", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.StartsWith(@"bin\dlss\", StringComparison.OrdinalIgnoreCase) || norm.StartsWith(@"bin\fsr\", StringComparison.OrdinalIgnoreCase) || norm.StartsWith(@"bin\xess\", StringComparison.OrdinalIgnoreCase) || norm.StartsWith(@"bin\streamline\", StringComparison.OrdinalIgnoreCase) || norm.StartsWith(@"bin\mfg\", StringComparison.OrdinalIgnoreCase)) return true;
            if (norm.EndsWith(".ini", StringComparison.OrdinalIgnoreCase) || norm.EndsWith(".bak", StringComparison.OrdinalIgnoreCase) || norm.Equals("game-dir.txt", StringComparison.OrdinalIgnoreCase)) return true;
            return false;
        }

        private static string GetRelativePath(string baseDir, string fullPath)
        {
            string b = baseDir.TrimEnd('\\') + "\\";
            return fullPath.StartsWith(b, StringComparison.OrdinalIgnoreCase) ? fullPath.Substring(b.Length) : Path.GetFileName(fullPath);
        }

        private static string FindShaForAsset(string shaSumsText, string fileName)
        {
            if (string.IsNullOrEmpty(shaSumsText) || string.IsNullOrEmpty(fileName)) return "";
            foreach (string raw in shaSumsText.Split(new[] { '\r', '\n' }, StringSplitOptions.RemoveEmptyEntries))
            {
                Match m = Regex.Match(raw.Trim(), @"^([0-9A-Fa-f]{64})\s+\*?(.+)$");
                if (!m.Success) continue;
                string name = Path.GetFileName(m.Groups[2].Value.Trim());
                if (string.Equals(name, fileName, StringComparison.OrdinalIgnoreCase))
                    return m.Groups[1].Value;
            }
            return "";
        }

        private static string DownloadString(string url)
        {
            HttpWebRequest req = (HttpWebRequest)WebRequest.Create(url);
            req.UserAgent = "AMER-Launcher/1.0";
            req.AllowAutoRedirect = true;
            req.Timeout = 15000;
            using (HttpWebResponse resp = (HttpWebResponse)req.GetResponse())
            using (StreamReader sr = new StreamReader(resp.GetResponseStream(), Encoding.UTF8))
                return sr.ReadToEnd();
        }

        private static void DownloadFile(string url, string destPath, Action<int, string> onProgress)
        {
            HttpWebRequest req = (HttpWebRequest)WebRequest.Create(url);
            req.UserAgent = "AMER-Launcher/1.0";
            req.AllowAutoRedirect = true;
            req.Timeout = 30000;
            req.ReadWriteTimeout = 30000;

            using (HttpWebResponse resp = (HttpWebResponse)req.GetResponse())
            using (Stream input = resp.GetResponseStream())
            using (FileStream output = new FileStream(destPath, FileMode.Create, FileAccess.Write, FileShare.None, 65536))
            {
                long total = resp.ContentLength;
                byte[] buf = new byte[65536];
                long received = 0;
                int lastPct = -1;
                long lastTick = 0;
                int read;
                while ((read = input.Read(buf, 0, buf.Length)) > 0)
                {
                    output.Write(buf, 0, read);
                    received += read;
                    long now = Environment.TickCount;
                    int pct = total > 0 ? (int)Math.Min(99, (received * 100L) / total) : 50;
                    if (pct != lastPct || (now - lastTick) >= 150)
                    {
                        lastPct = pct;
                        lastTick = now;
                        string detail = total > 0
                            ? string.Format(CultureInfo.InvariantCulture, "({0:F1} / {1:F1} MB)", received / 1048576.0, total / 1048576.0)
                            : string.Format(CultureInfo.InvariantCulture, "({0:F1} MB)", received / 1048576.0);
                        onProgress(pct, detail);
                    }
                }
            }
        }

        private static string ComputeSha256(string path)
        {
            using (SHA256 sha = SHA256.Create())
            using (FileStream fs = File.OpenRead(path))
                return BitConverter.ToString(sha.ComputeHash(fs)).Replace("-", "");
        }
    }

    static class KeroseneModInstaller
    {
        private const string KeroseneReleasesApi = "https://api.github.com/repos/ACDevkit/Kerosene/releases?per_page=10";

        public sealed class InstallResult
        {
            public string TagName = "";
            public int FilesExtracted = 0;
        }

        public static InstallResult Install(string larpRoot, HashSet<string> blockedProxyDlls, Action<int, string> report)
        {
            if (Process.GetProcessesByName("larp").Length > 0 || Process.GetProcessesByName("larp-legacy").Length > 0 || Process.GetProcessesByName("AmerAsli").Length > 0)
                throw new InvalidOperationException("AMER is currently running. Please close the game before installing or updating mods.");

            ServicePointManager.SecurityProtocol |= (SecurityProtocolType)3072;
            report(4, "Checking latest Kerosene release...");

            string json = DownloadString(KeroseneReleasesApi);
            List<object> releases = MiniJson.Parse(json) as List<object>;
            if (releases == null || releases.Count == 0)
                throw new InvalidDataException("Could not read Kerosene release list from GitHub.");

            string tagName = "";
            string zipName = "";
            string zipUrl = "";
            string shaUrl = "";

            foreach (object relObj in releases)
            {
                Dictionary<string, object> rel = relObj as Dictionary<string, object>;
                if (rel == null) continue;
                List<object> assets = MiniJson.GetList(rel, "assets");
                if (assets == null) continue;

                string foundZipName = "";
                string foundZipUrl = "";
                string foundShaUrl = "";
                foreach (object aObj in assets)
                {
                    Dictionary<string, object> a = aObj as Dictionary<string, object>;
                    if (a == null) continue;
                    string name = MiniJson.GetStr(a, "name");
                    string url = MiniJson.GetStr(a, "browser_download_url");
                    if (string.IsNullOrEmpty(name) || string.IsNullOrEmpty(url)) continue;

                    if (name.EndsWith("-larp.zip", StringComparison.OrdinalIgnoreCase))
                    {
                        foundZipName = name;
                        foundZipUrl = url;
                    }
                    else if (name.IndexOf("SHA256SUMS", StringComparison.OrdinalIgnoreCase) >= 0 && name.EndsWith(".txt", StringComparison.OrdinalIgnoreCase))
                    {
                        foundShaUrl = url;
                    }
                }

                if (!string.IsNullOrEmpty(foundZipUrl))
                {
                    tagName = MiniJson.GetStr(rel, "tag_name");
                    zipName = foundZipName;
                    zipUrl = foundZipUrl;
                    shaUrl = foundShaUrl;
                    break;
                }
            }

            if (string.IsNullOrEmpty(zipUrl))
                throw new InvalidDataException("No compatible Kerosene (-larp.zip) release asset was found on GitHub.");

            string tmpZip = Path.Combine(Path.GetTempPath(), "amer-kerosene-" + Guid.NewGuid().ToString("N") + ".zip");
            try
            {
                DownloadFile(zipUrl, tmpZip, (p, detail) =>
                {
                    int overall = 5 + (int)Math.Round(p * 0.70);
                    report(overall, "Downloading Kerosene " + tagName + " " + detail);
                });

                if (!string.IsNullOrEmpty(shaUrl))
                {
                    report(77, "Verifying Kerosene SHA-256...");
                    string shaText = DownloadString(shaUrl);
                    string expected = FindShaForAsset(shaText, zipName);
                    if (!string.IsNullOrEmpty(expected))
                    {
                        string actual = ComputeSha256(tmpZip);
                        if (!string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase))
                            throw new InvalidDataException("SHA-256 mismatch on " + zipName + "\nExpected: " + expected + "\nActual: " + actual);
                    }
                }

                string modsDir = Path.Combine(larpRoot, "mods");
                Directory.CreateDirectory(modsDir);
                string modsDirFull = Path.GetFullPath(modsDir).TrimEnd('\\') + "\\";

                report(82, "Extracting ViceHook + Kerosene into mods\\...");
                int extracted = 0;
                bool sawViceHook = false;
                bool sawKeroseneAsi = false;

                using (ZipArchive zip = ZipFile.OpenRead(tmpZip))
                {
                    List<ZipArchiveEntry> entries = new List<ZipArchiveEntry>();
                    foreach (ZipArchiveEntry entry in zip.Entries)
                    {
                        if (string.IsNullOrEmpty(entry.Name)) continue; // directory entry
                        string relInMods = ExtractModsRelativePath(entry.FullName);
                        if (string.IsNullOrEmpty(relInMods)) continue;
                        entries.Add(entry);
                    }

                    for (int i = 0; i < entries.Count; i++)
                    {
                        ZipArchiveEntry entry = entries[i];
                        string relInMods = ExtractModsRelativePath(entry.FullName);
                        if (string.IsNullOrEmpty(relInMods)) continue;

                        string fileName = Path.GetFileName(relInMods);
                        bool isTopLevel = relInMods.IndexOf('\\') < 0;
                        if (isTopLevel && blockedProxyDlls != null && blockedProxyDlls.Contains(fileName))
                            continue;

                        string dst = Path.GetFullPath(Path.Combine(modsDir, relInMods));
                        if (!dst.StartsWith(modsDirFull, StringComparison.OrdinalIgnoreCase))
                            continue; // zip-slip guard

                        // Preserve existing user config on update
                        if (File.Exists(dst) &&
                            (relInMods.Equals("ViceHook.ini", StringComparison.OrdinalIgnoreCase) ||
                             relInMods.Equals(@"Kerosene\settings.ini", StringComparison.OrdinalIgnoreCase)))
                        {
                            continue;
                        }

                        string dstParent = Path.GetDirectoryName(dst);
                        if (!string.IsNullOrEmpty(dstParent)) Directory.CreateDirectory(dstParent);
                        entry.ExtractToFile(dst, true);
                        extracted++;

                        if (relInMods.Equals("ViceHook.dll", StringComparison.OrdinalIgnoreCase)) sawViceHook = true;
                        if (relInMods.Equals("Kerosene.asi", StringComparison.OrdinalIgnoreCase)) sawKeroseneAsi = true;

                        if (entries.Count > 0 && (i % 12 == 0 || i == entries.Count - 1))
                        {
                            int pct = 82 + (int)Math.Round(((i + 1) * 15.0) / entries.Count);
                            report(pct, string.Format("Extracting Kerosene ({0}/{1})...", i + 1, entries.Count));
                        }
                    }
                }

                if (!sawViceHook || !sawKeroseneAsi)
                    throw new InvalidDataException("Downloaded archive did not contain mods\\ViceHook.dll and mods\\Kerosene.asi.");

                // Ensure clean AMER defaults on first install (no startup update stall, F4 menu hotkey avoids F7 capture / F10 overlay)
                string vhIni = Path.Combine(modsDir, "ViceHook.ini");
                if (!File.Exists(vhIni))
                {
                    File.WriteAllText(vhIni, "[updates]\r\ncheck=0\r\n", new UTF8Encoding(false));
                }

                string ksDir = Path.Combine(modsDir, "Kerosene");
                Directory.CreateDirectory(ksDir);
                string ksIni = Path.Combine(ksDir, "settings.ini");
                if (!File.Exists(ksIni))
                {
                    string defaultKsIni =
                        "# AMER pre-configured hotkeys (F4 opens Kerosene; avoids F7 frame capture & F10 overlay)\r\n" +
                        "menu_key=F4\r\n" +
                        "clean_key=F3\r\n" +
                        "ghost_key=F1\r\n" +
                        "noclip_key=F11\r\n" +
                        "first_person_key=F12\r\n" +
                        "waypoint_key=End\r\n" +
                        "undo_teleport_key=Page Down\r\n" +
                        "favorites_key=Home\r\n" +
                        "screenshot_key=none\r\n";
                    File.WriteAllText(ksIni, defaultKsIni, new UTF8Encoding(false));
                }

                report(100, "Kerosene " + tagName + " ready.");
                return new InstallResult { TagName = tagName, FilesExtracted = extracted };
            }
            finally
            {
                try { if (File.Exists(tmpZip)) File.Delete(tmpZip); } catch { }
            }
        }

        private static string ExtractModsRelativePath(string zipFullName)
        {
            if (string.IsNullOrEmpty(zipFullName)) return "";
            string norm = zipFullName.Replace('/', '\\').TrimStart('\\');
            if (norm.StartsWith(@"mods\", StringComparison.OrdinalIgnoreCase))
                return norm.Substring(5);
            int idx = norm.IndexOf(@"\mods\", StringComparison.OrdinalIgnoreCase);
            if (idx >= 0)
                return norm.Substring(idx + 6);
            return "";
        }

        private static string FindShaForAsset(string shaSumsText, string fileName)
        {
            if (string.IsNullOrEmpty(shaSumsText) || string.IsNullOrEmpty(fileName)) return "";
            foreach (string raw in shaSumsText.Split(new[] { '\r', '\n' }, StringSplitOptions.RemoveEmptyEntries))
            {
                Match m = Regex.Match(raw.Trim(), @"^([0-9A-Fa-f]{64})\s+\*?(.+)$");
                if (!m.Success) continue;
                string name = Path.GetFileName(m.Groups[2].Value.Trim());
                if (string.Equals(name, fileName, StringComparison.OrdinalIgnoreCase))
                    return m.Groups[1].Value;
            }
            return "";
        }

        private static string DownloadString(string url)
        {
            HttpWebRequest req = (HttpWebRequest)WebRequest.Create(url);
            req.UserAgent = "AMER-Launcher/1.0";
            req.Accept = "application/vnd.github+json";
            req.AllowAutoRedirect = true;
            req.Timeout = 15000;
            req.ReadWriteTimeout = 15000;
            using (HttpWebResponse resp = (HttpWebResponse)req.GetResponse())
            using (StreamReader sr = new StreamReader(resp.GetResponseStream(), Encoding.UTF8))
                return sr.ReadToEnd();
        }

        private static void DownloadFile(string url, string destPath, Action<int, string> onProgress)
        {
            HttpWebRequest req = (HttpWebRequest)WebRequest.Create(url);
            req.UserAgent = "AMER-Launcher/1.0";
            req.AllowAutoRedirect = true;
            req.Timeout = 30000;
            req.ReadWriteTimeout = 30000;

            using (HttpWebResponse resp = (HttpWebResponse)req.GetResponse())
            using (Stream input = resp.GetResponseStream())
            using (FileStream output = new FileStream(destPath, FileMode.Create, FileAccess.Write, FileShare.None, 65536))
            {
                long total = resp.ContentLength;
                byte[] buf = new byte[65536];
                long received = 0;
                int lastPct = -1;
                long lastTick = 0;
                int read;
                while ((read = input.Read(buf, 0, buf.Length)) > 0)
                {
                    output.Write(buf, 0, read);
                    received += read;
                    long now = Environment.TickCount;
                    int pct = total > 0 ? (int)Math.Min(99, (received * 100L) / total) : 50;
                    if (pct != lastPct || (now - lastTick) >= 150)
                    {
                        lastPct = pct;
                        lastTick = now;
                        string detail = total > 0
                            ? string.Format(CultureInfo.InvariantCulture, "({0:F1} / {1:F1} MB)", received / 1048576.0, total / 1048576.0)
                            : string.Format(CultureInfo.InvariantCulture, "({0:F1} MB)", received / 1048576.0);
                        onProgress(pct, detail);
                    }
                }
            }
        }

        private static string ComputeSha256(string path)
        {
            using (SHA256 sha = SHA256.Create())
            using (FileStream fs = File.OpenRead(path))
                return BitConverter.ToString(sha.ComputeHash(fs)).Replace("-", "");
        }
    }

    static class MiniJson
    {
        public static object Parse(string json)
        {
            if (string.IsNullOrEmpty(json)) return null;
            int idx = 0;
            return ParseValue(json, ref idx);
        }

        public static string GetStr(Dictionary<string, object> obj, string key)
        {
            object v;
            return obj != null && obj.TryGetValue(key, out v) && v != null ? v.ToString() : "";
        }

        public static long GetLong(Dictionary<string, object> obj, string key)
        {
            object v;
            if (obj == null || !obj.TryGetValue(key, out v) || v == null) return 0;
            if (v is long) return (long)v;
            if (v is double) return (long)(double)v;
            long n;
            return long.TryParse(v.ToString(), NumberStyles.Integer, CultureInfo.InvariantCulture, out n) ? n : 0;
        }

        public static List<object> GetList(Dictionary<string, object> obj, string key)
        {
            object v;
            return obj != null && obj.TryGetValue(key, out v) ? v as List<object> : null;
        }

        private static void SkipWs(string s, ref int i)
        {
            while (i < s.Length && char.IsWhiteSpace(s[i])) i++;
        }

        private static object ParseValue(string s, ref int i)
        {
            SkipWs(s, ref i);
            if (i >= s.Length) return null;
            char c = s[i];
            if (c == '{') return ParseObject(s, ref i);
            if (c == '[') return ParseArray(s, ref i);
            if (c == '"') return ParseString(s, ref i);
            if (c == 't' && i + 4 <= s.Length && s.Substring(i, 4) == "true") { i += 4; return true; }
            if (c == 'f' && i + 5 <= s.Length && s.Substring(i, 5) == "false") { i += 5; return false; }
            if (c == 'n' && i + 4 <= s.Length && s.Substring(i, 4) == "null") { i += 4; return null; }
            return ParseNumber(s, ref i);
        }

        private static Dictionary<string, object> ParseObject(string s, ref int i)
        {
            Dictionary<string, object> map = new Dictionary<string, object>(StringComparer.Ordinal);
            i++; // '{'
            while (true)
            {
                SkipWs(s, ref i);
                if (i >= s.Length) break;
                if (s[i] == '}') { i++; break; }
                string key = ParseString(s, ref i);
                SkipWs(s, ref i);
                if (i < s.Length && s[i] == ':') i++;
                map[key] = ParseValue(s, ref i);
                SkipWs(s, ref i);
                if (i < s.Length && s[i] == ',') i++;
            }
            return map;
        }

        private static List<object> ParseArray(string s, ref int i)
        {
            List<object> list = new List<object>();
            i++; // '['
            while (true)
            {
                SkipWs(s, ref i);
                if (i >= s.Length) break;
                if (s[i] == ']') { i++; break; }
                list.Add(ParseValue(s, ref i));
                SkipWs(s, ref i);
                if (i < s.Length && s[i] == ',') i++;
            }
            return list;
        }

        private static string ParseString(string s, ref int i)
        {
            StringBuilder sb = new StringBuilder();
            i++; // '"'
            while (i < s.Length)
            {
                char c = s[i++];
                if (c == '"') break;
                if (c == '\\' && i < s.Length)
                {
                    char e = s[i++];
                    if (e == '"' || e == '\\' || e == '/') sb.Append(e);
                    else if (e == 'b') sb.Append('\b');
                    else if (e == 'f') sb.Append('\f');
                    else if (e == 'n') sb.Append('\n');
                    else if (e == 'r') sb.Append('\r');
                    else if (e == 't') sb.Append('\t');
                    else if (e == 'u' && i + 4 <= s.Length)
                    {
                        int code;
                        if (int.TryParse(s.Substring(i, 4), NumberStyles.HexNumber, CultureInfo.InvariantCulture, out code))
                            sb.Append((char)code);
                        i += 4;
                    }
                }
                else sb.Append(c);
            }
            return sb.ToString();
        }

        private static object ParseNumber(string s, ref int i)
        {
            int start = i;
            bool isFloat = false;
            while (i < s.Length)
            {
                char c = s[i];
                if (c == '.' || c == 'e' || c == 'E') isFloat = true;
                if ((c >= '0' && c <= '9') || c == '-' || c == '+' || c == '.' || c == 'e' || c == 'E') i++;
                else break;
            }
            string raw = s.Substring(start, i - start);
            if (isFloat)
            {
                double d;
                if (double.TryParse(raw, NumberStyles.Float, CultureInfo.InvariantCulture, out d)) return d;
            }
            else
            {
                long l;
                if (long.TryParse(raw, NumberStyles.Integer, CultureInfo.InvariantCulture, out l)) return l;
            }
            return 0L;
        }
    }
}
