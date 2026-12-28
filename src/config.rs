use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub hotkey: String,
    pub save_dir: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "F1".to_owned(),
            save_dir: "screenshots".to_owned(),
        }
    }
}

/// Loads config.toml beside the executable, creating the default file if absent.
pub fn load() -> Result<(Config, PathBuf), String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法确定程序路径: {e}"))?;
    let dir = exe.parent().ok_or_else(|| format!("程序路径没有父目录: {}", exe.display()))?;
    let path = dir.join("config.toml");

    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let default = toml::to_string_pretty(&Config::default())
                .map_err(|e| format!("无法生成默认配置: {e}"))?;
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(default.as_bytes())
                        .map_err(|e| format!("无法写入配置文件 {}: {e}", path.display()))?;
                    default
                }
                // Another process may have created the file after our initial read.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => fs::read_to_string(&path)
                    .map_err(|e| format!("无法读取配置文件 {}: {e}", path.display()))?,
                Err(e) => return Err(format!("无法创建配置文件 {}: {e}", path.display())),
            }
        }
        Err(e) => return Err(format!("无法读取配置文件 {}: {e}", path.display())),
    };
    let config: Config = toml::from_str(&text)
        .map_err(|e| format!("配置文件 {} 解析失败: {e}", path.display()))?;
    parse_hotkey(&config.hotkey)
        .map_err(|e| format!("配置文件 {} 的 hotkey 无效: {e}", path.display()))?;
    Ok((config, path))
}

/// Parses a hotkey into the modifier flags and virtual-key code for RegisterHotKey.
pub fn parse_hotkey(hotkey: &str) -> Result<(u32, u32), String> {
    let mut modifiers = 0;
    let mut key = None;
    for part in hotkey.split('+') {
        let part = part.trim();
        if part.is_empty() {
            return Err("热键包含空的按键名称".to_owned());
        }
        let upper = part.to_ascii_uppercase();
        let modifier = match upper.as_str() {
            "CTRL" | "CONTROL" => Some(0x0002),
            "ALT" => Some(0x0001),
            "SHIFT" => Some(0x0004),
            "WIN" | "WINDOWS" => Some(0x0008),
            _ => None,
        };
        if let Some(flag) = modifier {
            if modifiers & flag != 0 {
                return Err(format!("修饰键重复: {part}"));
            }
            modifiers |= flag;
            continue;
        }
        if key.is_some() {
            return Err("热键只能包含一个主键".to_owned());
        }
        let bytes = upper.as_bytes();
        let vk = if bytes.len() == 1 && bytes[0].is_ascii_alphanumeric() {
            u32::from(bytes[0])
        } else if let Some(number) = upper.strip_prefix('F') {
            match number.parse::<u32>() {
                Ok(n @ 1..=24) if number == n.to_string() => 0x70 + n - 1,
                _ => return Err(format!("不支持的按键: {part}")),
            }
        } else {
            match upper.as_str() {
                "SPACE" => 0x20,
                "ENTER" | "RETURN" => 0x0D,
                "TAB" => 0x09,
                "ESC" | "ESCAPE" => 0x1B,
                "BACKSPACE" => 0x08,
                "DELETE" | "DEL" => 0x2E,
                "INSERT" | "INS" => 0x2D,
                "HOME" => 0x24,
                "END" => 0x23,
                "PAGEUP" | "PGUP" => 0x21,
                "PAGEDOWN" | "PGDN" => 0x22,
                "LEFT" => 0x25,
                "UP" => 0x26,
                "RIGHT" => 0x27,
                "DOWN" => 0x28,
                "PRINTSCREEN" | "PRTSC" => 0x2C,
                "PAUSE" => 0x13,
                "NUMPAD0" => 0x60,
                "NUMPAD1" => 0x61,
                "NUMPAD2" => 0x62,
                "NUMPAD3" => 0x63,
                "NUMPAD4" => 0x64,
                "NUMPAD5" => 0x65,
                "NUMPAD6" => 0x66,
                "NUMPAD7" => 0x67,
                "NUMPAD8" => 0x68,
                "NUMPAD9" => 0x69,
                _ => return Err(format!("不支持的按键: {part}")),
            }
        };
        key = Some(vk);
    }
    key.map(|vk| (modifiers, vk))
        .ok_or_else(|| "热键缺少主键".to_owned())
}
