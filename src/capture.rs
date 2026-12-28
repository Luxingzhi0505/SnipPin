use std::ptr::null_mut;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC,
    GdiFlush, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

/// A captured primary-screen image, selected into a memory DC for drawing.
pub struct Screenshot {
    pub width: i32,
    pub height: i32,
    pub dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *const u8,
}

impl Screenshot {
    pub fn crop(&self, rect: windows::Win32::Foundation::RECT) -> Result<Vec<u8>, String> {
        if rect.left < 0 || rect.top < 0 || rect.right > self.width || rect.bottom > self.height
            || rect.left >= rect.right || rect.top >= rect.bottom
        {
            return Err("截图选区无效".into());
        }
        let stride = (self.width as usize).checked_mul(4).ok_or("截图尺寸过大")?;
        let row_bytes = ((rect.right - rect.left) as usize).checked_mul(4).ok_or("截图尺寸过大")?;
        let height = (rect.bottom - rect.top) as usize;
        let len = row_bytes.checked_mul(height).ok_or("截图尺寸过大")?;
        let total = stride.checked_mul(self.height as usize).ok_or("截图尺寸过大")?;
        if total > isize::MAX as usize || len > isize::MAX as usize {
            return Err("截图尺寸过大".into());
        }
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(len).map_err(|_| "无法分配截图内存")?;
        unsafe {
            // Complete any pending GDI operations before reading the DIB.
            let _ = GdiFlush();
            let source = std::slice::from_raw_parts(self.pixels, total);
            for y in rect.top as usize..rect.bottom as usize {
                let start = y * stride + rect.left as usize * 4;
                pixels.extend_from_slice(&source[start..start + row_bytes]);
            }
        }
        Ok(pixels)
    }
}

impl Drop for Screenshot {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct ScreenDc(HDC);

impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe { let _ = ReleaseDC(None, self.0); }
    }
}

pub fn capture() -> Result<Screenshot, String> {
    unsafe {
        let width = GetSystemMetrics(SM_CXSCREEN);
        let height = GetSystemMetrics(SM_CYSCREEN);
        if width <= 0 || height <= 0 {
            return Err("Failed to determine primary screen dimensions".into());
        }

        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("Failed to acquire screen DC".into());
        }
        let screen = ScreenDc(screen);
        let dc = CreateCompatibleDC(Some(screen.0));
        if dc.is_invalid() {
            return Err("Failed to create capture DC".into());
        }

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let bitmap = match CreateDIBSection(Some(screen.0), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) => bitmap,
            Err(error) => {
                let _ = DeleteDC(dc);
                return Err(format!("Failed to create capture bitmap: {error}"));
            }
        };
        if bits.is_null() {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            return Err("Failed to access capture bitmap pixels".into());
        }
        let previous = SelectObject(dc, bitmap.into());
        if previous.is_invalid() || previous.0 as isize == -1 {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            return Err("Failed to select capture bitmap".into());
        }
        let screenshot = Screenshot { width, height, dc, bitmap, previous, pixels: bits.cast() };
        BitBlt(dc, 0, 0, width, height, Some(screen.0), 0, 0, SRCCOPY | CAPTUREBLT)
            .map_err(|error| format!("Failed to capture primary screen: {error}"))?;
        Ok(screenshot)
    }
}
