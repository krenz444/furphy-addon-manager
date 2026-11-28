use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use windows_sys::Win32::Foundation::{BOOL, HWND};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, FlashWindowEx, GetForegroundWindow,
    GetWindowThreadProcessId, IsIconic, SetForegroundWindow, SetWindowPos, ShowWindow, ASFW_ANY,
    FLASHWINFO, FLASHW_ALL, HWND_TOP, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE, SW_SHOW,
};

#[cfg(windows)]
pub struct SingleInstanceGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

pub fn acquire_single_instance_mutex() -> Result<Option<SingleInstanceGuard>, String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let mutex_name = if crate::paths::is_dev() {
            "Local\\FurphyAddonManager_Dev_SingleInstance\0"
        } else {
            "Local\\FurphyAddonManager_SingleInstance\0"
        };

        let wide_name: Vec<u16> = mutex_name.encode_utf16().collect();
        let handle = unsafe {
            CreateMutexW(std::ptr::null(), 1, wide_name.as_ptr())
        };

        if handle == 0 {
            return Err("Failed to create single-instance mutex".to_string());
        }

        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return Ok(None);
        }

        Ok(Some(SingleInstanceGuard { handle }))
    }

    #[cfg(not(windows))]
    {
        Ok(Some(SingleInstanceGuard))
    }
}

#[cfg(windows)]
pub fn find_furphy_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, FindWindowW, GetWindowTextW};

    let title_str = if crate::paths::is_dev() {
        "Furphy Dev"
    } else {
        "Furphy Addon Manager"
    };

    let wide_title: Vec<u16> = format!("{}\0", title_str).encode_utf16().collect();
    let hwnd = unsafe { FindWindowW(std::ptr::null(), wide_title.as_ptr()) };
    if hwnd != 0 {
        return Some(hwnd);
    }

    struct SearchContext {
        target_prefix: String,
        found_hwnd: Option<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut SearchContext);
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256);
        if len > 0 {
            if let Ok(text) = String::from_utf16(&buf[..len as usize]) {
                if text.starts_with(&ctx.target_prefix) {
                    ctx.found_hwnd = Some(hwnd);
                    return 0;
                }
            }
        }
        1
    }

    let mut ctx = SearchContext {
        target_prefix: title_str.to_string(),
        found_hwnd: None,
    };

    unsafe {
        EnumWindows(Some(enum_proc), &mut ctx as *mut _ as LPARAM);
    }

    ctx.found_hwnd
}

pub fn activate_existing_instance() -> bool {
    #[cfg(windows)]
    {
        if let Some(hwnd) = find_furphy_window() {
            unsafe {
                ShowWindow(hwnd, SW_RESTORE);
                ShowWindow(hwnd, SW_SHOW);
            }
            let _ = bring_window_to_front(hwnd as isize);
            return true;
        }
        false
    }

    #[cfg(not(windows))]
    {
        false
    }
}

pub const MIN_WIDTH_96_DPI: u32 = 1040;
pub const MIN_HEIGHT_96_DPI: u32 = 660;
pub const ACTIVATION_COOLDOWN_SECS: u64 = 1;

static LAST_ACTIVATION_TIME: Mutex<Option<Instant>> = Mutex::new(None);
static ALLOW_APP_EXIT: AtomicBool = AtomicBool::new(false);
static CREATING_MAIN_WINDOW: AtomicBool = AtomicBool::new(false);
static CLOSING_MAIN_WINDOW: AtomicBool = AtomicBool::new(false);

pub fn is_app_exit_allowed() -> bool {
    ALLOW_APP_EXIT.load(Ordering::SeqCst)
}

pub fn should_prevent_exit(code: Option<i32>, allow_exit: bool) -> bool {
    code.is_none() && !allow_exit
}

pub fn request_app_exit<R: tauri::Runtime>(app_handle: &tauri::AppHandle<R>) {
    ALLOW_APP_EXIT.store(true, Ordering::SeqCst);
    app_handle.exit(0);
}

pub fn set_main_window_closing(closing: bool) {
    CLOSING_MAIN_WINDOW.store(closing, Ordering::SeqCst);
}

pub fn is_main_window_closing() -> bool {
    CLOSING_MAIN_WINDOW.load(Ordering::SeqCst)
}

struct OpeningMainWindowGuard;

impl OpeningMainWindowGuard {
    fn try_acquire() -> Option<Self> {
        CREATING_MAIN_WINDOW
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for OpeningMainWindowGuard {
    fn drop(&mut self) {
        CREATING_MAIN_WINDOW.store(false, Ordering::Release);
    }
}

pub fn theme_background_color(theme: Option<&str>) -> tauri::window::Color {
    use tauri::window::Color;
    match theme {
        Some("arcane-library") => Color(0x0a, 0x09, 0x12, 0xff),
        Some("vaporwave") => Color(0x12, 0x08, 0x1f, 0xff),
        Some("lofi") => Color(0x0f, 0x12, 0x26, 0xff),
        Some("dark") => Color(0x14, 0x15, 0x18, 0xff),
        Some("light") => Color(0xf4, 0xf5, 0xf7, 0xff),
        Some("terminal-green") => Color(0x05, 0x08, 0x06, 0xff),
        Some("arctic-ice") => Color(0xee, 0xf4, 0xf7, 0xff),
        Some("art-deco-gold") => Color(0x0c, 0x0c, 0x0d, 0xff),
        Some("alpine-dawn") => Color(0x10, 0x15, 0x1c, 0xff),
        Some("matcha") => Color(0xf1, 0xef, 0xe1, 0xff),
        Some("desert-night") => Color(0x12, 0x0e, 0x1a, 0xff),
        Some("brushed-steel") => Color(0x1b, 0x1d, 0x21, 0xff),
        Some("aurora-sky") => Color(0x07, 0x0b, 0x12, 0xff),
        Some("strawberry-cream") => Color(0xfa, 0xf1, 0xee, 0xff),
        Some("snow-day") => Color(0xee, 0xf1, 0xf2, 0xff),
        // "tokyo-rain" and default fallback
        _ => Color(0x0b, 0x0d, 0x14, 0xff),
    }
}

fn load_theme_name_from_conn(conn: &Connection) -> Option<String> {
    if let Ok(raw) = conn.query_row(
        "SELECT value FROM settings WHERE key = 'hostTheme'",
        [],
        |r| r.get::<_, String>(0),
    ) {
        if let Ok(parsed) = serde_json::from_str::<String>(&raw) {
            let trimmed = parsed.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(name) = val.get("name").and_then(|v| v.as_str()) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    if let Ok(raw) = conn.query_row(
        "SELECT value FROM ui_prefs WHERE key = 'theme'",
        [],
        |r| r.get::<_, String>(0),
    ) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    None
}

fn load_theme_background_color_from_db() -> tauri::window::Color {
    let db_path = crate::paths::get_db_path();
    let theme = crate::db::open_connection(&db_path)
        .ok()
        .and_then(|conn| load_theme_name_from_conn(&conn));
    theme_background_color(theme.as_deref())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowBoundsDto {
    pub x: i32,
    pub y: i32,
    #[serde(alias = "w")]
    pub width: u32,
    #[serde(alias = "h")]
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
}

pub fn is_valid_window_bounds(bounds: &WindowBoundsDto, monitors: &[(i32, i32, u32, u32)]) -> bool {
    // Reject Windows minimized sentinel (-32000) and undersized dimensions
    if bounds.x <= -10000 || bounds.y <= -10000 {
        return false;
    }
    if bounds.width < MIN_WIDTH_96_DPI || bounds.height < MIN_HEIGHT_96_DPI {
        return false;
    }
    if monitors.is_empty() {
        return true;
    }

    // Require the top titlebar strip to remain reachable on at least one monitor
    let bx1 = bounds.x as i64;
    let bx2 = bx1 + bounds.width as i64;
    let by1 = bounds.y as i64;
    let by2 = by1 + 40;

    monitors.iter().any(|&(mx, my, mw, mh)| {
        let mx1 = mx as i64;
        let mx2 = mx1 + mw as i64;
        let my1 = my as i64;
        let my2 = my1 + mh as i64;
        let overlap_w = bx2.min(mx2) - bx1.max(mx1);
        let overlap_h = by2.min(my2) - by1.max(my1);
        overlap_w >= 80 && overlap_h >= 20
    })
}

fn resolve_valid_saved_bounds(monitors: &[(i32, i32, u32, u32)]) -> Option<WindowBoundsDto> {
    let db_path = crate::paths::get_db_path();
    let conn = crate::db::open_connection(&db_path).ok()?;
    let bounds = load_window_bounds(&conn)?;
    is_valid_window_bounds(&bounds, monitors).then_some(bounds)
}

pub fn save_current_window_bounds(window: &tauri::Window) {
    if window.is_minimized().unwrap_or(false) {
        return;
    }

    let maximized = window.is_maximized().unwrap_or(false);
    let (x, y) = if let Ok(pos) = window.outer_position() {
        (pos.x, pos.y)
    } else {
        (0, 0)
    };
    let (width, height) = if let Ok(size) = window.outer_size() {
        (size.width, size.height)
    } else {
        (MIN_WIDTH_96_DPI, MIN_HEIGHT_96_DPI)
    };

    let bounds = WindowBoundsDto {
        x,
        y,
        width,
        height,
        maximized,
    };

    if !is_valid_window_bounds(&bounds, &[]) {
        return;
    }

    let db_path = crate::paths::get_db_path();
    if let Ok(conn) = crate::db::open_connection(&db_path) {
        let _ = save_window_bounds(&conn, &bounds);
    }
}

trait WindowBoundsTarget {
    fn set_min_logical_size(&self, width: f64, height: f64);
    fn collect_monitors(&self) -> Vec<(i32, i32, u32, u32)>;
    fn apply_bounds_and_show_state(&self, bounds: &WindowBoundsDto);
    fn center_window(&self);
}

macro_rules! impl_window_bounds_target {
    ($ty:ident) => {
        impl<R: tauri::Runtime> WindowBoundsTarget for tauri::$ty<R> {
            fn set_min_logical_size(&self, width: f64, height: f64) {
                let _ = self.set_min_size(Some(tauri::Size::Logical(
                    tauri::LogicalSize::new(width, height),
                )));
            }

            fn collect_monitors(&self) -> Vec<(i32, i32, u32, u32)> {
                self.available_monitors()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|m| {
                        let pos = m.position();
                        let size = m.size();
                        (pos.x, pos.y, size.width, size.height)
                    })
                    .collect()
            }

            fn apply_bounds_and_show_state(&self, bounds: &WindowBoundsDto) {
                let _ = self.set_position(tauri::Position::Physical(
                    tauri::PhysicalPosition::new(bounds.x, bounds.y),
                ));
                let _ = self.set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
                    bounds.width,
                    bounds.height,
                )));
                if bounds.maximized {
                    let _ = self.maximize();
                }
            }

            fn center_window(&self) {
                let _ = self.center();
            }
        }
    };
}

impl_window_bounds_target!(Window);
impl_window_bounds_target!(WebviewWindow);

fn apply_saved_bounds_to<T: WindowBoundsTarget>(window: &T) {
    window.set_min_logical_size(MIN_WIDTH_96_DPI as f64, MIN_HEIGHT_96_DPI as f64);
    let monitors = window.collect_monitors();
    if let Some(bounds) = resolve_valid_saved_bounds(&monitors) {
        window.apply_bounds_and_show_state(&bounds);
    } else {
        window.center_window();
    }
}

pub fn apply_saved_window_bounds<R: tauri::Runtime>(window: &tauri::Window<R>) {
    apply_saved_bounds_to(window);
}

pub fn apply_saved_webview_window_bounds<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    apply_saved_bounds_to(window);
}

pub fn minimum_size_for_dpi(dpi: u32) -> (u32, u32) {
    let d = if dpi == 0 { 96 } else { dpi } as f64;
    let w = ((MIN_WIDTH_96_DPI as f64 * d) / 96.0).round() as u32;
    let h = ((MIN_HEIGHT_96_DPI as f64 * d) / 96.0).round() as u32;
    (w, h)
}

pub fn check_activation_cooldown() -> bool {
    let now = Instant::now();
    let mut guard = LAST_ACTIVATION_TIME.lock().unwrap();
    if let Some(last) = *guard {
        if now.duration_since(last) < Duration::from_secs(ACTIVATION_COOLDOWN_SECS) {
            return false; // Cooldown active, reject duplicate click
        }
    }
    *guard = Some(now);
    true
}

pub fn reset_activation_cooldown() {
    let mut guard = LAST_ACTIVATION_TIME.lock().unwrap();
    *guard = None;
}

pub fn save_window_bounds(conn: &Connection, bounds: &WindowBoundsDto) -> Result<(), String> {
    let json = serde_json::to_string(bounds).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('hostWindow', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = ?1",
        rusqlite::params![json],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn load_window_bounds(conn: &Connection) -> Option<WindowBoundsDto> {
    let mut stmt = conn
        .prepare("SELECT value FROM settings WHERE key = 'hostWindow'")
        .ok()?;
    let val_str: String = stmt.query_row([], |r| r.get(0)).ok()?;
    serde_json::from_str(&val_str).ok()
}

/// Grants any background Furphy instance permission to take foreground focus.
pub fn allow_set_foreground_window() {
    #[cfg(windows)]
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

fn focus_existing_main_window<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        let _ = bring_window_to_front(hwnd.0 as isize);
    }
}

fn create_and_show_main_window<R: tauri::Runtime>(
    app_handle: &tauri::AppHandle<R>,
    on_main_thread_already: bool,
) {
    use tauri::Manager;

    if !is_main_window_closing() {
        if let Some(existing) = app_handle.get_webview_window("main") {
            if on_main_thread_already {
                focus_existing_main_window(&existing);
            } else {
                let _ = app_handle.run_on_main_thread(move || {
                    focus_existing_main_window(&existing);
                });
            }
            return;
        }
    }

    let builder = tauri::WebviewWindowBuilder::new(
        app_handle,
        "main",
        tauri::WebviewUrl::App("index.html".into()),
    )
    .title(if crate::paths::is_dev() {
        "Furphy Dev"
    } else {
        "Furphy Addon Manager"
    })
    .inner_size(1100.0, 750.0)
    .min_inner_size(MIN_WIDTH_96_DPI as f64, MIN_HEIGHT_96_DPI as f64)
    .resizable(true)
    .fullscreen(false)
    .visible(false)
    .center()
    .background_color(load_theme_background_color_from_db());

    let window_res = if let Some(icon) = app_handle.default_window_icon().cloned() {
        match builder.icon(icon) {
            Ok(b) => b.build(),
            Err(e) => Err(e),
        }
    } else {
        builder.build()
    };

    match window_res {
        Ok(window) => {
            set_main_window_closing(false);
            apply_saved_webview_window_bounds(&window);
            if on_main_thread_already {
                focus_existing_main_window(&window);
            } else {
                let win_for_main = window.clone();
                let _ = app_handle.run_on_main_thread(move || {
                    focus_existing_main_window(&win_for_main);
                });
            }
        }
        Err(e) => {
            crate::logging::append_app_log("ERROR", &format!("Failed to build main window: {}", e));
        }
    }
}

/// Builds and shows the main window directly on the main thread during startup setup.
pub fn open_main_window_on_startup<R: tauri::Runtime>(app_handle: &tauri::AppHandle<R>) {
    let Some(_guard) = OpeningMainWindowGuard::try_acquire() else {
        return;
    };
    create_and_show_main_window(app_handle, true);
}

/// Focuses an existing main window on the UI thread, or creates it off-callback
/// to avoid WebView2 COM re-entrancy inside Win32 tray menu callbacks.
pub fn request_open_main_window<R: tauri::Runtime>(app_handle: tauri::AppHandle<R>) {
    use tauri::Manager;

    if !is_main_window_closing() {
        if let Some(existing) = app_handle.get_webview_window("main") {
            let _ = app_handle.run_on_main_thread(move || {
                focus_existing_main_window(&existing);
            });
            return;
        }
    }

    std::thread::spawn(move || {
        let Some(_guard) = OpeningMainWindowGuard::try_acquire() else {
            return;
        };
        // If user clicked open immediately after clicking Close, wait briefly for WebView2 teardown.
        for _ in 0..80 {
            if !is_main_window_closing() && app_handle.get_webview_window("main").is_none() {
                break;
            }
            if !is_main_window_closing() && app_handle.get_webview_window("main").is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        create_and_show_main_window(&app_handle, false);
    });
}

/// Shows, unminimizes, focuses, and raises the primary Tauri webview window.
pub fn show_and_focus_main_window<R: tauri::Runtime>(app_handle: &tauri::AppHandle<R>) {
    request_open_main_window(app_handle.clone());
}

/// Activates window, restores if minimized, brings to front, sets foreground.
/// Flashes 3 times if Windows foreground lock prevents focus.
pub fn bring_window_to_front(hwnd_raw: isize) -> Result<(), String> {
    #[cfg(windows)]
    unsafe {
        let hwnd = hwnd_raw as HWND;
        if hwnd == 0 {
            return Err("Invalid window handle".to_string());
        }

        // Preserve maximized state; only restore when actually minimized.
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        BringWindowToTop(hwnd);

        let fore_hwnd = GetForegroundWindow();
        let fore_thread = GetWindowThreadProcessId(fore_hwnd, std::ptr::null_mut());
        let window_thread = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
        let attach_thread = if window_thread != 0 {
            window_thread
        } else {
            GetCurrentThreadId()
        };

        let attached = if fore_thread != 0 && fore_thread != attach_thread {
            AttachThreadInput(attach_thread, fore_thread, 1) != 0
        } else {
            false
        };

        let set_res: BOOL = SetForegroundWindow(hwnd);

        if attached {
            AttachThreadInput(attach_thread, fore_thread, 0);
        }

        // Verify if it actually became foreground; else flash 3 times
        if set_res == 0 || GetForegroundWindow() != hwnd {
            let mut flash_info = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_ALL,
                uCount: 3,
                dwTimeout: 0,
            };
            FlashWindowEx(&mut flash_info);
        }
    }

    #[cfg(not(windows))]
    let _ = hwnd_raw;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_minimum_size_scaling_math() {
        assert_eq!(minimum_size_for_dpi(96), (1040, 660));
        assert_eq!(minimum_size_for_dpi(120), (1300, 825));
        assert_eq!(minimum_size_for_dpi(144), (1560, 990));
        assert_eq!(minimum_size_for_dpi(192), (2080, 1320));
    }

    #[test]
    fn test_activation_cooldown() {
        reset_activation_cooldown();
        assert!(check_activation_cooldown());
        // Immediate second click should be rejected by cooldown
        assert!(!check_activation_cooldown());
        reset_activation_cooldown();
        assert!(check_activation_cooldown());
    }

    #[test]
    fn test_window_bounds_db_roundtrip() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT)", []).unwrap();

        let bounds = WindowBoundsDto {
            x: 100,
            y: 150,
            width: 1200,
            height: 800,
            maximized: false,
        };

        save_window_bounds(&conn, &bounds).unwrap();
        let loaded = load_window_bounds(&conn).unwrap();
        assert_eq!(loaded, bounds);
    }

    #[test]
    fn test_window_bounds_v1_format_and_corrupt_json() {
        // 1. v1 format uses {"x": 100, "y": 150, "w": 1200, "h": 800} without maximized
        let v1_json = r#"{"x":100,"y":150,"w":1200,"h":800}"#;
        let bounds: WindowBoundsDto = serde_json::from_str(v1_json).unwrap();
        assert_eq!(bounds.x, 100);
        assert_eq!(bounds.y, 150);
        assert_eq!(bounds.width, 1200);
        assert_eq!(bounds.height, 800);
        assert!(!bounds.maximized);

        // 2. Corrupt JSON in DB safely yields None
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT)", []).unwrap();
        conn.execute("INSERT INTO settings (key, value) VALUES ('hostWindow', '{corrupt-json') ", []).unwrap();
        assert!(load_window_bounds(&conn).is_none());
    }

    #[test]
    fn test_should_prevent_exit_policy() {
        assert!(should_prevent_exit(None, false));
        assert!(!should_prevent_exit(None, true));
        assert!(!should_prevent_exit(Some(0), false));
        assert!(!should_prevent_exit(Some(1), true));
    }

    #[test]
    fn test_is_valid_window_bounds_guards_minimized_and_offscreen() {
        let monitors = vec![(0, 0, 1920, 1080), (1920, 0, 2560, 1440)];

        // Valid primary monitor placement
        assert!(is_valid_window_bounds(
            &WindowBoundsDto {
                x: 100,
                y: 100,
                width: 1100,
                height: 750,
                maximized: false,
            },
            &monitors
        ));

        // Valid secondary monitor placement
        assert!(is_valid_window_bounds(
            &WindowBoundsDto {
                x: 2000,
                y: 120,
                width: 1200,
                height: 800,
                maximized: true,
            },
            &monitors
        ));

        // Windows minimized sentinel (-32000, -32000) rejected even without monitors
        assert!(!is_valid_window_bounds(
            &WindowBoundsDto {
                x: -32000,
                y: -32000,
                width: 1100,
                height: 750,
                maximized: false,
            },
            &[]
        ));

        // Undersized window rejected
        assert!(!is_valid_window_bounds(
            &WindowBoundsDto {
                x: 100,
                y: 100,
                width: 500,
                height: 400,
                maximized: false,
            },
            &monitors
        ));

        // Off-screen (e.g., disconnected secondary monitor) rejected
        assert!(!is_valid_window_bounds(
            &WindowBoundsDto {
                x: 5000,
                y: 200,
                width: 1100,
                height: 750,
                maximized: false,
            },
            &monitors
        ));

        // Insufficient titlebar overlap (< 80px wide) rejected
        assert!(!is_valid_window_bounds(
            &WindowBoundsDto {
                x: -1050,
                y: 100,
                width: 1100,
                height: 750,
                maximized: false,
            },
            &monitors
        ));

        // Titlebar pushed below monitor bottom (< 20px tall) rejected
        assert!(!is_valid_window_bounds(
            &WindowBoundsDto {
                x: 100,
                y: 1070,
                width: 1100,
                height: 750,
                maximized: false,
            },
            &monitors
        ));
    }

    #[test]
    fn test_theme_background_color_all_16_themes_and_fallback() {
        use tauri::window::Color;

        let expected = [
            ("tokyo-rain", Color(0x0b, 0x0d, 0x14, 0xff)),
            ("arcane-library", Color(0x0a, 0x09, 0x12, 0xff)),
            ("vaporwave", Color(0x12, 0x08, 0x1f, 0xff)),
            ("lofi", Color(0x0f, 0x12, 0x26, 0xff)),
            ("dark", Color(0x14, 0x15, 0x18, 0xff)),
            ("light", Color(0xf4, 0xf5, 0xf7, 0xff)),
            ("terminal-green", Color(0x05, 0x08, 0x06, 0xff)),
            ("arctic-ice", Color(0xee, 0xf4, 0xf7, 0xff)),
            ("art-deco-gold", Color(0x0c, 0x0c, 0x0d, 0xff)),
            ("alpine-dawn", Color(0x10, 0x15, 0x1c, 0xff)),
            ("matcha", Color(0xf1, 0xef, 0xe1, 0xff)),
            ("desert-night", Color(0x12, 0x0e, 0x1a, 0xff)),
            ("brushed-steel", Color(0x1b, 0x1d, 0x21, 0xff)),
            ("aurora-sky", Color(0x07, 0x0b, 0x12, 0xff)),
            ("strawberry-cream", Color(0xfa, 0xf1, 0xee, 0xff)),
            ("snow-day", Color(0xee, 0xf1, 0xf2, 0xff)),
        ];

        for (name, color) in expected {
            assert_eq!(theme_background_color(Some(name)), color, "mismatch for {}", name);
        }

        let tokyo = Color(0x0b, 0x0d, 0x14, 0xff);
        assert_eq!(theme_background_color(None), tokyo);
        assert_eq!(theme_background_color(Some("unknown-theme")), tokyo);
    }

    #[test]
    fn test_opening_main_window_guard_single_flight_and_drop() {
        let g1 = OpeningMainWindowGuard::try_acquire();
        assert!(g1.is_some());
        assert!(OpeningMainWindowGuard::try_acquire().is_none());
        drop(g1);

        let g2 = OpeningMainWindowGuard::try_acquire();
        assert!(g2.is_some());
        drop(g2);

        // Verify Drop resets guard on panic
        let res = std::panic::catch_unwind(|| {
            let _g3 = OpeningMainWindowGuard::try_acquire().expect("guard acquired");
            panic!("simulated panic during build");
        });
        assert!(res.is_err());
        assert!(OpeningMainWindowGuard::try_acquire().is_some());
    }

    #[test]
    fn test_main_window_closing_flag() {
        set_main_window_closing(false);
        assert!(!is_main_window_closing());
        set_main_window_closing(true);
        assert!(is_main_window_closing());
        set_main_window_closing(false);
        assert!(!is_main_window_closing());
    }
}
