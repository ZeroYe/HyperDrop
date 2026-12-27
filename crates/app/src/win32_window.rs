//! Native Win32 window helpers (DPI awareness, virtual screen clamping, console attach,
//! process-verified window focus/close, and runtime WM_SETICON taskbar/window icon setup).
//! Window dragging and rounded corners are handled natively by GPUI + TitleBar.

#[cfg(target_os = "windows")]
mod imp {
    use std::{path::PathBuf, sync::OnceLock};

    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;
    const WM_CLOSE: u32 = 0x0010;
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const IMAGE_ICON: u32 = 1;
    const LR_SHARED: u32 = 0x8000;
    const GCLP_HICON: i32 = -14;
    const GCLP_HICONSM: i32 = -34;
    const SM_CXICON: i32 = 11;
    const SM_CYICON: i32 = 12;
    const SM_CXSMICON: i32 = 49;
    const SM_CYSMICON: i32 = 50;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn SetProcessDpiAwarenessContext(value: isize) -> i32;
        fn SetProcessDPIAware() -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(isize, isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, lpdw_process_id: *mut u32) -> u32;
        fn GetWindowTextW(hwnd: isize, lp_string: *mut u16, n_max_count: i32) -> i32;
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn LoadImageW(
            hinst: isize,
            name: *const u16,
            kind: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> isize;
        fn CreateIconFromResourceEx(
            presbits: *const u8,
            dw_res_size: u32,
            f_icon: i32,
            dw_ver: u32,
            cx_desired: i32,
            cy_desired: i32,
            flags: u32,
        ) -> isize;
        #[cfg(target_pointer_width = "64")]
        fn SetClassLongPtrW(hwnd: isize, n_index: i32, dw_new_long: isize) -> isize;
        #[cfg(target_pointer_width = "32")]
        fn SetClassLongW(hwnd: isize, n_index: i32, dw_new_long: isize) -> isize;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(pid: u32) -> i32;
        fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
        fn GetCurrentProcessId() -> u32;
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> isize;
        fn QueryFullProcessImageNameW(
            h_process: isize,
            dw_flags: u32,
            lp_exe_name: *mut u16,
            lpdw_size: *mut u32,
        ) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    pub fn clamp_pos_to_virtual_screen(pos: [f32; 2], win_w: f32, win_h: f32) -> Option<[f32; 2]> {
        const SM_XVIRTUALSCREEN: i32 = 76;
        const SM_YVIRTUALSCREEN: i32 = 77;
        const SM_CXVIRTUALSCREEN: i32 = 78;
        const SM_CYVIRTUALSCREEN: i32 = 79;
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN) as f32,
                GetSystemMetrics(SM_YVIRTUALSCREEN) as f32,
                GetSystemMetrics(SM_CXVIRTUALSCREEN) as f32,
                GetSystemMetrics(SM_CYVIRTUALSCREEN) as f32,
            )
        };
        if vw < 200.0 || vh < 200.0 {
            return Some(pos);
        }
        let [x, y] = pos;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let margin = 40.0;
        let max_x = (vx + vw - win_w.min(vw * 0.5).max(margin)).max(vx);
        let max_y = (vy + vh - win_h.min(vh * 0.5).max(margin)).max(vy);
        if x < vx - win_w + margin
            || x > vx + vw - margin
            || y < vy - 10.0
            || y > vy + vh - margin
        {
            return None;
        }
        Some([x.clamp(vx, max_x), y.clamp(vy, max_y)])
    }

    /// Enable Per-Monitor V2 DPI awareness so Win32 tray popups and layered bitmaps
    /// render at native physical pixels instead of being DWM-stretched and blurry.
    pub fn enable_dpi_awareness() {
        const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;
        unsafe {
            if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0 {
                let _ = SetProcessDPIAware();
            }
        }
    }

    pub fn attach_parent_console() {
        unsafe {
            let _ = AttachConsole(u32::MAX); // ATTACH_PARENT_PROCESS
        }
    }

    fn normalize_win_path(p: &str) -> String {
        p.trim()
            .trim_start_matches(r"\\?\")
            .replace('/', "\\")
            .to_ascii_lowercase()
    }

    fn current_exe_normalized() -> Option<String> {
        let p: PathBuf = std::env::current_exe().ok()?;
        Some(normalize_win_path(&p.to_string_lossy()))
    }

    fn process_image_matches(pid: u32, expected_norm: &str) -> bool {
        let hproc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if hproc == 0 {
            return false;
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(hproc, 0, buf.as_mut_ptr(), &mut len) };
        unsafe {
            let _ = CloseHandle(hproc);
        }
        if ok == 0 || len == 0 {
            return false;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        normalize_win_path(&path) == expected_norm
    }

    fn read_window_title(hwnd: isize) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }

    fn find_app_windows(
        titles: &[&str],
        exclude_current_pid: bool,
    ) -> Vec<isize> {
        struct SearchCtx<'a> {
            titles: &'a [&'a str],
            current_pid: u32,
            exclude_current_pid: bool,
            expected_exe: Option<String>,
            matches: Vec<isize>,
        }

        unsafe extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
            let ctx = unsafe { &mut *(lparam as *mut SearchCtx<'_>) };
            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            if pid == 0 || (ctx.exclude_current_pid && pid == ctx.current_pid) {
                return 1;
            }
            let title = read_window_title(hwnd);
            if title.is_empty() || !ctx.titles.iter().any(|t| *t == title) {
                return 1;
            }
            if let Some(ref expected) = ctx.expected_exe
                && !process_image_matches(pid, expected)
            {
                return 1;
            }
            ctx.matches.push(hwnd);
            1
        }

        let mut ctx = SearchCtx {
            titles,
            current_pid: unsafe { GetCurrentProcessId() },
            exclude_current_pid,
            expected_exe: current_exe_normalized(),
            matches: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(enum_proc, (&mut ctx as *mut SearchCtx<'_>) as isize);
        }
        ctx.matches
    }

    pub fn focus_existing_window_by_title(title: &str) -> bool {
        let windows = find_app_windows(&[title], true);
        let Some(&hwnd) = windows.first() else {
            return false;
        };
        unsafe {
            if IsIconic(hwnd) != 0 {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        true
    }

    /// Gracefully posts `WM_CLOSE` to any other running HyperDrop GUI windows
    /// (verified by executable image path so Explorer folders named "HyperDrop"
    /// are never touched). Used as a belt-and-suspenders fallback during tray Quit.
    pub fn close_existing_app_windows(titles: &[&str]) -> usize {
        let windows = find_app_windows(titles, true);
        for &hwnd in &windows {
            unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        windows.len()
    }

    fn create_hicon_from_bundled_ico(desired_px: i32) -> isize {
        let ico = include_bytes!("../assets/app.ico");
        if ico.len() < 6 {
            return 0;
        }
        let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
        let mut best: Option<(i32, usize, usize)> = None;
        for i in 0..count {
            let base = 6 + i * 16;
            if base + 16 > ico.len() {
                break;
            }
            let w = if ico[base] == 0 { 256i32 } else { ico[base] as i32 };
            let sz = u32::from_le_bytes([
                ico[base + 8],
                ico[base + 9],
                ico[base + 10],
                ico[base + 11],
            ]) as usize;
            let off = u32::from_le_bytes([
                ico[base + 12],
                ico[base + 13],
                ico[base + 14],
                ico[base + 15],
            ]) as usize;
            if off.saturating_add(sz) > ico.len() || sz == 0 {
                continue;
            }
            let delta = (w - desired_px).abs();
            // Prefer exact or slightly larger icon to avoid upscaling blur.
            let score = delta * 2 + if w < desired_px { 1 } else { 0 };
            if best.is_none_or(|(b_score, _, _)| score < b_score) {
                best = Some((score, off, sz));
            }
        }
        let Some((_, off, sz)) = best else {
            return 0;
        };
        unsafe {
            CreateIconFromResourceEx(
                ico[off..off + sz].as_ptr(),
                sz as u32,
                1,
                0x0003_0000,
                desired_px,
                desired_px,
                0,
            )
        }
    }

    fn load_app_hicons() -> (isize, isize) {
        static CACHED: OnceLock<(isize, isize)> = OnceLock::new();
        *CACHED.get_or_init(|| unsafe {
            let hinst = GetModuleHandleW(core::ptr::null());
            let big_w = GetSystemMetrics(SM_CXICON).max(32);
            let big_h = GetSystemMetrics(SM_CYICON).max(32);
            let sm_w = GetSystemMetrics(SM_CXSMICON).max(16);
            let sm_h = GetSystemMetrics(SM_CYSMICON).max(16);

            let mut hbig = LoadImageW(hinst, 1 as *const u16, IMAGE_ICON, big_w, big_h, LR_SHARED);
            let mut hsmall = LoadImageW(hinst, 1 as *const u16, IMAGE_ICON, sm_w, sm_h, LR_SHARED);

            if hbig == 0 {
                hbig = create_hicon_from_bundled_ico(big_w);
            }
            if hsmall == 0 {
                hsmall = create_hicon_from_bundled_ico(sm_w);
            }
            (hbig, hsmall)
        })
    }

    #[cfg(target_pointer_width = "64")]
    unsafe fn set_class_icon(hwnd: isize, idx: i32, hicon: isize) {
        unsafe {
            let _ = SetClassLongPtrW(hwnd, idx, hicon);
        }
    }

    #[cfg(target_pointer_width = "32")]
    unsafe fn set_class_icon(hwnd: isize, idx: i32, hicon: isize) {
        unsafe {
            let _ = SetClassLongW(hwnd, idx, hicon);
        }
    }

    /// Assigns HyperDrop's multi-DPI icon (`ICON_BIG` & `ICON_SMALL`) to all top-level
    /// windows owned by the current process so Windows Taskbar, Alt+Tab, and window
    /// chrome never fall back to the generic white default application icon.
    pub fn apply_app_icon_to_current_process_windows(titles: &[&str]) {
        let (hbig, hsmall) = load_app_hicons();
        if hbig == 0 && hsmall == 0 {
            return;
        }
        struct ApplyCtx<'a> {
            pid: u32,
            titles: &'a [&'a str],
            hbig: isize,
            hsmall: isize,
        }
        unsafe extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
            let ctx = unsafe { &*(lparam as *const ApplyCtx<'_>) };
            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            if pid != ctx.pid {
                return 1;
            }
            let title = read_window_title(hwnd);
            let matches_title = !title.is_empty() && ctx.titles.iter().any(|t| *t == title);
            let visible = unsafe { IsWindowVisible(hwnd) != 0 };
            if !matches_title && !visible {
                return 1;
            }
            unsafe {
                if ctx.hbig != 0 {
                    let _ = SendMessageW(hwnd, WM_SETICON, ICON_BIG, ctx.hbig);
                    set_class_icon(hwnd, GCLP_HICON, ctx.hbig);
                }
                if ctx.hsmall != 0 {
                    let _ = SendMessageW(hwnd, WM_SETICON, ICON_SMALL, ctx.hsmall);
                    set_class_icon(hwnd, GCLP_HICONSM, ctx.hsmall);
                }
            }
            1
        }
        let ctx = ApplyCtx {
            pid: unsafe { GetCurrentProcessId() },
            titles,
            hbig,
            hsmall,
        };
        unsafe {
            let _ = EnumWindows(enum_proc, (&ctx as *const ApplyCtx<'_>) as isize);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn embedded_exe_icon_resource_is_loadable() {
            unsafe {
                let hinst = GetModuleHandleW(core::ptr::null());
                let hbig = LoadImageW(hinst, 1 as *const u16, IMAGE_ICON, 32, 32, LR_SHARED);
                let hsmall = LoadImageW(hinst, 1 as *const u16, IMAGE_ICON, 16, 16, LR_SHARED);
                assert_ne!(hbig, 0, "expected PE resource #1 (32x32 icon) to be embedded");
                assert_ne!(hsmall, 0, "expected PE resource #1 (16x16 icon) to be embedded");
            }
        }

        #[test]
        fn bundled_ico_fallback_creates_valid_hicons() {
            #[link(name = "user32")]
            unsafe extern "system" {
                fn DestroyIcon(hicon: isize) -> i32;
            }
            let hbig = create_hicon_from_bundled_ico(48);
            let hsmall = create_hicon_from_bundled_ico(16);
            assert_ne!(hbig, 0);
            assert_ne!(hsmall, 0);
            unsafe {
                let _ = DestroyIcon(hbig);
                let _ = DestroyIcon(hsmall);
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use imp::{
    apply_app_icon_to_current_process_windows, attach_parent_console, clamp_pos_to_virtual_screen,
    close_existing_app_windows, enable_dpi_awareness, focus_existing_window_by_title,
};

#[cfg(not(target_os = "windows"))]
pub fn clamp_pos_to_virtual_screen(pos: [f32; 2], _win_w: f32, _win_h: f32) -> Option<[f32; 2]> {
    (pos[0].is_finite() && pos[1].is_finite()).then_some(pos)
}

#[cfg(not(target_os = "windows"))]
pub fn enable_dpi_awareness() {}

#[cfg(not(target_os = "windows"))]
pub fn attach_parent_console() {}

#[cfg(not(target_os = "windows"))]
pub fn focus_existing_window_by_title(_title: &str) -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn close_existing_app_windows(_titles: &[&str]) -> usize {
    0
}

#[cfg(not(target_os = "windows"))]
pub fn apply_app_icon_to_current_process_windows(_titles: &[&str]) {}
