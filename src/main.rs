#![windows_subsystem = "windows"]

mod actions;
mod autostart;
mod capture;
mod config;
mod overlay;
mod pin;
mod save;

use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::{NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIIF_INFO, NOTIFYICONDATAW, Shell_NotifyIconW, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;

const TRAY_MESSAGE: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const OPEN_CONFIG: usize = 1;
const RELOAD_CONFIG: usize = 2;
const AUTOSTART: usize = 3;
const EXIT: usize = 4;

thread_local! {
    static HOTKEY: RefCell<Option<(u32, u32)>> = const { RefCell::new(None) };
}

fn copy_wide(dst: &mut [u16], value: &str) {
    let capacity = dst.len().saturating_sub(1);
    for (d, c) in dst.iter_mut().take(capacity).zip(value.encode_utf16()) {
        *d = c;
    }
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

fn notify(hwnd: HWND, message: &str) {
    let mut data = tray_data(hwnd);
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_INFO;
    copy_wide(&mut data.szInfoTitle, "SnipPin");
    copy_wide(&mut data.szInfo, message);
    unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &data); }
}

fn reload(hwnd: HWND) {
    let config = match config::load() {
        Ok((config, _)) => config,
        Err(error) => { notify(hwnd, &format!("配置错误：{error}")); return; }
    };
    let new = match config::parse_hotkey(&config.hotkey) {
        Ok(key) => key,
        Err(error) => { notify(hwnd, &format!("热键错误：{error}")); return; }
    };
    let old = HOTKEY.with(|key| *key.borrow());
    if old == Some(new) { return; }
    unsafe {
        if old.is_some() { let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID); }
        match RegisterHotKey(Some(hwnd), HOTKEY_ID, HOT_KEY_MODIFIERS(new.0), new.1) {
            Ok(()) => HOTKEY.with(|key| *key.borrow_mut() = Some(new)),
            Err(error) => {
                let restored = old.filter(|&(mods, vk)| RegisterHotKey(Some(hwnd), HOTKEY_ID, HOT_KEY_MODIFIERS(mods), vk).is_ok());
                HOTKEY.with(|key| *key.borrow_mut() = restored);
                notify(hwnd, &format!("热键注册失败：{error}{}", if old.is_some() && restored.is_none() { "；旧热键恢复失败" } else { "" }));
            }
        }
    }
}

fn open_config(hwnd: HWND) {
    let path = match std::env::current_exe() {
        Ok(path) => path.with_file_name("config.toml"),
        Err(error) => { notify(hwnd, &format!("无法定位配置：{error}")); return; }
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let result = unsafe { ShellExecuteW(Some(hwnd), w!("open"), PCWSTR(wide.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if result.0 as isize <= 32 { notify(hwnd, "无法打开配置文件"); }
}

fn menu(hwnd: HWND) {
    unsafe {
        let menu = match CreatePopupMenu() { Ok(menu) => menu, Err(error) => { notify(hwnd, &format!("无法创建菜单：{error}")); return; } };
        let enabled = match autostart::is_enabled() { Ok(value) => value, Err(error) => { notify(hwnd, &error); false } };
        let added = AppendMenuW(menu, MF_STRING, OPEN_CONFIG, w!("打开配置"))
            .and_then(|_| AppendMenuW(menu, MF_STRING, RELOAD_CONFIG, w!("重载配置")))
            .and_then(|_| AppendMenuW(menu, MF_STRING | if enabled { MF_CHECKED } else { MF_UNCHECKED }, AUTOSTART, w!("开机自启")))
            .and_then(|_| AppendMenuW(menu, MF_STRING, EXIT, w!("退出")));
        if let Err(error) = added { let _ = DestroyMenu(menu); notify(hwnd, &format!("无法创建菜单项：{error}")); return; }
        let mut point = POINT::default();
        if GetCursorPos(&mut point).is_err() { let _ = DestroyMenu(menu); return; }
        let _ = SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, None, hwnd, None).0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match command {
            OPEN_CONFIG => open_config(hwnd),
            RELOAD_CONFIG => reload(hwnd),
            AUTOSTART => match autostart::is_enabled().and_then(|enabled| autostart::set_enabled(!enabled)) {
                Ok(()) => {}, Err(error) => notify(hwnd, &error),
            },
            EXIT => { let _ = DestroyWindow(hwnd); },
            _ => {},
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        TRAY_MESSAGE if lparam.0 as u32 == WM_RBUTTONUP || lparam.0 as u32 == WM_CONTEXTMENU => { menu(hwnd); LRESULT(0) }
        WM_HOTKEY if wparam.0 == HOTKEY_ID as usize => {
            if let Err(error) = overlay::show(hwnd) { notify(hwnd, &format!("无法开始截图：{error}")); }
            LRESULT(0)
        }
        save::SAVE_FAILED => {
            for error in save::take_errors() { notify(hwnd, &format!("保存失败：{error}")); }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                if HOTKEY.with(|key| key.borrow_mut().take()).is_some() { let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID); }
                let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn run() -> windows::core::Result<()> {
    unsafe {
        let mutex = CreateMutexW(None, false, w!("Local\\SnipPin.SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS { let _ = CloseHandle(mutex); return Ok(()); }
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW { hInstance: instance, lpszClassName: w!("SnipPin.MessageWindow"), lpfnWndProc: Some(window_proc), ..Default::default() };
        if RegisterClassW(&class) == 0 { let _ = CloseHandle(mutex); return Err(windows::core::Error::from_thread()); }
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class.lpszClassName, w!("SnipPin"), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(instance), None)?;
        // Monochrome 16×16 icon: a white outlined capture frame on transparent pixels.
        let mut and_mask = [0xffu8; 64];
        let mut xor_mask = [0u8; 64];
        for y in 2..14 {
            for x in 2..14 {
                if y == 2 || y == 13 || x == 2 || x == 13 {
                    let index = y * 4 + x / 8;
                    let bit = 0x80 >> (x % 8);
                    and_mask[index] &= !bit;
                    xor_mask[index] |= bit;
                }
            }
        }
        let icon = CreateIcon(Some(instance), 16, 16, 1, 1, and_mask.as_ptr(), xor_mask.as_ptr())?;
        let mut data = tray_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY_MESSAGE;
        data.hIcon = icon;
        copy_wide(&mut data.szTip, "SnipPin");
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            let _ = DestroyIcon(icon); let _ = DestroyWindow(hwnd); let _ = CloseHandle(mutex);
            return Err(windows::core::Error::from_thread());
        }
        reload(hwnd);
        let mut message = MSG::default();
        loop {
            let status = GetMessageW(&mut message, None, 0, 0).0;
            if status <= 0 { break; }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let _ = DestroyIcon(icon);
        let _ = CloseHandle(mutex);
        Ok(())
    }
}

fn main() { let _ = run(); }
