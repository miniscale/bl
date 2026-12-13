//! 编译 Windows 图标资源；发布清单由构建脚本在链接完成后写入。
fn main() {
    // Cargo 缓存构建脚本结果，资源变更时需要明确触发重跑。
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.ico");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        let rc = out.join("app-icon.rc");
        let resource = out.join("app-icon.res");
        std::fs::copy(root.join("app.ico"), out.join("app.ico")).expect("copy application icon");
        std::fs::write(
            &rc,
            r#"#pragma code_page(65001)
1 ICON "app.ico"
1 VERSIONINFO
 FILEVERSION 0,1,0,0
 PRODUCTVERSION 0,1,0,0
 FILEOS 0x40004L
 FILETYPE 0x1L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "B站直播抽奖助手\0"
      VALUE "ProductName", "B站直播抽奖助手\0"
      VALUE "FileVersion", "0.1.0.0\0"
      VALUE "ProductVersion", "0.1.0.0\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END"#,
        )
        .expect("write application resources");
        let result = std::process::Command::new("rc.exe")
            .current_dir(&out)
            .arg("/nologo")
            .arg("/fo")
            .arg(&resource)
            .arg(&rc)
            .status()
            .expect("run Windows SDK resource compiler rc.exe");
        assert!(
            result.success(),
            "application icon resource compilation failed"
        );
        println!("cargo:rustc-link-arg={}", resource.display());
        // GPUI 已提供编号为 1 的清单资源，再传入链接器清单会造成资源重复。
        // build.cmd 在发布链接完成后替换该资源；调试构建和测试沿用 GPUI 的 asInvoker 清单。
    }
}
