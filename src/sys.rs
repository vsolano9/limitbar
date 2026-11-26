//! Small Win32 helpers: registry, startup entry, desktop targeting, local time text, URLs.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME, HWND, LPARAM, SYSTEMTIME};
use windows_sys::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ENUMERATE, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, EnumDesktopWindows, EnumDesktopsW, GetProcessWindowStation,
    GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenDesktopW, SetThreadDesktop, UOI_NAME,
};
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{CreateProcessW, GetCurrentThreadId, PROCESS_INFORMATION, STARTUPINFOW};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetClassNameW, PostMessageW, SW_SHOWNORMAL};
use windows_sys::core::BOOL;

use crate::wide;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "Limitbar";

fn reg_dword(subkey: &str, value: &str) -> Option<u32> {
    let mut data = 0u32;
    let mut size = 4u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(subkey).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut data as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    (rc == ERROR_SUCCESS).then_some(data)
}

fn reg_string(subkey: &str, value: &str) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(subkey).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// The taskbar follows the system (not app) colour mode.
pub fn light_taskbar() -> bool {
    reg_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme") == Some(1)
}

/// Windows 11 "Taskbar alignment: Left" puts Start where the widget would go.
pub fn taskbar_left_aligned() -> bool {
    reg_dword(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "TaskbarAl") == Some(0)
}

pub fn exe_path() -> String {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetModuleFileNameW(null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

pub fn startup_enabled() -> bool {
    let exe = exe_path().to_lowercase();
    reg_string(RUN_KEY, RUN_NAME).is_some_and(|v| v.to_lowercase().contains(&exe))
}

pub fn set_startup(on: bool) {
    unsafe {
        if on {
            let cmd = wide(&format!("\"{}\"", exe_path()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                wide(RUN_KEY).as_ptr(),
                wide(RUN_NAME).as_ptr(),
                REG_SZ,
                cmd.as_ptr() as *const c_void,
                (cmd.len() * 2) as u32,
            );
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(RUN_NAME).as_ptr());
        }
    }
}

fn local_systemtime(unix: i64) -> Option<SYSTEMTIME> {
    let ticks = (unix + 11_644_473_600).checked_mul(10_000_000)? as u64;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        (FileTimeToSystemTime(&ft, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) != 0).then_some(local)
    }
}

/// Clock time in the user's own format, e.g. `11:59 PM` or `23:59`.
pub fn clock(unix: i64) -> String {
    let Some(st) = local_systemtime(unix) else { return String::new() };
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(null(), TIME_NOSECONDS, &st, null(), buf.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
}

/// `Tue 9:00 PM`, just the clock time when it falls today, or `Tue Oct 27
/// 9:00 PM` when it is six or more days away (a weekday alone is ambiguous).
pub fn day_clock(unix: i64, now: i64) -> String {
    let (Some(st), Some(today)) = (local_systemtime(unix), local_systemtime(now)) else { return String::new() };
    if (st.wYear, st.wMonth, st.wDay) == (today.wYear, today.wMonth, today.wDay) {
        return clock(unix);
    }
    let mut buf = [0u16; 32];
    let fmt = wide(if (unix - now).abs() >= 6 * 86_400 { "ddd MMM d" } else { "ddd" });
    let n = unsafe { GetDateFormatEx(null(), 0, &st, fmt.as_ptr(), buf.as_mut_ptr(), 32, null()) };
    format!("{} {}", String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]), clock(unix))
}

pub fn open_url(url: &str) {
    unsafe {
        ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(url).as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
}

/// Opens a text file in its associated editor, or Notepad when `.json` has
/// no association.
pub fn open_text_file(path: &str) {
    unsafe {
        let r = ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(path).as_ptr(), null(), null(), SW_SHOWNORMAL);
        if (r as isize) <= 32 {
            let quoted = wide(&format!("\"{path}\""));
            ShellExecuteW(null_mut(), wide("open").as_ptr(), wide("notepad.exe").as_ptr(), quoted.as_ptr(), null(), SW_SHOWNORMAL);
        }
    }
}

fn desktop_name(hdesk: HDESK) -> Option<String> {
    if hdesk.is_null() {
        return None;
    }
    let mut buf = [0u16; 256];
    let mut needed = 0u32;
    let ok =
        unsafe { GetUserObjectInformationW(hdesk as _, UOI_NAME, buf.as_mut_ptr() as *mut c_void, (buf.len() * 2) as u32, &mut needed) };
    if ok == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// True when the calling thread is on `WinSta0\Default` (or desktop name cannot be queried).
pub fn on_default_desktop() -> bool {
    let hdesk = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    desktop_name(hdesk).is_none_or(|name| name.eq_ignore_ascii_case("Default"))
}

unsafe extern "system" fn enum_desktop_proc(name: *const u16, lparam: LPARAM) -> BOOL {
    if !name.is_null() {
        let mut len = 0usize;
        while len < 512 && unsafe { *name.add(len) } != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, len) });
        unsafe { (&mut *(lparam as *mut Vec<String>)).push(s) };
    }
    1
}

fn list_desktops() -> Vec<String> {
    let hwinsta = unsafe { GetProcessWindowStation() };
    if hwinsta.is_null() {
        return Vec::new();
    }
    let mut names = Vec::<String>::new();
    unsafe { EnumDesktopsW(hwinsta, Some(enum_desktop_proc), &mut names as *mut Vec<String> as LPARAM) };
    names.sort_by_key(|d| usize::from(!d.eq_ignore_ascii_case("default")));
    names
}

/// Finds a top-level window of `class` on the current desktop or any accessible
/// desktop in the current window station and posts `msg` to it.
/// Must be called before the calling thread creates any windows or hooks.
pub fn signal_window_any_desktop(class: &str, msg: u32) -> bool {
    let cls = wide(class);
    let hwnd = unsafe { FindWindowW(cls.as_ptr(), null()) };
    if !hwnd.is_null() {
        unsafe { PostMessageW(hwnd, msg, 0, 0) };
        return true;
    }
    let orig = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    if orig.is_null() {
        return false;
    }
    for name in list_desktops() {
        let hdesk = unsafe { OpenDesktopW(wide(&name).as_ptr(), 0, 0, DESKTOP_ENUMERATE | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS) };
        if hdesk.is_null() {
            continue;
        }
        let mut found = false;
        if unsafe { SetThreadDesktop(hdesk) } != 0 {
            let hwnd = unsafe { FindWindowW(cls.as_ptr(), null()) };
            if !hwnd.is_null() {
                unsafe { PostMessageW(hwnd, msg, 0, 0) };
                found = true;
            }
            unsafe { SetThreadDesktop(orig) };
        }
        unsafe { CloseDesktop(hdesk) };
        if found {
            return true;
        }
    }
    false
}

unsafe extern "system" fn find_taskbar_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
    if String::from_utf16_lossy(&buf[..n]) == "Shell_TrayWnd" {
        unsafe { *(lparam as *mut bool) = true };
        return 0;
    }
    1
}

/// True when `WinSta0\Default` exists, can be inspected, and currently hosts `Shell_TrayWnd`.
/// Uses `FindWindowW` via `SetThreadDesktop` when the calling thread has no windows yet
/// (since `EnumDesktopWindows` omits taskbar windows while elevated in band `ZBID_IMMERSIVE_MOGO`),
/// falling back to `EnumDesktopWindows` otherwise.
pub fn default_desktop_has_taskbar() -> bool {
    let mut hdesk = unsafe { OpenDesktopW(wide("Default").as_ptr(), 0, 0, DESKTOP_ENUMERATE | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS) };
    if hdesk.is_null() {
        hdesk = unsafe { OpenDesktopW(wide("Default").as_ptr(), 0, 0, DESKTOP_ENUMERATE | DESKTOP_READOBJECTS) };
    }
    if hdesk.is_null() {
        return false;
    }
    let orig = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    if !orig.is_null() && unsafe { SetThreadDesktop(hdesk) } != 0 {
        let found = !unsafe { FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()) }.is_null();
        unsafe {
            SetThreadDesktop(orig);
            CloseDesktop(hdesk);
        }
        return found;
    }
    let mut found = false;
    unsafe {
        EnumDesktopWindows(hdesk, Some(find_taskbar_proc), &mut found as *mut bool as LPARAM);
        CloseDesktop(hdesk);
    }
    found
}

fn windows_explorer_path() -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n > 0 && n < buf.len() {
        format!("{}\\explorer.exe", String::from_utf16_lossy(&buf[..n]).trim_end_matches('\\'))
    } else {
        "explorer.exe".into()
    }
}

fn spawn_on_default_desktop(app: Option<&str>, cmdline: &str) -> bool {
    let mut desktop = wide(r"WinSta0\Default");
    let app_wide = app.map(wide);
    let mut cmd = wide(cmdline);
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    si.lpDesktop = desktop.as_mut_ptr();
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        CreateProcessW(
            app_wide.as_ref().map_or(null(), |w| w.as_ptr()),
            cmd.as_mut_ptr(),
            null(),
            null(),
            0,
            0,
            null(),
            null(),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return false;
    }
    unsafe {
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    true
}

/// Launches the current executable onto `WinSta0\Default` through Windows Explorer
/// (falling back to a direct launch on `WinSta0\Default`) so it docks into the
/// user's taskbar and outlives an agent shell job object.
pub fn relaunch_on_default_desktop() -> bool {
    let exe = exe_path();
    let explorer = windows_explorer_path();
    let app = std::path::Path::new(&explorer).is_absolute().then_some(explorer.as_str());
    spawn_on_default_desktop(app, &format!("\"{explorer}\" \"{exe}\"")) || spawn_on_default_desktop(Some(&exe), &format!("\"{exe}\""))
}
