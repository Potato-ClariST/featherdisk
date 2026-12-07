//! Lists local drives with capacity and file system.

use crate::win::{from_wide, wide};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

#[derive(Clone, Debug)]
pub struct DriveInfo {
    pub letter: char,
    pub label: String,
    pub fs: String,
    pub total: u64,
    pub free: u64,
    /// USB stick / card reader.
    pub removable: bool,
}

impl DriveInfo {
    pub fn root(&self) -> String {
        format!("{}:\\", self.letter)
    }
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
    pub fn is_ntfs(&self) -> bool {
        self.fs.eq_ignore_ascii_case("NTFS")
    }
}

pub fn list() -> Vec<DriveInfo> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| info((b'A' + i) as char))
        .collect()
}

pub fn info(letter: char) -> Option<DriveInfo> {
    let root = wide(format!("{letter}:\\"));
    let ty = unsafe { GetDriveTypeW(root.as_ptr()) };
    if ty != DRIVE_FIXED && ty != DRIVE_REMOVABLE {
        return None;
    }
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free) } == 0 {
        return None;
    }
    let mut label = [0u16; 261];
    let mut fs = [0u16; 261];
    unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        );
    }
    Some(DriveInfo { letter, label: from_wide(&label), fs: from_wide(&fs), total, free, removable: ty == DRIVE_REMOVABLE })
}
