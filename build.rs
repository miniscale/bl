//! 为 MSVC 目标编译图标和版本信息。发布清单另由 build.cmd 在链接后写入副本。
fn main() {
    // Cargo 缓存构建脚本结果，资源变更时需要明确触发重跑。
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.ico");
    // 非 MSVC 目标跳过 Windows 资源步骤；MSVC 需要 rc.exe 已在构建环境的 PATH 中。
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        let rc = out.join("app-icon.rc");
        let resource = out.join("app-icon.res");
        // 资源脚本使用相对文件名。将图标复制到编译器的工作目录，避免嵌入项目绝对路径。
        std::fs::copy(root.join("app.ico"), out.join("app.ico")).expect("copy application icon");
        // Windows 数字版本每段为 WORD，修订号固定为 0。文本保留 Cargo 预发布与构建标记。
        let [major, minor, patch] = [env!("CARGO_PKG_VERSION_MAJOR"), env!("CARGO_PKG_VERSION_MINOR"), env!("CARGO_PKG_VERSION_PATCH")]
            .map(|part| part.parse::<u16>().expect("package version component exceeds Windows WORD"));
        let numeric = format!("{major},{minor},{patch},0");
        let version = env!("CARGO_PKG_VERSION");
        // 只在三段数字之后补第四段，保留版本名末尾可能出现的 -预发布名 和 +构建号。
        let suffix = &version[format!("{major}.{minor}.{patch}").len()..];
        let display = format!("{major}.{minor}.{patch}.0{suffix}");
        std::fs::write(
            &rc,
            format!(r#"#pragma code_page(65001)
1 ICON "app.ico"
1 VERSIONINFO
 FILEVERSION {numeric}
 PRODUCTVERSION {numeric}
 FILEOS 0x40004L
 FILETYPE 0x1L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "B站直播抽奖助手\0"
      VALUE "ProductName", "B站直播抽奖助手\0"
      VALUE "FileVersion", "{display}\0"
      VALUE "ProductVersion", "{display}\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END"#),
        )
        .expect("write application resources");
        // 在 OUT_DIR 生成 .res 并交给链接器，资源编译失败立即终止构建，避免发布缺图标产物。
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
