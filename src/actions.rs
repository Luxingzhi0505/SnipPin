use std::{thread, time::Duration};

use windows::{
    core::{Error, w},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData},
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
        },
    },
};

// CF_DIB is the standard clipboard format number defined by Win32.
const CF_DIB: u32 = 8;

struct GlobalMemory(Option<HGLOBAL>);

impl GlobalMemory {
    fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
            .map_err(|e| format!("分配剪贴板内存失败: {e}"))?;
        let memory = Self(Some(handle));
        let destination = unsafe { GlobalLock(handle) };
        if destination.is_null() {
            return Err(format!("锁定剪贴板内存失败: {}", Error::from_thread()));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination.cast::<u8>(), bytes.len());
            // GlobalUnlock returns zero on successful final unlock as well.
            let _ = GlobalUnlock(handle);
        }
        Ok(memory)
    }

    fn transfer(&mut self, format: u32) -> Result<(), String> {
        let handle = self.0.unwrap();
        unsafe { SetClipboardData(format, Some(HANDLE(handle.0))) }
            .map_err(|e| format!("写入剪贴板格式 {format} 失败: {e}"))?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for GlobalMemory {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            unsafe { let _ = GlobalFree(Some(handle)); }
        }
    }
}

struct Clipboard;

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe { let _ = CloseClipboard(); }
    }
}

pub fn copy(owner: HWND, pixels: &[u8], width: i32, height: i32) -> Result<(), String> {
    if width <= 0 || height <= 0 {
        return Err("图像尺寸无效".into());
    }
    let (w, h) = (width as usize, height as usize);
    let pixel_count = w.checked_mul(h).ok_or("图像尺寸过大")?;
    if pixel_count.checked_mul(4) != Some(pixels.len()) {
        return Err("图像像素数据长度无效".into());
    }
    let stride = w.checked_mul(3).and_then(|n| n.checked_add(3)).map(|n| n & !3)
        .ok_or("图像尺寸过大")?;
    let image_size = stride.checked_mul(h).ok_or("图像尺寸过大")?;
    let image_size_u32 = u32::try_from(image_size).map_err(|_| "图像尺寸过大")?;
    let dib_size = 40usize.checked_add(image_size).ok_or("图像尺寸过大")?;
    let mut dib = vec![0u8; dib_size];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&width.to_le_bytes());
    dib[8..12].copy_from_slice(&height.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&24u16.to_le_bytes());
    dib[20..24].copy_from_slice(&image_size_u32.to_le_bytes());
    let rgb_len = pixel_count.checked_mul(3).ok_or("图像尺寸过大")?;
    let mut rgb = Vec::with_capacity(rgb_len);
    for (y, row) in pixels.chunks_exact(w * 4).enumerate() {
        let dest = &mut dib[40 + (h - 1 - y) * stride..][..w * 3];
        for (pixel, out) in row.as_chunks::<4>().0.iter().zip(dest.as_chunks_mut::<3>().0.iter_mut()) {
            out.copy_from_slice(&pixel[..3]);
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| format!("创建 PNG 失败: {e}"))?;
        writer.write_image_data(&rgb).map_err(|e| format!("编码 PNG 失败: {e}"))?;
        writer.finish().map_err(|e| format!("完成 PNG 编码失败: {e}"))?;
    }
    let format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if format == 0 {
        return Err(format!("注册 PNG 剪贴板格式失败: {}", Error::from_thread()));
    }
    let mut dib_memory = GlobalMemory::from_bytes(&dib)?;
    let mut png_memory = GlobalMemory::from_bytes(&png)?;
    let mut last_error = None;
    for attempt in 0..3 {
        match unsafe { OpenClipboard(Some(owner)) } {
            Ok(()) => {
                let clipboard = Clipboard;
                unsafe { EmptyClipboard() }.map_err(|e| format!("清空剪贴板失败: {e}"))?;
                dib_memory.transfer(CF_DIB)?;
                png_memory.transfer(format)?;
                std::mem::forget(clipboard);
                return unsafe { CloseClipboard() }.map_err(|e| format!("关闭剪贴板失败: {e}"));
            }
            Err(e) => last_error = Some(e),
        }
        if attempt < 2 {
            thread::sleep(Duration::from_millis(20));
        }
    }
    Err(format!("打开剪贴板失败: {}", last_error.unwrap()))
}
