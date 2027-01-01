use serde::Serialize;
use std::collections::HashMap;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub process: String,
    pub title: String,
    pub rect: Rect,
}

#[derive(Debug, Clone, Default)]
pub struct UiaSnapshot {
    pub tree_text: String,
    pub element_centers: HashMap<String, (f64, f64)>,
    pub element_screen_pts: HashMap<String, (i32, i32)>,
    pub node_count: usize,
}

/// Platform-independent desktop observation backend.
///
/// On Windows, [`Win32Backend`] delegates to native Win32/COM APIs.
/// On any platform, [`MockBackend`] enables deterministic unit and benchmark tests.
pub trait DesktopBackend: Sync {
    fn list_windows(&self) -> Vec<WindowInfo>;

    fn resolve_target_window(
        &self,
        app_query: &str,
        explicit_pid: Option<u32>,
    ) -> Result<WindowInfo, String>;

    fn capture_window_png(&self, hwnd: isize) -> Result<(Vec<u8>, u32, u32), String>;

    fn capture_window_png_scaled(
        &self,
        hwnd: isize,
        _max_w: u32,
    ) -> Result<(Vec<u8>, u32, u32), String> {
        self.capture_window_png(hwnd)
    }

    fn walk_uia_tree(
        &self,
        hwnd: isize,
        rect: Rect,
        max_nodes: usize,
    ) -> Result<UiaSnapshot, String>;
}

#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32Backend;

#[cfg(windows)]
impl DesktopBackend for Win32Backend {
    fn list_windows(&self) -> Vec<WindowInfo> {
        crate::win32::list_windows()
    }

    fn resolve_target_window(
        &self,
        app_query: &str,
        explicit_pid: Option<u32>,
    ) -> Result<WindowInfo, String> {
        crate::win32::resolve_target_window(app_query, explicit_pid)
    }

    fn capture_window_png(&self, hwnd: isize) -> Result<(Vec<u8>, u32, u32), String> {
        crate::win32::capture_window_png(hwnd)
    }

    fn capture_window_png_scaled(
        &self,
        hwnd: isize,
        max_w: u32,
    ) -> Result<(Vec<u8>, u32, u32), String> {
        crate::win32::capture_window_png_scaled(hwnd, max_w)
    }

    fn walk_uia_tree(
        &self,
        hwnd: isize,
        rect: Rect,
        max_nodes: usize,
    ) -> Result<UiaSnapshot, String> {
        crate::win32::walk_uia_tree(hwnd, rect, max_nodes)
    }
}

/// In-memory deterministic backend for cross-platform tests and dry benchmarks.
#[derive(Debug, Clone)]
pub struct MockBackend {
    pub windows: Vec<WindowInfo>,
    pub png_bytes: Vec<u8>,
    pub image_size: (u32, u32),
    pub snapshot: UiaSnapshot,
}

impl Default for MockBackend {
    fn default() -> Self {
        let win = WindowInfo {
            hwnd: 1001,
            pid: 4242,
            process: "msedge.exe".to_string(),
            title: "Example — Microsoft Edge".to_string(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 720,
            },
        };
        let mut centers = HashMap::new();
        centers.insert("e1".to_string(), (50.0, 20.0));
        let mut pts = HashMap::new();
        pts.insert("e1".to_string(), (640, 144));
        Self {
            windows: vec![win],
            png_bytes: vec![137, 80, 78, 71, 13, 10, 26, 10],
            image_size: (1280, 720),
            snapshot: UiaSnapshot {
                tree_text: "Window \"Example — Microsoft Edge\"\n  Group\n  [e1] Button \"Submit\" (50.0,20.0)".to_string(),
                element_centers: centers,
                element_screen_pts: pts,
                node_count: 3,
            },
        }
    }
}

impl DesktopBackend for MockBackend {
    fn list_windows(&self) -> Vec<WindowInfo> {
        self.windows.clone()
    }

    fn resolve_target_window(
        &self,
        app_query: &str,
        explicit_pid: Option<u32>,
    ) -> Result<WindowInfo, String> {
        if let Some(pid) = explicit_pid {
            if let Some(w) = self.windows.iter().find(|w| w.pid == pid) {
                return Ok(w.clone());
            }
            return Err(format!("No window found for pid {pid}"));
        }
        let q = app_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self
                .windows
                .first()
                .cloned()
                .ok_or_else(|| "No visible windows available".to_string());
        }
        self.windows
            .iter()
            .find(|w| {
                w.title.to_ascii_lowercase().contains(&q)
                    || w.process.to_ascii_lowercase().contains(&q)
            })
            .cloned()
            .ok_or_else(|| format!("Target window '{app_query}' not found"))
    }

    fn capture_window_png(&self, hwnd: isize) -> Result<(Vec<u8>, u32, u32), String> {
        if !self.windows.iter().any(|w| w.hwnd == hwnd) {
            return Err(format!("Unknown hwnd {hwnd}"));
        }
        Ok((self.png_bytes.clone(), self.image_size.0, self.image_size.1))
    }

    fn walk_uia_tree(
        &self,
        hwnd: isize,
        _rect: Rect,
        _max_nodes: usize,
    ) -> Result<UiaSnapshot, String> {
        if !self.windows.iter().any(|w| w.hwnd == hwnd) {
            return Err(format!("Unknown hwnd {hwnd}"));
        }
        Ok(self.snapshot.clone())
    }
}
