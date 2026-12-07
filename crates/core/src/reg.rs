//! Minimal read-only registry access, plus export / delete through reg.exe
//! (which also gives us a standard .reg backup format).

use crate::win::wide;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_DWORD, REG_EXPAND_SZ, REG_SZ,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hive {
    LocalMachine,
    CurrentUser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum View {
    Bit64,
    Bit32,
}

/// A registry key in a specific hive and 32/64-bit view.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RegPath {
    pub hive: Hive,
    pub view: View,
    pub path: String,
}

impl RegPath {
    pub fn new(hive: Hive, view: View, path: impl Into<String>) -> Self {
        RegPath { hive, view, path: path.into() }
    }

    fn hkey(&self) -> HKEY {
        match self.hive {
            Hive::LocalMachine => HKEY_LOCAL_MACHINE,
            Hive::CurrentUser => HKEY_CURRENT_USER,
        }
    }

    /// `HKLM\SOFTWARE\Foo` form understood by reg.exe.
    pub fn reg_exe_name(&self) -> String {
        let h = match self.hive {
            Hive::LocalMachine => "HKLM",
            Hive::CurrentUser => "HKCU",
        };
        format!("{h}\\{}", self.path)
    }

    /// For display: shows the 32-bit view explicitly.
    pub fn display(&self) -> String {
        match (self.hive, self.view) {
            (Hive::LocalMachine, View::Bit32) => format!("{} (32-bit)", self.reg_exe_name()),
            _ => self.reg_exe_name(),
        }
    }

    pub fn child(&self, name: &str) -> RegPath {
        RegPath { hive: self.hive, view: self.view, path: format!("{}\\{name}", self.path) }
    }

    pub fn open(&self) -> Option<Key> {
        let mut h: HKEY = std::ptr::null_mut();
        let view = match self.view {
            View::Bit64 => KEY_WOW64_64KEY,
            View::Bit32 => KEY_WOW64_32KEY,
        };
        let p = wide(&self.path);
        let r = unsafe { RegOpenKeyExW(self.hkey(), p.as_ptr(), 0, KEY_READ | view, &mut h) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    pub fn exists(&self) -> bool {
        self.open().is_some()
    }

    fn view_flag(&self) -> &'static str {
        match self.view {
            View::Bit64 => "/reg:64",
            View::Bit32 => "/reg:32",
        }
    }

    /// Save this key (with subkeys) to a .reg file.
    pub fn export(&self, file: &Path) -> bool {
        Command::new("reg.exe")
            .args(["export", &self.reg_exe_name()])
            .arg(file)
            .args(["/y", self.view_flag()])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// Delete this key and everything below it.
    pub fn delete(&self) -> Result<(), String> {
        let out = Command::new("reg.exe")
            .args(["delete", &self.reg_exe_name(), "/f", self.view_flag()])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }
}

/// An open key, closed on drop.
pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    pub fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut buf = [0u16; 512];
        for i in 0.. {
            let mut len = buf.len() as u32;
            let r = unsafe {
                RegEnumKeyExW(
                    self.0,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        out
    }

    fn raw(&self, name: &str) -> Option<(u32, Vec<u8>)> {
        let n = wide(name);
        let mut ty = 0u32;
        let mut len = 0u32;
        let r = unsafe {
            RegQueryValueExW(self.0, n.as_ptr(), std::ptr::null(), &mut ty, std::ptr::null_mut(), &mut len)
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let mut data = vec![0u8; len as usize + 2];
        let r = unsafe {
            RegQueryValueExW(self.0, n.as_ptr(), std::ptr::null(), &mut ty, data.as_mut_ptr(), &mut len)
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        data.truncate(len as usize);
        Some((ty, data))
    }

    pub fn string(&self, name: &str) -> Option<String> {
        let (ty, data) = self.raw(name)?;
        if ty != REG_SZ && ty != REG_EXPAND_SZ {
            return None;
        }
        let units: Vec<u16> = data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        let s = String::from_utf16_lossy(&units[..end]).trim().to_string();
        let s = if ty == REG_EXPAND_SZ { expand_env(&s) } else { s };
        (!s.is_empty()).then_some(s)
    }

    pub fn dword(&self, name: &str) -> Option<u32> {
        let (ty, data) = self.raw(name)?;
        (ty == REG_DWORD && data.len() >= 4).then(|| u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
    }
}

/// Expand `%VAR%` references.
pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let var = &after[..end];
                match std::env::var(var) {
                    Ok(v) if !var.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(var);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_known_key() {
        let k = RegPath::new(Hive::LocalMachine, View::Bit64, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            .open()
            .unwrap();
        assert!(k.string("ProductName").is_some());
        assert!(!RegPath::new(Hive::CurrentUser, View::Bit64, r"Software\NoSuchKey\TDC").exists());
    }

    #[test]
    fn expands_env() {
        let windir = std::env::var("SystemRoot").unwrap();
        assert_eq!(expand_env(r"%SystemRoot%\x"), format!(r"{windir}\x"));
        assert_eq!(expand_env("%NO_SUCH_VAR_TDC%"), "%NO_SUCH_VAR_TDC%");
        assert_eq!(expand_env("50%"), "50%");
    }

    #[test]
    fn export_and_delete_roundtrip() {
        let key = RegPath::new(Hive::CurrentUser, View::Bit64, r"Software\TurboDiskCleanerTest");
        let st = Command::new("reg.exe")
            .args(["add", &key.child("Sub").reg_exe_name(), "/v", "x", "/d", "1", "/f"])
            .output()
            .unwrap();
        assert!(st.status.success());
        assert!(key.exists());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("backup.reg");
        assert!(key.export(&file));
        assert!(std::fs::metadata(&file).unwrap().len() > 0);
        key.delete().unwrap();
        assert!(!key.exists());
    }
}
