#[cfg(windows)]
#[path = "../src/brand.rs"]
mod brand;

#[cfg(windows)]
fn main() {
    use std::{env, fs, process::Command};

    const VERSION_RESOURCE: &str = r#"
1 VERSIONINFO
FILEVERSION 2,0,0,0
PRODUCTVERSION 2,0,0,0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "ThisCord\0"
            VALUE "FileDescription", "ThisCord v2.0.0 prerelease test build\0"
            VALUE "FileVersion", "2.0.0\0"
            VALUE "InternalName", "ThisCord\0"
            VALUE "OriginalFilename", "ThisCord.exe\0"
            VALUE "ProductName", "ThisCord\0"
            VALUE "ProductVersion", "2.0.0\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#;

    let kits_root = env::var_os("ProgramFiles(x86)")
        .map(std::path::PathBuf::from)
        .map(|path| path.join("Windows Kits").join("10").join("bin"))
        .expect("ProgramFiles(x86) is required to locate the Windows SDK resource compiler");
    let resource_compiler = fs::read_dir(&kits_root)
        .expect("read Windows SDK bin directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("x64").join("rc.exe"))
        .filter(|candidate| candidate.is_file())
        .max()
        .expect("Windows SDK resource compiler rc.exe is required");
    let out_dir = std::path::PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let resource_source = out_dir.join("thiscord-version.rc");
    let resource_output = out_dir.join("thiscord-version.res");
    let icon_path = out_dir.join("thiscord.ico");
    fs::write(&icon_path, windows_icon()).expect("write Windows app icon");
    let icon_reference = icon_path.to_string_lossy().replace('\\', "/");
    fs::write(
        &resource_source,
        format!("101 ICON \"{icon_reference}\"\n{VERSION_RESOURCE}"),
    )
    .expect("write Windows app resources");
    let status = Command::new(resource_compiler)
        .arg("/nologo")
        .arg(format!("/fo{}", resource_output.display()))
        .arg(&resource_source)
        .status()
        .expect("run Windows resource compiler");
    assert!(status.success(), "Windows resource compiler failed");
    println!("cargo:rustc-link-arg={}", resource_output.display());
}

#[cfg(windows)]
fn windows_icon() -> Vec<u8> {
    let sizes = [16u32, 32, 48, 64];
    let mut ico = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut images = Vec::new();
    let header_size = 6 + 16 * sizes.len() as u32;
    for size in sizes {
        let bitmap_offset = images.len() as u32 + header_size;
        let mask_bytes = size.div_ceil(32) * 4 * size;
        let color_bytes = size * size * 4;
        ico.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        ico.extend((40 + color_bytes + mask_bytes).to_le_bytes());
        ico.extend(bitmap_offset.to_le_bytes());
        images.extend(40u32.to_le_bytes());
        images.extend(size.to_le_bytes());
        images.extend((size * 2).to_le_bytes());
        images.extend([1, 0, 32, 0]);
        images.extend([0; 24]);
        let pixels = brand::icon_pixels(size);
        let stride = size as usize * 4;
        for row in pixels.chunks_exact(stride).rev() {
            for rgba in row.as_chunks::<4>().0 {
                images.extend([rgba[2], rgba[1], rgba[0], rgba[3]]);
            }
        }
        images.resize(images.len() + mask_bytes as usize, 0);
    }
    ico.extend(images);
    ico
}

#[cfg(not(windows))]
fn main() {}
