use std::cell::Cell;
use std::sync::OnceLock;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::{self, Screenshot};
use crate::{actions, save};

thread_local! { static ACTIVE: Cell<bool> = const { Cell::new(false) }; }
static CLASS: OnceLock<Result<(), String>> = OnceLock::new();
const CLASS_NAME: windows::core::PCWSTR = w!("SnipPinScreenshotOverlay");
const BUTTON_WIDTH: i32 = 72;
const BUTTON_HEIGHT: i32 = 28;
const GAP: i32 = 3;
const PAD: i32 = 4;
const SHADOW: i32 = 8;
const HIT: i32 = 6;
const WM_MOUSELEAVE: u32 = 0x02a3;

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Surface {
    unsafe fn new(reference: HDC, width: i32, height: i32) -> Result<Self, String> {
        unsafe {
            let dc = CreateCompatibleDC(Some(reference));
            if dc.0.is_null() { return Err("无法创建绘图缓冲区".into()); }
            let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32,
                biCompression: BI_RGB.0, ..Default::default()
            }, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(reference), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => bitmap,
                Err(_) => { let _ = DeleteDC(dc); return Err("无法创建绘图位图".into()); }
            };
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            if old.0.is_null() || old.0 as isize == -1 {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(dc);
                return Err("无法选择绘图位图".into());
            }
            Ok(Self { dc, bitmap, old, bits: bits.cast(), width, height })
        }
    }
}
impl Drop for Surface {
    fn drop(&mut self) { unsafe {
        let _ = SelectObject(self.dc, self.old);
        let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
        let _ = DeleteDC(self.dc);
    } }
}

#[derive(Clone, Copy)]
enum Drag { New, Move, Resize(i32, i32) }
struct State {
    owner: HWND,
    shot: Screenshot,
    dark: Surface,
    buffer: Surface,
    selection: Option<RECT>,
    drag: Option<Drag>,
    start: POINT,
    original: RECT,
    pressed_button: Option<usize>,
    hovered_btn: Option<usize>,
    font: HFONT,
    selection_brush: HBRUSH,
}
impl Drop for State {
    fn drop(&mut self) { unsafe {
        let _ = DeleteObject(HGDIOBJ(self.font.0));
        let _ = DeleteObject(HGDIOBJ(self.selection_brush.0));
    } }
}

fn normalized(a: POINT, b: POINT) -> RECT {
    RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) }
}
fn contains(r: RECT, p: POINT) -> bool { p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom }
fn valid(r: RECT) -> bool { r.right - r.left >= 4 && r.bottom - r.top >= 4 }
fn point(lp: LPARAM, width: i32, height: i32) -> POINT {
    POINT { x: (lp.0 as u16 as i16 as i32).clamp(0, width), y: ((lp.0 >> 16) as u16 as i16 as i32).clamp(0, height) }
}
fn hit(r: RECT, p: POINT) -> Option<Drag> {
    if p.x < r.left - HIT || p.x > r.right + HIT || p.y < r.top - HIT || p.y > r.bottom + HIT { return None; }
    let x = if (p.x - r.left).abs() <= HIT { -1 } else if (p.x - r.right).abs() <= HIT { 1 } else { 0 };
    let y = if (p.y - r.top).abs() <= HIT { -1 } else if (p.y - r.bottom).abs() <= HIT { 1 } else { 0 };
    if x != 0 || y != 0 { Some(Drag::Resize(x, y)) } else if contains(r, p) { Some(Drag::Move) } else { None }
}
fn toolbar(r: RECT, width: i32, height: i32) -> RECT {
    let tw = 3 * BUTTON_WIDTH + 2 * GAP + 2 * PAD;
    let th = BUTTON_HEIGHT + 2 * PAD;
    let max_left = (width - tw - SHADOW).max(0);
    let left = (r.right - tw).clamp(SHADOW.min(max_left), max_left);
    let y = if r.bottom + 8 + th + SHADOW <= height { r.bottom + 8 }
        else if r.top >= th + 8 + SHADOW { r.top - th - 8 }
        else { (r.bottom - th - SHADOW).clamp(0, (height - th - SHADOW).max(0)) };
    RECT { left, top: y, right: left + tw, bottom: y + th }
}
fn buttons(r: RECT, width: i32, height: i32) -> [RECT; 3] {
    let bar = toolbar(r, width, height);
    std::array::from_fn(|i| {
        let x = bar.left + PAD + i as i32 * (BUTTON_WIDTH + GAP);
        RECT { left: x, top: bar.top + PAD, right: x + BUTTON_WIDTH, bottom: bar.top + PAD + BUTTON_HEIGHT }
    })
}

fn coverage(r: RECT, radius: f32, x: f32, y: f32) -> f32 {
    let cx = x.clamp(r.left as f32 + radius, r.right as f32 - radius);
    let cy = y.clamp(r.top as f32 + radius, r.bottom as f32 - radius);
    (radius + 0.5 - ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()).clamp(0.0, 1.0)
}
fn blend(surface: &Surface, x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= surface.width || y >= surface.height || alpha <= 0.0 { return; }
    unsafe {
        let p = surface.bits.add(((y * surface.width + x) * 4) as usize);
        for (i, c) in [rgb[2], rgb[1], rgb[0]].into_iter().enumerate() {
            let v = p.add(i);
            *v = (*v as f32 * (1.0 - alpha) + c as f32 * alpha + 0.5) as u8;
        }
    }
}
fn segment(x: f32, y: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (1.25 - ((x - a.0 - t * dx).powi(2) + (y - a.1 - t * dy).powi(2)).sqrt()).clamp(0.0, 1.0)
}
type Line = ((f32, f32), (f32, f32));
fn draw_toolbar(surface: &Surface, bar: RECT, buttons: [RECT; 3], hover: Option<usize>, pressed: Option<usize>) {
    let inner = RECT { left: bar.left + 1, top: bar.top + 1, right: bar.right - 1, bottom: bar.bottom - 1 };
    let shadow = RECT { top: bar.top + 3, bottom: bar.bottom + 3, ..bar };
    for y in (bar.top - SHADOW).max(0)..(bar.bottom + SHADOW).min(surface.height) {
        for x in (bar.left - SHADOW).max(0)..(bar.right + SHADOW).min(surface.width) {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let sx = fx.clamp(shadow.left as f32 + 8.0, shadow.right as f32 - 8.0);
            let sy = fy.clamp(shadow.top as f32 + 8.0, shadow.bottom as f32 - 8.0);
            let distance = ((fx - sx).powi(2) + (fy - sy).powi(2)).sqrt() - 8.0;
            blend(surface, x, y, [0, 0, 0], (1.0 - distance.max(0.0) / 7.0).clamp(0.0, 1.0) * 35.0 / 255.0);
            blend(surface, x, y, [216, 216, 216], coverage(bar, 8.0, fx, fy));
            blend(surface, x, y, [250, 250, 250], coverage(inner, 7.0, fx, fy));
            if let Some(i) = hover {
                let color = if pressed == Some(i) { 223 } else { 234 };
                blend(surface, x, y, [color; 3], coverage(buttons[i], 5.0, fx, fy));
            }
        }
    }
    let icons: [&[Line]; 3] = [
        &[((3.,2.),(11.,2.)),((3.,2.),(3.,12.)),((3.,12.),(11.,12.)),((11.,12.),(11.,2.)),((5.,1.),(9.,1.)),((5.,1.),(5.,4.)),((5.,4.),(9.,4.)),((9.,4.),(9.,1.))],
        &[((2.,2.),(11.,2.)),((11.,2.),(12.,3.)),((12.,3.),(12.,12.)),((12.,12.),(2.,12.)),((2.,12.),(2.,2.)),((4.,2.),(4.,6.)),((4.,6.),(10.,6.)),((10.,6.),(10.,2.)),((4.,12.),(4.,8.)),((4.,8.),(10.,8.)),((10.,8.),(10.,12.))],
        &[((4.,2.),(10.,2.)),((5.,2.),(5.,6.)),((9.,2.),(9.,6.)),((5.,6.),(3.,9.)),((3.,9.),(11.,9.)),((11.,9.),(9.,6.)),((7.,9.),(7.,13.))],
    ];
    for (i, rect) in buttons.into_iter().enumerate() {
        let (left, top) = (rect.left + 13, rect.top + 7);
        for y in 0..14 { for x in 0..14 {
            let a = icons[i].iter().map(|&(a,b)| segment(x as f32 + 0.5, y as f32 + 0.5, a, b)).fold(0.0, f32::max);
            blend(surface, left + x, top + y, [43, 43, 43], a);
        } }
    }
}
impl State {
    fn button_at(&self, p: POINT) -> Option<usize> {
        self.selection.filter(|r| valid(*r)).and_then(|r| buttons(r, self.shot.width, self.shot.height).iter().position(|b| contains(*b, p)))
    }
    fn update(&mut self, p: POINT) {
        let Some(drag) = self.drag else { return; };
        let r = self.original;
        self.selection = Some(match drag {
            Drag::New => normalized(self.start, p),
            Drag::Move => {
                let dx = (p.x - self.start.x).clamp(-r.left, self.shot.width - r.right);
                let dy = (p.y - self.start.y).clamp(-r.top, self.shot.height - r.bottom);
                RECT { left: r.left + dx, right: r.right + dx, top: r.top + dy, bottom: r.bottom + dy }
            }
            Drag::Resize(x, y) => {
                let (a, b) = (POINT { x: if x == -1 { p.x } else { r.left }, y: if y == -1 { p.y } else { r.top } }, POINT { x: if x == 1 { p.x } else { r.right }, y: if y == 1 { p.y } else { r.bottom } });
                normalized(a, b)
            }
        });
    }
    unsafe fn paint(&self, target: HDC) { unsafe {
        let (w, h) = (self.shot.width, self.shot.height);
        let _ = BitBlt(self.buffer.dc, 0, 0, w, h, Some(self.dark.dc), 0, 0, SRCCOPY);
        if let Some(r) = self.selection {
            let rw = r.right - r.left;
            let rh = r.bottom - r.top;
            if rw > 0 && rh > 0 {
                let _ = BitBlt(self.buffer.dc, r.left, r.top, rw, rh, Some(self.shot.dc), r.left, r.top, SRCCOPY);
                let _ = FrameRect(self.buffer.dc, &r, self.selection_brush);
            }
            if valid(r) && self.drag.is_none() {
                let _ = GdiFlush();
                let rects = buttons(r, w, h);
                draw_toolbar(&self.buffer, toolbar(r, w, h), rects, self.hovered_btn, self.pressed_button);
                let old_font = SelectObject(self.buffer.dc, HGDIOBJ(self.font.0));
                let old_mode = SetBkMode(self.buffer.dc, TRANSPARENT);
                let old_color = SetTextColor(self.buffer.dc, COLORREF(0x001a1a1a));
                for (mut rect, mut text) in rects.into_iter().zip([[0x590d, 0x5236], [0x4fdd, 0x5b58], [0x8d34, 0x56fe]]) {
                    rect.left += 30;
                    rect.right -= 8;
                    let _ = DrawTextW(self.buffer.dc, &mut text, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
                let _ = SetTextColor(self.buffer.dc, old_color);
                let _ = SetBkMode(self.buffer.dc, BACKGROUND_MODE(old_mode as u32));
                let _ = SelectObject(self.buffer.dc, old_font);
            }
        }
        let _ = BitBlt(target, 0, 0, w, h, Some(self.buffer.dc), 0, 0, SRCCOPY);
    } }
}

fn selected_pixels(state: &State) -> Result<(Vec<u8>, RECT), String> {
    let rect = state.selection.filter(|r| valid(*r)).ok_or("截图选区无效")?;
    Ok((state.shot.crop(rect)?, rect))
}

unsafe fn finish(hwnd: HWND, owner: HWND, action: usize, pixels: Result<(Vec<u8>, RECT), String>) {
    unsafe {
        // Destruction can synchronously reenter the window procedure and free State.
        let _ = DestroyWindow(hwnd);
        let result = pixels.and_then(|(pixels, rect)| {
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            match action {
                0 => actions::copy(owner, &pixels, width, height),
                1 => save::save(owner, pixels, width, height),
                2 => crate::pin::show(owner, pixels, width, height, POINT { x: rect.left, y: rect.top }),
                _ => unreachable!(),
            }
        });
        if let Err(error) = result {
            super::notify(owner, &error);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
        if ptr.is_null() { return DefWindowProcW(hwnd, msg, wp, lp); }
        if msg == WM_NCDESTROY {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            ACTIVE.with(|active| active.set(false));
            drop(Box::from_raw(ptr));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let state = &mut *ptr;
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                state.paint(dc);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => { let _ = DestroyWindow(hwnd); return LRESULT(0); }
            WM_RBUTTONDOWN | WM_CLOSE => { let _ = DestroyWindow(hwnd); return LRESULT(0); }
            WM_LBUTTONDOWN => {
                let p = point(lp, state.shot.width, state.shot.height);
                state.pressed_button = state.button_at(p);
                if state.pressed_button.is_none() {
                    state.hovered_btn = None;
                    let drag = state.selection.filter(|r| valid(*r)).and_then(|r| hit(r, p)).unwrap_or(Drag::New);
                    state.original = state.selection.unwrap_or_default();
                    state.start = p;
                    state.drag = Some(drag);
                    if matches!(drag, Drag::New) { state.selection = Some(normalized(p, p)); }
                }
                let _ = SetCapture(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                let mut p = POINT::default();
                if GetCursorPos(&mut p).is_ok() && ScreenToClient(hwnd, &mut p).as_bool() && state.drag.is_none() && state.button_at(p).is_some() {
                    if let Ok(cursor) = LoadCursorW(None, IDC_HAND) { let _ = SetCursor(Some(cursor)); }
                    return LRESULT(1);
                }
            }
            WM_MOUSELEAVE => {
                if state.hovered_btn.take().is_some() && let Some(r) = state.selection.filter(|r| valid(*r)) {
                    let mut bar = toolbar(r, state.shot.width, state.shot.height);
                    bar.left -= SHADOW; bar.right += SHADOW; bar.top -= SHADOW; bar.bottom += SHADOW;
                    let _ = InvalidateRect(Some(hwnd), Some(&bar), false);
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let mut tracking = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tracking);
                if state.drag.is_some() {
                    state.update(point(lp, state.shot.width, state.shot.height));
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else {
                    let p = point(lp, state.shot.width, state.shot.height);
                    let hovered = state.button_at(p);
                    if hovered != state.hovered_btn {
                        state.hovered_btn = hovered;
                        if let Some(r) = state.selection.filter(|r| valid(*r)) {
                            let mut bar = toolbar(r, state.shot.width, state.shot.height);
                            bar.left -= SHADOW; bar.right += SHADOW; bar.top -= SHADOW; bar.bottom += SHADOW;
                            let _ = InvalidateRect(Some(hwnd), Some(&bar), false);
                        }
                    }
                    let cursor = if hovered.is_some() { IDC_HAND } else {
                        match state.selection.filter(|r| valid(*r)).and_then(|r| hit(r, p)) {
                            Some(Drag::Move) => IDC_SIZEALL,
                            Some(Drag::Resize(x, y)) if x != 0 && y != 0 => if x == y { IDC_SIZENWSE } else { IDC_SIZENESW },
                            Some(Drag::Resize(x, _)) if x != 0 => IDC_SIZEWE,
                            Some(Drag::Resize(_, _)) => IDC_SIZENS,
                            _ => IDC_CROSS,
                        }
                    };
                    if let Ok(cursor) = LoadCursorW(None, cursor) { let _ = SetCursor(Some(cursor)); }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let p = point(lp, state.shot.width, state.shot.height);
                state.update(p);
                state.drag = None;
                if state.selection.is_some_and(|r| !valid(r)) { state.selection = None; }
                state.hovered_btn = state.button_at(p);
                let button = state.pressed_button.take().filter(|i| state.button_at(p) == Some(*i));
                let owner = state.owner;
                let pixels = button.map(|_| selected_pixels(state));
                let _ = InvalidateRect(Some(hwnd), None, false);
                if let Some(pixels) = pixels {
                    finish(hwnd, owner, button.unwrap(), pixels);
                } else {
                    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                state.drag = None;
                state.pressed_button = None;
                if state.selection.is_some_and(|r| !valid(r)) { state.selection = None; }
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {
                let p = point(lp, state.shot.width, state.shot.height);
                if state.button_at(p).is_none() && state.selection.is_some_and(|r| valid(r) && contains(r, p)) {
                    let owner = state.owner;
                    let pixels = selected_pixels(state);
                    finish(hwnd, owner, 0, pixels);
                }
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

pub fn show(owner: HWND) -> Result<(), String> {
    if ACTIVE.with(|active| active.replace(true)) { return Ok(()); }
    let result = unsafe { create(owner) };
    if result.is_err() { ACTIVE.with(|active| active.set(false)); }
    result
}

unsafe fn create(owner: HWND) -> Result<(), String> { unsafe {
    let shot = capture::capture()?;
    let instance = GetModuleHandleW(None).map_err(|e| format!("无法获取程序模块：{e}"))?;
    CLASS.get_or_init(|| {
        let class = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(window_proc), hInstance: instance.into(), lpszClassName: CLASS_NAME, hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(), ..Default::default() };
        if RegisterClassW(&class) == 0 { Err(format!("无法注册截图窗口：{}", windows::core::Error::from_thread())) } else { Ok(()) }
    }).clone()?;
    let dark = Surface::new(shot.dc, shot.width, shot.height)?;
    let buffer = Surface::new(shot.dc, shot.width, shot.height)?;
    BitBlt(dark.dc, 0, 0, shot.width, shot.height, Some(shot.dc), 0, 0, SRCCOPY).map_err(|e| format!("无法绘制截图：{e}"))?;
    if !PatBlt(buffer.dc, 0, 0, 1, 1, BLACKNESS).as_bool() {
        return Err("无法绘制截图遮罩".into());
    }
    if !AlphaBlend(dark.dc, 0, 0, shot.width, shot.height, buffer.dc, 0, 0, 1, 1, BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 120, AlphaFormat: 0 }).as_bool() {
        return Err("无法绘制截图遮罩".into());
    }
    let font = CreateFontW(-13, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH.0 as u32, w!("Microsoft YaHei UI"));
    if font.0.is_null() { return Err("无法创建工具栏字体".into()); }
    let selection_brush = CreateSolidBrush(COLORREF(0x00ffb040));
    if selection_brush.0.is_null() {
        let _ = DeleteObject(HGDIOBJ(font.0));
        return Err("无法创建选区画刷".into());
    }
    let state = Box::new(State { owner, shot, dark, buffer, selection: None, drag: None, start: POINT::default(), original: RECT::default(), pressed_button: None, hovered_btn: None, font, selection_brush });
    let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, CLASS_NAME, w!("截图"), WS_POPUP, 0, 0, state.shot.width, state.shot.height, Some(owner), None, Some(instance.into()), None).map_err(|e| format!("无法创建截图窗口：{e}"))?;
    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
    let _ = ShowWindow(hwnd, SW_SHOW);
    Ok(())
} }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_edges_and_hit_regions() {
        for selection in [
            RECT { left: 100, top: 100, right: 400, bottom: 300 },
            RECT { left: 100, top: 650, right: 790, bottom: 720 },
            RECT { left: 0, top: 0, right: 800, bottom: 720 },
        ] {
            let bar = toolbar(selection, 800, 720);
            assert!(bar.left >= SHADOW && bar.right + SHADOW <= 800);
            assert!(bar.top >= 0 && bar.bottom + SHADOW <= 720);
            if selection.bottom == 300 { assert_eq!(bar.top, selection.bottom + 8); }
            if selection.top == 650 { assert_eq!(bar.bottom, selection.top - 8); }
            if selection.top == 0 { assert!(bar.top >= selection.top && bar.bottom <= selection.bottom); }
            for rect in buttons(selection, 800, 720) {
                assert!(rect.left >= bar.left && rect.right <= bar.right);
                assert!(rect.top >= bar.top && rect.bottom <= bar.bottom);
                assert!(contains(rect, POINT { x: rect.left, y: rect.top }));
                assert!(!contains(rect, POINT { x: rect.right, y: rect.bottom }));
            }
        }
    }

    #[test]
    fn round_coverage_and_bgra_top_down() {
        let rect = RECT { left: 1, top: 1, right: 19, bottom: 19 };
        assert_eq!(coverage(rect, 8.0, 10.0, 10.0), 1.0);
        assert_eq!(coverage(rect, 8.0, 1.0, 1.0), 0.0);
        unsafe {
            let screen = GetDC(None);
            let surface = Surface::new(screen, 4, 4).unwrap();
            let _ = ReleaseDC(None, screen);
            std::ptr::write_bytes(surface.bits, 0, 4 * 4 * 4);
            blend(&surface, 1, 0, [255, 80, 20], 1.0);
            assert_eq!(std::slice::from_raw_parts(surface.bits.add(4), 4), &[20, 80, 255, 0]);
            assert_eq!(*surface.bits.add((3 * 4 + 1) * 4), 0);
        }
    }
}
