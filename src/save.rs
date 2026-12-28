use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const SAVE_FAILED: u32 = WM_APP + 2;

static ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn take_errors() -> Vec<String> {
    std::mem::take(&mut *ERRORS.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn save(owner: HWND, pixels: Vec<u8>, width: i32, height: i32) -> Result<(), String> {
    let width = u32::try_from(width).map_err(|_| "截图宽度无效".to_owned())?;
    let height = u32::try_from(height).map_err(|_| "截图高度无效".to_owned())?;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|_| width != 0 && height != 0)
        .ok_or_else(|| "截图尺寸无效".to_owned())?;
    if pixels.len() != expected {
        return Err("截图像素数据大小不匹配".to_owned());
    }

    // HWND is an opaque handle; only its value is passed to the worker.
    let owner = owner.0 as isize;
    thread::Builder::new()
        .name("save-screenshot".to_owned())
        .spawn(move || {
            if let Err(error) = save_image(pixels, width, height) {
                ERRORS.lock().unwrap_or_else(|e| e.into_inner()).push(error);
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(owner as *mut core::ffi::c_void)),
                        SAVE_FAILED,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            }
        })
        .map_err(|e| format!("无法启动截图保存线程: {e}"))?;
    Ok(())
}

fn save_image(mut pixels: Vec<u8>, width: u32, height: u32) -> Result<(), String> {
    let (config, config_path) = crate::config::load()?;
    let configured = PathBuf::from(config.save_dir);
    let directory = if configured.is_absolute() {
        configured
    } else {
        config_path.parent().ok_or_else(|| "配置文件路径没有父目录".to_owned())?.join(configured)
    };
    fs::create_dir_all(&directory)
        .map_err(|e| format!("无法创建截图目录 {}: {e}", directory.display()))?;

    let time = unsafe { GetLocalTime() };
    let stem = format!(
        "shot_{:04}{:02}{:02}_{:02}{:02}{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    );
    let mut suffix = 0u64;
    let (path, file) = loop {
        let name = if suffix == 0 {
            format!("{stem}.png")
        } else {
            format!("{stem}_{suffix}.png")
        };
        let path = directory.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                suffix = suffix.checked_add(1).ok_or_else(|| "截图文件名已用尽".to_owned())?;
            }
            Err(e) => return Err(format!("无法创建截图文件 {}: {e}", path.display())),
        }
    };

    // The source alpha is undefined. Pack BGR into RGB in place instead.
    let count = pixels.len() / 4;
    for i in 0..count {
        let src = i * 4;
        let dst = i * 3;
        let (b, g, r) = (pixels[src], pixels[src + 1], pixels[src + 2]);
        pixels[dst] = r;
        pixels[dst + 1] = g;
        pixels[dst + 2] = b;
    }
    pixels.truncate(count * 3);

    let result = (|| -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
        writer.finish()?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&path);
        return Err(format!("无法保存截图 {}: {e}", path.display()));
    }
    Ok(())
}
