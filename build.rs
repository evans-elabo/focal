//! On Windows, give the programs Focal's icon and version details, which
//! File Explorer, Task Manager, the Start menu and "Installed apps" show,
//! and a manifest that says they run on Windows 10 and 11.
//! Nothing to do on macOS: the app bundle carries them (scripts/build-app.sh).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/focal.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        #[cfg(windows)]
        windows_resources();
    }
}

#[cfg(windows)]
fn windows_resources() {
    use std::path::PathBuf;
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    // Four numbers: major, minor, patch, 0 (a pre-release suffix is dropped).
    let mut parts: Vec<u16> = version.split(['.', '-', '+']).take(3).map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(4, 0);
    let numbers = parts.iter().map(u16::to_string).collect::<Vec<_>>().join(",");
    let icon = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets").join("focal.ico");
    let icon = icon.display().to_string().replace('\\', "\\\\");
    // Without this manifest Windows tells the programs, and WinSparkle in
    // them, that they run on Windows 8 (6.2), so WinSparkle turned down
    // every update that asked for Windows 11.
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let manifest = out.join("focal.manifest");
    std::fs::write(&manifest, MANIFEST).unwrap();
    let manifest = manifest.display().to_string().replace('\\', "\\\\");
    // No #include: the constants are written out (VS_FF_*, VOS_NT_WINDOWS32,
    // VFT_APP), so no SDK include path is needed.
    let resource = |name: &str, description: &str, file: &str| {
        format!(
            r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEFLAGSMASK 0x3f
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Focal\0"
      VALUE "FileDescription", "{description}\0"
      VALUE "FileVersion", "{version}\0"
      VALUE "InternalName", "{name}\0"
      VALUE "LegalCopyright", "MIT License\0"
      VALUE "OriginalFilename", "{file}\0"
      VALUE "ProductName", "Focal\0"
      VALUE "ProductVersion", "{version}\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
1 24 "{manifest}"
"#
        )
    };
    let compile = |rc: String, file: &str, bins: &[&str]| {
        let path = out.join(file);
        std::fs::write(&path, rc).unwrap();
        embed_resource::compile_for(&path, bins, embed_resource::NONE).manifest_optional().unwrap();
    };
    compile(resource("focal", "Focal", "focal.exe"), "focal.rc", &["focal", "focal-cli"]);
    // The helper that locks the PC if Focal is ended during a guest lock
    // (ADR-038): Task Manager shows this description, so the two can be
    // told apart.
    compile(resource("focal-guard", "Focal Guest Lock guard", "focal-guard.exe"), "focal-guard.rc", &["focal-guard"]);
}

/// The application manifest (resource type 24, id 1): Windows 10 and 11,
/// which share one id.
#[cfg(windows)]
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;
