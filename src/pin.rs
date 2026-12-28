use std::{cell::Cell, ptr::null_mut, rc::Rc, sync::OnceLock};

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{actions, save};

const CLASS_NAME: windows::core::PCWSTR = w!("SnipPin.PinnedImage");
static CLASS: OnceLock<Result<(), String>> = OnceLock::new();
const COPY: usize = 1;
const SAVE: usize = 2;
const RESET: usize = 3;
const CLOSE: usize = 4;

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}

impl Surface {
    unsafe fn new(pixels: &[u8], width: i32, height: i32) -> Result<Self, String> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() { return Err("无法创建贴图绘图设备".into()); }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32,
                    biCompression: BI_RGB.0, ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = match CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => bitmap,
                Err(error) => { let _ = DeleteDC(dc); return Err(format!("无法创建贴图位图：{error}")); }
            };
            if bits.is_null() {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                return Err("无法访问贴图位图".into());
            }
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
            let previous = SelectObject(dc, bitmap.into());
            if previous.is_invalid() || previous.0 as isize == -1 {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                return Err("无法选择贴图位图".into());
            }
            Ok(Self { dc, bitmap, previous })
        }
    }
}
impl Drop for Surface {
    fn drop(&mut self) { unsafe {
        let _ = SelectObject(self.dc, self.previous);
        let _ = DeleteObject(self.bitmap.into());
        let _ = DeleteDC(self.dc);
    } }
}

struct State {
    owner: HWND,
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    surface: Surface,
    scale: Cell<f64>,
    wheel: Cell<i32>,
}

// No references into window-owned storage survive a Win32 call: nested messages may
// destroy the window while a popup menu, clipboard operation, or drag is running.
unsafe fn resize(hwnd: HWND, state: &State, scale: f64) {
    unsafe {
        let width = ((state.width as f64 * scale).round() as i32).max(1);
        let height = ((state.height as f64 * scale).round() as i32).max(1);
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() { return; }
        let w = width.saturating_add(2);
        let h = height.saturating_add(2);
        let x = ((rect.left as i64 + rect.right as i64 - w as i64) / 2) as i32;
        let y = ((rect.top as i64 + rect.bottom as i64 - h as i64) / 2) as i32;
        if SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE).is_ok() {
            state.scale.set(scale);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

unsafe fn menu(hwnd: HWND, state: &State) {
    unsafe {
        let menu = match CreatePopupMenu() {
            Ok(menu) => menu,
            Err(error) => { super::notify(state.owner, &format!("无法创建贴图菜单：{error}")); return; }
        };
        let added = AppendMenuW(menu, MF_STRING, COPY, w!("复制"))
            .and_then(|_| AppendMenuW(menu, MF_STRING, SAVE, w!("保存")))
            .and_then(|_| AppendMenuW(menu, MF_STRING, RESET, w!("恢复原尺寸")))
            .and_then(|_| AppendMenuW(menu, MF_STRING, CLOSE, w!("关闭")));
        if let Err(error) = added {
            let _ = DestroyMenu(menu);
            super::notify(state.owner, &format!("无法创建贴图菜单项：{error}"));
            return;
        }
        let mut point = POINT::default();
        if GetCursorPos(&mut point).is_err() { let _ = DestroyMenu(menu); return; }
        let _ = SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, None, hwnd, None).0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        // The menu runs a nested message loop; the window may already be gone.
        if !IsWindow(Some(hwnd)).as_bool()
            || !std::ptr::eq(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State, state)
        { return; }
        match command {
            COPY => if let Err(error) = actions::copy(state.owner, &state.pixels, state.width, state.height) { super::notify(state.owner, &error); },
            SAVE => if let Err(error) = save::save(state.owner, state.pixels.clone(), state.width, state.height) { super::notify(state.owner, &error); },
            RESET => resize(hwnd, state, 1.0),
            CLOSE => { let _ = DestroyWindow(hwnd); },
            _ => {}
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(lp.0 as *const CREATESTRUCTW);
            let state = &*(create.lpCreateParams as *const Rc<State>);
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(Rc::clone(state)) as isize);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
        if ptr.is_null() { return DefWindowProcW(hwnd, msg, wp, lp); }
        // Hold an independent reference through all potentially reentrant calls.
        Rc::increment_strong_count(ptr);
        let state = Rc::from_raw(ptr);
        if msg == WM_NCDESTROY {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(ptr));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut rect = RECT::default();
                if GetClientRect(hwnd, &mut rect).is_ok() {
                    let brush = CreateSolidBrush(COLORREF(0x00303030));
                    if !brush.is_invalid() { let _ = FrameRect(dc, &rect, brush); let _ = DeleteObject(brush.into()); }
                    let width = (rect.right - rect.left - 2).max(0);
                    let height = (rect.bottom - rect.top - 2).max(0);
                    if width > 0 && height > 0 {
                        let _ = SetStretchBltMode(dc, HALFTONE);
                        let _ = SetBrushOrgEx(dc, 0, 0, None);
                        let _ = StretchBlt(dc, 1, 1, width, height, Some(state.surface.dc), 0, 0, state.width, state.height, SRCCOPY);
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let _ = ReleaseCapture();
                let _ = SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => { let _ = DestroyWindow(hwnd); return LRESULT(0); }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => { let _ = DestroyWindow(hwnd); return LRESULT(0); }
            WM_RBUTTONUP => { menu(hwnd, &state); return LRESULT(0); }
            WM_MOUSEWHEEL => {
                let delta = (wp.0 >> 16) as u16 as i16 as i32;
                let total = state.wheel.get() + delta;
                let steps = total / 120;
                state.wheel.set(total % 120);
                if steps != 0 {
                    let minimum = (32.0 / f64::from(state.width.min(state.height))).clamp(0.2, 1.0);
                    let scale = (state.scale.get() * 1.1_f64.powi(steps)).clamp(minimum, 5.0);
                    resize(hwnd, &state, scale);
                }
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

pub fn show(owner: HWND, pixels: Vec<u8>, width: i32, height: i32, position: POINT) -> Result<(), String> {
    if width <= 0 || height <= 0 || (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)) != Some(pixels.len()) {
        return Err("贴图尺寸或像素数据无效".into());
    }
    if width > (i32::MAX - 2) / 5 || height > (i32::MAX - 2) / 5 {
        return Err("贴图尺寸过大".into());
    }
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| format!("无法获取程序模块：{e}"))?;
        CLASS.get_or_init(|| {
            let class = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(window_proc), hInstance: instance.into(), lpszClassName: CLASS_NAME, hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
            if RegisterClassW(&class) == 0 { Err(format!("无法注册贴图窗口：{}", windows::core::Error::from_thread())) } else { Ok(()) }
        }).clone()?;
        let surface = Surface::new(&pixels, width, height)?;
        let state = Rc::new(State { owner, pixels, width, height, surface, scale: Cell::new(1.0), wheel: Cell::new(0) });
        let w = width + 2;
        let h = height + 2;
        let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, CLASS_NAME, w!("贴图"), WS_POPUP,
            position.x - 1, position.y - 1, w, h, Some(owner), None, Some(instance.into()), Some((&state as *const Rc<State>).cast()))
            .map_err(|e| format!("无法创建贴图窗口：{e}"))?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        Ok(())
    }
}
