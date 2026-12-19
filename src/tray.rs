//! Native Windows system tray icon (zero heavy frameworks — pure Win32 via windows-sys).
//! Keeps CloudBridge visible beside the Windows clock when the app window is closed.

#[cfg(target_os = "windows")]
mod win {
    use crate::ui::open_app_window;
    use std::ffi::OsStr;
    use std::io::Write;
    use std::net::TcpStream;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, LoadImageW, PostMessageW,
        PostQuitMessage, RegisterClassW, SetForegroundWindow, TrackPopupMenu, TranslateMessage,
        CW_USEDEFAULT, IDI_APPLICATION, IMAGE_ICON, LR_LOADFROMFILE, MF_SEPARATOR, MF_STRING, MSG,
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, WM_APP, WM_DESTROY,
        WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    const WM_TRAYICON: u32 = WM_APP + 101;
    const TRAY_UID: u32 = 1;
    const CMD_OPEN: usize = 1001;
    const CMD_PAUSE_ALL: usize = 1002;
    const CMD_RESUME_ALL: usize = 1003;
    const CMD_DOWNLOADS: usize = 1004;
    const CMD_EXTENSION: usize = 1005;
    const CMD_EXIT: usize = 1006;

    fn post_local(port: u16, path: &'static str) {
        std::thread::spawn(move || {
            let addr = format!("127.0.0.1:{}", port);
            if let Some(mut stream) = addr.parse().ok().and_then(|sa| {
                TcpStream::connect_timeout(&sa, Duration::from_secs(2)).ok()
            }) {
                let req = format!(
                    "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    path, port
                );
                let _ = stream.write_all(req.as_bytes());
            }
        });
    }

    struct TrayContext {
        url: String,
        download_dir: PathBuf,
        extension_dir: PathBuf,
    }

    static TRAY_CTX: OnceLock<TrayContext> = OnceLock::new();
    static TRAY_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn copy_tip(dst: &mut [u16; 128], tip: &str) {
        let wide = to_wide(tip);
        let len = wide.len().min(dst.len());
        dst[..len].copy_from_slice(&wide[..len]);
        if len == dst.len() {
            dst[dst.len() - 1] = 0;
        }
    }

    unsafe fn load_tray_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let candidates = [
                    dir.join("cloudbridge.ico"),
                    dir.join("installer").join("cloudbridge.ico"),
                ];
                for p in candidates {
                    if p.is_file() {
                        let wp = to_wide(&p.display().to_string());
                        let h = LoadImageW(
                            std::ptr::null_mut(),
                            wp.as_ptr(),
                            IMAGE_ICON,
                            16,
                            16,
                            LR_LOADFROMFILE,
                        );
                        if !h.is_null() {
                            return h;
                        }
                    }
                }
            }
        }
        LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
    }

    unsafe fn remove_icon(hwnd: HWND) {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAYICON {
            let ev = (lparam as u32) & 0xFFFF;
            if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                if let Some(ctx) = TRAY_CTX.get() {
                    open_app_window(&ctx.url);
                }
                return 0;
            }
            if ev == WM_RBUTTONUP {
                let menu = CreatePopupMenu();
                if !menu.is_null() {
                    let s_open = to_wide("Open CloudBridge");
                    let s_pause = to_wide("Pause All Downloads");
                    let s_resume = to_wide("Resume All Downloads");
                    let s_dl = to_wide("Open Downloads Folder");
                    let s_ext = to_wide("Browser Extensions Folder");
                    let s_exit = to_wide("Exit CloudBridge");

                    AppendMenuW(menu, MF_STRING, CMD_OPEN, s_open.as_ptr());
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                    AppendMenuW(menu, MF_STRING, CMD_PAUSE_ALL, s_pause.as_ptr());
                    AppendMenuW(menu, MF_STRING, CMD_RESUME_ALL, s_resume.as_ptr());
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                    AppendMenuW(menu, MF_STRING, CMD_DOWNLOADS, s_dl.as_ptr());
                    AppendMenuW(menu, MF_STRING, CMD_EXTENSION, s_ext.as_ptr());
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                    AppendMenuW(menu, MF_STRING, CMD_EXIT, s_exit.as_ptr());

                    let mut pt = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pt);
                    SetForegroundWindow(hwnd);
                    let cmd = TrackPopupMenu(
                        menu,
                        TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                        pt.x,
                        pt.y,
                        0,
                        hwnd,
                        std::ptr::null(),
                    );
                    PostMessageW(hwnd, WM_NULL, 0, 0);
                    DestroyMenu(menu);

                    if let Some(ctx) = TRAY_CTX.get() {
                        let port: u16 = ctx
                            .url
                            .rsplit(':')
                            .next()
                            .and_then(|s| s.trim_end_matches('/').parse().ok())
                            .unwrap_or(8787);
                        match cmd as usize {
                            CMD_OPEN => open_app_window(&ctx.url),
                            CMD_PAUSE_ALL => post_local(port, "/api/jobs/pause-all"),
                            CMD_RESUME_ALL => post_local(port, "/api/jobs/resume-all"),
                            CMD_DOWNLOADS => {
                                let _ = std::fs::create_dir_all(&ctx.download_dir);
                                let _ = open::that(&ctx.download_dir);
                            }
                            CMD_EXTENSION => {
                                let _ = open::that(&ctx.extension_dir);
                            }
                            CMD_EXIT => {
                                remove_icon(hwnd);
                                std::process::exit(0);
                            }
                            _ => {}
                        }
                    }
                }
                return 0;
            }
        } else if msg == WM_DESTROY {
            remove_icon(hwnd);
            PostQuitMessage(0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    pub fn spawn_tray(url: String, download_dir: PathBuf, extension_dir: PathBuf) {
        let _ = TRAY_CTX.set(TrayContext {
            url,
            download_dir,
            extension_dir,
        });

        std::thread::spawn(move || unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let class_name = to_wide("CloudBridgeTrayWindow");

            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return;
            }
            TRAY_HWND.store(hwnd as isize, std::sync::atomic::Ordering::Relaxed);

            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_UID;
            nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            nid.uCallbackMessage = WM_TRAYICON;
            nid.hIcon = load_tray_icon();
            copy_tip(&mut nid.szTip, "CloudBridge — Download Manager");
            Shell_NotifyIconW(NIM_DELETE, &nid);
            Shell_NotifyIconW(NIM_ADD, &nid);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    }
    pub fn update_tray_tip(tip: &str) {
        let raw = TRAY_HWND.load(std::sync::atomic::Ordering::Relaxed);
        if raw == 0 {
            return;
        }
        unsafe {
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = raw as HWND;
            nid.uID = TRAY_UID;
            nid.uFlags = NIF_TIP;
            copy_tip(&mut nid.szTip, tip);
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn remove_tray() {
        let raw = TRAY_HWND.swap(0, std::sync::atomic::Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                remove_icon(raw as HWND);
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub fn spawn_tray(url: String, download_dir: std::path::PathBuf, extension_dir: std::path::PathBuf) {
    win::spawn_tray(url, download_dir, extension_dir);
}

#[cfg(target_os = "windows")]
pub fn update_tray_tip(tip: &str) {
    win::update_tray_tip(tip);
}

#[cfg(target_os = "windows")]
pub fn remove_tray() {
    win::remove_tray();
}

#[cfg(not(target_os = "windows"))]
pub fn spawn_tray(_url: String, _download_dir: std::path::PathBuf, _extension_dir: std::path::PathBuf) {}

#[cfg(not(target_os = "windows"))]
pub fn update_tray_tip(_tip: &str) {}

#[cfg(not(target_os = "windows"))]
pub fn remove_tray() {}
