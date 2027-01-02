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
using System.IO.Pipes;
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
[assembly: AssemblyVersion("7.0.6.0")]
[assembly: AssemblyFileVersion("7.0.6.0")]

namespace AmerLauncher
{
    static class Program
    {
        [DllImport("user32.dll")]
        private static extern bool SetProcessDPIAware();

        [STAThread]
        static int Main(string[] args)
        {
            if (args != null && args.Length == 4 && string.Equals(args[0], "--set-pagefile", StringComparison.OrdinalIgnoreCase))
            {
                return ApplyPagefileRegistry(args[1], args[2], args[3]) ? 0 : 1;
            }
            AppUpdater.CleanupStaleUpdateArtifacts(Application.ExecutablePath, args);
            try { SetProcessDPIAware(); } catch { }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            Application.Run(new LauncherForm());
            return 0;
        }

        private static bool ApplyPagefileRegistry(string pfPath, string initStr, string maxStr)
        {
            if (string.IsNullOrEmpty(pfPath) || !Regex.IsMatch(pfPath, @"^[A-Za-z]:\\pagefile\.sys$", RegexOptions.IgnoreCase))
                return false;
            int initMb, maxMb;
            if (!int.TryParse(initStr, NumberStyles.Integer, CultureInfo.InvariantCulture, out initMb)) return false;
            if (!int.TryParse(maxStr, NumberStyles.Integer, CultureInfo.InvariantCulture, out maxMb)) return false;
            if (initMb < 4096 || maxMb < initMb || maxMb > 131072) return false;
            try
            {
                using (RegistryKey k = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management", true))
                {
                    if (k == null) return false;
                    string entry = string.Format(CultureInfo.InvariantCulture, "{0} {1} {2}", pfPath, initMb, maxMb);
                    k.SetValue("PagingFiles", new string[] { entry }, RegistryValueKind.MultiString);
                }
                return true;
            }
            catch { return false; }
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

        [StructLayout(LayoutKind.Sequential)]
        private struct DXGI_QUERY_VIDEO_MEMORY_INFO
        {
            public ulong Budget;
            public ulong CurrentUsage;
            public ulong AvailableForReservation;
            public ulong CurrentReservation;
        }

        [DllImport("dxgi.dll")]
        private static extern int CreateDXGIFactory1(ref Guid riid, out IntPtr ppFactory);

        [UnmanagedFunctionPointer(CallingConvention.StdCall)]
        private delegate int EnumAdapters1Delegate(IntPtr factory, uint index, out IntPtr adapter);

        [UnmanagedFunctionPointer(CallingConvention.StdCall)]
        private delegate int GetDesc1Delegate(IntPtr adapter, out DXGI_ADAPTER_DESC1 desc);

        [UnmanagedFunctionPointer(CallingConvention.StdCall)]
        private delegate int QueryVideoMemoryInfoDelegate(IntPtr adapter3, uint nodeIndex, uint memorySegmentGroup, out DXGI_QUERY_VIDEO_MEMORY_INFO info);

        public class GpuInfo
        {
            public string Name = "Unknown GPU";
            public uint VendorId = 0;
            public ulong VramBytes = 0;
            public ulong WddmBudgetBytes = 0;
            public string DriverVersion = "";
            public int NvidiaDriverMajor = 0;
            public double VramGB { get { return VramBytes / (1024.0 * 1024.0 * 1024.0); } }
            public double WddmBudgetGB
            {
                get
                {
                    if (WddmBudgetBytes > 0) return WddmBudgetBytes / (1024.0 * 1024.0 * 1024.0);
                    return VramGB > 0.5 ? VramGB * 0.87 : 5.03;
                }
            }
            public bool IsNvidia { get { return VendorId == 0x10DE; } }
            public bool IsAmd { get { return VendorId == 0x1002; } }
            public bool IsIntel { get { return VendorId == 0x8086; } }
            public bool IsNvidia621Driver { get { return IsNvidia && NvidiaDriverMajor == 621; } }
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
                                best.WddmBudgetBytes = QueryAdapterWddmBudgetBytes(adapter);
                            }
                        }
                    }
                    finally { Marshal.Release(adapter); }
                }
            }
            catch { }
            finally { if (factory != IntPtr.Zero) Marshal.Release(factory); }
            if (best.IsNvidia)
            {
                int drvMajor;
                string drvVer = DetectNvidiaDriverVersion(best.Name, out drvMajor);
                best.DriverVersion = drvVer ?? "";
                best.NvidiaDriverMajor = drvMajor;
            }
            return best;
        }

        private static ulong QueryAdapterWddmBudgetBytes(IntPtr adapter)
        {
            if (adapter == IntPtr.Zero) return 0;
            Guid iidAdapter3 = new Guid("645967A4-1392-4310-A798-8053CE3E93FD");
            IntPtr adapter3 = IntPtr.Zero;
            try
            {
                if (Marshal.QueryInterface(adapter, ref iidAdapter3, out adapter3) == 0 && adapter3 != IntPtr.Zero)
                {
                    IntPtr vtbl3 = Marshal.ReadIntPtr(adapter3);
                    QueryVideoMemoryInfoDelegate queryMem = (QueryVideoMemoryInfoDelegate)Marshal.GetDelegateForFunctionPointer(
                        Marshal.ReadIntPtr(vtbl3, 14 * IntPtr.Size), typeof(QueryVideoMemoryInfoDelegate));
                    DXGI_QUERY_VIDEO_MEMORY_INFO info;
                    if (queryMem(adapter3, 0, 0, out info) == 0)
                        return info.Budget;
                }
            }
            catch { }
            finally
            {
                if (adapter3 != IntPtr.Zero) Marshal.Release(adapter3);
            }
            return 0;
        }

        public static string FormatNvidiaDriverVersion(string rawVersion, out int major)
        {
            major = 0;
            if (string.IsNullOrWhiteSpace(rawVersion)) return "";
            string s = rawVersion.Trim();
            string[] parts = s.Split('.');
            if (parts.Length == 4)
            {
                int p2, p3;
                if (int.TryParse(parts[2], NumberStyles.Integer, CultureInfo.InvariantCulture, out p2)
                    && int.TryParse(parts[3], NumberStyles.Integer, CultureInfo.InvariantCulture, out p3)
                    && p2 >= 11 && p2 <= 29 && p3 >= 0 && p3 <= 9999)
                {
                    major = (p2 - 10) * 100 + (p3 / 100);
                    int minor = p3 % 100;
                    return string.Format(CultureInfo.InvariantCulture, "{0}.{1:00}", major, minor);
                }
            }
            else if (parts.Length == 2)
            {
                int p0, p1;
                if (int.TryParse(parts[0], NumberStyles.Integer, CultureInfo.InvariantCulture, out p0)
                    && int.TryParse(parts[1], NumberStyles.Integer, CultureInfo.InvariantCulture, out p1)
                    && p0 >= 300 && p0 <= 1999 && p1 >= 0 && p1 <= 99)
                {
                    major = p0;
                    return string.Format(CultureInfo.InvariantCulture, "{0}.{1:00}", p0, p1);
                }
            }
            return "";
        }

        public static string DetectNvidiaDriverVersion(string preferredGpuName, out int major)
        {
            major = 0;
            const string DisplayClassKey = @"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
            string fallbackVer = "";
            int fallbackMajor = 0;
            try
            {
                using (RegistryKey cls = Registry.LocalMachine.OpenSubKey(DisplayClassKey, false))
                {
                    if (cls == null) return "";
                    string[] subNames = cls.GetSubKeyNames();
                    for (int i = 0; i < subNames.Length; i++)
                    {
                        if (subNames[i].Length != 4 || !char.IsDigit(subNames[i][0])) continue;
                        try
                        {
                            using (RegistryKey sub = cls.OpenSubKey(subNames[i], false))
                            {
                                if (sub == null) continue;
                                string matchId = (sub.GetValue("MatchingDeviceId") as string) ?? "";
                                string provider = (sub.GetValue("ProviderName") as string) ?? "";
                                bool isNv = matchId.IndexOf("VEN_10DE", StringComparison.OrdinalIgnoreCase) >= 0
                                    || provider.IndexOf("NVIDIA", StringComparison.OrdinalIgnoreCase) >= 0;
                                if (!isNv) continue;

                                string rawVer = (sub.GetValue("DriverVersion") as string) ?? "";
                                int parsedMajor;
                                string formatted = FormatNvidiaDriverVersion(rawVer, out parsedMajor);
                                if (string.IsNullOrEmpty(formatted)) continue;

                                string desc = ((sub.GetValue("DriverDesc") as string) ?? "").Trim();
                                if (!string.IsNullOrEmpty(preferredGpuName) && !string.IsNullOrEmpty(desc)
                                    && desc.Equals(preferredGpuName.Trim(), StringComparison.OrdinalIgnoreCase))
                                {
                                    major = parsedMajor;
                                    return formatted;
                                }
                                if (string.IsNullOrEmpty(fallbackVer))
                                {
                                    fallbackVer = formatted;
                                    fallbackMajor = parsedMajor;
                                }
                            }
                        }
                        catch { }
                    }
                }
            }
            catch { }
            major = fallbackMajor;
            return fallbackVer;
        }
    }

    // ========================================================================
    // Native Windows 11 Typography & Clean Display Label Formatter
    // ========================================================================
    static class UiFont
    {
        private static readonly string DisplayFamily;
        private static readonly string TextFamily;
        private static readonly string MonoFamily;

        static UiFont()
        {
            HashSet<string> installed = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            try
            {
                using (System.Drawing.Text.InstalledFontCollection ifc = new System.Drawing.Text.InstalledFontCollection())
                {
                    foreach (FontFamily ff in ifc.Families) installed.Add(ff.Name);
                }
            }
            catch { }

            DisplayFamily = installed.Contains("Segoe UI Variable Display") ? "Segoe UI Variable Display"
                : (installed.Contains("Bahnschrift") ? "Bahnschrift" : "Segoe UI");
            TextFamily = installed.Contains("Segoe UI Variable Text") ? "Segoe UI Variable Text" : "Segoe UI";
            MonoFamily = installed.Contains("Cascadia Mono") ? "Cascadia Mono" : "Consolas";
        }

        public static Font Display(float size, bool bold = true) { return new Font(DisplayFamily, size, bold ? FontStyle.Bold : FontStyle.Regular); }
        public static Font Text(float size, bool bold = false) { return new Font(TextFamily, size, bold ? FontStyle.Bold : FontStyle.Regular); }
        public static Font Semi(float size) { return new Font(TextFamily, size, FontStyle.Bold); }
        public static Font Mono(float size, bool bold = false) { return new Font(MonoFamily, size, bold ? FontStyle.Bold : FontStyle.Regular); }

        public static string FormatLabel(string raw)
        {
            if (string.IsNullOrEmpty(raw)) return "";
            string k = raw.Trim();
            switch (k.ToLowerInvariant())
            {
                case "auto": return "Auto";
                case "default": return "Default";
                case "off": return "Off";
                case "on": return "On";
                case "boost": return "Boost";
                case "none": return "Unbound";
                case "dlss": return "DLSS";
                case "dlss-mfg": return "DLSS MFG";
                case "fsr": return "FSR";
                case "xess": return "XeSS";
                case "dittosr": return "DittoSR";
                case "mvfg": return "MVFG";
                case "ditto": return "Ditto";
                case "series-s": return "Series S";
                case "series-x": return "Series X";
                case "borderless": return "Borderless";
                case "fullscreen": return "Fullscreen";
                case "windowed": return "Windowed";
                case "minimize": return "Minimize";
                case "close": return "Close";
                case "keep": return "Keep Open";
                case "playstation": return "PlayStation";
                case "xbox": return "Xbox";
                case "keys": return "Keyboard";
                case "low": return "Low";
                case "medium": return "Medium";
                case "high": return "High";
                case "ultra": return "Ultra";
                case "full": return "Full";
                case "1 level down": return "1 Level Down";
                case "2 levels down": return "2 Levels Down";
                case "centered": return "Centered";
                case "screen edges": return "Edges";
                case "tap": return "Tap";
                case "holda": return "Hold A";
                case "click": return "Click Stick";
                case "hold": return "Hold Stick";
                default: return k;
            }
        }
    }

    // ========================================================================
    // AMER 7.0 Obsidian Carbon Palette (Dark-Only + Dual Native/Classic Accent)
    // ========================================================================
    class Palette
    {
        public bool IsDark { get { return true; } }
        public bool IsClassic;
        public Color Bg, BgElevated, Surface, SurfaceHover, Border, BorderStrong;
        public Color Fg, FgMuted, FgSubtle, Accent, AccentHover, AccentLight, AccentDark, AccentFg, Ok, Warn, Danger;

        public static Palette Dark(bool classic = false)
        {
            return new Palette
            {
                IsClassic = classic,
                Bg = Color.FromArgb(11, 12, 15),           // #0B0C0F
                BgElevated = Color.FromArgb(19, 21, 26),   // #13151A
                Surface = Color.FromArgb(26, 29, 36),      // #1A1D24
                SurfaceHover = Color.FromArgb(36, 40, 51), // #242833
                Border = Color.FromArgb(35, 38, 46),       // #23262E
                BorderStrong = Color.FromArgb(56, 60, 71), // #383C47
                Fg = Color.FromArgb(245, 246, 248),        // #F5F6F8
                FgMuted = Color.FromArgb(161, 168, 184),   // #A1A8B8
                FgSubtle = Color.FromArgb(108, 115, 132),  // #6C7384
                Accent = classic ? Color.FromArgb(217, 161, 59) : Color.FromArgb(217, 33, 54),       // #D9A13B / #D92136
                AccentHover = classic ? Color.FromArgb(235, 178, 73) : Color.FromArgb(238, 45, 67),  // #EBB249 / #EE2D43
                AccentLight = classic ? Color.FromArgb(244, 200, 108) : Color.FromArgb(244, 92, 118),
                AccentDark = classic ? Color.FromArgb(168, 122, 36) : Color.FromArgb(176, 25, 42),
                AccentFg = classic ? Color.FromArgb(18, 14, 5) : Color.FromArgb(255, 255, 255),
                Ok = Color.FromArgb(52, 211, 153),         // #34D399
                Warn = Color.FromArgb(251, 191, 36),       // #FBBF24
                Danger = Color.FromArgb(244, 63, 94)       // #F43F5E
            };
        }
    }

    // ========================================================================
    // Verified settings.ini Definitions (matches crates/larp-game/src/settings.rs)
    // ========================================================================
    class SettingDef
    {
        public string Key, Label, About, Category, EngineScope;
        public string[] Choices;
        public SettingDef(string key, string label, string about, string category, string[] choices, string engineScope = "both")
        {
            Key = key; Label = label; About = about; Category = category; Choices = choices; EngineScope = engineScope ?? "both";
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

        // Native-canonical key names accepted cleanly by BOTH Native PC (hustler-pc) AND Classic (larp-src RENAMED table).
        public static readonly Dictionary<string, string> ClassicToNativeKeys = BuildReverseMap();

        private static Dictionary<string, string> BuildReverseMap()
        {
            Dictionary<string, string> rev = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            foreach (var kv in RenamedKeys) rev[kv.Value] = kv.Key;
            return rev;
        }

        // Main Graphics tab: clean everyday player settings
        private static readonly string[] DENSITY = new[] { "default", "0%", "10%", "25%", "40%", "50%", "65%", "75%", "85%", "100%", "125%", "150%" };
        public static readonly SettingDef[] MainGraphicsDefs = new SettingDef[]
        {
            new SettingDef("texture_detail", "Texture Quality", "Lower settings save video memory.", "Graphics", new[] { "default", "full", "1 level down", "2 levels down" }),
            new SettingDef("crowd_density", "Crowd Density", "Pedestrian population across the city.", "Graphics", DENSITY),
            new SettingDef("traffic_density", "Traffic Density", "Vehicle density on roads and parking areas.", "Graphics", DENSITY),
            new SettingDef("directional_shadow_quality", "Sun Shadows", "Primary sunlight shadow detail.", "Graphics", QUALITY),
            new SettingDef("sun_shadow_sharpness", "Sun Shadow Sharpness", "Crispness of sunlight shadow edges.", "Graphics", new[] { "default", "100%", "150%", "200%", "300%", "400%", "600%" }, "native"),
            new SettingDef("shadow_soft_shadows", "Soft Shadows", "Smoothness of shadow edges.", "Graphics", QUALITY),
            new SettingDef("local_shadow_quality", "Local Shadows", "Shadows cast by street and indoor lights.", "Graphics", QUALITY),
            new SettingDef("global_illumination_quality", "Global Illumination", "Indirect bounced lighting quality.", "Graphics", QUALITY),
            new SettingDef("reflection_quality", "Reflections", "Surface and environment reflection quality.", "Graphics", QUALITY),
            new SettingDef("volumetrics_quality", "Volumetrics", "Fog, clouds, and light shafts.", "Graphics", QUALITY),
            new SettingDef("water_quality", "Water Quality", "Ocean and water surface detail.", "Graphics", QUALITY),
            new SettingDef("particle_quality", "Particles", "Smoke, sparks, and weather effects.", "Graphics", QUALITY),
            new SettingDef("draw_scale", "Draw Distance Scale", "Master distance scale for objects, grass, and culling.", "Graphics", new[] { "default", "50%", "65%", "75%", "85%", "100%", "125%", "150%" }, "native"),
            new SettingDef("object_detail_distance", "Object Distance", "Draw distance for world detail.", "Graphics", DIST),
            new SettingDef("grass_lod", "Grass Distance", "Draw distance for grass and foliage.", "Graphics", DIST),
            new SettingDef("depth_of_field", "Depth of Field", "Background blur during gameplay and cutscenes.", "Graphics", SWITCH),
            new SettingDef("motion_blur", "Motion Blur", "Camera and movement blur.", "Graphics", SWITCH),
            new SettingDef("vignette", "Vignette", "Darkened screen borders.", "Graphics", SWITCH),
            new SettingDef("aim_vignette", "Aim Vignette", "Screen darkening while aiming or driving fast.", "Graphics", SWITCH, "native"),
            new SettingDef("dark_edges", "Dark Screen Edges", "Subtle border darkening around the frame.", "Graphics", SWITCH, "native"),
            new SettingDef("heat_haze", "Heat Haze", "Air shimmer over hot roads and ground.", "Graphics", SWITCH, "native"),
            new SettingDef("film_grain", "Film Grain", "Subtle film grain texture.", "Graphics", SWITCH),
            new SettingDef("chromatic_aberration", "Chromatic Aberration", "Color fringing near screen edges.", "Graphics", SWITCH),
            new SettingDef("lens_flares", "Lens Flares", "Bright camera glare and lens flares.", "Graphics", SWITCH),
            new SettingDef("color_filter", "Color Filter", "Optical de-wash and color grading on the 3D scene (default: Next-Gen; HUD untouched).", "Graphics", new[] { "default", "Off", "Natural", "Next-Gen", "Vice", "Noir", "Sunset", "Bleach", "Neon", "Gold" }),
            new SettingDef("yellow_filter", "Yellow Tint Filter", "Strength of the game's built-in warm yellow-green timecycle tint (default: 60%; 0% = removed at source, 100% = vanilla; zero FPS cost).", "Graphics", new[] { "default", "0%", "5%", "10%", "15%", "20%", "25%", "30%", "35%", "40%", "45%", "50%", "55%", "60%", "65%", "70%", "75%", "80%", "85%", "90%", "95%", "100%" }, "native"),
            new SettingDef("color_filter_strength", "Filter Strength", "Intensity of the active color filter.", "Graphics", new[] { "default", "25%", "50%", "75%", "100%" }),
            new SettingDef("filter_black_level", "Black Level", "Extra smooth black-floor de-wash to deepen shadows without crushing.", "Graphics", new[] { "default", "0%", "25%", "50%", "75%", "100%" }),
            new SettingDef("filter_vibrance", "Vibrance", "Color richness without oversaturating skin tones.", "Graphics", new[] { "default", "-20%", "-10%", "0%", "+10%", "+20%", "+30%", "+40%" }),
            new SettingDef("filter_contrast", "Contrast", "Light and shadow contrast balance.", "Graphics", new[] { "default", "-15%", "-10%", "-5%", "0%", "+5%", "+10%", "+15%", "+20%", "+25%" }),
            new SettingDef("filter_sharpen", "Filter Sharpen", "Subtle edge sharpening on the game scene.", "Graphics", new[] { "default", "off", "0.1", "0.2", "0.3", "0.4", "0.5" }),
            new SettingDef("exposure", "Exposure", "Scene brightness adjustment.", "Graphics", new[] { "default", "-2.0", "-1.5", "-1.0", "-0.75", "-0.5", "-0.25", "0.0", "+0.25", "+0.5", "+0.75", "+1.0", "+1.5", "+2.0" }),
            new SettingDef("gamma", "Gamma", "Display gamma curve.", "Graphics", new[] { "default", "0","1","2","3","4","5","6","7","8","9","10","11","12","13","14","15","16","17","18","19","20","21","22","23","24","25","26","27","28","29","30" }),
            new SettingDef("first_person", "First-Person View", "Enable first-person camera (F7 in-game).", "Graphics", SWITCH),
            new SettingDef("first_person_fov", "First-Person FOV", "Field of view in first-person mode.", "Graphics", new[] { "default", "60", "65", "70", "75", "80", "85", "90", "95", "100", "110" }, "native"),
            new SettingDef("hud_scale", "HUD Scale", "Size of the radar and HUD.", "Graphics", new[] { "default", "50%", "75%", "100%", "125%", "150%" }, "classic"),
            new SettingDef("hud_placement", "HUD Placement", "Radar alignment on ultrawide monitors.", "Graphics", new[] { "default", "centered", "screen edges" }, "classic"),
            new SettingDef("language", "Menu Language", "Language used for the in-game menu.", "Graphics", new[] { "default", "en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW", "es", "pt-BR", "ru", "it" }, "classic")
        };

        // Full Advanced engine settings (searchable & filterable)
        public static readonly SettingDef[] AdvancedGraphicsDefs = new SettingDef[]
        {
            new SettingDef("output_size", "Output Buffer Size", "Screen matches window size for sharper UI text when playing below native resolution.", "Display", new[] { "default", "picture", "screen" }, "native"),
            new SettingDef("panel_scale", "F9 Overlay Size", "Size of the F9 performance overlay text and box.", "Display", new[] { "default", "50%", "75%", "100%", "125%", "150%", "200%", "250%" }, "native"),
            new SettingDef("panel_side", "F9 Overlay Side", "Top corner position for the F9 performance overlay.", "Display", new[] { "default", "right", "left" }, "native"),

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
            new SettingDef("nvapi_cvv", "NVAPI CPU-Visible VRAM", "For ReBAR NVIDIA GPUs on older Windows.", "Textures", SWITCH, "classic"),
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
        public string EngineMode = "Auto";
        public bool NativeShaderSwap = true;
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
        public bool DiscordRpc = true;
        public bool RayTracing = true;
        public const int CurrentConfigSchemaVersion = 700;
        public const int CurrentPreset4GbVersion = 5;
        public int ConfigSchemaVersion = 0;
        public string VramMode = "Auto";
        public int Preset4GbVersion = 0;
        public bool Optimize6GbVram = false;
        public string Pre6GbConsole = "";
        public string Pre6GbStreamBudget = "";
        public string Pre6GbUpscalerScale = "";
        public string Pre4GbResolution = "";
        public string Pre4GbFrameGen = "";
        public string Pre4GbDlssRr = "";
        public bool Force60Hz = false;
        public bool NoTearing = false;
        public bool HdrOutput = false;
        public bool StrictTiledAlias = false;
        public string TuningMode = "Auto";
        public bool FpsBoost = false;
        public bool DualSense = false;
        public string DsTriggers = "auto";
        public string DsTriggerStrength = "strong";
        public string DsLightbar = "dynamic";
        public string DsHaptics = "auto";
        public string DsHapticsGain = "8";
        public string DsTouchpad = "on";
        public string PerfOverlay = "off";
        public string GameLanguage = "auto";
        public string MenuFpsCap = "default";
        public string HdrPaperWhite = "auto";
        public string HdrMaxNits = "auto";
        public bool StretchAspect = false;
        public string ControlsMode = "auto";
        public bool Trainer = false;
        public bool DlssRr = false;
        public string DlssRrPreset = "F";
        public bool RrPromptDismissed = false;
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

        public static string AlignResolution(int w, int h)
        {
            int aw = Math.Max(640, w & ~15);
            int ah = Math.Max(360, h & ~1);
            return string.Format(CultureInfo.InvariantCulture, "{0}x{1}", aw, ah);
        }

        public static string NormalizeResolutionString(string raw)
        {
            if (string.IsNullOrWhiteSpace(raw)) return "Auto";
            string trimmed = raw.Trim();
            if (trimmed.Equals("Auto", StringComparison.OrdinalIgnoreCase)) return "Auto";
            string s = trimmed.ToLowerInvariant().Replace(" ", "").Replace("*", "x").Replace("\u00D7", "x");
            string[] parts = s.Split('x');
            int w, h;
            if (parts.Length == 2
                && int.TryParse(parts[0], NumberStyles.Integer, CultureInfo.InvariantCulture, out w)
                && int.TryParse(parts[1], NumberStyles.Integer, CultureInfo.InvariantCulture, out h)
                && w >= 640 && w <= 7680 && h >= 480 && h <= 4320)
            {
                return AlignResolution(w, h);
            }
            return trimmed;
        }

        public static LauncherConfig CreateAutoDefault(NativeApi.GpuInfo gpu, Size nativeRes)
        {
            LauncherConfig c = new LauncherConfig();
            if (gpu.Is4GbVram && (nativeRes.Width > 1280 || nativeRes.Height > 720))
                c.Resolution = "1280x720";
            else
                c.Resolution = AlignResolution(nativeRes.Width, nativeRes.Height);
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
            // 4 GB uses 720p + Quality (0.667 -> 854x480 internal, sharper than 720p*0.50=360p while saving ~350-450 MiB VRAM);
            // 6 GB uses 1080p + Performance (0.50); 8 GB+ keeps native + Quality (0.667).
            c.UpscalerScale = gpu.Is4GbVram ? "0.667" : (gpu.IsLowVram ? "0.50" : "0.667");
            c.FrameGen = "off";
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
                        case "theme": break; // dark-only
                        case "engine_mode": c.EngineMode = NormalizeEngineMode(v); break;
                        case "native_shader_swap": c.NativeShaderSwap = b; break;
                        case "gpu_mode": c.GpuMode = NormalizeGpuModeConfig(v); break;
                        case "console": c.Console = v; break;
                        case "fps_cap":
                        case "target_fps":
                            if (v.Equals("uncap", StringComparison.OrdinalIgnoreCase) || v == "0" || v == "240" || v == "1000" || v == "144")
                            {
                                c.FpsCap = "120";
                            }
                            else
                            {
                                int customFps;
                                if (int.TryParse(v, NumberStyles.Integer, CultureInfo.InvariantCulture, out customFps))
                                {
                                    int clamped = Math.Max(15, Math.Min(120, customFps));
                                    c.FpsCap = clamped.ToString(CultureInfo.InvariantCulture);
                                }
                            }
                            break;
                        case "resolution": c.Resolution = NormalizeResolutionString(v); break;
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
                        case "discord_rpc": c.DiscordRpc = b; break;
                        case "ray_tracing": c.RayTracing = b; break;
                        case "vram_mode": c.VramMode = NormalizeVramMode(v); hasVramMode = true; break;
                        case "config_version":
                            int cv;
                            if (int.TryParse(v, NumberStyles.Integer, CultureInfo.InvariantCulture, out cv)) c.ConfigSchemaVersion = cv;
                            break;
                        case "preset_4gb_version":
                            int p4v;
                            if (int.TryParse(v, out p4v)) c.Preset4GbVersion = p4v;
                            break;
                        case "optimize_6gb_vram": c.Optimize6GbVram = b; break;
                        case "pre6gb_console": c.Pre6GbConsole = v; break;
                        case "pre6gb_stream_budget": c.Pre6GbStreamBudget = v; break;
                        case "pre6gb_upscaler_scale": c.Pre6GbUpscalerScale = v; break;
                        case "pre4gb_resolution": c.Pre4GbResolution = string.IsNullOrWhiteSpace(v) ? "" : NormalizeResolutionString(v); break;
                        case "pre4gb_frame_gen": c.Pre4GbFrameGen = v; break;
                        case "pre4gb_dlss_rr": c.Pre4GbDlssRr = v; break;
                        case "force_60hz": c.Force60Hz = b; break;
                        case "no_tearing": c.NoTearing = b; break;
                        case "hdr_output": c.HdrOutput = b; break;
                        case "strict_tiled_alias": c.StrictTiledAlias = b; break;
                        case "tuning_mode": c.TuningMode = NormalizeTuningMode(v); break;
                        case "fps_boost": c.FpsBoost = b; break;
                        case "dualsense": c.DualSense = b; break;
                        case "ds_triggers": c.DsTriggers = NormalizeChoice(v, new[] { "auto", "on", "off" }, "auto"); break;
                        case "ds_trigger_strength": c.DsTriggerStrength = NormalizeChoice(v, new[] { "strong", "medium", "weak", "off" }, "strong"); break;
                        case "ds_lightbar": c.DsLightbar = NormalizeChoice(v, new[] { "dynamic", "off", "blue", "red", "amber", "magenta", "white" }, "dynamic"); break;
                        case "ds_haptics": c.DsHaptics = NormalizeChoice(v, new[] { "auto", "on", "off" }, "auto"); break;
                        case "ds_haptics_gain": c.DsHapticsGain = NormalizeChoice(v, new[] { "0", "4", "6", "8", "10", "12", "14" }, "8"); break;
                        case "ds_touchpad": c.DsTouchpad = NormalizeChoice(v, new[] { "on", "split", "off" }, "on"); break;
                        case "perf_overlay": c.PerfOverlay = NormalizeChoice(v, new[] { "off", "mini", "full" }, "off"); break;
                        case "game_language": c.GameLanguage = string.IsNullOrWhiteSpace(v) ? "auto" : v.Trim(); break;
                        case "menu_fps_cap": c.MenuFpsCap = NormalizeChoice(v, new[] { "default", "30", "60", "90", "120", "0" }, "default"); break;
                        case "hdr_paper_white": c.HdrPaperWhite = NormalizeChoice(v, new[] { "auto", "120", "160", "203", "250", "300", "400", "500" }, "auto"); break;
                        case "hdr_max_nits": c.HdrMaxNits = NormalizeChoice(v, new[] { "auto", "400", "600", "800", "1000", "1500", "2000" }, "auto"); break;
                        case "stretch_aspect": c.StretchAspect = b; break;
                        case "controls_mode": c.ControlsMode = NormalizeChoice(v, new[] { "auto", "mnk", "pad" }, "auto"); break;
                        case "trainer": c.Trainer = b; break;
                        case "dlss_rr": c.DlssRr = b; break;
                        case "dlss_rr_preset": c.DlssRrPreset = (v == "D" || v == "E" || v == "F") ? v : "F"; break;
                        case "rr_prompt_dismissed": c.RrPromptDismissed = b; break;
                        case "disabled_mods": break; // deprecated: mods now toggle cleanly via .disabled files on disk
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
                if (string.Equals(c.TuningMode, "Auto", StringComparison.OrdinalIgnoreCase))
                {
                    string effV = string.Equals(c.VramMode, "Auto", StringComparison.OrdinalIgnoreCase) ? gpu.RecommendedVramMode : c.VramMode;
                    if (c.FpsBoost) c.TuningMode = "Boost";
                    else if (!string.Equals(effV, "Off", StringComparison.OrdinalIgnoreCase)) c.TuningMode = "Tuned";
                    else c.TuningMode = "Stock";
                }
            }
            catch { }
            return c;
        }

        public static string NormalizeTuningMode(string raw)
        {
            if (string.IsNullOrEmpty(raw)) return "Auto";
            if (raw.Equals("stock", StringComparison.OrdinalIgnoreCase)) return "Stock";
            if (raw.Equals("tuned", StringComparison.OrdinalIgnoreCase)) return "Tuned";
            if (raw.Equals("boost", StringComparison.OrdinalIgnoreCase)) return "Boost";
            return "Auto";
        }

        public void Save(string path)
        {
            StringBuilder sb = new StringBuilder();
            sb.AppendLine("; AMER Launcher Config");
            sb.AppendLine("[launcher]");
            sb.AppendLine("config_version = " + ConfigSchemaVersion);
            sb.AppendLine("engine_mode = " + EngineMode);
            sb.AppendLine("native_shader_swap = " + (NativeShaderSwap ? "1" : "0"));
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
            sb.AppendLine("discord_rpc = " + (DiscordRpc ? "1" : "0"));
            sb.AppendLine("ray_tracing = " + (RayTracing ? "1" : "0"));
            sb.AppendLine("vram_mode = " + VramMode);
            sb.AppendLine("preset_4gb_version = " + Preset4GbVersion);
            sb.AppendLine("optimize_6gb_vram = " + (Optimize6GbVram ? "1" : "0"));
            sb.AppendLine("pre6gb_console = " + Pre6GbConsole);
            sb.AppendLine("pre6gb_stream_budget = " + Pre6GbStreamBudget);
            sb.AppendLine("pre6gb_upscaler_scale = " + Pre6GbUpscalerScale);
            sb.AppendLine("pre4gb_resolution = " + Pre4GbResolution);
            sb.AppendLine("pre4gb_frame_gen = " + Pre4GbFrameGen);
            sb.AppendLine("pre4gb_dlss_rr = " + Pre4GbDlssRr);
            sb.AppendLine("force_60hz = " + (Force60Hz ? "1" : "0"));
            sb.AppendLine("no_tearing = " + (NoTearing ? "1" : "0"));
            sb.AppendLine("hdr_output = " + (HdrOutput ? "1" : "0"));
            sb.AppendLine("strict_tiled_alias = " + (StrictTiledAlias ? "1" : "0"));
            sb.AppendLine("tuning_mode = " + TuningMode);
            sb.AppendLine("fps_boost = " + (FpsBoost ? "1" : "0"));
            sb.AppendLine("dualsense = " + (DualSense ? "1" : "0"));
            sb.AppendLine("ds_triggers = " + DsTriggers);
            sb.AppendLine("ds_trigger_strength = " + DsTriggerStrength);
            sb.AppendLine("ds_lightbar = " + DsLightbar);
            sb.AppendLine("ds_haptics = " + DsHaptics);
            sb.AppendLine("ds_haptics_gain = " + DsHapticsGain);
            sb.AppendLine("ds_touchpad = " + DsTouchpad);
            sb.AppendLine("perf_overlay = " + PerfOverlay);
            sb.AppendLine("game_language = " + GameLanguage);
            sb.AppendLine("menu_fps_cap = " + MenuFpsCap);
            sb.AppendLine("hdr_paper_white = " + HdrPaperWhite);
            sb.AppendLine("hdr_max_nits = " + HdrMaxNits);
            sb.AppendLine("stretch_aspect = " + (StretchAspect ? "1" : "0"));
            sb.AppendLine("controls_mode = " + ControlsMode);
            sb.AppendLine("trainer = " + (Trainer ? "1" : "0"));
            sb.AppendLine("dlss_rr = " + (DlssRr ? "1" : "0"));
            sb.AppendLine("dlss_rr_preset = " + DlssRrPreset);
            sb.AppendLine("rr_prompt_dismissed = " + (RrPromptDismissed ? "1" : "0"));
            sb.AppendLine("ultimate_edition = " + (UltimateEdition ? "1" : "0"));
            sb.AppendLine("vice_city_pack = " + (ViceCityPack ? "1" : "0"));
            sb.AppendLine("mods_enabled = " + (ModsEnabled ? "1" : "0"));
            sb.AppendLine("mod_host_name = " + ModHostName);
            File.WriteAllText(path, sb.ToString(), new UTF8Encoding(false));
        }

        public static string NormalizeEngineMode(string raw)
        {
            if (string.IsNullOrEmpty(raw)) return "Auto";
            if (raw.StartsWith("Native", StringComparison.OrdinalIgnoreCase)) return "Native PC";
            if (raw.StartsWith("Classic", StringComparison.OrdinalIgnoreCase)) return "Classic";
            return "Auto";
        }

        public static string NormalizeChoice(string raw, string[] allowed, string fallback)
        {
            if (string.IsNullOrWhiteSpace(raw) || allowed == null) return fallback;
            string t = raw.Trim();
            foreach (string a in allowed)
                if (string.Equals(a, t, StringComparison.OrdinalIgnoreCase)) return a;
            return fallback;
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
    // Modular Keybind Logic (UI-Agnostic — Native PC bindings.ini & Classic controls.ini)
    // Default Preset: GTA V / RDR2 PC Standard Layout
    // ========================================================================
    sealed class KeybindDef
    {
        public readonly string Category;
        public readonly string Label;
        public readonly string Description;
        public readonly string NativeKey;
        public readonly string ClassicKey;
        public readonly string NativeDefault;
        public readonly string ClassicDefault;

        public KeybindDef(string cat, string label, string desc, string nativeKey, string classicKey, string nativeDef, string classicDef)
        {
            Category = cat;
            Label = label;
            Description = desc;
            NativeKey = nativeKey;
            ClassicKey = classicKey;
            NativeDefault = nativeDef;
            ClassicDefault = classicDef;
        }
    }

    static class KeybindManager
    {
        // GTA V / RDR2 PC Default Keybindings for both Native PC (bindings.ini) and Classic (controls.ini)
        public static readonly KeybindDef[] All = new[]
        {
            // Movement
            new KeybindDef("Movement", "Move Forward / Gas", "Walk forward or accelerate in vehicles.", "MoveUp", "move_up", "W", "W"),
            new KeybindDef("Movement", "Move Back / Brake", "Walk backward or brake and reverse.", "MoveDown", "move_down", "S", "S"),
            new KeybindDef("Movement", "Move / Steer Left", "Strafe left or steer left.", "MoveLeft", "move_left", "A", "A"),
            new KeybindDef("Movement", "Move / Steer Right", "Strafe right or steer right.", "MoveRight", "move_right", "D", "D"),
            new KeybindDef("Movement", "Sprint", "Hold or tap to sprint on foot.", "A", "crouch", "Shift, Enter", "SHIFT"),
            new KeybindDef("Movement", "Auto-Sprint Key", "Optional dedicated sprint key using Sprint Mode (tap/hold/toggle); 'none' uses Sprint directly.", "Sprint", null, "none", null),
            new KeybindDef("Movement", "Jump / Climb", "Jump, vault, and climb.", "X", "sprint", "Space, X", "SPACE"),
            new KeybindDef("Movement", "Crouch / Stealth", "Toggle crouch or stealth.", "LS", "reload", "Ctrl", "CTRL"),
            new KeybindDef("Movement", "Walk Slowly", "Hold to walk slowly on foot.", null, "walk", null, "ALT"),

            // Combat & Aim
            new KeybindDef("Combat", "Shoot / Fire", "Fire your weapon.", "RT", "shoot_key", "Mouse1", "X"),
            new KeybindDef("Combat", "Aim Weapon", "Aim down sights or lock on.", "LT", "aim_key", "Mouse2", "Z"),
            new KeybindDef("Combat", "Reload / Melee", "Reload weapon or melee attack.", "B", "jump", "R, Backspace", "R"),
            new KeybindDef("Combat", "Take Cover / Car Fire", "Take cover on foot or shoot from vehicles.", "RB", "cover", "Q, Mouse5", "Q, MOUSE5"),
            new KeybindDef("Combat", "Weapon Wheel", "Hold to open the weapon wheel.", "LB", "weapon_wheel", "Tab", "TAB"),
            new KeybindDef("Combat", "Quick Throw", "Throw grenades or explosives while aiming.", "QuickThrow", null, "G", null),
            new KeybindDef("Combat", "Switch Aim Shoulder", "Swap camera shoulder while aiming.", "SwitchShoulder", null, "X", null),
            new KeybindDef("Combat", "Special Ability", "Activate special ability focus.", "Focus", "focus", "CapsLock, Mouse4", "CAPSLOCK, MOUSE4"),

            // On-Foot Actions
            new KeybindDef("Actions", "Enter / Exit Vehicle", "Enter or exit nearby vehicles.", "Y", "enter_vehicle", "F", "F"),
            new KeybindDef("Actions", "Interact", "Context action, pick up, or talk.", "DpadRight", "interact", "E, Right", "E"),
            new KeybindDef("Actions", "Look Behind", "Look behind you on foot or in vehicles.", "RS", "look_behind", "C, Mouse3", "C, MOUSE3"),
            new KeybindDef("Actions", "Swim Dive", "Dive underwater while swimming.", "Dive", null, "Ctrl", null),
            new KeybindDef("Actions", "Confirm", "Confirm selection in menus.", null, "confirm", null, "ENTER"),
            new KeybindDef("Actions", "Cancel / Back", "Go back in menus.", null, "cancel", null, "BACKSPACE"),

            // Vehicle & Driving
            new KeybindDef("Vehicle", "Handbrake", "Engage handbrake or drift.", "Handbrake", "handbrake", "Space", "SPACE"),
            new KeybindDef("Vehicle", "Horn", "Sound the vehicle horn (kept separate from E interact).", "Horn", "horn", "N", "E"),
            new KeybindDef("Vehicle", "Headlights", "Toggle vehicle headlights.", "Headlights", "headlights", "H", "H"),
            new KeybindDef("Vehicle", "Drive-By Aim", "Aim from inside a vehicle without braking.", "VehicleAim", null, "Mouse2", null),
            new KeybindDef("Vehicle", "Radio Wheel", "Open the radio station wheel.", null, "radio_wheel", null, "Q"),

            // Aircraft
            new KeybindDef("Aircraft", "Yaw Left", "Turn rudder left while flying.", "AircraftYawLeft", "flight_yaw_left", "Q", "Q, NUM7"),
            new KeybindDef("Aircraft", "Yaw Right", "Turn rudder right while flying.", "AircraftYawRight", "flight_yaw_right", "E", "E, NUM9"),
            new KeybindDef("Aircraft", "Pitch Down", "Tilt aircraft nose down.", "AircraftPitchForward", "flight_pitch_down", "Shift", "SHIFT, NUM8, I"),
            new KeybindDef("Aircraft", "Pitch Up", "Tilt aircraft nose up.", "AircraftPitchBack", "flight_pitch_up", "Ctrl", "CTRL, NUM5, K"),
            new KeybindDef("Aircraft", "Landing Gear", "Toggle landing gear.", "AircraftGear", "flight_gear", "G", "G"),

            // UI, Camera & Phone
            new KeybindDef("Interface", "Pause Menu", "Open the pause menu.", "Menu", "menu", "Esc", "ESC"),
            new KeybindDef("Interface", "Camera / Map", "Change camera view or open map.", "View", "view", "V", "V"),
            new KeybindDef("Interface", "Phone / Up", "Open phone or D-Pad Up.", "DpadUp", "dpad_up", "Up", "UP, T"),
            new KeybindDef("Interface", "D-Pad Down", "Quick navigation down.", "DpadDown", "dpad_down", "Down", "DOWN"),
            new KeybindDef("Interface", "D-Pad Left", "Vehicle menu or D-Pad Left.", "DpadLeft", "dpad_left", "Left", "LEFT"),
            new KeybindDef("Interface", "D-Pad Right", "D-Pad Right.", null, "dpad_right", null, "RIGHT"),
            new KeybindDef("Interface", "Mouse to Right Stick", "Hold for stick minigames.", "RightStickMouse", "right_stick_mouse", "Alt", "ALT")
        };

        public static string GetBindingsPath(string larpRoot, bool isNativePc)
        {
            if (isNativePc)
                return Path.Combine(larpRoot, @"bin\native\bindings.ini");
            return Path.Combine(larpRoot, "controls.ini");
        }

        public static Dictionary<string, string> ReadIni(string path)
        {
            Dictionary<string, string> map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            if (string.IsNullOrEmpty(path) || !File.Exists(path)) return map;
            try
            {
                foreach (string raw in File.ReadAllLines(path, Encoding.UTF8))
                {
                    string line = raw.Trim();
                    if (line.Length == 0 || line.StartsWith("#") || line.StartsWith(";")) continue;
                    int hash = line.IndexOf('#');
                    if (hash >= 0) line = line.Substring(0, hash).Trim();
                    int semi = line.IndexOf(';');
                    if (semi >= 0) line = line.Substring(0, semi).Trim();
                    int eq = line.IndexOf('=');
                    if (eq <= 0) continue;
                    string k = line.Substring(0, eq).Trim();
                    string v = line.Substring(eq + 1).Trim();
                    if (k.Length > 0) map[k] = v;
                }
            }
            catch { }
            return map;
        }

        public static void UpsertKeys(string path, Dictionary<string, string> updates, bool isNativePc)
        {
            if (string.IsNullOrEmpty(path) || updates == null || updates.Count == 0) return;
            string dir = Path.GetDirectoryName(path);
            if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
            if (!File.Exists(path)) ApplyGtaRdrPreset(path, isNativePc, false);

            List<string> lines = File.Exists(path)
                ? new List<string>(File.ReadAllLines(path, Encoding.UTF8))
                : new List<string>();

            HashSet<string> written = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            for (int i = 0; i < lines.Count; i++)
            {
                string trimmed = lines[i].Trim();
                if (trimmed.Length == 0 || trimmed.StartsWith("#") || trimmed.StartsWith(";")) continue;
                int eq = trimmed.IndexOf('=');
                if (eq <= 0) continue;
                string k = trimmed.Substring(0, eq).Trim();
                string newVal;
                if (updates.TryGetValue(k, out newVal))
                {
                    lines[i] = k + " = " + newVal;
                    written.Add(k);
                }
            }
            foreach (var kv in updates)
            {
                if (!written.Contains(kv.Key))
                    lines.Add(kv.Key + " = " + kv.Value);
            }
            File.WriteAllLines(path, lines.ToArray(), new UTF8Encoding(false));
        }

        public static bool IsKeyboardMouseEnabled(Dictionary<string, string> ini, bool isNativePc)
        {
            if (ini == null) return true;
            string v;
            if (!ini.TryGetValue(isNativePc ? "Enabled" : "enabled", out v) || string.IsNullOrWhiteSpace(v))
                return true;
            string t = v.Trim();
            return !(t == "0" || t.Equals("false", StringComparison.OrdinalIgnoreCase) || t.Equals("off", StringComparison.OrdinalIgnoreCase));
        }

        public static void SetKeyboardMouseEnabledBoth(string larpRoot, bool enabled)
        {
            string v = enabled ? "1" : "0";
            Dictionary<string, string> nat = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            nat["Enabled"] = v;
            UpsertKeys(GetBindingsPath(larpRoot, true), nat, true);

            Dictionary<string, string> cls = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            cls["enabled"] = v;
            UpsertKeys(GetBindingsPath(larpRoot, false), cls, false);
        }

        public static void ApplyGtaRdrPreset(string path, bool isNativePc, bool preserveSens = true)
        {
            string dir = Path.GetDirectoryName(path);
            if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);

            Dictionary<string, string> prev = preserveSens ? ReadIni(path) : new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            StringBuilder sb = new StringBuilder();
            if (isNativePc)
            {
                string kbmEnabled = IsKeyboardMouseEnabled(prev, true) ? "1" : "0";
                string sens = prev.ContainsKey("Sensitivity") ? prev["Sensitivity"] : (prev.ContainsKey("StickSensitivity") ? prev["StickSensitivity"] : "0.135");
                string aimSens = prev.ContainsKey("AimSensitivity") ? prev["AimSensitivity"] : "0.0015";
                string invY = prev.ContainsKey("InvertY") ? prev["InvertY"] : "0";
                string prompts = prev.ContainsKey("Prompts") ? prev["Prompts"] : "auto";
                string kbDrv = prev.ContainsKey("KeyboardDriving") ? prev["KeyboardDriving"] : "1";
                string autoCtr = prev.ContainsKey("VehicleAutoCenter") ? prev["VehicleAutoCenter"] : "auto";
                string sprintMode = prev.ContainsKey("SprintMode") ? prev["SprintMode"] : "tap";
                string wheelSw = prev.ContainsKey("WheelWeaponSwitch") ? prev["WheelWeaponSwitch"] : "1";

                sb.AppendLine("# AMER Native PC Keybindings (GTA V / RDR2 PC Default Preset)");
                sb.AppendLine("# Editable easily in AMER Launcher -> Settings -> Controls, or live via F10 -> Controls.");
                sb.AppendLine("# Live hotkeys: F5 = on-foot mode, F6 = cursor lock, F8 = auto-center, [/] = AimSensitivity");
                sb.AppendLine("Enabled = " + kbmEnabled);
                sb.AppendLine("Sensitivity = " + sens);
                sb.AppendLine("NativeAim = 1");
                sb.AppendLine("AimSensitivity = " + aimSens);
                sb.AppendLine("InvertY = " + invY);
                sb.AppendLine("MenuMouse = 1");
                sb.AppendLine("Prompts = " + prompts);
                sb.AppendLine("AutoPadLayout = 1");
                sb.AppendLine("KeyboardDriving = " + kbDrv);
                sb.AppendLine("VehicleAutoCenter = " + autoCtr);
                sb.AppendLine("NativeActions = 1");
                sb.AppendLine("WheelWeaponSwitch = " + wheelSw);
                sb.AppendLine("SprintMode = " + sprintMode);
                foreach (KeybindDef d in All)
                {
                    if (!string.IsNullOrEmpty(d.NativeKey) && !string.IsNullOrEmpty(d.NativeDefault))
                        sb.AppendLine(d.NativeKey + " = " + d.NativeDefault);
                }
                sb.AppendLine("LookUp = I");
                sb.AppendLine("LookDown = K");
                sb.AppendLine("LookLeft = J");
                sb.AppendLine("LookRight = L");
            }
            else
            {
                string kbmEnabled = IsKeyboardMouseEnabled(prev, false) ? "1" : "0";
                string sens = prev.ContainsKey("sensitivity") ? prev["sensitivity"] : "1.50";
                string invY = prev.ContainsKey("invert_y") ? prev["invert_y"] : "0";
                string kbDrv = prev.ContainsKey("keyboard_driving") ? prev["keyboard_driving"] : "1";
                string autoCtr = prev.ContainsKey("vehicle_auto_center") ? prev["vehicle_auto_center"] : "0";

                sb.AppendLine("# AMER Classic Keybindings (GTA V / RDR2 PC Default Preset)");
                sb.AppendLine("# Editable easily in AMER Launcher -> Settings -> Controls, or live via F10 -> Controls.");
                sb.AppendLine("enabled = " + kbmEnabled);
                sb.AppendLine("profile = custom");
                sb.AppendLine("sensitivity = " + sens);
                sb.AppendLine("invert_y = " + invY);
                sb.AppendLine("keyboard_driving = " + kbDrv);
                sb.AppendLine("vehicle_auto_center = " + autoCtr);
                foreach (KeybindDef d in All)
                {
                    if (!string.IsNullOrEmpty(d.ClassicKey) && !string.IsNullOrEmpty(d.ClassicDefault))
                        sb.AppendLine(d.ClassicKey + " = " + d.ClassicDefault);
                }
                sb.AppendLine("pause = P");
                sb.AppendLine("map = none");
                sb.AppendLine("left_stick_drag = MOUSE4");
                sb.AppendLine("right_stick_drag = MOUSE5");
                sb.AppendLine("flight_throttle_up = W, NUMADD");
                sb.AppendLine("flight_throttle_down = S, NUMSUBTRACT");
                sb.AppendLine("flight_roll_left = A, NUM4");
                sb.AppendLine("flight_roll_right = D, NUM6");
                sb.AppendLine("flight_fire = SPACE, NUM0");
            }
            File.WriteAllText(path, sb.ToString(), new UTF8Encoding(false));
        }

        public static void EnsureExistsWithPreset(string larpRoot, bool isNativePc)
        {
            string p = GetBindingsPath(larpRoot, isNativePc);
            if (!File.Exists(p))
            {
                try { ApplyGtaRdrPreset(p, isNativePc, false); } catch { }
            }
        }

        public static string FormatTokensForEngine(string raw, bool toNativePc)
        {
            if (string.IsNullOrWhiteSpace(raw)) return "none";
            string[] parts = raw.Split(new[] { ',' }, StringSplitOptions.RemoveEmptyEntries);
            List<string> outParts = new List<string>();
            foreach (string part in parts)
            {
                string t = part.Trim();
                if (t.Length == 0) continue;
                if (string.Equals(t, "none", StringComparison.OrdinalIgnoreCase)) return "none";
                if (!toNativePc)
                {
                    if (string.Equals(t, "0x6B", StringComparison.OrdinalIgnoreCase)) t = "NUMADD";
                    else if (string.Equals(t, "0x6D", StringComparison.OrdinalIgnoreCase)) t = "NUMSUBTRACT";
                    else t = t.ToUpperInvariant();
                }
                else
                {
                    switch (t.ToUpperInvariant())
                    {
                        case "SHIFT": t = "Shift"; break;
                        case "CTRL": t = "Ctrl"; break;
                        case "ALT": t = "Alt"; break;
                        case "SPACE": t = "Space"; break;
                        case "TAB": t = "Tab"; break;
                        case "CAPSLOCK": t = "CapsLock"; break;
                        case "ENTER": t = "Enter"; break;
                        case "BACKSPACE": t = "Backspace"; break;
                        case "ESC": t = "Esc"; break;
                        case "UP": t = "Up"; break;
                        case "DOWN": t = "Down"; break;
                        case "LEFT": t = "Left"; break;
                        case "RIGHT": t = "Right"; break;
                        case "MOUSE1": t = "Mouse1"; break;
                        case "MOUSE2": t = "Mouse2"; break;
                        case "MOUSE3": t = "Mouse3"; break;
                        case "MOUSE4": t = "Mouse4"; break;
                        case "MOUSE5": t = "Mouse5"; break;
                        case "NUMADD": t = "0x6B"; break;
                        case "NUMSUBTRACT": t = "0x6D"; break;
                    }
                }
                outParts.Add(t);
            }
            return outParts.Count == 0 ? "none" : string.Join(", ", outParts.ToArray());
        }

        public static void ApplyGtaRdrPresetBoth(string larpRoot, bool preserveSens = true)
        {
            ApplyGtaRdrPreset(GetBindingsPath(larpRoot, true), true, preserveSens);
            ApplyGtaRdrPreset(GetBindingsPath(larpRoot, false), false, preserveSens);
        }

        private static string EnsureNativeMenuAltKey(string formatted, string altKey)
        {
            if (string.IsNullOrWhiteSpace(formatted) || string.Equals(formatted, "none", StringComparison.OrdinalIgnoreCase))
                return "none";
            string[] parts = formatted.Split(new[] { ',' }, StringSplitOptions.RemoveEmptyEntries);
            if (parts.Length != 1) return formatted;
            if (string.Equals(parts[0].Trim(), altKey, StringComparison.OrdinalIgnoreCase)) return formatted;
            return parts[0].Trim() + ", " + altKey;
        }

        private static bool IsMouseTokenList(string raw)
        {
            if (string.IsNullOrWhiteSpace(raw)) return false;
            foreach (string part in raw.Split(new[] { ',' }, StringSplitOptions.RemoveEmptyEntries))
            {
                string t = part.Trim().ToUpperInvariant();
                if (t == "MOUSE1" || t == "MOUSE2" || t == "MOUSE3" || t == "MOUSE4" || t == "MOUSE5" || t == "LMB" || t == "RMB" || t == "MMB")
                    return true;
            }
            return false;
        }

        public static string SyncBindingToBoth(string larpRoot, KeybindDef def, string rawVal, bool sourceIsNative = true)
        {
            if (def == null) return "none";
            bool isTriggerPair = string.Equals(def.NativeKey, "RT", StringComparison.OrdinalIgnoreCase)
                || string.Equals(def.NativeKey, "LT", StringComparison.OrdinalIgnoreCase);
            bool hasMouseTok = IsMouseTokenList(rawVal);

            // Prevent overwriting Native RT=Mouse1/LT=Mouse2 with Classic keyboard fallbacks (X/Z),
            // and prevent overwriting Classic shoot_key/aim_key fallbacks with Mouse1/Mouse2.
            bool writeNative = !string.IsNullOrEmpty(def.NativeKey) && (!isTriggerPair || sourceIsNative || hasMouseTok);
            bool writeClassic = !string.IsNullOrEmpty(def.ClassicKey) && (!isTriggerPair || !sourceIsNative || !hasMouseTok);

            string savedNat = null;
            string savedCls = null;
            if (writeNative)
            {
                string natVal = FormatTokensForEngine(rawVal, true);
                if (string.Equals(def.NativeKey, "A", StringComparison.OrdinalIgnoreCase))
                    natVal = EnsureNativeMenuAltKey(natVal, "Enter");
                else if (string.Equals(def.NativeKey, "B", StringComparison.OrdinalIgnoreCase))
                    natVal = EnsureNativeMenuAltKey(natVal, "Backspace");
                else if (string.Equals(def.NativeKey, "DpadRight", StringComparison.OrdinalIgnoreCase))
                    natVal = EnsureNativeMenuAltKey(natVal, "Right");
                savedNat = natVal;
                var uNat = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                uNat[def.NativeKey] = natVal;
                UpsertKeys(GetBindingsPath(larpRoot, true), uNat, true);
            }
            if (writeClassic)
            {
                string clsVal = FormatTokensForEngine(rawVal, false);
                savedCls = clsVal;
                var uCls = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                uCls["profile"] = "custom";
                uCls[def.ClassicKey] = clsVal;
                UpsertKeys(GetBindingsPath(larpRoot, false), uCls, false);
            }
            return (sourceIsNative ? savedNat : savedCls) ?? FormatTokensForEngine(rawVal, sourceIsNative);
        }

        public static string KeyToToken(Keys keyCode, bool isNativePc)
        {
            Keys k = keyCode & Keys.KeyCode;
            if (k >= Keys.A && k <= Keys.Z) return k.ToString();
            if (k >= Keys.D0 && k <= Keys.D9) return ((char)('0' + (k - Keys.D0))).ToString();
            if (k >= Keys.NumPad0 && k <= Keys.NumPad9) return (isNativePc ? "Num" : "NUM") + (k - Keys.NumPad0);
            if (isNativePc && IsReservedNativeKey(k)) return null;
            if (k >= Keys.F1 && k <= Keys.F12) return k.ToString();
            switch (k)
            {
                case Keys.ShiftKey:
                case Keys.LShiftKey:
                case Keys.RShiftKey: return isNativePc ? "Shift" : "SHIFT";
                case Keys.ControlKey:
                case Keys.LControlKey:
                case Keys.RControlKey: return isNativePc ? "Ctrl" : "CTRL";
                case Keys.Menu:
                case Keys.LMenu:
                case Keys.RMenu: return isNativePc ? "Alt" : "ALT";
                case Keys.Space: return isNativePc ? "Space" : "SPACE";
                case Keys.Tab: return isNativePc ? "Tab" : "TAB";
                case Keys.Capital: return isNativePc ? "CapsLock" : "CAPSLOCK";
                case Keys.Return: return isNativePc ? "Enter" : "ENTER";
                case Keys.Back: return isNativePc ? "Backspace" : "BACKSPACE";
                case Keys.Escape: return isNativePc ? "Esc" : "ESC";
                case Keys.Up: return isNativePc ? "Up" : "UP";
                case Keys.Down: return isNativePc ? "Down" : "DOWN";
                case Keys.Left: return isNativePc ? "Left" : "LEFT";
                case Keys.Right: return isNativePc ? "Right" : "RIGHT";
                case Keys.Insert: return isNativePc ? "Insert" : "INSERT";
                case Keys.Delete: return isNativePc ? "Delete" : "DELETE";
                case Keys.Home: return isNativePc ? "Home" : "HOME";
                case Keys.End: return isNativePc ? "End" : "END";
                case Keys.PageUp: return isNativePc ? "PageUp" : "PAGEUP";
                case Keys.PageDown: return isNativePc ? "PageDown" : "PAGEDOWN";
                case Keys.OemSemicolon: return isNativePc ? "Semicolon" : "SEMICOLON";
                case Keys.Oemplus: return isNativePc ? "Equals" : "EQUALS";
                case Keys.Oemcomma: return isNativePc ? "Comma" : "COMMA";
                case Keys.OemMinus: return isNativePc ? "Minus" : "MINUS";
                case Keys.OemPeriod: return isNativePc ? "Period" : "PERIOD";
                case Keys.OemQuestion: return isNativePc ? "Slash" : "SLASH";
                case Keys.Oemtilde: return isNativePc ? "Grave" : "GRAVE";
                case Keys.OemOpenBrackets: return isNativePc ? "LBracket" : "LBRACKET";
                case Keys.OemPipe: return isNativePc ? "Backslash" : "BACKSLASH";
                case Keys.OemCloseBrackets: return isNativePc ? "RBracket" : "RBRACKET";
                case Keys.OemQuotes: return isNativePc ? "Quote" : "QUOTE";
                case Keys.Add: return isNativePc ? "0x6B" : "NUMADD";
                case Keys.Subtract: return isNativePc ? "0x6D" : "NUMSUBTRACT";
                default: return null;
            }
        }

        public static string MouseToToken(MouseButtons btn, bool isNativePc)
        {
            switch (btn)
            {
                case MouseButtons.Left: return isNativePc ? "Mouse1" : "MOUSE1";
                case MouseButtons.Right: return isNativePc ? "Mouse2" : "MOUSE2";
                case MouseButtons.Middle: return isNativePc ? "Mouse3" : "MOUSE3";
                case MouseButtons.XButton1: return isNativePc ? "Mouse4" : "MOUSE4";
                case MouseButtons.XButton2: return isNativePc ? "Mouse5" : "MOUSE5";
                default: return null;
            }
        }
        public static bool IsReservedNativeKey(Keys keyCode)
        {
            Keys k = keyCode & Keys.KeyCode;
            return k >= Keys.F5 && k <= Keys.F10;
        }
    }

    sealed class KeyCaptureDialog : Form
    {
        public string CapturedToken { get; private set; }
        public bool WantsManualText { get; private set; }
        private readonly bool _isNativePc;
        private readonly Label _lblPrompt;

        public KeyCaptureDialog(string actionLabel, string currentValue, bool isNativePc, Palette pal)
        {
            _isNativePc = isNativePc;
            Text = "Bind Key — " + actionLabel;
            FormBorderStyle = FormBorderStyle.FixedDialog;
            StartPosition = FormStartPosition.CenterParent;
            MaximizeBox = false;
            MinimizeBox = false;
            ShowInTaskbar = false;
            ClientSize = new Size(420, 210);
            BackColor = pal.Surface;
            ForeColor = pal.Fg;
            KeyPreview = true;
            HandleCreated += (s, e) => NativeApi.SetTitleBarTheme(Handle, pal.IsDark);

            Label lblTitle = new Label
            {
                Text = actionLabel,
                Location = new Point(20, 16),
                Size = new Size(380, 26),
                Font = UiFont.Display(11.4f, true),
                ForeColor = pal.Fg
            };
            Label lblCur = new Label
            {
                Text = "Current: " + (string.IsNullOrWhiteSpace(currentValue) || currentValue.Equals("none", StringComparison.OrdinalIgnoreCase) ? "Unbound" : currentValue),
                Location = new Point(20, 44),
                Size = new Size(380, 20),
                Font = UiFont.Text(8.8f),
                ForeColor = pal.FgMuted
            };

            Panel captureBox = new Panel
            {
                Location = new Point(20, 72),
                Size = new Size(380, 76),
                BackColor = pal.BgElevated,
                BorderStyle = BorderStyle.FixedSingle,
                Cursor = Cursors.Hand
            };
            Label lblPrompt = new Label
            {
                Text = "Press any keyboard key\nor click Mouse1–Mouse5 inside this box\n(Esc = Cancel · Delete = Unbind)",
                Dock = DockStyle.Fill,
                TextAlign = ContentAlignment.MiddleCenter,
                Font = UiFont.Semi(9.2f),
                ForeColor = pal.Accent,
                BackColor = Color.Transparent
            };
            _lblPrompt = lblPrompt;
            MouseEventHandler onMouse = (s, e) =>
            {
                string tok = KeybindManager.MouseToToken(e.Button, _isNativePc);
                if (!string.IsNullOrEmpty(tok))
                {
                    CapturedToken = tok;
                    DialogResult = DialogResult.OK;
                    Close();
                }
            };
            captureBox.MouseDown += onMouse;
            lblPrompt.MouseDown += onMouse;
            captureBox.Controls.Add(lblPrompt);

            Button btnClear = new Button { Text = "Unbind", Location = new Point(20, 162), Size = new Size(104, 32), FlatStyle = FlatStyle.Flat, BackColor = pal.BgElevated, ForeColor = pal.Fg, Font = UiFont.Text(8.6f) };
            btnClear.Click += (s, e) => { CapturedToken = "none"; DialogResult = DialogResult.OK; Close(); };

            Button btnManual = new Button { Text = "Multi-Key Text...", Location = new Point(132, 162), Size = new Size(132, 32), FlatStyle = FlatStyle.Flat, BackColor = pal.BgElevated, ForeColor = pal.Fg, Font = UiFont.Text(8.6f) };
            btnManual.Click += (s, e) => { WantsManualText = true; DialogResult = DialogResult.Retry; Close(); };

            Button btnCancel = new Button { Text = "Cancel", Location = new Point(310, 162), Size = new Size(90, 32), FlatStyle = FlatStyle.Flat, BackColor = pal.BgElevated, ForeColor = pal.FgMuted, Font = UiFont.Text(8.6f) };
            btnCancel.Click += (s, e) => { DialogResult = DialogResult.Cancel; Close(); };

            Controls.AddRange(new Control[] { lblTitle, lblCur, captureBox, btnClear, btnManual, btnCancel });
        }

        protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
        {
            Keys k = keyData & Keys.KeyCode;
            if (k == Keys.Escape)
            {
                DialogResult = DialogResult.Cancel;
                Close();
                return true;
            }
            if (k == Keys.Delete)
            {
                CapturedToken = "none";
                DialogResult = DialogResult.OK;
                Close();
                return true;
            }
            if (_isNativePc && KeybindManager.IsReservedNativeKey(k))
            {
                _lblPrompt.Text = k.ToString() + " is reserved for AMER hotkeys (F5–F10).\nPress another key or click Mouse1–Mouse5.";
                return true;
            }
            string tok = KeybindManager.KeyToToken(k, _isNativePc);
            if (!string.IsNullOrEmpty(tok))
            {
                CapturedToken = tok;
                DialogResult = DialogResult.OK;
                Close();
                return true;
            }
            return base.ProcessCmdKey(ref msg, keyData);
        }

        protected override void OnKeyDown(KeyEventArgs e)
        {
            base.OnKeyDown(e);
            Keys k = e.KeyCode;
            if (k == Keys.Escape) { DialogResult = DialogResult.Cancel; Close(); return; }
            if (k == Keys.Delete) { CapturedToken = "none"; DialogResult = DialogResult.OK; Close(); return; }
            if (_isNativePc && KeybindManager.IsReservedNativeKey(k))
            {
                _lblPrompt.Text = k.ToString() + " is reserved for AMER hotkeys (F5–F10).\nPress another key or click Mouse1–Mouse5.";
                return;
            }
            string tok = KeybindManager.KeyToToken(k, _isNativePc);
            if (!string.IsNullOrEmpty(tok))
            {
                CapturedToken = tok;
                DialogResult = DialogResult.OK;
                Close();
            }
        }
    }

    // ========================================================================
    // Modular Real Mods Manager (Zero Proxy Guard, Real .disabled Disk Toggle)
    // Works natively with ViceHook.dll (.asi), AmerHustler.exe (Native PC), & AmerAsli.exe (Classic)
    // ========================================================================
    sealed class ModEntry
    {
        public string DisplayName;
        public string FullPath;
        public bool IsEnabled;
        public bool IsAsi;
    }

    static class ModManager
    {
        private const string DisabledSuffix = ".disabled";

        public static bool IsSupportedModFile(string path, out string displayName, out bool isEnabled, out bool isAsi)
        {
            displayName = "";
            isEnabled = false;
            isAsi = false;
            string name = Path.GetFileName(path);
            if (string.IsNullOrEmpty(name)) return false;

            if (name.EndsWith(".dll" + DisabledSuffix, StringComparison.OrdinalIgnoreCase))
            {
                displayName = name.Substring(0, name.Length - DisabledSuffix.Length);
                isEnabled = false;
                isAsi = false;
                return true;
            }
            if (name.EndsWith(".asi" + DisabledSuffix, StringComparison.OrdinalIgnoreCase))
            {
                displayName = name.Substring(0, name.Length - DisabledSuffix.Length);
                isEnabled = false;
                isAsi = true;
                return true;
            }
            if (name.EndsWith(".dll", StringComparison.OrdinalIgnoreCase))
            {
                displayName = name;
                isEnabled = true;
                isAsi = false;
                return true;
            }
            if (name.EndsWith(".asi", StringComparison.OrdinalIgnoreCase))
            {
                displayName = name;
                isEnabled = true;
                isAsi = true;
                return true;
            }
            return false;
        }

        public static List<ModEntry> ScanMods(string modsDir)
        {
            Dictionary<string, ModEntry> byName = new Dictionary<string, ModEntry>(StringComparer.OrdinalIgnoreCase);
            if (string.IsNullOrEmpty(modsDir) || !Directory.Exists(modsDir)) return new List<ModEntry>();
            try
            {
                foreach (string fullPath in Directory.GetFiles(modsDir))
                {
                    string disp; bool enabled; bool isAsi;
                    if (!IsSupportedModFile(fullPath, out disp, out enabled, out isAsi)) continue;
                    ModEntry existing;
                    if (!byName.TryGetValue(disp, out existing) || (enabled && !existing.IsEnabled))
                    {
                        byName[disp] = new ModEntry
                        {
                            DisplayName = disp,
                            FullPath = fullPath,
                            IsEnabled = enabled,
                            IsAsi = isAsi
                        };
                    }
                }
            }
            catch { }
            return byName.Values.OrderBy(m => m.DisplayName, StringComparer.OrdinalIgnoreCase).ToList();
        }

        public static bool SetModEnabled(string modsDir, string displayName, bool enable, out string error)
        {
            error = null;
            if (string.IsNullOrEmpty(modsDir) || string.IsNullOrEmpty(displayName)) return false;
            string activePath = Path.Combine(modsDir, displayName);
            string disabledPath = activePath + DisabledSuffix;
            try
            {
                if (enable)
                {
                    if (File.Exists(activePath))
                    {
                        if (File.Exists(disabledPath)) { try { File.Delete(disabledPath); } catch { } }
                        return true;
                    }
                    if (File.Exists(disabledPath))
                    {
                        File.Move(disabledPath, activePath);
                        return true;
                    }
                }
                else
                {
                    if (File.Exists(disabledPath) && !File.Exists(activePath)) return true;
                    if (File.Exists(activePath))
                    {
                        if (File.Exists(disabledPath)) File.Delete(disabledPath);
                        File.Move(activePath, disabledPath);
                        return true;
                    }
                }
            }
            catch (Exception ex)
            {
                error = ex.Message;
                return false;
            }
            return true;
        }

        public static int CountActiveMods(string modsDir)
        {
            return ScanMods(modsDir).Count(m => m.IsEnabled);
        }

        public static bool HasAnyMods(string modsDir)
        {
            return ScanMods(modsDir).Count > 0;
        }

        public static bool HasKeroseneInstalled(string modsDir)
        {
            if (string.IsNullOrEmpty(modsDir)) return false;
            bool hasVh = File.Exists(Path.Combine(modsDir, "ViceHook.dll")) || File.Exists(Path.Combine(modsDir, "ViceHook.dll" + DisabledSuffix));
            bool hasKer = File.Exists(Path.Combine(modsDir, "Kerosene.asi")) || File.Exists(Path.Combine(modsDir, "Kerosene.asi" + DisabledSuffix));
            return hasVh && hasKer;
        }

        public static void EnsureKeroseneEnabled(string modsDir)
        {
            string err;
            SetModEnabled(modsDir, "ViceHook.dll", true, out err);
            SetModEnabled(modsDir, "Kerosene.asi", true, out err);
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
                "language", "resolution", "output_size", "display_mode", "live_vsync", "hdr", "frame_rate",
                "panel_scale", "panel_side",
                "upscaler", "upscaler_mode", "upscaler_sharpening", "upscaler_sharpener",
                "hud_placement", "hud_scale", "exposure", "frame_generation", "frame_generator", "reflex",
                "texture_detail", "nvapi_cvv", "first_person", "first_person_fov", "scaling_mode", "taa",
                "motion_blur", "motion_blur_limit", "motion_blur_scale", "gamma", "sync_interval",
                "draw_scale", "sun_shadow_sharpness", "crowd_density", "traffic_density",
                "depth_of_field", "vignette", "aim_vignette", "dark_edges", "heat_haze",
                "film_grain", "chromatic_aberration", "lens_flares", "color_filter", "yellow_filter", "color_filter_strength", "filter_black_level",
                "filter_vibrance", "filter_contrast", "filter_sharpen", "ray_reconstruction", "rr_preset"
            };

            Dictionary<string, string> merged = Load(iniPath);
            foreach (var kv in updates)
            {
                string canonical = kv.Key;
                string renamed;
                if (SettingsCatalog.RenamedKeys.TryGetValue(canonical, out renamed)) canonical = renamed;
                if (string.IsNullOrEmpty(kv.Value) || kv.Value.Equals("default", StringComparison.OrdinalIgnoreCase))
                    merged.Remove(canonical);
                else
                    merged[canonical] = kv.Value;
            }

            // Write Native-canonical key names (`lod_scale`, `tex_lod_scale_*`, `ped_max_texture_quality`, etc.)
            // which are read natively by Native PC AND mapped cleanly by Classic's RENAMED table (zero warnings on either).
            List<KeyValuePair<string, string>> outPairs = new List<KeyValuePair<string, string>>();
            foreach (var kv in merged)
            {
                string diskKey = kv.Key;
                string nativeKey;
                if (SettingsCatalog.ClassicToNativeKeys.TryGetValue(diskKey, out nativeKey)) diskKey = nativeKey;
                outPairs.Add(new KeyValuePair<string, string>(diskKey, kv.Value));
            }

            StringBuilder sb = new StringBuilder();
            sb.AppendLine("; Managed by AMER Launcher");
            sb.AppendLine("[picture]");
            foreach (var kv in outPairs.Where(p => picSet.Contains(p.Key))) sb.AppendLine(kv.Key + " = " + kv.Value);
            sb.AppendLine();
            sb.AppendLine("[untested]");
            foreach (var kv in outPairs.Where(p => !picSet.Contains(p.Key))) sb.AppendLine(kv.Key + " = " + kv.Value);
            File.WriteAllText(iniPath, sb.ToString(), new UTF8Encoding(false));
        }

        public static string ScaleToModeName(string rawScale)
        {
            double sc;
            if (!double.TryParse((rawScale ?? "").Trim(), NumberStyles.Float, CultureInfo.InvariantCulture, out sc))
                return "quality";
            if (sc >= 0.95) return "native";
            if (sc >= 0.72) return "ultra quality";
            if (sc >= 0.62) return "quality";
            if (sc >= 0.54) return "balanced";
            if (sc >= 0.42) return "performance";
            return "ultra performance";
        }

        public static string ModeNameToScale(string rawMode)
        {
            if (string.IsNullOrWhiteSpace(rawMode)) return null;
            string t = rawMode.Trim().ToLowerInvariant();
            switch (t)
            {
                case "native": case "dlaa": return "1.00";
                case "ultra quality": case "ultra_quality": return "0.77";
                case "quality": return "0.667";
                case "balanced": return "0.58";
                case "performance": return "0.50";
                case "ultra performance": case "ultra_performance": return "0.333";
            }
            double sc;
            if (double.TryParse(t.TrimEnd('%'), NumberStyles.Float, CultureInfo.InvariantCulture, out sc))
            {
                if (t.EndsWith("%")) sc /= 100.0;
                if (sc >= 0.30 && sc <= 1.05) return sc.ToString("0.###", CultureInfo.InvariantCulture);
            }
            return null;
        }

        public static Dictionary<string, string> LoadMenuStyle(string larpRoot)
        {
            Dictionary<string, string> map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            if (string.IsNullOrEmpty(larpRoot)) return map;
            string path = Path.Combine(larpRoot, @"data\7952987A\menu_style.ini");
            if (!File.Exists(path)) return map;
            try
            {
                foreach (string raw in File.ReadAllLines(path, Encoding.UTF8))
                {
                    string line = raw.Trim();
                    if (line.Length == 0 || line.StartsWith("#") || line.StartsWith(";")) continue;
                    int eq = line.IndexOf('=');
                    if (eq <= 0) continue;
                    string k = line.Substring(0, eq).Trim();
                    string v = line.Substring(eq + 1);
                    int cmt = v.IndexOfAny(new[] { ';', '#' });
                    if (cmt >= 0) v = v.Substring(0, cmt);
                    v = v.Trim();
                    if (k.Length > 0 && v.Length > 0) map[k] = v;
                }
            }
            catch { }
            return map;
        }

        public static void SaveMenuStyle(string larpRoot, Dictionary<string, string> updates)
        {
            if (string.IsNullOrEmpty(larpRoot) || updates == null || updates.Count == 0) return;
            string path = Path.Combine(larpRoot, @"data\7952987A\menu_style.ini");
            string dir = Path.GetDirectoryName(path);
            if (!Directory.Exists(dir)) Directory.CreateDirectory(dir);
            Dictionary<string, string> map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            if (File.Exists(path))
            {
                try
                {
                    foreach (string raw in File.ReadAllLines(path, Encoding.UTF8))
                    {
                        string line = raw.Trim();
                        if (line.Length == 0 || line.StartsWith("#") || line.StartsWith(";")) continue;
                        int eq = line.IndexOf('=');
                        if (eq <= 0) continue;
                        string k = line.Substring(0, eq).Trim();
                        string v = line.Substring(eq + 1).Trim();
                        if (k.Length > 0) map[k] = v;
                    }
                }
                catch { }
            }
            if (!map.ContainsKey("style")) map["style"] = "new";
            foreach (var kv in updates)
            {
                if (string.IsNullOrEmpty(kv.Value)) map.Remove(kv.Key);
                else map[kv.Key] = kv.Value;
            }
            StringBuilder sb = new StringBuilder();
            foreach (var kv in map) sb.AppendLine(kv.Key + " = " + kv.Value);
            File.WriteAllText(path, sb.ToString(), new UTF8Encoding(false));
        }
    }

    // ========================================================================
    // Portable Export / Import Settings (Compatible with AMER Launcher & Classic F10 [larp-settings])
    // ========================================================================
    static class SettingsShareManager
    {
        public const string DefaultFileName = "amer-settings-export.ini";
        private const int MaxFileBytes = 1024 * 1024;

        private static readonly HashSet<string> MachineExcludedKeys = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
        {
            "stream_budget", "card_budget", "vram_mode", "gpu_mode", "config_version",
            "preset_4gb_version", "optimize_6gb_vram", "pre6gb_console", "pre6gb_stream_budget",
            "pre6gb_upscaler_scale", "pre4gb_resolution", "pre4gb_frame_gen", "pre4gb_dlss_rr",
            "rr_prompt_dismissed", "mod_host_name", "game_dir"
        };

        private static readonly HashSet<string> PortableLauncherKeys = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
        {
            "engine_mode", "native_shader_swap", "console", "fps_cap", "resolution", "display_mode",
            "upscaler", "upscaler_scale", "dlss_preset", "frame_gen", "frame_generator", "reflex",
            "sharpening", "prompts", "force_af", "after_launch", "skip_intro", "ray_tracing",
            "force_60hz", "no_tearing", "hdr_output", "strict_tiled_alias", "tuning_mode", "fps_boost",
            "dualsense", "ds_triggers", "ds_trigger_strength", "ds_lightbar", "ds_haptics",
            "ds_haptics_gain", "ds_touchpad", "perf_overlay", "game_language", "menu_fps_cap",
            "hdr_paper_white", "hdr_max_nits", "stretch_aspect", "controls_mode", "trainer",
            "dlss_rr", "dlss_rr_preset", "ultimate_edition", "vice_city_pack", "mods_enabled"
        };

        private static readonly HashSet<string> ExtraSettingsIniKeys = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
        {
            "resolution", "display_mode", "live_vsync", "hdr", "frame_rate",
            "upscaler", "upscaler_mode", "upscaler_sharpening", "ray_reconstruction", "rr_preset",
            "frame_generation", "frame_generator", "reflex", "output_size", "panel_scale", "panel_side"
        };

        public sealed class ImportReport
        {
            public int SettingsCount;
            public int LauncherCount;
            public int ControlsCount;
            public int SkippedCount;
            public string BackupStamp = "";
        }

        public static bool IsExcludedKey(string key)
        {
            if (string.IsNullOrWhiteSpace(key)) return true;
            string k = key.Trim().ToLowerInvariant();
            if (MachineExcludedKeys.Contains(k)) return true;
            if (k.EndsWith("_dir") || k.EndsWith("_id")) return true;
            return k.Contains("path") || k.Contains("folder") || k.Contains("dll")
                || k.Contains("device") || k.Contains("guid") || k.Contains("serial");
        }

        public static bool LooksLikePath(string value)
        {
            if (string.IsNullOrEmpty(value)) return false;
            return value.Contains(":\\") || value.Contains(":/") || value.StartsWith("\\\\")
                || value.StartsWith("/") || value.Contains("\\");
        }

        private static HashSet<string> BuildAllowedSettingsKeys()
        {
            HashSet<string> set = new HashSet<string>(ExtraSettingsIniKeys, StringComparer.OrdinalIgnoreCase);
            foreach (SettingDef d in SettingsCatalog.MainGraphicsDefs) set.Add(d.Key);
            foreach (SettingDef d in SettingsCatalog.AdvancedGraphicsDefs) set.Add(d.Key);
            foreach (var kv in SettingsCatalog.RenamedKeys) { set.Add(kv.Key); set.Add(kv.Value); }
            return set;
        }

        public static string RenderExport(string larpRoot, LauncherConfig cfg, bool isNative)
        {
            StringBuilder sb = new StringBuilder();
            sb.AppendLine("; AMER Portable Settings Export (machine-specific paths & VRAM budgets excluded)");
            sb.AppendLine("[larp-settings]");
            sb.AppendLine("format = larp-settings");
            sb.AppendLine("version = 1");
            sb.AppendLine("source = amer-launcher");
            sb.AppendLine();

            sb.AppendLine("[settings]");
            Dictionary<string, string> ini = GameSettingsIni.Load(GameSettingsIni.GetPath(larpRoot));
            foreach (var kv in ini.OrderBy(p => p.Key, StringComparer.OrdinalIgnoreCase))
            {
                if (IsExcludedKey(kv.Key) || LooksLikePath(kv.Value)) continue;
                string diskKey = kv.Key;
                string nativeKey;
                if (SettingsCatalog.ClassicToNativeKeys.TryGetValue(diskKey, out nativeKey)) diskKey = nativeKey;
                sb.AppendLine(diskKey + " = " + kv.Value);
            }
            sb.AppendLine();

            sb.AppendLine("[launcher]");
            if (cfg != null)
            {
                string tmp = Path.Combine(Path.GetTempPath(), "amer-exp-" + Guid.NewGuid().ToString("N") + ".ini");
                try
                {
                    cfg.Save(tmp);
                    foreach (string raw in File.ReadAllLines(tmp, Encoding.UTF8))
                    {
                        string t = raw.Trim();
                        if (t.Length == 0 || t.StartsWith(";") || t.StartsWith("#") || t.StartsWith("[")) continue;
                        int eq = t.IndexOf('=');
                        if (eq <= 0) continue;
                        string k = t.Substring(0, eq).Trim();
                        string v = t.Substring(eq + 1).Trim();
                        if (!PortableLauncherKeys.Contains(k) || IsExcludedKey(k) || LooksLikePath(v)) continue;
                        sb.AppendLine(k + " = " + v);
                    }
                }
                finally { try { if (File.Exists(tmp)) File.Delete(tmp); } catch { } }
            }
            sb.AppendLine();

            sb.AppendLine("[controls]");
            string ctrlPath = KeybindManager.GetBindingsPath(larpRoot, isNative);
            Dictionary<string, string> ctrlIni = KeybindManager.ReadIni(ctrlPath);
            foreach (var kv in ctrlIni.OrderBy(p => p.Key, StringComparer.OrdinalIgnoreCase))
            {
                if (IsExcludedKey(kv.Key) || LooksLikePath(kv.Value)) continue;
                sb.AppendLine(kv.Key + " = " + kv.Value);
            }
            return sb.ToString();
        }

        private static void BackupFileIfExists(string path, string stamp)
        {
            if (string.IsNullOrEmpty(path) || !File.Exists(path)) return;
            try
            {
                string bak = path + ".before-import-" + stamp + ".bak";
                File.Copy(path, bak, true);
            }
            catch { }
        }

        public static ImportReport ApplyImport(string filePath, string larpRoot, string configPath, LauncherConfig cfg, bool isNative)
        {
            FileInfo fi = new FileInfo(filePath);
            if (!fi.Exists) throw new FileNotFoundException("Settings file not found.", filePath);
            if (fi.Length == 0 || fi.Length > MaxFileBytes)
                throw new InvalidOperationException("Settings file is empty or exceeds the 1 MB safety limit.");

            byte[] bytes = File.ReadAllBytes(filePath);
            for (int i = 0; i < bytes.Length; i++)
                if (bytes[i] == 0) throw new InvalidOperationException("Selected file appears to be binary, not an .ini text file.");

            string text = Encoding.UTF8.GetString(bytes);
            if (text.Length > 0 && text[0] == '\uFEFF') text = text.Substring(1);

            bool hasBundleHeader = false;
            Dictionary<string, string> secSettings = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            Dictionary<string, string> secLauncher = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            Dictionary<string, string> secMenu = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            Dictionary<string, string> secControls = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);

            string curSec = "";
            foreach (string rawLine in text.Split(new[] { "\r\n", "\n" }, StringSplitOptions.None))
            {
                string line = rawLine.Trim();
                if (line.Length == 0 || line.StartsWith(";") || line.StartsWith("#")) continue;
                if (line.StartsWith("[") && line.EndsWith("]"))
                {
                    curSec = line.Substring(1, line.Length - 2).Trim().ToLowerInvariant();
                    if (curSec == "larp-settings") hasBundleHeader = true;
                    continue;
                }
                int eq = line.IndexOf('=');
                if (eq <= 0) continue;
                string k = line.Substring(0, eq).Trim();
                string v = line.Substring(eq + 1);
                int cmt = v.IndexOfAny(new[] { ';', '#' });
                if (cmt >= 0) v = v.Substring(0, cmt);
                v = v.Trim();
                if (k.Length == 0 || v.Length == 0) continue;

                if (curSec == "larp-settings") continue;
                if (curSec == "launcher") secLauncher[k] = v;
                else if (curSec == "menu") secMenu[k] = v;
                else if (curSec == "controls") secControls[k] = v;
                else secSettings[k] = v; // [settings], [picture], [untested], or raw settings.ini
            }

            HashSet<string> allowedSettings = BuildAllowedSettingsKeys();
            Dictionary<string, string> validSettings = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            Dictionary<string, string> validLauncher = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            Dictionary<string, string> validControls = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            ImportReport rep = new ImportReport();

            foreach (var kv in secSettings)
            {
                if (IsExcludedKey(kv.Key) || LooksLikePath(kv.Value)) { rep.SkippedCount++; continue; }
                string canon = kv.Key;
                string renamed;
                if (SettingsCatalog.RenamedKeys.TryGetValue(canon, out renamed)) canon = renamed;
                if (!allowedSettings.Contains(kv.Key) && !allowedSettings.Contains(canon)) { rep.SkippedCount++; continue; }
                validSettings[canon] = kv.Value;
            }

            // Map Classic F10 [menu] export entries into launcher config safely
            foreach (var kv in secMenu)
            {
                if (IsExcludedKey(kv.Key) || LooksLikePath(kv.Value)) { rep.SkippedCount++; continue; }
                string k = kv.Key.ToLowerInvariant();
                if (k == "console" || k == "prompts" || k == "display_mode" || k == "ds_triggers"
                    || k == "ds_trigger_strength" || k == "ds_lightbar" || k == "ds_haptics")
                    validLauncher[k] = kv.Value;
                else if (k == "haptics_gain") validLauncher["ds_haptics_gain"] = kv.Value;
                else if (k == "perf_overlay") validLauncher["perf_overlay"] = (kv.Value == "1") ? "full" : ((kv.Value == "0") ? "off" : kv.Value);
                else if (k == "stretch") validLauncher["stretch_aspect"] = kv.Value;
                else if (k == "controls") validLauncher["controls_mode"] = kv.Value;
            }

            foreach (var kv in secLauncher)
            {
                if (!PortableLauncherKeys.Contains(kv.Key) || IsExcludedKey(kv.Key) || LooksLikePath(kv.Value))
                {
                    rep.SkippedCount++;
                    continue;
                }
                validLauncher[kv.Key] = kv.Value;
            }

            foreach (var kv in secControls)
            {
                if (IsExcludedKey(kv.Key) || LooksLikePath(kv.Value)) { rep.SkippedCount++; continue; }
                validControls[kv.Key] = kv.Value;
            }

            if (validSettings.Count == 0 && validLauncher.Count == 0 && validControls.Count == 0)
            {
                throw new InvalidOperationException(hasBundleHeader
                    ? "No recognized portable settings were found in this export file."
                    : "No recognized AMER settings were found. Select an exported .ini or settings.ini file.");
            }

            string stamp = DateTime.Now.ToString("yyyyMMdd-HHmmss");
            rep.BackupStamp = stamp;

            if (validSettings.Count > 0)
            {
                string iniPath = GameSettingsIni.GetPath(larpRoot);
                BackupFileIfExists(iniPath, stamp);
                GameSettingsIni.Save(iniPath, validSettings);
                rep.SettingsCount = validSettings.Count;
            }

            // Also sync display keys present in raw settings.ini into validLauncher if not explicitly in [launcher]
            if (validSettings.Count > 0)
            {
                string v;
                if (!validLauncher.ContainsKey("resolution") && validSettings.TryGetValue("resolution", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["resolution"] = v;
                if (!validLauncher.ContainsKey("display_mode") && validSettings.TryGetValue("display_mode", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["display_mode"] = v;
                if (!validLauncher.ContainsKey("fps_cap") && validSettings.TryGetValue("frame_rate", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["fps_cap"] = v;
                if (!validLauncher.ContainsKey("upscaler") && validSettings.TryGetValue("upscaler", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["upscaler"] = v;
                if (!validLauncher.ContainsKey("upscaler_scale") && validSettings.TryGetValue("upscaler_mode", out v))
                {
                    string sc = GameSettingsIni.ModeNameToScale(v);
                    if (!string.IsNullOrEmpty(sc)) validLauncher["upscaler_scale"] = sc;
                }
                if (!validLauncher.ContainsKey("frame_gen") && validSettings.TryGetValue("frame_generation", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["frame_gen"] = v;
                if (!validLauncher.ContainsKey("frame_generator") && validSettings.TryGetValue("frame_generator", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["frame_generator"] = v;
                if (!validLauncher.ContainsKey("reflex") && validSettings.TryGetValue("reflex", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["reflex"] = v;
                if (!validLauncher.ContainsKey("dlss_rr") && validSettings.TryGetValue("ray_reconstruction", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["dlss_rr"] = (v.Equals("on", StringComparison.OrdinalIgnoreCase) || v == "1") ? "1" : "0";
                if (!validLauncher.ContainsKey("no_tearing") && validSettings.TryGetValue("live_vsync", out v) && !v.Equals("default", StringComparison.OrdinalIgnoreCase))
                    validLauncher["no_tearing"] = (v != "off" && v != "0") ? "1" : "0";
            }

            if (validLauncher.Count > 0 && cfg != null && !string.IsNullOrEmpty(configPath))
            {
                BackupFileIfExists(configPath, stamp);
                // Merge only portable keys into existing launcher-config.ini so machine keys stay intact
                Dictionary<string, string> cur = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                if (File.Exists(configPath))
                {
                    foreach (string raw in File.ReadAllLines(configPath, Encoding.UTF8))
                    {
                        string t = raw.Trim();
                        if (t.Length == 0 || t.StartsWith(";") || t.StartsWith("#") || t.StartsWith("[")) continue;
                        int eq = t.IndexOf('=');
                        if (eq > 0) cur[t.Substring(0, eq).Trim()] = t.Substring(eq + 1).Trim();
                    }
                }
                foreach (var kv in validLauncher) cur[kv.Key] = kv.Value;
                StringBuilder lsb = new StringBuilder();
                lsb.AppendLine("; AMER Launcher Config");
                lsb.AppendLine("[launcher]");
                foreach (var kv in cur) lsb.AppendLine(kv.Key + " = " + kv.Value);
                File.WriteAllText(configPath, lsb.ToString(), new UTF8Encoding(false));
                rep.LauncherCount = validLauncher.Count;
            }

            if (validControls.Count > 0)
            {
                // Detect whether imported controls match Native (PascalCase like MoveUp/AimSensitivity) or Classic (lowercase)
                bool looksNative = validControls.ContainsKey("MoveUp") || validControls.ContainsKey("AimSensitivity")
                    || validControls.ContainsKey("SprintMode") || validControls.ContainsKey("NativeActions");
                bool looksClassic = validControls.ContainsKey("sensitivity") || validControls.ContainsKey("invert_y")
                    || validControls.ContainsKey("move_up") || validControls.ContainsKey("wheel_invert");
                bool targetNative = looksNative ? true : (looksClassic ? false : isNative);
                string ctrlPath = KeybindManager.GetBindingsPath(larpRoot, targetNative);
                BackupFileIfExists(ctrlPath, stamp);
                KeybindManager.EnsureExistsWithPreset(larpRoot, targetNative);
                KeybindManager.UpsertKeys(ctrlPath, validControls, targetNative);
                rep.ControlsCount = validControls.Count;
            }

            return rep;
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
        private static Image _cachedKeyArt;
        private static bool _keyArtLoaded;
        private static Image _cachedKofiCup;
        private static bool _kofiCupLoaded;
        private static Image _cachedFluxerLogo;
        private static bool _fluxerLogoLoaded;

        public static Image GetKofiCup()
        {
            if (!_kofiCupLoaded)
            {
                _kofiCupLoaded = true;
                try
                {
                    using (Stream s = Assembly.GetExecutingAssembly().GetManifestResourceStream("amer_kofi.png"))
                    {
                        if (s != null)
                        {
                            using (Image img = Image.FromStream(s))
                                _cachedKofiCup = new Bitmap(img);
                        }
                    }
                }
                catch { }
            }
            return _cachedKofiCup;
        }

        public static Image GetFluxerLogo()
        {
            if (!_fluxerLogoLoaded)
            {
                _fluxerLogoLoaded = true;
                try
                {
                    using (Stream s = Assembly.GetExecutingAssembly().GetManifestResourceStream("amer_fluxer.png"))
                    {
                        if (s != null)
                        {
                            using (Image img = Image.FromStream(s))
                                _cachedFluxerLogo = new Bitmap(img);
                        }
                    }
                }
                catch { }
            }
            return _cachedFluxerLogo;
        }

        public static Image GetKeyArt()
        {
            if (!_keyArtLoaded)
            {
                _keyArtLoaded = true;
                try
                {
                    using (Stream s = Assembly.GetExecutingAssembly().GetManifestResourceStream("amer_keyart.jpg"))
                    {
                        if (s != null)
                        {
                            using (Image img = Image.FromStream(s))
                                _cachedKeyArt = new Bitmap(img);
                        }
                    }
                }
                catch { }
            }
            return _cachedKeyArt;
        }

        public static void DrawKeyArtStage(Graphics g, Rectangle bounds, Palette pal, bool classicMode)
        {
            if (bounds.Width <= 2 || bounds.Height <= 2) return;
            g.SmoothingMode = SmoothingMode.HighQuality;
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;

            Image art = GetKeyArt();
            if (art != null)
            {
                float imgAspect = (float)art.Width / Math.Max(1, art.Height);
                float dstAspect = (float)bounds.Width / Math.Max(1, bounds.Height);
                RectangleF src;
                if (dstAspect > imgAspect)
                {
                    float srcH = art.Width / dstAspect;
                    float srcY = (art.Height - srcH) * 0.42f;
                    src = new RectangleF(0, Math.Max(0, srcY), art.Width, Math.Min(art.Height, srcH));
                }
                else
                {
                    float srcW = art.Height * dstAspect;
                    float srcX = (art.Width - srcW) * 0.50f;
                    src = new RectangleF(Math.Max(0, srcX), 0, Math.Min(art.Width, srcW), art.Height);
                }
                g.DrawImage(art, new RectangleF(bounds.X, bounds.Y, bounds.Width, bounds.Height), src, GraphicsUnit.Pixel);
            }
            else
            {
                using (LinearGradientBrush fallback = new LinearGradientBrush(bounds, Color.FromArgb(24, 18, 28), Color.FromArgb(11, 12, 15), 45f))
                    g.FillRectangle(fallback, bounds);
            }

            // Classic mode warm gold studio glaze vs Native cool obsidian glaze
            if (classicMode)
            {
                using (SolidBrush tint = new SolidBrush(Color.FromArgb(44, 62, 42, 12)))
                    g.FillRectangle(tint, bounds);
            }
            else
            {
                using (SolidBrush tint = new SolidBrush(Color.FromArgb(26, 8, 10, 18)))
                    g.FillRectangle(tint, bounds);
            }

            // Cinematic vertical scrim (keeps key art vivid in upper-mid, darkens cleanly into launch dock)
            using (LinearGradientBrush scrim = new LinearGradientBrush(
                new Point(bounds.X, bounds.Y), new Point(bounds.X, bounds.Bottom),
                Color.FromArgb(92, 9, 10, 14), Color.FromArgb(236, 9, 10, 14)))
            {
                ColorBlend cb = new ColorBlend(4);
                cb.Positions = new[] { 0.0f, 0.36f, 0.72f, 1.0f };
                cb.Colors = new[]
                {
                    Color.FromArgb(96, 9, 10, 14),
                    Color.FromArgb(64, 9, 10, 14),
                    Color.FromArgb(172, 9, 10, 14),
                    Color.FromArgb(242, 9, 10, 14)
                };
                scrim.InterpolationColors = cb;
                g.FillRectangle(scrim, bounds);
            }

            // Subtle left-side reading vignette for hero logo & title contrast
            using (LinearGradientBrush leftVig = new LinearGradientBrush(
                new Point(bounds.X, bounds.Y), new Point(bounds.X + (int)(bounds.Width * 0.58f), bounds.Y),
                Color.FromArgb(145, 9, 10, 14), Color.FromArgb(0, 9, 10, 14)))
            {
                g.FillRectangle(leftVig, bounds.X, bounds.Y, (int)(bounds.Width * 0.58f), bounds.Height);
            }

            // Subtle right-side reading vignette so the opacity-0 Active Settings HUD blends seamlessly
            int rightStart = (int)(bounds.Width * 0.62f);
            int rightWidth = Math.Max(1, bounds.Width - rightStart);
            using (LinearGradientBrush rightVig = new LinearGradientBrush(
                new Point(bounds.X + rightStart, bounds.Y), new Point(bounds.Right, bounds.Y),
                Color.FromArgb(0, 9, 10, 14), Color.FromArgb(172, 9, 10, 14)))
            {
                g.FillRectangle(rightVig, bounds.X + rightStart, bounds.Y, rightWidth, bounds.Height);
            }
        }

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
        public int BadgeCount { get; set; }
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        private bool _hover;

        public NavButton(string text, float dpi, int widthPx = 82)
        {
            Text = text; Dpi = dpi;
            Size = new Size((int)Math.Round(widthPx * dpi), (int)Math.Round(51 * dpi));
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

            if (_hover && !Active)
            {
                RectangleF hoverPill = new RectangleF(4f * Dpi, 9f * Dpi, Width - 8f * Dpi, Height - 18f * Dpi);
                using (SolidBrush hb = new SolidBrush(Color.FromArgb(26, 30, 39)))
                    Gfx.FillRound(g, hb, hoverPill, 7f * Dpi);
            }

            Color tc = Active ? Pal.Fg : (_hover ? Color.FromArgb(232, 236, 244) : Pal.FgMuted);
            using (Font tf = Active ? UiFont.Display(9.8f, true) : UiFont.Text(9.6f, false))
            using (SolidBrush tb = new SolidBrush(tc))
            {
                SizeF textSz = g.MeasureString(Text, tf);
                float dotW = BadgeCount > 0 ? (11f * Dpi) : 0f;
                float startX = (Width - (textSz.Width + dotW)) * 0.5f;
                float textY = (Height - textSz.Height) * 0.5f - 0.5f;
                g.DrawString(Text, tf, tb, startX, textY);

                if (BadgeCount > 0)
                {
                    float d = 6.5f * Dpi;
                    float dx = startX + textSz.Width + 3f * Dpi;
                    float dy = Height * 0.5f - d * 0.5f - 0.5f;
                    using (SolidBrush db = new SolidBrush(Pal.Warn))
                        g.FillEllipse(db, dx, dy, d, d);
                }
            }

            if (Active)
            {
                float barH = Math.Max(2.5f, 2.5f * Dpi);
                float padX = 14f * Dpi;
                RectangleF barR = new RectangleF(padX, Height - barH, Math.Max(16f, Width - padX * 2f), barH);
                using (SolidBrush ab = new SolidBrush(Pal.Accent))
                    Gfx.FillRound(g, ab, barR, barH * 0.5f);
            }
        }
    }

    class AccentButton : Control
    {
        public bool Primary { get; set; }
        public bool DangerStyle { get; set; }
        public bool GhostStyle { get; set; }
        public bool KeycapStyle { get; set; }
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
            float rad = KeycapStyle ? 7f : 7f;
            if (KeycapStyle)
            {
                Color capBg = !Enabled ? Color.FromArgb(20, 22, 28) : (_down ? Color.FromArgb(30, 34, 44) : (_hover ? Color.FromArgb(34, 39, 51) : Color.FromArgb(22, 25, 34)));
                Color capBd = !Enabled ? Pal.Border : (_hover ? Pal.Accent : Color.FromArgb(52, 58, 74));
                RectangleF lip = new RectangleF(r.X, r.Y + 1.5f, r.Width, r.Height - 1.5f);
                using (SolidBrush lb = new SolidBrush(Color.FromArgb(12, 14, 19))) Gfx.FillRound(g, lb, lip, rad);
                RectangleF face = new RectangleF(r.X, r.Y, r.Width, r.Height - 2.0f);
                using (SolidBrush fb = new SolidBrush(capBg)) Gfx.FillRound(g, fb, face, rad);
                using (Pen tp = new Pen(Color.FromArgb(26, 255, 255, 255), 1f))
                    g.DrawLine(tp, face.Left + 6, face.Top + 1, face.Right - 6, face.Top + 1);
                using (Pen bp = new Pen(capBd, 1f)) Gfx.DrawRound(g, bp, face, rad);

                string disp = string.Equals(Text, "none", StringComparison.OrdinalIgnoreCase) ? "Unbound" : Text;
                bool isUnbound = string.Equals(Text, "none", StringComparison.OrdinalIgnoreCase);
                using (Font f = isUnbound ? UiFont.Text(8.6f, false) : UiFont.Mono(8.8f, true))
                using (SolidBrush tb = new SolidBrush(isUnbound ? Pal.FgSubtle : (Enabled ? Pal.Fg : Pal.FgMuted)))
                    g.DrawString(disp, f, tb, face, new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap });
                return;
            }

            Color fill, fg, border;
            if (!Enabled) { fill = GhostStyle ? Color.Transparent : Pal.Surface; fg = Pal.FgSubtle; border = GhostStyle ? Color.Transparent : Pal.Border; }
            else if (Primary)
            {
                fill = _down ? Pal.AccentDark : (_hover ? Pal.AccentHover : Pal.Accent);
                fg = Pal.AccentFg;
                border = _hover ? Pal.AccentLight : Pal.Accent;
            }
            else if (DangerStyle) { fill = _hover ? Color.FromArgb(196, 30, 36) : Color.FromArgb(156, 24, 30); fg = Color.White; border = fill; }
            else if (GhostStyle)
            {
                fill = _down ? Pal.SurfaceHover : (_hover ? Pal.Surface : Color.Transparent);
                fg = _hover ? Pal.Fg : Pal.FgMuted;
                border = _hover ? Pal.Border : Color.Transparent;
            }
            else { fill = _down ? Color.FromArgb(22, 25, 32) : (_hover ? Color.FromArgb(36, 41, 52) : Color.FromArgb(25, 29, 37)); fg = Pal.Fg; border = _hover ? Color.FromArgb(72, 79, 96) : Color.FromArgb(44, 49, 61); }

            if (Primary && Enabled && r.Height > 4f)
            {
                Color gTop = _down ? Pal.AccentDark : (_hover ? Pal.AccentLight : Pal.AccentHover);
                Color gBot = _down ? Pal.AccentDark : Pal.AccentDark;
                using (LinearGradientBrush lgb = new LinearGradientBrush(r, gTop, gBot, 90f))
                    Gfx.FillRound(g, lgb, r, rad);
                using (Pen hi = new Pen(Color.FromArgb(48, 255, 255, 255), 1f))
                    g.DrawLine(hi, r.Left + 7, r.Top + 1, r.Right - 7, r.Top + 1);
            }
            else if (fill != Color.Transparent)
            {
                using (SolidBrush b = new SolidBrush(fill)) Gfx.FillRound(g, b, r, rad);
            }
            if (border != Color.Transparent) { using (Pen pen = new Pen(border, 1f)) Gfx.DrawRound(g, pen, r, rad); }
            using (Font f = Primary ? UiFont.Display(9.8f, true) : UiFont.Semi(8.7f))
            using (SolidBrush tb = new SolidBrush(fg))
                g.DrawString(Text, f, tb, r, new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap });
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
            Size = new Size((int)Math.Round(44 * dpi), (int)Math.Round(22 * dpi));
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
            HeroStagePanel stage = Parent as HeroStagePanel;
            Bitmap stageBg = stage != null ? stage.EnsureStageCache() : null;
            if (stageBg != null) g.DrawImageUnscaled(stageBg, -Left, -Top);
            else g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);
            RectangleF track = new RectangleF(1.5f, 1.5f, Width - 3f, Height - 3f);
            float rad = track.Height * 0.5f;
            if (_checked && Enabled)
            {
                Color cL = _hover ? Pal.AccentHover : Pal.Accent;
                Color cR = _hover ? Pal.AccentLight : Pal.AccentHover;
                using (LinearGradientBrush lgb = new LinearGradientBrush(track, cL, cR, 0f))
                    Gfx.FillRound(g, lgb, track, rad);
                using (Pen bd = new Pen(Color.FromArgb(90, Pal.AccentLight), 1f))
                    Gfx.DrawRound(g, bd, track, rad);
            }
            else
            {
                Color bg = !Enabled ? Color.FromArgb(20, 22, 28) : (_hover ? Color.FromArgb(34, 39, 50) : Color.FromArgb(22, 25, 34));
                Color bdCol = !Enabled ? Pal.Border : (_hover ? Color.FromArgb(72, 79, 96) : Color.FromArgb(46, 52, 66));
                using (SolidBrush b = new SolidBrush(bg)) Gfx.FillRound(g, b, track, rad);
                using (Pen p = new Pen(bdCol, 1f)) Gfx.DrawRound(g, p, track, rad);
            }
            float pad = 3.0f, thumbD = track.Height - pad * 2f;
            float tx = _checked ? (track.Right - thumbD - pad) : (track.Left + pad);
            float ty = track.Top + pad;
            using (SolidBrush sh = new SolidBrush(Color.FromArgb(85, 0, 0, 0)))
                g.FillEllipse(sh, tx, ty + 1.0f, thumbD, thumbD);
            Color thumbCol = !Enabled ? Color.FromArgb(100, Pal.FgMuted) : (_checked ? Pal.AccentFg : (_hover ? Color.FromArgb(228, 232, 240) : Color.FromArgb(182, 190, 206)));
            using (SolidBrush tb = new SolidBrush(thumbCol))
                g.FillEllipse(tb, tx, ty, thumbD, thumbD);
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
            HeroStagePanel stage = Parent as HeroStagePanel;
            Bitmap stageBg = stage != null ? stage.EnsureStageCache() : null;
            if (stageBg != null) g.DrawImageUnscaled(stageBg, -Left, -Top);
            else g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);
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

    class StepSlider : Control
    {
        public string[] Values { get; private set; }
        public string[] Labels { get; private set; }
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        private int _index = 0;
        private bool _hover, _dragging;
        public event EventHandler SelectedChanged;

        public int SelectedIndex
        {
            get { return _index; }
            set
            {
                if (Values == null || Values.Length == 0) return;
                int c = Math.Max(0, Math.Min(Values.Length - 1, value));
                if (_index != c)
                {
                    _index = c;
                    Invalidate();
                    if (SelectedChanged != null) SelectedChanged(this, EventArgs.Empty);
                }
            }
        }

        public void SetIndexSilent(int index)
        {
            if (Values == null || Values.Length == 0) return;
            int c = Math.Max(0, Math.Min(Values.Length - 1, index));
            if (_index != c) { _index = c; Invalidate(); }
        }

        public string SelectedValue
        {
            get { return (Values != null && _index >= 0 && _index < Values.Length) ? Values[_index] : ""; }
            set
            {
                if (Values == null || Values.Length == 0) return;
                for (int i = 0; i < Values.Length; i++)
                {
                    if (string.Equals(Values[i], value, StringComparison.OrdinalIgnoreCase))
                    {
                        if (_index != i) { _index = i; Invalidate(); }
                        return;
                    }
                }
            }
        }

        public void SetOptions(string[] values, string[] labels = null)
        {
            Values = values ?? new[] { "default" };
            Labels = (labels != null && labels.Length == Values.Length) ? labels : null;
            if (_index >= Values.Length) _index = 0;
            Invalidate();
        }

        public StepSlider(string[] values, float dpi, int logicalW = 252, string[] labels = null)
        {
            Dpi = dpi;
            Values = values ?? new[] { "default" };
            Labels = (labels != null && labels.Length == Values.Length) ? labels : null;
            Size = new Size((int)Math.Round(logicalW * dpi), (int)Math.Round(34 * dpi));
            Cursor = Cursors.Hand;
            TabStop = true;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw | ControlStyles.Selectable, true);
        }

        private float PillWidth() { return Math.Max(74f * Dpi, Math.Min(92f * Dpi, Width * 0.34f)); }

        private int IndexFromX(int mx)
        {
            if (Values == null || Values.Length <= 1) return 0;
            float padL = 10f * Dpi;
            float pillGap = 12f * Dpi;
            float trackRight = Math.Max(padL + 24f, Width - PillWidth() - pillGap);
            float span = Math.Max(1f, trackRight - padL);
            float t = (mx - padL) / span;
            if (t < 0f) t = 0f; else if (t > 1f) t = 1f;
            return (int)Math.Round(t * (Values.Length - 1));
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
            SelectedIndex = IndexFromX(e.X);
            Invalidate();
        }
        protected override void OnMouseMove(MouseEventArgs e)
        {
            base.OnMouseMove(e);
            if (_dragging && Enabled) SelectedIndex = IndexFromX(e.X);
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
            if (e.Delta > 0) SelectedIndex = _index + 1;
            else if (e.Delta < 0) SelectedIndex = _index - 1;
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
            if (e.KeyCode == Keys.Left) { SelectedIndex = _index - 1; e.Handled = true; }
            else if (e.KeyCode == Keys.Right) { SelectedIndex = _index + 1; e.Handled = true; }
            else if (e.KeyCode == Keys.Home) { SelectedIndex = 0; e.Handled = true; }
            else if (e.KeyCode == Keys.End && Values != null) { SelectedIndex = Values.Length - 1; e.Handled = true; }
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null || Values == null || Values.Length == 0) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);

            float pillW = PillWidth();
            float pillGap = 12f * Dpi;
            float padL = 10f * Dpi;
            float trackRight = Math.Max(padL + 24f, Width - pillW - pillGap);
            float span = Math.Max(1f, trackRight - padL);
            float trackH = Math.Max(5.5f, 6.0f * Dpi);
            float cy = Height * 0.5f;
            float frac = Values.Length > 1 ? (float)_index / (Values.Length - 1) : 0f;
            float thumbX = padL + frac * span;

            // Recessed groove track
            RectangleF trackRect = new RectangleF(padL, cy - trackH * 0.5f, span, trackH);
            using (SolidBrush bg = new SolidBrush(Color.FromArgb(20, 23, 31))) Gfx.FillRound(g, bg, trackRect, trackH * 0.5f);
            using (Pen tbd = new Pen(Color.FromArgb(40, 46, 60), 1f)) Gfx.DrawRound(g, tbd, trackRect, trackH * 0.5f);

            // Gradient accent fill + subtle hover glow
            float fillW = Math.Max(0f, thumbX - padL);
            if (fillW > 1.5f)
            {
                RectangleF fillR = new RectangleF(padL, cy - trackH * 0.5f, Math.Max(trackH, fillW), trackH);
                if (Enabled && (_hover || _dragging))
                {
                    RectangleF glowR = new RectangleF(fillR.X - 1f, fillR.Y - 2f, fillR.Width + 2f, fillR.Height + 4f);
                    using (SolidBrush gb = new SolidBrush(Color.FromArgb(34, Pal.Accent)))
                        Gfx.FillRound(g, gb, glowR, glowR.Height * 0.5f);
                }
                if (Enabled)
                {
                    using (LinearGradientBrush lgb = new LinearGradientBrush(fillR, Pal.AccentDark, (_hover || _dragging) ? Pal.AccentLight : Pal.AccentHover, 0f))
                        Gfx.FillRound(g, lgb, fillR, trackH * 0.5f);
                }
                else
                {
                    using (SolidBrush db = new SolidBrush(Pal.FgSubtle))
                        Gfx.FillRound(g, db, fillR, trackH * 0.5f);
                }
            }

            // Sculpted thumb with soft drop shadow & crisp accent ring
            float thumbD = (_hover || _dragging) ? (16f * Dpi) : (14.5f * Dpi);
            RectangleF thumbR = new RectangleF(thumbX - thumbD * 0.5f, cy - thumbD * 0.5f, thumbD, thumbD);
            using (SolidBrush sh = new SolidBrush(Color.FromArgb(115, 0, 0, 0)))
                g.FillEllipse(sh, thumbR.X, thumbR.Y + 1.5f * Dpi, thumbR.Width, thumbR.Height);
            if (Enabled && (_hover || _dragging))
            {
                using (SolidBrush halo = new SolidBrush(Color.FromArgb(45, Pal.Accent)))
                    g.FillEllipse(halo, thumbR.X - 3f * Dpi, thumbR.Y - 3f * Dpi, thumbR.Width + 6f * Dpi, thumbR.Height + 6f * Dpi);
            }
            Color ring = !Enabled ? Pal.BorderStrong : ((_hover || _dragging) ? Pal.AccentLight : Pal.Accent);
            using (SolidBrush tb = new SolidBrush(Enabled ? Color.FromArgb(250, 251, 254) : Pal.FgMuted)) g.FillEllipse(tb, thumbR);
            using (Pen rp = new Pen(ring, Math.Max(2.2f, 2.2f * Dpi))) g.DrawEllipse(rp, thumbR);

            // Crisp right-aligned value pill (tight 12px gap, zero floating whitespace)
            float pillH = Math.Min(Height - 4f, 26f * Dpi);
            RectangleF pillR = new RectangleF(Width - pillW - 0.5f, (Height - pillH) * 0.5f, pillW, pillH);
            Color pillBg = (_hover || _dragging) ? Color.FromArgb(28, 32, 42) : Color.FromArgb(21, 24, 32);
            Color pillBd = (_hover || _dragging) ? Color.FromArgb(145, Pal.Accent) : Color.FromArgb(44, 50, 64);
            using (SolidBrush pb = new SolidBrush(pillBg)) Gfx.FillRound(g, pb, pillR, 6f * Dpi);
            using (Pen pbd = new Pen(pillBd, 1f)) Gfx.DrawRound(g, pbd, pillR, 6f * Dpi);

            string shown = (Labels != null && _index < Labels.Length) ? Labels[_index] : UiFont.FormatLabel(Values[_index]);
            StringFormat sf = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap };
            using (Font lf = UiFont.Semi(8.6f))
            using (SolidBrush lb = new SolidBrush(Enabled ? Pal.Fg : Pal.FgSubtle))
                g.DrawString(shown, lf, lb, pillR, sf);
        }
    }

    class SegmentedControl : Control
    {
        public string[] Items { get; private set; }
        public string[] DisplayLabels { get; private set; }
        public Palette Pal { get; set; }
        public bool AlwaysFireLastClick { get; set; }
        private readonly float _dpi;
        private int _selected = 0, _hoverIdx = -1;
        public event EventHandler SelectedChanged;

        private string LabelAt(int idx)
        {
            if (DisplayLabels != null && idx >= 0 && idx < DisplayLabels.Length) return DisplayLabels[idx];
            if (Items != null && idx >= 0 && idx < Items.Length) return UiFont.FormatLabel(Items[idx]);
            return "";
        }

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

        public void SetItems(string[] items)
        {
            if (items == null || items.Length == 0) return;
            string prev = SelectedValue;
            Items = items;
            DisplayLabels = null;
            int found = -1;
            for (int i = 0; i < Items.Length; i++)
                if (string.Equals(Items[i], prev, StringComparison.OrdinalIgnoreCase)) { found = i; break; }
            _selected = found >= 0 ? found : 0;
            int totalW = 0;
            foreach (string it in items) totalW += Math.Max(54, UiFont.FormatLabel(it).Length * 8 + 20);
            Width = (int)Math.Round(Math.Min(396, Math.Max(144, totalW)) * _dpi);
            SettingRowPanel parentRow = Parent as SettingRowPanel;
            if (parentRow != null) { parentRow.PositionRightControl(); parentRow.Invalidate(); }
            Invalidate();
        }

        public void SetItemLabel(int idx, string label)
        {
            if (Items != null && idx >= 0 && idx < Items.Length)
            {
                Items[idx] = label;
                Invalidate();
            }
        }

        public void ClearSelection()
        {
            if (_selected != -1) { _selected = -1; Invalidate(); }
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

        public SegmentedControl(string[] items, float dpi, string[] displayLabels = null)
        {
            _dpi = dpi;
            Items = items;
            DisplayLabels = (displayLabels != null && items != null && displayLabels.Length == items.Length) ? displayLabels : null;
            Cursor = Cursors.Hand;
            Height = (int)Math.Round(32 * dpi);
            int totalW = 0;
            for (int i = 0; i < items.Length; i++) totalW += Math.Max(54, LabelAt(i).Length * 8 + 20);
            Width = (int)Math.Round(Math.Min(396, Math.Max(144, totalW)) * dpi);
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
            HeroStagePanel stage = Parent as HeroStagePanel;
            Bitmap stageBg = stage != null ? stage.EnsureStageCache() : null;
            if (stageBg != null) g.DrawImageUnscaled(stageBg, -Left, -Top);
            else g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);
            RectangleF outer = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            using (SolidBrush bg = new SolidBrush(Color.FromArgb(stageBg != null ? 210 : 255, 19, 22, 29))) Gfx.FillRound(g, bg, outer, 7);
            using (Pen bd = new Pen(Color.FromArgb(46, 52, 68), 1f)) Gfx.DrawRound(g, bd, outer, 7);
            float segW = (Width - 6f) / Items.Length;
            StringFormat sf = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap };
            for (int i = 0; i < Items.Length; i++)
            {
                RectangleF sr = new RectangleF(3f + i * segW, 3f, segW, Height - 6f);
                bool active = (i == _selected);
                if (active)
                {
                    using (LinearGradientBrush ab = new LinearGradientBrush(sr, Pal.AccentHover, Pal.AccentDark, 90f))
                        Gfx.FillRound(g, ab, sr, 5.5f);
                    using (Pen hi = new Pen(Color.FromArgb(42, 255, 255, 255), 1f))
                        g.DrawLine(hi, sr.Left + 5, sr.Top + 1, sr.Right - 5, sr.Top + 1);
                }
                else if (i == _hoverIdx)
                {
                    using (SolidBrush hb = new SolidBrush(Color.FromArgb(32, 37, 48))) Gfx.FillRound(g, hb, sr, 5.5f);
                }
                Color fg = active ? Pal.AccentFg : (i == _hoverIdx ? Pal.Fg : Color.FromArgb(164, 172, 190));
                using (Font f = active ? UiFont.Semi(8.6f) : UiFont.Text(8.6f, false))
                using (SolidBrush tb = new SolidBrush(fg)) g.DrawString(LabelAt(i), f, tb, sr, sf);
            }
        }
    }

    class ModernDropdown : Control
    {
        public List<string> Items { get; private set; }
        public Dictionary<string, string> DisplayLabels { get; private set; }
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
        public int SelectedIndex
        {
            get
            {
                if (Items == null) return -1;
                for (int i = 0; i < Items.Count; i++)
                    if (string.Equals(Items[i], _value, StringComparison.OrdinalIgnoreCase)) return i;
                return -1;
            }
            set
            {
                if (Items != null && value >= 0 && value < Items.Count)
                    SelectedValue = Items[value];
            }
        }
        public void SetItems(IEnumerable<string> items)
        {
            Items = new List<string>(items);
            DisplayLabels = null;
            Invalidate();
        }
        public void SetOptions(string[] values, string[] labels = null)
        {
            Items = new List<string>(values ?? new string[0]);
            if (labels != null && labels.Length == Items.Count)
            {
                DisplayLabels = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                for (int i = 0; i < Items.Count; i++) DisplayLabels[Items[i]] = labels[i];
            }
            else DisplayLabels = null;
            Invalidate();
        }
        private string DisplayFor(string raw)
        {
            string mapped;
            if (DisplayLabels != null && !string.IsNullOrEmpty(raw) && DisplayLabels.TryGetValue(raw, out mapped))
                return mapped;
            return UiFont.FormatLabel(raw);
        }
        public ModernDropdown(IEnumerable<string> items, float dpi, int logicalW = 175, bool allowCustom = false)
        {
            Items = new List<string>(items); AllowCustom = allowCustom;
            _value = Items.Count > 0 ? Items[0] : "";
            Size = new Size((int)Math.Round(logicalW * dpi), (int)Math.Round(32 * dpi));
            Cursor = Cursors.Hand;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }
        public ModernDropdown(string[] values, string[] labels, float dpi, int logicalW = 175)
            : this(values, dpi, logicalW, false)
        {
            SetOptions(values, labels);
        }
        protected override void OnEnabledChanged(EventArgs e) { Cursor = Enabled ? Cursors.Hand : Cursors.Default; if (!Enabled) _hover = false; Invalidate(); base.OnEnabledChanged(e); }
        protected override void OnMouseEnter(EventArgs e) { if (!Enabled) return; _hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { _hover = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnClick(EventArgs e)
        {
            base.OnClick(e);
            if (!Enabled || Pal == null) return;
            ContextMenuStrip cms = new ContextMenuStrip { Renderer = new ThemedMenuRenderer(Pal), ShowImageMargin = false, Font = UiFont.Text(9.0f), MaximumSize = new Size(Math.Max(Width, 210), 340) };
            foreach (string opt in Items)
            {
                string captured = opt;
                bool isSel = string.Equals(opt, _value, StringComparison.OrdinalIgnoreCase);
                string disp = DisplayFor(opt);
                ToolStripMenuItem mi = new ToolStripMenuItem(isSel ? ("\u25CF  " + disp) : ("    " + disp));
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
            using (Form dlg = new Form { Text = "Custom Value", FormBorderStyle = FormBorderStyle.FixedDialog, StartPosition = FormStartPosition.CenterParent, MaximizeBox = false, MinimizeBox = false, ClientSize = new Size(300, 114), BackColor = pal.BgElevated, ForeColor = pal.Fg, Font = UiFont.Text(9.2f) })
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
            HeroStagePanel stage = Parent as HeroStagePanel;
            Bitmap stageBg = stage != null ? stage.EnsureStageCache() : null;
            if (stageBg != null) g.DrawImageUnscaled(stageBg, -Left, -Top);
            else g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);
            RectangleF r = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            bool activeHover = Enabled && _hover;
            using (SolidBrush b = new SolidBrush(activeHover ? Color.FromArgb(32, 37, 48) : Color.FromArgb(stageBg != null ? 210 : 255, 22, 25, 34))) Gfx.FillRound(g, b, r, 7);
            using (Pen p = new Pen(activeHover ? Color.FromArgb(72, 79, 96) : Color.FromArgb(44, 50, 64), 1f)) Gfx.DrawRound(g, p, r, 7);
            using (Font f = UiFont.Semi(8.8f))
            using (SolidBrush tb = new SolidBrush(Enabled ? Pal.Fg : Pal.FgMuted))
                g.DrawString(DisplayFor(_value), f, tb, new RectangleF(12, 0, Width - 28, Height), new StringFormat { Alignment = StringAlignment.Near, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap });
            float cx = Width - 14f, cy = Height / 2f;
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
        public string SettingKey, Category, TitleText, DescText, ImpactTag;
        public bool IsModified;
        public Palette Pal;
        public Control RightControl;
        public Func<string> GetValue;
        public Action<string> SetValue;
        public event EventHandler RowFocused;
        private readonly float _dpi;
        private bool _hover;

        public SettingRowPanel(string key, string category, string title, string desc, float dpi, bool compact = false)
        {
            SettingKey = key; Category = category; TitleText = title; DescText = desc; _dpi = dpi;
            ImpactTag = InferImpact(key, category, title);
            Height = (int)Math.Round((compact ? 48 : 58) * dpi);
            Margin = new Padding(0);
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            Resize += (s, e) => PositionRightControl();
        }

        private static string InferImpact(string key, string cat, string title)
        {
            string s = ((key ?? "") + " " + (cat ?? "") + " " + (title ?? "")).ToLowerInvariant();
            if (s.Contains("vram") || s.Contains("texture") || s.Contains("stream") || s.Contains("alias")) return "VRAM";
            if (s.Contains("crowd") || s.Contains("traffic") || s.Contains("hair") || s.Contains("sim")) return "CPU / VRAM";
            if (s.Contains("ray") || s.Contains("shadow") || s.Contains("reflect") || s.Contains("illum") || s.Contains("volum") || s.Contains("upscal") || s.Contains("scale") || s.Contains("frame gen") || s.Contains("dlss")) return "GPU";
            if (s.Contains("key") || s.Contains("mouse") || s.Contains("prompt") || s.Contains("sense") || s.Contains("control") || s.Contains("aim") || s.Contains("sprint")) return "INPUT";
            return "SYSTEM";
        }

        private void NotifyFocus()
        {
            if (RowFocused != null) RowFocused(this, EventArgs.Empty);
        }

        protected override void OnMouseEnter(EventArgs e)
        {
            _hover = true;
            Invalidate();
            NotifyFocus();
            base.OnMouseEnter(e);
        }

        protected override void OnMouseLeave(EventArgs e)
        {
            Point pt = PointToClient(Control.MousePosition);
            if (!ClientRectangle.Contains(pt))
            {
                _hover = false;
                Invalidate();
            }
            base.OnMouseLeave(e);
        }

        public void AttachControl(Control ctrl)
        {
            RightControl = ctrl;
            Controls.Add(ctrl);
            WireChildHover(ctrl);
            PositionRightControl();
        }

        private void WireChildHover(Control c)
        {
            c.MouseEnter += (s, e) => { if (!_hover) { _hover = true; Invalidate(); } NotifyFocus(); };
            c.MouseLeave += (s, e) =>
            {
                Point pt = PointToClient(Control.MousePosition);
                if (!ClientRectangle.Contains(pt)) { _hover = false; Invalidate(); }
            };
            foreach (Control ch in c.Controls) WireChildHover(ch);
        }

        public void PositionRightControl()
        {
            if (RightControl == null) return;
            int rightMargin = (int)Math.Round(16 * _dpi);
            RightControl.Left = Math.Max((int)Math.Round(176 * _dpi), Width - RightControl.Width - rightMargin);
            RightControl.Top = (Height - RightControl.Height) / 2;
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            Color bg = _hover ? Color.FromArgb(23, 26, 35) : Pal.BgElevated;
            g.Clear(bg);
            if (_hover)
            {
                using (SolidBrush ab = new SolidBrush(Pal.Accent))
                    Gfx.FillRound(g, ab, new RectangleF(2f, 6f * _dpi, Math.Max(2.5f, 3f * _dpi), Height - 12f * _dpi), 1.5f);
            }
            int padL = (int)Math.Round(16 * _dpi);
            int rightLimit = RightControl != null ? (RightControl.Left - (int)Math.Round(14 * _dpi)) : (Width - padL);
            int textW = Math.Max(90, rightLimit - padL);
            int titleX = padL;
            bool hasDesc = !string.IsNullOrEmpty(DescText);
            float titleY = hasDesc ? (9f * _dpi) : ((Height - 21f * _dpi) / 2f);
            if (IsModified)
            {
                float d = 6.5f * _dpi;
                using (SolidBrush dot = new SolidBrush(Pal.Accent)) g.FillEllipse(dot, padL, titleY + 5.5f * _dpi, d, d);
                titleX += (int)Math.Round(13 * _dpi);
                textW -= (int)Math.Round(13 * _dpi);
            }
            StringFormat sf = new StringFormat { Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap };
            using (Font tf = UiFont.Semi(9.6f))
            using (SolidBrush tb = new SolidBrush(Pal.Fg))
                g.DrawString(TitleText, tf, tb, new RectangleF(titleX, titleY, textW, 21f * _dpi), sf);
            if (hasDesc)
            {
                using (Font df = UiFont.Text(8.3f))
                using (SolidBrush db = new SolidBrush(Color.FromArgb(148, 156, 174)))
                    g.DrawString(DescText, df, db, new RectangleF(padL, 30f * _dpi, Math.Max(90, rightLimit - padL), 18f * _dpi), sf);
            }
            using (Pen div = new Pen(Color.FromArgb(30, 34, 44), 1f)) g.DrawLine(div, padL, Height - 1, Width - padL, Height - 1);
        }
    }

    class SettingsCategoryButton : Control
    {
        public bool Active { get; set; }
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        private bool _hover;

        public SettingsCategoryButton(string text, float dpi)
        {
            Text = text; Dpi = dpi;
            Height = (int)Math.Round(40 * dpi);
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
            Color bg = Active ? Color.FromArgb(26, 30, 39) : (_hover ? Color.FromArgb(23, 26, 34) : Pal.BgElevated);
            g.Clear(bg);
            if (Active)
            {
                using (SolidBrush ab = new SolidBrush(Pal.Accent))
                    g.FillRectangle(ab, 0, 0, Math.Max(3f, 3f * Dpi), Height);
            }
            Color fg = Active ? Pal.Fg : (_hover ? Color.FromArgb(228, 232, 240) : Pal.FgMuted);
            StringFormat sf = new StringFormat { Alignment = StringAlignment.Near, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap };
            using (Font f = Active ? UiFont.Display(9.5f, true) : UiFont.Text(9.3f, false))
            using (SolidBrush tb = new SolidBrush(fg))
                g.DrawString(Text, f, tb, new RectangleF(18f * Dpi, 0, Width - 24f * Dpi, Height), sf);
        }
    }

    class ProfileStopSlider : Control
    {
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        public bool DarkBackdrop { get; set; }
        private static readonly string[] Stops = { "Stock", "Tuned", "Boost" };
        private int _index = 1;
        private int _hoverIdx = -1;
        public event EventHandler IndexChanged;

        public int SelectedIndex
        {
            get { return _index; }
            set
            {
                int c = Math.Max(0, Math.Min(2, value));
                if (_index != c) { _index = c; Invalidate(); }
            }
        }
        public string SelectedName { get { return Stops[_index]; } }

        public ProfileStopSlider(float dpi, bool darkBackdrop = false)
        {
            Dpi = dpi;
            DarkBackdrop = darkBackdrop;
            Size = new Size((int)Math.Round(178 * dpi), (int)Math.Round(38 * dpi));
            Cursor = Cursors.Hand;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }

        private int HitStop(int mx)
        {
            float pad = 18f * Dpi;
            float span = Math.Max(1f, Width - pad * 2f);
            float t = (mx - pad) / span;
            if (t < 0.25f) return 0;
            if (t > 0.75f) return 2;
            return 1;
        }
        protected override void OnMouseMove(MouseEventArgs e) { int h = HitStop(e.X); if (h != _hoverIdx) { _hoverIdx = h; Invalidate(); } base.OnMouseMove(e); }
        protected override void OnMouseLeave(EventArgs e) { _hoverIdx = -1; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnMouseClick(MouseEventArgs e)
        {
            int idx = HitStop(e.X);
            if (idx != _index)
            {
                _index = idx;
                Invalidate();
                if (IndexChanged != null) IndexChanged(this, EventArgs.Empty);
            }
            base.OnMouseClick(e);
        }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            g.Clear(DarkBackdrop ? Color.FromArgb(12, 13, 18) : (Parent != null ? Parent.BackColor : Pal.BgElevated));

            float pad = 20f * Dpi;
            float trackY = 11f * Dpi;
            float trackH = Math.Max(5f, 5.2f * Dpi);
            float span = Math.Max(1f, Width - pad * 2f);
            float activeX = pad + (_index * 0.5f) * span;

            RectangleF trackR = new RectangleF(pad, trackY - trackH * 0.5f, span, trackH);
            using (SolidBrush tb = new SolidBrush(Color.FromArgb(24, 28, 38))) Gfx.FillRound(g, tb, trackR, trackH * 0.5f);
            using (Pen tbd = new Pen(Color.FromArgb(44, 50, 64), 1f)) Gfx.DrawRound(g, tbd, trackR, trackH * 0.5f);

            if (activeX > pad + 1f)
            {
                RectangleF fillR = new RectangleF(pad, trackY - trackH * 0.5f, Math.Max(trackH, activeX - pad), trackH);
                using (LinearGradientBrush ab = new LinearGradientBrush(fillR, Pal.AccentDark, Pal.AccentHover, 0f))
                    Gfx.FillRound(g, ab, fillR, trackH * 0.5f);
            }

            StringFormat sf = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Near };
            for (int i = 0; i < 3; i++)
            {
                float sx = pad + (i * 0.5f) * span;
                bool active = (i == _index);
                bool hov = (i == _hoverIdx);
                if (active)
                {
                    float r = 6.8f * Dpi;
                    using (SolidBrush sh = new SolidBrush(Color.FromArgb(110, 0, 0, 0)))
                        g.FillEllipse(sh, sx - r, trackY - r + 1.4f * Dpi, r * 2f, r * 2f);
                    using (SolidBrush halo = new SolidBrush(Color.FromArgb(46, Pal.Accent)))
                        g.FillEllipse(halo, sx - r - 2.5f * Dpi, trackY - r - 2.5f * Dpi, (r + 2.5f * Dpi) * 2f, (r + 2.5f * Dpi) * 2f);
                    using (SolidBrush db = new SolidBrush(Color.FromArgb(250, 251, 254)))
                        g.FillEllipse(db, sx - r, trackY - r, r * 2f, r * 2f);
                    using (Pen rp = new Pen(Pal.Accent, Math.Max(2.2f, 2.2f * Dpi)))
                        g.DrawEllipse(rp, sx - r, trackY - r, r * 2f, r * 2f);
                }
                else
                {
                    float r = hov ? (4.0f * Dpi) : (3.2f * Dpi);
                    Color dotCol = i < _index ? Pal.AccentLight : (hov ? Color.FromArgb(160, 168, 186) : Color.FromArgb(84, 92, 110));
                    using (SolidBrush db = new SolidBrush(dotCol))
                        g.FillEllipse(db, sx - r, trackY - r, r * 2f, r * 2f);
                }

                Color lblCol = active ? Color.FromArgb(248, 250, 254) : (hov ? Color.FromArgb(215, 221, 234) : Color.FromArgb(136, 145, 164));
                using (Font lf = active ? UiFont.Semi(8.2f) : UiFont.Text(8.0f, false))
                using (SolidBrush lb = new SolidBrush(lblCol))
                    g.DrawString(Stops[i], lf, lb, new RectangleF(sx - 28f * Dpi, trackY + 9f * Dpi, 56f * Dpi, 16f * Dpi), sf);
            }
        }
    }

    class VramMeterPanel : Panel
    {
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        public string GpuLabel { get; set; }
        public double UsedGb { get; set; }
        public double TotalGb { get; set; }
        public string TierTag { get; set; }
        public bool CompactMode { get; set; }

        public VramMeterPanel(float dpi)
        {
            Dpi = dpi;
            GpuLabel = "GPU";
            UsedGb = 4.2;
            TotalGb = 6.0;
            TierTag = "Optimal";
            Height = (int)Math.Round(114 * dpi);
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;
            g.Clear(Parent != null ? Parent.BackColor : Pal.BgElevated);

            double safeTotal = Math.Max(2.0, TotalGb);
            double frac = Math.Max(0.05, Math.Min(1.25, UsedGb / safeTotal));
            bool isOver = UsedGb > safeTotal + 0.05;
            Color barCol = isOver ? Pal.Danger : (frac > 0.92 ? Pal.Warn : Pal.Ok);

            if (CompactMode)
            {
                RectangleF boxC = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
                using (SolidBrush bgC = new SolidBrush(Color.FromArgb(20, 23, 31))) Gfx.FillRound(g, bgC, boxC, 6 * Dpi);
                using (Pen bdC = new Pen(isOver ? Pal.Danger : Color.FromArgb(40, 46, 60), 1f)) Gfx.DrawRound(g, bdC, boxC, 6 * Dpi);

                float padX = 10f * Dpi;
                float innerW = Math.Max(40f, Width - padX * 2f);
                using (Font fLbl = UiFont.Semi(7.3f))
                using (SolidBrush bLbl = new SolidBrush(isOver ? Pal.Danger : Pal.FgMuted))
                    g.DrawString(isOver ? "VRAM !" : "VRAM", fLbl, bLbl, padX, 4f * Dpi);

                string numC = string.Format("{0:F1} / {1:F1} GB", UsedGb, safeTotal);
                using (Font fNum = UiFont.Semi(8.0f))
                using (SolidBrush bNum = new SolidBrush(barCol))
                    g.DrawString(numC, fNum, bNum, new RectangleF(padX, 3f * Dpi, innerW, 14f * Dpi), new StringFormat { Alignment = StringAlignment.Far });

                float bY = Height - 9f * Dpi;
                float bH = Math.Max(4.5f, 4.5f * Dpi);
                using (SolidBrush trC = new SolidBrush(Color.FromArgb(12, 14, 19)))
                    Gfx.FillRound(g, trC, new RectangleF(padX, bY, innerW, bH), bH * 0.5f);
                float fW = (float)(innerW * Math.Min(1.0, frac));
                if (fW > 2f)
                {
                    using (SolidBrush fbC = new SolidBrush(barCol))
                        Gfx.FillRound(g, fbC, new RectangleF(padX, bY, Math.Max(bH, fW), bH), bH * 0.5f);
                }
                return;
            }

            int pad = (int)Math.Round(14 * Dpi);
            RectangleF box = new RectangleF(pad, pad * 0.7f, Width - pad * 2, Height - pad * 1.25f);
            using (SolidBrush bg = new SolidBrush(Color.FromArgb(22, 25, 34))) Gfx.FillRound(g, bg, box, 8 * Dpi);
            using (Pen bd = new Pen(Color.FromArgb(40, 46, 60), 1f)) Gfx.DrawRound(g, bd, box, 8 * Dpi);

            float ix = box.X + 14f * Dpi;
            float iw = box.Width - 28f * Dpi;
            float iy = box.Y + 11f * Dpi;

            using (Font hf = UiFont.Semi(7.3f))
            using (SolidBrush hb = new SolidBrush(Pal.FgSubtle))
                g.DrawString("ESTIMATED VRAM", hf, hb, ix, iy);

            string nums = string.Format("{0:F1} / {1:F1} GB", UsedGb, safeTotal);
            using (Font nf = UiFont.Display(11.0f, true))
            using (SolidBrush nb = new SolidBrush(Pal.Fg))
                g.DrawString(nums, nf, nb, ix, iy + 16f * Dpi);

            StringFormat rf = new StringFormat { Alignment = StringAlignment.Far };
            using (Font tf = UiFont.Semi(8.2f))
            using (SolidBrush tb = new SolidBrush(barCol))
                g.DrawString(TierTag ?? "", tf, tb, new RectangleF(ix, iy + 19f * Dpi, iw, 18f * Dpi), rf);

            float barY = iy + 43f * Dpi;
            float barH = Math.Max(7.5f, 7.5f * Dpi);
            RectangleF track = new RectangleF(ix, barY, iw, barH);
            using (SolidBrush tr = new SolidBrush(Color.FromArgb(13, 15, 20)))
                Gfx.FillRound(g, tr, track, barH * 0.5f);
            float fillW = (float)(iw * Math.Min(1.0, frac));
            if (fillW > 2f)
            {
                RectangleF fillR = new RectangleF(ix, barY, Math.Max(barH, fillW), barH);
                using (SolidBrush fb = new SolidBrush(barCol))
                    Gfx.FillRound(g, fb, fillR, barH * 0.5f);
                using (SolidBrush hi = new SolidBrush(Color.FromArgb(55, 255, 255, 255)))
                    Gfx.FillRound(g, hi, new RectangleF(fillR.X + 1, fillR.Y + 0.8f, Math.Max(2f, fillR.Width - 2), barH * 0.35f), barH * 0.25f);
            }

            StringFormat sf = new StringFormat { Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap };
            using (Font gf = UiFont.Text(7.9f))
            using (SolidBrush gb = new SolidBrush(Pal.FgMuted))
                g.DrawString(GpuLabel ?? "", gf, gb, new RectangleF(ix, barY + barH + 8f * Dpi, iw, 16f * Dpi), sf);
        }
    }

    class HeroStagePanel : Panel
    {
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        public bool ClassicMode { get; set; }
        public string HeroTitle { get; set; }
        public string HeroSubtitle { get; set; }
        public int DockHeight { get; set; }
        public int[] DockDividerXs { get; set; }
        public int DockPadX { get; set; }

        private Bitmap _stageCache;
        private int _stageCacheW, _stageCacheH;
        private bool _stageCacheClassic;

        public HeroStagePanel(float dpi)
        {
            Dpi = dpi;
            HeroTitle = "AMER";
            HeroSubtitle = "v7.0  \u00B7  Native";
            DockHeight = (int)Math.Round(132 * dpi);
            DockPadX = (int)Math.Round(24 * dpi);
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }

        public Bitmap EnsureStageCache()
        {
            if (Pal == null || Width <= 2 || Height <= 2) return null;
            if (_stageCache != null && _stageCacheW == Width && _stageCacheH == Height && _stageCacheClassic == ClassicMode)
                return _stageCache;

            if (_stageCache != null) { _stageCache.Dispose(); _stageCache = null; }
            try
            {
                Bitmap bmp = new Bitmap(Width, Height, System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
                using (Graphics g = Graphics.FromImage(bmp))
                {
                    Gfx.DrawKeyArtStage(g, new Rectangle(0, 0, Width, Height), Pal, ClassicMode);
                }
                _stageCache = bmp;
                _stageCacheW = Width;
                _stageCacheH = Height;
                _stageCacheClassic = ClassicMode;
            }
            catch
            {
                if (_stageCache != null) { _stageCache.Dispose(); _stageCache = null; }
            }
            return _stageCache;
        }

        protected override void Dispose(bool disposing)
        {
            if (disposing && _stageCache != null)
            {
                _stageCache.Dispose();
                _stageCache = null;
            }
            base.Dispose(disposing);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;

            // 1. Full-bleed Key Art + cinematic scrim (cached for 0-flicker transparent HUD sync)
            Bitmap bg = EnsureStageCache();
            if (bg != null) g.DrawImageUnscaled(bg, 0, 0);
            else Gfx.DrawKeyArtStage(g, ClientRectangle, Pal, ClassicMode);

            // 2. Center-left Hero Brand Lockup (above Quick VRAM/RR bar & Bottom Launch Dock)
            int padL = (int)Math.Round(38 * Dpi);
            int logoSz = (int)Math.Round(96 * Dpi);
            int dockTop = Math.Max((int)Math.Round(180 * Dpi), Height - DockHeight);
            int logoY = Math.Max((int)Math.Round(34 * Dpi), dockTop - logoSz - (int)Math.Round(54 * Dpi));

            // Subtle dark shadow + rounded logo tile
            Rectangle logoRect = new Rectangle(padL, logoY, logoSz, logoSz);
            using (SolidBrush sh = new SolidBrush(Color.FromArgb(145, 0, 0, 0)))
                Gfx.FillRound(g, sh, new RectangleF(logoRect.X + 2, logoRect.Y + 6, logoRect.Width, logoRect.Height), 18f * Dpi);
            using (GraphicsPath clip = Gfx.RoundPath(logoRect, 18f * Dpi))
            {
                GraphicsState st = g.Save();
                g.SetClip(clip);
                Gfx.DrawAmerEmblem(g, logoRect, Pal, 18f * Dpi);
                g.Restore(st);
                using (Pen lp = new Pen(Color.FromArgb(72, 255, 255, 255), 1.2f))
                    g.DrawPath(lp, clip);
            }

            float textX = logoRect.Right + 22f * Dpi;
            using (Font tf = UiFont.Display(32f, true))
            using (SolidBrush shb = new SolidBrush(Color.FromArgb(150, 0, 0, 0)))
            using (SolidBrush tb = new SolidBrush(Color.FromArgb(248, 250, 254)))
            {
                g.DrawString(HeroTitle, tf, shb, textX + 1.5f, logoY + 6f * Dpi + 2f);
                g.DrawString(HeroTitle, tf, tb, textX, logoY + 6f * Dpi);
            }

            // Crisp accent bar + subtitle
            using (SolidBrush ab = new SolidBrush(Pal.Accent))
                Gfx.FillRound(g, ab, new RectangleF(textX + 2f * Dpi, logoY + 61f * Dpi, 26f * Dpi, 3.2f * Dpi), 1.6f);
            using (Font sf = UiFont.Text(10.6f, false))
            using (SolidBrush sb = new SolidBrush(Color.FromArgb(216, 222, 234)))
                g.DrawString(HeroSubtitle, sf, sb, textX + 36f * Dpi, logoY + 52f * Dpi);

            // 3. Bottom Translucent 2-Row Architectural 4-Column Symmetrical Dock
            Rectangle dockRect = new Rectangle(0, dockTop, Width, Height - dockTop);
            using (SolidBrush dockBg = new SolidBrush(Color.FromArgb(238, 12, 13, 18)))
                g.FillRectangle(dockBg, dockRect);
            using (Pen topLine = new Pen(Color.FromArgb(48, 255, 255, 255), 1f))
                g.DrawLine(topLine, 0, dockTop, Width, dockTop);
            int padX = Math.Max(8, DockPadX);
            int midSepY = dockTop + (DockHeight / 2);
            using (Pen midLine = new Pen(Color.FromArgb(22, 255, 255, 255), 1f))
                g.DrawLine(midLine, padX, midSepY, Width - padX, midSepY);
            if (DockDividerXs != null && DockDividerXs.Length > 0)
            {
                int vTop = dockTop + (int)Math.Round(12 * Dpi);
                int vBot = Math.Max(vTop + 4, Height - (int)Math.Round(12 * Dpi));
                using (Pen vPen = new Pen(Color.FromArgb(28, 255, 255, 255), 1f))
                {
                    for (int i = 0; i < DockDividerXs.Length; i++)
                    {
                        int vx = DockDividerXs[i];
                        if (vx > padX && vx < Width - padX)
                            g.DrawLine(vPen, vx, vTop, vx, vBot);
                    }
                }
            }
        }
    }

    sealed class PlaySettingHudItem
    {
        public bool IsSection;
        public string Label;
        public string Value;
        public string TargetSub;
        public int ValueTone; // 0 = normal bright, 1 = accent/active, 2 = muted/off, 3 = ok/green

        public static PlaySettingHudItem Section(string title, string targetSub)
        {
            return new PlaySettingHudItem { IsSection = true, Label = title, Value = "", TargetSub = targetSub };
        }

        public static PlaySettingHudItem Row(string label, string value, string targetSub, int tone = 0)
        {
            return new PlaySettingHudItem { IsSection = false, Label = label, Value = value, TargetSub = targetSub, ValueTone = tone };
        }
    }

    // Seamless translucent pill button over Hero Key Art (Ko-fi Support / Fluxer Community, zero flicker/box artifact)
    class KofiSupportButton : Control
    {
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        public HeroStagePanel HostStage { get; set; }
        public Image IconImage { get; set; }
        public float IconAspectRatio { get; set; }
        public Color HoverAccent { get; set; }
        private bool _hover, _down;

        public KofiSupportButton(float dpi)
        {
            Dpi = dpi;
            Text = "Buy me a coffee";
            IconImage = Gfx.GetKofiCup();
            IconAspectRatio = 321f / 258f;
            HoverAccent = Color.FromArgb(255, 94, 91);
            Cursor = Cursors.Hand;
            TabStop = true;
            Size = new Size((int)Math.Round(152 * dpi), (int)Math.Round(30 * dpi));
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw | ControlStyles.Selectable, true);
        }

        private int S(float px) { return (int)Math.Round(px * Dpi); }

        protected override void OnMouseEnter(EventArgs e) { _hover = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { _hover = false; _down = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnMouseDown(MouseEventArgs e) { if (e.Button == MouseButtons.Left) { _down = true; Invalidate(); } base.OnMouseDown(e); }
        protected override void OnMouseUp(MouseEventArgs e) { if (_down) { _down = false; Invalidate(); } base.OnMouseUp(e); }
        protected override void OnGotFocus(EventArgs e) { Invalidate(); base.OnGotFocus(e); }
        protected override void OnLostFocus(EventArgs e) { Invalidate(); base.OnLostFocus(e); }
        protected override void OnKeyDown(KeyEventArgs e)
        {
            if (e.KeyCode == Keys.Enter || e.KeyCode == Keys.Space)
            {
                OnClick(EventArgs.Empty);
                e.Handled = true;
                return;
            }
            base.OnKeyDown(e);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null || Width <= 4 || Height <= 4) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;

            // Exact pixel-aligned key art slice underneath the pill (zero WinForms transparency glitch)
            Bitmap bg = HostStage != null ? HostStage.EnsureStageCache() : null;
            if (bg != null)
            {
                g.DrawImageUnscaled(bg, -Left, -Top);
            }
            else if (Parent != null)
            {
                Gfx.DrawKeyArtStage(g, new Rectangle(-Left, -Top, Parent.ClientSize.Width, Parent.ClientSize.Height), Pal, Pal.IsClassic);
            }

            RectangleF r = new RectangleF(0.5f, 0.5f, Width - 1.5f, Height - 1.5f);
            float rad = r.Height * 0.5f;

            Color fillCol = _down
                ? Color.FromArgb(240, 18, 20, 28)
                : (_hover ? Color.FromArgb(228, 24, 27, 36) : Color.FromArgb(182, 13, 15, 22));
            Color accent = HoverAccent.IsEmpty ? Color.FromArgb(255, 94, 91) : HoverAccent;
            Color borderCol = _hover || Focused
                ? Color.FromArgb(220, accent.R, accent.G, accent.B)
                : Color.FromArgb(68, 255, 255, 255);

            using (SolidBrush fb = new SolidBrush(fillCol)) Gfx.FillRound(g, fb, r, rad);
            if (_hover)
            {
                using (SolidBrush glow = new SolidBrush(Color.FromArgb(28, accent.R, accent.G, accent.B)))
                    Gfx.FillRound(g, glow, r, rad);
            }
            using (Pen bp = new Pen(borderCol, 1f)) Gfx.DrawRound(g, bp, r, rad);

            // Brand icon on left
            float aspect = IconAspectRatio > 0.1f ? IconAspectRatio : 1f;
            float iconH = (aspect > 1.05f ? 16.5f : 17.0f) * Dpi;
            float iconW = iconH * aspect;
            float iconX = 11f * Dpi;
            float iconY = (Height - iconH) * 0.5f;
            Image icon = IconImage ?? Gfx.GetKofiCup();
            if (icon != null)
            {
                g.InterpolationMode = InterpolationMode.HighQualityBicubic;
                g.PixelOffsetMode = PixelOffsetMode.HighQuality;
                g.CompositingQuality = CompositingQuality.HighQuality;
                g.DrawImage(icon, new RectangleF(iconX, iconY, iconW, iconH));
            }
            else
            {
                RectangleF badgeR = new RectangleF(iconX, iconY + 1f, iconH, iconH - 2f);
                using (SolidBrush hb = new SolidBrush(accent))
                    g.FillEllipse(hb, badgeR);
            }

            // Crisp "Buy me a coffee" text
            float textX = iconX + iconW + 7f * Dpi;
            RectangleF tr = new RectangleF(textX, 0f, Math.Max(20f, Width - textX - 10f * Dpi), Height);
            using (StringFormat sf = new StringFormat { Alignment = StringAlignment.Near, LineAlignment = StringAlignment.Center, FormatFlags = StringFormatFlags.NoWrap, Trimming = StringTrimming.EllipsisCharacter })
            using (Font f = UiFont.Semi(8.4f))
            using (SolidBrush tb = new SolidBrush(_hover ? Color.FromArgb(255, 255, 255) : Color.FromArgb(236, 240, 248)))
                g.DrawString(Text, f, tb, tr, sf);
        }
    }

    // True Opacity-0% seamless right-side Active Settings HUD over Hero Key Art (zero box/border/flicker)
    class ActiveSettingsHudPanel : Control
    {
        public Palette Pal { get; set; }
        public float Dpi { get; set; }
        public HeroStagePanel HostStage { get; set; }
        public event Action<string> NavigateCategory;

        private List<PlaySettingHudItem> _items = new List<PlaySettingHudItem>();
        private int _scrollY = 0;
        private int _contentHeight = 0;
        private int _hoverIdx = -1;
        private bool _hoverEdit = false;
        private bool _hoverThumb = false;
        private bool _draggingThumb = false;
        private int _dragStartMouseY = 0;
        private int _dragStartScrollY = 0;
        private Rectangle _editRect = Rectangle.Empty;
        private Rectangle _thumbRect = Rectangle.Empty;
        private Rectangle _trackRect = Rectangle.Empty;
        private readonly List<Rectangle> _itemRects = new List<Rectangle>();

        public ActiveSettingsHudPanel(float dpi)
        {
            Dpi = dpi;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw | ControlStyles.Selectable, true);
        }

        private int S(float px) { return (int)Math.Round(px * Dpi); }
        private int HeaderHeight { get { return S(25f); } }
        private int BodyTop { get { return HeaderHeight + S(3f); } }
        private int BodyHeight { get { return Math.Max(1, Height - BodyTop); } }
        private int MaxScroll { get { return Math.Max(0, _contentHeight - BodyHeight); } }

        public void SetItems(List<PlaySettingHudItem> items)
        {
            _items = items ?? new List<PlaySettingHudItem>();
            RecalcContentHeight();
            if (_scrollY > MaxScroll) _scrollY = MaxScroll;
            Invalidate();
        }

        private void RecalcContentHeight()
        {
            int y = 0;
            for (int i = 0; i < _items.Count; i++)
            {
                PlaySettingHudItem it = _items[i];
                if (it.IsSection) y += (i == 0 ? S(16f) : S(21f));
                else y += S(17.5f);
            }
            _contentHeight = y + S(4f);
        }

        protected override void OnResize(EventArgs e)
        {
            base.OnResize(e);
            if (_scrollY > MaxScroll) _scrollY = MaxScroll;
            Invalidate();
        }

        protected override void OnMouseWheel(MouseEventArgs e)
        {
            base.OnMouseWheel(e);
            if (MaxScroll <= 0) return;
            int delta = e.Delta > 0 ? -S(36f) : S(36f);
            int next = Math.Max(0, Math.Min(MaxScroll, _scrollY + delta));
            if (next != _scrollY)
            {
                _scrollY = next;
                Invalidate();
            }
        }

        protected override void OnMouseMove(MouseEventArgs e)
        {
            base.OnMouseMove(e);
            if (_draggingThumb)
            {
                int trackSpan = Math.Max(1, _trackRect.Height - _thumbRect.Height);
                int dy = e.Y - _dragStartMouseY;
                int next = _dragStartScrollY + (int)Math.Round((dy * (double)MaxScroll) / trackSpan);
                next = Math.Max(0, Math.Min(MaxScroll, next));
                if (next != _scrollY) { _scrollY = next; Invalidate(); }
                return;
            }

            bool prevEdit = _hoverEdit;
            bool prevThumb = _hoverThumb;
            int prevIdx = _hoverIdx;

            _hoverEdit = _editRect.Contains(e.Location);
            _hoverThumb = !_thumbRect.IsEmpty && Rectangle.Inflate(_thumbRect, S(4f), S(2f)).Contains(e.Location);
            _hoverIdx = -1;
            if (!_hoverEdit && !_hoverThumb && e.Y >= BodyTop)
            {
                for (int i = 0; i < _itemRects.Count && i < _items.Count; i++)
                {
                    if (!_itemRects[i].IsEmpty && _itemRects[i].Contains(e.Location))
                    {
                        _hoverIdx = i;
                        break;
                    }
                }
            }

            bool clickable = _hoverEdit || _hoverThumb || (_hoverIdx >= 0 && !string.IsNullOrEmpty(_items[_hoverIdx].TargetSub));
            Cursor = clickable ? Cursors.Hand : Cursors.Default;
            if (prevEdit != _hoverEdit || prevThumb != _hoverThumb || prevIdx != _hoverIdx) Invalidate();
        }

        protected override void OnMouseLeave(EventArgs e)
        {
            base.OnMouseLeave(e);
            if (_draggingThumb) return;
            if (_hoverEdit || _hoverThumb || _hoverIdx != -1)
            {
                _hoverEdit = false;
                _hoverThumb = false;
                _hoverIdx = -1;
                Cursor = Cursors.Default;
                Invalidate();
            }
        }

        protected override void OnMouseDown(MouseEventArgs e)
        {
            base.OnMouseDown(e);
            if (e.Button != MouseButtons.Left) return;
            Focus();

            if (!_thumbRect.IsEmpty && Rectangle.Inflate(_thumbRect, S(5f), S(2f)).Contains(e.Location))
            {
                _draggingThumb = true;
                _dragStartMouseY = e.Y;
                _dragStartScrollY = _scrollY;
                Capture = true;
                Invalidate();
                return;
            }
            if (!_trackRect.IsEmpty && Rectangle.Inflate(_trackRect, S(5f), 0).Contains(e.Location))
            {
                double frac = (double)(e.Y - _trackRect.Y - (_thumbRect.Height / 2)) / Math.Max(1, _trackRect.Height - _thumbRect.Height);
                _scrollY = Math.Max(0, Math.Min(MaxScroll, (int)Math.Round(frac * MaxScroll)));
                Invalidate();
                return;
            }
            if (_editRect.Contains(e.Location))
            {
                if (NavigateCategory != null) NavigateCategory("gen");
                return;
            }
            if (e.Y >= BodyTop)
            {
                for (int i = 0; i < _itemRects.Count && i < _items.Count; i++)
                {
                    if (!_itemRects[i].IsEmpty && _itemRects[i].Contains(e.Location))
                    {
                        string sub = _items[i].TargetSub;
                        if (!string.IsNullOrEmpty(sub) && NavigateCategory != null)
                            NavigateCategory(sub);
                        return;
                    }
                }
            }
        }

        protected override void OnMouseUp(MouseEventArgs e)
        {
            base.OnMouseUp(e);
            if (_draggingThumb)
            {
                _draggingThumb = false;
                Capture = false;
                Invalidate();
            }
        }

        private static void DrawShadowText(Graphics g, string text, Font font, Color color, RectangleF rect, StringFormat sf, float alphaScale = 1.0f)
        {
            if (string.IsNullOrEmpty(text) || alphaScale <= 0.02f) return;
            float a = Math.Max(0f, Math.Min(1f, alphaScale));
            int shA = (int)Math.Round(210 * a);
            int fgA = (int)Math.Round(color.A * a);
            using (SolidBrush sh = new SolidBrush(Color.FromArgb(shA, 4, 6, 10)))
                g.DrawString(text, font, sh, new RectangleF(rect.X + 1f, rect.Y + 1f, rect.Width, rect.Height), sf);
            using (SolidBrush fg = new SolidBrush(Color.FromArgb(fgA, color.R, color.G, color.B)))
                g.DrawString(text, font, fg, rect, sf);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            if (Pal == null || Width <= 4 || Height <= 4) return;
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;

            // 1. Exact pixel-aligned key art slice (true 0% opacity container, seamless with stage)
            Bitmap bg = HostStage != null ? HostStage.EnsureStageCache() : null;
            if (bg != null)
            {
                g.DrawImageUnscaled(bg, -Left, -Top);
            }
            else if (Parent != null)
            {
                Gfx.DrawKeyArtStage(g, new Rectangle(-Left, -Top, Parent.ClientSize.Width, Parent.ClientSize.Height), Pal, Pal.IsClassic);
            }

            int scrollReserve = MaxScroll > 0 ? S(11f) : S(2f);
            int rightEdge = Width - scrollReserve;

            // 2. Minimalist Header (no solid card fill or box border)
            using (SolidBrush acc = new SolidBrush(Pal.Accent))
                Gfx.FillRound(g, acc, new RectangleF(0, S(6f), S(3f), S(13f)), 1.5f);

            using (StringFormat sfL = new StringFormat { Alignment = StringAlignment.Near, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap })
            using (StringFormat sfR = new StringFormat { Alignment = StringAlignment.Far, LineAlignment = StringAlignment.Center, Trimming = StringTrimming.EllipsisCharacter, FormatFlags = StringFormatFlags.NoWrap })
            {
                _editRect = new Rectangle(Math.Max(S(120f), rightEdge - S(52f)), 0, S(52f), HeaderHeight);
                using (Font fHead = UiFont.Display(9.2f, true))
                    DrawShadowText(g, "ACTIVE SETTINGS", fHead, Color.FromArgb(248, 250, 254), new RectangleF(S(9f), 0, Math.Max(40, _editRect.Left - S(12f)), HeaderHeight), sfL);

                using (Font fEdit = UiFont.Semi(8.2f))
                    DrawShadowText(g, "Edit  \u203A", fEdit, _hoverEdit ? Pal.AccentLight : Color.FromArgb(204, 212, 226), _editRect, sfR);

                using (Pen divPen = new Pen(Color.FromArgb(46, 255, 255, 255), 1f))
                    g.DrawLine(divPen, 0, HeaderHeight - 1, rightEdge, HeaderHeight - 1);

                // 3. Scrollable Transparent Rows
                Rectangle bodyRect = new Rectangle(0, BodyTop, rightEdge, BodyHeight);
                _itemRects.Clear();
                for (int i = 0; i < _items.Count; i++) _itemRects.Add(Rectangle.Empty);

                GraphicsState st = g.Save();
                g.SetClip(bodyRect);

                using (Font fSec = UiFont.Semi(7.3f))
                using (Font fLbl = UiFont.Text(8.3f, false))
                using (Font fVal = UiFont.Semi(8.3f))
                {
                    int y = BodyTop - _scrollY;
                    int bodyBot = BodyTop + BodyHeight;
                    for (int i = 0; i < _items.Count; i++)
                    {
                        PlaySettingHudItem it = _items[i];
                        int rowH = it.IsSection ? (i == 0 ? S(16f) : S(21f)) : S(17.5f);
                        if (y + rowH >= BodyTop && y <= bodyBot)
                        {
                            Rectangle rowRect = new Rectangle(0, y, rightEdge, rowH);
                            _itemRects[i] = Rectangle.Intersect(rowRect, bodyRect);
                            bool hovered = (_hoverIdx == i);

                            // Smooth edge fade for partially-clipped top/bottom rows while scrolling
                            float edgeAlpha = 1.0f;
                            if (y < BodyTop)
                                edgeAlpha = Math.Max(0f, (float)(y + rowH - BodyTop) / Math.Max(1f, rowH));
                            else if (y + rowH > bodyBot)
                                edgeAlpha = Math.Max(0f, (float)(bodyBot - y) / Math.Max(1f, rowH));
                            if (edgeAlpha < 0.88f) { y += rowH; continue; }

                            if (it.IsSection)
                            {
                                int topOff = i == 0 ? S(1f) : S(6f);
                                RectangleF secRect = new RectangleF(0, y + topOff, rightEdge, rowH - topOff);
                                Color secCol = hovered ? Color.FromArgb(255, 255, 255) : Pal.AccentLight;
                                DrawShadowText(g, it.Label, fSec, secCol, secRect, sfL, edgeAlpha);

                                SizeF sz = g.MeasureString(it.Label, fSec);
                                float lx = Math.Min(rightEdge - S(6f), sz.Width + S(8f));
                                float ly = y + topOff + ((rowH - topOff) * 0.5f);
                                if (rightEdge - lx > S(14f))
                                {
                                    using (Pen fadeSecPen = new Pen(Color.FromArgb((int)Math.Round(34 * edgeAlpha), 255, 255, 255), 1f))
                                        g.DrawLine(fadeSecPen, lx, ly, rightEdge, ly);
                                }
                            }
                            else
                            {
                                if (hovered)
                                {
                                    using (SolidBrush hb = new SolidBrush(Color.FromArgb((int)Math.Round(255 * edgeAlpha), Pal.Accent)))
                                        g.FillRectangle(hb, 0, y + S(4f), S(2f), rowH - S(8f));
                                }

                                int valW = Math.Max(S(112f), (int)Math.Round(rightEdge * 0.56f));
                                int lblX = hovered ? S(6f) : S(2f);
                                int lblW = Math.Max(S(70f), rightEdge - valW - lblX - S(6f));
                                RectangleF lblRect = new RectangleF(lblX, y, lblW, rowH);
                                RectangleF valRect = new RectangleF(rightEdge - valW, y, valW, rowH);

                                Color lblCol = hovered ? Color.FromArgb(248, 250, 254) : Color.FromArgb(204, 211, 224);
                                Color valCol;
                                if (it.ValueTone == 1) valCol = Pal.AccentLight;
                                else if (it.ValueTone == 2) valCol = Color.FromArgb(152, 162, 180);
                                else if (it.ValueTone == 3) valCol = Pal.Ok;
                                else valCol = Color.FromArgb(248, 250, 254);

                                DrawShadowText(g, it.Label, fLbl, lblCol, lblRect, sfL, edgeAlpha);
                                DrawShadowText(g, it.Value, fVal, valCol, valRect, sfR, edgeAlpha);
                            }
                        }
                        y += rowH;
                    }
                }
                g.Restore(st);
            }

            // 4. Ultra-thin minimalist scrollbar (only when content overflows)
            if (MaxScroll > 0)
            {
                int trackX = Width - S(4f);
                int trackW = Math.Max(2, S(3f));
                _trackRect = new Rectangle(trackX, BodyTop + S(2f), trackW, Math.Max(S(24f), BodyHeight - S(4f)));
                int thumbH = Math.Max(S(26f), (int)Math.Round(_trackRect.Height * ((double)BodyHeight / Math.Max(1, _contentHeight))));
                int thumbTravel = Math.Max(1, _trackRect.Height - thumbH);
                int thumbY = _trackRect.Y + (int)Math.Round(thumbTravel * ((double)_scrollY / Math.Max(1, MaxScroll)));
                _thumbRect = new Rectangle(trackX, thumbY, trackW, thumbH);

                using (SolidBrush tb = new SolidBrush(Color.FromArgb(26, 255, 255, 255)))
                    Gfx.FillRound(g, tb, _trackRect, trackW * 0.5f);
                int alpha = (_draggingThumb || _hoverThumb) ? 190 : 102;
                using (SolidBrush th = new SolidBrush(Color.FromArgb(alpha, 240, 244, 252)))
                    Gfx.FillRound(g, th, _thumbRect, trackW * 0.5f);
            }
            else
            {
                _trackRect = Rectangle.Empty;
                _thumbRect = Rectangle.Empty;
            }
        }
    }

    // ========================================================================
    // Main AMER Launcher Form (Clean, Minimal, Gamer-First)
    // ========================================================================
    class LauncherForm : Form
    {
        private const string AppVersion = "7.0.6";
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
        private string _nvShaderHeapMissingExes = "";
        private bool _nvDriverWarned = false;
        private double _estimatedVramGb = 0.0;
        private double _wddmBudgetGb = 5.03;
        private bool _pagefilePrompted = false;
        private bool _diskSuboptPrompted = false;
        private System.Windows.Forms.Timer _diskWatchTimer;
        private long _lastCheckedFreeDiskGb = -1;
        private bool _switchedTo60 = false;
        private int _origHz = 0;
        private StreamWriter _logWriter;
        private string _activeLogPath, _activeArchivePath;
        private readonly object _logLock = new object();
        private readonly DiscordRpcClient _discordRpc = new DiscordRpcClient();
        private long _playStartUnix = 0;
        private bool _closeAfterGameExit = false;

        // Top Bar & Bottom Status Bar (Clean Dark-Only Minimalist Top-Nav)
        private Panel _topBar, _bottomBar, _contentHost, _brandLogoPanel, _topDivider;
        private Label _lblBrandMain, _lblTopVer;
        private NavButton _navPlay, _navSetup, _navSettings, _navLogs;
        private AccentButton _btnCheckUpdate;

        // Pages
        private Panel _pagePlay, _pageSetup, _pageSettings, _pageLogs;

        // Play Page (AMER 7.0 Full-Bleed Key Art + Quick VRAM/RR Strip + Bottom Launch Dock + Transparent Right Active Settings HUD)
        private const string KofiSupportUrl = "https://ko-fi.com/morizbrasco";
        private const string FluxerCommunityUrl = "https://fluxer.gg/kvPo2lIi";
        private HeroStagePanel _heroStage;
        private KofiSupportButton _btnKofi, _btnFluxer;
        private ActiveSettingsHudPanel _playSettingsHud;
        private SegmentedControl _dockEngineSeg, _dockProfileSeg, _dockVramSeg, _dockVisualSeg;
        private ToggleSwitch _dockRrToggle;
        private ModernDropdown _dockRrPreset, _dockTexDetail;
        private ModernSlider _dockYellowSlider;
        private ProfileStopSlider _dockTuningSlider;
        private Panel _dockDivider, _dockDivider2, _dockQuickDiv, _dockQuickDiv2, _dockQuickDiv3;
        private Label _lblDockEngine, _lblDockProfile, _lblDockTuning, _lblDockVram, _lblDockRr, _lblDockTex, _lblDockVisual, _lblDockYellow;
        private Label _lblHeroStatus, _lblPreloadStat, _lblFactsBar, _lblReadinessPill;
        private AccentButton _btnPlay, _btnPlayMods, _btnStop, _btnPreload, _btnMissingFix;
        private ModernProgressBar _progPreload;

        // Shared Step Arrays
        private static readonly string[] ProfileChoices = new[] { "Series S", "Series X", "PS5 Pro", "High-End" };
        private static readonly string[] DensitySteps = new[] { "0%", "10%", "25%", "40%", "50%", "65%", "75%", "85%", "100%", "125%", "150%" };
        private static readonly string[] FpsCapValues = new[] { "15", "20", "24", "30", "40", "45", "48", "50", "60", "72", "75", "90", "100", "120" };
        private static readonly string[] FpsCapLabels = new[] { "15 FPS", "20 FPS", "24 FPS", "30 FPS", "40 FPS", "45 FPS", "48 FPS", "50 FPS", "60 FPS", "72 FPS", "75 FPS", "90 FPS", "100 FPS", "120 FPS" };
        private static readonly string[] ScaleValues = new[] { "0.333", "0.50", "0.5333", "0.58", "0.667", "0.77", "1.00" };
        private static readonly string[] ScaleLabels = new[] { "33% Ultra", "50% Perf", "53%", "58% Bal", "67% Qual", "77%", "100% Native" };
        private static readonly string[] FgGenValues = new[] { "off", "2x", "3x", "4x", "5x", "6x" };
        private static readonly string[] FgGenLabels = new[] { "Off", "2x", "3x", "4x", "5x", "6x" };
        private static readonly string[] SharpenValues = new[] { "off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1.0" };
        private static readonly string[] SharpenLabels = new[] { "Off", "10%", "20%", "30%", "40%", "50%", "60%", "70%", "80%", "90%", "100%" };
        private static readonly string[] VramValues = new[] { "Off", "4 GB", "6 GB", "8 GB" };
        private static readonly string[] VisualQuickValues = new[] { "Off", "Natural", "Next-Gen" };
        private static readonly string[] VisualQuickLabels = new[] { "Original", "Natural", "Next-Gen" };
        private static readonly string[] YellowFilterSteps = new[]
        {
            "0%", "5%", "10%", "15%", "20%", "25%", "30%", "35%", "40%", "45%",
            "50%", "55%", "60%", "65%", "70%", "75%", "80%", "85%", "90%", "95%", "100%"
        };
        private const int DefaultYellowFilterStep = 12; // 60%
        private static readonly string[] TextureDetailValues = new[] { "default", "full", "1 level down", "2 levels down" };
        private static readonly string[] TextureDetailLabels = new[] { "Default", "Full", "1 Level Down", "2 Levels Down" };
        private static readonly string[] AfValues = new[] { "0", "4", "8", "16", "16_all" };
        private static readonly string[] AfLabels = new[] { "Off", "4x", "8x", "16x", "16x All" };
        private static readonly string[] StreamBudgetValues = new[] { "Auto", "2048", "2560", "3072", "3584", "4096" };
        private static readonly string[] StreamBudgetLabels = new[] { "Auto", "2048 MB", "2560 MB", "3072 MB", "3584 MB", "4096 MB" };
        private static readonly string[] NativeSensValues = new[] { "0.0006", "0.0008", "0.0010", "0.0012", "0.0015", "0.0018", "0.0022", "0.0026", "0.0030", "0.0040" };
        private static readonly string[] NativeSensLabels = new[] { "Very Slow", "Slow", "Low", "Med-Low", "Default", "Med-High", "Fast", "Faster", "High", "Max" };
        private static readonly string[] NativeStickSensValues = new[] { "0.045", "0.075", "0.100", "0.135", "0.175", "0.220", "0.280", "0.350" };
        private static readonly string[] NativeStickSensLabels = new[] { "0.045 (Slow)", "0.075", "0.100", "0.135 (Default)", "0.175", "0.220", "0.280", "0.350 (Fast)" };
        private static readonly string[] ClassicSensValues = new[] { "0.50", "0.75", "1.00", "1.25", "1.50", "1.75", "2.00", "2.50", "3.00" };
        private static readonly string[] ClassicSensLabels = new[] { "0.50x", "0.75x", "1.00x", "1.25x", "1.50x", "1.75x", "2.00x", "2.50x", "3.00x" };
        private static readonly string[] GameLangValues = new[] { "auto", "en-US", "fr-FR", "de-DE", "es-ES", "it-IT", "pt-BR", "pl-PL", "ru-RU", "zh-CN", "zh-TW", "ja-JP", "ko-KR" };
        private static readonly string[] GameLangLabels = new[] { "Auto (Windows)", "English (en-US)", "French (fr-FR)", "German (de-DE)", "Spanish (es-ES)", "Italian (it-IT)", "Portuguese (pt-BR)", "Polish (pl-PL)", "Russian (ru-RU)", "Chinese Simp. (zh-CN)", "Chinese Trad. (zh-TW)", "Japanese (ja-JP)", "Korean (ko-KR)" };
        private static readonly string[] MenuFpsValues = new[] { "default", "30", "60", "90", "120", "0" };
        private static readonly string[] MenuFpsLabels = new[] { "Default (60)", "30 FPS", "60 FPS", "90 FPS", "120 FPS", "Uncapped" };
        private static readonly string[] HdrPaperValues = new[] { "auto", "120", "160", "203", "250", "300", "400", "500" };
        private static readonly string[] HdrPaperLabels = new[] { "Auto (203 nits)", "120 nits", "160 nits", "203 nits", "250 nits", "300 nits", "400 nits", "500 nits" };
        private static readonly string[] HdrMaxValues = new[] { "auto", "400", "600", "800", "1000", "1500", "2000" };
        private static readonly string[] HdrMaxLabels = new[] { "Auto (Display)", "400 nits", "600 nits", "800 nits", "1000 nits", "1500 nits", "2000 nits" };
        private static readonly string[] DsGainValues = new[] { "0", "4", "6", "8", "10", "12", "14" };
        private static readonly string[] DsGainLabels = new[] { "0 dB", "+4 dB", "+6 dB", "+8 dB (Default)", "+10 dB", "+12 dB", "+14 dB" };
        private AccentButton _btnPreSeriesS, _btnPreSeriesX, _btnPrePs5Pro, _btnPreHighEnd;

        // PC Setup Page
        private Label _lblSetupSummary, _lblGpuPrefVal, _lblSavesVal, _lblCacheVal, _lblNativeSetupVal;
        private AccentButton _btnFixAllSetup, _btnNativeSetup;
        private Label _lblMfgVal;
        private AccentButton _btnDlMfg;

        // Settings Clean Full-Width Layout (Top Sub-Tab Bar + Compact Live VRAM Meter + Full-Width Rows)
        private Panel _settingsTopBar, _settingsCenterHost;
        private AccentButton _tabGen, _tabUp, _tabGfx, _tabCtrl, _tabMods, _tabAdv, _btnSettingsReset;
        private VramMeterPanel _vramMeter;
        private Panel _subGen, _subGfx, _subUp, _subCtrl, _subAdv, _subMods;
        private FlowLayoutPanel _modsListHost;
        private Label _lblModsSummary;
        private AccentButton _btnInstallKerosene;
        private Label _lblAutoSaved;
        private string _activeSettingsSub = "gen";
        private readonly List<SettingRowPanel> _classicOnlyRows = new List<SettingRowPanel>();
        private readonly List<SettingRowPanel> _nativeOnlyRows = new List<SettingRowPanel>();

        // Logs Filter
        private readonly List<string> _logHistory = new List<string>();
        private string _logFilter = "All";
        private AccentButton _btnLogAll, _btnLogAct, _btnLogWarn;

        // General, Display & Upscaling Controls (1-Click Segmented & Clear Dropdowns)
        private SegmentedControl _segEngine, _segProfileGen, _segTuningGen, _segDisplayMode, _segAfterLaunch, _segUpscaler, _segFgGen, _segReflex, _segVramMode, _segForceAf, _segPerfOverlay;
        private ModernDropdown _ddRes, _ddFpsCap, _ddScale, _ddSharpening, _ddStreamBudget, _ddGpuMode, _ddDlssPreset, _ddFgBackend, _ddRrPreset, _ddModHostName, _ddGameLang, _ddMenuFpsCap, _ddHdrPaperWhite, _ddHdrMaxNits;
        private ToggleSwitch _tgNativeShaderSwap, _tgRt, _tgDlssRr, _tgSkipIntro, _tgDiscordRpc, _tgHdr, _tgForce60, _tgNoTearing, _tgStretch, _tgTrainer, _tgStrictAlias, _tgUltimateEd, _tgViceCityPack, _tgModsEnabled;
        private AccentButton _btnExportAmericasM;
        private AccentButton _btnDlDlss, _btnDlFsr, _btnDlXess;
        private Label _lblUpscalerRuntimeState;

        // Controls & Keybind Editor
        private SegmentedControl _segPrompts, _segCtrlTarget, _segAutoCenter, _segControlsMode, _segDsTriggers, _segDsHaptics, _segDsTouchpad;
        private ToggleSwitch _tgKbmEnabled, _tgDualSense, _tgInvertY, _tgKbDriving, _tgWheelSwitch, _tgNativeActions, _tgAutoPadLayout, _tgWheelInvert;
        private Label _lblKbmToggle, _lblCtrlHint;
        private ModernDropdown _ddAimSens, _ddStickSens, _ddSprintMode, _ddDsStrength, _ddDsLightbar, _ddDsHapticsGain;
        private FlowLayoutPanel _ctrlListHost;
        private bool _ctrlTargetNative = true;

        // Engine INI & Setup labels
        private FlowLayoutPanel _gfxListHost, _advListHost;
        private TextBox _txtAdvSearch;
        private readonly List<SettingRowPanel> _iniRows = new List<SettingRowPanel>();
        private readonly Dictionary<string, AccentButton> _advCatButtons = new Dictionary<string, AccentButton>();
        private Label _lblGameDirVal, _lblNvHeapVal, _lblNvDriverVal, _lblPagefileVal, _lblDiskVal, _lblAdvUpdateVal;
        private AccentButton _btnNvHeap, _btnNvDriverInfo, _btnPagefile, _btnAdvCheckUpdate;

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
            bool migratedToV7 = false;
            if (!isFirstRun && _cfg.ConfigSchemaVersion < LauncherConfig.CurrentConfigSchemaVersion)
            {
                // Clean 1x upgrade from pre-v7.0.0 configs: back up old .ini files, then write clean v7.0.0 defaults
                // while keeping saves (data\*\saves), game-dir.txt, mods\, cache\, and upscaler DLLs 100% untouched.
                BackupAndResetLegacyConfigsForV700(_larpRoot, _configPath);
                _cfg = LauncherConfig.CreateAutoDefault(_gpu, _nativeRes);
                _cfg.ConfigSchemaVersion = LauncherConfig.CurrentConfigSchemaVersion;
                _cfg.Preset4GbVersion = LauncherConfig.CurrentPreset4GbVersion;
                ApplyCleanPresetAfterV700Reset();
                KeybindManager.ApplyGtaRdrPreset(KeybindManager.GetBindingsPath(_larpRoot, false), false, false);
                if (Directory.Exists(Path.Combine(_larpRoot, @"bin\native")))
                    KeybindManager.ApplyGtaRdrPreset(KeybindManager.GetBindingsPath(_larpRoot, true), true, false);
                SaveConfigSilent();
                migratedToV7 = true;
                _importedSaveNotice = "Upgraded settings cleanly to AMER v" + AppVersion + " (old configs backed up as *.v614.bak).";
            }
            else if (isFirstRun)
            {
                _cfg.ConfigSchemaVersion = LauncherConfig.CurrentConfigSchemaVersion;
                if (EffectiveVramMode() == "4 GB")
                {
                    Apply4GbGraphicsPresetToIni(true);
                    _cfg.Preset4GbVersion = LauncherConfig.CurrentPreset4GbVersion;
                }
                else if (EffectiveVramMode() == "6 GB")
                {
                    Apply6GbGraphicsPresetToIni(true);
                }
                KeybindManager.ApplyGtaRdrPreset(KeybindManager.GetBindingsPath(_larpRoot, false), false, false);
                if (Directory.Exists(Path.Combine(_larpRoot, @"bin\native")))
                    KeybindManager.ApplyGtaRdrPreset(KeybindManager.GetBindingsPath(_larpRoot, true), true, false);
                SaveConfigSilent();
            }
            else if (EffectiveVramMode() == "4 GB" && _cfg.Preset4GbVersion < LauncherConfig.CurrentPreset4GbVersion)
            {
                if (string.IsNullOrEmpty(_cfg.Pre4GbResolution)) _cfg.Pre4GbResolution = _cfg.Resolution;
                if (string.IsNullOrEmpty(_cfg.Pre4GbFrameGen)) _cfg.Pre4GbFrameGen = _cfg.FrameGen;
                if (string.IsNullOrEmpty(_cfg.Pre4GbDlssRr)) _cfg.Pre4GbDlssRr = _cfg.DlssRr ? "1" : "0";
                if (string.IsNullOrEmpty(_cfg.Pre6GbUpscalerScale)) _cfg.Pre6GbUpscalerScale = _cfg.UpscalerScale;
                if (IsResolutionAbove720p(_cfg.Resolution, _nativeRes)) _cfg.Resolution = "1280x720";
                _cfg.UpscalerScale = "0.667";
                _cfg.FrameGen = "off";
                _cfg.DlssRr = false;
                Apply4GbGraphicsPresetToIni(true);
                SyncLauncherDisplaySettingsToIni();
                _cfg.Preset4GbVersion = LauncherConfig.CurrentPreset4GbVersion;
                SaveConfigSilent();
            }
            if (!migratedToV7 && _cfg.ConfigSchemaVersion != LauncherConfig.CurrentConfigSchemaVersion)
            {
                _cfg.ConfigSchemaVersion = LauncherConfig.CurrentConfigSchemaVersion;
                SaveConfigSilent();
            }
            _pal = CreatePalette();
            _gameDir = LoadGameDir();
            TryAutoImportAppDataSaves();

            AutoScaleMode = AutoScaleMode.None;
            Text = "AMER v" + AppVersion;
            Size = Z(1100, 660);
            MinimumSize = Z(980, 610);
            StartPosition = FormStartPosition.CenterScreen;
            Font = UiFont.Text(9.0f);
            try { Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath); } catch { }

            BuildLayout();
            PopulateControls();
            LoadIniRows();
            RefreshReadiness();
            ApplyTheme();
            SwitchPage("Play");

            Shown += (s, e) => { _btnPlay.Focus(); StartNvHeapCheckAsync(); CheckForUpdatesAsync(false); };
            Activated += (s, e) => { if (GetFreeDiskGb(_larpRoot) != _lastCheckedFreeDiskGb) RefreshReadiness(); };
            FormClosing += (s, e) => { _discordRpc.Dispose(); StopHidingPreloadWindow(); StopDiskWatchTimer(); if (_activeKind == "preload" && _activeProc != null) { try { if (!_activeProc.HasExited) StopActiveProcess(); } catch { } } RestoreDisplayIfSwitched(); CloseLogWriter(); };
        }

        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            NativeApi.SetTitleBarTheme(Handle, _pal.IsDark);
        }

        private static void BackupAndResetLegacyConfigsForV700(string larpRoot, string configPath)
        {
            string[] files = new[]
            {
                configPath,
                GameSettingsIni.GetPath(larpRoot),
                Path.Combine(larpRoot, "controls.ini"),
                Path.Combine(larpRoot, @"bin\native\bindings.ini")
            };
            foreach (string f in files)
            {
                try
                {
                    if (!File.Exists(f)) continue;
                    string bak = f + ".v614.bak";
                    if (!File.Exists(bak)) File.Copy(f, bak, false);
                    File.Delete(f);
                }
                catch { }
            }
        }

        private void ApplyCleanPresetAfterV700Reset()
        {
            string vram = EffectiveVramMode();
            if (vram == "4 GB") Apply4GbGraphicsPresetToIni(true);
            else if (vram == "6 GB") Apply6GbGraphicsPresetToIni(true);
        }

        private static string ResolveNativeExe(string larpRoot)
        {
            return Path.Combine(larpRoot, @"bin\native\AmerHustler.exe");
        }

        private static bool HasNativeRuntimeTools(string larpRoot)
        {
            return File.Exists(Path.Combine(larpRoot, @"bin\native\hustler_game.dll"))
                && File.Exists(Path.Combine(larpRoot, @"bin\native\hustler_builder.exe"))
                && File.Exists(Path.Combine(larpRoot, @"bin\native\shadermaker.exe"));
        }

        private static bool NeedsNativeSetup(string larpRoot)
        {
            return HasNativeRuntimeTools(larpRoot) && !HasNativeEngine(larpRoot);
        }

        private static bool HasNativeEngine(string larpRoot)
        {
            return File.Exists(ResolveNativeExe(larpRoot))
                && File.Exists(Path.Combine(larpRoot, @"bin\native\hustler_game.dll"))
                && File.Exists(Path.Combine(larpRoot, @"bin\native\render.pack"));
        }

        private bool IsEffectiveNativePc()
        {
            if (string.Equals(_cfg.EngineMode, "Classic", StringComparison.OrdinalIgnoreCase)) return false;
            if (string.Equals(_cfg.EngineMode, "Native PC", StringComparison.OrdinalIgnoreCase)) return HasNativeEngine(_larpRoot);
            if (_gpu != null && (_gpu.IsGtx16 || _gpu.IsLegacyNoMesh)) return false;
            return HasNativeEngine(_larpRoot);
        }

        private static bool HasAnyStandardExe(string dir)
        {
            return HasNativeEngine(dir)
                || File.Exists(Path.Combine(dir, @"bin\AmerAsli.exe"))
                || File.Exists(Path.Combine(dir, @"bin\larp.exe"));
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

        private Palette CreatePalette()
        {
            return Palette.Dark(!IsEffectiveNativePc());
        }

        private int DetectTuningStopIndex()
        {
            if (string.Equals(_cfg.TuningMode, "Boost", StringComparison.OrdinalIgnoreCase) || _cfg.FpsBoost) return 2;
            if (string.Equals(_cfg.TuningMode, "Stock", StringComparison.OrdinalIgnoreCase)) return 0;
            if (string.Equals(_cfg.TuningMode, "Tuned", StringComparison.OrdinalIgnoreCase)) return 1;
            string effVram = EffectiveVramMode();
            return effVram != "Off" ? 1 : 0;
        }

        private string DetectGraphicsProfileName(Dictionary<string, string> mapOpt = null)
        {
            Dictionary<string, string> map = mapOpt ?? GameSettingsIni.Load(GameSettingsIni.GetPath(_larpRoot));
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
                return "High-End";
            if (isSeriesX && string.Equals(ds, "high", StringComparison.OrdinalIgnoreCase)
                && string.Equals(gi, "high", StringComparison.OrdinalIgnoreCase)
                && string.Equals(refQ, "high", StringComparison.OrdinalIgnoreCase)
                && string.Equals(vol, "high", StringComparison.OrdinalIgnoreCase))
                return "PS5 Pro";
            return isSeriesX ? "Series X" : "Series S";
        }

        private void SyncProfileAndTuningUi(Dictionary<string, string> mapOpt = null)
        {
            int tuneIdx = DetectTuningStopIndex();
            string prof = DetectGraphicsProfileName(mapOpt);
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                if (_dockTuningSlider != null) _dockTuningSlider.SelectedIndex = tuneIdx;
                if (_segTuningGen != null) _segTuningGen.SelectedIndex = tuneIdx;
                if (_dockProfileSeg != null) _dockProfileSeg.SelectedValue = prof;
                if (_segProfileGen != null) _segProfileGen.SelectedValue = prof;
                if (_dockVramSeg != null) _dockVramSeg.SelectedValue = EffectiveVramMode();
                if (_segVramMode != null) _segVramMode.SelectedValue = EffectiveVramMode();
                if (_btnPreSeriesS != null) { _btnPreSeriesS.Primary = (prof == "Series S"); _btnPreSeriesS.Invalidate(); }
                if (_btnPreSeriesX != null) { _btnPreSeriesX.Primary = (prof == "Series X"); _btnPreSeriesX.Invalidate(); }
                if (_btnPrePs5Pro != null) { _btnPrePs5Pro.Primary = (prof == "PS5 Pro"); _btnPrePs5Pro.Invalidate(); }
                if (_btnPreHighEnd != null) { _btnPreHighEnd.Primary = (prof == "High-End"); _btnPreHighEnd.Invalidate(); }
            }
            finally { _loadingUi = prev; }
        }

        private void ApplyTuningStop(int idx)
        {
            int clamped = Math.Max(0, Math.Min(2, idx));
            _loadingUi = true;
            try
            {
                if (_dockTuningSlider != null) _dockTuningSlider.SelectedIndex = clamped;
                if (_segTuningGen != null) _segTuningGen.SelectedIndex = clamped;
            }
            finally { _loadingUi = false; }

            if (clamped == 0) // Stock (pure unmodified engine, zero RT/VRAM tuners, zero INI changes)
            {
                _cfg.TuningMode = "Stock";
                _cfg.FpsBoost = false;
                ApplyVramModeChange("Off", true);
            }
            else if (clamped == 1) // Tuned (0% visual downgrade on 6/8/12+ GB; preserves manual VRAM tier)
            {
                _cfg.TuningMode = "Tuned";
                _cfg.FpsBoost = false;
                if (EffectiveVramMode() == "Off" && _gpu.RecommendedVramMode != "Off")
                    ApplyVramModeChange(_gpu.RecommendedVramMode, true);
            }
            else // Boost (Tuned + all 6 RAGE9 RT/RTGI/Vol/Alpha tuners + Dynamic Scene Guard on all GPUs)
            {
                _cfg.TuningMode = "Boost";
                _cfg.FpsBoost = true;
                if (EffectiveVramMode() == "Off" && _gpu.RecommendedVramMode != "Off")
                    ApplyVramModeChange(_gpu.RecommendedVramMode, true);
            }

            _loadingUi = true;
            try
            {
                if (_dockTuningSlider != null) _dockTuningSlider.SelectedIndex = clamped;
                if (_segTuningGen != null) _segTuningGen.SelectedIndex = clamped;
            }
            finally { _loadingUi = false; }

            SaveConfigSilent();
            SyncProfileAndTuningUi();
            RefreshHeroCaptionAndTheme();
            UpdateVramMeter();
            RefreshReadiness();
        }

        private string EffectiveNativeUpscaler()
        {
            if (string.Equals(_cfg.Upscaler, "off", StringComparison.OrdinalIgnoreCase)) return "off";
            return _gpu.IsNvidia ? "dlss" : "off";
        }

        private string EffectiveNativeFgBackend()
        {
            if (_cfg.FrameGen == "off") return "off";
            string raw = string.IsNullOrEmpty(_cfg.FrameGenerator) ? "Auto" : _cfg.FrameGenerator;
            if (!string.Equals(raw, "Auto", StringComparison.OrdinalIgnoreCase))
            {
                if (string.Equals(raw, "dlss", StringComparison.OrdinalIgnoreCase) && _cfg.FrameGen != "2x")
                    return "dlss-mfg";
                if (string.Equals(raw, "ditto", StringComparison.OrdinalIgnoreCase))
                    return _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
                return raw.ToLowerInvariant();
            }
            if (_gpu.IsNvidia)
            {
                if (_cfg.FrameGen == "2x") return (_gpu.IsNvidiaAdaOrNewer && HasStreamline() && HasDlssFg()) ? "dlss" : "xess";
                return (_gpu.IsNvidiaAdaOrNewer && HasStreamline() && HasDlssFg()) ? "dlss-mfg" : "xess";
            }
            return _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
        }

        private void SyncEngineSpecificControls()
        {
            bool isNative = IsEffectiveNativePc();
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                if (_segUpscaler != null)
                {
                    if (isNative)
                    {
                        _segUpscaler.SetItems(new[] { "dlss", "off" });
                        _segUpscaler.SelectedValue = EffectiveNativeUpscaler();
                    }
                    else
                    {
                        _segUpscaler.SetItems(new[] { "dlss", "fsr", "xess", "dittosr", "off" });
                        _segUpscaler.SelectedValue = _cfg.Upscaler;
                    }
                }
                if (_segDisplayMode != null)
                {
                    if (isNative)
                    {
                        _segDisplayMode.SetItems(new[] { "borderless", "windowed" });
                        _segDisplayMode.SelectedValue = string.Equals(_cfg.DisplayMode, "windowed", StringComparison.OrdinalIgnoreCase) ? "windowed" : "borderless";
                    }
                    else
                    {
                        _segDisplayMode.SetItems(new[] { "borderless", "fullscreen", "windowed" });
                        _segDisplayMode.SelectedValue = _cfg.DisplayMode;
                    }
                }
                RefreshFgBackendItems();
                SyncRrControls();
            }
            finally { _loadingUi = prev; }
        }

        private bool IsRowAllowedForCurrentEngine(SettingRowPanel row)
        {
            if (row == null) return false;
            bool isNative = IsEffectiveNativePc();
            if (_classicOnlyRows.Contains(row)) return !isNative;
            if (_nativeOnlyRows.Contains(row)) return isNative;
            return true;
        }

        private void ApplyEngineRowVisibility()
        {
            bool isNative = IsEffectiveNativePc();
            foreach (SettingRowPanel r in _classicOnlyRows)
                if (r != null) r.Visible = !isNative;
            foreach (SettingRowPanel r in _nativeOnlyRows)
                if (r != null) r.Visible = isNative;
            if (_advancedBuilt) FilterAdvanced();
        }

        private void RefreshHeroCaptionAndTheme()
        {
            bool isNative = IsEffectiveNativePc();
            bool wantClassic = !isNative;
            if (_pal != null && _pal.IsClassic != wantClassic)
            {
                _pal = CreatePalette();
                ApplyTheme();
            }
            ApplyEngineRowVisibility();
            if (_heroStage != null)
            {
                _heroStage.ClassicMode = wantClassic;
                _heroStage.HeroSubtitle = isNative
                    ? string.Format("v{0}  \u00B7  Native", AppVersion)
                    : (IsEffectiveRtOn()
                        ? string.Format("v{0}  \u00B7  Classic", AppVersion)
                        : string.Format("v{0}  \u00B7  Classic  \u00B7  No-RT", AppVersion));
                _heroStage.Invalidate();
            }
            bool prev = _loadingUi;
            _loadingUi = true;
            if (_dockEngineSeg != null) _dockEngineSeg.SelectedValue = isNative ? "Native" : "Classic";
            if (_segEngine != null) _segEngine.SelectedValue = isNative ? "Native" : "Classic";
            if (_lblDockYellow != null) _lblDockYellow.Visible = isNative;
            if (_dockYellowSlider != null) _dockYellowSlider.Visible = isNative;
            _loadingUi = prev;
            RefreshPlaySettingsSummary();
        }

        private void SwitchEngineMode(bool wantNative)
        {
            if (wantNative && !HasNativeEngine(_larpRoot))
            {
                bool prev = _loadingUi;
                _loadingUi = true;
                if (_dockEngineSeg != null) _dockEngineSeg.SelectedValue = "Classic";
                if (_segEngine != null) _segEngine.SelectedValue = "Classic";
                _loadingUi = prev;
                if (HasNativeRuntimeTools(_larpRoot))
                {
                    DialogResult dr = MessageBox.Show(this,
                        "Native PC requires a one-time setup using your game folder to build AmerHustler.exe and render.pack.\n\n" +
                        "Set up Native PC now?",
                        "AMER — Setup Native PC",
                        MessageBoxButtons.YesNo,
                        MessageBoxIcon.Question);
                    if (dr == DialogResult.Yes) StartNativePcSetup();
                }
                else
                {
                    MessageBox.Show(this, "Native engine files were not found in " + _larpRoot + ".", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
                return;
            }
            _cfg.EngineMode = wantNative ? "Native PC" : "Classic";
            _ctrlTargetNative = IsEffectiveNativePc();
            _loadingUi = true;
            if (_segCtrlTarget != null) _segCtrlTarget.SelectedValue = _ctrlTargetNative ? "Native" : "Classic";
            _loadingUi = false;
            SyncEngineSpecificControls();
            RefreshKeybindEditor();
            LoadIniRows();
            SaveConfigSilent();
            RefreshHeroCaptionAndTheme();
            RefreshReadiness();
        }

        // ====================================================================
        // Main Shell: AMER 7.0 Clean Top Bar (52px) + Content + Footer (30px)
        // ====================================================================
        private void BuildLayout()
        {
            _topBar = new Panel { Dock = DockStyle.Top, Height = S(52) };
            _topBar.Paint += (s, e) =>
            {
                using (Pen bp = new Pen(_pal.Border, 1f))
                    e.Graphics.DrawLine(bp, 0, _topBar.Height - 1, _topBar.Width, _topBar.Height - 1);
            };

            _brandLogoPanel = new Panel { Location = P(18, 12), Size = Z(28, 28) };
            _brandLogoPanel.Paint += (s, e) => Gfx.DrawAmerEmblem(e.Graphics, new Rectangle(0, 0, _brandLogoPanel.Width, _brandLogoPanel.Height), _pal, S(6));

            _lblBrandMain = new Label { Text = "AMER", Location = P(54, 14), AutoSize = true, Font = UiFont.Display(12.2f, true) };
            _titleLabels.Add(_lblBrandMain);

            _topDivider = new Panel { Location = P(116, 15), Size = new Size(1, S(22)), Tag = "strip_divider" };

            _navPlay = new NavButton("Play", _dpi, 76) { Location = P(130, 0) };
            _navSetup = new NavButton("Setup", _dpi, 82) { Location = P(210, 0) };
            _navSettings = new NavButton("Settings", _dpi, 92) { Location = P(296, 0) };
            _navLogs = new NavButton("Logs", _dpi, 76) { Location = P(392, 0) };

            _navPlay.Click += (s, e) => SwitchPage("Play");
            _navSetup.Click += (s, e) => { RefreshReadiness(); SwitchPage("Setup"); };
            _navSettings.Click += (s, e) => { LoadIniRows(); UpdateVramMeter(); SwitchPage("Settings"); };
            _navLogs.Click += (s, e) => SwitchPage("Logs");

            _lblTopVer = new Label
            {
                Text = "v" + AppVersion,
                Size = Z(44, 28),
                TextAlign = ContentAlignment.MiddleRight,
                Font = UiFont.Text(8.3f)
            };
            _mutedLabels.Add(_lblTopVer);

            _btnCheckUpdate = new AccentButton("Check Update") { Size = Z(116, 30), GhostStyle = true };
            _btnCheckUpdate.Click += (s, e) => OnCheckUpdateClicked();

            _topBar.Controls.AddRange(new Control[] { _brandLogoPanel, _lblBrandMain, _topDivider, _navPlay, _navSetup, _navSettings, _navLogs, _btnCheckUpdate, _lblTopVer });
            _topBar.Resize += (s, e) =>
            {
                int rightMargin = S(18);
                _lblTopVer.Location = new Point(_topBar.ClientSize.Width - _lblTopVer.Width - rightMargin, S(12));
                _btnCheckUpdate.Location = new Point(_lblTopVer.Left - _btnCheckUpdate.Width - S(8), S(11));
            };

            _bottomBar = new Panel { Dock = DockStyle.Bottom, Height = S(30), Padding = new Padding(S(16), 0, S(16), 0) };
            _bottomBar.Paint += (s, e) =>
            {
                using (Pen p = new Pen(_pal.Border, 1)) e.Graphics.DrawLine(p, 0, 0, _bottomBar.Width, 0);
            };
            _lblFactsBar = new Label { Dock = DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft, AutoEllipsis = true, Font = UiFont.Text(8.1f) };
            _lblReadinessPill = new Label { Dock = DockStyle.Right, Width = S(260), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Semi(8.2f), Cursor = Cursors.Hand, Tag = "status_ok", Text = "\u25CF  Ready" };
            _lblReadinessPill.Click += (s, e) => { RefreshReadiness(); SwitchPage("Setup"); };
            _mutedLabels.Add(_lblFactsBar);
            _bottomBar.Controls.Add(_lblFactsBar);
            _bottomBar.Controls.Add(_lblReadinessPill);

            _contentHost = new Panel { Dock = DockStyle.Fill, Padding = new Padding(0) };
            BuildPlayPage();
            BuildSetupPage();
            BuildSettingsPage();
            BuildLogsPage();

            _contentHost.Controls.AddRange(new Control[] { _pagePlay, _pageSetup, _pageSettings, _pageLogs });
            Controls.Add(_contentHost);
            Controls.Add(_bottomBar);
            Controls.Add(_topBar);
        }

        private string ResolveEffectiveResolution()
        {
            if (_cfg == null || string.IsNullOrEmpty(_cfg.Resolution) || _cfg.Resolution.Equals("Auto", StringComparison.OrdinalIgnoreCase))
                return LauncherConfig.AlignResolution(_nativeRes.Width, _nativeRes.Height);
            return LauncherConfig.NormalizeResolutionString(_cfg.Resolution);
        }

        private List<string> BuildResolutionList()
        {
            List<string> items = new List<string>
            {
                LauncherConfig.AlignResolution(_nativeRes.Width, _nativeRes.Height),
                "1280x720",
                "1280x800",
                "1360x768",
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
                items.Insert(0, LauncherConfig.NormalizeResolutionString(_cfg.Resolution));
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
            if (!int.TryParse(parts[0], NumberStyles.Integer, CultureInfo.InvariantCulture, out w)
                || !int.TryParse(parts[1], NumberStyles.Integer, CultureInfo.InvariantCulture, out h)) return false;
            if (w < 640 || w > 7680 || h < 480 || h > 4320) return false;
            normalized = LauncherConfig.AlignResolution(w, h);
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

                Label lbl = new Label { Text = prompt, Location = P(14, 12), Size = Z(312, 32), Font = UiFont.Text(9.0f), ForeColor = _pal.Fg };
                TextBox txt = new TextBox { Text = initialValue ?? "", Location = P(14, 48), Size = Z(312, 24), Font = UiFont.Text(9.5f), BackColor = _pal.Surface, ForeColor = _pal.Fg };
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
                string cur = ResolveEffectiveResolution();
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
                _cfg.Resolution = LauncherConfig.NormalizeResolutionString(val);
            }

            _loadingUi = true;
            try
            {
                string active = ResolveEffectiveResolution();
                if (_ddRes != null) _ddRes.SelectedValue = active;
            }
            finally { _loadingUi = false; }
            SaveConfigSilent();
            SyncLauncherDisplaySettingsToIni();
            UpdateVramMeter();
        }

        // ====================================================================
        // Page 1: PLAY (AMER 7.0 Full-Bleed Key Art + Translucent Bottom Launch Dock)
        // ====================================================================
        private void BuildPlayPage()
        {
            _pagePlay = new Panel { Dock = DockStyle.Fill, Padding = new Padding(0) };

            _heroStage = new HeroStagePanel(_dpi) { Dock = DockStyle.Fill, Pal = _pal, ClassicMode = !IsEffectiveNativePc() };

            _lblHeroStatus = new Label
            {
                Text = "",
                Size = Z(460, 20),
                AutoEllipsis = true,
                BackColor = Color.Transparent,
                Tag = "hero_sub",
                Font = UiFont.Text(9.0f)
            };
            _lblPreloadStat = new Label
            {
                Text = "",
                Size = Z(190, 20),
                TextAlign = ContentAlignment.MiddleRight,
                AutoEllipsis = true,
                BackColor = Color.Transparent,
                Tag = "hero_title",
                Font = UiFont.Semi(8.6f),
                Visible = false
            };
            _progPreload = new ModernProgressBar { Size = Z(420, 9), Style = ProgressBarStyle.Continuous, Pal = _pal, Visible = false };

            _lblDockEngine = new Label
            {
                Text = "ENGINE",
                AutoSize = true,
                BackColor = Color.Transparent,
                Tag = "dock_lbl",
                Font = UiFont.Semi(7.3f)
            };
            _dockEngineSeg = new SegmentedControl(new[] { "Native", "Classic" }, _dpi) { Width = S(142), Height = S(34) };
            _dockEngineSeg.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                SwitchEngineMode(string.Equals(_dockEngineSeg.SelectedValue, "Native", StringComparison.OrdinalIgnoreCase));
            };

            _dockDivider = new Panel { Size = new Size(1, S(46)), BackColor = Color.FromArgb(46, 52, 66), Tag = "dock_div" };

            _lblDockProfile = new Label
            {
                Text = "PROFILE",
                AutoSize = true,
                BackColor = Color.Transparent,
                Tag = "dock_lbl",
                Font = UiFont.Semi(7.3f)
            };
            _dockProfileSeg = new SegmentedControl(ProfileChoices, _dpi) { Width = S(268), Height = S(34) };
            _dockProfileSeg.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyGraphicsProfile(_dockProfileSeg.SelectedValue, true); };

            _dockDivider2 = new Panel { Size = new Size(1, S(46)), BackColor = Color.FromArgb(46, 52, 66), Tag = "dock_div" };

            _lblDockTuning = new Label
            {
                Text = "TUNING",
                AutoSize = true,
                BackColor = Color.Transparent,
                Tag = "dock_lbl",
                Font = UiFont.Semi(7.3f)
            };
            _dockTuningSlider = new ProfileStopSlider(_dpi, true) { Pal = _pal, Size = Z(162, 38) };
            _dockTuningSlider.IndexChanged += (s, e) => { if (!_loadingUi) ApplyTuningStop(_dockTuningSlider.SelectedIndex); };
            _toolTip.SetToolTip(_dockTuningSlider, "Stock: pure unmodified engine | Tuned: 0% visual downgrade | Boost: +RT/RTGI tuners & Scene Guard (same on Native & Classic).");

            // Row 2 Dock controls: VISUAL | VRAM | DLSS RR | TEXTURE (matching label-above-control grid)
            _lblDockVram = new Label
            {
                Text = "VRAM",
                AutoSize = true,
                BackColor = Color.Transparent,
                Tag = "dock_lbl",
                Font = UiFont.Semi(7.3f)
            };
            _dockVramSeg = new SegmentedControl(VramValues, _dpi) { Width = S(194), Height = S(32) };
            _dockVramSeg.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                string v = _dockVramSeg.SelectedValue;
                if (v != "Off" && string.Equals(_cfg.TuningMode, "Stock", StringComparison.OrdinalIgnoreCase))
                    _cfg.TuningMode = "Tuned";
                ApplyVramModeChange(v, true);
            };
            _toolTip.SetToolTip(_dockVramSeg, "Quick VRAM tier: Off, 4 GB, 6 GB, or 8 GB.");

            _dockQuickDiv = new Panel { Size = new Size(1, S(34)), BackColor = Color.FromArgb(42, 48, 62), Tag = "dock_div" };

            _lblDockRr = new Label
            {
                Text = "DLSS RR",
                AutoSize = true,
                BackColor = Color.Transparent,
                Tag = "dock_lbl",
                Font = UiFont.Semi(7.3f)
            };
            _dockRrToggle = new ToggleSwitch(_dpi) { Pal = _pal };
            _dockRrToggle.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyDlssRrToggle(_dockRrToggle.Checked); };
            _dockRrPreset = new ModernDropdown(new[] { "F", "E", "D" }, _dpi, 52) { Height = S(30), Pal = _pal };
            _dockRrPreset.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyDlssRrPreset(_dockRrPreset.SelectedValue); };
            _toolTip.SetToolTip(_dockRrPreset, "DLSS Ray Reconstruction preset (F default, E, or D).");

            _dockQuickDiv2 = new Panel { Size = new Size(1, S(34)), BackColor = Color.FromArgb(42, 48, 62), Tag = "dock_div" };
            _dockQuickDiv3 = new Panel { Size = new Size(1, S(34)), BackColor = Color.FromArgb(42, 48, 62), Tag = "dock_div" };

            _lblDockTex = new Label
            {
                Text = "TEXTURE",
                AutoSize = true,
                BackColor = Color.Transparent,
                Tag = "dock_lbl",
                Font = UiFont.Semi(7.3f)
            };
            _dockTexDetail = new ModernDropdown(TextureDetailValues, TextureDetailLabels, _dpi, 132) { Height = S(30), Pal = _pal };
            _dockTexDetail.SelectedValue = "default";
            _dockTexDetail.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyDockTextureDetail(_dockTexDetail.SelectedValue); };
            _toolTip.SetToolTip(_dockTexDetail, "Texture Detail (settings.ini: texture_detail). Lower settings save VRAM.");

            _lblDockVisual = new Label
            {
                Text = "VISUAL",
                AutoSize = true,
                BackColor = Color.Transparent,
                Tag = "dock_lbl",
                Font = UiFont.Semi(7.3f)
            };
            _dockVisualSeg = new SegmentedControl(VisualQuickValues, _dpi, VisualQuickLabels) { Width = S(212), Height = S(32) };
            _dockVisualSeg.SelectedValue = "Next-Gen";
            _dockVisualSeg.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyDockVisualFilter(_dockVisualSeg.SelectedValue); };
            _toolTip.SetToolTip(_dockVisualSeg, "Visual look: Original (vanilla game), Natural (True PC 2.2 de-wash), or Next-Gen (default: deep blacks + vivid clarity, ~0 FPS cost). Full controls in Settings -> Graphics.");

            _lblDockYellow = new Label
            {
                Text = "YELLOW \u00B7 60%",
                AutoSize = true,
                BackColor = Color.Transparent,
                Tag = "dock_lbl",
                Font = UiFont.Semi(7.3f),
                Visible = IsEffectiveNativePc()
            };
            _dockYellowSlider = new ModernSlider(_dpi, 94) { Minimum = 0, Maximum = 20, Pal = _pal, Visible = IsEffectiveNativePc() };
            _dockYellowSlider.SetValueSilent(DefaultYellowFilterStep);
            _dockYellowSlider.ValueChanged += (s, e) =>
            {
                if (_loadingUi) return;
                int pct = _dockYellowSlider.Value * 5;
                ApplyDockYellowFilter(pct.ToString(CultureInfo.InvariantCulture) + "%");
            };
            _toolTip.SetToolTip(_dockYellowSlider, "Slide to adjust RAGE9 timecycle yellow-green tint (0% = removed at source, 60% = default, 100% = vanilla; 0% FPS cost, also live in F10 -> Display).");

            _btnMissingFix = new AccentButton("Fix Setup") { Size = Z(128, 32), Visible = false };
            _btnMissingFix.Click += (s, e) => HandleMissingFixClick();

            _btnPreload = new AccentButton("Compile Shaders") { Size = Z(134, 32), GhostStyle = true };
            _btnPreload.Click += (s, e) => LaunchGame(true, false);
            _toolTip.SetToolTip(_btnPreload, "Compile shaders in the background for smoother gameplay.");

            _btnPlayMods = new AccentButton("Play + Mods") { Size = Z(108, 36) };
            _btnPlayMods.Click += (s, e) => OnPlayWithModsClicked();
            _toolTip.SetToolTip(_btnPlayMods, "Launch with active mods (installs Kerosene if empty).");

            _btnPlay = new AccentButton("\u25B6   PLAY", true) { Size = Z(144, 42) };
            _btnPlay.Click += (s, e) => LaunchGame(false, _cfg.ModsEnabled && CountActiveModsInFolder() > 0);
            _toolTip.SetToolTip(_btnPlay, "Launch the game.");

            _btnStop = new AccentButton("\u25A0   STOP") { Size = Z(144, 42), DangerStyle = true, Visible = false };
            _btnStop.Click += (s, e) => StopActiveProcess();

            _btnKofi = new KofiSupportButton(_dpi) { Pal = _pal, HostStage = _heroStage };
            _btnKofi.Click += (s, e) =>
            {
                try { Process.Start(new ProcessStartInfo(KofiSupportUrl) { UseShellExecute = true }); }
                catch { }
            };
            _toolTip.SetToolTip(_btnKofi, "Support AMER on Ko-fi (" + KofiSupportUrl + ")");

            _btnFluxer = new KofiSupportButton(_dpi)
            {
                Pal = _pal,
                HostStage = _heroStage,
                Text = "Join Community",
                IconImage = Gfx.GetFluxerLogo(),
                IconAspectRatio = 1.0f,
                HoverAccent = Color.FromArgb(107, 102, 255)
            };
            _btnFluxer.Click += (s, e) =>
            {
                try { Process.Start(new ProcessStartInfo(FluxerCommunityUrl) { UseShellExecute = true }); }
                catch { }
            };
            _toolTip.SetToolTip(_btnFluxer, "Join AMER Community on Fluxer (" + FluxerCommunityUrl + ")");

            _playSettingsHud = new ActiveSettingsHudPanel(_dpi) { Pal = _pal, HostStage = _heroStage };
            _playSettingsHud.NavigateCategory += (sub) => OpenSettingsCategory(sub);

            _heroStage.Controls.AddRange(new Control[]
            {
                _btnKofi, _btnFluxer, _playSettingsHud,
                _lblHeroStatus, _lblPreloadStat, _progPreload,
                _lblDockVram, _dockVramSeg, _dockQuickDiv, _lblDockRr, _dockRrToggle, _dockRrPreset,
                _dockQuickDiv2, _dockQuickDiv3, _lblDockTex, _dockTexDetail,
                _lblDockEngine, _dockEngineSeg, _dockDivider,
                _lblDockProfile, _dockProfileSeg, _dockDivider2,
                _lblDockTuning, _dockTuningSlider,
                _lblDockVisual, _dockVisualSeg,
                _lblDockYellow, _dockYellowSlider,
                _btnMissingFix, _btnPreload, _btnPlayMods, _btnPlay, _btnStop
            });

            Action layoutStage = () =>
            {
                int w = _heroStage.ClientSize.Width;
                int h = _heroStage.ClientSize.Height;
                int dockH = _heroStage.DockHeight;
                int halfH = dockH / 2;
                int dockTop = Math.Max(S(180), h - dockH);

                // Hide legacy disjoint divider panels — continuous vertical grid lines are painted directly on HeroStagePanel
                _dockDivider.Visible = false;
                _dockDivider2.Visible = false;
                _dockQuickDiv.Visible = false;
                _dockQuickDiv2.Visible = false;
                _dockQuickDiv3.Visible = false;

                // True 4-Column Symmetrical Architectural Grid:
                //   Col 1: ENGINE   / VISUAL             (identical width, exact left/right alignment)
                //   Col 2: PROFILE  / VRAM               (identical width, 4-segment aligned 1:1)
                //   Col 3: TUNING   / DLSS RR + TEXTURE  (identical width, exact left/right alignment)
                //   Col 4: [Play+Mods][PLAY] / [CleanDisk][Compile] (identical 2x2 action matrix)
                bool compact = (w < S(1040));
                int pad = compact ? S(18) : S(24);
                int sepHalf = compact ? S(9) : S(12);
                int sepW = sepHalf * 2 + 1;
                int actGap = S(8);
                int actLeftW = compact ? S(120) : S(130);
                int actRightW = compact ? S(128) : S(138);
                int col4W = actLeftW + actGap + actRightW;

                int rawLeftAvail = Math.Max(S(560), w - pad * 2 - col4W - sepW * 3);
                // Keep controls well-proportioned even on ultra-wide / maximized windows
                int maxLeftAvail = S(880);
                int leftAvail = Math.Min(rawLeftAvail, maxLeftAvail);
                int extraWide = Math.Max(0, rawLeftAvail - leftAvail);
                int col1W = (int)Math.Round(leftAvail * 0.286);
                int col2W = (int)Math.Round(leftAvail * 0.382);
                int col3W = leftAvail - col1W - col2W;

                int col1X = pad;
                int div1X = col1X + col1W + sepHalf;
                int col2X = div1X + 1 + sepHalf;
                int div2X = col2X + col2W + sepHalf;
                int col3X = div2X + 1 + sepHalf;
                int col4X = w - pad - col4W;
                int div3X = col4X - sepHalf - 1;
                if (extraWide > 0)
                {
                    // Center divider 3 cleanly between Col 3 and right-docked Col 4
                    div3X = (col3X + col3W + col4X) / 2;
                }

                _heroStage.DockPadX = pad;
                _heroStage.DockDividerXs = new[] { div1X, div2X, div3X };

                int ctlH = S(32);
                // Mirror-symmetric vertical rhythm inside both 66px halves:
                //   Left cols (1-3): 9px top -> 13px label -> 3px gap -> 32px control -> 9px bottom
                //   Action col (4):  15px top -> 36px button -> 15px bottom
                int r1LblY = dockTop + S(9);
                int r1CtlY = dockTop + S(25);
                int r2LblY = dockTop + halfH + S(9);
                int r2CtlY = dockTop + halfH + S(25);
                int btnH = S(36);
                int r1BtnY = dockTop + (halfH - btnH) / 2;
                int r2BtnY = dockTop + halfH + (halfH - btnH) / 2;

                // --- COL 1: ENGINE + YELLOW TINT SLIDER (Row 1) & VISUAL (Row 2) ---
                if (_dockYellowSlider.Visible)
                {
                    int yelW = (col1W < S(210)) ? S(80) : S(98);
                    int engYelGap = (col1W < S(210)) ? S(6) : S(8);
                    int engW = Math.Max(S(96), col1W - yelW - engYelGap);
                    _dockEngineSeg.Size = new Size(engW, ctlH);
                    _lblDockEngine.Location = new Point(col1X, r1LblY);
                    _dockEngineSeg.Location = new Point(col1X, r1CtlY);

                    int yelX = col1X + engW + engYelGap;
                    _lblDockYellow.Location = new Point(yelX, r1LblY);
                    _dockYellowSlider.Size = new Size(yelW, S(26));
                    _dockYellowSlider.Location = new Point(yelX, r1CtlY + (ctlH - _dockYellowSlider.Height) / 2);
                }
                else
                {
                    _dockEngineSeg.Size = new Size(col1W, ctlH);
                    _lblDockEngine.Location = new Point(col1X, r1LblY);
                    _dockEngineSeg.Location = new Point(col1X, r1CtlY);
                }
                _dockVisualSeg.Size = new Size(col1W, ctlH);
                _lblDockVisual.Location = new Point(col1X, r2LblY);
                _dockVisualSeg.Location = new Point(col1X, r2CtlY);

                // --- COL 2: PROFILE (Row 1) & VRAM (Row 2) ---
                _dockProfileSeg.Size = new Size(col2W, ctlH);
                _dockVramSeg.Size = new Size(col2W, ctlH);
                _lblDockProfile.Location = new Point(col2X, r1LblY);
                _dockProfileSeg.Location = new Point(col2X, r1CtlY);
                _lblDockVram.Location = new Point(col2X, r2LblY);
                _dockVramSeg.Location = new Point(col2X, r2CtlY);

                // --- COL 3: TUNING (Row 1) & DLSS RR + TEXTURE (Row 2) ---
                _dockTuningSlider.Size = new Size(col3W, S(36));
                _lblDockTuning.Location = new Point(col3X, r1LblY);
                _dockTuningSlider.Location = new Point(col3X, r1CtlY - S(2));

                int rrPreW = (col3W < S(210)) ? S(44) : S(48);
                int rrTexGap = (col3W < S(210)) ? S(8) : S(10);
                _dockRrPreset.Size = new Size(rrPreW, S(30));
                int rrBlockW = _dockRrToggle.Width + S(5) + rrPreW;
                int texW = Math.Max(S(96), col3W - rrBlockW - rrTexGap);
                _dockTexDetail.Size = new Size(texW, S(30));

                _lblDockRr.Location = new Point(col3X, r2LblY);
                _dockRrToggle.Location = new Point(col3X, r2CtlY + (ctlH - _dockRrToggle.Height) / 2);
                _dockRrPreset.Location = new Point(_dockRrToggle.Right + S(5), r2CtlY + (ctlH - _dockRrPreset.Height) / 2);

                int texX = col3X + rrBlockW + rrTexGap;
                _lblDockTex.Location = new Point(texX, r2LblY);
                _dockTexDetail.Location = new Point(texX, r2CtlY + (ctlH - _dockTexDetail.Height) / 2);

                // --- COL 4: 2x2 Symmetrical Action Matrix ---
                _btnPlayMods.Size = new Size(actLeftW, btnH);
                _btnPlay.Size = new Size(actRightW, btnH);
                _btnStop.Size = new Size(actRightW, btnH);
                _btnPlayMods.Location = new Point(col4X, r1BtnY);
                _btnPlay.Location = new Point(col4X + actLeftW + actGap, r1BtnY);
                _btnStop.Location = _btnPlay.Location;

                if (_btnMissingFix.Visible)
                {
                    _btnMissingFix.Size = new Size(actLeftW, btnH);
                    _btnPreload.Size = new Size(actRightW, btnH);
                    _btnMissingFix.Location = new Point(col4X, r2BtnY);
                    _btnPreload.Location = new Point(col4X + actLeftW + actGap, r2BtnY);
                }
                else
                {
                    _btnPreload.Size = new Size(col4W, btnH);
                    _btnPreload.Location = new Point(col4X, r2BtnY);
                }

                _dockEngineSeg.Invalidate();
                _dockProfileSeg.Invalidate();
                _dockTuningSlider.Invalidate();
                _dockVisualSeg.Invalidate();
                _dockYellowSlider.Invalidate();
                _dockVramSeg.Invalidate();
                _dockRrToggle.Invalidate();
                _dockRrPreset.Invalidate();
                _dockTexDetail.Invalidate();

                // Top-left Ko-fi Support & Fluxer Community buttons aligned with left dock margin
                _btnKofi.Location = new Point(pad, S(14));
                _btnKofi.Invalidate();
                _btnFluxer.Location = new Point(pad, _btnKofi.Bottom + S(8));
                _btnFluxer.Invalidate();

                // Seamless opacity-0 Active Settings HUD aligned with right dock margin (0 clipped rows!)
                int hudW = w >= S(1060) ? S(304) : S(280);
                int hudTop = S(10);
                int hudH = Math.Max(S(140), dockTop - hudTop - S(8));
                _playSettingsHud.Bounds = new Rectangle(w - pad - hudW, hudTop, hudW, hudH);
                _playSettingsHud.Invalidate();

                // Quiet status & shader-progress bar on lower-left key art aligned with left margin
                int barW = Math.Max(S(220), Math.Min(S(520), _playSettingsHud.Left - pad - S(18)));
                _progPreload.Location = new Point(pad, dockTop - S(14));
                _progPreload.Width = barW;
                _lblHeroStatus.Location = new Point(pad, dockTop - S(34));
                _lblPreloadStat.Location = new Point(pad + barW - S(190), dockTop - S(34));
                _lblHeroStatus.Width = _lblPreloadStat.Visible ? Math.Max(S(140), barW - S(198)) : barW;

                _heroStage.Invalidate(new Rectangle(0, dockTop, w, Math.Max(1, h - dockTop)));
            };
            _heroStage.Resize += (s, e) => layoutStage();
            _lblPreloadStat.VisibleChanged += (s, e) => layoutStage();
            _btnMissingFix.VisibleChanged += (s, e) => layoutStage();
            _dockYellowSlider.VisibleChanged += (s, e) => layoutStage();
            _pagePlay.Controls.Add(_heroStage);
        }

        private void OpenSettingsCategory(string sub)
        {
            string target = string.IsNullOrEmpty(sub) ? "gen" : sub;
            if (target == "adv") EnsureAdvancedBuilt();
            if (target == "mods") RefreshModsList();
            LoadIniRows();
            UpdateVramMeter();
            SwitchPage("Settings");
            SwitchSettingsSub(target);
        }

        private static string FriendlyTitleFromKey(string key)
        {
            if (string.IsNullOrEmpty(key)) return "";
            string[] parts = key.Split(new[] { '_' }, StringSplitOptions.RemoveEmptyEntries);
            for (int i = 0; i < parts.Length; i++)
            {
                string p = parts[i];
                if (p.Length == 0) continue;
                string low = p.ToLowerInvariant();
                if (low == "rt" || low == "gi" || low == "rtgi" || low == "bvh" || low == "lod" || low == "hd" || low == "ssr" || low == "ssro" || low == "taa" || low == "vrs" || low == "msaa" || low == "hud" || low == "fov" || low == "hdr" || low == "gpu")
                    parts[i] = p.ToUpperInvariant();
                else
                    parts[i] = char.ToUpperInvariant(p[0]) + (p.Length > 1 ? p.Substring(1) : "");
            }
            return string.Join(" ", parts);
        }

        private string FormatScaleDisplay(string rawScale)
        {
            int idx = FindNearestNumericIndex(ScaleValues, rawScale, 4);
            if (idx >= 0 && idx < ScaleLabels.Length) return ScaleLabels[idx];
            return rawScale ?? "50% Perf";
        }

        private string FormatSharpenDisplay(string raw)
        {
            if (string.IsNullOrEmpty(raw) || raw.Equals("off", StringComparison.OrdinalIgnoreCase) || raw == "0") return "Off";
            for (int i = 0; i < SharpenValues.Length && i < SharpenLabels.Length; i++)
                if (string.Equals(SharpenValues[i], raw, StringComparison.OrdinalIgnoreCase)) return SharpenLabels[i];
            return raw;
        }

        private static string NormalizeTextureDetailValue(string raw)
        {
            if (string.IsNullOrWhiteSpace(raw)) return "default";
            string s = raw.Trim().ToLowerInvariant();
            if (s == "full") return "full";
            if (s == "1 level down" || s == "1") return "1 level down";
            if (s == "2 levels down" || s == "2") return "2 levels down";
            return "default";
        }

        private static string FormatTextureDetailDisplay(string raw)
        {
            string norm = NormalizeTextureDetailValue(raw);
            for (int i = 0; i < TextureDetailValues.Length && i < TextureDetailLabels.Length; i++)
                if (string.Equals(TextureDetailValues[i], norm, StringComparison.OrdinalIgnoreCase)) return TextureDetailLabels[i];
            return "Default";
        }

        private void SyncDockTextureDetail(string rawVal)
        {
            if (_dockTexDetail == null) return;
            string norm = NormalizeTextureDetailValue(rawVal);
            bool prev = _loadingUi;
            _loadingUi = true;
            try { _dockTexDetail.SelectedValue = norm; }
            finally { _loadingUi = prev; }
        }

        private void ApplyDockTextureDetail(string rawVal)
        {
            string norm = NormalizeTextureDetailValue(rawVal);
            GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), "texture_detail", norm);
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                if (_dockTexDetail != null) _dockTexDetail.SelectedValue = norm;
                foreach (SettingRowPanel row in _iniRows)
                {
                    if (row.SettingKey.Equals("texture_detail", StringComparison.OrdinalIgnoreCase))
                    {
                        row.SetValue(norm);
                        break;
                    }
                }
            }
            finally { _loadingUi = prev; }
            RefreshPresetButtons();
            UpdateVramMeter();
            RefreshPlaySettingsSummary();
        }

        private void SyncDockVisualFilter(string rawVal)
        {
            if (_dockVisualSeg == null) return;
            string norm = NormalizeFilterName(rawVal);
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                if (norm == "Off" || norm == "Natural" || norm == "Next-Gen")
                {
                    _dockVisualSeg.SelectedValue = norm;
                    _toolTip.SetToolTip(_dockVisualSeg, "Visual look: Original (vanilla game), Natural (True PC 2.2 de-wash), or Next-Gen (default: deep blacks + vivid clarity, ~0 FPS cost). Full controls in Settings -> Graphics.");
                }
                else
                {
                    _dockVisualSeg.ClearSelection();
                    _toolTip.SetToolTip(_dockVisualSeg, "Active color filter: " + norm + " (configured in Settings -> Graphics). Click Original, Natural, or Next-Gen to switch.");
                }
            }
            finally { _loadingUi = prev; }
        }

        private void ApplyDockVisualFilter(string rawVal)
        {
            string norm = NormalizeFilterName(rawVal);
            string iniVal = norm;
            GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), "color_filter", iniVal);
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                if (_dockVisualSeg != null) _dockVisualSeg.SelectedValue = norm;
                foreach (SettingRowPanel row in _iniRows)
                {
                    if (row.SettingKey.Equals("color_filter", StringComparison.OrdinalIgnoreCase))
                    {
                        row.SetValue(iniVal);
                        break;
                    }
                }
            }
            finally { _loadingUi = prev; }
            RefreshPlaySettingsSummary();
        }

        private static int YellowFilterStepFromIni(string rawVal)
        {
            if (string.IsNullOrWhiteSpace(rawVal) || rawVal.Trim().Equals("default", StringComparison.OrdinalIgnoreCase))
                return DefaultYellowFilterStep;
            string t = rawVal.Trim();
            double pct;
            if (t.EndsWith("%"))
            {
                if (!double.TryParse(t.Substring(0, t.Length - 1).Trim(), NumberStyles.Float, CultureInfo.InvariantCulture, out pct))
                    return DefaultYellowFilterStep;
            }
            else
            {
                double v;
                if (!double.TryParse(t, NumberStyles.Float, CultureInfo.InvariantCulture, out v))
                    return DefaultYellowFilterStep;
                pct = (v <= 1.0 && v >= 0.0) ? (v * 100.0) : v;
            }
            int step = (int)Math.Round(Math.Max(0.0, Math.Min(100.0, pct)) / 5.0);
            return Math.Max(0, Math.Min(20, step));
        }

        private static string NormalizeYellowFilterValue(string rawVal)
        {
            return YellowFilterSteps[YellowFilterStepFromIni(rawVal)];
        }

        private void SyncDockYellowFilter(string rawVal)
        {
            int step = YellowFilterStepFromIni(rawVal);
            string disp = YellowFilterSteps[step];
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                if (_dockYellowSlider != null) _dockYellowSlider.SetValueSilent(step);
                if (_lblDockYellow != null) _lblDockYellow.Text = "YELLOW \u00B7 " + disp;
            }
            finally { _loadingUi = prev; }
        }

        private void ApplyDockYellowFilter(string rawVal)
        {
            int step = YellowFilterStepFromIni(rawVal);
            string norm = YellowFilterSteps[step];
            string iniVal = (step == DefaultYellowFilterStep) ? "default" : norm;
            GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), "yellow_filter", iniVal);
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                if (_dockYellowSlider != null) _dockYellowSlider.SetValueSilent(step);
                if (_lblDockYellow != null) _lblDockYellow.Text = "YELLOW \u00B7 " + norm;
                foreach (SettingRowPanel row in _iniRows)
                {
                    if (row.SettingKey.Equals("yellow_filter", StringComparison.OrdinalIgnoreCase))
                    {
                        row.SetValue(iniVal);
                        break;
                    }
                }
            }
            finally { _loadingUi = prev; }
            RefreshPlaySettingsSummary();
        }

        private void RefreshPlaySettingsSummary(Dictionary<string, string> iniMapOpt = null)
        {
            if (_playSettingsHud == null || _cfg == null) return;
            bool isNative = IsEffectiveNativePc();
            Dictionary<string, string> ini = iniMapOpt ?? GameSettingsIni.Load(GameSettingsIni.GetPath(_larpRoot));
            var items = new List<PlaySettingHudItem>();

            // 1. Display & Performance
            items.Add(PlaySettingHudItem.Section("DISPLAY & PERFORMANCE", "gen"));
            string engineVal = isNative
                ? "Native PC"
                : (EffectiveGpuMode() == "Standard" ? "Classic · RT On" : ("Classic · " + EffectiveGpuMode()));
            items.Add(PlaySettingHudItem.Row("Engine", engineVal, "gen", 1));
            items.Add(PlaySettingHudItem.Row("Profile", DetectGraphicsProfileName(ini), "gen", 0));

            int tuneIdx = DetectTuningStopIndex();
            string tuneLabel = tuneIdx == 2 ? "Boost" : (tuneIdx == 1 ? "Tuned" : "Stock");
            items.Add(PlaySettingHudItem.Row("Tuning", tuneLabel, "gen", tuneIdx == 0 ? 2 : 1));

            string resVal = (string.IsNullOrEmpty(_cfg.Resolution) || _cfg.Resolution.Equals("Auto", StringComparison.OrdinalIgnoreCase))
                ? string.Format("{0}x{1}", _nativeRes.Width, _nativeRes.Height) : _cfg.Resolution;
            string dispMode = isNative && string.Equals(_cfg.DisplayMode, "fullscreen", StringComparison.OrdinalIgnoreCase)
                ? "borderless" : _cfg.DisplayMode;
            items.Add(PlaySettingHudItem.Row("Resolution", resVal + " · " + UiFont.FormatLabel(dispMode), "gen", 0));
            items.Add(PlaySettingHudItem.Row("FPS Cap", (_cfg.FpsCap ?? "60") + " FPS", "gen", 0));

            string vsyncHdr = (_cfg.NoTearing ? "VSync On" : "VSync Off") + " · " + (_cfg.HdrOutput ? "HDR On" : "HDR Off");
            if (_cfg.Force60Hz) vsyncHdr += " · 60 Hz";
            items.Add(PlaySettingHudItem.Row("Output Flags", vsyncHdr, "up", (_cfg.NoTearing || _cfg.HdrOutput || _cfg.Force60Hz) ? 0 : 2));

            // 2. Upscaling & Frame Gen
            items.Add(PlaySettingHudItem.Section("UPSCALING & FRAME GEN", "up"));
            string upRaw = isNative ? EffectiveNativeUpscaler() : _cfg.Upscaler;
            string upVal = UiFont.FormatLabel(upRaw);
            if (string.Equals(upRaw, "dlss", StringComparison.OrdinalIgnoreCase) && !string.IsNullOrEmpty(_cfg.DlssPreset))
                upVal += " (Preset " + _cfg.DlssPreset + ")";
            items.Add(PlaySettingHudItem.Row("Upscaler", upVal, "up", string.Equals(upRaw, "off", StringComparison.OrdinalIgnoreCase) ? 2 : 0));
            items.Add(PlaySettingHudItem.Row("Render Scale", FormatScaleDisplay(_cfg.UpscalerScale), "up", 0));

            string fgBackend = isNative ? EffectiveNativeFgBackend() : EffectiveFgBackend();
            bool fgActive = !string.Equals(_cfg.FrameGen, "off", StringComparison.OrdinalIgnoreCase);
            string fgVal = fgActive ? (_cfg.FrameGen.ToUpperInvariant() + " · " + UiFont.FormatLabel(fgBackend)) : "Off";
            items.Add(PlaySettingHudItem.Row("Frame Gen", fgVal, "up", fgActive ? 3 : 2));

            bool rrOn = _cfg.DlssRr && IsRtxHardwareCapable() && HasDlssRrDll() && IsEffectiveRtOn();
            items.Add(PlaySettingHudItem.Row("Ray Reconst.", rrOn ? ("On (Preset " + (_cfg.DlssRrPreset ?? "F") + ")") : "Off", "up", rrOn ? 1 : 2));

            if (!isNative)
            {
                string shp = FormatSharpenDisplay(_cfg.Sharpening);
                items.Add(PlaySettingHudItem.Row("Sharpening", shp, "up", shp == "Off" ? 2 : 0));
            }

            string reflexVal = _gpu.IsNvidia ? UiFont.FormatLabel(_cfg.Reflex) : "N/A";
            items.Add(PlaySettingHudItem.Row("NVIDIA Reflex", reflexVal, "up", (reflexVal == "Off" || reflexVal == "N/A") ? 2 : 0));
            if (!isNative)
            {
                items.Add(PlaySettingHudItem.Row("Ray Tracing", IsEffectiveRtOn() ? "On" : "Off", "up", IsEffectiveRtOn() ? 0 : 2));
                if (!string.Equals(_cfg.GpuMode, "Auto", StringComparison.OrdinalIgnoreCase))
                    items.Add(PlaySettingHudItem.Row("GPU Mode", _cfg.GpuMode, "up", 1));
            }

            // 3. Graphics & Memory
            items.Add(PlaySettingHudItem.Section("GRAPHICS & MEMORY", "gfx"));
            string vramEff = EffectiveVramMode();
            string vramDisp = string.Equals(_cfg.VramMode, "Auto", StringComparison.OrdinalIgnoreCase) && vramEff != "Off"
                ? (vramEff + " (Auto)") : vramEff;
            items.Add(PlaySettingHudItem.Row("VRAM Mode", vramDisp, "gfx", vramEff == "Off" ? 2 : 0));

            string texIniRaw;
            ini.TryGetValue("texture_detail", out texIniRaw);
            string texNorm = NormalizeTextureDetailValue(texIniRaw);
            int texTone = texNorm == "default" ? 2 : (texNorm == "full" ? 0 : 1);
            items.Add(PlaySettingHudItem.Row("Texture Detail", FormatTextureDetailDisplay(texNorm), "gfx", texTone));

            string visIniRaw;
            ini.TryGetValue("color_filter", out visIniRaw);
            string visNorm = NormalizeFilterName(visIniRaw);
            string visDisp = visNorm == "Off" ? "Original" : visNorm;
            int visTone = visNorm == "Off" ? 2 : (visNorm == "Next-Gen" ? 1 : 3);
            items.Add(PlaySettingHudItem.Row("Visual", visDisp, "gfx", visTone));

            if (isNative)
            {
                string yelIniRaw;
                ini.TryGetValue("yellow_filter", out yelIniRaw);
                string yelNorm = NormalizeYellowFilterValue(yelIniRaw);
                int yelTone = yelNorm == "100%" ? 2 : (yelNorm == "0%" ? 3 : 1);
                items.Add(PlaySettingHudItem.Row("Yellow Tint", yelNorm, "gfx", yelTone));
            }

            string afVal = (_cfg.ForceAf == "0" || string.IsNullOrEmpty(_cfg.ForceAf)) ? "Off"
                : (string.Equals(_cfg.ForceAf, "16_all", StringComparison.OrdinalIgnoreCase) ? "16x All" : (_cfg.ForceAf + "x"));
            items.Add(PlaySettingHudItem.Row("Anisotropic", afVal, "gfx", afVal == "Off" ? 2 : 0));
            string sbVal = string.Equals(_cfg.StreamBudget, "Auto", StringComparison.OrdinalIgnoreCase) ? "Auto" : (_cfg.StreamBudget + " MB");
            items.Add(PlaySettingHudItem.Row("Stream Budget", sbVal, "adv", sbVal == "Auto" ? 2 : 1));
            if (isNative)
                items.Add(PlaySettingHudItem.Row("Shader Swap", _cfg.NativeShaderSwap ? "On" : "Off", "adv", _cfg.NativeShaderSwap ? 3 : 2));
            else if (_cfg.StrictTiledAlias)
                items.Add(PlaySettingHudItem.Row("Water Edge Fix", "On", "adv", 1));

            // Dynamic non-default settings from settings.ini (Graphics & Advanced)
            HashSet<string> skipIniKeys = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
            {
                "resolution", "output_size", "display_mode", "live_vsync", "hdr", "frame_rate",
                "upscaler", "upscaler_mode", "upscaler_sharpening", "upscaler_sharpener",
                "frame_generation", "frame_generator", "reflex", "ray_reconstruction", "rr_preset",
                "texture_detail", "color_filter", "yellow_filter"
            };
            HashSet<string> shownIniKeys = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            int customGfxCount = 0;

            Action<SettingDef[], string> appendIniDefs = (defs, targetSub) =>
            {
                foreach (SettingDef def in defs)
                {
                    if (skipIniKeys.Contains(def.Key)) continue;
                    if (string.Equals(def.EngineScope, "classic", StringComparison.OrdinalIgnoreCase) && isNative) continue;
                    if (string.Equals(def.EngineScope, "native", StringComparison.OrdinalIgnoreCase) && !isNative) continue;
                    string rawV;
                    if (!ini.TryGetValue(def.Key, out rawV) || string.IsNullOrWhiteSpace(rawV)) continue;
                    if (rawV.Equals("default", StringComparison.OrdinalIgnoreCase)) continue;
                    shownIniKeys.Add(def.Key);
                    string disp = def.Key.Equals("color_filter", StringComparison.OrdinalIgnoreCase)
                        ? NormalizeFilterName(rawV) : UiFont.FormatLabel(rawV);
                    items.Add(PlaySettingHudItem.Row(def.Label, disp, targetSub, 1));
                    customGfxCount++;
                }
            };
            appendIniDefs(SettingsCatalog.MainGraphicsDefs, "gfx");
            appendIniDefs(SettingsCatalog.AdvancedGraphicsDefs, "adv");

            foreach (var kv in ini)
            {
                if (skipIniKeys.Contains(kv.Key) || shownIniKeys.Contains(kv.Key)) continue;
                if (string.IsNullOrWhiteSpace(kv.Value) || kv.Value.Equals("default", StringComparison.OrdinalIgnoreCase)) continue;
                items.Add(PlaySettingHudItem.Row(FriendlyTitleFromKey(kv.Key), UiFont.FormatLabel(kv.Value), "adv", 1));
                customGfxCount++;
            }
            if (customGfxCount == 0)
                items.Add(PlaySettingHudItem.Row("Graphics Overrides", "Profile Default", "gfx", 2));

            // 4. Gameplay, Mods & Controls
            items.Add(PlaySettingHudItem.Section("GAMEPLAY, MODS & CONTROLS", "mods"));
            items.Add(PlaySettingHudItem.Row("Skip Intro", _cfg.SkipIntro ? "On" : "Off", "gen", _cfg.SkipIntro ? 0 : 2));
            items.Add(PlaySettingHudItem.Row("After Launch", UiFont.FormatLabel(_cfg.AfterLaunch), "gen", 2));

            string dlcVal = (_cfg.UltimateEdition && _cfg.ViceCityPack) ? "Ultimate + Vice City"
                : (_cfg.UltimateEdition ? "Ultimate Edition"
                : (_cfg.ViceCityPack ? "Vice City Pack" : "Standard"));
            items.Add(PlaySettingHudItem.Row("DLC Unlocks", dlcVal, "gen", (_cfg.UltimateEdition || _cfg.ViceCityPack) ? 1 : 2));

            List<ModEntry> mods = ModManager.ScanMods(Path.Combine(_larpRoot, "mods"));
            List<ModEntry> activeMods = mods.Where(m => m.IsEnabled).ToList();
            string modStatus = mods.Count == 0
                ? "None"
                : (_cfg.ModsEnabled
                    ? string.Format("On · {0} active", activeMods.Count)
                    : string.Format("Off · {0} in folder", mods.Count));
            items.Add(PlaySettingHudItem.Row("Load Mods on Play", modStatus, "mods", (_cfg.ModsEnabled && activeMods.Count > 0) ? 3 : 2));
            if (activeMods.Count > 0)
            {
                string modNames = string.Join(", ", activeMods.Take(3).Select(m => Path.GetFileNameWithoutExtension(m.DisplayName)).ToArray());
                if (activeMods.Count > 3) modNames += " +" + (activeMods.Count - 3);
                items.Add(PlaySettingHudItem.Row("Active Mods", modNames, "mods", _cfg.ModsEnabled ? 0 : 2));
            }
            if (!isNative && _cfg.Trainer)
                items.Add(PlaySettingHudItem.Row("In-Game Trainer", "On", "mods", 1));

            items.Add(PlaySettingHudItem.Row("Button Prompts", UiFont.FormatLabel(_cfg.Prompts), "ctrl", 0));
            if (!isNative && _cfg.DualSense)
                items.Add(PlaySettingHudItem.Row("DualSense", "On", "ctrl", 1));

            // Controls & Custom Keybinds summary
            try
            {
                string bindPath = KeybindManager.GetBindingsPath(_larpRoot, isNative);
                if (File.Exists(bindPath))
                {
                    Dictionary<string, string> bindIni = KeybindManager.ReadIni(bindPath);
                    if (!KeybindManager.IsKeyboardMouseEnabled(bindIni, isNative))
                    {
                        items.Add(PlaySettingHudItem.Row("Keyboard & Mouse", "Off", "ctrl", 1));
                    }
                    else
                    {
                    string sensRaw;
                    string sensDisp = "Default";
                    if (isNative)
                    {
                        if (bindIni.TryGetValue("AimSensitivity", out sensRaw))
                            sensDisp = NativeSensLabels[FindNearestNumericIndex(NativeSensValues, sensRaw, 4)];
                    }
                    else
                    {
                        if (bindIni.TryGetValue("sensitivity", out sensRaw))
                            sensDisp = ClassicSensLabels[FindNearestNumericIndex(ClassicSensValues, sensRaw, 4)];
                    }
                    string invRaw;
                    bool invY = bindIni.TryGetValue(isNative ? "InvertY" : "invert_y", out invRaw)
                        && (invRaw == "1" || invRaw.Equals("true", StringComparison.OrdinalIgnoreCase));
                    if (invY) sensDisp += " · Invert Y";
                    items.Add(PlaySettingHudItem.Row("Mouse Sens.", sensDisp, "ctrl", invY ? 1 : 0));

                    var customBinds = new List<KeyValuePair<string, string>>();
                    foreach (KeybindDef def in KeybindManager.All)
                    {
                        string k = isNative ? def.NativeKey : def.ClassicKey;
                        string d = isNative ? def.NativeDefault : def.ClassicDefault;
                        if (string.IsNullOrEmpty(k)) continue;
                        string cur;
                        if (!bindIni.TryGetValue(k, out cur) || string.IsNullOrWhiteSpace(cur)) continue;
                        if (!string.Equals(cur.Trim(), (d ?? "none").Trim(), StringComparison.OrdinalIgnoreCase))
                            customBinds.Add(new KeyValuePair<string, string>(def.Label, cur.Trim()));
                    }
                    if (customBinds.Count == 0)
                    {
                        items.Add(PlaySettingHudItem.Row("Keybinds", "GTA V / RDR2 Default", "ctrl", 2));
                    }
                    else
                    {
                        items.Add(PlaySettingHudItem.Row("Custom Keybinds", customBinds.Count + " modified", "ctrl", 1));
                        int showLim = Math.Min(6, customBinds.Count);
                        for (int i = 0; i < showLim; i++)
                            items.Add(PlaySettingHudItem.Row("  " + customBinds[i].Key, UiFont.FormatLabel(customBinds[i].Value), "ctrl", 1));
                    }
                    }
                }
            }
            catch { }

            _playSettingsHud.Pal = _pal;
            _playSettingsHud.SetItems(items);
        }

        // ====================================================================
        // Page 2: PC SETUP (Dedicated System Readiness, Runtimes & Maintenance)
        // ====================================================================
        private void BuildSetupPage()
        {
            _pageSetup = new Panel { Dock = DockStyle.Fill, Visible = false, Padding = new Padding(S(20), S(14), S(20), S(14)) };

            CardPanel topCard = MakeCard(true, S(82));
            topCard.Dock = DockStyle.Top;
            Label lblTitle = new Label { Text = "PC Setup & Readiness", UseMnemonic = false, Location = P(20, 14), AutoSize = true, Font = UiFont.Display(13.0f, true) };
            _titleLabels.Add(lblTitle);
            _lblSetupSummary = new Label { Text = "Checking system configuration...", Location = P(20, 42), Size = Z(520, 22), AutoEllipsis = true, Font = UiFont.Text(8.7f) };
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
            _lblGameDirVal = new Label { Text = _gameDir, Location = P(0, 6), Size = Z(194, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblGameDirVal);
            AccentButton bBrowse = new AccentButton("Browse...") { Location = P(202, 0), Size = Z(88, 30) };
            bBrowse.Click += (s, e) => BrowseGameFolder();
            folderBox.Controls.AddRange(new Control[] { _lblGameDirVal, bBrowse });

            Panel rtBox = new Panel { Size = Z(548, 30), BackColor = Color.Transparent };
            _lblUpscalerRuntimeState = new Label { Text = "", Location = P(0, 6), Size = Z(222, 18), TextAlign = ContentAlignment.MiddleRight, AutoEllipsis = true, Font = UiFont.Text(8.1f) };
            _mutedLabels.Add(_lblUpscalerRuntimeState);
            _btnDlDlss = new AccentButton("Download DLSS") { Location = P(228, 0), Size = Z(104, 30) };
            _btnDlFsr = new AccentButton("Download FSR") { Location = P(338, 0), Size = Z(98, 30) };
            _btnDlXess = new AccentButton("Download XeSS") { Location = P(442, 0), Size = Z(106, 30) };
            _btnDlDlss.Click += (s, e) => PromptAndDownloadDlss();
            _btnDlFsr.Click += (s, e) => StartRuntimeDownload(false, false, true, false);
            _btnDlXess.Click += (s, e) => StartRuntimeDownload(false, false, false, true);
            rtBox.Controls.AddRange(new Control[] { _lblUpscalerRuntimeState, _btnDlDlss, _btnDlFsr, _btnDlXess });

            Panel mfgBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblMfgVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblMfgVal);
            _btnDlMfg = new AccentButton("Download MFG") { Location = P(142, 0), Size = Z(148, 30) };
            _btnDlMfg.Click += (s, e) => StartRuntimeDownload(!HasDlssCore(), !HasDlssFg() || !HasStreamline(), false, false, true);
            mfgBox.Controls.AddRange(new Control[] { _lblMfgVal, _btnDlMfg });

            Panel gpuBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblGpuPrefVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblGpuPrefVal);
            AccentButton bGpuPref = new AccentButton("Set High-Perf GPU") { Location = P(142, 0), Size = Z(148, 30) };
            bGpuPref.Click += (s, e) => ApplyWindowsHighPerfGpuPref();
            gpuBox.Controls.AddRange(new Control[] { _lblGpuPrefVal, bGpuPref });

            Panel nvHeapBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblNvHeapVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblNvHeapVal);
            _btnNvHeap = new AccentButton("Set Shader Heap") { Location = P(142, 0), Size = Z(148, 30) };
            _btnNvHeap.Click += (s, e) => ApplyNvShaderHeap();
            nvHeapBox.Controls.AddRange(new Control[] { _lblNvHeapVal, _btnNvHeap });

            Panel nvDrvBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblNvDriverVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(172, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblNvDriverVal);
            _btnNvDriverInfo = new AccentButton("Driver Info") { Location = P(180, 0), Size = Z(110, 30) };
            _btnNvDriverInfo.Click += (s, e) => ShowNvDriverInfoDialog();
            nvDrvBox.Controls.AddRange(new Control[] { _lblNvDriverVal, _btnNvDriverInfo });

            Panel pagefileBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblPagefileVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblPagefileVal);
            _btnPagefile = new AccentButton("Fix Pagefile") { Location = P(142, 0), Size = Z(148, 30) };
            _btnPagefile.Click += (s, e) => ApplyPagefileFix();
            pagefileBox.Controls.AddRange(new Control[] { _lblPagefileVal, _btnPagefile });

            Panel diskBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblDiskVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(194, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblDiskVal);
            AccentButton bOpenRoot = new AccentButton("Open Folder") { Location = P(202, 0), Size = Z(88, 30) };
            bOpenRoot.Click += (s, e) => { try { Process.Start("explorer.exe", _larpRoot); } catch { } };
            diskBox.Controls.AddRange(new Control[] { _lblDiskVal, bOpenRoot });

            Panel savesBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblSavesVal = new Label { Text = "", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblSavesVal);
            AccentButton bImportSaves = new AccentButton("Import Saves...") { Location = P(142, 0), Size = Z(148, 30) };
            bImportSaves.Click += (s, e) => ImportSavesFromFolder();
            savesBox.Controls.AddRange(new Control[] { _lblSavesVal, bImportSaves });

            Panel cacheBox = new Panel { Size = Z(408, 30), BackColor = Color.Transparent };
            _lblCacheVal = new Label { Text = "", Location = P(0, 6), Size = Z(120, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblCacheVal);
            AccentButton bCompileSetup = new AccentButton("Compile Shaders") { Location = P(128, 0), Size = Z(128, 30) };
            bCompileSetup.Click += (s, e) => { SwitchPage("Play"); LaunchGame(true, false); };
            AccentButton bClearCache = new AccentButton("Clear Cache") { Location = P(264, 0), Size = Z(144, 30) };
            bClearCache.Click += (s, e) => { ClearCompiledShaderCache(); RefreshReadiness(); };
            cacheBox.Controls.AddRange(new Control[] { _lblCacheVal, bCompileSetup, bClearCache });

            Panel updateBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblAdvUpdateVal = new Label { Text = _pendingUpdate != null ? ("New: " + _pendingUpdate.TagName) : ("v" + AppVersion), Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblAdvUpdateVal);
            _btnAdvCheckUpdate = new AccentButton(_pendingUpdate != null ? "Update Now" : "Check Update") { Location = P(142, 0), Size = Z(148, 30) };
            _btnAdvCheckUpdate.Click += (s, e) => OnCheckUpdateClicked();
            updateBox.Controls.AddRange(new Control[] { _lblAdvUpdateVal, _btnAdvCheckUpdate });

            Panel nativeBox = new Panel { Size = Z(290, 30), BackColor = Color.Transparent };
            _lblNativeSetupVal = new Label { Text = "Checking...", Location = P(0, 6), Size = Z(134, 20), AutoEllipsis = true, TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Text(8.2f) };
            _mutedLabels.Add(_lblNativeSetupVal);
            _btnNativeSetup = new AccentButton("Setup Native PC") { Location = P(142, 0), Size = Z(148, 30) };
            _btnNativeSetup.Click += (s, e) => StartNativePcSetup();
            nativeBox.Controls.AddRange(new Control[] { _lblNativeSetupVal, _btnNativeSetup });

            AddRow(flp, "Game Folder", "Location of your GTA VI installation.", folderBox);
            if (HasNativeRuntimeTools(_larpRoot) || HasNativeEngine(_larpRoot))
                AddRow(flp, "Native PC Engine", "One-time local build of AmerHustler.exe & render.pack from your game files.", nativeBox);
            AddRow(flp, "Upscaler Files", "DLSS, FSR, and XeSS support libraries.", rtBox);
            if (_gpu.IsNvidia && NeedsExternalMfg()) AddRow(flp, "Multi-Frame Gen Unlocker", "Required for 3x–6x DLSS Frame Gen on RTX 20/30 cards.", mfgBox);
            AddRow(flp, "High-Performance GPU", "Ensure Windows runs the game on your dedicated graphics card.", gpuBox);
            if (_gpu.IsNvidia) AddRow(flp, "Shader Cache Limit", "Raise NVIDIA shader memory limit across Classic & Native PC to prevent crashes.", nvHeapBox);
            if (_gpu.IsNvidia) AddRow(flp, "NVIDIA Driver", "Recommended: 616.92 or 617.42 (621.x is unstable and may affect performance or cause bugs).", nvDrvBox);
            AddRow(flp, "Virtual Memory", "Keep enough Windows virtual memory for large city loads.", pagefileBox);
            AddRow(flp, "Free Disk Space", "Recommended free space for shader and streaming cache.", diskBox);
            AddRow(flp, "Import Saves", "Copy save files from another folder (backs up existing saves).", savesBox);
            AddRow(flp, "Shader Cache", "Rebuild or clear compiled shaders (keeps saves and settings).", cacheBox);
            AddRow(flp, "Updates", "Check for new AMER versions (keeps saves and settings).", updateBox);

            _pageSetup.Controls.Add(listCard);
            _pageSetup.Controls.Add(MakeSpacer(S(14)));
            _pageSetup.Controls.Add(topCard);
        }

        // ====================================================================
        // Page 3: SETTINGS (Clean Full-Width Layout + Top Sub-Tabs + 1-Click Controls)
        // ====================================================================
        private void UpdateInspector(string title, string desc, string impact)
        {
            // Descriptions are now rendered directly inline on full-width setting rows.
        }

        public static double EstimateVramUsageGb(
            bool isNativePc, bool isRtOn, int width, int height, double scale,
            string consoleProfile, string frameGen, string fgBackend,
            bool dlssRrActive, bool strictTiledAlias,
            string vramTier, int tuneIdx,
            string textureDetail, string directionalShadow, string crowdDensity,
            string bvhQuality, string lodScale)
        {
            double est = isNativePc ? 4.20 : (isRtOn ? 4.25 : 4.05);

            double mpix = Math.Max(0.25, (Math.Max(640, width) * (double)Math.Max(360, height)) / 2073600.0);
            double clampedScale = Math.Max(0.33, Math.Min(1.0, scale));
            est += Math.Max(0.15, mpix * clampedScale * 0.70);

            if (!string.IsNullOrEmpty(consoleProfile) && !consoleProfile.Equals("series-s", StringComparison.OrdinalIgnoreCase))
                est += 0.45;
            if (dlssRrActive)
                est += 0.35;

            if (!string.IsNullOrEmpty(frameGen) && !frameGen.Equals("off", StringComparison.OrdinalIgnoreCase))
            {
                string fb = (fgBackend ?? "").Trim().ToLowerInvariant();
                if (fb == "mvfg") est += 0.05;
                else if (fb == "fsr") est += 0.25;
                else if (fb == "xess") est += 0.35;
                else est += 0.45;
            }
            if (!isNativePc && strictTiledAlias)
                est += 0.25;

            if (!string.IsNullOrEmpty(textureDetail))
            {
                if (textureDetail.IndexOf("2", StringComparison.Ordinal) >= 0) est -= 0.45;
                else if (textureDetail.IndexOf("1", StringComparison.Ordinal) >= 0) est -= 0.22;
            }

            bool hasLowBvhOrLod = (!string.IsNullOrEmpty(bvhQuality) && bvhQuality.Equals("low", StringComparison.OrdinalIgnoreCase));
            if (!hasLowBvhOrLod && !string.IsNullOrEmpty(lodScale))
            {
                double lodParsed;
                if (double.TryParse(lodScale, NumberStyles.Float, CultureInfo.InvariantCulture, out lodParsed) && lodParsed <= 0.6)
                    hasLowBvhOrLod = true;
            }

            if (isNativePc)
            {
                if (tuneIdx >= 2 || (tuneIdx >= 1 && string.Equals(vramTier, "4 GB", StringComparison.OrdinalIgnoreCase)))
                    est -= 0.12; // 300m BVH clamp (~100-150 MiB)
                if (hasLowBvhOrLod)
                    est -= 0.10;
            }
            else
            {
                if (tuneIdx > 0 && string.Equals(vramTier, "4 GB", StringComparison.OrdinalIgnoreCase)) est -= 0.35;
                else if (tuneIdx > 0 && string.Equals(vramTier, "6 GB", StringComparison.OrdinalIgnoreCase)) est -= 0.25;
                if (hasLowBvhOrLod)
                    est -= 0.10;
            }
            if (tuneIdx >= 2)
                est -= 0.10; // Dynamic Scene Guard

            if (!string.IsNullOrEmpty(directionalShadow))
            {
                if (directionalShadow.Equals("ultra", StringComparison.OrdinalIgnoreCase)) est += 0.40;
                else if (directionalShadow.Equals("high", StringComparison.OrdinalIgnoreCase)) est += 0.20;
            }
            if (!string.IsNullOrEmpty(crowdDensity))
            {
                if (crowdDensity.StartsWith("150", StringComparison.Ordinal)) est += 0.28;
                else if (crowdDensity.StartsWith("125", StringComparison.Ordinal)) est += 0.16;
            }

            return Math.Round(Math.Max(2.2, est), 2);
        }

        private void UpdateVramMeter()
        {
            double budgetGb = _gpu != null ? _gpu.WddmBudgetGB : 5.03;
            int rw = _nativeRes.Width, rh = _nativeRes.Height;
            if (!string.IsNullOrEmpty(_cfg.Resolution) && !_cfg.Resolution.Equals("Auto", StringComparison.OrdinalIgnoreCase))
            {
                string[] parts = _cfg.Resolution.ToLowerInvariant().Split('x');
                int pw, ph;
                if (parts.Length == 2 && int.TryParse(parts[0], out pw) && int.TryParse(parts[1], out ph)) { rw = pw; rh = ph; }
            }
            double scale = 0.58;
            double parsedScale;
            if (double.TryParse(_cfg.UpscalerScale, NumberStyles.Float, CultureInfo.InvariantCulture, out parsedScale))
                scale = Math.Max(0.33, Math.Min(1.0, parsedScale));

            bool isNative = IsEffectiveNativePc();
            bool isRtOn = isNative || IsEffectiveRtOn();
            string fgBack = isNative ? EffectiveNativeFgBackend() : EffectiveFgBackend();
            bool rrActive = _cfg.DlssRr && IsRtxHardwareCapable() && HasDlssRrDll();
            string vramTier = EffectiveVramMode();
            int tuneIdx = DetectTuningStopIndex();

            Dictionary<string, string> ini = GameSettingsIni.Load(GameSettingsIni.GetPath(_larpRoot));
            string tex = ""; ini.TryGetValue("texture_detail", out tex);
            string ds = ""; ini.TryGetValue("directional_shadow_quality", out ds);
            string crowdVal = ""; ini.TryGetValue("crowd_density", out crowdVal);
            string bvhVal = ""; ini.TryGetValue("bvh_quality", out bvhVal);
            string lodVal = "";
            if (!ini.TryGetValue("lod_scale", out lodVal)) ini.TryGetValue("object_detail_distance", out lodVal);

            double est = EstimateVramUsageGb(
                isNative, isRtOn, rw, rh, scale,
                _cfg.Console, _cfg.FrameGen, fgBack,
                rrActive, _cfg.StrictTiledAlias,
                vramTier, tuneIdx,
                tex, ds, crowdVal, bvhVal, lodVal);

            _estimatedVramGb = est;
            _wddmBudgetGb = Math.Max(2.0, budgetGb);

            if (_vramMeter == null) return;
            bool isOver = _estimatedVramGb > _wddmBudgetGb + 0.05;
            double ratio = _estimatedVramGb / _wddmBudgetGb;
            _vramMeter.GpuLabel = (_gpu != null ? _gpu.Name.Replace("NVIDIA GeForce ", "") : "GPU");
            _vramMeter.UsedGb = _estimatedVramGb;
            _vramMeter.TotalGb = _wddmBudgetGb;
            _vramMeter.TierTag = isOver ? "Over VRAM" : (ratio > 0.92 ? "Tight" : "OK");
            if (_toolTip != null)
            {
                _toolTip.SetToolTip(_vramMeter, string.Format(CultureInfo.InvariantCulture,
                    "Estimated VRAM: ~{0:F2} GB vs Windows WDDM budget {1:F2} GB ({2}).\nActual usage varies by ±0.3 GB depending on city density and background apps.",
                    _estimatedVramGb, _wddmBudgetGb, _vramMeter.TierTag));
            }
            _vramMeter.Invalidate();
        }

        private void BuildSettingsPage()
        {
            _pageSettings = new Panel { Dock = DockStyle.Fill, Visible = false, Padding = new Padding(0) };

            // Clean Top Sub-Tab Bar (Full-Width Settings — matches v6.x usability with v7.0 Obsidian styling)
            _settingsTopBar = new Panel { Dock = DockStyle.Top, Height = S(52), Tag = "elevated_pane" };
            _settingsTopBar.Paint += (s, e) =>
            {
                using (Pen bp = new Pen(_pal.Border, 1f))
                    e.Graphics.DrawLine(bp, 0, _settingsTopBar.Height - 1, _settingsTopBar.Width, _settingsTopBar.Height - 1);
            };

            _tabGen = new AccentButton("General", true) { Size = Z(78, 30) };
            _tabUp = new AccentButton("Display & Upscaling") { Size = Z(148, 30) };
            _tabGfx = new AccentButton("Graphics") { Size = Z(84, 30) };
            _tabCtrl = new AccentButton("Controls") { Size = Z(84, 30) };
            _tabMods = new AccentButton("Mods") { Size = Z(68, 30) };
            _tabAdv = new AccentButton("Advanced") { Size = Z(88, 30) };

            _tabGen.Click += (s, e) => SwitchSettingsSub("gen");
            _tabUp.Click += (s, e) => SwitchSettingsSub("up");
            _tabGfx.Click += (s, e) => { LoadIniRows(); SwitchSettingsSub("gfx"); };
            _tabCtrl.Click += (s, e) => SwitchSettingsSub("ctrl");
            _tabMods.Click += (s, e) => { RefreshModsList(); SwitchSettingsSub("mods"); };
            _tabAdv.Click += (s, e) => { EnsureAdvancedBuilt(); LoadIniRows(); SwitchSettingsSub("adv"); };

            _lblAutoSaved = new Label { Text = "\u25CF  Auto-saved", Tag = "status_ok", Size = Z(88, 20), TextAlign = ContentAlignment.MiddleRight, Font = UiFont.Semi(8.0f) };
            _vramMeter = new VramMeterPanel(_dpi) { Size = Z(176, 32), CompactMode = true, Pal = _pal };
            _btnSettingsReset = new AccentButton("Reset Graphics") { Size = Z(112, 30) };
            _btnSettingsReset.Click += (s, e) => { ResetAllIniDefaults(); UpdateVramMeter(); };

            _settingsTopBar.Controls.AddRange(new Control[]
            {
                _tabGen, _tabUp, _tabGfx, _tabCtrl, _tabMods, _tabAdv,
                _lblAutoSaved, _vramMeter, _btnSettingsReset
            });
            _settingsTopBar.Resize += (s, e) =>
            {
                int w = _settingsTopBar.ClientSize.Width;
                int cy = _settingsTopBar.ClientSize.Height / 2;
                int x = S(20);
                int g = S(6);
                foreach (AccentButton tb in new[] { _tabGen, _tabUp, _tabGfx, _tabCtrl, _tabMods, _tabAdv })
                {
                    tb.Location = new Point(x, cy - tb.Height / 2);
                    x += tb.Width + g;
                }
                _btnSettingsReset.Location = new Point(w - S(20) - _btnSettingsReset.Width, cy - _btnSettingsReset.Height / 2);
                _vramMeter.Location = new Point(_btnSettingsReset.Left - _vramMeter.Width - S(10), cy - _vramMeter.Height / 2);
                bool showSaved = (_vramMeter.Left - x) >= S(96);
                _lblAutoSaved.Visible = showSaved;
                if (showSaved)
                    _lblAutoSaved.Location = new Point(_vramMeter.Left - _lblAutoSaved.Width - S(10), cy - _lblAutoSaved.Height / 2);
            };

            // Full-Width Scrollable Category Content
            _settingsCenterHost = new Panel { Dock = DockStyle.Fill, Padding = new Padding(S(20), S(12), S(20), S(14)) };
            BuildSubUpscaling();
            BuildSubGeneral();
            BuildSubGraphics();
            BuildSubControls();
            BuildSubAdvanced();
            BuildSubMods();

            _settingsCenterHost.Controls.AddRange(new Control[] { _subGen, _subUp, _subGfx, _subCtrl, _subMods, _subAdv });

            _pageSettings.Controls.Add(_settingsCenterHost);
            _pageSettings.Controls.Add(_settingsTopBar);
        }

        private void BuildSubGeneral()
        {
            _subGen = new Panel { Dock = DockStyle.Fill, Visible = true };
            CardPanel card = MakeCard(false, S(440));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            FlowLayoutPanel flp = MakeRowsHost(card);

            _segProfileGen = new SegmentedControl(ProfileChoices, _dpi) { Width = S(296) };
            _segProfileGen.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyGraphicsProfile(_segProfileGen.SelectedValue, true); };

            _segTuningGen = new SegmentedControl(new[] { "Stock", "Tuned", "Boost" }, _dpi) { Width = S(228) };
            _segTuningGen.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyTuningStop(_segTuningGen.SelectedIndex); };

            AddRow(flp, "Engine", "Choose Native PC or Classic runtime.", _segEngine);
            AddRow(flp, "Graphics Profile", "Console target and visual quality preset.", _segProfileGen);
            AddRow(flp, "Performance Tuning", "Same on Native & Classic: Stock (pure), Tuned (0% visual downgrade), or Boost (+ RT/RTGI tuners & Scene Guard).", _segTuningGen);
            AddRow(flp, "Resolution", "Output display resolution.", _ddRes);
            AddRow(flp, "Display Mode", "Windowed or borderless presentation mode.", _segDisplayMode);
            AddRow(flp, "Frame Rate Cap", "Target frame rate limit (15–120 FPS).", _ddFpsCap);
            AddRow(flp, "Menu FPS Cap", "Frame rate cap on menus, loading screens, and pause map.", _ddMenuFpsCap);
            AddRow(flp, "Performance Overlay (F9)", "Show F9 FPS/VRAM overlay automatically on launch.", _segPerfOverlay);
            AddRow(flp, "Game Language", "Override in-game language independently of Windows locale.", _ddGameLang, false, "native");
            AddRow(flp, "Skip Intro", "Boot straight to the title screen.", _tgSkipIntro);
            AddRow(flp, "Discord Rich Presence", "Show \"Playing Grand Theft Auto VI\" status on Discord while playing.", _tgDiscordRpc);
            AddRow(flp, "After Launch", "Launcher behavior when the game starts.", _segAfterLaunch);
            AddRow(flp, "Temporary 60 Hz", "Switch display to 60 Hz while playing, then restore.", _tgForce60);
            AddRow(flp, "Ultimate Edition", "Unlock Ultimate Edition bonus content.", _tgUltimateEd);
            AddRow(flp, "Vice City Pack", "Unlock Vintage Vice City bonus content.", _tgViceCityPack);

            _subGen.Controls.Add(card);
        }

        private void BuildSubGraphics()
        {
            _subGfx = new Panel { Dock = DockStyle.Fill, Visible = false };

            Panel presetBar = new Panel { Dock = DockStyle.Top, Height = S(42) };
            Label lblPre = new Label { Text = "Profile:", Location = P(2, 11), Size = Z(52, 22), Font = UiFont.Semi(8.7f) };
            _btnPreSeriesS = new AccentButton("Series S") { Location = P(56, 5), Size = Z(80, 28) };
            _btnPreSeriesX = new AccentButton("Series X") { Location = P(142, 5), Size = Z(80, 28) };
            _btnPrePs5Pro = new AccentButton("PS5 Pro") { Location = P(228, 5), Size = Z(82, 28) };
            _btnPreHighEnd = new AccentButton("High-End") { Location = P(316, 5), Size = Z(86, 28) };
            _btnPreSeriesS.Click += (s, e) => ApplyGraphicsProfile("Series S", true);
            _btnPreSeriesX.Click += (s, e) => ApplyGraphicsProfile("Series X", true);
            _btnPrePs5Pro.Click += (s, e) => ApplyGraphicsProfile("PS5 Pro", true);
            _btnPreHighEnd.Click += (s, e) => ApplyGraphicsProfile("High-End", true);
            presetBar.Controls.AddRange(new Control[] { lblPre, _btnPreSeriesS, _btnPreSeriesX, _btnPrePs5Pro, _btnPreHighEnd });

            CardPanel card = MakeCard(false, S(440));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            _gfxListHost = MakeRowsHost(card);

            AddRow(_gfxListHost, "VRAM Optimization", "Memory budget profile matched to your GPU (Off / 4 GB / 6 GB / 8 GB).", _segVramMode);
            AddRow(_gfxListHost, "Anisotropic Filtering", "Texture clarity at sharp viewing angles.", _segForceAf);

            foreach (SettingDef def in SettingsCatalog.MainGraphicsDefs)
            {
                SettingRowPanel row = CreateAutoSaveIniRow(def);
                _iniRows.Add(row);
                _gfxListHost.Controls.Add(row);
            }
            _subGfx.Controls.Add(card);
            _subGfx.Controls.Add(presetBar);
        }

        private void ApplyGraphicsProfile(string profile, bool fromUser)
        {
            string norm = "Series S";
            if (string.Equals(profile, "Series X", StringComparison.OrdinalIgnoreCase) || string.Equals(profile, "series-x", StringComparison.OrdinalIgnoreCase)) norm = "Series X";
            else if (string.Equals(profile, "PS5 Pro", StringComparison.OrdinalIgnoreCase) || string.Equals(profile, "ps5pro", StringComparison.OrdinalIgnoreCase)) norm = "PS5 Pro";
            else if (string.Equals(profile, "High-End", StringComparison.OrdinalIgnoreCase) || string.Equals(profile, "highend", StringComparison.OrdinalIgnoreCase)) norm = "High-End";

            if (fromUser && (norm == "PS5 Pro" || norm == "High-End") && (_gpu.IsLowVram || _gpu.Is8GbVram))
            {
                string need = norm == "PS5 Pro" ? "12 GB+" : "16 GB+";
                DialogResult dr = MessageBox.Show(
                    string.Format("The {0} profile targets Series X with {1} VRAM (detected: {2} {3:F1} GB).\nApply anyway?", norm, need, _gpu.Name, _gpu.VramGB),
                    "AMER — Graphics Profile", MessageBoxButtons.YesNo, MessageBoxIcon.Warning);
                if (dr != DialogResult.Yes)
                {
                    SyncProfileAndTuningUi();
                    return;
                }
            }

            var updates = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            if (norm == "Series S" || norm == "Series X")
            {
                _cfg.Console = norm == "Series X" ? "series-x" : "series-s";
                foreach (SettingDef d in SettingsCatalog.MainGraphicsDefs)
                {
                    if (d.Key.Equals("color_filter", StringComparison.OrdinalIgnoreCase)
                        || d.Key.Equals("color_filter_strength", StringComparison.OrdinalIgnoreCase)
                        || d.Key.Equals("filter_black_level", StringComparison.OrdinalIgnoreCase)
                        || d.Key.Equals("filter_vibrance", StringComparison.OrdinalIgnoreCase)
                        || d.Key.Equals("filter_contrast", StringComparison.OrdinalIgnoreCase)
                        || d.Key.Equals("filter_sharpen", StringComparison.OrdinalIgnoreCase)
                        || d.Key.Equals("exposure", StringComparison.OrdinalIgnoreCase))
                        continue;
                    updates[d.Key] = "default";
                }
                updates["bvh_quality"] = "default";
                updates["rt_lod_light_shadows"] = "default";
                updates["hair_gpu_memory_budget"] = "default";
                updates["people_texture_limit"] = "default";
                updates["people_props_texture_limit"] = "default";
                updates["vehicle_texture_limit"] = "default";
                updates["weapon_texture_limit"] = "default";
                updates["vehicle_hd_count"] = "default";
                GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), updates);

                // Preserve active Tuning VRAM INI trims when on Tuned/Boost on 4 GB or 6 GB GPUs
                if (DetectTuningStopIndex() > 0)
                {
                    string effV = EffectiveVramMode();
                    if (effV == "4 GB") Apply4GbGraphicsPresetToIni(true);
                    else if (effV == "6 GB") Apply6GbGraphicsPresetToIni(true);
                }
            }
            else
            {
                bool ultra = (norm == "High-End");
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

                _cfg.Console = "series-x";
                _cfg.UpscalerScale = ultra ? "0.77" : "0.667";
                _cfg.StreamBudget = "Auto";
            }

            _loadingUi = true;
            try
            {
                if (_ddScale != null) _ddScale.SelectedIndex = FindNearestNumericIndex(ScaleValues, _cfg.UpscalerScale, 4);
                if (_ddStreamBudget != null) _ddStreamBudget.SelectedValue = _cfg.StreamBudget;
            }
            finally { _loadingUi = false; }

            SaveConfigSilent();
            LoadIniRows();
            SyncProfileAndTuningUi();
            UpdateVramMeter();
            RefreshReadiness();
        }

        private void RefreshPresetButtons(Dictionary<string, string> mapOpt = null)
        {
            SyncProfileAndTuningUi(mapOpt);
        }

        private static int DensityIndexFromIni(string v)
        {
            if (string.IsNullOrEmpty(v) || v.Equals("default", StringComparison.OrdinalIgnoreCase)) return 8;
            int found = Array.FindIndex(DensitySteps, x => string.Equals(x, v.Trim(), StringComparison.OrdinalIgnoreCase));
            return found >= 0 ? found : 8;
        }

        private void BuildSubUpscaling()
        {
            _subUp = new Panel { Dock = DockStyle.Fill };
            CardPanel card = MakeCard(false, S(440));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            FlowLayoutPanel flp = MakeRowsHost(card);

            // Shared controls constructed first so General / Graphics / Advanced / Mods can reference them
            _segEngine = new SegmentedControl(new[] { "Native", "Classic" }, _dpi);
            _ddRes = new ModernDropdown(BuildResolutionList(), _dpi, 224);
            _segDisplayMode = new SegmentedControl(new[] { "borderless", "fullscreen", "windowed" }, _dpi);
            _ddFpsCap = new ModernDropdown(FpsCapValues, FpsCapLabels, _dpi, 160);
            _segAfterLaunch = new SegmentedControl(new[] { "minimize", "close", "keep" }, _dpi);
            _tgSkipIntro = new ToggleSwitch(_dpi);
            _tgDiscordRpc = new ToggleSwitch(_dpi);
            _tgForce60 = new ToggleSwitch(_dpi);
            _tgUltimateEd = new ToggleSwitch(_dpi);
            _tgViceCityPack = new ToggleSwitch(_dpi);

            _segUpscaler = new SegmentedControl(new[] { "dlss", "fsr", "xess", "dittosr", "off" }, _dpi);
            _ddScale = new ModernDropdown(ScaleValues, ScaleLabels, _dpi, 175);
            _ddDlssPreset = new ModernDropdown(new[] { "M", "K", "L", "J", "E", "Default" }, _dpi, 140);
            _segFgGen = new SegmentedControl(FgGenValues, _dpi, FgGenLabels) { Width = S(296) };
            _ddFgBackend = new ModernDropdown(new[] { "Auto", "dlss", "dlss-mfg", "mvfg", "fsr", "xess", "ditto" }, _dpi, 155);
            _segReflex = new SegmentedControl(new[] { "Auto", "off", "on", "boost" }, _dpi);
            _tgHdr = new ToggleSwitch(_dpi);
            _ddHdrPaperWhite = new ModernDropdown(HdrPaperValues, HdrPaperLabels, _dpi, 155);
            _ddHdrMaxNits = new ModernDropdown(HdrMaxValues, HdrMaxLabels, _dpi, 155);
            _tgNoTearing = new ToggleSwitch(_dpi);
            _tgStretch = new ToggleSwitch(_dpi);
            _segPerfOverlay = new SegmentedControl(new[] { "off", "mini", "full" }, _dpi, new[] { "Off", "Mini", "Full" });
            _ddGameLang = new ModernDropdown(GameLangValues, GameLangLabels, _dpi, 196);
            _ddMenuFpsCap = new ModernDropdown(MenuFpsValues, MenuFpsLabels, _dpi, 150);

            _ddGpuMode = new ModernDropdown(new[] { "Auto", "Standard (RTX / RX 6000+)", "No-RT (GTX 16xx)", "Legacy (GTX 10xx)" }, _dpi, 224);
            _tgRt = new ToggleSwitch(_dpi);
            _tgDlssRr = new ToggleSwitch(_dpi);
            _ddRrPreset = new ModernDropdown(new[] { "F", "E", "D" }, _dpi, 110);
            _ddSharpening = new ModernDropdown(SharpenValues, SharpenLabels, _dpi, 140);

            _segVramMode = new SegmentedControl(VramValues, _dpi) { Width = S(260) };
            _segForceAf = new SegmentedControl(AfValues, _dpi, AfLabels) { Width = S(284) };

            _tgNativeShaderSwap = new ToggleSwitch(_dpi);
            _ddStreamBudget = new ModernDropdown(StreamBudgetValues, StreamBudgetLabels, _dpi, 160);
            _tgStrictAlias = new ToggleSwitch(_dpi);
            _btnExportAmericasM = new AccentButton("Export") { Size = Z(120, 30) };
            _tgTrainer = new ToggleSwitch(_dpi);

            bool rrHwCapable = IsRtxHardwareCapable() && IsEffectiveRtOn();
            bool hasRrDll = HasDlssRrDll();
            bool rrCapable = rrHwCapable && hasRrDll;
            _tgDlssRr.Enabled = rrHwCapable;
            _ddRrPreset.Enabled = rrCapable;
            _ddDlssPreset.Enabled = IsRtxHardwareCapable();
            _segReflex.Enabled = _gpu.IsNvidia;

            AddRow(flp, "Upscaler", "Image upscaling method.", _segUpscaler);
            AddRow(flp, "Render Scale", "Internal render resolution before upscaling.", _ddScale);
            AddRow(flp, "DLSS Preset", _gpu.IsNvidia ? "DLSS quality model (M recommended on RTX 40/50)." : "NVIDIA RTX only.", _ddDlssPreset);
            AddRow(flp, "DLSS Ray Reconstruction", rrCapable ? "AI denoiser for ray tracing (uses extra VRAM)." : (rrHwCapable ? "Optional download needed (~46 MB)." : "Requires RTX GPU with Ray Tracing ON."), _tgDlssRr);
            AddRow(flp, "Ray Reconstruction Preset", "Denoiser preset (D, E, or F).", _ddRrPreset);
            AddRow(flp, "Sharpening", "Image sharpening strength after upscaling.", _ddSharpening, false, "classic");
            AddRow(flp, "Frame Generation", "Generate extra frames for smoother motion.", _segFgGen);
            AddRow(flp, "Frame Generator", "Choose DLSS, XeSS, FSR, or MVFG (same on Native & Classic).", _ddFgBackend);
            AddRow(flp, "NVIDIA Reflex", _gpu.IsNvidia ? "Reduces input lag when Frame Gen is active." : "NVIDIA only.", _segReflex);
            AddRow(flp, "HDR Output", "Enable HDR10 on compatible displays.", _tgHdr);
            AddRow(flp, "HDR Paper White", "UI/HUD brightness in nits when HDR Output is enabled.", _ddHdrPaperWhite);
            AddRow(flp, "HDR Peak Luminance", "Override display max nits for HDR10 metadata.", _ddHdrMaxNits, false, "classic");
            AddRow(flp, "VSync", "Prevents screen tearing on standard monitors.", _tgNoTearing);
            AddRow(flp, "Stretch Aspect Ratio", "Fill monitor without black bars on mismatched aspect ratios.", _tgStretch, false, "classic");

            AddRow(flp, "GPU Mode", "Select Standard, No-RT, or Legacy compatibility mode.", _ddGpuMode, false, "classic");
            AddRow(flp, "Ray Tracing", "Full lighting and reflections, or No-RT for higher FPS.", _tgRt, false, "classic");

            EventHandler sync = (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.Upscaler = _segUpscaler.SelectedValue;
                _cfg.UpscalerScale = _ddScale.SelectedValue;
                _cfg.DlssPreset = _ddDlssPreset.SelectedValue;
                _cfg.FrameGen = _segFgGen.SelectedValue;
                bool selDlss = string.Equals(_ddFgBackend.SelectedValue, "dlss", StringComparison.OrdinalIgnoreCase);
                _cfg.FrameGenerator = (selDlss && IsMultiFg(_cfg.FrameGen)) ? "dlss-mfg" : _ddFgBackend.SelectedValue;
                RefreshFgBackendItems();

                _cfg.FpsCap = _ddFpsCap.SelectedValue;
                _cfg.DisplayMode = _segDisplayMode.SelectedValue;
                _cfg.ForceAf = _segForceAf.SelectedValue;
                _cfg.AfterLaunch = _segAfterLaunch.SelectedValue;
                _cfg.StreamBudget = _ddStreamBudget.SelectedValue;
                _cfg.SkipIntro = _tgSkipIntro.Checked;
                _cfg.DiscordRpc = _tgDiscordRpc.Checked;
                if (_activeKind == "play" && _activeProc != null && !_activeProc.HasExited)
                {
                    if (_cfg.DiscordRpc)
                    {
                        if (_playStartUnix <= 0) _playStartUnix = DiscordRpcClient.UtcUnixNow();
                        _discordRpc.Start(_playStartUnix);
                    }
                    else
                    {
                        _discordRpc.Stop();
                    }
                }
                _cfg.HdrOutput = _tgHdr.Checked;
                _cfg.HdrPaperWhite = _ddHdrPaperWhite.SelectedValue;
                _cfg.HdrMaxNits = _ddHdrMaxNits.SelectedValue;
                _cfg.Force60Hz = _tgForce60.Checked;
                _cfg.NoTearing = _tgNoTearing.Checked;
                _cfg.StretchAspect = _tgStretch.Checked;
                _cfg.PerfOverlay = _segPerfOverlay.SelectedValue;
                _cfg.GameLanguage = _ddGameLang.SelectedValue;
                _cfg.MenuFpsCap = _ddMenuFpsCap.SelectedValue;
                if (_ddHdrPaperWhite != null) _ddHdrPaperWhite.Enabled = _cfg.HdrOutput;
                if (_ddHdrMaxNits != null) _ddHdrMaxNits.Enabled = _cfg.HdrOutput;
                _cfg.Trainer = _tgTrainer.Checked;
                _cfg.StrictTiledAlias = _tgStrictAlias.Checked;
                _cfg.Reflex = _segReflex.SelectedValue;
                _cfg.Sharpening = _ddSharpening.SelectedValue;

                _loadingUi = true;
                _ddFgBackend.SelectedValue = _cfg.FrameGenerator;
                SyncRrControls();
                SyncProfileAndTuningUi();
                _loadingUi = false;
                RefreshGpuTileDesc();

                SaveConfigSilent();
                SyncLauncherDisplaySettingsToIni();
                RefreshReadiness();
                if (s == _ddFgBackend || (s == _segFgGen && IsMultiFg(_cfg.FrameGen))) NotifyMissingFgDlls();
            };

            _segEngine.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                SwitchEngineMode(string.Equals(_segEngine.SelectedValue, "Native", StringComparison.OrdinalIgnoreCase));
            };
            _tgNativeShaderSwap.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.NativeShaderSwap = _tgNativeShaderSwap.Checked;
                SaveConfigSilent();
            };
            _ddGpuMode.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyGpuModeChange(_ddGpuMode.SelectedValue, true); };
            _segUpscaler.SelectedChanged += sync;
            _ddScale.SelectedChanged += sync;
            _ddDlssPreset.SelectedChanged += sync;
            _tgDlssRr.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyDlssRrToggle(_tgDlssRr.Checked); };
            _ddRrPreset.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyDlssRrPreset(_ddRrPreset.SelectedValue); };
            _segFgGen.SelectedChanged += sync;
            _ddFgBackend.SelectedChanged += sync;
            _segReflex.SelectedChanged += sync;
            _ddSharpening.SelectedChanged += sync;
            _segVramMode.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                string v = _segVramMode.SelectedValue;
                if (v != "Off" && string.Equals(_cfg.TuningMode, "Stock", StringComparison.OrdinalIgnoreCase))
                    _cfg.TuningMode = "Tuned";
                ApplyVramModeChange(v, true);
            };
            _tgRt.CheckedChanged += (s, e) => { if (!_loadingUi) ApplyRayTracingToggle(_tgRt.Checked); };
            _ddFpsCap.SelectedChanged += sync;
            _segDisplayMode.SelectedChanged += sync;
            _ddRes.SelectedChanged += (s, e) => { if (!_loadingUi) ApplyResolutionSelection(_ddRes.SelectedValue); };
            _segForceAf.SelectedChanged += sync;
            _segAfterLaunch.SelectedChanged += sync;
            _ddStreamBudget.SelectedChanged += sync;
            _tgSkipIntro.CheckedChanged += sync;
            _tgDiscordRpc.CheckedChanged += sync;
            _tgHdr.CheckedChanged += sync;
            _ddHdrPaperWhite.SelectedChanged += sync;
            _ddHdrMaxNits.SelectedChanged += sync;
            _tgForce60.CheckedChanged += sync;
            _tgNoTearing.CheckedChanged += sync;
            _tgStretch.CheckedChanged += sync;
            _segPerfOverlay.SelectedChanged += sync;
            _ddGameLang.SelectedChanged += sync;
            _ddMenuFpsCap.SelectedChanged += sync;
            _tgTrainer.CheckedChanged += sync;
            _tgStrictAlias.CheckedChanged += sync;
            _tgUltimateEd.CheckedChanged += (s, e) => { if (!_loadingUi) { _cfg.UltimateEdition = _tgUltimateEd.Checked; SaveConfigSilent(); } };
            _tgViceCityPack.CheckedChanged += (s, e) => { if (!_loadingUi) { _cfg.ViceCityPack = _tgViceCityPack.Checked; SaveConfigSilent(); } };
            _btnExportAmericasM.Click += (s, e) => ExportAmericasMHostsToml();

            _subUp.Controls.Add(card);
        }

        private void BuildSubControls()
        {
            _subCtrl = new Panel { Dock = DockStyle.Fill, Visible = false };
            _ctrlTargetNative = IsEffectiveNativePc();

            Panel bar = new Panel { Dock = DockStyle.Top, Height = S(64) };
            _segCtrlTarget = new SegmentedControl(new[] { "Native", "Classic" }, _dpi) { Location = P(0, 6), Size = Z(160, 30), Visible = false };
            _segCtrlTarget.SelectedValue = _ctrlTargetNative ? "Native" : "Classic";

            AccentButton btnPresetGta = new AccentButton("GTA V / RDR2 Default", true) { Location = P(0, 6), Size = Z(172, 30) };
            btnPresetGta.Click += (s, e) =>
            {
                try
                {
                    KeybindManager.ApplyGtaRdrPresetBoth(_larpRoot, true);
                    RefreshKeybindEditor();
                    _lblHeroStatus.Text = "Applied GTA V / RDR2 defaults to both Native & Classic.";
                }
                catch (Exception ex)
                {
                    MessageBox.Show(this, "Failed to write keybindings:\n" + ex.Message, "AMER — Controls", MessageBoxButtons.OK, MessageBoxIcon.Error);
                }
            };
            _toolTip.SetToolTip(btnPresetGta, "Reset both Native & Classic to GTA V / RDR2 PC defaults (Shift=Sprint, Space=Jump, Ctrl=Crouch, R=Reload, F=Vehicle, E=Interact/Horn, Q=Cover, Tab=Weapon Wheel).");

            AccentButton btnIni = new AccentButton("Open File") { Location = P(180, 6), Size = Z(92, 30) };
            btnIni.Click += (s, e) => OpenControlsIni(IsEffectiveNativePc());

            _lblKbmToggle = new Label
            {
                Text = "Keyboard & Mouse",
                UseMnemonic = false,
                AutoSize = true,
                Font = UiFont.Semi(9.0f),
                Cursor = Cursors.Hand
            };
            _tgKbmEnabled = new ToggleSwitch(_dpi) { Checked = true };
            string kbmTip = "Built-in Keyboard & Mouse input. Turn off for third-party input mods (e.g. TrueKeys) or controller-only play. Restart game to apply.";
            _toolTip.SetToolTip(_lblKbmToggle, kbmTip);
            _toolTip.SetToolTip(_tgKbmEnabled, kbmTip);
            _lblKbmToggle.Click += (s, e) => { if (_tgKbmEnabled.Enabled) _tgKbmEnabled.Checked = !_tgKbmEnabled.Checked; };
            _tgKbmEnabled.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                bool on = _tgKbmEnabled.Checked;
                try
                {
                    KeybindManager.SetKeyboardMouseEnabledBoth(_larpRoot, on);
                    _lblHeroStatus.Text = on
                        ? "Built-in Keyboard & Mouse enabled (restart game if already running)."
                        : "Built-in Keyboard & Mouse disabled for external mods / controller-only (restart game to apply).";
                    RefreshKeybindEditor();
                }
                catch (Exception ex)
                {
                    MessageBox.Show(this, "Failed to update Keyboard & Mouse setting:\n" + ex.Message, "AMER — Controls", MessageBoxButtons.OK, MessageBoxIcon.Error);
                }
            };

            _lblCtrlHint = new Label
            {
                Text = "Synced automatically across Native & Classic  \u00B7  Click to bind  \u00B7  Right-click to clear",
                UseMnemonic = false,
                Location = P(2, 41),
                Size = Z(680, 18),
                AutoEllipsis = true,
                Font = UiFont.Text(8.2f),
                Tag = "muted"
            };
            _mutedLabels.Add(_lblCtrlHint);

            Action layoutCtrlBar = () =>
            {
                int rightEdge = Math.Max(S(460), bar.ClientSize.Width - S(6));
                _tgKbmEnabled.Location = new Point(rightEdge - _tgKbmEnabled.Width, S(10));
                _lblKbmToggle.Location = new Point(_tgKbmEnabled.Left - _lblKbmToggle.PreferredWidth - S(10), S(12));
                _lblCtrlHint.Width = Math.Max(S(420), bar.ClientSize.Width - S(8));
            };
            bar.Resize += (s, e) => layoutCtrlBar();
            bar.Controls.AddRange(new Control[] { btnPresetGta, btnIni, _lblKbmToggle, _tgKbmEnabled, _lblCtrlHint });
            layoutCtrlBar();

            CardPanel card = MakeCard(false, S(380));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            _ctrlListHost = MakeRowsHost(card);

            _segPrompts = new SegmentedControl(new[] { "auto", "playstation", "xbox", "keys" }, _dpi);
            _tgDualSense = new ToggleSwitch(_dpi);
            _segDsTriggers = new SegmentedControl(new[] { "auto", "on", "off" }, _dpi, new[] { "Auto", "On", "Off" });
            _ddDsStrength = new ModernDropdown(new[] { "strong", "medium", "weak", "off" }, new[] { "Strong", "Medium", "Weak", "Off" }, _dpi, 140);
            _ddDsLightbar = new ModernDropdown(new[] { "dynamic", "off", "blue", "red", "amber", "magenta", "white" }, new[] { "Dynamic (Game)", "Off", "Blue", "Red", "Amber", "Magenta", "White" }, _dpi, 160);
            _segDsHaptics = new SegmentedControl(new[] { "auto", "on", "off" }, _dpi, new[] { "Auto", "On", "Off" });
            _ddDsHapticsGain = new ModernDropdown(DsGainValues, DsGainLabels, _dpi, 160);
            _segDsTouchpad = new SegmentedControl(new[] { "on", "split", "off" }, _dpi, new[] { "Swipes", "Split Click", "Off" });
            _ddAimSens = new ModernDropdown(NativeSensValues, NativeSensLabels, _dpi, 168);
            _ddStickSens = new ModernDropdown(NativeStickSensValues, NativeStickSensLabels, _dpi, 168);
            _tgInvertY = new ToggleSwitch(_dpi);
            _tgWheelInvert = new ToggleSwitch(_dpi);
            _tgKbDriving = new ToggleSwitch(_dpi);
            _segAutoCenter = new SegmentedControl(new[] { "auto", "off", "on" }, _dpi);
            _segControlsMode = new SegmentedControl(new[] { "auto", "mnk", "pad" }, _dpi, new[] { "Auto", "KB + Mouse", "Gamepad" });
            _ddSprintMode = new ModernDropdown(new[] { "tap", "holda", "click", "hold" }, _dpi, 136);
            _tgWheelSwitch = new ToggleSwitch(_dpi);
            _tgNativeActions = new ToggleSwitch(_dpi);
            _tgAutoPadLayout = new ToggleSwitch(_dpi);

            _segPrompts.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.Prompts = _segPrompts.SelectedValue;
                SaveConfigSilent();
                SaveSingleKeybind("Prompts", _cfg.Prompts, true);
                GameSettingsIni.SaveMenuStyle(_larpRoot, new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) { { "prompts", _cfg.Prompts } });
            };
            _tgDualSense.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                _cfg.DualSense = _tgDualSense.Checked;
                SaveConfigSilent();
                RefreshKeybindEditor();
            };
            _segDsTriggers.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.DsTriggers = _segDsTriggers.SelectedValue; SaveConfigSilent(); } };
            _ddDsStrength.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.DsTriggerStrength = _ddDsStrength.SelectedValue; SaveConfigSilent(); } };
            _ddDsLightbar.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.DsLightbar = _ddDsLightbar.SelectedValue; SaveConfigSilent(); } };
            _segDsHaptics.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.DsHaptics = _segDsHaptics.SelectedValue; SaveConfigSilent(); } };
            _ddDsHapticsGain.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.DsHapticsGain = _ddDsHapticsGain.SelectedValue; SaveConfigSilent(); } };
            _segDsTouchpad.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.DsTouchpad = _segDsTouchpad.SelectedValue; SaveConfigSilent(); } };
            _segControlsMode.SelectedChanged += (s, e) => { if (!_loadingUi) { _cfg.ControlsMode = _segControlsMode.SelectedValue; SaveConfigSilent(); } };
            _ddAimSens.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                int idx = _ddAimSens.SelectedIndex;
                if (idx >= 0 && idx < NativeSensValues.Length) SaveSingleKeybind("AimSensitivity", NativeSensValues[idx], true);
                if (idx >= 0 && idx < ClassicSensValues.Length) SaveSingleKeybind("sensitivity", ClassicSensValues[idx], false);
            };
            _ddStickSens.SelectedChanged += (s, e) =>
            {
                if (_loadingUi || !_ctrlTargetNative) return;
                SaveSingleKeybind("Sensitivity", _ddStickSens.SelectedValue, true);
            };
            _tgInvertY.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                string v = _tgInvertY.Checked ? "1" : "0";
                SaveSingleKeybind("InvertY", v, true);
                SaveSingleKeybind("invert_y", v, false);
            };
            _tgWheelInvert.CheckedChanged += (s, e) =>
            {
                if (_loadingUi || _ctrlTargetNative) return;
                SaveSingleKeybind("wheel_invert", _tgWheelInvert.Checked ? "1" : "0", false);
            };
            _tgKbDriving.CheckedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                string v = _tgKbDriving.Checked ? "1" : "0";
                SaveSingleKeybind("KeyboardDriving", v, true);
                SaveSingleKeybind("keyboard_driving", v, false);
            };
            _segAutoCenter.SelectedChanged += (s, e) =>
            {
                if (_loadingUi) return;
                string v = _segAutoCenter.SelectedValue;
                SaveSingleKeybind("VehicleAutoCenter", v, true);
                SaveSingleKeybind("vehicle_auto_center", (v == "off") ? "0" : "1", false);
            };
            _ddSprintMode.SelectedChanged += (s, e) =>
            {
                if (_loadingUi || !_ctrlTargetNative) return;
                SaveSingleKeybind("SprintMode", _ddSprintMode.SelectedValue, true);
            };
            _tgWheelSwitch.CheckedChanged += (s, e) =>
            {
                if (_loadingUi || !_ctrlTargetNative) return;
                SaveSingleKeybind("WheelWeaponSwitch", _tgWheelSwitch.Checked ? "1" : "0", true);
            };
            _tgNativeActions.CheckedChanged += (s, e) =>
            {
                if (_loadingUi || !_ctrlTargetNative) return;
                SaveSingleKeybind("NativeActions", _tgNativeActions.Checked ? "1" : "0", true);
            };
            _tgAutoPadLayout.CheckedChanged += (s, e) =>
            {
                if (_loadingUi || !_ctrlTargetNative) return;
                SaveSingleKeybind("AutoPadLayout", _tgAutoPadLayout.Checked ? "1" : "0", true);
            };

            _subCtrl.Controls.Add(card);
            _subCtrl.Controls.Add(bar);
            RefreshKeybindEditor();
        }

        private void SaveSingleKeybind(string key, string value, bool isNativePc)
        {
            if (string.IsNullOrEmpty(key)) return;
            try
            {
                string path = KeybindManager.GetBindingsPath(_larpRoot, isNativePc);
                Dictionary<string, string> u = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                u[key] = string.IsNullOrWhiteSpace(value) ? "none" : value.Trim();
                if (!isNativePc && !key.Equals("sensitivity", StringComparison.OrdinalIgnoreCase)
                    && !key.Equals("enabled", StringComparison.OrdinalIgnoreCase)
                    && !key.Equals("invert_y", StringComparison.OrdinalIgnoreCase)
                    && !key.Equals("wheel_invert", StringComparison.OrdinalIgnoreCase)
                    && !key.Equals("keyboard_driving", StringComparison.OrdinalIgnoreCase)
                    && !key.Equals("vehicle_auto_center", StringComparison.OrdinalIgnoreCase))
                {
                    u["profile"] = "custom";
                }
                KeybindManager.UpsertKeys(path, u, isNativePc);
                RefreshPlaySettingsSummary();
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, "Failed to save keybinding:\n" + ex.Message, "AMER — Controls", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private static int FindNearestNumericIndex(string[] values, string raw, int fallbackIdx)
        {
            if (values == null || values.Length == 0) return 0;
            for (int i = 0; i < values.Length; i++)
                if (string.Equals(values[i], raw, StringComparison.OrdinalIgnoreCase)) return i;
            double target;
            if (!double.TryParse(raw, NumberStyles.Float, CultureInfo.InvariantCulture, out target))
                return Math.Max(0, Math.Min(values.Length - 1, fallbackIdx));
            int bestIdx = fallbackIdx;
            double bestDist = double.MaxValue;
            for (int i = 0; i < values.Length; i++)
            {
                double v;
                if (double.TryParse(values[i], NumberStyles.Float, CultureInfo.InvariantCulture, out v))
                {
                    double d = Math.Abs(v - target);
                    if (d < bestDist) { bestDist = d; bestIdx = i; }
                }
            }
            return bestIdx;
        }

        private static void ClearAndDisposeControls(Control.ControlCollection ctrls)
        {
            if (ctrls == null || ctrls.Count == 0) return;
            Control[] old = new Control[ctrls.Count];
            ctrls.CopyTo(old, 0);
            ctrls.Clear();
            foreach (Control c in old)
            {
                try { c.Dispose(); } catch { }
            }
        }

        private void UpdateControlsHint(bool kbmOn)
        {
            if (_lblCtrlHint == null) return;
            if (kbmOn)
            {
                _lblCtrlHint.Text = "Synced automatically across Native & Classic  \u00B7  Click to bind  \u00B7  Right-click to clear";
                _lblCtrlHint.Tag = "muted";
                if (_pal != null) _lblCtrlHint.ForeColor = _pal.FgMuted;
            }
            else
            {
                _lblCtrlHint.Text = "Keyboard & Mouse input disabled (external input mods / controller only)  \u00B7  Restart game to apply";
                _lblCtrlHint.Tag = "status_warn";
                if (_pal != null) _lblCtrlHint.ForeColor = _pal.Warn;
            }
        }

        private void RefreshKeybindEditor()
        {
            if (_ctrlListHost == null) return;
            bool isNative = _ctrlTargetNative;
            KeybindManager.EnsureExistsWithPreset(_larpRoot, isNative);
            string iniPath = KeybindManager.GetBindingsPath(_larpRoot, isNative);
            Dictionary<string, string> ini = KeybindManager.ReadIni(iniPath);
            bool kbmOn = KeybindManager.IsKeyboardMouseEnabled(ini, isNative);

            _loadingUi = true;
            _ctrlListHost.SuspendLayout();
            try
            {
                foreach (Control c in new Control[]
                {
                    _segPrompts, _tgDualSense, _segDsTriggers, _ddDsStrength, _ddDsLightbar, _segDsHaptics, _ddDsHapticsGain, _segDsTouchpad,
                    _ddAimSens, _ddStickSens, _tgInvertY, _tgWheelInvert, _tgKbDriving, _segAutoCenter, _segControlsMode,
                    _ddSprintMode, _tgWheelSwitch, _tgNativeActions, _tgAutoPadLayout
                })
                {
                    if (c != null && c.Parent != null) c.Parent.Controls.Remove(c);
                }
                ClearAndDisposeControls(_ctrlListHost.Controls);

                if (_tgKbmEnabled != null) _tgKbmEnabled.Checked = kbmOn;
                UpdateControlsHint(kbmOn);

                _segPrompts.SelectedValue = _cfg.Prompts;
                _tgDualSense.Checked = _cfg.DualSense;
                _segDsTriggers.SelectedValue = _cfg.DsTriggers;
                _ddDsStrength.SelectedValue = _cfg.DsTriggerStrength;
                _ddDsLightbar.SelectedValue = _cfg.DsLightbar;
                _segDsHaptics.SelectedValue = _cfg.DsHaptics;
                _ddDsHapticsGain.SelectedValue = _cfg.DsHapticsGain;
                _segDsTouchpad.SelectedValue = _cfg.DsTouchpad;
                _segControlsMode.SelectedValue = _cfg.ControlsMode;
                string sensVal;
                if (isNative)
                {
                    if (!ini.TryGetValue("AimSensitivity", out sensVal)) sensVal = "0.0015";
                    _ddAimSens.SetOptions(NativeSensValues, NativeSensLabels);
                    _ddAimSens.SelectedIndex = FindNearestNumericIndex(NativeSensValues, sensVal, 4);
                    string stickVal;
                    if (!ini.TryGetValue("Sensitivity", out stickVal) && !ini.TryGetValue("StickSensitivity", out stickVal)) stickVal = "0.135";
                    _ddStickSens.SelectedIndex = FindNearestNumericIndex(NativeStickSensValues, stickVal, 3);
                }
                else
                {
                    if (!ini.TryGetValue("sensitivity", out sensVal)) sensVal = "1.50";
                    _ddAimSens.SetOptions(ClassicSensValues, ClassicSensLabels);
                    _ddAimSens.SelectedIndex = FindNearestNumericIndex(ClassicSensValues, sensVal, 4);
                    string wiVal;
                    _tgWheelInvert.Checked = ini.TryGetValue("wheel_invert", out wiVal) && (wiVal == "1" || wiVal.Equals("true", StringComparison.OrdinalIgnoreCase));
                }

                string invVal;
                _tgInvertY.Checked = ini.TryGetValue(isNative ? "InvertY" : "invert_y", out invVal) && (invVal == "1" || invVal.Equals("true", StringComparison.OrdinalIgnoreCase));
                string kbVal;
                _tgKbDriving.Checked = !ini.TryGetValue(isNative ? "KeyboardDriving" : "keyboard_driving", out kbVal) || (kbVal != "0" && !kbVal.Equals("false", StringComparison.OrdinalIgnoreCase));
                string acVal;
                if (ini.TryGetValue(isNative ? "VehicleAutoCenter" : "vehicle_auto_center", out acVal))
                {
                    if (!isNative) acVal = (acVal == "0") ? "off" : "on";
                    _segAutoCenter.SelectedValue = acVal;
                }
                else _segAutoCenter.SelectedValue = isNative ? "auto" : "off";

                if (isNative)
                {
                    string smVal;
                    _ddSprintMode.SelectedValue = ini.TryGetValue("SprintMode", out smVal) ? smVal : "tap";
                    string wsVal;
                    _tgWheelSwitch.Checked = !ini.TryGetValue("WheelWeaponSwitch", out wsVal) || (wsVal != "0" && !wsVal.Equals("false", StringComparison.OrdinalIgnoreCase));
                    string naVal;
                    _tgNativeActions.Checked = !ini.TryGetValue("NativeActions", out naVal) || (naVal != "0" && !naVal.Equals("false", StringComparison.OrdinalIgnoreCase));
                    string apVal;
                    _tgAutoPadLayout.Checked = !ini.TryGetValue("AutoPadLayout", out apVal) || (apVal != "0" && !apVal.Equals("false", StringComparison.OrdinalIgnoreCase));
                }

                _ddAimSens.Enabled = kbmOn;
                _ddStickSens.Enabled = kbmOn;
                _tgInvertY.Enabled = kbmOn;
                _tgWheelInvert.Enabled = kbmOn;
                _tgKbDriving.Enabled = kbmOn;
                _segAutoCenter.Enabled = kbmOn;
                _ddSprintMode.Enabled = kbmOn;
                _tgWheelSwitch.Enabled = kbmOn;
                _tgNativeActions.Enabled = kbmOn;
                _tgAutoPadLayout.Enabled = kbmOn;

                AddRow(_ctrlListHost, "Button Prompts", "Controller or keyboard icons shown in-game.", _segPrompts);
                if (!isNative) AddRow(_ctrlListHost, "Input Mode", "Automatic, Keyboard & Mouse only, or Gamepad only.", _segControlsMode);
                AddRow(_ctrlListHost, "DualSense Features",
                    isNative
                        ? "Customize PS5 DualSense adaptive triggers, USB haptics, lightbar, and touchpad (Off = engine auto-detect)."
                        : "Enable PS5 DualSense adaptive triggers, USB haptics, and lightbar (disables conflicting SDL3 wrapper).",
                    _tgDualSense);
                if (_cfg.DualSense)
                {
                    AddRow(_ctrlListHost, "Adaptive Triggers", "PS5 DualSense R2/L2 resistance and weapon feedback.", _segDsTriggers);
                    AddRow(_ctrlListHost, "Trigger Strength", "Intensity of DualSense adaptive trigger resistance.", _ddDsStrength);
                    AddRow(_ctrlListHost, "DualSense Lightbar", "Controller LED color override or dynamic game color.", _ddDsLightbar);
                    AddRow(_ctrlListHost, "DualSense Haptics", "PS5 audio-driven haptics over USB 4-channel output.", _segDsHaptics);
                    AddRow(_ctrlListHost, "Haptics Gain", "Audio haptics strength boost in decibels.", _ddDsHapticsGain);
                    if (isNative) AddRow(_ctrlListHost, "DualSense Touchpad", "Capacitive swipes as D-pad, split left/right click, or off.", _segDsTouchpad);
                }
                AddRow(_ctrlListHost, "Mouse Sensitivity", "Camera look and aim speed.", _ddAimSens);
                if (isNative) AddRow(_ctrlListHost, "Stick Mouse Speed", "Mouse sensitivity on weapon wheel and right-stick hold.", _ddStickSens);
                AddRow(_ctrlListHost, "Invert Mouse Y", "Reverse vertical camera movement.", _tgInvertY);
                if (!isNative) AddRow(_ctrlListHost, "Invert Scroll Wheel", "Reverse mouse wheel scroll direction.", _tgWheelInvert);
                AddRow(_ctrlListHost, "Keyboard Driving", "Use WASD and Space to drive vehicles.", _tgKbDriving);
                AddRow(_ctrlListHost, "Camera Auto-Center", "Recenter camera behind vehicles automatically.", _segAutoCenter);
                if (isNative)
                {
                    AddRow(_ctrlListHost, "Sprint Mode", "Behavior of the optional Auto-Sprint Key below (tap, hold, or toggle).", _ddSprintMode);
                    AddRow(_ctrlListHost, "Scroll Weapon Switch", "Use mouse wheel to cycle weapons.", _tgWheelSwitch);
                    AddRow(_ctrlListHost, "Native PC Actions", "Enable dedicated PC keys (Headlights, Quick Throw, Shoulder Swap, Dive, Drive-By Aim).", _tgNativeActions);
                    AddRow(_ctrlListHost, "Auto Pad Layout", "Automatically map keys to match the game's active controller layout.", _tgAutoPadLayout);
                }

                string lastCat = "";
                foreach (KeybindDef def in KeybindManager.All)
                {
                    string iniKey = isNative ? def.NativeKey : def.ClassicKey;
                    string defVal = isNative ? def.NativeDefault : def.ClassicDefault;
                    if (string.IsNullOrEmpty(iniKey)) continue;

                    if (def.Category != lastCat)
                    {
                        lastCat = def.Category;
                        Label catLbl = new Label
                        {
                            Text = lastCat.ToUpperInvariant(),
                            Size = new Size(S(680), S(28)),
                            Padding = new Padding(S(14), S(10), 0, 0),
                            Font = UiFont.Semi(8.0f),
                            Tag = "brand_gold"
                        };
                        _ctrlListHost.Controls.Add(catLbl);
                    }

                    string curVal;
                    if (!ini.TryGetValue(iniKey, out curVal) || string.IsNullOrWhiteSpace(curVal))
                        curVal = defVal ?? "none";

                    bool isUnbound = string.IsNullOrWhiteSpace(curVal) || string.Equals(curVal, "none", StringComparison.OrdinalIgnoreCase);
                    AccentButton btnBind = new AccentButton(isUnbound ? "Unbound" : curVal) { Size = Z(156, 30), KeycapStyle = true, Tag = curVal, Enabled = kbmOn };
                    KeybindDef capDef = def;
                    string capLabel = def.Label;
                    bool capNative = isNative;
                    btnBind.Click += (s, e) =>
                    {
                        string rawCur = (btnBind.Tag as string) ?? "none";
                        using (KeyCaptureDialog dlg = new KeyCaptureDialog(capLabel, rawCur, capNative, _pal))
                        {
                            DialogResult dr = dlg.ShowDialog(this);
                            if (dr == DialogResult.OK && !string.IsNullOrEmpty(dlg.CapturedToken))
                            {
                                string tok = dlg.CapturedToken;
                                string saved = KeybindManager.SyncBindingToBoth(_larpRoot, capDef, tok, capNative);
                                btnBind.Tag = saved;
                                btnBind.Text = string.Equals(saved, "none", StringComparison.OrdinalIgnoreCase) ? "Unbound" : saved;
                                btnBind.Invalidate();
                                RefreshPlaySettingsSummary();
                            }
                            else if (dr == DialogResult.Retry && dlg.WantsManualText)
                            {
                                string manual = PromptCustomText("Edit Keybind — " + capLabel, "Enter one or more comma-separated keys (e.g. Shift, Enter or Mouse1 or none):", rawCur);
                                if (manual != null)
                                {
                                    string clean = string.IsNullOrWhiteSpace(manual) ? "none" : manual.Trim();
                                    string saved = KeybindManager.SyncBindingToBoth(_larpRoot, capDef, clean, capNative);
                                    btnBind.Tag = saved;
                                    btnBind.Text = string.Equals(saved, "none", StringComparison.OrdinalIgnoreCase) ? "Unbound" : saved;
                                    btnBind.Invalidate();
                                    RefreshPlaySettingsSummary();
                                }
                            }
                        }
                    };
                    btnBind.MouseUp += (s, e) =>
                    {
                        if (e.Button == MouseButtons.Right)
                        {
                            btnBind.Tag = "none";
                            btnBind.Text = "Unbound";
                            btnBind.Invalidate();
                            KeybindManager.SyncBindingToBoth(_larpRoot, capDef, "none", capNative);
                            RefreshPlaySettingsSummary();
                        }
                    };
                    AddRow(_ctrlListHost, def.Label, def.Description, btnBind);
                }
            }
            finally
            {
                _ctrlListHost.ResumeLayout(true);
                _loadingUi = false;
            }
            ResizeFlowChildren(_ctrlListHost);
            ApplyThemeRecursive(_ctrlListHost);
            RefreshPlaySettingsSummary();
        }

        private void BuildSubAdvanced()
        {
            _subAdv = new Panel { Dock = DockStyle.Fill, Visible = false };

            Panel bar = new Panel { Dock = DockStyle.Top, Height = S(78) };
            _txtAdvSearch = new TextBox { Location = P(0, 4), Size = Z(224, 28), BorderStyle = BorderStyle.FixedSingle, Font = UiFont.Text(9.0f) };
            _txtAdvSearch.HandleCreated += (s, e) => NativeApi.SetCueBanner(_txtAdvSearch, "Search settings...");
            _txtAdvSearch.TextChanged += (s, e) => FilterAdvanced();

            AccentButton bImport = new AccentButton("Import...") { Location = P(232, 2), Size = Z(84, 30) };
            AccentButton bExport = new AccentButton("Export...") { Location = P(322, 2), Size = Z(84, 30) };
            AccentButton bOpenIni = new AccentButton("Open INI") { Location = P(412, 2), Size = Z(82, 30) };
            AccentButton bRestore = new AccentButton("Restore") { Location = P(500, 2), Size = Z(78, 30) };
            AccentButton bReset = new AccentButton("Reset") { Location = P(584, 2), Size = Z(72, 30) };
            bImport.Click += (s, e) => ImportSettingsFromFile();
            bExport.Click += (s, e) => ExportSettingsToFile();
            bOpenIni.Click += (s, e) => OpenSettingsIniFile();
            bRestore.Click += (s, e) => { RestoreIniBackup(); UpdateVramMeter(); };
            bReset.Click += (s, e) => { ResetAllIniDefaults(); UpdateVramMeter(); };
            _toolTip.SetToolTip(bImport, "Import portable settings (.ini) or raw settings.ini (auto-backups current configs first).");
            _toolTip.SetToolTip(bExport, "Export portable graphics, launcher, and controls settings to a shareable .ini file.");
            _toolTip.SetToolTip(bOpenIni, "Open data\\7952987A\\settings.ini directly in your text editor.");
            _toolTip.SetToolTip(bRestore, "Restore settings.ini from the automatic launcher backup.");
            _toolTip.SetToolTip(bReset, "Reset all graphics and advanced INI values to default.");

            string[] cats = { "All", "Display", "Shadows", "Lighting", "World", "Textures", "Modified" };
            int cx = 0;
            foreach (string cat in cats)
            {
                string cap = cat;
                int bw = Math.Max(60, cat.Length * 7 + 20);
                AccentButton b = new AccentButton(cat) { Location = P(cx, 42), Size = Z(bw, 26), Primary = (cat == "All") };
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
            bar.Controls.AddRange(new Control[] { _txtAdvSearch, bImport, bExport, bOpenIni, bRestore, bReset });

            CardPanel card = MakeCard(false, S(380));
            card.Dock = DockStyle.Fill;
            card.Padding = new Padding(S(4));
            _advListHost = MakeRowsHost(card);

            AddRow(_advListHost, "Shader Optimizations", "Use curated Native shader optimizations.", _tgNativeShaderSwap, false, "native");
            AddRow(_advListHost, "Stream Budget", "Streaming memory cap (Auto adapts to your GPU).", _ddStreamBudget);
            AddRow(_advListHost, "Water Edge Fix", "Strict aliasing to reduce shoreline artifacts (uses extra VRAM).", _tgStrictAlias, false, "classic");
            AddRow(_advListHost, "Export AmericasM Config", "Write multiplayer host settings next to the launcher.", _btnExportAmericasM, false, "classic");

            _subAdv.Controls.Add(card);
            _subAdv.Controls.Add(bar);
        }

        private void BuildSubMods()
        {
            _subMods = new Panel { Dock = DockStyle.Fill, Visible = false };
            Panel bar = new Panel { Dock = DockStyle.Top, Height = S(64) };
            AccentButton bRefresh = new AccentButton("Refresh") { Location = P(0, 6), Size = Z(82, 30) };
            AccentButton bAddMod = new AccentButton("Add Mod") { Location = P(88, 6), Size = Z(88, 30) };
            AccentButton bOpen = new AccentButton("Open Folder") { Location = P(182, 6), Size = Z(100, 30) };
            _btnInstallKerosene = new AccentButton("Install Kerosene", true) { Location = P(288, 6), Size = Z(134, 30) };
            _lblModsSummary = new Label { Location = P(2, 41), Size = Z(520, 18), AutoEllipsis = true, Font = UiFont.Text(8.3f), Tag = "status_ok", Text = "Mods ready" };
            bRefresh.Click += (s, e) => RefreshModsList();
            bAddMod.Click += (s, e) => AddModFileDialog();
            bOpen.Click += (s, e) => { string d = Path.Combine(_larpRoot, "mods"); try { Directory.CreateDirectory(d); } catch { } OpenFolder(d); };
            _btnInstallKerosene.Click += (s, e) => StartKeroseneInstall(false);
            _toolTip.SetToolTip(_btnInstallKerosene, "Download and install ViceHook + Kerosene Mod Menu (F4 hotkey).");
            bar.Controls.AddRange(new Control[] { bRefresh, bAddMod, bOpen, _btnInstallKerosene, _lblModsSummary });

            CardPanel cfgCard = MakeCard(false, S(148));
            cfgCard.Dock = DockStyle.Top;
            cfgCard.Padding = new Padding(S(4));
            FlowLayoutPanel cfgFlp = MakeRowsHost(cfgCard);

            _tgModsEnabled = new ToggleSwitch(_dpi);
            _ddModHostName = new ModernDropdown(new[] { "Default", "larp.exe", "GTA6.exe", "Custom..." }, _dpi, 170);

            AddRow(cfgFlp, "Load Mods on Play", "Automatically load active mods when pressing Play.", _tgModsEnabled);
            AddRow(cfgFlp, "In-Game Trainer", "Show built-in trainer tab in the F10 menu.", _tgTrainer, false, "classic");
            AddRow(cfgFlp, "Host Process Name", "Optional process name override for legacy trainers.", _ddModHostName, false, "classic");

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
                List<string> errors = new List<string>();
                foreach (string src in ofd.FileNames)
                {
                    string name = Path.GetFileName(src);
                    if (string.IsNullOrEmpty(name)) continue;
                    try
                    {
                        string dst = Path.Combine(modsDir, name);
                        File.Copy(src, dst, true);
                        string disPath = dst + ".disabled";
                        if (File.Exists(disPath)) { try { File.Delete(disPath); } catch { } }
                        copied++;
                    }
                    catch (Exception ex)
                    {
                        errors.Add(name + ": " + ex.Message);
                    }
                }

                RefreshModsList();
                if (errors.Count > 0)
                {
                    StringBuilder sb = new StringBuilder();
                    if (copied > 0) sb.AppendLine("Added " + copied + " mod file(s) to mods\\.");
                    sb.AppendLine("Errors:\n" + string.Join("\n", errors.ToArray()));
                    MessageBox.Show(this, sb.ToString().Trim(), "AMER — Mods", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            }
        }

        private void RefreshModsList()
        {
            if (_modsListHost == null) return;
            _modsListHost.SuspendLayout();
            ClearAndDisposeControls(_modsListHost.Controls);
            string modsDir = Path.Combine(_larpRoot, "mods");
            try { Directory.CreateDirectory(modsDir); } catch { }

            List<ModEntry> mods = ModManager.ScanMods(modsDir);
            int enabledCount = mods.Count(m => m.IsEnabled);

            if (mods.Count == 0)
            {
                Label empty = new Label
                {
                    Text = "No .dll or .asi mods found in mods\\. Drop any .dll / .asi mods (e.g. ViceHook.dll + Kerosene.asi) into mods\\ and click Refresh.",
                    Size = Z(640, 44),
                    Padding = new Padding(S(10), S(12), S(10), 0),
                    Font = UiFont.Text(9.0f),
                    Tag = "muted"
                };
                _modsListHost.Controls.Add(empty);
            }
            else
            {
                foreach (ModEntry entry in mods)
                {
                    string kind = entry.IsAsi ? "ASI plugin" : "DLL mod";
                    string desc = entry.IsEnabled ? (kind + " · Active") : (kind + " · Disabled");
                    ToggleSwitch tg = new ToggleSwitch(_dpi)
                    {
                        Checked = entry.IsEnabled
                    };
                    string capName = entry.DisplayName;
                    tg.CheckedChanged += (s, e) =>
                    {
                        if (_loadingUi) return;
                        string err;
                        if (!ModManager.SetModEnabled(modsDir, capName, tg.Checked, out err))
                        {
                            MessageBox.Show(this, "Could not toggle " + capName + ":\n" + err + "\n\nMake sure the game is closed first.", "AMER — Mods", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                        }
                        RefreshModsList();
                    };
                    AddRow(_modsListHost, entry.DisplayName + (entry.IsEnabled ? "" : "  [OFF]"), desc, tg);
                }
            }

            if (_lblModsSummary != null)
            {
                _lblModsSummary.Text = string.Format("{0} active / {1} total in mods\\", enabledCount, mods.Count);
                _lblModsSummary.Tag = enabledCount > 0 ? "status_ok" : "muted";
                _lblModsSummary.ForeColor = enabledCount > 0 ? _pal.Ok : _pal.FgMuted;
            }

            if (_btnInstallKerosene != null)
            {
                _btnInstallKerosene.Text = HasKeroseneInstalled() ? "Update Kerosene" : "Install Kerosene";
                _btnInstallKerosene.Invalidate();
            }

            _modsListHost.ResumeLayout(true);
            ResizeFlowChildren(_modsListHost);
            ApplyThemeRecursive(_modsListHost);
            RefreshPlaySettingsSummary();
        }

        private bool HasKeroseneInstalled()
        {
            return ModManager.HasKeroseneInstalled(Path.Combine(_larpRoot, "mods"));
        }

        private int CountActiveModsInFolder()
        {
            return ModManager.CountActiveMods(Path.Combine(_larpRoot, "mods"));
        }

        private void OnPlayWithModsClicked()
        {
            if (_downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited)) return;

            string modsDir = Path.Combine(_larpRoot, "mods");
            if (ModManager.CountActiveMods(modsDir) > 0)
            {
                LaunchGame(false, true);
                return;
            }

            bool hasDisabledFiles = ModManager.HasAnyMods(modsDir);
            string msg = hasDisabledFiles
                ? "All mods in mods\\ are currently toggled OFF in Settings \u2192 Mods.\n\n" +
                  "Enable ViceHook + Kerosene Mod Menu and launch now?\n\n" +
                  "Yes = Enable Kerosene & Play\nNo = Open Settings \u2192 Mods\nCancel = Back"
                : "No mods are installed in mods\\ yet.\n\n" +
                  "Auto-install ViceHook + Kerosene Mod Menu from official GitHub (SHA-256 verified, F4 menu hotkey) and launch with mods?\n\n" +
                  "Yes = Auto-Install Kerosene & Play\nNo = Open Settings \u2192 Mods\nCancel = Back";

            DialogResult dr = MessageBox.Show(this, msg, "AMER \u2014 Play + Mods", MessageBoxButtons.YesNoCancel, MessageBoxIcon.Question);
            if (dr == DialogResult.Yes)
            {
                if (HasKeroseneInstalled())
                {
                    ModManager.EnsureKeroseneEnabled(modsDir);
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
                    res = KeroseneModInstaller.Install(_larpRoot, report);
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

                        ModManager.EnsureKeroseneEnabled(Path.Combine(_larpRoot, "mods"));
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
            SettingRowPanel row = new SettingRowPanel(def.Key, def.Category, def.Label, def.About, _dpi) { Width = S(580), Pal = _pal };
            row.RowFocused += (s, e) => UpdateInspector(row.TitleText, row.DescText, row.ImpactTag);
            if (string.Equals(def.EngineScope, "classic", StringComparison.OrdinalIgnoreCase)) _classicOnlyRows.Add(row);
            else if (string.Equals(def.EngineScope, "native", StringComparison.OrdinalIgnoreCase)) _nativeOnlyRows.Add(row);

            Action<string> persist = (val) =>
            {
                if (_loadingUi) return;
                GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), def.Key, val);
                RefreshPresetButtons();
                if (def.Key.Equals("texture_detail", StringComparison.OrdinalIgnoreCase))
                    SyncDockTextureDetail(val);
                if (def.Key.Equals("color_filter", StringComparison.OrdinalIgnoreCase))
                    SyncDockVisualFilter(val);
                if (def.Key.Equals("yellow_filter", StringComparison.OrdinalIgnoreCase))
                    SyncDockYellowFilter(val);
                if (def.Key.Equals("texture_detail", StringComparison.OrdinalIgnoreCase)
                    || def.Key.Equals("directional_shadow_quality", StringComparison.OrdinalIgnoreCase)
                    || def.Key.Equals("crowd_density", StringComparison.OrdinalIgnoreCase)
                    || def.Key.Equals("traffic_density", StringComparison.OrdinalIgnoreCase))
                    UpdateVramMeter();
                RefreshPlaySettingsSummary();
            };

            bool isDensity = def.Key.Equals("crowd_density", StringComparison.OrdinalIgnoreCase)
                || def.Key.Equals("traffic_density", StringComparison.OrdinalIgnoreCase);
            bool isYellowFilter = def.Key.Equals("yellow_filter", StringComparison.OrdinalIgnoreCase);
            bool isExplicitDropdown = def.Key.Equals("color_filter", StringComparison.OrdinalIgnoreCase)
                || def.Key.Equals("hud_placement", StringComparison.OrdinalIgnoreCase)
                || def.Key.Equals("language", StringComparison.OrdinalIgnoreCase);
            bool isShortSegmented = !isExplicitDropdown && !isDensity && !isYellowFilter
                && def.Choices != null && def.Choices.Length >= 2 && def.Choices.Length <= 5;

            if (isYellowFilter)
            {
                StepSlider sl = new StepSlider(YellowFilterSteps, _dpi, 252) { Pal = _pal };
                sl.SetIndexSilent(DefaultYellowFilterStep);
                sl.SelectedChanged += (s, e) =>
                {
                    int idx = sl.SelectedIndex;
                    string picked = sl.SelectedValue;
                    string iniVal = (idx == DefaultYellowFilterStep) ? "default" : picked;
                    row.IsModified = (idx != DefaultYellowFilterStep);
                    row.Invalidate();
                    persist(iniVal);
                };
                row.GetValue = () => sl.SelectedIndex == DefaultYellowFilterStep ? "default" : sl.SelectedValue;
                row.SetValue = (v) =>
                {
                    int idx = YellowFilterStepFromIni(v);
                    sl.SetIndexSilent(idx);
                    row.IsModified = (idx != DefaultYellowFilterStep);
                    row.Invalidate();
                };
                row.AttachControl(sl);
            }
            else if (isDensity)
            {
                ModernDropdown dd = new ModernDropdown(DensitySteps, _dpi, 150) { Pal = _pal };
                dd.SelectedValue = "100%";
                dd.SelectedChanged += (s, e) =>
                {
                    string picked = dd.SelectedValue;
                    string iniVal = (picked == "100%") ? "default" : picked;
                    row.IsModified = (iniVal != "default");
                    row.Invalidate();
                    persist(iniVal);
                };
                row.GetValue = () => dd.SelectedValue == "100%" ? "default" : dd.SelectedValue;
                row.SetValue = (v) =>
                {
                    int idx = DensityIndexFromIni(v);
                    dd.SelectedIndex = idx;
                    row.IsModified = (idx != 8);
                    row.Invalidate();
                };
                row.AttachControl(dd);
            }
            else if (isShortSegmented)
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
                ModernDropdown dd = new ModernDropdown(def.Choices, _dpi, 180) { Pal = _pal };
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
            if (_advListHost == null) return;
            string q = (_txtAdvSearch != null ? (_txtAdvSearch.Text ?? "") : "").Trim().ToLowerInvariant();
            _advListHost.SuspendLayout();
            foreach (Control c in _advListHost.Controls)
            {
                SettingRowPanel row = c as SettingRowPanel;
                if (row == null) continue;
                bool engineOk = IsRowAllowedForCurrentEngine(row);
                bool catOk = _advFilter == "All"
                    || (_advFilter == "Modified" && row.IsModified)
                    || string.Equals(row.Category, _advFilter, StringComparison.OrdinalIgnoreCase);
                bool txtOk = q.Length == 0
                    || row.TitleText.ToLowerInvariant().Contains(q)
                    || row.SettingKey.ToLowerInvariant().Contains(q)
                    || row.DescText.ToLowerInvariant().Contains(q);
                row.Visible = engineOk && catOk && txtOk;
            }
            _advListHost.ResumeLayout(true);
        }

        // ====================================================================
        // Page 4: LOGS (All / Action / Warning filter + Copy + Clear)
        // ====================================================================
        private bool MatchesLogFilter(string line)
        {
            if (_logFilter == "All") return true;
            if (_logFilter == "Warning")
                return line.IndexOf("warn", StringComparison.OrdinalIgnoreCase) >= 0
                    || line.IndexOf("err", StringComparison.OrdinalIgnoreCase) >= 0
                    || line.IndexOf("fail", StringComparison.OrdinalIgnoreCase) >= 0
                    || line.IndexOf("refus", StringComparison.OrdinalIgnoreCase) >= 0;
            // Action
            return line.IndexOf("launch", StringComparison.OrdinalIgnoreCase) >= 0
                || line.IndexOf("start", StringComparison.OrdinalIgnoreCase) >= 0
                || line.IndexOf("mod", StringComparison.OrdinalIgnoreCase) >= 0
                || line.IndexOf("preload", StringComparison.OrdinalIgnoreCase) >= 0
                || line.IndexOf("exit", StringComparison.OrdinalIgnoreCase) >= 0
                || line.IndexOf("fps", StringComparison.OrdinalIgnoreCase) >= 0;
        }

        private void RebuildLogConsoleText()
        {
            if (_txtConsole == null) return;
            StringBuilder sb = new StringBuilder();
            foreach (string l in _logHistory)
            {
                if (MatchesLogFilter(l)) sb.AppendLine(l);
            }
            _txtConsole.Text = sb.ToString();
            _txtConsole.SelectionStart = _txtConsole.TextLength;
            _txtConsole.ScrollToCaret();
        }

        private void SetLogFilter(string filter)
        {
            _logFilter = filter;
            if (_btnLogAll != null) { _btnLogAll.Primary = (filter == "All"); _btnLogAll.Invalidate(); }
            if (_btnLogAct != null) { _btnLogAct.Primary = (filter == "Action"); _btnLogAct.Invalidate(); }
            if (_btnLogWarn != null) { _btnLogWarn.Primary = (filter == "Warning"); _btnLogWarn.Invalidate(); }
            RebuildLogConsoleText();
        }

        private void BuildLogsPage()
        {
            _pageLogs = new Panel { Dock = DockStyle.Fill, Visible = false, Padding = new Padding(S(20), S(14), S(20), S(14)) };
            Panel bar = new Panel { Dock = DockStyle.Top, Height = S(44) };
            _btnLogAll = new AccentButton("All", true) { Location = P(0, 4), Size = Z(68, 30) };
            _btnLogAct = new AccentButton("Action") { Location = P(74, 4), Size = Z(78, 30) };
            _btnLogWarn = new AccentButton("Warning") { Location = P(158, 4), Size = Z(86, 30) };
            _btnLogAll.Click += (s, e) => SetLogFilter("All");
            _btnLogAct.Click += (s, e) => SetLogFilter("Action");
            _btnLogWarn.Click += (s, e) => SetLogFilter("Warning");

            AccentButton bCpy = new AccentButton("Copy") { Location = P(268, 4), Size = Z(76, 30) };
            AccentButton bClr = new AccentButton("Clear") { Location = P(350, 4), Size = Z(76, 30) };
            AccentButton bDir = new AccentButton("Open Folder") { Location = P(432, 4), Size = Z(104, 30) };
            bClr.Click += (s, e) => { _logHistory.Clear(); _txtConsole.Clear(); };
            bCpy.Click += (s, e) => { if (_txtConsole.TextLength > 0) Clipboard.SetText(_txtConsole.Text); };
            bDir.Click += (s, e) => OpenFolder(Path.Combine(_larpRoot, "logs"));
            bar.Controls.AddRange(new Control[] { _btnLogAll, _btnLogAct, _btnLogWarn, bCpy, bClr, bDir });

            _txtConsole = new TextBox
            {
                Dock = DockStyle.Fill, Multiline = true, ReadOnly = true, ScrollBars = ScrollBars.Vertical,
                WordWrap = false, BorderStyle = BorderStyle.FixedSingle, Font = UiFont.Mono(9.0f)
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

        private SettingRowPanel AddRow(FlowLayoutPanel host, string title, string desc, Control rightCtrl, bool compact = false, string engineScope = null)
        {
            SettingRowPanel row = new SettingRowPanel("", "", title, desc, _dpi, compact) { Width = S(580), Pal = _pal };
            row.RowFocused += (s, e) => UpdateInspector(row.TitleText, row.DescText, row.ImpactTag);
            row.AttachControl(rightCtrl);
            host.Controls.Add(row);
            if (string.Equals(engineScope, "classic", StringComparison.OrdinalIgnoreCase)) _classicOnlyRows.Add(row);
            else if (string.Equals(engineScope, "native", StringComparison.OrdinalIgnoreCase)) _nativeOnlyRows.Add(row);
            return row;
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
            if (name == "Settings") { UpdateVramMeter(); SwitchSettingsSub(_activeSettingsSub); }
            if (name == "Play") RefreshHeroCaptionAndTheme();
        }

        private void SwitchSettingsSub(string sub)
        {
            _activeSettingsSub = string.IsNullOrEmpty(sub) ? "gen" : sub;
            if (_subGen != null) _subGen.Visible = _activeSettingsSub == "gen";
            if (_subUp != null) _subUp.Visible = _activeSettingsSub == "up";
            if (_subGfx != null) _subGfx.Visible = _activeSettingsSub == "gfx";
            if (_subCtrl != null) _subCtrl.Visible = _activeSettingsSub == "ctrl";
            if (_activeSettingsSub == "ctrl" && _ctrlListHost != null) _ctrlListHost.AutoScrollPosition = Point.Empty;
            if (_subMods != null) _subMods.Visible = _activeSettingsSub == "mods";
            if (_subAdv != null) _subAdv.Visible = _activeSettingsSub == "adv";
            if (_tabGen != null) { _tabGen.Primary = _activeSettingsSub == "gen"; _tabGen.Invalidate(); }
            if (_tabUp != null) { _tabUp.Primary = _activeSettingsSub == "up"; _tabUp.Invalidate(); }
            if (_tabGfx != null) { _tabGfx.Primary = _activeSettingsSub == "gfx"; _tabGfx.Invalidate(); }
            if (_tabCtrl != null) { _tabCtrl.Primary = _activeSettingsSub == "ctrl"; _tabCtrl.Invalidate(); }
            if (_tabMods != null) { _tabMods.Primary = _activeSettingsSub == "mods"; _tabMods.Invalidate(); }
            if (_tabAdv != null) { _tabAdv.Primary = _activeSettingsSub == "adv"; _tabAdv.Invalidate(); }
        }

        private void ApplyTheme()
        {
            BackColor = _pal.Bg; ForeColor = _pal.Fg;
            _topBar.BackColor = _pal.BgElevated;
            _bottomBar.BackColor = Color.FromArgb(9, 10, 13);
            _contentHost.BackColor = _pal.Bg;
            _pagePlay.BackColor = _pal.Bg; _pageSetup.BackColor = _pal.Bg; _pageSettings.BackColor = _pal.Bg; _pageLogs.BackColor = _pal.Bg;
            NativeApi.SetTitleBarTheme(Handle, true);
            ApplyThemeRecursive(this);
            _topBar.Invalidate();
            _bottomBar.Invalidate();
            _brandLogoPanel.Invalidate();
            if (_heroStage != null) { _heroStage.Pal = _pal; _heroStage.ClassicMode = _pal.IsClassic; _heroStage.Invalidate(); }
            if (_btnKofi != null) { _btnKofi.Pal = _pal; _btnKofi.Invalidate(); }
            if (_btnFluxer != null) { _btnFluxer.Pal = _pal; _btnFluxer.Invalidate(); }
            if (_playSettingsHud != null) { _playSettingsHud.Pal = _pal; _playSettingsHud.Invalidate(); }
            if (_vramMeter != null) { _vramMeter.Pal = _pal; _vramMeter.Invalidate(); }
            if (_settingsTopBar != null) _settingsTopBar.Invalidate();
        }

        private void ApplyThemeRecursive(Control root)
        {
            foreach (Control c in root.Controls)
            {
                if (c is NavButton) { ((NavButton)c).Pal = _pal; c.Invalidate(); }
                else if (c is SettingsCategoryButton) { ((SettingsCategoryButton)c).Pal = _pal; c.Invalidate(); }
                else if (c is ProfileStopSlider) { ((ProfileStopSlider)c).Pal = _pal; c.Invalidate(); }
                else if (c is StepSlider) { ((StepSlider)c).Pal = _pal; c.Invalidate(); }
                else if (c is VramMeterPanel) { ((VramMeterPanel)c).Pal = _pal; c.Invalidate(); }
                else if (c is HeroStagePanel) { ((HeroStagePanel)c).Pal = _pal; c.Invalidate(); }
                else if (c is KofiSupportButton) { ((KofiSupportButton)c).Pal = _pal; c.Invalidate(); }
                else if (c is ActiveSettingsHudPanel) { ((ActiveSettingsHudPanel)c).Pal = _pal; c.Invalidate(); }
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
                    cp.BackColor = _pal.BgElevated;
                    cp.Invalidate();
                }
                else if (c is SettingRowPanel) { ((SettingRowPanel)c).Pal = _pal; c.BackColor = _pal.BgElevated; c.Invalidate(); }
                else if (c is TableLayoutPanel) { c.BackColor = _pal.Bg; }
                else if (c is TextBox) { c.BackColor = _pal.Surface; c.ForeColor = _pal.Fg; if (c.IsHandleCreated) NativeApi.SetDarkScrollbar(c.Handle, true); }
                else if (c is FlowLayoutPanel) { c.BackColor = (c.Parent is CardPanel) ? _pal.BgElevated : _pal.Bg; if (c.IsHandleCreated) NativeApi.SetDarkScrollbar(c.Handle, true); }
                else if (c is Label)
                {
                    string tag = c.Tag as string;
                    if (tag == "status_ok") c.ForeColor = _pal.Ok;
                    else if (tag == "status_warn") c.ForeColor = _pal.Warn;
                    else if (tag == "brand_gold") c.ForeColor = _pal.Accent;
                    else if (tag == "hero_title") { c.ForeColor = Color.FromArgb(245, 246, 248); c.BackColor = Color.Transparent; }
                    else if (tag == "hero_sub") { c.ForeColor = Color.FromArgb(212, 218, 230); c.BackColor = Color.Transparent; }
                    else if (tag == "dock_lbl") { c.ForeColor = Color.FromArgb(148, 156, 174); c.BackColor = Color.Transparent; }
                    else if (_mutedLabels.Contains((Label)c)) c.ForeColor = _pal.FgMuted;
                    else c.ForeColor = _pal.Fg;
                }
                else if (c is Panel && c != _topBar && c != _bottomBar && c != _brandLogoPanel)
                {
                    string ptag = c.Tag as string;
                    if (ptag == "strip_divider") { c.BackColor = _pal.Border; }
                    else if (ptag == "dock_div") { c.BackColor = Color.FromArgb(48, 54, 68); }
                    else if (ptag == "elevated_pane") { c.BackColor = _pal.BgElevated; }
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

        private void RefreshFgBackendItems()
        {
            string[] items = FgBackendItemsFor(_cfg.FrameGen);
            if (IsEffectiveNativePc())
                items = items.Where(x => !string.Equals(x, "ditto", StringComparison.OrdinalIgnoreCase)).ToArray();
            if (!items.Any(x => string.Equals(x, _cfg.FrameGenerator, StringComparison.OrdinalIgnoreCase)))
                _cfg.FrameGenerator = IsMultiFg(_cfg.FrameGen) ? (_gpu.IsNvidiaAdaOrNewer ? "dlss-mfg" : "mvfg") : "Auto";
            string selected = _cfg.FrameGenerator;
            if (_ddFgBackend != null)
            {
                _ddFgBackend.Items.Clear();
                _ddFgBackend.Items.AddRange(items);
                _ddFgBackend.SelectedValue = selected;
                _ddFgBackend.Invalidate();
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
            if (IsEffectiveNativePc()) return true;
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

        private void SyncRrControls()
        {
            bool canToggle = IsRtxHardwareCapable() && IsEffectiveRtOn();
            bool hasRrDll = HasDlssRrDll();
            bool rrOn = canToggle && hasRrDll && _cfg.DlssRr;
            string rrPreset = string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset;
            if (_tgDlssRr != null) { _tgDlssRr.Enabled = canToggle; _tgDlssRr.Checked = rrOn; }
            if (_ddRrPreset != null) { _ddRrPreset.Enabled = rrOn; _ddRrPreset.SelectedValue = rrPreset; }
            if (_dockRrToggle != null) { _dockRrToggle.Enabled = canToggle; _dockRrToggle.Checked = rrOn; }
            if (_dockRrPreset != null) { _dockRrPreset.Enabled = rrOn; _dockRrPreset.SelectedValue = rrPreset; }
            string rrTip = !IsRtxHardwareCapable()
                ? "Requires an NVIDIA RTX GPU."
                : (!IsEffectiveRtOn()
                    ? "Requires Ray Tracing ON."
                    : (hasRrDll
                        ? "DLSS Ray Reconstruction (uses extra VRAM on 6 GB GPUs)."
                        : "Optional download (~46 MB). Toggle ON to download."));
            if (_tgDlssRr != null) _toolTip.SetToolTip(_tgDlssRr, rrTip);
            if (_dockRrToggle != null) _toolTip.SetToolTip(_dockRrToggle, rrTip);
        }

        private void SyncRtControls()
        {
            bool rtOn = IsEffectiveRtOn();
            if (_tgRt != null) _tgRt.Checked = rtOn;
            SyncRrControls();
            RefreshHeroCaptionAndTheme();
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
                            "DLSS Ray Reconstruction requires nvngx_dlssd.dll (~46 MB).\n\nDownload it now?",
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
                if (_ddRrPreset != null) _ddRrPreset.SelectedValue = p;
                if (_dockRrPreset != null) _dockRrPreset.SelectedValue = p;
                RefreshGpuTileDesc();
            }
            finally { _loadingUi = false; }
            GameSettingsIni.SetSingleKey(GameSettingsIni.GetPath(_larpRoot), "rr_preset", p);
            SaveConfigSilent();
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

        private void RefreshGpuTileDesc()
        {
            RefreshHeroCaptionAndTheme();
            UpdateVramMeter();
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
                            "Hardware Ray Tracing requires an RTX 2000+ or Radeon RX 6000+ GPU.\n" +
                            "Detected GPU: " + _gpu.Name + ".",
                            "AMER — Ray Tracing", MessageBoxButtons.OK, MessageBoxIcon.Information);
                    }
                    else
                    {
                        _cfg.RayTracing = true;
                        if (RawBaseGpuMode() != "Standard")
                        {
                            _cfg.GpuMode = "Auto";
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
                if (_ddGpuMode != null) _ddGpuMode.SelectedValue = _cfg.GpuMode;
                if (_tgNativeShaderSwap != null) _tgNativeShaderSwap.Checked = _cfg.NativeShaderSwap;
                SyncRtControls();
                RefreshGpuTileDesc();
                if (fromUser && (_gpu.IsGtx16 || _gpu.IsLegacyNoMesh) && string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase))
                {
                    _cfg.Upscaler = "fsr";
                    if (_segUpscaler != null) _segUpscaler.SelectedValue = "fsr";
                }
            }
            finally { _loadingUi = false; }
            SaveConfigSilent();
            RefreshReadiness();
        }

        private void SyncFpsCapControl()
        {
            if (_ddFpsCap == null) return;
            bool prev = _loadingUi;
            _loadingUi = true;
            try
            {
                string cap = string.IsNullOrEmpty(_cfg.FpsCap) ? "60" : _cfg.FpsCap.Trim();
                if (string.Equals(cap, "Uncap", StringComparison.OrdinalIgnoreCase) || cap == "240" || cap == "144" || cap == "0")
                {
                    _cfg.FpsCap = "120";
                    _ddFpsCap.SelectedIndex = FpsCapValues.Length - 1;
                }
                else
                {
                    int idx = FindNearestNumericIndex(FpsCapValues, cap, 8);
                    _cfg.FpsCap = FpsCapValues[idx];
                    _ddFpsCap.SelectedIndex = idx;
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
                string res = ResolveEffectiveResolution();
                if (_ddRes != null) _ddRes.SelectedValue = res;
                SyncFpsCapControl();

                string effVramSync = EffectiveVramMode();
                if (_segVramMode != null) _segVramMode.SelectedValue = effVramSync;
                if (_dockVramSeg != null) _dockVramSeg.SelectedValue = effVramSync;
                if (_ddGpuMode != null) _ddGpuMode.SelectedValue = _cfg.GpuMode;
                if (_tgNativeShaderSwap != null) _tgNativeShaderSwap.Checked = _cfg.NativeShaderSwap;
                SyncRtControls();

                if (_ddScale != null) _ddScale.SelectedIndex = FindNearestNumericIndex(ScaleValues, _cfg.UpscalerScale, 4);
                if (_ddDlssPreset != null) _ddDlssPreset.SelectedValue = _cfg.DlssPreset;
                if (_segFgGen != null) _segFgGen.SelectedValue = (_cfg.FrameGen == "2x" || IsMultiFg(_cfg.FrameGen)) ? _cfg.FrameGen : "off";
                if (_segReflex != null) _segReflex.SelectedValue = _cfg.Reflex;
                if (_ddSharpening != null) _ddSharpening.SelectedValue = _cfg.Sharpening;

                if (_segForceAf != null) _segForceAf.SelectedValue = _cfg.ForceAf;
                if (_segAfterLaunch != null) _segAfterLaunch.SelectedValue = _cfg.AfterLaunch;
                if (_ddStreamBudget != null) _ddStreamBudget.SelectedValue = _cfg.StreamBudget;
                if (_tgSkipIntro != null) _tgSkipIntro.Checked = _cfg.SkipIntro;
                if (_tgDiscordRpc != null) _tgDiscordRpc.Checked = _cfg.DiscordRpc;
                if (_tgHdr != null) _tgHdr.Checked = _cfg.HdrOutput;
                if (_ddHdrPaperWhite != null) { _ddHdrPaperWhite.SelectedValue = _cfg.HdrPaperWhite; _ddHdrPaperWhite.Enabled = _cfg.HdrOutput; }
                if (_ddHdrMaxNits != null) { _ddHdrMaxNits.SelectedValue = _cfg.HdrMaxNits; _ddHdrMaxNits.Enabled = _cfg.HdrOutput; }
                if (_tgForce60 != null) _tgForce60.Checked = _cfg.Force60Hz;
                if (_tgNoTearing != null) _tgNoTearing.Checked = _cfg.NoTearing;
                if (_tgStretch != null) _tgStretch.Checked = _cfg.StretchAspect;
                if (_segPerfOverlay != null) _segPerfOverlay.SelectedValue = _cfg.PerfOverlay;
                if (_ddGameLang != null) _ddGameLang.SelectedValue = _cfg.GameLanguage;
                if (_ddMenuFpsCap != null) _ddMenuFpsCap.SelectedValue = _cfg.MenuFpsCap;
                if (_tgTrainer != null) _tgTrainer.Checked = _cfg.Trainer;
                if (_tgStrictAlias != null) _tgStrictAlias.Checked = _cfg.StrictTiledAlias;
                if (_tgUltimateEd != null) _tgUltimateEd.Checked = _cfg.UltimateEdition;
                if (_tgViceCityPack != null) _tgViceCityPack.Checked = _cfg.ViceCityPack;
                if (_tgModsEnabled != null) _tgModsEnabled.Checked = _cfg.ModsEnabled;
                if (_ddModHostName != null)
                {
                    string hn = string.IsNullOrWhiteSpace(_cfg.ModHostName) ? "Default" : _cfg.ModHostName.Trim();
                    _ddModHostName.SelectedValue = hn;
                }

                if (_segPrompts != null) _segPrompts.SelectedValue = _cfg.Prompts;
                if (_tgDualSense != null) _tgDualSense.Checked = _cfg.DualSense;

                SyncEngineSpecificControls();
                SyncProfileAndTuningUi();
                bool isNative = IsEffectiveNativePc();
                if (_dockEngineSeg != null) _dockEngineSeg.SelectedValue = isNative ? "Native" : "Classic";
                if (_segEngine != null) _segEngine.SelectedValue = isNative ? "Native" : "Classic";
            }
            finally { _loadingUi = false; }
            RefreshHeroCaptionAndTheme();
            UpdateVramMeter();
        }

        private static string NormalizeFilterName(string raw)
        {
            if (string.IsNullOrEmpty(raw)) return "Next-Gen";
            string t = raw.Trim();
            if (t.Equals("default", StringComparison.OrdinalIgnoreCase)) return "Next-Gen";
            if (t.Equals("off", StringComparison.OrdinalIgnoreCase) || t.Equals("original", StringComparison.OrdinalIgnoreCase) || t == "0") return "Off";
            if (t.Equals("vice_35mm", StringComparison.OrdinalIgnoreCase) || t.Equals("vice", StringComparison.OrdinalIgnoreCase) || t == "1") return "Vice";
            if (t.Equals("miami_noir", StringComparison.OrdinalIgnoreCase) || t.Equals("noir", StringComparison.OrdinalIgnoreCase) || t == "2") return "Noir";
            if (t.Equals("golden_coast", StringComparison.OrdinalIgnoreCase) || t.Equals("sunset", StringComparison.OrdinalIgnoreCase) || t == "3") return "Sunset";
            if (t.Equals("bleach_bypass", StringComparison.OrdinalIgnoreCase) || t.Equals("bleach", StringComparison.OrdinalIgnoreCase) || t == "4") return "Bleach";
            if (t.Equals("clean_realistic", StringComparison.OrdinalIgnoreCase) || t.Equals("clean", StringComparison.OrdinalIgnoreCase) || t.Equals("natural", StringComparison.OrdinalIgnoreCase) || t == "5") return "Natural";
            if (t.Equals("tokyo_midnight", StringComparison.OrdinalIgnoreCase) || t.Equals("neon", StringComparison.OrdinalIgnoreCase) || t == "6") return "Neon";
            if (t.Equals("analog_gold", StringComparison.OrdinalIgnoreCase) || t.Equals("gold", StringComparison.OrdinalIgnoreCase) || t == "7") return "Gold";
            if (t.Equals("next-gen", StringComparison.OrdinalIgnoreCase) || t.Equals("nextgen", StringComparison.OrdinalIgnoreCase) || t.Equals("next_gen", StringComparison.OrdinalIgnoreCase) || t == "8") return "Next-Gen";
            return "Next-Gen";
        }

        private void LoadIniRows(bool syncBackToConfig = false)
        {
            bool cfgChanged = false;
            Dictionary<string, string> map = GameSettingsIni.Load(GameSettingsIni.GetPath(_larpRoot));
            _loadingUi = true;
            try
            {
                foreach (SettingRowPanel row in _iniRows)
                {
                    string v;
                    string rawVal = map.TryGetValue(row.SettingKey, out v) ? v : "default";
                    if (row.SettingKey.Equals("color_filter", StringComparison.OrdinalIgnoreCase) && !rawVal.Equals("default", StringComparison.OrdinalIgnoreCase))
                        rawVal = NormalizeFilterName(rawVal);
                    row.SetValue(rawVal);
                }

                string rrIniVal;
                if (map.TryGetValue("ray_reconstruction", out rrIniVal) && !string.IsNullOrEmpty(rrIniVal))
                {
                    bool iniRrOn = rrIniVal.Equals("on", StringComparison.OrdinalIgnoreCase) || rrIniVal == "1" || rrIniVal.Equals("true", StringComparison.OrdinalIgnoreCase);
                    if (_cfg.DlssRr != iniRrOn) { _cfg.DlssRr = iniRrOn; cfgChanged = true; }
                }
                string rrPreIni;
                if (map.TryGetValue("rr_preset", out rrPreIni) && !string.IsNullOrEmpty(rrPreIni))
                {
                    string up = rrPreIni.Trim().ToUpperInvariant();
                    if ((up == "D" || up == "E" || up == "F") && _cfg.DlssRrPreset != up) { _cfg.DlssRrPreset = up; cfgChanged = true; }
                }
                string texIniVal;
                SyncDockTextureDetail(map.TryGetValue("texture_detail", out texIniVal) ? texIniVal : "default");
                string visIniVal;
                SyncDockVisualFilter(map.TryGetValue("color_filter", out visIniVal) ? visIniVal : "default");
                string yelIniVal;
                SyncDockYellowFilter(map.TryGetValue("yellow_filter", out yelIniVal) ? yelIniVal : "default");

                if (syncBackToConfig)
                {
                    bool isNative = IsEffectiveNativePc();
                    Dictionary<string, string> menuMap = GameSettingsIni.LoadMenuStyle(_larpRoot);

                    string sVal;
                    string normRes;
                    if (map.TryGetValue("resolution", out sVal) && TryParseResolution(sVal, out normRes))
                    {
                        if (!string.Equals(_cfg.Resolution, normRes, StringComparison.OrdinalIgnoreCase)) { _cfg.Resolution = normRes; cfgChanged = true; }
                    }
                    if (map.TryGetValue("frame_rate", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        int fpsVal;
                        if (int.TryParse(sVal.Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out fpsVal))
                        {
                            int idx = FindNearestNumericIndex(FpsCapValues, Math.Max(15, Math.Min(120, fpsVal)).ToString(CultureInfo.InvariantCulture), 8);
                            if (!string.Equals(_cfg.FpsCap, FpsCapValues[idx], StringComparison.OrdinalIgnoreCase)) { _cfg.FpsCap = FpsCapValues[idx]; cfgChanged = true; }
                        }
                    }
                    string dmVal = null;
                    if (isNative) map.TryGetValue("display_mode", out dmVal);
                    if (string.IsNullOrWhiteSpace(dmVal)) menuMap.TryGetValue("display_mode", out dmVal);
                    if (!string.IsNullOrWhiteSpace(dmVal))
                    {
                        string dm = dmVal.Trim().ToLowerInvariant();
                        if ((dm == "borderless" || dm == "windowed" || dm == "fullscreen") && !string.Equals(_cfg.DisplayMode, dm, StringComparison.OrdinalIgnoreCase))
                        { _cfg.DisplayMode = dm; cfgChanged = true; }
                    }
                    if (isNative && map.TryGetValue("live_vsync", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        string lv = sVal.Trim().ToLowerInvariant();
                        bool wantVsync = lv == "1" || lv == "on" || lv == "true" || lv == "half" || lv == "2";
                        if (_cfg.NoTearing != wantVsync) { _cfg.NoTearing = wantVsync; cfgChanged = true; }
                    }
                    if (map.TryGetValue("upscaler", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        string up = sVal.Trim().ToLowerInvariant();
                        if ((up == "dlss" || up == "fsr" || up == "xess" || up == "dittosr" || up == "off") && !string.Equals(_cfg.Upscaler, up, StringComparison.OrdinalIgnoreCase))
                        { _cfg.Upscaler = up; cfgChanged = true; }
                    }
                    if (map.TryGetValue("upscaler_mode", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        string sc = GameSettingsIni.ModeNameToScale(sVal);
                        if (!string.IsNullOrEmpty(sc) && !string.Equals(_cfg.UpscalerScale, sc, StringComparison.OrdinalIgnoreCase))
                        { _cfg.UpscalerScale = sc; cfgChanged = true; }
                    }
                    if (!isNative && map.TryGetValue("upscaler_sharpening", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        string sh = sVal.Trim().ToLowerInvariant();
                        if (sh == "0" || sh == "0.0") sh = "off";
                        if (!string.Equals(_cfg.Sharpening, sh, StringComparison.OrdinalIgnoreCase))
                        { _cfg.Sharpening = sh; cfgChanged = true; }
                    }
                    if (map.TryGetValue("frame_generation", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        string fg = sVal.Trim().ToLowerInvariant();
                        if (fg == "off" || fg == "2x" || fg == "3x" || fg == "4x" || fg == "5x" || fg == "6x")
                        {
                            if (!string.Equals(_cfg.FrameGen, fg, StringComparison.OrdinalIgnoreCase)) { _cfg.FrameGen = fg; cfgChanged = true; }
                        }
                    }
                    if (map.TryGetValue("frame_generator", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        string gen = sVal.Trim().ToLowerInvariant();
                        if (gen == "dlss" && IsMultiFg(_cfg.FrameGen)) gen = "dlss-mfg";
                        if (gen == "dlss" || gen == "dlss-mfg" || gen == "xess" || gen == "fsr" || gen == "mvfg" || gen == "ditto")
                        {
                            if (!string.Equals(_cfg.FrameGenerator, gen, StringComparison.OrdinalIgnoreCase) && !string.Equals(_cfg.FrameGenerator, "Auto", StringComparison.OrdinalIgnoreCase))
                            { _cfg.FrameGenerator = gen; cfgChanged = true; }
                        }
                    }
                    if (map.TryGetValue("reflex", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        string rf = sVal.Trim().ToLowerInvariant();
                        if ((rf == "off" || rf == "on" || rf == "boost") && !string.Equals(_cfg.Reflex, "Auto", StringComparison.OrdinalIgnoreCase) && !string.Equals(_cfg.Reflex, rf, StringComparison.OrdinalIgnoreCase))
                        { _cfg.Reflex = rf; cfgChanged = true; }
                    }
                    if (!isNative && menuMap.TryGetValue("prompts", out sVal) && !string.IsNullOrWhiteSpace(sVal))
                    {
                        string pr = sVal.Trim().ToLowerInvariant();
                        if ((pr == "auto" || pr == "keys" || pr == "xbox" || pr == "playstation") && !string.Equals(_cfg.Prompts, pr, StringComparison.OrdinalIgnoreCase))
                        { _cfg.Prompts = pr; cfgChanged = true; }
                    }
                }

                SyncRrControls();
                RefreshGpuTileDesc();
                RefreshPresetButtons(map);
                RefreshPlaySettingsSummary(map);
            }
            finally { _loadingUi = false; }

            if (syncBackToConfig && cfgChanged)
            {
                PopulateControls();
                SaveConfigSilent();
            }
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

        private void OpenSettingsIniFile()
        {
            string ini = GameSettingsIni.GetPath(_larpRoot);
            try
            {
                if (!File.Exists(ini)) GameSettingsIni.Save(ini, new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase));
                Process.Start(new ProcessStartInfo(ini) { UseShellExecute = true });
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, "Could not open settings.ini:\n" + ex.Message, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private void ExportSettingsToFile()
        {
            using (SaveFileDialog sfd = new SaveFileDialog())
            {
                sfd.Title = "Export AMER Settings";
                sfd.Filter = "AMER Settings (*.ini)|*.ini|All files (*.*)|*.*";
                sfd.FileName = SettingsShareManager.DefaultFileName;
                sfd.InitialDirectory = _larpRoot;
                if (sfd.ShowDialog(this) != DialogResult.OK) return;
                try
                {
                    string content = SettingsShareManager.RenderExport(_larpRoot, _cfg, IsEffectiveNativePc());
                    File.WriteAllText(sfd.FileName, content, new UTF8Encoding(false));
                    _lblHeroStatus.Text = "Exported portable settings to " + Path.GetFileName(sfd.FileName);
                    MessageBox.Show(this,
                        "Settings exported successfully to:\n" + sfd.FileName + "\n\nMachine-specific paths and VRAM budgets were excluded so this file is safe to share or move to another PC.",
                        "AMER — Export Settings", MessageBoxButtons.OK, MessageBoxIcon.Information);
                }
                catch (Exception ex)
                {
                    MessageBox.Show(this, "Failed to export settings:\n" + ex.Message, "AMER — Export Settings", MessageBoxButtons.OK, MessageBoxIcon.Error);
                }
            }
        }

        private void ImportSettingsFromFile()
        {
            using (OpenFileDialog ofd = new OpenFileDialog())
            {
                ofd.Title = "Import AMER Settings (.ini)";
                ofd.Filter = "INI Settings (*.ini)|*.ini|All files (*.*)|*.*";
                ofd.InitialDirectory = _larpRoot;
                if (ofd.ShowDialog(this) != DialogResult.OK) return;
                try
                {
                    SettingsShareManager.ImportReport rep = SettingsShareManager.ApplyImport(ofd.FileName, _larpRoot, _configPath, _cfg, IsEffectiveNativePc());
                    _cfg = LauncherConfig.Load(_configPath, _gpu, _nativeRes);
                    _cfg.ConfigSchemaVersion = LauncherConfig.CurrentConfigSchemaVersion;
                    SaveConfigSilent();
                    PopulateControls();
                    LoadIniRows();
                    RefreshKeybindEditor();
                    UpdateVramMeter();
                    RefreshPlaySettingsSummary();
                    RefreshReadiness();
                    string skipNote = rep.SkippedCount > 0 ? string.Format("\nSkipped (unknown or machine-specific): {0}", rep.SkippedCount) : "";
                    _lblHeroStatus.Text = "Imported settings from " + Path.GetFileName(ofd.FileName);
                    MessageBox.Show(this,
                        string.Format("Settings imported successfully!\n\nGraphics / Engine INI: {0}\nLauncher options: {1}\nControls / Keybinds: {2}{3}\n\nYour previous configs were backed up (*.before-import-{4}.bak).",
                            rep.SettingsCount, rep.LauncherCount, rep.ControlsCount, skipNote, rep.BackupStamp),
                        "AMER — Import Settings", MessageBoxButtons.OK, MessageBoxIcon.Information);
                }
                catch (Exception ex)
                {
                    MessageBox.Show(this, "Failed to import settings:\n" + ex.Message, "AMER — Import Settings", MessageBoxButtons.OK, MessageBoxIcon.Error);
                }
            }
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
            RefreshHeroCaptionAndTheme();
            UpdateVramMeter();

            bool isNativePc = IsEffectiveNativePc();
            string effMode = EffectiveGpuMode();
            bool isLegacyBin = !isNativePc && effMode != "Standard";
            string larpExe = isNativePc
                ? ResolveNativeExe(_larpRoot)
                : (isLegacyBin ? Path.Combine(_larpRoot, @"bin\legacy\larp-legacy.exe") : ResolveStandardExe(_larpRoot));
            bool hasExe = isNativePc ? HasNativeEngine(_larpRoot) : File.Exists(larpExe);
            bool hasMeshemu = isNativePc || effMode != "Legacy" || File.Exists(Path.Combine(_larpRoot, @"bin\legacy\meshemu\d3d12.dll"));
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
            bool nativeReady = HasNativeEngine(_larpRoot);
            bool nativeCanSetup = NeedsNativeSetup(_larpRoot);
            if (_lblNativeSetupVal != null)
                _lblNativeSetupVal.Text = nativeReady ? "Ready (OK)" : (nativeCanSetup ? "Setup needed" : "Unavailable");
            if (_btnNativeSetup != null)
            {
                _btnNativeSetup.Text = nativeReady ? "Rebuild Native" : "Setup Native PC";
                _btnNativeSetup.Enabled = !_downloadingRuntimes && (HasNativeRuntimeTools(_larpRoot));
            }
            SetSetupStatusTag(_lblNativeSetupVal, nativeReady ? (bool?)false : (nativeCanSetup ? (bool?)true : null));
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
                _toolTip.SetToolTip(_lblNvHeapVal, !string.IsNullOrEmpty(_nvShaderHeapMissingExes)
                    ? "Needs 1024+ MiB shader heap: " + _nvShaderHeapMissingExes
                    : "NVIDIA Shader Heap checked across installed AMER engines (Classic & Native PC).");
            }
            if (_lblNvDriverVal != null)
            {
                if (!_gpu.IsNvidia) _lblNvDriverVal.Text = "N/A";
                else if (string.IsNullOrEmpty(_gpu.DriverVersion)) _lblNvDriverVal.Text = "Unknown";
                else if (_gpu.IsNvidia621Driver) _lblNvDriverVal.Text = _gpu.DriverVersion + " (Unstable)";
                else _lblNvDriverVal.Text = _gpu.DriverVersion + " (OK)";
                _toolTip.SetToolTip(_lblNvDriverVal, _gpu.IsNvidia621Driver
                    ? "NVIDIA 621.x drivers are unstable and may affect performance and cause bugs. Rollback to 617.42 or 616.92."
                    : "Detected NVIDIA driver version. Recommended: 616.92 or 617.42.");
            }
            if (_lblSavesVal != null)
                _lblSavesVal.Text = HasAnyFile(Path.Combine(_larpRoot, @"data\7952987A\saves")) ? "Saves present" : "Empty";
            string cacheSubDir = isNativePc ? @"cache\native" : (isLegacyBin ? @"cache\legacy" : "cache");
            bool warmCache = HasWarmPipelineCache(cacheSubDir);
            bool needsPreload = isNativePc
                ? (hasExe && !warmCache)
                : (hasExe && (!warmCache || HasNeedsPreloadFlag(cacheSubDir) || NeedsExePreload(larpExe, cacheSubDir)));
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

            string fgBack = isNativePc ? EffectiveNativeFgBackend() : EffectiveFgBackend();
            bool needDlss = isNativePc
                ? (EffectiveNativeUpscaler() == "dlss" && !hasDlss)
                : (string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase) && !hasDlss);
            bool needFsr = ((isNativePc && fgBack == "fsr") || (!isNativePc && (string.Equals(_cfg.Upscaler, "fsr", StringComparison.OrdinalIgnoreCase) || fgBack == "fsr"))) && !hasFsr;
            bool needMfg = fgBack == "dlss-mfg" && NeedsExternalMfg() && !hasMfg;
            bool needFgDll = (fgBack == "dlss" || fgBack == "dlss-mfg") && (!hasDlssFg || (isNativePc && !hasStreamline) || (fgBack == "dlss-mfg" && NeedsExternalMfg() && !hasStreamline));
            bool needXess = !isNativePc && string.Equals(_cfg.Upscaler, "xess", StringComparison.OrdinalIgnoreCase) && !hasXess;
            bool needXessFg = string.Equals(fgBack, "xess", StringComparison.OrdinalIgnoreCase) && !hasXessFg;
            UpdateVramMeter();
            bool needNvHeap = _gpu.IsNvidia && _nvShaderHeapMb.HasValue && _nvShaderHeapMb.Value < 1024;
            bool warnNvDriver = _gpu.IsNvidia621Driver;
            bool overVramBudget = _estimatedVramGb > _wddmBudgetGb + 0.05;

            List<string> issueNames = new List<string>();
            if (!hasGame) issueNames.Add("Game Folder");
            if (needDlss || needFsr || needFgDll || needXess || needXessFg || needMfg)
                issueNames.Add(needDlss ? "DLSS Files" : (needMfg ? "MFG Unlocker" : (needFgDll ? "DLSS FG Files" : (needFsr ? "FSR Files" : "XeSS Files"))));
            if (!hasGpuPref) issueNames.Add("High-Perf GPU");
            if (needNvHeap) issueNames.Add("NVIDIA Shader Heap");
            if (warnNvDriver) issueNames.Add("NVIDIA Driver " + _gpu.DriverVersion);
            if (pfMissing || pfLowCommit) issueNames.Add("Windows Pagefile");
            if (lowDiskCrit) issueNames.Add("Low Disk Space");
            if (needsPreload) issueNames.Add("Compile Shaders");
            int issues = issueNames.Count;

            SetSetupStatusTag(_lblGameDirVal, !hasGame);
            SetSetupStatusTag(_lblUpscalerRuntimeState, needDlss || needFsr || needFgDll || needXess || needXessFg);
            SetSetupStatusTag(_lblMfgVal, needMfg ? (bool?)true : (hasMfg ? (bool?)false : null));
            SetSetupStatusTag(_lblGpuPrefVal, !hasGpuPref);
            SetSetupStatusTag(_lblNvHeapVal, _gpu.IsNvidia && _nvShaderHeapMb.HasValue ? (bool?)needNvHeap : null);
            SetSetupStatusTag(_lblNvDriverVal, _gpu.IsNvidia && !string.IsNullOrEmpty(_gpu.DriverVersion) ? (bool?)warnNvDriver : null);
            SetSetupStatusTag(_lblPagefileVal, pfMissing || pfLowCommit);
            SetSetupStatusTag(_lblDiskVal, (lowDiskCrit || lowDiskSubopt) ? (bool?)true : (bool?)false);
            SetSetupStatusTag(_lblCacheVal, hasExe ? (bool?)needsPreload : null);

            if (_navSetup != null && _navSetup.BadgeCount != issues) { _navSetup.BadgeCount = issues; _navSetup.Invalidate(); }
            if (_lblSetupSummary != null)
                _lblSetupSummary.Text = issues == 0
                    ? "Everything is ready to play."
                    : string.Format("{0} item(s) need attention: {1}.", issues, string.Join(", ", issueNames));
            if (_btnFixAllSetup != null) _btnFixAllSetup.Enabled = issues > 0 && !_downloadingRuntimes;

            string tipText = issues == 0
                ? "All setup checks passed."
                : "Needs attention:\n- " + string.Join("\n- ", issueNames);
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

            _missingAction = "";
            if (!hasGame) { _missingAction = "game"; _btnMissingFix.Text = "Select Game Folder"; }
            else if (isNativePc && nativeCanSetup) { _missingAction = "native_setup"; _btnMissingFix.Text = "Setup Native PC"; }
            else if (needDlss) { _missingAction = "dlss"; _btnMissingFix.Text = "Download DLSS"; }
            else if (needFsr) { _missingAction = "fsr"; _btnMissingFix.Text = "Download FSR"; }
            else if (needXess || needXessFg) { _missingAction = "xess"; _btnMissingFix.Text = "Download XeSS"; }
            else if (needMfg) { _missingAction = "mfg_unlocker"; _btnMissingFix.Text = "Download MFG Unlocker"; }
            else if (needFgDll) { _missingAction = "dlss_fg"; _btnMissingFix.Text = "Download DLSS FG"; }
            else if (pfMissing) { _missingAction = "pagefile_missing"; _btnMissingFix.Text = "Fix Pagefile"; }
            else if (needNvHeap) { _missingAction = "nv_heap"; _btnMissingFix.Text = "Fix Shader Heap"; }
            else if (pfLowCommit) { _missingAction = "pagefile_low"; _btnMissingFix.Text = "Fix Pagefile"; }
            else if (!hasGpuPref) { _missingAction = "gpu_pref"; _btnMissingFix.Text = "Set High-Perf GPU"; }
            else if (lowDiskCrit) { _missingAction = "disk_low"; _btnMissingFix.Text = "Clean Disk Space"; }
            else if (warnNvDriver) { _missingAction = "nv_driver"; _btnMissingFix.Text = "Driver Info"; }
            else if (overVramBudget) { _missingAction = "over_vram"; _btnMissingFix.Text = "Open Settings"; }
            else if (needsPreload) { _missingAction = "preload"; }

            bool busy = _downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited);
            _btnMissingFix.Visible = !busy && !string.IsNullOrEmpty(_missingAction) && _missingAction != "preload";

            if (busy) return;
            if (!hasExe) _lblHeroStatus.Text = "Missing " + (isNativePc ? @"bin\native\AmerHustler.exe" : (isLegacyBin ? @"bin\legacy\larp-legacy.exe" : @"bin\AmerAsli.exe"));
            else if (!hasMeshemu) _lblHeroStatus.Text = "Missing Legacy compatibility file in bin\\legacy\\meshemu.";
            else if (_missingAction == "game") _lblHeroStatus.Text = "Select your GTA VI game folder to get started.";
            else if (_missingAction == "native_setup") _lblHeroStatus.Text = "Native PC needs a one-time local setup \u2014 click Setup Native PC.";
            else if (_missingAction == "dlss") _lblHeroStatus.Text = "DLSS files missing \u2014 click Download DLSS.";
            else if (_missingAction == "fsr") _lblHeroStatus.Text = "FSR files missing \u2014 click Download FSR.";
            else if (_missingAction == "xess") _lblHeroStatus.Text = "XeSS files missing \u2014 click Download XeSS.";
            else if (_missingAction == "mfg_unlocker") _lblHeroStatus.Text = "Download MFG Unlocker to use DLSS Multi-Frame Gen.";
            else if (_missingAction == "dlss_fg") _lblHeroStatus.Text = "Frame Gen files missing \u2014 click " + _btnMissingFix.Text + ".";
            else if (_missingAction == "pagefile_missing" || _missingAction == "pagefile_low") _lblHeroStatus.Text = pfHeroMsg;
            else if (_missingAction == "nv_heap")
                _lblHeroStatus.Text = string.IsNullOrEmpty(_nvShaderHeapMissingExes)
                    ? "NVIDIA Shader Cache limit is low \u2014 click Fix Shader Heap."
                    : "NVIDIA Shader Cache limit is low (" + _nvShaderHeapMissingExes + ") \u2014 click Fix Shader Heap.";
            else if (_missingAction == "nv_driver")
                _lblHeroStatus.Text = "NVIDIA Driver " + _gpu.DriverVersion + " has known bugs/crashes \u2014 rollback to 617.42 or 616.92.";
            else if (_missingAction == "over_vram")
                _lblHeroStatus.Text = string.Format(CultureInfo.InvariantCulture,
                    "Settings exceed GPU VRAM budget (~{0:F1} / {1:F1} GB) \u2014 lower resolution/upscaler or use Classic No-RT.",
                    _estimatedVramGb, _wddmBudgetGb);
            else if (_missingAction == "gpu_pref") _lblHeroStatus.Text = "High-Performance GPU is not set \u2014 click Set High-Perf GPU.";
            else if (_missingAction == "disk_low")
                _lblHeroStatus.Text = string.Format(CultureInfo.InvariantCulture, "Drive {0} is low ({1:F1} GB free). Free 10+ GB for smoother loading.", rootDriveLabel, freeDiskExact);
            else if (_missingAction == "preload")
                _lblHeroStatus.Text = warmCache
                    ? "Update detected \u2014 click Compile Shaders before playing."
                    : "Shaders not compiled yet \u2014 click Compile Shaders before playing.";
            else if (_pendingUpdate != null) _lblHeroStatus.Text = "Update available: AMER " + _pendingUpdate.TagName + ".";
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
            string nativeExe = ResolveNativeExe(_larpRoot);
            string larpExe = ResolveStandardExe(_larpRoot);
            string legacyExe = Path.Combine(_larpRoot, @"bin\legacy\larp-legacy.exe");
            bool hasGame = !string.IsNullOrEmpty(_gameDir) && File.Exists(Path.Combine(_gameDir, "game_scarlett_master.exe"));
            if (!hasGame) { BrowseGameFolder(); return; }
            if (File.Exists(nativeExe) && !HasHighPerfGpuPref(nativeExe)) EnsureHighPerfGpuSilent(nativeExe);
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
            if (_missingAction == "native_setup") { StartNativePcSetup(); return; }
            if (_missingAction == "dlss") { PromptAndDownloadDlss(); return; }
            if (_missingAction == "mfg_unlocker") { StartRuntimeDownload(!HasDlssCore(), !HasDlssFg() || !HasStreamline(), false, false, true); return; }
            if (_missingAction == "dlss_fg") { string effBack = IsEffectiveNativePc() ? EffectiveNativeFgBackend() : EffectiveFgBackend(); StartRuntimeDownload(!HasDlssCore(), true, false, false, effBack == "dlss-mfg" && NeedsExternalMfg() && !HasExternalMfgDll()); return; }
            if (_missingAction == "fsr") { StartRuntimeDownload(false, false, true, false); return; }
            if (_missingAction == "xess") { StartRuntimeDownload(false, false, false, true); return; }
            if (_missingAction == "nv_heap") { ApplyNvShaderHeap(); return; }
            if (_missingAction == "nv_driver") { ShowNvDriverInfoDialog(); return; }
            if (_missingAction == "over_vram") { SwitchPage("Settings"); SwitchSettingsSub("up"); return; }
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

        private static bool IsResolutionAbove720p(string res, Size nativeRes)
        {
            int w = nativeRes.Width;
            int h = nativeRes.Height;
            if (!string.IsNullOrWhiteSpace(res) && !string.Equals(res.Trim(), "Auto", StringComparison.OrdinalIgnoreCase))
            {
                string[] parts = res.Trim().ToLowerInvariant().Split('x');
                int pw, ph;
                if (parts.Length == 2
                    && int.TryParse(parts[0].Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out pw)
                    && int.TryParse(parts[1].Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out ph)
                    && pw > 0 && ph > 0)
                {
                    w = pw;
                    h = ph;
                }
            }
            return w > 1280 || h > 720;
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
            updates["mirror_quality"] = enable ? "low" : "default";
            updates["bvh_quality"] = enable ? "low" : "default";
            updates["rt_lod_light_shadows"] = enable ? "off" : "default";
            updates["volumetrics_quality"] = enable ? "low" : "default";
            updates["water_quality"] = enable ? "low" : "default";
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
            // Keep zero visual downgrade: only ensure directional_shadow_quality is not on the broken inverted 'low' tier.
            var updates = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            updates["directional_shadow_quality"] = enable ? "medium" : "default";
            if (!enable)
            {
                updates["particle_quality"] = "default";
                updates["grass_lod"] = "default";
                updates["object_detail_distance"] = "default";
            }
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), updates);
        }

        private void ApplyVramModeChange(string mode, bool preserveConsole = true)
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
                if (newEff == "4 GB")
                {
                    if (prevEff != "4 GB")
                    {
                        _cfg.Pre4GbResolution = _cfg.Resolution;
                        _cfg.Pre4GbFrameGen = _cfg.FrameGen;
                        _cfg.Pre4GbDlssRr = _cfg.DlssRr ? "1" : "0";
                        if (string.IsNullOrEmpty(_cfg.Pre6GbUpscalerScale))
                            _cfg.Pre6GbUpscalerScale = _cfg.UpscalerScale;
                    }
                    if (!preserveConsole) _cfg.Console = "series-s";
                    _cfg.StreamBudget = "Auto";
                    if (IsResolutionAbove720p(_cfg.Resolution, _nativeRes))
                        _cfg.Resolution = "1280x720";
                    // 720p + Quality (0.667 -> 854x480 internal) avoids 360p blur while cutting ~350-450 MiB RT/G-buffer VRAM.
                    _cfg.UpscalerScale = "0.667";
                    _cfg.FrameGen = "off";
                    _cfg.DlssRr = false;
                }
                else if (newEff == "6 GB" || newEff == "8 GB")
                {
                    if (prevEff == "4 GB")
                    {
                        if (!string.IsNullOrEmpty(_cfg.Pre4GbResolution)) _cfg.Resolution = _cfg.Pre4GbResolution;
                        if (!string.IsNullOrEmpty(_cfg.Pre4GbFrameGen)) _cfg.FrameGen = _cfg.Pre4GbFrameGen;
                        if (!string.IsNullOrEmpty(_cfg.Pre4GbDlssRr)) _cfg.DlssRr = (_cfg.Pre4GbDlssRr == "1");
                        if (!string.IsNullOrEmpty(_cfg.Pre6GbUpscalerScale)) _cfg.UpscalerScale = _cfg.Pre6GbUpscalerScale;
                        _cfg.Pre4GbResolution = "";
                        _cfg.Pre4GbFrameGen = "";
                        _cfg.Pre4GbDlssRr = "";
                    }
                    if (!preserveConsole) _cfg.Console = "series-s";
                    _cfg.StreamBudget = "Auto";
                    // Never silently lower user's chosen render scale on 6 GB / 8 GB.
                    double sc = ParseScale(_cfg.UpscalerScale);
                    if (sc <= 0.0) _cfg.UpscalerScale = "0.667";
                }
                else if (prevEff != "Off")
                {
                    if (!preserveConsole)
                    {
                        _cfg.Console = !string.IsNullOrEmpty(_cfg.Pre6GbConsole)
                            ? _cfg.Pre6GbConsole
                            : (_gpu.IsLowVram ? "series-s" : "series-x");
                    }
                    _cfg.StreamBudget = !string.IsNullOrEmpty(_cfg.Pre6GbStreamBudget) ? _cfg.Pre6GbStreamBudget : "Auto";
                    if (prevEff == "4 GB")
                    {
                        if (!string.IsNullOrEmpty(_cfg.Pre4GbResolution)) _cfg.Resolution = _cfg.Pre4GbResolution;
                        if (!string.IsNullOrEmpty(_cfg.Pre4GbFrameGen)) _cfg.FrameGen = _cfg.Pre4GbFrameGen;
                        if (!string.IsNullOrEmpty(_cfg.Pre4GbDlssRr)) _cfg.DlssRr = (_cfg.Pre4GbDlssRr == "1");
                        if (!string.IsNullOrEmpty(_cfg.Pre6GbUpscalerScale)) _cfg.UpscalerScale = _cfg.Pre6GbUpscalerScale;
                        _cfg.Pre4GbResolution = "";
                        _cfg.Pre4GbFrameGen = "";
                        _cfg.Pre4GbDlssRr = "";
                    }
                    _cfg.Pre6GbConsole = "";
                    _cfg.Pre6GbStreamBudget = "";
                    _cfg.Pre6GbUpscalerScale = "";
                }
                if (_segVramMode != null) _segVramMode.SelectedValue = newEff;
                if (_dockVramSeg != null) _dockVramSeg.SelectedValue = newEff;
                if (_ddStreamBudget != null) _ddStreamBudget.SelectedValue = _cfg.StreamBudget;
                if (_ddRes != null)
                {
                    string resUi = ResolveEffectiveResolution();
                    _ddRes.SelectedValue = resUi;
                }
                if (_ddScale != null) _ddScale.SelectedIndex = FindNearestNumericIndex(ScaleValues, _cfg.UpscalerScale, 4);
                if (_segFgGen != null) _segFgGen.SelectedValue = (_cfg.FrameGen == "2x" || IsMultiFg(_cfg.FrameGen)) ? _cfg.FrameGen : "off";
                SyncRrControls();
                SyncProfileAndTuningUi();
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
                SyncLauncherDisplaySettingsToIni();
                LoadIniRows();
                RefreshPresetButtons();
            }
            SaveConfigSilent();
            RefreshReadiness();
        }

        private string GetClassicSafeColorFilter()
        {
            if (string.IsNullOrEmpty(_larpRoot)) return null;
            var cur = GameSettingsIni.Load(GameSettingsIni.GetPath(_larpRoot));
            string raw;
            if (!cur.TryGetValue("color_filter", out raw) || string.IsNullOrWhiteSpace(raw)) return null;
            string t = raw.Trim();
            if (t.Equals("Natural", StringComparison.OrdinalIgnoreCase)
                || t.Equals("Next-Gen", StringComparison.OrdinalIgnoreCase)
                || t.Equals("NextGen", StringComparison.OrdinalIgnoreCase)
                || t.Equals("next_gen", StringComparison.OrdinalIgnoreCase)
                || t.Equals("clean_realistic", StringComparison.OrdinalIgnoreCase))
                return "Clean";
            return null;
        }

        private void SyncLauncherDisplaySettingsToIni(bool? forceNativeOpt = null)
        {
            if (_cfg == null || string.IsNullOrEmpty(_larpRoot)) return;
            bool isNative = forceNativeOpt.HasValue ? forceNativeOpt.Value : IsEffectiveNativePc();
            string res = ResolveEffectiveResolution();
            int capParsed;
            string capStr = int.TryParse(_cfg.FpsCap, NumberStyles.Integer, CultureInfo.InvariantCulture, out capParsed)
                ? Math.Max(15, Math.Min(120, capParsed)).ToString(CultureInfo.InvariantCulture)
                : "120";

            if (isNative)
            {
                string effUp = EffectiveNativeUpscaler();
                bool useDlssUp = effUp == "dlss";
                bool rrOn = IsRtxHardwareCapable() && useDlssUp && _cfg.DlssRr && HasDlssRrDll();
                bool useDlssFg = false;
                string fgBackNative = "xess";
                if (_cfg.FrameGen != "off")
                {
                    string fgBack = EffectiveNativeFgBackend();
                    if (!_gpu.IsNvidia && (fgBack == "dlss" || fgBack == "dlss-mfg"))
                        fgBack = _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
                    useDlssFg = (fgBack == "dlss" || fgBack == "dlss-mfg") && _gpu.IsNvidia && HasStreamline() && HasDlssFg();
                    if (useDlssFg) fgBackNative = "dlss";
                    else if (fgBack == "fsr" && HasFsr()) fgBackNative = "fsr";
                    else if (fgBack == "mvfg") fgBackNative = "mvfg";
                    else fgBackNative = "xess";
                }
                string effReflex = "off";
                if (_gpu.IsNvidia)
                {
                    effReflex = string.Equals(_cfg.Reflex, "Auto", StringComparison.OrdinalIgnoreCase)
                        ? (useDlssFg ? "on" : "off")
                        : _cfg.Reflex;
                }
                var natIni = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                natIni["resolution"] = res;
                natIni["display_mode"] = string.Equals(_cfg.DisplayMode, "windowed", StringComparison.OrdinalIgnoreCase) ? "windowed" : "borderless";
                natIni["live_vsync"] = _cfg.NoTearing ? "1" : "off";
                natIni["frame_rate"] = capStr;
                natIni["upscaler"] = effUp;
                natIni["upscaler_mode"] = GameSettingsIni.ScaleToModeName(_cfg.UpscalerScale);
                natIni["upscaler_sharpening"] = "default";
                natIni["ray_reconstruction"] = rrOn ? "on" : "off";
                natIni["rr_preset"] = "default";
                natIni["frame_generation"] = _cfg.FrameGen;
                if (_cfg.FrameGen != "off") natIni["frame_generator"] = fgBackNative;
                natIni["reflex"] = effReflex;
                GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), natIni);
            }
            else
            {
                string effUp = (!_gpu.IsNvidia && string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase)) ? "fsr" : _cfg.Upscaler;
                bool rrOn = _gpu.IsNvidia && !_gpu.IsGtx16 && !_gpu.IsLegacyNoMesh && IsEffectiveRtOn() && effUp == "dlss" && _cfg.DlssRr && HasDlssRrDll();
                string rrPreset = string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset;
                string effReflex = "off";
                if (_gpu.IsNvidia)
                {
                    effReflex = string.Equals(_cfg.Reflex, "Auto", StringComparison.OrdinalIgnoreCase)
                        ? (_cfg.FrameGen != "off" ? "on" : "off")
                        : _cfg.Reflex;
                }
                string fgBackClassic = "dlss";
                string fgBackendMenu = "ngx";
                string mfgUnlockerMenu = "0";
                if (_cfg.FrameGen != "off")
                {
                    string fgBack = EffectiveFgBackend();
                    if (!_gpu.IsNvidia && (fgBack == "dlss" || fgBack == "dlss-mfg"))
                        fgBack = _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
                    fgBackClassic = fgBack == "dlss-mfg" ? "dlss" : fgBack;
                    fgBackendMenu = (fgBack == "dlss" && _gpu.IsNvidia && _cfg.FrameGen == "2x") ? "streamline" : "ngx";
                    if (_cfg.FrameGen != "2x" && (fgBack == "xess" || fgBack == "dlss" || fgBack == "dlss-mfg"))
                        mfgUnlockerMenu = "1";
                    if (fgBack == "dlss-mfg")
                    {
                        if (effReflex == "off") effReflex = "on";
                        if (NeedsExternalMfg() && HasExternalMfgDll()) fgBackendMenu = "streamline";
                    }
                }
                var clsIni = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                clsIni["resolution"] = res;
                clsIni["display_mode"] = "default";
                clsIni["live_vsync"] = "default";
                clsIni["frame_rate"] = capStr;
                clsIni["upscaler"] = effUp;
                clsIni["upscaler_mode"] = GameSettingsIni.ScaleToModeName(_cfg.UpscalerScale);
                clsIni["upscaler_sharpening"] = _cfg.Sharpening == "off" ? "off" : _cfg.Sharpening;
                clsIni["ray_reconstruction"] = rrOn ? "on" : "off";
                if (rrOn) clsIni["rr_preset"] = rrPreset;
                clsIni["frame_generation"] = _cfg.FrameGen;
                if (_cfg.FrameGen != "off") clsIni["frame_generator"] = fgBackClassic;
                clsIni["reflex"] = effReflex;
                string safeClassicFilter = GetClassicSafeColorFilter();
                if (safeClassicFilter != null) clsIni["color_filter"] = safeClassicFilter;
                GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), clsIni);

                var clsMenu = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
                clsMenu["style"] = "new";
                clsMenu["display_mode"] = _cfg.DisplayMode;
                clsMenu["prompts"] = string.IsNullOrWhiteSpace(_cfg.Prompts) ? "auto" : _cfg.Prompts;
                clsMenu["fg_backend"] = fgBackendMenu;
                clsMenu["mfg_unlocker"] = mfgUnlockerMenu;
                GameSettingsIni.SaveMenuStyle(_larpRoot, clsMenu);
            }
        }

        private void SaveConfigSilent()
        {
            try { _cfg.Save(_configPath); } catch { }
            RefreshPlaySettingsSummary();
        }

        // Unified Stock / Tuned / Boost contract across Native PC, Classic, and AmericasM export:
        // - Stock (0): 100% unmodified engine (UI_HALF=0, all RT/RTGI/Guard tuners OFF).
        // - Tuned (1): 0% visual downgrade on 6 GB / 8 GB / 12 GB+ (UI_HALF=1 auto-guards <=1080p & <=8 GB;
        //              4 GB enables 300m BVH clamp + certified RT_ICB & RTGI 0.80 for stable headroom).
        // - Boost (2): Tuned + all 6 RAGE9 RT/RTGI/Vol/Alpha tuners + Dynamic Scene Guard across all GPUs.
        private static void ApplyUnifiedTuningEnv(Dictionary<string, string> env, int tuningIdx, string effVram, bool includeClassicExtreme)
        {
            bool isStock = (tuningIdx == 0);
            bool isBoost = (tuningIdx == 2);
            bool is4GbTuned = !isStock && string.Equals(effVram, "4 GB", StringComparison.OrdinalIgnoreCase);

            env["LARP_UI_HALF"] = isStock ? "0" : "1";
            env["LARP_PONGO_RT_TUNE"] = (isBoost || is4GbTuned) ? "1" : "0";
            env["LARP_TIER_A_TUNE"] = isBoost ? "1" : "0";
            if (includeClassicExtreme) env["LARP_EXTREME_TUNE"] = "0";
            env["LARP_RT_ICB_TUNE"] = (isBoost || is4GbTuned) ? "1" : "0";
            env["LARP_RTGI_RAY_BUDGET"] = (isBoost || is4GbTuned) ? "0.80" : "0";
            env["LARP_VOL_RAYMARCH_LOW"] = isBoost ? "1" : "0";
            env["LARP_ALPHA_TRANS_LOW"] = isBoost ? "1" : "0";
            env["LARP_DYNAMIC_GUARD"] = isBoost ? "1" : "0";
        }

        // ====================================================================
        // Launch Engine (Silent Universal Best Practices Under the Hood)
        // ====================================================================
        private void LaunchGame(bool precompile, bool withMods = false)
        {
            if (_downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited)) return;

            if (IsEffectiveNativePc())
            {
                LaunchNativePcGame(precompile, withMods);
                return;
            }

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
            else if (!precompile && !ConfirmSystemHealthBeforeLaunch())
            {
                return;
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
            if (!ConfirmDiskSpaceBeforeLaunch(precompile)) return;

            foreach (string sub in new[] { cacheSubDir, cacheSubDir + @"\pipelines", "data", "logs", "mods" })
                Directory.CreateDirectory(Path.Combine(_larpRoot, sub));

            // Ensure High-Perf GPU preference silently for the selected binary (no Admin needed)
            EnsureHighPerfGpuSilent(larpExe);
            EnsurePipelineSeedAndSync(cacheSubDir);
            TrimDrawnPipelines(cacheSubDir);

            Dictionary<string, string> env = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            List<string> args = new List<string>();
            string res = ResolveEffectiveResolution();

            env["LARP_GAME_DIR"] = _gameDir;
            env["LARP_CACHE_DIR"] = Path.Combine(_larpRoot, cacheSubDir);
            env["LARP_DATA_DIR"] = Path.Combine(_larpRoot, "data");
            env["LARP_DLSS_PATH"] = Path.Combine(_larpRoot, @"bin\dlss");
            env["LARP_FSR_PATH"] = Path.Combine(_larpRoot, @"bin\fsr");
            env["LARP_STREAMLINE_DIR"] = Path.Combine(_larpRoot, @"bin\streamline");
            env["LARP_SDL_PATH"] = Path.Combine(_larpRoot, "bin");
            if (Directory.Exists(srDir)) env["LARP_SHADER_REPLACE"] = srDir;
            // Write display/upscaler/FG settings to settings.ini + menu_style.ini (NOT locking LARP_* env vars)
            // so every option stays freely editable in-game via F10 without "Locked by LARP_*".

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
            ApplyUnifiedTuningEnv(env, DetectTuningStopIndex(), EffectiveVramMode(), true);
            bool enableMods = !precompile && withMods;
            if (enableMods)
            {
                env["LARP_MODS_DIR"] = Path.Combine(_larpRoot, "mods");
                env["LARP_ALLOW_PROXY_MODS"] = "1";
                if (!string.IsNullOrWhiteSpace(_cfg.ModHostName)) env["LARP_HOST_NAME"] = _cfg.ModHostName.Trim();
            }
            else
            {
                env["LARP_NO_MODS"] = "1";
            }
            KeybindManager.EnsureExistsWithPreset(_larpRoot, false);
            string ownedEnv = _cfg.BuildOwnedEnv();
            if (!string.IsNullOrEmpty(ownedEnv)) env["LARP_OWNED"] = ownedEnv;
            if (_cfg.StrictTiledAlias) env["LARP_TILED_STRICT_ALIAS"] = "1";
            ApplyCommonExtraEnv(env, false);
            if (_cfg.NoTearing) env["LARP_NO_TEARING"] = "1";
            if (_cfg.Trainer) env["LARP_TRAINER"] = "1";

            if (string.Equals(_cfg.ForceAf, "16_all", StringComparison.OrdinalIgnoreCase))
                env["LARP_FORCE_AF"] = "16";
            else
            {
                int af;
                if (int.TryParse(_cfg.ForceAf, out af) && af > 0) env["LARP_FORCE_AF"] = af.ToString(CultureInfo.InvariantCulture);
            }

            ApplyDualSenseEnv(env, false, true);

            if (_cfg.DisplayMode == "borderless") env["LARP_BORDERLESS_EXACT"] = "1";
            string effUpscaler = (!_gpu.IsNvidia && string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase)) ? "fsr" : _cfg.Upscaler;
            env["LARP_XESS_PATH"] = Path.Combine(_larpRoot, @"bin\xess");
            env["LARP_DITTOSR_PATH"] = Path.Combine(_larpRoot, @"bin\dittosr");
            string effReflex = "off";
            if (_gpu.IsNvidia)
            {
                effReflex = string.Equals(_cfg.Reflex, "Auto", StringComparison.OrdinalIgnoreCase)
                    ? (_cfg.FrameGen != "off" ? "on" : "off")
                    : _cfg.Reflex;
            }
            if (_gpu.IsNvidia && effUpscaler == "dlss" && _cfg.DlssPreset != "Default")
                env["LARP_DLSS_PRESET"] = _cfg.DlssPreset;
            bool rrActive = _gpu.IsNvidia && !_gpu.IsGtx16 && !_gpu.IsLegacyNoMesh && IsEffectiveRtOn() && effUpscaler == "dlss" && _cfg.DlssRr && HasDlssRrDll();
            string rrPresetClassic = string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset;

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

            int capParsedClassic;
            string capClassic = (int.TryParse(_cfg.FpsCap, NumberStyles.Integer, CultureInfo.InvariantCulture, out capParsedClassic))
                ? Math.Max(15, Math.Min(120, capParsedClassic)).ToString(CultureInfo.InvariantCulture)
                : "120";
            string fgBackClassic = "dlss";
            string fgBackendMenu = "ngx";
            string mfgUnlockerMenu = "0";
            if (_cfg.FrameGen != "off")
            {
                string fgBack = EffectiveFgBackend();
                if (!_gpu.IsNvidia && (fgBack == "dlss" || fgBack == "dlss-mfg"))
                    fgBack = _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
                fgBackClassic = fgBack == "dlss-mfg" ? "dlss" : fgBack;
                fgBackendMenu = (fgBack == "dlss" && _gpu.IsNvidia && _cfg.FrameGen == "2x") ? "streamline" : "ngx";
                env["LARP_PRESENT_QUEUE"] = _gpu.IsNvidia ? "1" : "0";
                if (fgBack == "mvfg") env["LARP_FG_TURN_RESET"] = "8";
                if (_cfg.FrameGen != "2x" && (fgBack == "xess" || fgBack == "dlss" || fgBack == "dlss-mfg"))
                    mfgUnlockerMenu = "1";
                if (fgBack == "dlss-mfg")
                {
                    if (effReflex == "off") effReflex = "on";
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
                        fgBackendMenu = "streamline";
                    }
                }
            }
            else
            {
                env["LARP_PRESENT_QUEUE"] = _gpu.IsNvidia ? "1" : "0";
            }

            // Persist all user-editable Display/Upscaler/FG values into settings.ini & menu_style.ini
            // so F10 stays 100% unlocked & editable like a real PC game.
            var classicIniSync = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            classicIniSync["resolution"] = res;
            classicIniSync["display_mode"] = "default";
            classicIniSync["live_vsync"] = "default";
            classicIniSync["frame_rate"] = capClassic;
            classicIniSync["upscaler"] = effUpscaler;
            classicIniSync["upscaler_mode"] = GameSettingsIni.ScaleToModeName(_cfg.UpscalerScale);
            classicIniSync["upscaler_sharpening"] = _cfg.Sharpening == "off" ? "off" : _cfg.Sharpening;
            classicIniSync["ray_reconstruction"] = rrActive ? "on" : "off";
            if (rrActive) classicIniSync["rr_preset"] = rrPresetClassic;
            classicIniSync["frame_generation"] = _cfg.FrameGen;
            if (_cfg.FrameGen != "off") classicIniSync["frame_generator"] = fgBackClassic;
            classicIniSync["reflex"] = effReflex;
            string safeClassicFilterLaunch = GetClassicSafeColorFilter();
            if (safeClassicFilterLaunch != null) classicIniSync["color_filter"] = safeClassicFilterLaunch;
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), classicIniSync);

            var classicMenuSync = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            classicMenuSync["style"] = "new";
            classicMenuSync["display_mode"] = _cfg.DisplayMode;
            classicMenuSync["prompts"] = string.IsNullOrWhiteSpace(_cfg.Prompts) ? "auto" : _cfg.Prompts;
            classicMenuSync["fg_backend"] = fgBackendMenu;
            classicMenuSync["mfg_unlocker"] = mfgUnlockerMenu;
            GameSettingsIni.SaveMenuStyle(_larpRoot, classicMenuSync);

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
            bool useDiscordRpc = _cfg.DiscordRpc && !precompile;
            if (_cfg.AfterLaunch == "close" && !precompile && !useTemp60 && !useDiscordRpc)
            {
                ProcessStartInfo dpsi = new ProcessStartInfo { FileName = larpExe, Arguments = argLine, WorkingDirectory = _larpRoot, UseShellExecute = false, CreateNoWindow = true };
                ScrubAndSetEnv(dpsi, env);
                Process.Start(dpsi);
                Application.Exit();
                return;
            }
            _closeAfterGameExit = (_cfg.AfterLaunch == "close" && !precompile && !useTemp60 && useDiscordRpc);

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

                if (!precompile)
                {
                    _playStartUnix = DiscordRpcClient.UtcUnixNow();
                    if (useDiscordRpc) _discordRpc.Start(_playStartUnix);
                }

                SetRunningUiState(true, precompile);
                if (precompile) StartHidingPreloadWindow();
                if (_closeAfterGameExit) { ShowInTaskbar = false; Hide(); NativeApi.TrimWorkingSet(); }
                else if (_cfg.AfterLaunch == "minimize" && !precompile) { WindowState = FormWindowState.Minimized; NativeApi.TrimWorkingSet(); }
            }
            catch (Exception ex)
            {
                _closeAfterGameExit = false;
                _playStartUnix = 0;
                _discordRpc.Stop();
                RestoreDisplayIfSwitched(); CloseLogWriter();
                MessageBox.Show("Failed to launch:\n" + ex.Message, "AMER", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private void LaunchNativePcGame(bool precompile, bool withMods)
        {
            string nativeExe = ResolveNativeExe(_larpRoot);
            string nativeDir = Path.Combine(_larpRoot, @"bin\native");
            if (!HasNativeEngine(_larpRoot))
            {
                if (HasNativeRuntimeTools(_larpRoot))
                {
                    DialogResult drSetup = MessageBox.Show(
                        "Native PC needs a one-time setup using your game folder to generate AmerHustler.exe and render.pack.\n\n" +
                        "Run Setup Native PC now?",
                        "AMER — Native PC Setup",
                        MessageBoxButtons.YesNo,
                        MessageBoxIcon.Question);
                    if (drSetup == DialogResult.Yes) StartNativePcSetup();
                    return;
                }
                MessageBox.Show("Native PC engine files (bin\\native\\AmerHustler.exe, hustler_game.dll, render.pack) were not found in " + _larpRoot, "AMER — Native PC", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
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
            else if (!precompile && !ConfirmSystemHealthBeforeLaunch())
            {
                return;
            }

            string cacheSubDir = @"cache\native";
            if (!precompile && !HasWarmPipelineCache(cacheSubDir))
            {
                DialogResult drShader = MessageBox.Show(
                    "Native PC shader cache is not compiled yet.\n\n" +
                    "Compile shaders first for smooth gameplay?\n\n" +
                    "Yes = Compile & Play (Recommended)\nNo = Play anyway\nCancel = Back",
                    "AMER — Native PC Shaders",
                    MessageBoxButtons.YesNoCancel,
                    MessageBoxIcon.Warning);
                if (drShader == DialogResult.Cancel) return;
                if (drShader == DialogResult.Yes)
                {
                    LaunchNativePcGame(true, withMods);
                    if (_activeKind == "preload" && _activeProc != null) { _playAfterPreload = true; _playModsAfterPreload = withMods; }
                    return;
                }
            }

            if (!CheckFreeRamBeforeLaunch(precompile)) return;
            if (!ConfirmDiskSpaceBeforeLaunch(precompile)) return;

            foreach (string sub in new[] { cacheSubDir, cacheSubDir + @"\pipelines", "data", "logs", "mods" })
                Directory.CreateDirectory(Path.Combine(_larpRoot, sub));

            EnsureHighPerfGpuSilent(nativeExe);
            KeybindManager.EnsureExistsWithPreset(_larpRoot, true);
            if (!string.IsNullOrWhiteSpace(_cfg.Prompts)) SaveSingleKeybind("Prompts", _cfg.Prompts, true);

            Dictionary<string, string> env = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            string res = ResolveEffectiveResolution();

            env["LARP_GAME_DIR"] = _gameDir;
            env["LARP_DATA_DIR"] = Path.Combine(_larpRoot, "data");
            env["LARP_CACHE_DIR"] = Path.Combine(_larpRoot, cacheSubDir);
            env["LARP_DLSS_PATH"] = Path.Combine(_larpRoot, @"bin\dlss");
            env["LARP_FSR_PATH"] = Path.Combine(_larpRoot, @"bin\fsr");
            env["LARP_XESS_PATH"] = Path.Combine(_larpRoot, @"bin\xess");
            env["LARP_PC_STREAMLINE_PATH"] = Path.Combine(_larpRoot, @"bin\streamline");
            env["LARP_MNK_BINDINGS"] = KeybindManager.GetBindingsPath(_larpRoot, true);
            env["LARP_CONSOLE"] = _cfg.Console;

            ApplyUnifiedTuningEnv(env, DetectTuningStopIndex(), EffectiveVramMode(), false);

            // Auto RAM-aware PSO cap (4096 on <=20 GB RAM, 8192 on >=24 GB RAM)
            var msNative = NativeApi.GetMemoryStatus();
            long totalRamGb = (long)(msNative.ullTotalPhys >> 30);
            env["LARP_PC_RENDER_PIPELINES"] = totalRamGb >= 24 ? "8192" : "4096";

            long freeGb = GetFreeDiskGb(_larpRoot);
            env["LARP_DSTORAGE_CACHE_GB"] = ComputeDstorageCapGb(freeGb).ToString(CultureInfo.InvariantCulture);

            if (string.Equals(_cfg.ForceAf, "16_all", StringComparison.OrdinalIgnoreCase))
            {
                env["LARP_ANISO"] = "16";
                env["LARP_ANISO_ALL"] = "1";
            }
            else
            {
                int af;
                if (int.TryParse(_cfg.ForceAf, out af) && af > 0) env["LARP_ANISO"] = af.ToString(CultureInfo.InvariantCulture);
            }

            int streamMb;
            bool is4GbNative = string.Equals(EffectiveVramMode(), "4 GB", StringComparison.OrdinalIgnoreCase);
            if (_cfg.StreamBudget != "Auto" && int.TryParse(_cfg.StreamBudget, out streamMb) && streamMb > 0)
            {
                // Guard 4 GB GPUs against stale 4096 MB configs that would disable the 2,560..2,816 MiB anti-lockup floor.
                if (!is4GbNative || streamMb < 3584)
                    env["LARP_STREAM_BUDGET_MB"] = streamMb.ToString(CultureInfo.InvariantCulture);
            }

            if (_cfg.NativeShaderSwap && _gpu.IsNvidia)
            {
                string swapDir = Path.Combine(nativeDir, "swap");
                if (Directory.Exists(swapDir)) env["LARP_PC_RENDER_SWAP"] = swapDir;
            }
            else if (!_cfg.NativeShaderSwap)
            {
                env["LARP_SHADER_REPLACE"] = "0";
            }

            string effNativeUpscaler = EffectiveNativeUpscaler();
            // Native PC Frame Generation receives depth & motion vectors from the DLSS upscaler pass.
            // When FG is active while upscaler is off on NVIDIA with nvngx_dlss.dll, use DLAA (native 100%)
            // so FG never gets 0 depth/motion inputs without any visual downgrade.
            bool forceNativeDlaaForFg = (_cfg.FrameGen != "off") && effNativeUpscaler == "off" && _gpu.IsNvidia && HasDlssCore();
            if (forceNativeDlaaForFg) effNativeUpscaler = "dlss";
            bool useDlssUpscaler = (effNativeUpscaler == "dlss");
            env["LARP_PC_DLSS"] = useDlssUpscaler ? "1" : "0";
            if (useDlssUpscaler && _cfg.DlssPreset != "Default")
                env["LARP_DLSS_PRESET"] = _cfg.DlssPreset;

            // Native PC DLSS Ray Reconstruction
            bool rrActive = IsRtxHardwareCapable() && useDlssUpscaler && _cfg.DlssRr && HasDlssRrDll();
            string rrPreset = string.IsNullOrEmpty(_cfg.DlssRrPreset) ? "F" : _cfg.DlssRrPreset;
            if (rrActive) env["LARP_DLSS_RR_PRESET"] = rrPreset;

            // Native PC Frame Generation — full Classic parity: DLSS (2x-6x), XeSS (2x-6x), FSR (2x), MVFG (2x-6x)
            bool useDlssFg = false;
            string fgBackNative = "xess";
            if (_cfg.FrameGen != "off")
            {
                string fgBack = EffectiveNativeFgBackend();
                if (!_gpu.IsNvidia && (fgBack == "dlss" || fgBack == "dlss-mfg"))
                    fgBack = _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
                useDlssFg = (fgBack == "dlss" || fgBack == "dlss-mfg") && _gpu.IsNvidia && HasStreamline() && HasDlssFg();
                if (useDlssFg)
                {
                    fgBackNative = "dlss";
                    env["LARP_PC_STREAMLINE"] = "1";
                    env["LARP_MFG_UNLOCKER"] = "1";
                    if (HasExternalMfgDll() && (fgBack == "dlss-mfg" || NeedsExternalMfg()))
                        env["LARP_PC_FG_HELPER"] = Path.Combine(_larpRoot, @"bin\mfg\winmm.dll");
                }
                else if (fgBack == "fsr" && HasFsr())
                {
                    fgBackNative = "fsr";
                    env["LARP_PC_STREAMLINE"] = "0";
                }
                else if (fgBack == "mvfg")
                {
                    fgBackNative = "mvfg";
                    env["LARP_PC_STREAMLINE"] = "0";
                }
                else
                {
                    fgBackNative = "xess";
                    env["LARP_PC_STREAMLINE"] = "0";
                    env["LARP_FG_FENCE_CAP"] = "0";
                    if (_cfg.FrameGen != "2x") env["LARP_MFG_UNLOCKER"] = "1";
                }
            }
            else
            {
                env["LARP_PC_STREAMLINE"] = "0";
            }

            string effReflex = "off";
            if (_gpu.IsNvidia)
            {
                effReflex = string.Equals(_cfg.Reflex, "Auto", StringComparison.OrdinalIgnoreCase)
                    ? (useDlssFg ? "on" : "off")
                    : _cfg.Reflex;
            }

            int capParsedNative;
            string capNative = (int.TryParse(_cfg.FpsCap, NumberStyles.Integer, CultureInfo.InvariantCulture, out capParsedNative))
                ? Math.Max(15, Math.Min(120, capParsedNative)).ToString(CultureInfo.InvariantCulture)
                : "120";
            ApplyCommonExtraEnv(env, true);
            ApplyDualSenseEnv(env, true, false);
            // NVIDIA Streamline DLSS-G requires VSync off (SyncInterval = 0) to interpolate frames.
            bool effNoTearing = _cfg.NoTearing && !useDlssFg;
            env["LARP_NO_TEARING"] = effNoTearing ? "1" : "0";

            // Write Display/Upscaler/FG settings to settings.ini (NOT locking LARP_* env vars)
            // so every option stays freely editable in-game via F10 without "Locked by LARP_*".
            var nativeIniSync = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            nativeIniSync["resolution"] = res;
            nativeIniSync["display_mode"] = string.Equals(_cfg.DisplayMode, "windowed", StringComparison.OrdinalIgnoreCase) ? "windowed" : "borderless";
            nativeIniSync["live_vsync"] = effNoTearing ? "1" : "off";
            nativeIniSync["frame_rate"] = capNative;
            nativeIniSync["upscaler"] = effNativeUpscaler;
            nativeIniSync["upscaler_mode"] = forceNativeDlaaForFg ? "native" : GameSettingsIni.ScaleToModeName(_cfg.UpscalerScale);
            nativeIniSync["upscaler_sharpening"] = "default";
            nativeIniSync["ray_reconstruction"] = rrActive ? "on" : "off";
            nativeIniSync["rr_preset"] = "default";
            nativeIniSync["frame_generation"] = _cfg.FrameGen;
            if (_cfg.FrameGen != "off") nativeIniSync["frame_generator"] = fgBackNative;
            nativeIniSync["reflex"] = effReflex;
            GameSettingsIni.Save(GameSettingsIni.GetPath(_larpRoot), nativeIniSync);

            string ownedEnv = _cfg.BuildOwnedEnv();
            if (!string.IsNullOrEmpty(ownedEnv)) env["LARP_OWNED"] = ownedEnv;

            // Real mods loading (no LARP_MODS_DISABLED, no Proxy Guard)
            bool enableMods = !precompile && withMods;
            if (enableMods)
            {
                env["LARP_MODS_DIR"] = Path.Combine(_larpRoot, "mods");
            }
            else
            {
                env["LARP_NO_MODS"] = "1";
            }

            string argLine = "";
            if (precompile)
            {
                env["LARP_PC_RENDER_COMPILE"] = "1";
            }
            else if (_cfg.SkipIntro)
            {
                argLine = "-skipToIIS";
            }

            _playAfterPreload = false;
            _playModsAfterPreload = false;
            _preloadTotal = 0;
            _activeCacheSubDir = cacheSubDir;
            _activeExePath = nativeExe;
            _preloadFlagPath = null;

            string logDir = Path.Combine(_larpRoot, "logs");
            _activeLogPath = Path.Combine(logDir, "play.log");
            _activeArchivePath = Path.Combine(logDir, string.Format("play-native-{0}.log", DateTime.Now.ToString("yyyyMMdd-HHmmss")));

            bool useTemp60 = _cfg.Force60Hz && !precompile;
            bool useDiscordRpc = _cfg.DiscordRpc && !precompile;
            if (_cfg.AfterLaunch == "close" && !precompile && !useTemp60 && !useDiscordRpc)
            {
                ProcessStartInfo dpsi = new ProcessStartInfo { FileName = nativeExe, Arguments = argLine, WorkingDirectory = nativeDir, UseShellExecute = false, CreateNoWindow = true };
                ScrubAndSetEnv(dpsi, env);
                Process.Start(dpsi);
                Application.Exit();
                return;
            }
            _closeAfterGameExit = (_cfg.AfterLaunch == "close" && !precompile && !useTemp60 && useDiscordRpc);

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
                ProcessStartInfo psi = new ProcessStartInfo { FileName = nativeExe, Arguments = argLine, WorkingDirectory = nativeDir, UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
                ScrubAndSetEnv(psi, env);

                _activeKind = precompile ? "preload" : "play";
                _activeProc = new Process { StartInfo = psi, EnableRaisingEvents = true };
                _activeProc.OutputDataReceived += OnProcessOutput;
                _activeProc.ErrorDataReceived += OnProcessOutput;
                _activeProc.Exited += OnProcessExited;
                _activeProc.Start();
                _activeProc.BeginOutputReadLine();
                _activeProc.BeginErrorReadLine();

                if (!precompile)
                {
                    _playStartUnix = DiscordRpcClient.UtcUnixNow();
                    if (useDiscordRpc) _discordRpc.Start(_playStartUnix);
                }

                SetRunningUiState(true, precompile);
                if (precompile) StartHidingPreloadWindow();
                if (_closeAfterGameExit) { ShowInTaskbar = false; Hide(); NativeApi.TrimWorkingSet(); }
                else if (_cfg.AfterLaunch == "minimize" && !precompile) { WindowState = FormWindowState.Minimized; NativeApi.TrimWorkingSet(); }
            }
            catch (Exception ex)
            {
                _closeAfterGameExit = false;
                _playStartUnix = 0;
                _discordRpc.Stop();
                RestoreDisplayIfSwitched(); CloseLogWriter();
                MessageBox.Show("Failed to launch Native PC:\n" + ex.Message, "AMER — Native PC", MessageBoxButtons.OK, MessageBoxIcon.Error);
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

        private void ApplyCommonExtraEnv(Dictionary<string, string> env, bool isNative)
        {
            if (env == null) return;
            if (_cfg.HdrOutput)
            {
                env["LARP_HDR"] = "1";
                if (!string.Equals(_cfg.HdrPaperWhite, "auto", StringComparison.OrdinalIgnoreCase))
                    env["LARP_HDR_PAPER_WHITE"] = _cfg.HdrPaperWhite;
                if (!isNative && !string.Equals(_cfg.HdrMaxNits, "auto", StringComparison.OrdinalIgnoreCase))
                    env["LARP_HDR_MAX_NITS"] = _cfg.HdrMaxNits;
            }
            if (string.Equals(_cfg.PerfOverlay, "mini", StringComparison.OrdinalIgnoreCase))
                env["LARP_PERF_OVERLAY"] = "mini";
            else if (string.Equals(_cfg.PerfOverlay, "full", StringComparison.OrdinalIgnoreCase))
                env["LARP_PERF_OVERLAY"] = "1";

            if (!string.Equals(_cfg.MenuFpsCap, "default", StringComparison.OrdinalIgnoreCase))
                env["LARP_MENU_FPS_CAP"] = _cfg.MenuFpsCap;

            if (isNative)
            {
                if (!string.Equals(_cfg.GameLanguage, "auto", StringComparison.OrdinalIgnoreCase) && !string.IsNullOrWhiteSpace(_cfg.GameLanguage))
                    env["LARP_GAME_LANGUAGE"] = _cfg.GameLanguage.Trim();
            }
            else
            {
                if (_cfg.StretchAspect) env["LARP_STRETCH"] = "1";
                if (!string.Equals(_cfg.ControlsMode, "auto", StringComparison.OrdinalIgnoreCase))
                    env["LARP_CONTROLS"] = _cfg.ControlsMode;
            }
        }

        private void ApplyDualSenseEnv(Dictionary<string, string> env, bool isNative, bool manageSdlOffDir)
        {
            if (env == null) return;
            if (!_cfg.DualSense)
            {
                // Classic requires LARP_DUALSENSE=0 when off to avoid SDL3 conflict;
                // Native PC has no SDL3 conflict, so leaving it unset keeps plug-and-play auto-detect intact.
                if (!isNative)
                {
                    env["LARP_DUALSENSE"] = "0";
                    env["LARP_DS_TRIGGERS"] = "0";
                    env["LARP_DS_HAPTICS"] = "0";
                }
                return;
            }

            string trigVal = string.Equals(_cfg.DsTriggers, "off", StringComparison.OrdinalIgnoreCase) ? "0"
                : (string.Equals(_cfg.DsTriggers, "on", StringComparison.OrdinalIgnoreCase) ? "1" : (isNative ? "auto" : "1"));
            string hapVal = string.Equals(_cfg.DsHaptics, "off", StringComparison.OrdinalIgnoreCase) ? "0"
                : (string.Equals(_cfg.DsHaptics, "on", StringComparison.OrdinalIgnoreCase) ? "1" : (isNative ? "auto" : "1"));

            if (trigVal != "auto") env["LARP_DS_TRIGGERS"] = trigVal;
            if (hapVal != "auto") env["LARP_DS_HAPTICS"] = hapVal;
            if (!string.Equals(_cfg.DsTriggerStrength, "strong", StringComparison.OrdinalIgnoreCase))
                env["LARP_DS_TRIGGER_STRENGTH"] = _cfg.DsTriggerStrength;
            if (!string.Equals(_cfg.DsLightbar, "dynamic", StringComparison.OrdinalIgnoreCase))
                env["LARP_DS_LIGHTBAR"] = _cfg.DsLightbar;
            if (!string.Equals(_cfg.DsHapticsGain, "8", StringComparison.OrdinalIgnoreCase))
                env["LARP_HAPTICS_GAIN_DB"] = _cfg.DsHapticsGain;
            if (isNative && !string.Equals(_cfg.DsTouchpad, "on", StringComparison.OrdinalIgnoreCase))
                env["LARP_DS_TOUCHPAD"] = _cfg.DsTouchpad;

            if (!isNative && manageSdlOffDir)
            {
                string sdlOff = Path.Combine(_larpRoot, @"bin\sdl-off");
                try
                {
                    Directory.CreateDirectory(sdlOff);
                    string stray = Path.Combine(sdlOff, "SDL3.dll");
                    if (File.Exists(stray)) File.Delete(stray);
                }
                catch { }
                env["LARP_SDL_PATH"] = sdlOff;
            }
        }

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

            env["LARP_STREAMLINE_DIR"] = Path.Combine(_larpRoot, @"bin\streamline");
            env["LARP_SDL_PATH"] = _cfg.DualSense ? Path.Combine(_larpRoot, @"bin\sdl-off") : Path.Combine(_larpRoot, "bin");
            if (Directory.Exists(srDir)) env["LARP_SHADER_REPLACE"] = srDir;
            // Sync Display/Upscaler/FG/FPS Cap into settings.ini + menu_style.ini (matching LaunchGame)
            // so F10 stays unlocked and AmericasM matches standalone Classic 1:1.
            SyncLauncherDisplaySettingsToIni(false);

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
            ApplyUnifiedTuningEnv(env, DetectTuningStopIndex(), EffectiveVramMode(), true);

            if (!_cfg.ModsEnabled) env["LARP_NO_MODS"] = "1";
            else env["LARP_ALLOW_PROXY_MODS"] = "1";
            if (!string.IsNullOrWhiteSpace(_cfg.ModHostName)) env["LARP_HOST_NAME"] = _cfg.ModHostName.Trim();
            string ownedEnv = _cfg.BuildOwnedEnv();
            if (!string.IsNullOrEmpty(ownedEnv)) env["LARP_OWNED"] = ownedEnv;
            if (_cfg.StrictTiledAlias) env["LARP_TILED_STRICT_ALIAS"] = "1";
            ApplyCommonExtraEnv(env, false);
            if (_cfg.NoTearing) env["LARP_NO_TEARING"] = "1";
            if (_cfg.Trainer) env["LARP_TRAINER"] = "1";

            if (string.Equals(_cfg.ForceAf, "16_all", StringComparison.OrdinalIgnoreCase))
                env["LARP_FORCE_AF"] = "16";
            else
            {
                int af;
                if (int.TryParse(_cfg.ForceAf, out af) && af > 0) env["LARP_FORCE_AF"] = af.ToString(CultureInfo.InvariantCulture);
            }

            ApplyDualSenseEnv(env, false, false);

            if (_cfg.DisplayMode == "borderless") env["LARP_BORDERLESS_EXACT"] = "1";

            string effUpscaler = (!_gpu.IsNvidia && string.Equals(_cfg.Upscaler, "dlss", StringComparison.OrdinalIgnoreCase)) ? "fsr" : _cfg.Upscaler;
            env["LARP_XESS_PATH"] = Path.Combine(_larpRoot, @"bin\xess");
            env["LARP_DITTOSR_PATH"] = Path.Combine(_larpRoot, @"bin\dittosr");
            if (_gpu.IsNvidia && effUpscaler == "dlss" && _cfg.DlssPreset != "Default")
                env["LARP_DLSS_PRESET"] = _cfg.DlssPreset;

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

            env["LARP_PRESENT_QUEUE"] = _gpu.IsNvidia ? "1" : "0";
            if (_cfg.FrameGen != "off")
            {
                string fgBack = EffectiveFgBackend();
                if (!_gpu.IsNvidia && (fgBack == "dlss" || fgBack == "dlss-mfg"))
                    fgBack = _cfg.FrameGen == "2x" ? "fsr" : "mvfg";
                if (fgBack == "mvfg") env["LARP_FG_TURN_RESET"] = "8";
                if (fgBack == "dlss-mfg" && NeedsExternalMfg() && HasExternalMfgDll())
                    env["LARP_STREAMLINE_DIR"] = Path.Combine(_larpRoot, @"bin\dlss");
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
        private static readonly Regex RxNativePreload = new Regex(@"(\d+)\s+of\s+(\d+)\s+compiled.*?(\d+)\s*%", RegexOptions.Compiled | RegexOptions.IgnoreCase);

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
                        _logHistory.Add(line);
                        if (_logHistory.Count > 4000) _logHistory.RemoveRange(0, 1500);
                        if (MatchesLogFilter(line))
                        {
                            if (_txtConsole.TextLength > 180000) _txtConsole.Text = _txtConsole.Text.Substring(_txtConsole.TextLength - 90000);
                            _txtConsole.AppendText(line + Environment.NewLine);
                        }
                        if (_activeKind == "preload")
                        {
                            long n, doneN, totalN;
                            int pctN;
                            Match nat = RxNativePreload.Match(line);
                            if (nat.Success
                                && long.TryParse(nat.Groups[1].Value, out doneN)
                                && long.TryParse(nat.Groups[2].Value, out totalN)
                                && int.TryParse(nat.Groups[3].Value, out pctN)
                                && totalN > 0)
                            {
                                _preloadTotal = totalN;
                                int clampedPct = Math.Max(0, Math.Min(100, pctN));
                                if (_progPreload.Style != ProgressBarStyle.Continuous) _progPreload.Style = ProgressBarStyle.Continuous;
                                _progPreload.Value = clampedPct;
                                _lblPreloadStat.Text = string.Format("{0:N0} / {1:N0} ({2}%)", doneN, totalN, clampedPct);
                                return;
                            }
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
            _discordRpc.Stop();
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
                        bool closeNow = _closeAfterGameExit && !playNext;
                        _closeAfterGameExit = false;
                        _playStartUnix = 0;
                        _playAfterPreload = false; _playModsAfterPreload = false; _preloadFlagPath = null; _activeCacheSubDir = null; _activeExePath = null;
                        Process endedProc = _activeProc;
                        _activeProc = null;
                        try { if (endedProc != null) endedProc.Dispose(); } catch { }
                        if (closeNow)
                        {
                            Application.Exit();
                            return;
                        }
                        SetRunningUiState(false, false);
                        if (!Visible) { ShowInTaskbar = true; Show(); }
                        if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
                        LoadIniRows(true);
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
            // Zero-preload runtime/UI updates do NOT invalidate compiled PSOs;
            // shader-replace changes and explicit update flags are handled separately.
            if (HasWarmPipelineCache(cacheSubDir))
            {
                SaveExePreloadStamp(exePath, cacheSubDir);
                return false;
            }
            return false;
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
                string full = Path.GetFullPath(larpExe);
                using (RegistryKey k = Registry.CurrentUser.CreateSubKey(@"Software\Microsoft\DirectX\UserGpuPreferences"))
                {
                    string existing = (k.GetValue(full) as string) ?? "";
                    var tokens = new List<string>();
                    var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                    foreach (string part in existing.Split(new[] { ';' }, StringSplitOptions.RemoveEmptyEntries))
                    {
                        string p = part.Trim();
                        if (p.Length == 0) continue;
                        int eq = p.IndexOf('=');
                        string key = eq > 0 ? p.Substring(0, eq).Trim() : p;
                        if (key.Equals("GpuPreference", StringComparison.OrdinalIgnoreCase)) continue;
                        if (key.Equals("SwapEffectUpgradeEnable", StringComparison.OrdinalIgnoreCase)) continue;
                        if (seen.Add(key)) tokens.Add(p);
                    }
                    tokens.Insert(0, "SwapEffectUpgradeEnable=1");
                    tokens.Insert(0, "GpuPreference=2");
                    if (!seen.Contains("VRROptimizeEnable")) tokens.Add("VRROptimizeEnable=1");
                    k.SetValue(full, string.Join(";", tokens.ToArray()) + ";", RegistryValueKind.String);
                }
            }
            catch { }
        }

        private void ApplyWindowsHighPerfGpuPref()
        {
            string nativeExe = ResolveNativeExe(_larpRoot);
            if (File.Exists(nativeExe)) EnsureHighPerfGpuSilent(nativeExe);
            string stdExe = ResolveStandardExe(_larpRoot);
            if (File.Exists(stdExe)) EnsureHighPerfGpuSilent(stdExe);
            string baseExe = Path.Combine(_larpRoot, @"bin\larp.exe");
            if (File.Exists(baseExe) && !string.Equals(stdExe, baseExe, StringComparison.OrdinalIgnoreCase)) EnsureHighPerfGpuSilent(baseExe);
            string legacyExe = Path.Combine(_larpRoot, @"bin\legacy\larp-legacy.exe");
            if (File.Exists(legacyExe)) EnsureHighPerfGpuSilent(legacyExe);
            RefreshReadiness();
            MessageBox.Show("Windows High-Performance GPU preference applied for AMER binaries.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information);
        }

        private bool ConfirmSystemHealthBeforeLaunch()
        {
            if (_gpu.IsNvidia && _nvShaderHeapMb.HasValue && _nvShaderHeapMb.Value < 1024)
            {
                string scope = string.IsNullOrEmpty(_nvShaderHeapMissingExes) ? "AMER" : _nvShaderHeapMissingExes;
                DialogResult dr = MessageBox.Show(
                    "NVIDIA Shader Heap is at the 512 MiB driver default for " + scope + ", which can cause 0x887A0005 Device Lost crashes.\n" +
                    "Raise it for all AMER engines (Classic & Native PC) now (1 Admin UAC prompt)?\n\n" +
                    "Yes = Fix now\nNo = Launch anyway",
                    "AMER — NVIDIA Shader Heap",
                    MessageBoxButtons.YesNoCancel,
                    MessageBoxIcon.Warning);
                if (dr == DialogResult.Cancel) return false;
                if (dr == DialogResult.Yes) { ApplyNvShaderHeap(); }
            }

            if (_gpu.IsNvidia621Driver && !_nvDriverWarned)
            {
                _nvDriverWarned = true;
                DialogResult dr = MessageBox.Show(
                    "NVIDIA Driver " + _gpu.DriverVersion + " detected.\n\n" +
                    "Driver branch 621.x is unstable and may affect performance and cause bugs.\n" +
                    "Recommended NVIDIA driver: 617.42 or 616.92.\n\n" +
                    "Launch anyway?",
                    "AMER — NVIDIA Driver Warning",
                    MessageBoxButtons.YesNo,
                    MessageBoxIcon.Warning);
                if (dr != DialogResult.Yes) return false;
            }

            UpdateVramMeter();
            if (_estimatedVramGb > _wddmBudgetGb + 0.05)
            {
                string extraTip = (_gpu != null && _gpu.Is4GbVram && IsEffectiveNativePc())
                    ? "\n• On 4 GB GPUs, switch Engine to Classic (No-RT / Legacy) or lower Resolution to 1600x900 / 1280x720"
                    : "";
                DialogResult dr = MessageBox.Show(
                    string.Format(CultureInfo.InvariantCulture,
                        "Estimated VRAM usage (~{0:F1} GB) exceeds your GPU's Windows VRAM budget (~{1:F1} GB).\n\n" +
                        "Running over the VRAM budget causes heavy PCIe paging stutter (8–15 FPS) and slow texture loading.\n\n" +
                        "Tips:\n" +
                        "• Lower Upscaler Mode (e.g. Performance) or Resolution\n" +
                        "• Turn off Frame Generation or Ray Reconstruction if tight{2}\n\n" +
                        "Launch anyway?",
                        _estimatedVramGb, _wddmBudgetGb, extraTip),
                    "AMER — Over VRAM Budget Warning",
                    MessageBoxButtons.YesNo,
                    MessageBoxIcon.Warning);
                if (dr != DialogResult.Yes) return false;
            }

            if (_missingAction == "pagefile_missing" || (_missingAction == "pagefile_low" && !_pagefilePrompted))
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
                    if (dr == DialogResult.Cancel) return false;
                    if (dr == DialogResult.Yes) { ApplyPagefileFix(); }
                }
            }
            return true;
        }

        private bool ConfirmDiskSpaceBeforeLaunch(bool precompile)
        {
            if (precompile) return true;
            long freeGbPre = GetFreeDiskGb(_larpRoot);
            if (freeGbPre < 6)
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
                if (drDisk == DialogResult.No) { OpenDiskCleanupHelper(); return false; }
                return drDisk == DialogResult.Yes;
            }
            else if (freeGbPre < 10 && !_diskSuboptPrompted)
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
                if (drDisk == DialogResult.No) { OpenDiskCleanupHelper(); return false; }
                return drDisk == DialogResult.Yes;
            }
            return true;
        }

        private void ShowNvDriverInfoDialog()
        {
            if (!_gpu.IsNvidia)
            {
                MessageBox.Show("NVIDIA Driver check applies only to NVIDIA GPUs.", "AMER — NVIDIA Driver", MessageBoxButtons.OK, MessageBoxIcon.Information);
                return;
            }
            string cur = string.IsNullOrEmpty(_gpu.DriverVersion) ? "Unknown" : _gpu.DriverVersion;
            if (_gpu.IsNvidia621Driver)
            {
                MessageBox.Show(
                    "Detected NVIDIA Driver: " + cur + " (Unstable branch 621.x)\n\n" +
                    "NVIDIA 621.x drivers are unstable and may affect performance and cause bugs.\n\n" +
                    "Recommended action:\n" +
                    "1. Install NVIDIA driver 617.42 or 616.92 (clean install).\n" +
                    "2. Re-open AMER Launcher and verify the Setup tab shows OK.",
                    "AMER — NVIDIA Driver Warning",
                    MessageBoxButtons.OK,
                    MessageBoxIcon.Warning);
            }
            else
            {
                MessageBox.Show(
                    "Detected NVIDIA Driver: " + cur + "\n\n" +
                    "Status: OK (not on the problematic 621.x branch).\n" +
                    "Recommended versions: 616.92 or 617.42.",
                    "AMER — NVIDIA Driver",
                    MessageBoxButtons.OK,
                    MessageBoxIcon.Information);
            }
        }

        private void StartNvHeapCheckAsync()
        {
            if (!_gpu.IsNvidia) return;
            Thread t = new Thread(() =>
            {
                string missingExes;
                int? mb = QueryNvShaderHeapSync(out missingExes);
                if (!IsHandleCreated || IsDisposed) return;
                try
                {
                    BeginInvoke(new Action(() =>
                    {
                        _nvShaderHeapMb = mb;
                        _nvShaderHeapMissingExes = missingExes ?? "";
                        RefreshReadiness();
                    }));
                }
                catch { }
            }) { IsBackground = true };
            t.Start();
        }

        private static string BuildNvProfileExtraExeArgs(string larpRoot, bool includeAllKnown)
        {
            List<string> args = new List<string>();
            if (includeAllKnown || File.Exists(ResolveNativeExe(larpRoot)))
                args.Add("--exe AmerHustler.exe");
            if (includeAllKnown || File.Exists(Path.Combine(larpRoot, @"bin\legacy\larp-legacy.exe")))
                args.Add("--exe larp-legacy.exe");
            return string.Join(" ", args);
        }

        private static int? ParseNvProfileMinHeapMb(string stdout, out string missingExesSummary)
        {
            missingExesSummary = "";
            if (string.IsNullOrWhiteSpace(stdout)) return null;
            int? minMb = null;
            List<string> missing = new List<string>();
            string[] lines = stdout.Split(new[] { '\r', '\n' }, StringSplitOptions.RemoveEmptyEntries);
            for (int i = 0; i < lines.Length; i++)
            {
                string line = lines[i].Trim();
                if (line.Length == 0) continue;
                int colon = line.IndexOf(':');
                string exeName = colon > 0 ? line.Substring(0, colon).Trim() : "";
                int parsed = -1;
                Match m = Regex.Match(line, @"shader heap\s+(\d+)\s+MiB", RegexOptions.IgnoreCase);
                if (m.Success)
                {
                    int val;
                    if (int.TryParse(m.Groups[1].Value, NumberStyles.Integer, CultureInfo.InvariantCulture, out val))
                        parsed = val;
                }
                else if (line.IndexOf("not set", StringComparison.OrdinalIgnoreCase) >= 0 || line.IndexOf("512 MiB", StringComparison.OrdinalIgnoreCase) >= 0)
                {
                    parsed = 512;
                }
                if (parsed > 0)
                {
                    if (!minMb.HasValue || parsed < minMb.Value) minMb = parsed;
                    if (parsed < 1024 && !string.IsNullOrEmpty(exeName) && !missing.Contains(exeName))
                        missing.Add(exeName);
                }
            }
            missingExesSummary = string.Join(", ", missing);
            return minMb;
        }

        private int? QueryNvShaderHeapSync()
        {
            string ignored;
            return QueryNvShaderHeapSync(out ignored);
        }

        private int? QueryNvShaderHeapSync(out string missingExesSummary)
        {
            missingExesSummary = "";
            string larpExe = ResolveStandardExe(_larpRoot);
            if (!_gpu.IsNvidia || !File.Exists(larpExe)) return null;
            string extra = BuildNvProfileExtraExeArgs(_larpRoot, false);
            string args = string.IsNullOrEmpty(extra) ? "nv-profile" : ("nv-profile " + extra);
            try
            {
                ProcessStartInfo psi = new ProcessStartInfo
                {
                    FileName = larpExe,
                    Arguments = args,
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
                    return ParseNvProfileMinHeapMb(stdout, out missingExesSummary);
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
            string extra = BuildNvProfileExtraExeArgs(_larpRoot, true);
            string args = "nv-profile --mb " + targetMb.ToString(CultureInfo.InvariantCulture) + (string.IsNullOrEmpty(extra) ? "" : (" " + extra));
            try
            {
                ProcessStartInfo psi = new ProcessStartInfo
                {
                    FileName = larpExe,
                    Arguments = args,
                    WorkingDirectory = _larpRoot,
                    UseShellExecute = true,
                    Verb = "runas",
                    WindowStyle = ProcessWindowStyle.Minimized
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

            string missingExes;
            _nvShaderHeapMb = QueryNvShaderHeapSync(out missingExes);
            _nvShaderHeapMissingExes = missingExes ?? "";
            RefreshReadiness();
            if (_nvShaderHeapMb.HasValue && _nvShaderHeapMb.Value >= 1024)
                MessageBox.Show(string.Format("NVIDIA Shader Heap set to {0} MiB for all AMER engines (Classic & Native PC).", _nvShaderHeapMb.Value), "AMER", MessageBoxButtons.OK, MessageBoxIcon.Information);
            else
                MessageBox.Show("NVIDIA Shader Heap was not updated. Please ensure you accepted the Administrator prompt.", "AMER", MessageBoxButtons.OK, MessageBoxIcon.Warning);
        }

        private bool HasWarmPipelineCache(string cacheSubDir)
        {
            try
            {
                if (string.Equals(cacheSubDir, @"cache\native", StringComparison.OrdinalIgnoreCase))
                {
                    string nativeList = Path.Combine(_larpRoot, @"cache\native\pipelines\pc\pipelines.list");
                    return File.Exists(nativeList) && new FileInfo(nativeList).Length > 0;
                }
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
                Font = UiFont.Text(9.0f)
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

            try
            {
                ProcessStartInfo psi = new ProcessStartInfo
                {
                    FileName = Application.ExecutablePath,
                    Arguments = string.Format(CultureInfo.InvariantCulture, "--set-pagefile \"{0}\" {1} {2}", pfPath, initMb, maxMb),
                    UseShellExecute = true,
                    Verb = "runas",
                    WindowStyle = ProcessWindowStyle.Minimized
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
            return Process.GetProcessesByName("AmerHustler").Length > 0
                || Process.GetProcessesByName("AmerAsli").Length > 0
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
                "Clear compiled shader cache for Native and Classic engines?\n\n" +
                "Your saves, settings, and streaming cache will be kept.\n" +
                "Run 'Compile Shaders' once afterwards for smooth gameplay.",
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

            string nativePcCache = Path.Combine(_larpRoot, @"cache\native\pipelines\pc");
            if (Directory.Exists(nativePcCache))
            {
                freedBytes += DeleteDirSafe(nativePcCache);
                try { Directory.CreateDirectory(nativePcCache); } catch { }
            }
            string nativeShaders = Path.Combine(_larpRoot, @"cache\native\shaders");
            if (Directory.Exists(nativeShaders))
            {
                freedBytes += DeleteDirSafe(nativeShaders);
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

        private void OpenControlsIni(bool isNativePc = false)
        {
            KeybindManager.EnsureExistsWithPreset(_larpRoot, isNativePc);
            string p = KeybindManager.GetBindingsPath(_larpRoot, isNativePc);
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
                _btnCheckUpdate.Text = newer ? ("Update " + _pendingUpdate.TagName) : "Check Update";
                _btnCheckUpdate.GhostStyle = !newer;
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

        private void AppendLog(string line)
        {
            if (string.IsNullOrEmpty(line)) return;
            _logHistory.Add(line);
            if (_logHistory.Count > 4000) _logHistory.RemoveRange(0, 1500);
            if (_txtConsole != null && MatchesLogFilter(line))
            {
                if (_txtConsole.TextLength > 180000) _txtConsole.Text = _txtConsole.Text.Substring(_txtConsole.TextLength - 90000);
                _txtConsole.AppendText(line + Environment.NewLine);
            }
        }

        private void StartNativePcSetup()
        {
            if (_downloadingRuntimes || (_activeProc != null && !_activeProc.HasExited)) return;
            string nativeDir = Path.Combine(_larpRoot, @"bin\native");
            string builderExe = Path.Combine(nativeDir, "hustler_builder.exe");
            string shaderMakerExe = Path.Combine(nativeDir, "shadermaker.exe");
            string nativeExe = ResolveNativeExe(_larpRoot);
            string renderPack = Path.Combine(nativeDir, "render.pack");
            if (!File.Exists(builderExe) || !File.Exists(shaderMakerExe) || !File.Exists(Path.Combine(nativeDir, "hustler_game.dll")))
            {
                MessageBox.Show("Native PC builder tools (hustler_builder.exe, shadermaker.exe, hustler_game.dll) are missing in bin\\native\\.", "AMER — Native PC", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }
            string gameExe = string.IsNullOrEmpty(_gameDir) ? "" : Path.Combine(_gameDir, "game_scarlett_master.exe");
            if (!File.Exists(gameExe))
            {
                BrowseGameFolder();
                gameExe = string.IsNullOrEmpty(_gameDir) ? "" : Path.Combine(_gameDir, "game_scarlett_master.exe");
                if (!File.Exists(gameExe)) return;
            }
            long freeGb = GetFreeDiskGb(_larpRoot);
            if (freeGb < 3)
            {
                MessageBox.Show("At least 3 GB of free disk space is required in " + _larpRoot + " to build Native PC files.", "AMER — Native PC", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            if (HasNativeEngine(_larpRoot))
            {
                DialogResult dr = MessageBox.Show(
                    "Native PC files (AmerHustler.exe & render.pack) are already present.\nRebuild them from your game folder?",
                    "AMER — Rebuild Native PC",
                    MessageBoxButtons.YesNo,
                    MessageBoxIcon.Question);
                if (dr != DialogResult.Yes) return;
            }

            SwitchPage("Play");
            SetDownloadUiState(true, "Setting up Native PC (Step 1/2: building AmerHustler.exe)...");
            AppendLog("[SETUP] Starting Native PC setup from " + _gameDir);

            Thread t = new Thread(() =>
            {
                string err = null;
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
                Action<string> logLine = line =>
                {
                    if (string.IsNullOrWhiteSpace(line) || !IsHandleCreated || IsDisposed) return;
                    try { BeginInvoke(new Action(() => AppendLog("[NATIVE-SETUP] " + line))); } catch { }
                };

                try
                {
                    report(8, "Step 1/2: Building bin\\native\\AmerHustler.exe...");
                    int rc1 = RunToolProcess(builderExe, string.Format("pc-program \"{0}\" \"{1}\" \"AMER\"", gameExe, nativeExe), nativeDir, logLine, null);
                    if (rc1 != 0 || !File.Exists(nativeExe))
                        throw new InvalidOperationException("hustler_builder.exe failed (exit code " + rc1 + "). Check the Logs tab for details.");

                    report(20, "Step 2/2: Building bin\\native\\render.pack (this takes a few minutes)...");
                    int pctNow = 20;
                    int rc2 = RunToolProcess(shaderMakerExe, string.Format("make \"{0}\" \"{1}\"", _gameDir, renderPack), nativeDir, logLine, line =>
                    {
                        if (string.IsNullOrEmpty(line)) return;
                        Match pm = Regex.Match(line, @"(\d{1,3})\s*%");
                        if (pm.Success)
                        {
                            int parsed;
                            if (int.TryParse(pm.Groups[1].Value, out parsed))
                            {
                                int mapped = 20 + (int)(Math.Max(0, Math.Min(100, parsed)) * 0.75);
                                if (mapped > pctNow) { pctNow = mapped; report(pctNow, "Step 2/2: Building render.pack (" + parsed + "%)..."); }
                            }
                        }
                    });
                    if (rc2 != 0 || !File.Exists(renderPack))
                        throw new InvalidOperationException("shadermaker.exe failed (exit code " + rc2 + "). Check the Logs tab for details.");

                    report(98, "Finalizing Native PC configuration...");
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
                            AppendLog("[SETUP] Native PC setup failed: " + err);
                            RefreshReadiness();
                            MessageBox.Show("Native PC setup failed:\n" + err, "AMER — Native PC", MessageBoxButtons.OK, MessageBoxIcon.Error);
                        }
                        else
                        {
                            EnsureHighPerfGpuSilent(nativeExe);
                            string bindPath = KeybindManager.GetBindingsPath(_larpRoot, true);
                            if (!File.Exists(bindPath)) KeybindManager.ApplyGtaRdrPreset(bindPath, true, false);
                            _cfg.EngineMode = "Native PC";
                            SaveConfigSilent();
                            SyncEngineSpecificControls();
                            RefreshHeroCaptionAndTheme();
                            RefreshReadiness();
                            StartNvHeapCheckAsync();
                            AppendLog("[SETUP] Native PC setup complete (AmerHustler.exe & render.pack ready).");
                            MessageBox.Show(
                                "Native PC setup is complete!\n\nAmerHustler.exe and render.pack were built locally from your game folder. Click PLAY or Compile Shaders to get started.",
                                "AMER — Native PC Ready",
                                MessageBoxButtons.OK,
                                MessageBoxIcon.Information);
                        }
                    }));
                }
                catch { }
            }) { IsBackground = true };
            t.Start();
        }

        private static int RunToolProcess(string exePath, string arguments, string workingDir, Action<string> onLog, Action<string> onLine)
        {
            ProcessStartInfo psi = new ProcessStartInfo
            {
                FileName = exePath,
                Arguments = arguments,
                WorkingDirectory = workingDir,
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true
            };
            using (Process p = Process.Start(psi))
            {
                p.OutputDataReceived += (s, e) => { if (e.Data != null) { if (onLog != null) onLog(e.Data); if (onLine != null) onLine(e.Data); } };
                p.ErrorDataReceived += (s, e) => { if (e.Data != null) { if (onLog != null) onLog(e.Data); if (onLine != null) onLine(e.Data); } };
                p.BeginOutputReadLine();
                p.BeginErrorReadLine();
                p.WaitForExit();
                return p.ExitCode;
            }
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
            if (Process.GetProcessesByName("AmerHustler").Length > 0 || Process.GetProcessesByName("larp").Length > 0 || Process.GetProcessesByName("larp-legacy").Length > 0 || Process.GetProcessesByName("AmerAsli").Length > 0)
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
            if (staged == null || string.IsNullOrEmpty(staged.ExePath) || string.IsNullOrEmpty(staged.NewExePath))
                throw new InvalidOperationException("Invalid staged update metadata.");
            if (!File.Exists(staged.NewExePath))
                throw new FileNotFoundException("Staged launcher executable not found.", staged.NewExePath);

            string exe = staged.ExePath;
            string bak = exe + ".bak";
            string old = exe + ".old";

            try { if (File.Exists(exe)) File.Copy(exe, bak, true); } catch { }

            if (File.Exists(old))
            {
                try { File.Delete(old); }
                catch { old = exe + ".old." + Process.GetCurrentProcess().Id.ToString(CultureInfo.InvariantCulture); }
            }

            // Windows allows renaming a running executable within the same directory.
            // This avoids spawning PowerShell or cmd.exe helper scripts during self-update.
            File.Move(exe, old);
            try
            {
                File.Move(staged.NewExePath, exe);
            }
            catch
            {
                try { if (!File.Exists(exe) && File.Exists(old)) File.Move(old, exe); } catch { }
                throw;
            }

            try
            {
                if (!string.IsNullOrEmpty(staged.TempRoot) && Directory.Exists(staged.TempRoot))
                    Directory.Delete(staged.TempRoot, true);
            }
            catch { }

            string restartArgs = string.Format(CultureInfo.InvariantCulture, "--cleanup-update \"{0}\" \"{1}\"",
                old, staged.TempRoot ?? "");
            Process.Start(new ProcessStartInfo
            {
                FileName = exe,
                Arguments = restartArgs,
                WorkingDirectory = staged.LarpRoot,
                UseShellExecute = false
            });
        }

        public static void CleanupStaleUpdateArtifacts(string exePath, string[] args)
        {
            if (string.IsNullOrEmpty(exePath)) return;
            string exeDir = "";
            try { exeDir = Path.GetFullPath(Path.GetDirectoryName(exePath) ?? ""); } catch { return; }

            string argOld = null;
            string argTemp = null;
            if (args != null && args.Length >= 2 && string.Equals(args[0], "--cleanup-update", StringComparison.OrdinalIgnoreCase))
            {
                argOld = args[1];
                if (args.Length >= 3) argTemp = args[2];
            }

            string defaultOld = exePath + ".old";
            ThreadPool.QueueUserWorkItem(_ =>
            {
                for (int attempt = 0; attempt < 6; attempt++)
                {
                    bool allDone = true;
                    string[] candidates = string.IsNullOrEmpty(argOld) ? new string[] { defaultOld } : new string[] { defaultOld, argOld };
                    for (int i = 0; i < candidates.Length; i++)
                    {
                        string p = candidates[i];
                        if (string.IsNullOrEmpty(p) || !File.Exists(p)) continue;
                        try
                        {
                            string full = Path.GetFullPath(p);
                            string dir = Path.GetFullPath(Path.GetDirectoryName(full) ?? "");
                            string name = Path.GetFileName(full) ?? "";
                            if (string.Equals(dir, exeDir, StringComparison.OrdinalIgnoreCase) &&
                                name.IndexOf(".exe.old", StringComparison.OrdinalIgnoreCase) >= 0)
                            {
                                File.Delete(full);
                            }
                        }
                        catch { allDone = false; }
                    }

                    if (!string.IsNullOrEmpty(argTemp) && Directory.Exists(argTemp))
                    {
                        try
                        {
                            string tempBase = Path.GetFullPath(Path.GetTempPath()).TrimEnd('\\') + "\\";
                            string fullTemp = Path.GetFullPath(argTemp);
                            string folderName = Path.GetFileName(fullTemp.TrimEnd('\\')) ?? "";
                            if (fullTemp.StartsWith(tempBase, StringComparison.OrdinalIgnoreCase) &&
                                folderName.StartsWith("amer-update-", StringComparison.OrdinalIgnoreCase))
                            {
                                Directory.Delete(fullTemp, true);
                            }
                        }
                        catch { allDone = false; }
                    }

                    if (allDone) break;
                    Thread.Sleep(350);
                }
            });
        }

        private static string ResolveBundleRoot(string extractDir)
        {
            if (File.Exists(Path.Combine(extractDir, "AmerLauncher.exe"))) return extractDir;
            foreach (string sub in Directory.GetDirectories(extractDir))
            {
                if (File.Exists(Path.Combine(sub, "AmerLauncher.exe"))) return sub;
            }
            return extractDir;
        }

        private static string ComputeDirDxilDigest(string dir)
        {
            if (string.IsNullOrEmpty(dir) || !Directory.Exists(dir)) return "";
            try
            {
                var files = Directory.GetFiles(dir, "*.dxil", SearchOption.AllDirectories)
                    .OrderBy(p => p, StringComparer.OrdinalIgnoreCase).ToArray();
                StringBuilder sb = new StringBuilder();
                foreach (string f in files)
                {
                    FileInfo fi = new FileInfo(f);
                    string rel = f.Length > dir.Length ? f.Substring(dir.Length).TrimStart('\\', '/') : Path.GetFileName(f);
                    sb.Append(rel.ToLowerInvariant()).Append('|').Append(fi.Length).Append(';');
                }
                return sb.ToString();
            }
            catch { return ""; }
        }

        private static void InstallBundlePreservingUserData(string bundleRoot, string larpRoot)
        {
            // Backup current binaries once before replacing (Classic, Legacy, & Native PC)
            foreach (string binRel in new[] { @"bin\larp.exe", @"bin\legacy\larp-legacy.exe", @"bin\native\hustler_game.dll" })
            {
                string dstBin = Path.Combine(larpRoot, binRel);
                if (File.Exists(dstBin))
                {
                    try { File.Copy(dstBin, dstBin + ".before-update.bak", true); } catch { }
                }
            }

            string prevStdDigest = ComputeDirDxilDigest(Path.Combine(larpRoot, @"bin\shader-replace"));
            string prevLegDigest = ComputeDirDxilDigest(Path.Combine(larpRoot, @"bin\legacy\shader-replace"));

            // Replace validated .dxil + .views/.interface shader-replace sets cleanly (Classic, Legacy, & Native PC)
            foreach (string srRel in new[] { @"bin\shader-replace", @"bin\legacy\shader-replace", @"bin\native\swap", @"bin\native\shader-replace" })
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

            bool stdChanged = !string.Equals(prevStdDigest, ComputeDirDxilDigest(Path.Combine(larpRoot, @"bin\shader-replace")), StringComparison.Ordinal);
            bool legChanged = !string.Equals(prevLegDigest, ComputeDirDxilDigest(Path.Combine(larpRoot, @"bin\legacy\shader-replace")), StringComparison.Ordinal);
            try
            {
                if (stdChanged)
                {
                    DeleteWarmManifestsInCacheDir(Path.Combine(larpRoot, "cache"));
                    foreach (string relStamp in new[] { @"cache\shader-replace.stamp", @"cache\pipelines\amer-preloaded.txt" })
                    {
                        string p = Path.Combine(larpRoot, relStamp);
                        if (File.Exists(p)) File.Delete(p);
                    }
                    string pipeDir = Path.Combine(larpRoot, @"cache\pipelines");
                    if (Directory.Exists(pipeDir)) File.WriteAllText(Path.Combine(pipeDir, "amer-needs-preload.flag"), "update", new UTF8Encoding(false));
                }
                if (legChanged)
                {
                    DeleteWarmManifestsInCacheDir(Path.Combine(larpRoot, @"cache\legacy"));
                    foreach (string relStamp in new[] { @"cache\legacy\shader-replace.stamp", @"cache\legacy\pipelines\amer-preloaded.txt" })
                    {
                        string p = Path.Combine(larpRoot, relStamp);
                        if (File.Exists(p)) File.Delete(p);
                    }
                    string pipeDir = Path.Combine(larpRoot, @"cache\legacy\pipelines");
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

        public static InstallResult Install(string larpRoot, Action<int, string> report)
        {
            if (Process.GetProcessesByName("larp").Length > 0 || Process.GetProcessesByName("larp-legacy").Length > 0 || Process.GetProcessesByName("AmerAsli").Length > 0 || Process.GetProcessesByName("AmerHustler").Length > 0)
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

    // ========================================================================
    // Lightweight Discord Rich Presence (Local Named Pipe discord-ipc-0..9)
    // Zero external DLLs, 0% game FPS/VRAM impact, silently no-ops without Discord
    // ========================================================================
    internal sealed class DiscordRpcClient : IDisposable
    {
        internal const string ApplicationId = "1588743939924697090";
        internal const string LargeImageKey = "vi_icon";
        internal const string LargeImageText = "Grand Theft Auto VI";

        private const int OpHandshake = 0;
        private const int OpFrame = 1;
        private const int OpClose = 2;
        private const int OpPing = 3;
        private const int OpPong = 4;

        private readonly object _sync = new object();
        private ManualResetEventSlim _stopEvent;
        private Thread _worker;
        private long _startUnix;
        private bool _disposed;

        internal static long UtcUnixNow()
        {
            DateTime epoch = new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc);
            return (long)(DateTime.UtcNow - epoch).TotalSeconds;
        }

        internal static string BuildHandshakePayload()
        {
            return "{\"v\":1,\"client_id\":\"" + ApplicationId + "\"}";
        }

        internal static string BuildSetActivityPayload(int pid, long startUnixSec)
        {
            string nonce = Guid.NewGuid().ToString("N");
            return string.Format(
                CultureInfo.InvariantCulture,
                "{{\"cmd\":\"SET_ACTIVITY\",\"args\":{{\"pid\":{0},\"activity\":{{\"type\":0,\"timestamps\":{{\"start\":{1}}},\"assets\":{{\"large_image\":\"{2}\",\"large_text\":\"{3}\"}}}}}},\"nonce\":\"{4}\"}}",
                pid, startUnixSec, LargeImageKey, LargeImageText, nonce);
        }

        internal static string BuildClearActivityPayload(int pid)
        {
            string nonce = Guid.NewGuid().ToString("N");
            return string.Format(
                CultureInfo.InvariantCulture,
                "{{\"cmd\":\"SET_ACTIVITY\",\"args\":{{\"pid\":{0},\"activity\":null}},\"nonce\":\"{1}\"}}",
                pid, nonce);
        }

        public void Start(long startUnixSec)
        {
            Thread oldWorker = null;
            ManualResetEventSlim oldStop = null;
            lock (_sync)
            {
                if (_disposed) return;
                if (_worker != null && _worker.IsAlive && _startUnix == startUnixSec && _stopEvent != null && !_stopEvent.IsSet)
                    return;
                oldWorker = _worker;
                oldStop = _stopEvent;
                if (oldStop != null) { try { oldStop.Set(); } catch { } }
                _startUnix = startUnixSec > 0 ? startUnixSec : UtcUnixNow();
                ManualResetEventSlim stopEvt = new ManualResetEventSlim(false);
                _stopEvent = stopEvt;
                long capturedStart = _startUnix;
                Thread t = new Thread(() => RunLoop(stopEvt, capturedStart))
                {
                    IsBackground = true,
                    Name = "AmerDiscordRpc"
                };
                _worker = t;
                t.Start();
            }
            if (oldWorker != null && oldWorker.IsAlive)
            {
                try { oldWorker.Join(200); } catch { }
            }
            if (oldStop != null && (oldWorker == null || !oldWorker.IsAlive))
            {
                try { oldStop.Dispose(); } catch { }
            }
        }

        public void Stop()
        {
            Thread w = null;
            ManualResetEventSlim stopEvt = null;
            lock (_sync)
            {
                w = _worker;
                stopEvt = _stopEvent;
                _worker = null;
                _stopEvent = null;
                if (stopEvt != null) { try { stopEvt.Set(); } catch { } }
            }
            if (w != null && w.IsAlive)
            {
                try { w.Join(400); } catch { }
            }
            if (stopEvt != null && (w == null || !w.IsAlive))
            {
                try { stopEvt.Dispose(); } catch { }
            }
        }

        public void Dispose()
        {
            lock (_sync)
            {
                if (_disposed) return;
                _disposed = true;
            }
            Stop();
        }

        private static void RunLoop(ManualResetEventSlim stopEvt, long startUnixSec)
        {
            int pid = 0;
            try { pid = Process.GetCurrentProcess().Id; } catch { }
            while (!stopEvt.IsSet)
            {
                NamedPipeClientStream pipe = TryConnectPipe(stopEvt);
                if (pipe == null)
                {
                    WaitOrStop(stopEvt, 15000);
                    continue;
                }

                try
                {
                    if (!WriteFrame(pipe, OpHandshake, BuildHandshakePayload()))
                        throw new IOException("Handshake write failed.");

                    int op;
                    byte[] payload;
                    if (!ReadFrame(pipe, stopEvt, 4000, out op, out payload) || op == OpClose)
                        throw new IOException("Handshake reply failed.");

                    if (!WriteFrame(pipe, OpFrame, BuildSetActivityPayload(pid, startUnixSec)))
                        throw new IOException("SetActivity write failed.");

                    while (!stopEvt.IsSet && pipe.IsConnected)
                    {
                        if (!ReadFrame(pipe, stopEvt, Timeout.Infinite, out op, out payload))
                            break;
                        if (op == OpPing)
                        {
                            WriteFrameRaw(pipe, OpPong, payload ?? new byte[0]);
                        }
                        else if (op == OpClose)
                        {
                            break;
                        }
                    }

                    if (stopEvt.IsSet && pipe.IsConnected)
                    {
                        try { WriteFrame(pipe, OpFrame, BuildClearActivityPayload(pid), 150); } catch { }
                        try { WriteFrame(pipe, OpClose, "{}", 100); } catch { }
                    }
                }
                catch
                {
                    // Silent by design: Discord closed/restarted or unavailable
                }
                finally
                {
                    try { pipe.Dispose(); } catch { }
                }

                if (!stopEvt.IsSet) WaitOrStop(stopEvt, 15000);
            }
        }

        private static NamedPipeClientStream TryConnectPipe(ManualResetEventSlim stopEvt)
        {
            for (int i = 0; i < 10 && !stopEvt.IsSet; i++)
            {
                NamedPipeClientStream pipe = null;
                try
                {
                    pipe = new NamedPipeClientStream(".", "discord-ipc-" + i, PipeDirection.InOut, PipeOptions.Asynchronous);
                    pipe.Connect(60);
                    if (pipe.IsConnected) return pipe;
                    pipe.Dispose();
                }
                catch
                {
                    if (pipe != null) { try { pipe.Dispose(); } catch { } }
                }
            }
            return null;
        }

        private static void WaitOrStop(ManualResetEventSlim stopEvt, int ms)
        {
            try { stopEvt.Wait(ms); } catch { }
        }

        private static bool WriteFrame(NamedPipeClientStream pipe, int opcode, string json, int timeoutMs = 2000)
        {
            byte[] data = Encoding.UTF8.GetBytes(json ?? "");
            return WriteFrameRaw(pipe, opcode, data, timeoutMs);
        }

        private static bool WriteFrameRaw(NamedPipeClientStream pipe, int opcode, byte[] data, int timeoutMs = 2000)
        {
            if (pipe == null || !pipe.IsConnected) return false;
            byte[] frame = new byte[8 + data.Length];
            WriteInt32Le(frame, 0, opcode);
            WriteInt32Le(frame, 4, data.Length);
            if (data.Length > 0) Buffer.BlockCopy(data, 0, frame, 8, data.Length);
            IAsyncResult aw = pipe.BeginWrite(frame, 0, frame.Length, null, null);
            if (!aw.AsyncWaitHandle.WaitOne(timeoutMs)) return false;
            pipe.EndWrite(aw);
            return true;
        }

        private static bool ReadFrame(NamedPipeClientStream pipe, ManualResetEventSlim stopEvt, int headerTimeoutMs, out int opcode, out byte[] payload)
        {
            opcode = 0;
            payload = null;

            byte[] header = new byte[8];
            if (!ReadExact(pipe, stopEvt, header, 0, 8, headerTimeoutMs))
                return false;

            opcode = ReadInt32Le(header, 0);
            int len = ReadInt32Le(header, 4);
            if (len < 0 || len > 1024 * 1024) return false;
            if (len == 0)
            {
                payload = new byte[0];
                return true;
            }

            byte[] body = new byte[len];
            if (!ReadExact(pipe, stopEvt, body, 0, len, 4000))
                return false;
            payload = body;
            return true;
        }

        private static bool ReadExact(NamedPipeClientStream pipe, ManualResetEventSlim stopEvt, byte[] buf, int offset, int count, int timeoutMs)
        {
            Stopwatch sw = timeoutMs > 0 ? Stopwatch.StartNew() : null;
            int got = 0;
            while (got < count)
            {
                if (stopEvt.IsSet || !pipe.IsConnected) return false;
                IAsyncResult ar = pipe.BeginRead(buf, offset + got, count - got, null, null);
                WaitHandle[] handles = new WaitHandle[] { ar.AsyncWaitHandle, stopEvt.WaitHandle };
                while (true)
                {
                    int sliceMs = 500;
                    if (sw != null)
                    {
                        int rem = timeoutMs - (int)sw.ElapsedMilliseconds;
                        if (rem <= 0) return false;
                        if (rem < sliceMs) sliceMs = rem;
                    }
                    int idx = WaitHandle.WaitAny(handles, sliceMs);
                    if (idx == 0)
                    {
                        int n = pipe.EndRead(ar);
                        if (n <= 0) return false;
                        got += n;
                        break;
                    }
                    if (idx == 1 || !pipe.IsConnected)
                    {
                        return false;
                    }
                }
            }
            return true;
        }

        private static void WriteInt32Le(byte[] buf, int offset, int value)
        {
            buf[offset] = (byte)(value & 0xFF);
            buf[offset + 1] = (byte)((value >> 8) & 0xFF);
            buf[offset + 2] = (byte)((value >> 16) & 0xFF);
            buf[offset + 3] = (byte)((value >> 24) & 0xFF);
        }

        private static int ReadInt32Le(byte[] buf, int offset)
        {
            return buf[offset]
                | (buf[offset + 1] << 8)
                | (buf[offset + 2] << 16)
                | (buf[offset + 3] << 24);
        }
    }
}
