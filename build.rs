fn main() {
    println!("cargo:rerun-if-changed=assets/opennvd.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    embed_windows_resources();
}

fn embed_windows_resources() {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico_path = manifest_dir.join("assets").join("opennvd.ico");

    if !ico_path.exists() {
        println!("cargo:warning=assets/opennvd.ico not found; skipping Windows icon embedding");
        return;
    }

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".to_owned());
    let mut parts = version
        .split('.')
        .map(|p| p.split('-').next().unwrap_or("0").parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(1);
    let patch = parts.next().unwrap_or(0);

    // Escape backslashes for Windows RC syntax.
    let ico_rc_path = ico_path.to_string_lossy().replace('\\', "\\\\");
    let rc_content = format!(
        r#"1 ICON "{ico_rc_path}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "OpenNVD - Native Intelbras NVD Client"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "opennvd"
      VALUE "OriginalFilename", "opennvd.exe"
      VALUE "ProductName", "OpenNVD"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    );

    let rc_path = out_dir.join("opennvd.rc");
    let res_path = out_dir.join("opennvd.res");
    if let Err(err) = fs::write(&rc_path, rc_content) {
        println!("cargo:warning=failed to write Windows .rc file: {err}");
        return;
    }

    let status = Command::new("rc.exe")
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status();

    match status {
        Ok(exit) if exit.success() => {
            println!("cargo:rustc-link-arg-bin=opennvd={}", res_path.display());
        }
        Ok(exit) => {
            println!("cargo:warning=rc.exe exited with {exit}; Windows icon was not embedded");
        }
        Err(err) => {
            println!(
                "cargo:warning=rc.exe not found in PATH ({err}); Windows icon was not embedded"
            );
        }
    }
}
