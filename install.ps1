<#
.SYNOPSIS
  Builds Limitbar, installs it for the current user, starts it and (by default)
  registers it to start with Windows. Run again to upgrade in place.
.PARAMETER Exe
  Install this already-built limitbar.exe (for example one downloaded from a
  release) instead of building from source.
.PARAMETER NoStartup
  Do not add the "start with Windows" entry.
.PARAMETER Uninstall
  Stop Limitbar, remove the startup entry, the installed exe and its cached state.
#>
param([string]$Exe, [switch]$NoStartup, [switch]$Uninstall)
$ErrorActionPreference = 'Stop'

$dest = Join-Path $env:LOCALAPPDATA 'Programs\Limitbar'
$installed = Join-Path $dest 'limitbar.exe'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'

# Limitbar copies in this Windows session only; another signed-in user's widget
# is theirs and must neither block nor satisfy this install.
function Get-SessionLimitbar {
    $session = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
    @(Get-Process limitbar -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session })
}

function Stop-Limitbar([string]$StopExe = $installed) {
    if ($StopExe -and (Test-Path $StopExe)) { & $StopExe --exit }
    $deadline = (Get-Date).AddSeconds(5)
    while ((Get-SessionLimitbar) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    if (Get-SessionLimitbar) {
        throw 'Existing limitbar.exe did not exit within 5 seconds.'
    }
}

function Start-OnDefaultDesktop([string]$Target) {
    if (-not ([System.Management.Automation.PSTypeName]'LimitbarDesktopLaunch').Type) {
        Add-Type @"
using System;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
public static class LimitbarDesktopLaunch {
    [ComImport, Guid("85CB6900-4D95-11CF-960C-0080C7F4EE85"), InterfaceType(ComInterfaceType.InterfaceIsDual)]
    interface IShellWindows {
        int Count { get; }
        [return: MarshalAs(UnmanagedType.IDispatch)] object Item(object index);
        [return: MarshalAs(UnmanagedType.IUnknown)] object _NewEnum();
        void Register([MarshalAs(UnmanagedType.IDispatch)] object pid, int hwnd, int swClass, out int plCookie);
        void RegisterPending(int lThreadId, ref object pvarloc, ref object pvarlocRoot, int swClass, out int plCookie);
        void Revoke(int lCookie);
        void OnNavigate(int lCookie, ref object pvarloc);
        void OnActivated(int lCookie, bool fActive);
        [return: MarshalAs(UnmanagedType.IDispatch)] object FindWindowSW(ref object pvarloc, ref object pvarlocRoot, int swClass, out int pHWND, int swfwOptions);
    }
    [ComImport, Guid("6D5140C1-7436-11CE-8034-00AA006009FA"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IServiceProvider {
        void QueryService(ref Guid guidService, ref Guid riid, [MarshalAs(UnmanagedType.IUnknown)] out object ppvObject);
    }
    [ComImport, Guid("000214E2-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellBrowser {
        void _v0(); void _v1(); void _v2(); void _v3(); void _v4(); void _v5(); void _v6(); void _v7(); void _v8(); void _v9(); void _v10(); void _v11();
        void QueryActiveShellView([MarshalAs(UnmanagedType.IUnknown)] out object ppshv);
    }
    [ComImport, Guid("000214E3-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellView {
        void _v0(); void _v1(); void _v2(); void _v3(); void _v4(); void _v5(); void _v6(); void _v7(); void _v8(); void _v9(); void _v10(); void _v11();
        void GetItemObject(uint uItem, ref Guid riid, [MarshalAs(UnmanagedType.IUnknown)] out object ppv);
    }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFOW {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2;
        public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION {
        public IntPtr hProcess, hThread;
        public int dwProcessId, dwThreadId;
    }
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string dir, ref STARTUPINFOW si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr h);
    public static bool StartViaShell(string target) {
        try {
            Type t = Type.GetTypeFromCLSID(new Guid("9BA05972-F6A8-11CF-A442-00A0C90A8F39"));
            var sw = (IShellWindows)Activator.CreateInstance(t);
            object empty = Type.Missing;
            int hwnd;
            object disp = sw.FindWindowSW(ref empty, ref empty, 8, out hwnd, 1);
            if (disp == null) return false;
            var sp = (IServiceProvider)disp;
            Guid sidTop = new Guid("4C96BE40-915C-11CF-99D3-00AA004AE837");
            Guid iidSb = new Guid("000214E2-0000-0000-C000-000000000046");
            object sbObj;
            sp.QueryService(ref sidTop, ref iidSb, out sbObj);
            var sb = (IShellBrowser)sbObj;
            object svObj;
            sb.QueryActiveShellView(out svObj);
            var sv = (IShellView)svObj;
            Guid iidDisp = new Guid("00020400-0000-0000-C000-000000000046");
            object folderView;
            sv.GetItemObject(0, ref iidDisp, out folderView);
            object app = folderView.GetType().InvokeMember("Application", BindingFlags.GetProperty, null, folderView, null);
            if (app == null) return false;
            app.GetType().InvokeMember("ShellExecute", BindingFlags.InvokeMethod, null, app, new object[] { target, "", "", "open", 1 });
            return true;
        } catch {
            return false;
        }
    }
    public static bool Start(string app, string cmdLine, string desktop) {
        var si = new STARTUPINFOW();
        si.cb = Marshal.SizeOf(typeof(STARTUPINFOW));
        si.lpDesktop = desktop;
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(app, new StringBuilder(cmdLine), IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, null, ref si, out pi)) {
            return false;
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        return true;
    }
}
"@
    }
    $launched = [LimitbarDesktopLaunch]::StartViaShell($Target)
    if (-not $launched) {
        $explorer = Join-Path $env:WINDIR 'explorer.exe'
        $launched = [LimitbarDesktopLaunch]::Start($explorer, "`"$explorer`" `"$Target`"", 'WinSta0\Default')
        if (-not $launched) {
            Start-Process explorer.exe -ArgumentList "`"$Target`""
        }
    }
    $deadline = (Get-Date).AddSeconds(10)
    while (-not (Get-SessionLimitbar) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    if (-not (Get-SessionLimitbar)) {
        if (-not [LimitbarDesktopLaunch]::Start($Target, "`"$Target`"", 'WinSta0\Default')) {
            Start-Process $Target
        }
    }
}

if ($Uninstall) {
    Stop-Limitbar $installed
    Remove-ItemProperty -Path $runKey -Name Limitbar -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $dest -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force (Join-Path $env:LOCALAPPDATA 'Limitbar') -ErrorAction SilentlyContinue
    Write-Host 'Limitbar uninstalled (config in %APPDATA%\Limitbar, if any, was kept).'
    return
}

if ($Exe) {
    $built = (Resolve-Path $Exe).Path
} else {
    Push-Location $PSScriptRoot
    try {
        cargo build --release
        if ($LASTEXITCODE) { throw 'cargo build failed' }
        $targetDir = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
        $built = Join-Path $targetDir 'release\limitbar.exe'
    } finally { Pop-Location }
}

Stop-Limitbar $built
New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item $built $installed -Force

if ($NoStartup) {
    Remove-ItemProperty -Path $runKey -Name Limitbar -ErrorAction SilentlyContinue
} else {
    Set-ItemProperty -Path $runKey -Name Limitbar -Value "`"$installed`""
}
# Started on WinSta0\Default through Explorer so the widget reaches the user's
# taskbar and outlives this shell even when invoked from an isolated desktop/job.
Start-OnDefaultDesktop $installed
Write-Host "Limitbar installed to $installed and started."
