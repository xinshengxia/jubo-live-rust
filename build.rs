use std::{env, path::PathBuf, process::Command};

#[allow(dead_code)]
#[path = "src/brand.rs"]
mod brand;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=assets/live-hub.ico");
    println!("cargo:rerun-if-changed=assets/live-hub.rc");
    println!("cargo:rerun-if-env-changed=RC");

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    let source = out.join("live-hub-resource.rc");
    let template =
        std::fs::read_to_string("assets/live-hub.rc").expect("read the Windows resource template");
    let stamp = format!(
        "{},{},{},0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    );
    let version = env!("CARGO_PKG_VERSION");
    println!("cargo:rerun-if-changed=src/brand.rs");
    let product = brand::PRODUCT;
    let title = brand::TITLE;
    std::fs::write(
        &source,
        format!(
            r#"#pragma code_page(65001)
{template}
1 VERSIONINFO
 FILEVERSION {stamp}
 PRODUCTVERSION {stamp}
 FILEOS 0x00040004
 FILETYPE 0x00000001
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "FileDescription", "{title}\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "OriginalFilename", "live-hub-rust.exe\0"
            VALUE "ProductName", "{product}\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
        ),
    )
    .expect("write Windows version metadata");
    let compiler_override = env::var_os("RC");
    let (mut compiler, resource) = if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        let resource = out.join("live-hub-icon.o");
        let format = if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86") {
            "pe-i386"
        } else {
            "pe-x86-64"
        };
        let mut compiler = Command::new(compiler_override.unwrap_or_else(|| "windres".into()));
        compiler
            .args([
                "--codepage=65001",
                "--target",
                format,
                "--output-format",
                "coff",
                "--include-dir",
                "assets",
            ])
            .arg(&source)
            .arg(&resource);
        (compiler, resource)
    } else {
        let resource = out.join("live-hub-icon.res");
        let mut compiler = Command::new(compiler_override.unwrap_or_else(|| "rc.exe".into()));
        compiler
            .args(["/nologo", "/I", "assets", "/fo"])
            .arg(&resource)
            .arg(&source);
        (compiler, resource)
    };

    let name = compiler.get_program().to_string_lossy().into_owned();
    let status = compiler
        .status()
        .unwrap_or_else(|error| panic!("Cannot run Windows resource compiler {name}: {error}"));
    assert!(
        status.success(),
        "{name} failed to compile the application icon ({status})"
    );

    println!(
        "cargo:rustc-link-arg-bin=live-hub-rust={}",
        resource.display()
    );
}
