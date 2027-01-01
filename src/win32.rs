#![allow(
    non_snake_case,
    non_camel_case_types,
    dead_code,
    clippy::upper_case_acronyms
)]

pub use crate::backend::{Rect as RECT, UiaSnapshot, WindowInfo};
use crate::png_enc::encode_bgra_scaled_to_png;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

type HWND = isize;
type HDC = isize;
type HBITMAP = isize;
type HGDIOBJ = isize;
type HANDLE = isize;
type BOOL = i32;
type DWORD = u32;
type WORD = u16;
type LONG = i32;
type HRESULT = i32;
type BSTR = *mut u16;

// RECT is re-exported from crate::backend::Rect (#[repr(C)], i32 x 4).

#[repr(C)]
#[derive(Clone, Copy)]
struct GUID {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct BITMAPINFOHEADER {
    biSize: DWORD,
    biWidth: LONG,
    biHeight: LONG,
    biPlanes: WORD,
    biBitCount: WORD,
    biCompression: DWORD,
    biSizeImage: DWORD,
    biXPelsPerMeter: LONG,
    biYPelsPerMeter: LONG,
    biClrUsed: DWORD,
    biClrImportant: DWORD,
}

#[repr(C)]
struct BITMAPINFO {
    bmiHeader: BITMAPINFOHEADER,
    bmiColors: [DWORD; 1],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MOUSEINPUT {
    dx: LONG,
    dy: LONG,
    mouseData: DWORD,
    dwFlags: DWORD,
    time: DWORD,
    dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KEYBDINPUT {
    wVk: WORD,
    wScan: WORD,
    dwFlags: DWORD,
    time: DWORD,
    dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
union INPUT_UNION {
    mi: MOUSEINPUT,
    ki: KEYBDINPUT,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct INPUT {
    r#type: DWORD,
    u: INPUT_UNION,
}

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(lpEnumFunc: extern "system" fn(HWND, isize) -> BOOL, lParam: isize) -> BOOL;
    fn IsWindowVisible(hWnd: HWND) -> BOOL;
    fn IsIconic(hWnd: HWND) -> BOOL;
    fn GetWindowTextW(hWnd: HWND, lpString: *mut u16, nMaxCount: i32) -> i32;
    fn GetWindowThreadProcessId(hWnd: HWND, lpdwProcessId: *mut DWORD) -> DWORD;
    fn GetWindowRect(hWnd: HWND, lpRect: *mut RECT) -> BOOL;
    fn GetDC(hWnd: HWND) -> HDC;
    fn ReleaseDC(hWnd: HWND, hDC: HDC) -> i32;
    fn PrintWindow(hWnd: HWND, hdcBlt: HDC, nFlags: u32) -> BOOL;
    fn GetForegroundWindow() -> HWND;
    fn AttachThreadInput(idAttach: DWORD, idAttachTo: DWORD, fAttach: BOOL) -> BOOL;
    fn BringWindowToTop(hWnd: HWND) -> BOOL;
    fn SetForegroundWindow(hWnd: HWND) -> BOOL;
    fn ShowWindow(hWnd: HWND, nCmdShow: i32) -> BOOL;
    fn SetCursorPos(X: i32, Y: i32) -> BOOL;
    fn SendInput(cInputs: u32, pInputs: *const INPUT, cbSize: i32) -> u32;
    fn GetSystemMetrics(nIndex: i32) -> i32;
    fn SetProcessDpiAwarenessContext(value: isize) -> BOOL;
    fn SetProcessDPIAware() -> BOOL;
    fn GetWindow(hWnd: HWND, uCmd: u32) -> HWND;
    fn GetClassNameW(hWnd: HWND, lpClassName: *mut u16, nMaxCount: i32) -> i32;
    fn SendMessageTimeoutW(
        hWnd: HWND,
        Msg: u32,
        wParam: usize,
        lParam: isize,
        fuFlags: u32,
        uTimeout: u32,
        lpdwResult: *mut usize,
    ) -> isize;
}

pub fn init_dpi_awareness() {
    unsafe {
        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4
        if SetProcessDpiAwarenessContext(-4isize) == 0 {
            let _ = SetProcessDPIAware();
        }
    }
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: HWND,
        lpOperation: *const u16,
        lpFile: *const u16,
        lpParameters: *const u16,
        lpDirectory: *const u16,
        nShowCmd: i32,
    ) -> isize;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: HDC) -> HDC;
    fn DeleteDC(hdc: HDC) -> BOOL;
    fn CreateCompatibleBitmap(hdc: HDC, cx: i32, cy: i32) -> HBITMAP;
    fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    fn DeleteObject(ho: HGDIOBJ) -> BOOL;
    fn BitBlt(
        hdc: HDC,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        hdcSrc: HDC,
        x1: i32,
        y1: i32,
        rop: DWORD,
    ) -> BOOL;
    fn GetDIBits(
        hdc: HDC,
        hbm: HBITMAP,
        start: u32,
        cLines: u32,
        lpvBits: *mut c_void,
        lpbmi: *mut BITMAPINFO,
        usage: u32,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> DWORD;
    fn OpenProcess(dwDesiredAccess: DWORD, bInheritHandle: BOOL, dwProcessId: DWORD) -> HANDLE;
    fn CloseHandle(hObject: HANDLE) -> BOOL;
    fn LoadLibraryA(lpLibFileName: *const u8) -> HANDLE;
    fn GetProcAddress(hModule: HANDLE, lpProcName: *const u8) -> *const c_void;
    fn QueryFullProcessImageNameW(
        hProcess: HANDLE,
        dwFlags: DWORD,
        lpExeName: *mut u16,
        lpdwSize: *mut DWORD,
    ) -> BOOL;
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pvReserved: *mut c_void, dwCoInit: DWORD) -> HRESULT;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const GUID,
        pUnkOuter: *mut c_void,
        dwClsContext: DWORD,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

#[link(name = "oleaut32")]
extern "system" {
    fn SysAllocStringLen(strIn: *const u16, ui: u32) -> BSTR;
    fn SysFreeString(bstrString: BSTR);
    fn SysStringLen(pbstr: BSTR) -> u32;
}

type DwmGetWindowAttributeFn = unsafe extern "system" fn(
    hwnd: HWND,
    dwAttribute: DWORD,
    pvAttribute: *mut c_void,
    cbAttribute: DWORD,
) -> HRESULT;

fn dwm_get_window_attribute_fn() -> Option<DwmGetWindowAttributeFn> {
    static FN: OnceLock<Option<DwmGetWindowAttributeFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        let hmod = LoadLibraryA(c"dwmapi.dll".as_ptr().cast::<u8>());
        if hmod == 0 {
            return None;
        }
        let proc = GetProcAddress(hmod, c"DwmGetWindowAttribute".as_ptr().cast::<u8>());
        if proc.is_null() {
            return None;
        }
        Some(std::mem::transmute::<*const c_void, DwmGetWindowAttributeFn>(proc))
    })
}

struct CoInitGuard {
    should_uninit: bool,
}

impl CoInitGuard {
    unsafe fn init_mta() -> Self {
        let hr = CoInitializeEx(null_mut(), 0);
        Self {
            should_uninit: hr == 0 || hr == 1,
        }
    }
}

impl Drop for CoInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    const DWMWA_CLOAKED: DWORD = 14;
    let Some(f) = dwm_get_window_attribute_fn() else {
        return false;
    };
    let mut cloaked: DWORD = 0;
    unsafe {
        let hr = f(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut DWORD) as *mut c_void,
            size_of::<DWORD>() as DWORD,
        );
        hr >= 0 && cloaked != 0
    }
}

// WindowInfo is re-exported from crate::backend::WindowInfo.

fn process_name_from_pid(pid: u32) -> String {
    unsafe {
        const PROCESS_QUERY_LIMITED_INFORMATION: DWORD = 0x1000;
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h == 0 {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let mut len: DWORD = buf.len() as DWORD;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 || len == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string()
    }
}

extern "system" fn enum_windows_cb(hwnd: HWND, lparam: isize) -> BOOL {
    let _ = std::panic::catch_unwind(|| unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || is_window_cloaked(hwnd) {
            return;
        }
        let mut title_buf = [0u16; 512];
        let tlen = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        if tlen <= 0 {
            return;
        }
        let title = String::from_utf16_lossy(&title_buf[..tlen as usize]);
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return;
        }
        if (rect.right - rect.left) < 40 || (rect.bottom - rect.top) < 30 {
            return;
        }
        let mut pid: DWORD = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let process = process_name_from_pid(pid);
        let list = &mut *(lparam as *mut Vec<WindowInfo>);
        list.push(WindowInfo {
            hwnd,
            pid,
            process,
            title,
            rect,
        });
    });
    1
}

pub fn list_windows() -> Vec<WindowInfo> {
    let mut wins: Vec<WindowInfo> = Vec::new();
    unsafe {
        EnumWindows(
            enum_windows_cb,
            (&mut wins as *mut Vec<WindowInfo>) as isize,
        );
    }
    wins
}

pub fn resolve_target_window(
    app_query: &str,
    explicit_pid: Option<u32>,
) -> Result<WindowInfo, String> {
    let wins = list_windows();
    if let Some(pid) = explicit_pid {
        if let Some(w) = wins
            .iter()
            .find(|w| w.pid == pid && w.title != "搜索栏" && w.title != "Search Bar")
        {
            return Ok(w.clone());
        }
    }
    let q = app_query.to_lowercase();
    let is_edge = q.contains("edge") || q.contains("msedge");

    let mut matches: Vec<WindowInfo> = wins
        .into_iter()
        .filter(|w| {
            if w.title == "搜索栏" || w.title == "Search Bar" || w.title.trim().is_empty() {
                return false;
            }
            let pl = w.process.to_lowercase();
            let tl = w.title.to_lowercase();
            if is_edge {
                pl.contains("msedge") || tl.contains("edge")
            } else {
                pl.contains(&q) || tl.contains(&q)
            }
        })
        .collect();

    if matches.is_empty() {
        return Err(format!("No visible window matched '{app_query}'"));
    }
    // Prefer largest window area (main browser/app window over tiny helper windows)
    matches.sort_by_key(|w| {
        let area = ((w.rect.right - w.rect.left) as i64) * ((w.rect.bottom - w.rect.top) as i64);
        std::cmp::Reverse(area)
    });
    Ok(matches.remove(0))
}

fn window_class_name(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if n <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }
}

/// Resolves the active target window for the current turn.
/// If a child/owned dialog (e.g. Windows #32770 Open File dialog) or same-PID popup
/// (e.g. Google OAuth popup in Edge) is currently visible in the foreground, target it
/// instead of yanking the main browser window back on top of it.
pub fn resolve_active_target(base: &WindowInfo) -> WindowInfo {
    unsafe {
        let fg = GetForegroundWindow();
        if fg != 0 && fg != base.hwnd && IsWindowVisible(fg) != 0 {
            let mut fg_pid: DWORD = 0;
            GetWindowThreadProcessId(fg, &mut fg_pid);
            let owner = GetWindow(fg, 4); // GW_OWNER = 4
            let cls = window_class_name(fg);
            let is_file_dialog = cls == "#32770";
            let is_same_app_popup = fg_pid == base.pid || owner == base.hwnd;
            if is_file_dialog || is_same_app_popup {
                let mut rect = RECT::default();
                if GetWindowRect(fg, &mut rect) != 0
                    && (rect.right - rect.left) >= 120
                    && (rect.bottom - rect.top) >= 80
                {
                    let mut title_buf = [0u16; 512];
                    let tlen = GetWindowTextW(fg, title_buf.as_mut_ptr(), title_buf.len() as i32);
                    let title = if tlen > 0 {
                        String::from_utf16_lossy(&title_buf[..tlen as usize])
                    } else {
                        cls
                    };
                    if title != "搜索栏" && title != "Search Bar" {
                        return WindowInfo {
                            hwnd: fg,
                            pid: fg_pid,
                            process: process_name_from_pid(fg_pid),
                            title,
                            rect,
                        };
                    }
                }
            }
        }
        // Refresh base window rect and title in case it moved/resized or navigated
        let mut updated = base.clone();
        let mut rect = RECT::default();
        if GetWindowRect(base.hwnd, &mut rect) != 0 {
            updated.rect = rect;
        }
        let mut title_buf = [0u16; 512];
        let tlen = GetWindowTextW(base.hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        if tlen > 0 {
            updated.title = String::from_utf16_lossy(&title_buf[..tlen as usize]);
        }
        updated
    }
}

pub fn restore_and_focus(hwnd: HWND) {
    unsafe {
        let iconic = IsIconic(hwnd) != 0;
        if !iconic && GetForegroundWindow() == hwnd {
            return;
        }
        if iconic {
            ShowWindow(hwnd, 9); // SW_RESTORE
            for _ in 0..8 {
                if IsIconic(hwnd) == 0 {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        }
        let fg = GetForegroundWindow();
        if fg == hwnd {
            return;
        }
        let cur_tid = GetCurrentThreadId();
        let mut fg_pid: DWORD = 0;
        let fg_tid = if fg != 0 {
            GetWindowThreadProcessId(fg, &mut fg_pid)
        } else {
            0
        };
        let mut tgt_pid: DWORD = 0;
        let tgt_tid = GetWindowThreadProcessId(hwnd, &mut tgt_pid);

        if fg_tid != 0 && fg_tid != cur_tid {
            AttachThreadInput(cur_tid, fg_tid, 1);
        }
        if tgt_tid != 0 && tgt_tid != cur_tid && tgt_tid != fg_tid {
            AttachThreadInput(cur_tid, tgt_tid, 1);
        }

        BringWindowToTop(hwnd);
        ShowWindow(hwnd, 5); // SW_SHOW
        SetForegroundWindow(hwnd);

        if tgt_tid != 0 && tgt_tid != cur_tid && tgt_tid != fg_tid {
            AttachThreadInput(cur_tid, tgt_tid, 0);
        }
        if fg_tid != 0 && fg_tid != cur_tid {
            AttachThreadInput(cur_tid, fg_tid, 0);
        }
        for _ in 0..6 {
            if GetForegroundWindow() == hwnd {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Adaptive post-action settle: waits a brief compositor floor, then probes the target
/// window's message queue with WM_NULL via SendMessageTimeoutW instead of blind sleeping.
pub fn wait_window_idle(hwnd: HWND, max_wait_ms: u64) {
    if max_wait_ms == 0 {
        return;
    }
    let floor_ms = max_wait_ms.min(15);
    thread::sleep(Duration::from_millis(floor_ms));
    let rem_ms = max_wait_ms.saturating_sub(floor_ms);
    if rem_ms == 0 || hwnd == 0 {
        return;
    }
    const WM_NULL: u32 = 0x0000;
    const SMTO_ABORTIFHUNG: u32 = 0x0002;
    let mut res: usize = 0;
    unsafe {
        let _ = SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG,
            rem_ms.min(u32::MAX as u64) as u32,
            &mut res,
        );
    }
}

pub fn open_url_in_browser(hwnd: HWND, url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(format!("open_url requires http(s) URL, got '{trimmed}'"));
    }
    restore_and_focus(hwnd);
    let op_w: Vec<u16> = "open\0".encode_utf16().collect();
    let url_w: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let rc = ShellExecuteW(
            0,
            op_w.as_ptr(),
            url_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            5, // SW_SHOW
        );
        if rc <= 32 {
            return Err(format!("ShellExecuteW failed with code {rc}"));
        }
    }
    wait_window_idle(hwnd, 150);
    restore_and_focus(hwnd);
    Ok(())
}

pub fn capture_window_png(hwnd: HWND) -> Result<(Vec<u8>, u32, u32), String> {
    capture_window_png_scaled(hwnd, 1280)
}

pub fn capture_window_png_scaled(hwnd: HWND, max_w: u32) -> Result<(Vec<u8>, u32, u32), String> {
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return Err("GetWindowRect failed".to_string());
        }
        let width = (rect.right - rect.left).max(1);
        let height = (rect.bottom - rect.top).max(1);

        let hdc_screen = GetDC(0);
        if hdc_screen == 0 {
            return Err("GetDC(0) failed".to_string());
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        if hdc_mem == 0 {
            ReleaseDC(0, hdc_screen);
            return Err("CreateCompatibleDC failed".to_string());
        }
        let hbm = CreateCompatibleBitmap(hdc_screen, width, height);
        if hbm == 0 {
            DeleteDC(hdc_mem);
            ReleaseDC(0, hdc_screen);
            return Err("CreateCompatibleBitmap failed".to_string());
        }
        let old = SelectObject(hdc_mem, hbm);

        // PW_RENDERFULLCONTENT = 2 captures DirectComposition/Edge hardware-accelerated frames even when occluded
        const PW_RENDERFULLCONTENT: u32 = 2;
        const SRCCOPY_CAPTUREBLT: DWORD = 0x00CC0020 | 0x40000000;
        let pw_ok = PrintWindow(hwnd, hdc_mem, PW_RENDERFULLCONTENT);
        if pw_ok == 0 {
            BitBlt(
                hdc_mem,
                0,
                0,
                width,
                height,
                hdc_screen,
                rect.left,
                rect.top,
                SRCCOPY_CAPTUREBLT,
            );
        }

        // Deselect bitmap from memory DC before GetDIBits per Win32 GDI contract
        SelectObject(hdc_mem, old);

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as DWORD,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0, // BI_RGB
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [0],
        };

        let mut buf = vec![0u8; (width as usize) * (height as usize) * 4];
        let mut lines = GetDIBits(
            hdc_mem,
            hbm,
            0,
            height as u32,
            buf.as_mut_ptr() as *mut c_void,
            &mut bmi,
            0,
        );

        // If PrintWindow returned a completely black frame, retry via BitBlt(SRCCOPY|CAPTUREBLT)
        if lines > 0 && pw_ok != 0 && is_all_black_bgra(&buf) {
            let old2 = SelectObject(hdc_mem, hbm);
            BitBlt(
                hdc_mem,
                0,
                0,
                width,
                height,
                hdc_screen,
                rect.left,
                rect.top,
                SRCCOPY_CAPTUREBLT,
            );
            SelectObject(hdc_mem, old2);
            lines = GetDIBits(
                hdc_mem,
                hbm,
                0,
                height as u32,
                buf.as_mut_ptr() as *mut c_void,
                &mut bmi,
                0,
            );
        }

        DeleteObject(hbm);
        DeleteDC(hdc_mem);
        ReleaseDC(0, hdc_screen);

        if lines == 0 {
            return Err("GetDIBits returned 0 lines".to_string());
        }

        // Fused downscale (HiDPI >max_w -> <=max_w) + BGRA->RGB PNG Sub-filter encoding in one pass.
        // Normalized [0, 100] coordinates remain invariant under uniform scaling.
        encode_bgra_scaled_to_png(&buf, width as u32, height as u32, max_w)
    }
}

fn is_all_black_bgra(buf: &[u8]) -> bool {
    let pixels = buf.len() / 4;
    if pixels == 0 {
        return true;
    }
    let step = (pixels / 32).max(1);
    let mut i = 0usize;
    while i < pixels {
        let off = i * 4;
        if buf[off] != 0 || buf[off + 1] != 0 || buf[off + 2] != 0 {
            return false;
        }
        i += step;
    }
    true
}

// =========================================================================
// Direct COM IUIAutomation Tree Walker (zero crate dependency, CacheRequest batched)
// =========================================================================

const CLSID_CUIAUTOMATION: GUID = GUID {
    data1: 0xFF48DBA4,
    data2: 0x60EF,
    data3: 0x4201,
    data4: [0xAA, 0x87, 0x54, 0x10, 0x3E, 0xEF, 0x59, 0x4E],
};

// Windows 8+ CUIAutomation8 (implements IUIAutomation with improved connection handling)
const CLSID_CUIAUTOMATION8: GUID = GUID {
    data1: 0xE22AD333,
    data2: 0xB25F,
    data3: 0x460C,
    data4: [0x83, 0xD0, 0x05, 0x81, 0x10, 0x73, 0x95, 0xC9],
};

const IID_IUIAUTOMATION: GUID = GUID {
    data1: 0x30CBE57D,
    data2: 0xD9D0,
    data3: 0x452A,
    data4: [0xAB, 0x13, 0x7A, 0xC5, 0xAC, 0x48, 0x25, 0xEE],
};

const UIA_BOUNDING_RECTANGLE_PROPERTY_ID: i32 = 30001;
const UIA_CONTROL_TYPE_PROPERTY_ID: i32 = 30003;
const UIA_NAME_PROPERTY_ID: i32 = 30005;

const TREE_SCOPE_SUBTREE: i32 = 0x1 | 0x2 | 0x4; // Element | Children | Descendants
const AUTOMATION_ELEMENT_MODE_NONE: i32 = 0;
const AUTOMATION_ELEMENT_MODE_FULL: i32 = 1;

#[repr(C)]
struct ComObj {
    vtable: *const *const c_void,
}

unsafe fn com_release(obj: *mut ComObj) {
    if !obj.is_null() {
        let release: extern "system" fn(*mut ComObj) -> u32 =
            std::mem::transmute(*(*obj).vtable.add(2));
        release(obj);
    }
}

unsafe fn create_uia_instance() -> Result<*mut ComObj, String> {
    let mut uia_ptr: *mut c_void = null_mut();
    let hr8 = CoCreateInstance(
        &CLSID_CUIAUTOMATION8,
        null_mut(),
        1 | 4, // CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER
        &IID_IUIAUTOMATION,
        &mut uia_ptr,
    );
    if hr8 >= 0 && !uia_ptr.is_null() {
        return Ok(uia_ptr as *mut ComObj);
    }
    uia_ptr = null_mut();
    let hr = CoCreateInstance(
        &CLSID_CUIAUTOMATION,
        null_mut(),
        1 | 4,
        &IID_IUIAUTOMATION,
        &mut uia_ptr,
    );
    if hr < 0 || uia_ptr.is_null() {
        return Err(format!(
            "CoCreateInstance(IUIAutomation) failed: 0x{:08X}",
            hr as u32
        ));
    }
    Ok(uia_ptr as *mut ComObj)
}

/// Builds an `IUIAutomationCacheRequest` scoped to `TreeScope_Subtree` with `ControlViewCondition`
/// so an entire window's accessibility tree is fetched in a single cross-process COM call.
unsafe fn build_uia_cache_request(
    uia: *mut ComObj,
    include_name: bool,
    full_element_mode: bool,
) -> Option<*mut ComObj> {
    // IUIAutomation::CreateCacheRequest = 20, get_ControlViewCondition = 18
    let create_req: extern "system" fn(*mut ComObj, *mut *mut ComObj) -> HRESULT =
        std::mem::transmute(*(*uia).vtable.add(20));
    let get_ctrl_cond: extern "system" fn(*mut ComObj, *mut *mut ComObj) -> HRESULT =
        std::mem::transmute(*(*uia).vtable.add(18));

    let mut req: *mut ComObj = null_mut();
    if create_req(uia, &mut req) < 0 || req.is_null() {
        return None;
    }

    // IUIAutomationCacheRequest vtable (Windows SDK UIAutomationClient.h):
    // 3: AddProperty, 7: put_TreeScope, 9: put_TreeFilter, 11: put_AutomationElementMode
    let add_prop: extern "system" fn(*mut ComObj, i32) -> HRESULT =
        std::mem::transmute(*(*req).vtable.add(3));
    let put_scope: extern "system" fn(*mut ComObj, i32) -> HRESULT =
        std::mem::transmute(*(*req).vtable.add(7));
    let put_filter: extern "system" fn(*mut ComObj, *mut ComObj) -> HRESULT =
        std::mem::transmute(*(*req).vtable.add(9));
    let put_mode: extern "system" fn(*mut ComObj, i32) -> HRESULT =
        std::mem::transmute(*(*req).vtable.add(11));

    let mut ok = add_prop(req, UIA_CONTROL_TYPE_PROPERTY_ID) >= 0
        && add_prop(req, UIA_BOUNDING_RECTANGLE_PROPERTY_ID) >= 0
        && put_scope(req, TREE_SCOPE_SUBTREE) >= 0
        && put_mode(
            req,
            if full_element_mode {
                AUTOMATION_ELEMENT_MODE_FULL
            } else {
                AUTOMATION_ELEMENT_MODE_NONE
            },
        ) >= 0;

    if ok && include_name {
        ok = add_prop(req, UIA_NAME_PROPERTY_ID) >= 0;
    }

    if ok {
        let mut cond: *mut ComObj = null_mut();
        if get_ctrl_cond(uia, &mut cond) >= 0 && !cond.is_null() {
            if put_filter(req, cond) < 0 {
                ok = false;
            }
            com_release(cond);
        }
    }

    if ok {
        Some(req)
    } else {
        com_release(req);
        None
    }
}

/// Thread-local COM `IUIAutomation` session with pre-built `IUIAutomationCacheRequest` instances.
/// Amortizes `CoCreateInstance` + COM proxy setup across repeated `state` / `bench` / `mcp` calls.
struct UiaSession {
    uia: *mut ComObj,
    walk_cache_req: *mut ComObj,
    invoke_cache_req: *mut ComObj,
    _co_guard: CoInitGuard,
}

impl Drop for UiaSession {
    fn drop(&mut self) {
        unsafe {
            if !self.invoke_cache_req.is_null() {
                com_release(self.invoke_cache_req);
            }
            if !self.walk_cache_req.is_null() {
                com_release(self.walk_cache_req);
            }
            if !self.uia.is_null() {
                com_release(self.uia);
            }
        }
    }
}

thread_local! {
    static UIA_SESSION: std::cell::RefCell<Option<UiaSession>> = const { std::cell::RefCell::new(None) };
}

fn with_uia_session<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce(*mut ComObj, *mut ComObj, *mut ComObj) -> Result<T, String>,
{
    UIA_SESSION.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_none() {
            unsafe {
                let co_guard = CoInitGuard::init_mta();
                let uia = create_uia_instance()?;
                let walk_cache_req =
                    build_uia_cache_request(uia, true, false).unwrap_or(null_mut());
                let invoke_cache_req =
                    build_uia_cache_request(uia, false, true).unwrap_or(null_mut());
                *guard = Some(UiaSession {
                    uia,
                    walk_cache_req,
                    invoke_cache_req,
                    _co_guard: co_guard,
                });
            }
        }
        let s = guard.as_ref().unwrap();
        f(s.uia, s.walk_cache_req, s.invoke_cache_req)
    })
}

/// Pops cached children of `elem` into `out`, capped by `limit` (pure in-process memory read).
unsafe fn collect_cached_children(elem: *mut ComObj, limit: usize, out: &mut Vec<*mut ComObj>) {
    if limit == 0 {
        return;
    }
    // IUIAutomationElement::GetCachedChildren = 19
    let get_cached_children: extern "system" fn(*mut ComObj, *mut *mut ComObj) -> HRESULT =
        std::mem::transmute(*(*elem).vtable.add(19));
    let mut arr: *mut ComObj = null_mut();
    if get_cached_children(elem, &mut arr) < 0 || arr.is_null() {
        return;
    }
    // IUIAutomationElementArray: get_Length = 3, GetElement = 4
    let get_len: extern "system" fn(*mut ComObj, *mut i32) -> HRESULT =
        std::mem::transmute(*(*arr).vtable.add(3));
    let get_elem: extern "system" fn(*mut ComObj, i32, *mut *mut ComObj) -> HRESULT =
        std::mem::transmute(*(*arr).vtable.add(4));
    let mut len: i32 = 0;
    if get_len(arr, &mut len) >= 0 && len > 0 {
        let count = (len as usize).min(limit);
        out.reserve(count);
        for idx in 0..count {
            let mut child: *mut ComObj = null_mut();
            if get_elem(arr, idx as i32, &mut child) >= 0 && !child.is_null() {
                out.push(child);
            }
        }
    }
    com_release(arr);
}

unsafe fn bstr_to_string(bstr: BSTR) -> String {
    if bstr.is_null() {
        return String::new();
    }
    let len = SysStringLen(bstr) as usize;
    let slice = std::slice::from_raw_parts(bstr, len);
    let s = String::from_utf16_lossy(slice);
    SysFreeString(bstr);
    s
}

fn control_type_name(ct: i32) -> &'static str {
    match ct {
        50000 => "Button",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Link",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50013 => "RadioButton",
        50015 => "Slider",
        50016 => "Spinner",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50036 => "Table",
        _ => "Control",
    }
}

// UiaSnapshot is re-exported from crate::backend::UiaSnapshot.

pub fn walk_uia_tree(hwnd: HWND, win_rect: RECT, max_nodes: usize) -> Result<UiaSnapshot, String> {
    with_uia_session(|uia, walk_cache_req, _| unsafe {
        // Try batched CacheRequest (single cross-process COM round-trip for the entire subtree).
        let mut cached_root: *mut ComObj = null_mut();
        if !walk_cache_req.is_null() {
            // IUIAutomation::ElementFromHandleBuildCache = 10
            let elem_from_hwnd_cache: extern "system" fn(
                *mut ComObj,
                HWND,
                *mut ComObj,
                *mut *mut ComObj,
            ) -> HRESULT = std::mem::transmute(*(*uia).vtable.add(10));
            let hr_cached = elem_from_hwnd_cache(uia, hwnd, walk_cache_req, &mut cached_root);
            if hr_cached < 0 && !cached_root.is_null() {
                com_release(cached_root);
                cached_root = null_mut();
            }
        }

        let (root_elem, walker, use_cache) = if !cached_root.is_null() {
            (cached_root, null_mut(), true)
        } else {
            // Fallback: uncached ElementFromHandle + ControlViewWalker
            // IUIAutomation::ElementFromHandle = 6
            let elem_from_hwnd: extern "system" fn(*mut ComObj, HWND, *mut *mut ComObj) -> HRESULT =
                std::mem::transmute(*(*uia).vtable.add(6));
            let mut root_elem: *mut ComObj = null_mut();
            let hr_root = elem_from_hwnd(uia, hwnd, &mut root_elem);
            if hr_root < 0 || root_elem.is_null() {
                return Err(format!(
                    "ElementFromHandle failed: 0x{:08X}",
                    hr_root as u32
                ));
            }
            // IUIAutomation::get_ControlViewWalker = 14
            let get_walker: extern "system" fn(*mut ComObj, *mut *mut ComObj) -> HRESULT =
                std::mem::transmute(*(*uia).vtable.add(14));
            let mut walker: *mut ComObj = null_mut();
            let hr_w = get_walker(uia, &mut walker);
            if hr_w < 0 || walker.is_null() {
                com_release(root_elem);
                return Err(format!(
                    "get_ControlViewWalker failed: 0x{:08X}",
                    hr_w as u32
                ));
            }
            (root_elem, walker, false)
        };

        let win_w = (win_rect.right - win_rect.left).max(1) as f64;
        let win_h = (win_rect.bottom - win_rect.top).max(1) as f64;

        let mut chrome_lines: Vec<String> = Vec::new();
        let mut doc_lines: Vec<String> = Vec::new();
        let mut centers: HashMap<String, (f64, f64)> = HashMap::new();
        let mut screen_pts: HashMap<String, (i32, i32)> = HashMap::new();
        let mut queue: VecDeque<(*mut ComObj, usize, bool)> = VecDeque::new();
        queue.push_back((root_elem, 0, false));

        let mut visited = 0usize;
        let mut elem_seq = 0usize;
        let mut children_buf: Vec<*mut ComObj> = Vec::with_capacity(32);

        while let Some((elem, depth, parent_in_doc)) = queue.pop_front() {
            visited += 1;
            if visited > max_nodes {
                com_release(elem);
                break;
            }

            // IUIAutomationElement vtable indices (Windows SDK UIAutomationClient.h):
            // Current: 21=ControlType, 23=Name, 43=BoundingRectangle
            // Cached:  53=ControlType, 55=Name, 75=BoundingRectangle
            let (ct_idx, name_idx, rect_idx) = if use_cache {
                (53usize, 55usize, 75usize)
            } else {
                (21usize, 23usize, 43usize)
            };
            let get_ct: extern "system" fn(*mut ComObj, *mut i32) -> HRESULT =
                std::mem::transmute(*(*elem).vtable.add(ct_idx));
            let get_name: extern "system" fn(*mut ComObj, *mut BSTR) -> HRESULT =
                std::mem::transmute(*(*elem).vtable.add(name_idx));
            let get_rect: extern "system" fn(*mut ComObj, *mut RECT) -> HRESULT =
                std::mem::transmute(*(*elem).vtable.add(rect_idx));

            let mut ct: i32 = 0;
            let _ = get_ct(elem, &mut ct);
            let mut bname: BSTR = null_mut();
            let _ = get_name(elem, &mut bname);
            let name = bstr_to_string(bname).replace(['\r', '\n'], " ");
            let mut r = RECT::default();
            let _ = get_rect(elem, &mut r);

            let in_doc = parent_in_doc || ct == 50030;
            let role = control_type_name(ct);
            let valid_box = (r.right - r.left) > 2 && (r.bottom - r.top) > 2;
            let is_interactive = matches!(
                role,
                "Button"
                    | "Link"
                    | "Edit"
                    | "ComboBox"
                    | "CheckBox"
                    | "RadioButton"
                    | "MenuItem"
                    | "TabItem"
                    | "ListItem"
                    | "TreeItem"
                    | "Document"
            );

            // Skip noisy browser TabItems outside Document so 30 open tabs never flood the UIA budget
            let skip_chrome_noise =
                !in_doc && matches!(role, "TabItem" | "Tab") && chrome_lines.len() >= 15;
            if !skip_chrome_noise && (is_interactive || !name.trim().is_empty()) {
                let short_name: String = name.trim().chars().take(80).collect();
                let indent = " ".repeat(depth.min(4));
                let target_vec = if in_doc {
                    &mut doc_lines
                } else {
                    &mut chrome_lines
                };
                if valid_box && (is_interactive || !short_name.is_empty()) {
                    elem_seq += 1;
                    let eid = format!("e{elem_seq}");
                    let cx = ((((r.left + r.right) as f64 / 2.0) - win_rect.left as f64) / win_w
                        * 100.0)
                        .clamp(0.0, 100.0);
                    let cy = ((((r.top + r.bottom) as f64 / 2.0) - win_rect.top as f64) / win_h
                        * 100.0)
                        .clamp(0.0, 100.0);
                    centers.insert(eid.clone(), (cx, cy));
                    screen_pts.insert(
                        eid.clone(),
                        ((r.left + r.right) / 2, (r.top + r.bottom) / 2),
                    );
                    if short_name.is_empty() {
                        target_vec.push(format!("{indent}[{eid}] {role} ({cx:.1},{cy:.1})"));
                    } else {
                        target_vec.push(format!(
                            "{indent}[{eid}] {role} \"{short_name}\" ({cx:.1},{cy:.1})"
                        ));
                    }
                } else if !short_name.is_empty() {
                    target_vec.push(format!("{indent}{role} \"{short_name}\""));
                }
            }

            if depth < 24 && visited + queue.len() < max_nodes {
                let budget = (max_nodes - visited - queue.len()).min(120);
                children_buf.clear();
                if use_cache {
                    collect_cached_children(elem, budget, &mut children_buf);
                } else {
                    // IUIAutomationTreeWalker: GetFirstChildElement = 4, GetNextSiblingElement = 6
                    let get_first_child: extern "system" fn(
                        *mut ComObj,
                        *mut ComObj,
                        *mut *mut ComObj,
                    ) -> HRESULT = std::mem::transmute(*(*walker).vtable.add(4));
                    let get_next_sibling: extern "system" fn(
                        *mut ComObj,
                        *mut ComObj,
                        *mut *mut ComObj,
                    ) -> HRESULT = std::mem::transmute(*(*walker).vtable.add(6));
                    let mut child: *mut ComObj = null_mut();
                    if get_first_child(walker, elem, &mut child) >= 0 && !child.is_null() {
                        let mut cur = child;
                        while !cur.is_null() && children_buf.len() < budget {
                            let mut next: *mut ComObj = null_mut();
                            let _ = get_next_sibling(walker, cur, &mut next);
                            children_buf.push(cur);
                            cur = next;
                        }
                        if !cur.is_null() {
                            com_release(cur);
                        }
                    }
                }
                if !children_buf.is_empty() {
                    // Prioritize Document (web DOM) subtrees ahead of browser toolbar chrome
                    if in_doc {
                        for c in children_buf.drain(..).rev() {
                            queue.push_front((c, depth + 1, true));
                        }
                    } else {
                        for c in children_buf.drain(..) {
                            queue.push_back((c, depth + 1, false));
                        }
                    }
                }
            }
            com_release(elem);
        }

        while let Some((rem, _, _)) = queue.pop_front() {
            com_release(rem);
        }
        if !walker.is_null() {
            com_release(walker);
        }

        let mut lines: Vec<String> = Vec::with_capacity(doc_lines.len().min(220) + 25);
        if !doc_lines.is_empty() {
            lines.push("=== PAGE DOCUMENT ===".to_string());
            // Keep head (100 lines) + tail (100 lines) when Document is huge so React portals/modals at end of <body> are never truncated out
            if doc_lines.len() > 200 {
                let tail_start = doc_lines.len() - 100;
                lines.extend(doc_lines[..100].iter().cloned());
                lines.push(format!(
                    "... [skipped {} middle DOM lines] ...",
                    tail_start - 100
                ));
                lines.extend(doc_lines[tail_start..].iter().cloned());
            } else {
                lines.extend(doc_lines);
            }
            if !chrome_lines.is_empty() {
                lines.push("=== WINDOW CHROME (summary) ===".to_string());
                lines.extend(chrome_lines.into_iter().take(15));
            }
        } else {
            lines.extend(chrome_lines);
        }

        Ok(UiaSnapshot {
            tree_text: lines.join("\n"),
            element_centers: centers,
            element_screen_pts: screen_pts,
            node_count: visited,
        })
    })
}

// =========================================================================
// Native SendInput Mouse & Keyboard Actuation (< 5 ms)
// =========================================================================

const INPUT_MOUSE: DWORD = 0;
const INPUT_KEYBOARD: DWORD = 1;
const MOUSEEVENTF_MOVE: DWORD = 0x0001;
const MOUSEEVENTF_LEFTDOWN: DWORD = 0x0002;
const MOUSEEVENTF_LEFTUP: DWORD = 0x0004;
const MOUSEEVENTF_RIGHTDOWN: DWORD = 0x0008;
const MOUSEEVENTF_RIGHTUP: DWORD = 0x0010;
const MOUSEEVENTF_WHEEL: DWORD = 0x0800;
const MOUSEEVENTF_VIRTUALDESK: DWORD = 0x4000;
const MOUSEEVENTF_ABSOLUTE: DWORD = 0x8000;
const KEYEVENTF_EXTENDEDKEY: DWORD = 0x0001;
const KEYEVENTF_KEYUP: DWORD = 0x0002;
const KEYEVENTF_UNICODE: DWORD = 0x0004;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct POINT {
    x: LONG,
    y: LONG,
}

static LAST_UIA_CLICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LAST_UIA_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

#[inline]
unsafe fn com_addref(obj: *mut ComObj) {
    if !obj.is_null() {
        let addref: extern "system" fn(*mut ComObj) -> u32 =
            std::mem::transmute(*(*obj).vtable.add(1));
        let _ = addref(obj);
    }
}

/// Walks `hwnd`'s own COM IUIAutomation tree (`ElementFromHandle`, immune to Windows Lock Screen / LogonUI)
/// to find the smallest interactive element containing `(px, py)` and invokes it via
/// InvokePattern (10000) / SelectionItemPattern (10010) / TogglePattern (10015) / ExpandCollapsePattern (10005).
pub fn uia_invoke_in_hwnd(hwnd: HWND, px: i32, py: i32) -> Result<(), String> {
    LAST_UIA_HWND.store(hwnd, std::sync::atomic::Ordering::Relaxed);
    let packed = (((px as i64) as u32) as u64) | ((((py as i64) as u32) as u64) << 32);
    LAST_UIA_CLICK.store(packed, std::sync::atomic::Ordering::Relaxed);

    with_uia_session(|uia, _, invoke_cache_req| unsafe {
        let get_walker: extern "system" fn(*mut ComObj, *mut *mut ComObj) -> HRESULT =
            std::mem::transmute(*(*uia).vtable.add(14));

        // Try batched CacheRequest (Full mode so matched element still supports SetFocus/Patterns)
        let mut cached_root: *mut ComObj = null_mut();
        if !invoke_cache_req.is_null() {
            let elem_from_hwnd_cache: extern "system" fn(
                *mut ComObj,
                HWND,
                *mut ComObj,
                *mut *mut ComObj,
            ) -> HRESULT = std::mem::transmute(*(*uia).vtable.add(10));
            let hr_cached = elem_from_hwnd_cache(uia, hwnd, invoke_cache_req, &mut cached_root);
            if hr_cached < 0 && !cached_root.is_null() {
                com_release(cached_root);
                cached_root = null_mut();
            }
        }

        let (root_elem, use_cache) = if !cached_root.is_null() {
            (cached_root, true)
        } else {
            let elem_from_hwnd: extern "system" fn(*mut ComObj, HWND, *mut *mut ComObj) -> HRESULT =
                std::mem::transmute(*(*uia).vtable.add(6));
            let mut root_elem: *mut ComObj = null_mut();
            if elem_from_hwnd(uia, hwnd, &mut root_elem) < 0 || root_elem.is_null() {
                return Err("ElementFromHandle failed".to_string());
            }
            (root_elem, false)
        };

        let mut walker: *mut ComObj = null_mut();
        if get_walker(uia, &mut walker) < 0 || walker.is_null() {
            com_release(root_elem);
            return Err("get_ControlViewWalker failed".to_string());
        }

        let mut best_inter: (*mut ComObj, i64, i32) = (null_mut(), i64::MAX, 0);
        let mut best_any: (*mut ComObj, i64, i32) = (null_mut(), i64::MAX, 0);
        let mut queue: VecDeque<(*mut ComObj, usize, bool)> = VecDeque::new();
        queue.push_back((root_elem, 0, false));
        let mut visited = 0usize;
        let max_nodes = 1600usize;
        let mut children_buf: Vec<*mut ComObj> = Vec::with_capacity(32);

        while let Some((elem, depth, parent_in_doc)) = queue.pop_front() {
            visited += 1;
            if visited > max_nodes {
                com_release(elem);
                break;
            }
            let (ct_idx, rect_idx) = if use_cache {
                (53usize, 75usize)
            } else {
                (21usize, 43usize)
            };
            let get_ct: extern "system" fn(*mut ComObj, *mut i32) -> HRESULT =
                std::mem::transmute(*(*elem).vtable.add(ct_idx));
            let get_rect: extern "system" fn(*mut ComObj, *mut RECT) -> HRESULT =
                std::mem::transmute(*(*elem).vtable.add(rect_idx));
            let mut ct: i32 = 0;
            let _ = get_ct(elem, &mut ct);
            let mut r = RECT::default();
            let _ = get_rect(elem, &mut r);
            let in_doc = parent_in_doc || ct == 50030;
            let w = (r.right - r.left) as i64;
            let h = (r.bottom - r.top) as i64;
            if w > 2
                && h > 2
                && px >= r.left - 4
                && px <= r.right + 4
                && py >= r.top - 4
                && py <= r.bottom + 4
            {
                let area = w * h;
                let is_inter = matches!(
                    ct,
                    50000 | 50002 | 50003 | 50004 | 50005 | 50007 | 50011 | 50013 | 50019 | 50024
                );
                if is_inter && area < best_inter.1 {
                    if !best_inter.0.is_null() {
                        com_release(best_inter.0);
                    }
                    com_addref(elem);
                    best_inter = (elem, area, ct);
                } else if area < best_any.1 && ct != 50030 && ct != 50032 {
                    if !best_any.0.is_null() {
                        com_release(best_any.0);
                    }
                    com_addref(elem);
                    best_any = (elem, area, ct);
                }
            }

            if depth < 24 && visited + queue.len() < max_nodes {
                let budget = (max_nodes - visited - queue.len()).min(120);
                children_buf.clear();
                if use_cache {
                    collect_cached_children(elem, budget, &mut children_buf);
                } else {
                    let get_first_child: extern "system" fn(
                        *mut ComObj,
                        *mut ComObj,
                        *mut *mut ComObj,
                    ) -> HRESULT = std::mem::transmute(*(*walker).vtable.add(4));
                    let get_next_sibling: extern "system" fn(
                        *mut ComObj,
                        *mut ComObj,
                        *mut *mut ComObj,
                    ) -> HRESULT = std::mem::transmute(*(*walker).vtable.add(6));
                    let mut child: *mut ComObj = null_mut();
                    if get_first_child(walker, elem, &mut child) >= 0 && !child.is_null() {
                        let mut cur = child;
                        while !cur.is_null() && children_buf.len() < budget {
                            let mut next: *mut ComObj = null_mut();
                            let _ = get_next_sibling(walker, cur, &mut next);
                            children_buf.push(cur);
                            cur = next;
                        }
                        if !cur.is_null() {
                            com_release(cur);
                        }
                    }
                }
                if !children_buf.is_empty() {
                    if in_doc {
                        for c in children_buf.drain(..).rev() {
                            queue.push_front((c, depth + 1, true));
                        }
                    } else {
                        for c in children_buf.drain(..) {
                            queue.push_back((c, depth + 1, false));
                        }
                    }
                }
            }
            com_release(elem);
        }
        while let Some((rem, _, _)) = queue.pop_front() {
            com_release(rem);
        }

        let (mut cur_elem, target_ct) = if !best_inter.0.is_null() {
            if !best_any.0.is_null() {
                com_release(best_any.0);
            }
            (best_inter.0, best_inter.2)
        } else {
            (best_any.0, best_any.2)
        };

        let mut succeeded = false;
        if !cur_elem.is_null() {
            for _depth in 0..4 {
                if cur_elem.is_null() {
                    break;
                }
                let set_focus: extern "system" fn(*mut ComObj) -> HRESULT =
                    std::mem::transmute(*(*cur_elem).vtable.add(3));
                let _ = set_focus(cur_elem);

                // For Edit (50004), focusing is sufficient for click-to-focus
                if target_ct == 50004 && _depth == 0 {
                    succeeded = true;
                    break;
                }

                let get_pat: extern "system" fn(*mut ComObj, i32, *mut *mut ComObj) -> HRESULT =
                    std::mem::transmute(*(*cur_elem).vtable.add(16));
                for pat_id in [10000i32, 10010i32, 10015i32, 10005i32] {
                    let mut pat: *mut ComObj = null_mut();
                    if get_pat(cur_elem, pat_id, &mut pat) >= 0 && !pat.is_null() {
                        let act: extern "system" fn(*mut ComObj) -> HRESULT =
                            std::mem::transmute(*(*pat).vtable.add(3));
                        let hr_act = act(pat);
                        com_release(pat);
                        if hr_act >= 0 {
                            succeeded = true;
                            break;
                        }
                    }
                }
                if succeeded {
                    break;
                }
                let get_parent: extern "system" fn(
                    *mut ComObj,
                    *mut ComObj,
                    *mut *mut ComObj,
                ) -> HRESULT = std::mem::transmute(*(*walker).vtable.add(3));
                let mut parent: *mut ComObj = null_mut();
                let hr_p = get_parent(walker, cur_elem, &mut parent);
                com_release(cur_elem);
                cur_elem = if hr_p >= 0 { parent } else { null_mut() };
            }
            if !cur_elem.is_null() {
                com_release(cur_elem);
            }
        }

        com_release(walker);
        if succeeded {
            Ok(())
        } else {
            Err("uia_invoke_in_hwnd found no invocable element".to_string())
        }
    })
}

/// Attempts native COM IUIAutomation::ElementFromPoint -> walk up to 3 parent levels ->
/// InvokePattern (10000) / SelectionItemPattern (10010) / TogglePattern (10015) / ExpandCollapsePattern (10005).
/// Works even when Windows SendInput is blocked (e.g. locked desktop / LogonUI).
/// Reuses the thread-local COM `IUIAutomation` session to avoid repeated `CoCreateInstance` overhead.
pub fn uia_invoke_at_point(px: i32, py: i32) -> Result<(), String> {
    with_uia_session(|uia, _, _| unsafe {
        // IUIAutomation::ElementFromPoint = 7, get_ControlViewWalker = 14
        let elem_from_pt: extern "system" fn(*mut ComObj, POINT, *mut *mut ComObj) -> HRESULT =
            std::mem::transmute(*(*uia).vtable.add(7));
        let get_walker: extern "system" fn(*mut ComObj, *mut *mut ComObj) -> HRESULT =
            std::mem::transmute(*(*uia).vtable.add(14));

        let mut cur_elem: *mut ComObj = null_mut();
        let hr_el = elem_from_pt(uia, POINT { x: px, y: py }, &mut cur_elem);
        if hr_el < 0 || cur_elem.is_null() {
            return Err("ElementFromPoint returned null".to_string());
        }

        let mut walker: *mut ComObj = null_mut();
        let _ = get_walker(uia, &mut walker);

        let mut succeeded = false;
        // Try leaf + up to 3 ancestors (e.g. Text inside Button/Link)
        for _depth in 0..4 {
            if cur_elem.is_null() {
                break;
            }
            let set_focus: extern "system" fn(*mut ComObj) -> HRESULT =
                std::mem::transmute(*(*cur_elem).vtable.add(3));
            let _ = set_focus(cur_elem);

            let get_pat: extern "system" fn(*mut ComObj, i32, *mut *mut ComObj) -> HRESULT =
                std::mem::transmute(*(*cur_elem).vtable.add(16));

            // 10000=Invoke, 10010=SelectionItem::Select, 10015=Toggle::Toggle, 10005=ExpandCollapse::Expand
            for pat_id in [10000i32, 10010i32, 10015i32, 10005i32] {
                let mut pat: *mut ComObj = null_mut();
                if get_pat(cur_elem, pat_id, &mut pat) >= 0 && !pat.is_null() {
                    let act: extern "system" fn(*mut ComObj) -> HRESULT =
                        std::mem::transmute(*(*pat).vtable.add(3));
                    let hr_act = act(pat);
                    com_release(pat);
                    if hr_act >= 0 {
                        succeeded = true;
                        break;
                    }
                }
            }
            if succeeded || walker.is_null() {
                break;
            }
            // IUIAutomationTreeWalker::GetParentElement is vtable index 3
            let get_parent: extern "system" fn(
                *mut ComObj,
                *mut ComObj,
                *mut *mut ComObj,
            ) -> HRESULT = std::mem::transmute(*(*walker).vtable.add(3));
            let mut parent: *mut ComObj = null_mut();
            let hr_p = get_parent(walker, cur_elem, &mut parent);
            com_release(cur_elem);
            cur_elem = if hr_p >= 0 { parent } else { null_mut() };
        }

        if !cur_elem.is_null() {
            com_release(cur_elem);
        }
        if !walker.is_null() {
            com_release(walker);
        }
        if succeeded {
            Ok(())
        } else {
            Err("No UIA Invoke/Select/Toggle/Expand pattern on element or ancestors".to_string())
        }
    })
}

/// Sets text on the currently focused UIA element via ValuePattern::SetValue (works even while locked).
/// Reuses the thread-local COM `IUIAutomation` session and batched `CacheRequest` on locked-desktop fallback.
pub fn uia_set_value_focused(text: &str) -> Result<(), String> {
    with_uia_session(|uia, _, invoke_cache_req| unsafe {
        // IUIAutomation::GetFocusedElement is vtable index 8
        let get_focused: extern "system" fn(*mut ComObj, *mut *mut ComObj) -> HRESULT =
            std::mem::transmute(*(*uia).vtable.add(8));
        let mut elem: *mut ComObj = null_mut();
        let hr_f = get_focused(uia, &mut elem);
        // Fallback when desktop is locked: find the Edit element at LAST_UIA_CLICK inside LAST_UIA_HWND
        if hr_f < 0 || elem.is_null() {
            let last_hwnd = LAST_UIA_HWND.load(std::sync::atomic::Ordering::Relaxed);
            let packed = LAST_UIA_CLICK.load(std::sync::atomic::Ordering::Relaxed);
            let px = (packed & 0xFFFF_FFFF) as u32 as i32;
            let py = (packed >> 32) as u32 as i32;
            if last_hwnd != 0 {
                // Prefer batched CacheRequest (Full mode) to avoid 1400+ cross-process COM round-trips
                let mut cached_root: *mut ComObj = null_mut();
                if !invoke_cache_req.is_null() {
                    let elem_from_hwnd_cache: extern "system" fn(
                        *mut ComObj,
                        HWND,
                        *mut ComObj,
                        *mut *mut ComObj,
                    ) -> HRESULT = std::mem::transmute(*(*uia).vtable.add(10));
                    let hr_cached =
                        elem_from_hwnd_cache(uia, last_hwnd, invoke_cache_req, &mut cached_root);
                    if hr_cached < 0 && !cached_root.is_null() {
                        com_release(cached_root);
                        cached_root = null_mut();
                    }
                }

                let (root_elem, walker, use_cache) = if !cached_root.is_null() {
                    (cached_root, null_mut(), true)
                } else {
                    let elem_from_hwnd: extern "system" fn(
                        *mut ComObj,
                        HWND,
                        *mut *mut ComObj,
                    ) -> HRESULT = std::mem::transmute(*(*uia).vtable.add(6));
                    let get_walker: extern "system" fn(*mut ComObj, *mut *mut ComObj) -> HRESULT =
                        std::mem::transmute(*(*uia).vtable.add(14));
                    let mut root: *mut ComObj = null_mut();
                    let mut w: *mut ComObj = null_mut();
                    let got_root =
                        elem_from_hwnd(uia, last_hwnd, &mut root) >= 0 && !root.is_null();
                    let got_walker = got_root && get_walker(uia, &mut w) >= 0 && !w.is_null();
                    if got_root && !got_walker {
                        com_release(root);
                        (null_mut(), null_mut(), false)
                    } else if got_walker {
                        (root, w, false)
                    } else {
                        (null_mut(), null_mut(), false)
                    }
                };

                if !root_elem.is_null() {
                    let mut best_edit: (*mut ComObj, i64) = (null_mut(), i64::MAX);
                    let mut queue: VecDeque<(*mut ComObj, usize, bool)> = VecDeque::new();
                    queue.push_back((root_elem, 0, false));
                    let mut visited = 0usize;
                    let max_nodes = 1400usize;
                    let mut children_buf: Vec<*mut ComObj> = Vec::with_capacity(32);

                    while let Some((cur, depth, parent_in_doc)) = queue.pop_front() {
                        visited += 1;
                        if visited > max_nodes {
                            com_release(cur);
                            break;
                        }
                        let (ct_idx, rect_idx) = if use_cache {
                            (53usize, 75usize)
                        } else {
                            (21usize, 43usize)
                        };
                        let get_ct: extern "system" fn(*mut ComObj, *mut i32) -> HRESULT =
                            std::mem::transmute(*(*cur).vtable.add(ct_idx));
                        let get_rect: extern "system" fn(*mut ComObj, *mut RECT) -> HRESULT =
                            std::mem::transmute(*(*cur).vtable.add(rect_idx));
                        let mut ct: i32 = 0;
                        let _ = get_ct(cur, &mut ct);
                        let mut r = RECT::default();
                        let _ = get_rect(cur, &mut r);
                        let in_doc = parent_in_doc || ct == 50030;
                        let w = (r.right - r.left) as i64;
                        let h = (r.bottom - r.top) as i64;
                        if ct == 50004
                            && w > 2
                            && h > 2
                            && px >= r.left - 8
                            && px <= r.right + 8
                            && py >= r.top - 8
                            && py <= r.bottom + 8
                        {
                            let area = w * h;
                            if area < best_edit.1 {
                                if !best_edit.0.is_null() {
                                    com_release(best_edit.0);
                                }
                                com_addref(cur);
                                best_edit = (cur, area);
                            }
                        }
                        if depth < 24 && visited + queue.len() < max_nodes {
                            let budget = (max_nodes - visited - queue.len()).min(120);
                            children_buf.clear();
                            if use_cache {
                                collect_cached_children(cur, budget, &mut children_buf);
                            } else {
                                let get_first_child: extern "system" fn(
                                    *mut ComObj,
                                    *mut ComObj,
                                    *mut *mut ComObj,
                                )
                                    -> HRESULT = std::mem::transmute(*(*walker).vtable.add(4));
                                let get_next_sibling: extern "system" fn(
                                    *mut ComObj,
                                    *mut ComObj,
                                    *mut *mut ComObj,
                                )
                                    -> HRESULT = std::mem::transmute(*(*walker).vtable.add(6));
                                let mut child: *mut ComObj = null_mut();
                                if get_first_child(walker, cur, &mut child) >= 0 && !child.is_null()
                                {
                                    let mut c = child;
                                    while !c.is_null() && children_buf.len() < budget {
                                        let mut next: *mut ComObj = null_mut();
                                        let _ = get_next_sibling(walker, c, &mut next);
                                        children_buf.push(c);
                                        c = next;
                                    }
                                    if !c.is_null() {
                                        com_release(c);
                                    }
                                }
                            }
                            if !children_buf.is_empty() {
                                if in_doc {
                                    for ch in children_buf.drain(..).rev() {
                                        queue.push_front((ch, depth + 1, true));
                                    }
                                } else {
                                    for ch in children_buf.drain(..) {
                                        queue.push_back((ch, depth + 1, false));
                                    }
                                }
                            }
                        }
                        com_release(cur);
                    }
                    while let Some((rem, _, _)) = queue.pop_front() {
                        com_release(rem);
                    }
                    elem = best_edit.0;
                }
                if !walker.is_null() {
                    com_release(walker);
                }
            }
        }
        if elem.is_null() {
            return Err("GetFocusedElement and hwnd fallback returned null".to_string());
        }
        let get_pat: extern "system" fn(*mut ComObj, i32, *mut *mut ComObj) -> HRESULT =
            std::mem::transmute(*(*elem).vtable.add(16));
        const UIA_VALUE_PATTERN_ID: i32 = 10002;
        let mut pat: *mut ComObj = null_mut();
        let res = if get_pat(elem, UIA_VALUE_PATTERN_ID, &mut pat) >= 0 && !pat.is_null() {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            let bstr = SysAllocStringLen(utf16.as_ptr(), utf16.len() as u32);
            // IUIAutomationValuePattern::SetValue is vtable index 3
            let set_val: extern "system" fn(*mut ComObj, BSTR) -> HRESULT =
                std::mem::transmute(*(*pat).vtable.add(3));
            let hr_v = set_val(pat, bstr);
            SysFreeString(bstr);
            com_release(pat);
            if hr_v >= 0 {
                Ok(())
            } else {
                Err(format!(
                    "ValuePattern::SetValue failed: 0x{:08X}",
                    hr_v as u32
                ))
            }
        } else {
            Err("Focused element has no ValuePattern".to_string())
        };
        com_release(elem);
        res
    })
}

pub fn click_screen_pt(hwnd: HWND, px: i32, py: i32, right_click: bool) -> Result<(), String> {
    restore_and_focus(hwnd);
    if !right_click
        && (uia_invoke_in_hwnd(hwnd, px, py).is_ok() || uia_invoke_at_point(px, py).is_ok())
    {
        return Ok(());
    }
    unsafe {
        // Compute virtual desktop absolute coordinates [0..65535] so Chromium/Edge receives real pointer-move + down + up
        let vx = GetSystemMetrics(76); // SM_XVIRTUALSCREEN
        let vy = GetSystemMetrics(77); // SM_YVIRTUALSCREEN
        let vw = (GetSystemMetrics(78) - 1).max(1); // SM_CXVIRTUALSCREEN - 1
        let vh = (GetSystemMetrics(79) - 1).max(1); // SM_CYVIRTUALSCREEN - 1
        let abs_x = (((px - vx) as i64 * 65535) / vw as i64).clamp(0, 65535) as i32;
        let abs_y = (((py - vy) as i64 * 65535) / vh as i64).clamp(0, 65535) as i32;

        SetCursorPos(px, py);
        let move_inp = INPUT {
            r#type: INPUT_MOUSE,
            u: INPUT_UNION {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let s0 = SendInput(1, &move_inp, size_of::<INPUT>() as i32);
        thread::sleep(Duration::from_millis(25));

        let (down_flag, up_flag) = if right_click {
            (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
        } else {
            (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
        };
        let down_inp = INPUT {
            r#type: INPUT_MOUSE,
            u: INPUT_UNION {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE
                        | down_flag
                        | MOUSEEVENTF_ABSOLUTE
                        | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let up_inp = INPUT {
            r#type: INPUT_MOUSE,
            u: INPUT_UNION {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE
                        | up_flag
                        | MOUSEEVENTF_ABSOLUTE
                        | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let s1 = SendInput(1, &down_inp, size_of::<INPUT>() as i32);
        thread::sleep(Duration::from_millis(35));
        let mut s2 = SendInput(1, &up_inp, size_of::<INPUT>() as i32);
        if s1 > 0 && s2 == 0 {
            s2 = SendInput(1, &up_inp, size_of::<INPUT>() as i32);
        }
        if s0 == 0 || s1 == 0 || s2 == 0 {
            return Err(format!(
                "SendInput blocked (sent={s0},{s1},{s2}; possible UIPI or locked desktop)"
            ));
        }
    }
    Ok(())
}

pub fn click_normalized(
    hwnd: HWND,
    x_norm: f64,
    y_norm: f64,
    right_click: bool,
) -> Result<(), String> {
    let mut rect = RECT::default();
    unsafe {
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return Err("GetWindowRect failed before click".to_string());
        }
    }
    let px = rect.left + ((rect.right - rect.left) as f64 * (x_norm / 100.0)).round() as i32;
    let py = rect.top + ((rect.bottom - rect.top) as f64 * (y_norm / 100.0)).round() as i32;
    click_screen_pt(hwnd, px, py, right_click)
}

pub fn scroll_wheel(
    hwnd: HWND,
    clicks: i32,
    x_norm: Option<f64>,
    y_norm: Option<f64>,
) -> Result<(), String> {
    restore_and_focus(hwnd);
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) != 0 {
            let xn = x_norm.unwrap_or(50.0).clamp(5.0, 95.0);
            let yn = y_norm.unwrap_or(50.0).clamp(5.0, 95.0);
            let px = rect.left + ((rect.right - rect.left) as f64 * (xn / 100.0)).round() as i32;
            let py = rect.top + ((rect.bottom - rect.top) as f64 * (yn / 100.0)).round() as i32;
            SetCursorPos(px, py);
            thread::sleep(Duration::from_millis(20));
        }
        let mut inp: INPUT = zeroed();
        inp.r#type = INPUT_MOUSE;
        inp.u.mi = MOUSEINPUT {
            dx: 0,
            dy: 0,
            mouseData: clicks.saturating_mul(120) as DWORD,
            dwFlags: MOUSEEVENTF_WHEEL,
            time: 0,
            dwExtraInfo: 0,
        };
        let sent = SendInput(1, &inp, size_of::<INPUT>() as i32);
        if sent == 0 {
            return Err(
                "SendInput blocked during scroll (possible UIPI or locked desktop)".to_string(),
            );
        }
    }
    Ok(())
}

pub fn type_unicode_text(hwnd: HWND, text: &str) -> Result<(), String> {
    restore_and_focus(hwnd);
    let mut inputs: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
    for code_unit in text.encode_utf16() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            u: INPUT_UNION {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: code_unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            u: INPUT_UNION {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: code_unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if !inputs.is_empty() {
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if sent < inputs.len() as u32 {
            return Err(format!(
                "SendInput blocked during type_text (sent {sent}/{}; possible UIPI or locked desktop)",
                inputs.len()
            ));
        }
    }
    Ok(())
}

fn is_extended_vk(vk: WORD) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C)
}

fn vk_from_name(name: &str) -> Option<WORD> {
    let n = name.trim().to_lowercase();
    if n.len() == 1 {
        let b = n.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some((b - b'a' + 0x41) as WORD);
        }
        if b.is_ascii_digit() {
            return Some(b as WORD);
        }
    }
    match n.as_str() {
        "ctrl" | "control" | "lctrl" | "rctrl" => Some(0x11),
        "alt" | "lalt" | "ralt" => Some(0x12),
        "shift" | "lshift" | "rshift" => Some(0x10),
        "win" | "windows" | "meta" | "super" | "lwin" | "rwin" => Some(0x5B),
        "enter" | "return" => Some(0x0D),
        "tab" => Some(0x09),
        "esc" | "escape" => Some(0x1B),
        "space" => Some(0x20),
        "backspace" | "back" => Some(0x08),
        "ins" | "insert" => Some(0x2D),
        "del" | "delete" => Some(0x2E),
        "up" | "arrowup" => Some(0x26),
        "down" | "arrowdown" => Some(0x28),
        "left" | "arrowleft" => Some(0x25),
        "right" | "arrowright" => Some(0x27),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" => Some(0x21),
        "pagedown" | "pgdn" => Some(0x22),
        "f1" => Some(0x70),
        "f2" => Some(0x71),
        "f3" => Some(0x72),
        "f4" => Some(0x73),
        "f5" => Some(0x74),
        "f6" => Some(0x75),
        "f7" => Some(0x76),
        "f8" => Some(0x77),
        "f9" => Some(0x78),
        "f10" => Some(0x79),
        "f11" => Some(0x7A),
        "f12" => Some(0x7B),
        "-" | "minus" => Some(0xBD),
        "=" | "equal" | "plus" => Some(0xBB),
        "[" | "lbracket" => Some(0xDB),
        "]" | "rbracket" => Some(0xDD),
        ";" | "semicolon" => Some(0xBA),
        "'" | "quote" => Some(0xDE),
        "," | "comma" => Some(0xBC),
        "." | "period" => Some(0xBE),
        "/" | "slash" => Some(0xBF),
        "\\" | "backslash" => Some(0xDC),
        "`" | "backtick" | "grave" => Some(0xC0),
        _ => None,
    }
}

pub fn press_key_combo(hwnd: HWND, modifiers: &[String], key: &str) -> Result<(), String> {
    let mut vks: Vec<WORD> = Vec::new();
    for m in modifiers {
        for tok in m.split(|c: char| c == '+' || c == ',' || c.is_whitespace()) {
            let t = tok.trim();
            if t.is_empty() {
                continue;
            }
            let vk = vk_from_name(t).ok_or_else(|| format!("Unknown modifier key '{t}'"))?;
            vks.push(vk);
        }
    }
    for part in key.split('+') {
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        let vk = vk_from_name(t).ok_or_else(|| format!("Unknown key '{t}'"))?;
        vks.push(vk);
    }
    if vks.is_empty() {
        return Err(format!("Unknown key '{key}'"));
    }

    restore_and_focus(hwnd);

    let mut inputs: Vec<INPUT> = Vec::with_capacity(vks.len() * 2);
    for &vk in &vks {
        let ext = if is_extended_vk(vk) {
            KEYEVENTF_EXTENDEDKEY
        } else {
            0
        };
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            u: INPUT_UNION {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: ext,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    let mut keyups: Vec<INPUT> = Vec::with_capacity(vks.len());
    for &vk in vks.iter().rev() {
        let ext = if is_extended_vk(vk) {
            KEYEVENTF_EXTENDEDKEY
        } else {
            0
        };
        let up = INPUT {
            r#type: INPUT_KEYBOARD,
            u: INPUT_UNION {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: ext | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        inputs.push(up);
        keyups.push(up);
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent < inputs.len() as u32 {
        unsafe {
            let _ = SendInput(
                keyups.len() as u32,
                keyups.as_ptr(),
                size_of::<INPUT>() as i32,
            );
        }
        return Err(format!(
            "SendInput blocked during press_key (sent {sent}/{}; possible UIPI or locked desktop)",
            inputs.len()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_uia_cache_request_constants_and_control_types() {
        assert_eq!(UIA_BOUNDING_RECTANGLE_PROPERTY_ID, 30001);
        assert_eq!(UIA_CONTROL_TYPE_PROPERTY_ID, 30003);
        assert_eq!(UIA_NAME_PROPERTY_ID, 30005);
        assert_eq!(TREE_SCOPE_SUBTREE, 0x7);
        assert_eq!(AUTOMATION_ELEMENT_MODE_NONE, 0);
        assert_eq!(AUTOMATION_ELEMENT_MODE_FULL, 1);
        assert_eq!(control_type_name(50000), "Button");
        assert_eq!(control_type_name(50030), "Document");
        assert_eq!(control_type_name(99999), "Control");
    }

    #[test]
    fn test_uia_session_reuses_com_and_cache_requests() {
        let first = with_uia_session(|uia, walk_req, invoke_req| {
            Ok((uia as usize, walk_req as usize, invoke_req as usize))
        })
        .expect("UIA COM session should initialize on Windows");
        assert_ne!(first.0, 0);
        assert_ne!(first.1, 0);
        assert_ne!(first.2, 0);

        let second = with_uia_session(|uia, walk_req, invoke_req| {
            Ok((uia as usize, walk_req as usize, invoke_req as usize))
        })
        .expect("UIA COM session should stay reusable");
        assert_eq!(first, second);
    }
}
