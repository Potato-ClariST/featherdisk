//! Generates the .ico from src/icon.rs and embeds icon, manifest and version
//! info into the exe.

#[path = "src/icon.rs"]
mod icon;

use std::path::Path;

fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes
        .iter()
        .map(|&s| {
            let rgba = icon::render(s);
            let mut b = Vec::new();
            // BITMAPINFOHEADER; height is doubled to include the AND mask.
            b.extend(40u32.to_le_bytes());
            b.extend((s as i32).to_le_bytes());
            b.extend((s as i32 * 2).to_le_bytes());
            b.extend(1u16.to_le_bytes());
            b.extend(32u16.to_le_bytes());
            b.extend([0u8; 24]);
            for y in (0..s).rev() {
                for x in 0..s {
                    let i = ((y * s + x) * 4) as usize;
                    b.extend([rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
                }
            }
            let mask_row = s.div_ceil(32) * 4;
            b.extend(std::iter::repeat_n(0u8, (mask_row * s) as usize));
            b
        })
        .collect();
    let mut out = Vec::new();
    out.extend(0u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend((sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&s, img) in sizes.iter().zip(&images) {
        let dim = if s >= 256 { 0 } else { s as u8 };
        out.extend([dim, dim, 0, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((img.len() as u32).to_le_bytes());
        out.extend(offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        out.extend(img);
    }
    out
}

fn rc_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "\\\\")
}

fn main() {
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=app.manifest");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico_path = out.join("app.ico");
    std::fs::write(&ico_path, ico(&[16, 32, 48, 64])).unwrap();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("app.manifest");
    let version = env!("CARGO_PKG_VERSION");
    let parts: Vec<&str> = version.split('.').collect();
    let comma = format!("{},{},{},0", parts[0], parts[1], parts[2]);
    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "{ico}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {comma}
PRODUCTVERSION {comma}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Turbo Disk Cleaner"
      VALUE "FileDescription", "Turbo Disk Cleaner"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "TurboDiskCleaner"
      VALUE "OriginalFilename", "TurboDiskCleaner.exe"
      VALUE "ProductName", "Turbo Disk Cleaner"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        ico = rc_path(&ico_path),
        manifest = rc_path(&manifest),
    );
    let rc_file = out.join("app.rc");
    std::fs::write(&rc_file, rc).unwrap();
    let _ = embed_resource::compile(&rc_file, embed_resource::NONE);
    println!("cargo:rustc-link-arg=/OPT:REF");
    println!("cargo:rustc-link-arg=/OPT:ICF");
    println!("cargo:rustc-link-arg=/DELAYLOAD:msi.dll");
    println!("cargo:rustc-link-lib=delayimp");
}
