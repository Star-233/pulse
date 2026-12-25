#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMode {
    /// 单进程一体模式（直接双击使用）
    Standalone,
    /// 托盘监视器模式（附着到已在运行的 `--daemon` 后台守护进程）
    Monitor,
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT,
        POINT, WPARAM,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        BITMAPV5HEADER, BI_BITFIELDS, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
        HBITMAP,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        ShellExecuteW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
        HICON, HMENU, ICONINFO, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, MF_CHECKED,
        MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MessageBoxW, PostMessageW,
        PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_LEFTBUTTON, TPM_NONOTIFY, TPM_RETURNCMD,
        TrackPopupMenu, TranslateMessage, WM_APP, WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP,
        WNDCLASSW,
    };

    use super::TrayMode;
    use crate::config::Config;
    use crate::ipc;
    use crate::logger;
    use crate::worker::{Command, ConnStatus, Controller, UiSnapshot};

    const WM_TRAYICON: u32 = WM_APP + 1;
    const WM_STATE_UPDATED: u32 = WM_APP + 2;
    const TRAY_UID: u32 = 1;

    const ID_RECONNECT: usize = 1001;
    const ID_OPEN_CONFIG: usize = 1002;
    const ID_OPEN_LOG: usize = 1003;
    const ID_AUTOSTART: usize = 1004;
    const ID_EXIT: usize = 1005;
    const ID_EXIT_ALL: usize = 1006;

    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const RUN_VALUE_NAME: &str = "Pulse";

    struct TrayCtx {
        mode: TrayMode,
        ctrl: Arc<Controller>,
        exe_dir: PathBuf,
        exe_path: PathBuf,
        icon_online: usize,
        icon_warn: usize,
        icon_error: usize,
        last_status: ConnStatus,
    }

    static CTX: OnceLock<std::sync::Mutex<TrayCtx>> = OnceLock::new();
    static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn copy_tip(dst: &mut [u16; 128], text: &str) {
        let mut w: Vec<u16> = OsStr::new(text).encode_wide().collect();
        w.truncate(127);
        dst.fill(0);
        for (i, ch) in w.into_iter().enumerate() {
            dst[i] = ch;
        }
    }

    fn make_dot_icon(r: u8, g: u8, b: u8) -> HICON {
        const SIZE: i32 = 16;
        let header = BITMAPV5HEADER {
            bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: SIZE,
            bV5Height: -SIZE,
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_BITFIELDS,
            bV5RedMask: 0x00FF_0000,
            bV5GreenMask: 0x0000_FF00,
            bV5BlueMask: 0x0000_00FF,
            bV5AlphaMask: 0xFF00_0000,
            ..unsafe { std::mem::zeroed() }
        };

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbm_color: HBITMAP = unsafe {
            CreateDIBSection(
                ptr::null_mut(),
                &header as *const _ as *const _,
                DIB_RGB_COLORS,
                &mut bits,
                ptr::null_mut(),
                0,
            )
        };
        if hbm_color.is_null() || bits.is_null() {
            return ptr::null_mut();
        }

        let pixels = unsafe {
            std::slice::from_raw_parts_mut(bits as *mut u32, (SIZE * SIZE) as usize)
        };
        let center = (SIZE as f32 - 1.0) / 2.0;
        let outer_r = 6.6f32;
        let inner_r = 5.4f32;

        for y in 0..SIZE {
            for x in 0..SIZE {
                let dx = x as f32 - center;
                let dy = y as f32 - center;
                let d = (dx * dx + dy * dy).sqrt();
                let (pr, pg, pb, pa) = if d <= inner_r {
                    (r, g, b, 255u8)
                } else if d <= outer_r {
                    let t = ((outer_r - d) / (outer_r - inner_r)).clamp(0.0, 1.0);
                    (
                        (255.0 * (1.0 - t) + r as f32 * t) as u8,
                        (255.0 * (1.0 - t) + g as f32 * t) as u8,
                        (255.0 * (1.0 - t) + b as f32 * t) as u8,
                        255u8,
                    )
                } else if d <= outer_r + 1.0 {
                    let a = ((outer_r + 1.0 - d) * 255.0).clamp(0.0, 255.0) as u8;
                    (255, 255, 255, a)
                } else {
                    (0, 0, 0, 0)
                };
                let af = pa as f32 / 255.0;
                let rr = (pr as f32 * af) as u32;
                let gg = (pg as f32 * af) as u32;
                let bb = (pb as f32 * af) as u32;
                pixels[(y * SIZE + x) as usize] =
                    ((pa as u32) << 24) | (rr << 16) | (gg << 8) | bb;
            }
        }

        let mask_bytes = vec![0u8; (SIZE * SIZE / 8) as usize];
        let hbm_mask = unsafe { CreateBitmap(SIZE, SIZE, 1, 1, mask_bytes.as_ptr() as *const _) };
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = unsafe { CreateIconIndirect(&info) };
        unsafe {
            DeleteObject(hbm_color as _);
            if !hbm_mask.is_null() {
                DeleteObject(hbm_mask as _);
            }
        }
        icon
    }

    fn status_label(status: ConnStatus) -> &'static str {
        match status {
            ConnStatus::Connecting => "连接中",
            ConnStatus::Online => "在线",
            ConnStatus::Reconnecting => "重连中",
            ConnStatus::ConfigMissing => "待配置",
            ConnStatus::Error => "异常",
        }
    }

    fn icon_for(ctx: &TrayCtx, status: ConnStatus) -> HICON {
        match status {
            ConnStatus::Online => ctx.icon_online as HICON,
            ConnStatus::Connecting | ConnStatus::Reconnecting => ctx.icon_warn as HICON,
            ConnStatus::ConfigMissing | ConnStatus::Error => ctx.icon_error as HICON,
        }
    }

    fn build_nid(hwnd: HWND, ctx: &TrayCtx) -> NOTIFYICONDATAW {
        let snap = ctx.ctrl.snapshot();
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = icon_for(ctx, snap.status);
        let prefix = match ctx.mode {
            TrayMode::Monitor => "Pulse (后台守护)",
            TrayMode::Standalone => "Pulse",
        };
        let tip = if snap.ip.is_empty() {
            format!("{} · {}\n{}", prefix, status_label(snap.status), snap.detail)
        } else if snap.last_ok.is_empty() {
            format!(
                "{} · {} ({})\n{}",
                prefix,
                status_label(snap.status),
                snap.ip,
                snap.detail
            )
        } else {
            format!(
                "{} · {} ({})\n最后心跳 {}",
                prefix,
                status_label(snap.status),
                snap.ip,
                snap.last_ok
            )
        };
        copy_tip(&mut nid.szTip, &tip);
        nid
    }

    fn add_tray_icon(hwnd: HWND, ctx: &TrayCtx) {
        let nid = build_nid(hwnd, ctx);
        unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
    }

    fn update_tray_icon(hwnd: HWND, ctx: &mut TrayCtx) {
        let snap = ctx.ctrl.snapshot();
        ctx.last_status = snap.status;
        let nid = build_nid(hwnd, ctx);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    fn remove_tray_icon(hwnd: HWND) {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    }

    fn is_autostart_enabled() -> bool {
        let mut hkey: HKEY = ptr::null_mut();
        let subkey = wide(RUN_SUBKEY);
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) } != 0
        {
            return false;
        }
        let name = wide(RUN_VALUE_NAME);
        let mut size: u32 = 0;
        let ret = unsafe {
            RegQueryValueExW(
                hkey,
                name.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut size,
            )
        };
        unsafe { RegCloseKey(hkey) };
        ret == 0 && size > 0
    }

    fn set_autostart(enabled: bool, exe_path: &Path) -> Result<(), String> {
        let mut hkey: HKEY = ptr::null_mut();
        let subkey = wide(RUN_SUBKEY);
        let open_ret = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey)
        };
        if open_ret != 0 {
            return Err(format!("打开自启注册表项失败：{}", open_ret));
        }
        let name = wide(RUN_VALUE_NAME);
        let res = if enabled {
            let value = format!("\"{}\"", exe_path.display());
            let wval = wide(&value);
            let bytes = (wval.len() * 2) as u32;
            let ret = unsafe {
                RegSetValueExW(
                    hkey,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    wval.as_ptr() as *const u8,
                    bytes,
                )
            };
            if ret == 0 {
                Ok(())
            } else {
                Err(format!("写入自启项失败：{}", ret))
            }
        } else {
            let ret = unsafe { RegDeleteValueW(hkey, name.as_ptr()) };
            if ret == 0 || ret == 2 {
                Ok(())
            } else {
                Err(format!("删除自启项失败：{}", ret))
            }
        };
        unsafe { RegCloseKey(hkey) };
        res
    }

    pub fn open_in_notepad(path: &Path) {
        let op = wide("open");
        let file = wide("notepad.exe");
        let params = wide(&format!("\"{}\"", path.display()));
        unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                ptr::null(),
                1,
            );
        }
    }

    fn show_context_menu(hwnd: HWND, mode: TrayMode, snap: &UiSnapshot) -> usize {
        let hmenu: HMENU = unsafe { CreatePopupMenu() };
        if hmenu.is_null() {
            return 0;
        }

        let mode_tag = match mode {
            TrayMode::Monitor => " · 后台守护",
            TrayMode::Standalone => "",
        };
        let line1 = if snap.ip.is_empty() {
            format!("状态：{}{}", status_label(snap.status), mode_tag)
        } else {
            format!(
                "状态：{}{} ({})",
                status_label(snap.status),
                mode_tag,
                snap.ip
            )
        };
        let line2 = if snap.last_ok.is_empty() {
            snap.detail.clone()
        } else {
            format!("{} · 最后心跳 {}", snap.detail, snap.last_ok)
        };

        let autostart_flags = MF_STRING
            | if is_autostart_enabled() {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };

        let exit_label = match mode {
            TrayMode::Monitor => "关闭托盘（后台继续保活）",
            TrayMode::Standalone => "退出",
        };

        unsafe {
            AppendMenuW(hmenu, MF_STRING | MF_GRAYED, 0, wide(&line1).as_ptr());
            AppendMenuW(hmenu, MF_STRING | MF_GRAYED, 0, wide(&line2).as_ptr());
            AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(hmenu, MF_STRING, ID_RECONNECT, wide("立即重连").as_ptr());
            AppendMenuW(
                hmenu,
                MF_STRING,
                ID_OPEN_CONFIG,
                wide("编辑配置 (config.toml)").as_ptr(),
            );
            AppendMenuW(
                hmenu,
                MF_STRING,
                ID_OPEN_LOG,
                wide("打开日志 (pulse.log)").as_ptr(),
            );
            AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(
                hmenu,
                autostart_flags,
                ID_AUTOSTART,
                wide("开机自启托盘").as_ptr(),
            );
            AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(hmenu, MF_STRING, ID_EXIT, wide(exit_label).as_ptr());
            if mode == TrayMode::Monitor {
                AppendMenuW(
                    hmenu,
                    MF_STRING,
                    ID_EXIT_ALL,
                    wide("彻底退出（停止后台守护）").as_ptr(),
                );
            }

            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(
                hmenu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_LEFTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y - 6,
                0,
                hwnd,
                ptr::null(),
            ) as usize;
            PostMessageW(hwnd, 0, 0, 0);
            DestroyMenu(hmenu);
            chosen
        }
    }

    fn handle_menu_command(hwnd: HWND, cmd_id: usize) {
        let data = CTX.get().map(|lock| {
            let ctx = lock.lock().unwrap_or_else(|e| e.into_inner());
            (
                ctx.mode,
                Arc::clone(&ctx.ctrl),
                ctx.exe_dir.clone(),
                ctx.exe_path.clone(),
            )
        });
        let Some((mode, ctrl, exe_dir, exe_path)) = data else {
            return;
        };
        match cmd_id {
            ID_RECONNECT => {
                ctrl.send(Command::Reconnect);
            }
            ID_OPEN_CONFIG => {
                let cfg_path = Config::config_path(&exe_dir);
                if !cfg_path.exists() {
                    let _ = Config::write_template(&exe_dir);
                }
                open_in_notepad(&cfg_path);
            }
            ID_OPEN_LOG => {
                let log_path = logger::path();
                if !log_path.exists() {
                    logger::info("日志文件已创建");
                }
                open_in_notepad(&log_path);
            }
            ID_AUTOSTART => {
                let target = !is_autostart_enabled();
                match set_autostart(target, &exe_path) {
                    Ok(()) => logger::info(format!(
                        "托盘开机自启已{}",
                        if target { "开启" } else { "关闭" }
                    )),
                    Err(e) => logger::error(e),
                }
            }
            ID_EXIT => match mode {
                TrayMode::Monitor => {
                    ctrl.send(Command::Quit);
                    unsafe { DestroyWindow(hwnd) };
                }
                TrayMode::Standalone => {
                    let text = wide(
                        "确定要退出 Pulse 吗？\n\n退出后校园网心跳保活将停止（如配置了守护任务，可能会自动重新拉起）。",
                    );
                    let title = wide("确认退出 Pulse");
                    let res = unsafe {
                        MessageBoxW(
                            hwnd,
                            text.as_ptr(),
                            title.as_ptr(),
                            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                        )
                    };
                    if res == IDYES {
                        logger::info("用户通过托盘菜单确认退出");
                        ctrl.send(Command::Quit);
                        unsafe { DestroyWindow(hwnd) };
                    }
                }
            },
            ID_EXIT_ALL => {
                let text = wide(
                    "确定要彻底退出 Pulse（包括后台守护进程）吗？\n\n退出后校园网心跳保活将停止；若配置了定时守护任务（如 PulseWatchdog），约 1 分钟内会自动重新拉起后台守护。",
                );
                let title = wide("确认彻底退出 Pulse");
                let res = unsafe {
                    MessageBoxW(
                        hwnd,
                        text.as_ptr(),
                        title.as_ptr(),
                        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                    )
                };
                if res == IDYES {
                    logger::info("用户通过托盘菜单确认彻底退出");
                    if let Err(e) = ipc::send_daemon_shutdown(&exe_dir) {
                        logger::warn(format!("通知后台守护退出失败：{}", e));
                    }
                    ctrl.send(Command::Quit);
                    unsafe { DestroyWindow(hwnd) };
                }
            }
            _ => {}
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let wm_taskbar = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
        if wm_taskbar != 0 && msg == wm_taskbar {
            if let Some(lock) = CTX.get() {
                let ctx = lock.lock().unwrap_or_else(|e| e.into_inner());
                add_tray_icon(hwnd, &ctx);
            }
            return 0;
        }

        match msg {
            WM_STATE_UPDATED => {
                if let Some(lock) = CTX.get() {
                    let mut ctx = lock.lock().unwrap_or_else(|e| e.into_inner());
                    update_tray_icon(hwnd, &mut ctx);
                }
                0
            }
            WM_TRAYICON => {
                let ev = (lparam & 0xFFFF) as u32;
                if ev == WM_RBUTTONUP {
                    let info = CTX.get().map(|lock| {
                        let ctx = lock.lock().unwrap_or_else(|e| e.into_inner());
                        (ctx.mode, ctx.ctrl.snapshot())
                    });
                    if let Some((mode, snap)) = info {
                        let cmd_id = show_context_menu(hwnd, mode, &snap);
                        if cmd_id != 0 {
                            handle_menu_command(hwnd, cmd_id);
                        }
                    }
                } else if ev == WM_LBUTTONDBLCLK {
                    let action = CTX.get().map(|lock| {
                        let ctx = lock.lock().unwrap_or_else(|e| e.into_inner());
                        (ctx.ctrl.snapshot().status, ctx.exe_dir.clone())
                    });
                    if let Some((status, exe_dir)) = action {
                        match status {
                            ConnStatus::ConfigMissing | ConnStatus::Error => {
                                open_in_notepad(&Config::config_path(&exe_dir));
                            }
                            _ => open_in_notepad(&logger::path()),
                        }
                    }
                }
                0
            }
            WM_DESTROY => {
                remove_tray_icon(hwnd);
                unsafe { PostQuitMessage(0) };
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub fn ensure_daemon_single_instance() -> bool {
        let name = wide("Global\\PulseCampusAuthDaemon");
        let handle = unsafe { CreateMutexW(ptr::null(), 1, name.as_ptr()) };
        let err = unsafe { GetLastError() };
        if handle.is_null() {
            return err != ERROR_ACCESS_DENIED && err != ERROR_ALREADY_EXISTS;
        }
        err != ERROR_ALREADY_EXISTS
    }

    pub fn ensure_tray_single_instance() -> bool {
        let name = wide("Local\\PulseCampusAuthTray");
        let handle = unsafe { CreateMutexW(ptr::null(), 1, name.as_ptr()) };
        if handle.is_null() {
            return true;
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            let text = wide("Pulse 已在系统托盘中运行。");
            let title = wide("Pulse");
            unsafe { MessageBoxW(ptr::null_mut(), text.as_ptr(), title.as_ptr(), 0x40) };
            return false;
        }
        true
    }

    fn run_monitor_loop(exe_dir: PathBuf, ctrl: Arc<Controller>, on_change: impl Fn()) {
        let mut last_key = String::new();
        loop {
            let snap = match ipc::query_daemon_status(&exe_dir) {
                Some(s) => s,
                None => UiSnapshot {
                    status: ConnStatus::Reconnecting,
                    ip: String::new(),
                    detail: "正在等待后台守护进程响应...".into(),
                    last_ok: String::new(),
                },
            };

            let key = format!("{:?}|{}|{}|{}", snap.status, snap.ip, snap.last_ok, snap.detail);
            if key != last_key {
                last_key = key;
                ctrl.set_snapshot(snap);
                on_change();
            }

            match ctrl.wait_cmd(Duration::from_secs(2)) {
                Some(Command::Quit) => break,
                Some(Command::Reconnect) => {
                    if let Err(e) = ipc::send_daemon_reconnect(&exe_dir) {
                        logger::warn(format!("向后台守护发送重连失败：{}", e));
                    }
                    // 立即快速刷新一次状态
                    let _ = ctrl.wait_cmd(Duration::from_millis(500));
                }
                None => {}
            }
        }
    }

    pub fn run(mode: TrayMode, exe_dir: PathBuf, exe_path: PathBuf, ctrl: Arc<Controller>) {
        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(ptr::null()) };
        let class_name = wide("PulseTrayWindowClass");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        unsafe { RegisterClassW(&wc) };

        let wm_taskbar_created =
            unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
        WM_TASKBAR_CREATED.store(wm_taskbar_created, Ordering::Relaxed);

        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                wide("Pulse").as_ptr(),
                0,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            logger::error("创建托盘隐藏窗口失败");
            return;
        }

        let ctx = TrayCtx {
            mode,
            ctrl: Arc::clone(&ctrl),
            exe_dir: exe_dir.clone(),
            exe_path,
            icon_online: make_dot_icon(0x22, 0xC5, 0x5E) as usize,
            icon_warn: make_dot_icon(0xF5, 0x9E, 0x0B) as usize,
            icon_error: make_dot_icon(0xEF, 0x44, 0x44) as usize,
            last_status: ConnStatus::Connecting,
        };
        add_tray_icon(hwnd, &ctx);
        let _ = CTX.set(std::sync::Mutex::new(ctx));

        let hwnd_usize = hwnd as usize;
        let worker_ctrl = Arc::clone(&ctrl);
        let notify = move || unsafe {
            PostMessageW(hwnd_usize as HWND, WM_STATE_UPDATED, 0, 0);
        };
        std::thread::spawn(move || match mode {
            TrayMode::Standalone => crate::worker::run(exe_dir, worker_ctrl, false, notify),
            TrayMode::Monitor => run_monitor_loop(exe_dir, worker_ctrl, notify),
        });

        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if let Some(lock) = CTX.get() {
            let ctx = lock.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                if ctx.icon_online != 0 {
                    DestroyIcon(ctx.icon_online as HICON);
                }
                if ctx.icon_warn != 0 {
                    DestroyIcon(ctx.icon_warn as HICON);
                }
                if ctx.icon_error != 0 {
                    DestroyIcon(ctx.icon_error as HICON);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use imp::{
    ensure_daemon_single_instance, ensure_tray_single_instance, open_in_notepad, run,
};

#[cfg(not(windows))]
pub fn ensure_daemon_single_instance() -> bool {
    true
}

#[cfg(not(windows))]
pub fn ensure_tray_single_instance() -> bool {
    true
}

#[cfg(not(windows))]
pub fn run(
    _mode: TrayMode,
    exe_dir: std::path::PathBuf,
    _exe_path: std::path::PathBuf,
    ctrl: std::sync::Arc<crate::worker::Controller>,
) {
    crate::worker::run(exe_dir, ctrl, true, || {});
}
