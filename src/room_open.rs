//! B 站页面的统一外部打开入口。
//!
//! 记录、勋章墙、应用内通知和 Windows 通知只传入房间号或 UID，由这里按当前配置选择
//! 默认浏览器或播放器。播放器不可用时不改变系统文件关联，而是回退到默认浏览器。
use crate::model::Config;
use anyhow::{ensure, Result};
use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

/// 直播间打开方式的唯一来源：配置值、设置页标签与分派都从该枚举派生。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomOpenMode {
    Browser,
    PiliNara,
    Custom,
}

impl RoomOpenMode {
    pub const ALL: [Self; 3] = [Self::Browser, Self::PiliNara, Self::Custom];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::PiliNara => "pilinara",
            Self::Custom => "custom",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Browser => "系统默认浏览器",
            Self::PiliNara => "PiliNara",
            Self::Custom => "自定义程序",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == value)
    }
}

/// 配置值与设置页中文标签的唯一来源；settings 与 model 均从这里派生。
pub const ROOM_OPEN_OPTIONS: &[(&str, &str)] = &[
    (RoomOpenMode::Browser.as_str(), RoomOpenMode::Browser.label()),
    (RoomOpenMode::PiliNara.as_str(), RoomOpenMode::PiliNara.label()),
    (RoomOpenMode::Custom.as_str(), RoomOpenMode::Custom.label()),
];

// 当前设置的轻量快照；通知点击时由界面按当前配置构造，不持有外部程序句柄。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomOpener {
    mode: String,
    program: String,
}

impl Default for RoomOpener {
    fn default() -> Self {
        Self { mode: RoomOpenMode::Browser.as_str().into(), program: String::new() }
    }
}

// 记录启动请求交给了浏览器还是指定程序，不代表直播间已经加载完成。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenLocation {
    Browser,
    Program(PathBuf),
}

/// 外部打开的对象类型，仅影响提示文案，不影响打开方式和回退逻辑。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenKind {
    Room,
    Space,
}

impl OpenKind {
    const fn noun(self) -> &'static str {
        match self {
            Self::Room => "直播间",
            Self::Space => "个人空间",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenOutcome {
    pub location: OpenLocation,
    pub kind: OpenKind,
    /// 播放器失败的原因；存在时表示回退请求已由系统默认浏览器的启动入口接受。
    pub fallback_reason: Option<String>,
}

impl OpenOutcome {
    pub fn message(&self) -> String {
        let noun = self.kind.noun();
        match (&self.location, &self.fallback_reason) {
            (OpenLocation::Browser, Some(reason)) => {
                format!("播放器未能打开{noun}，已用系统默认浏览器打开（{reason}）")
            }
            (OpenLocation::Browser, None) => format!("已请求系统默认浏览器打开{noun}"),
            (OpenLocation::Program(path), _) => {
                let name = path.file_name().and_then(OsStr::to_str).unwrap_or("自定义程序");
                if name.eq_ignore_ascii_case("pilinara.exe") {
                    format!("已请求 PiliNara 打开{noun}")
                } else {
                    format!("已请求 {name} 打开{noun}")
                }
            }
        }
    }
}

/// 个人空间与直播间共用同一套校验，UID 为零时不构造外部链接。
pub fn space_url(uid: u64) -> Result<String> {
    ensure!(uid > 0, "无效 UID");
    Ok(format!("https://space.bilibili.com/{uid}"))
}

/// 自定义路径只允许完整的 Windows 可执行文件路径，避免把脚本或 URL 当作程序启动。
pub fn validate_program_path(text: &str) -> Result<()> {
    let path = Path::new(text);
    ensure!(path.is_absolute(), "播放器程序路径必须是完整路径，例如 D:\\PiliNara\\pilinara.exe");
    ensure!(
        path.extension().and_then(OsStr::to_str).is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
        "播放器程序路径必须指向 .exe 可执行文件"
    );
    Ok(())
}

// 只检查当前用户目录和管理员保护的系统安装目录，不扫描各磁盘根目录；便携版必须显式选择路径。
fn install_candidates(
    local: Option<&Path>,
    program_files: Option<&Path>,
    program_files_x86: Option<&Path>,
    roaming: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = local {
        candidates.push(root.join("Programs").join("PiliNara").join("pilinara.exe"));
        candidates.push(root.join("PiliNara").join("pilinara.exe"));
    }
    for root in [program_files, program_files_x86, roaming].into_iter().flatten() {
        candidates.push(root.join("PiliNara").join("pilinara.exe"));
    }
    candidates
}

fn detect_pilinara() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let program_files_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
    install_candidates(local.as_deref(), program_files.as_deref(), program_files_x86.as_deref(), roaming.as_deref())
        .into_iter()
        .find(|path| path.is_file())
}

impl RoomOpener {
    // 只复制设置，不在构造阶段探测安装目录或启动外部程序。
    pub fn from_config(config: &Config) -> Self {
        Self { mode: config.room_open_mode.clone(), program: config.room_open_program.clone() }
    }

    // 真实打开入口使用 ShellExecuteW，所有模式共用房间号校验和播放器失败回退。
    pub fn open(&self, room: u64) -> Result<OpenOutcome> {
        let url = crate::notification::room_url(room)?;
        self.open_url(&url, OpenKind::Room)
    }

    // 勋章墙的个人空间入口与直播间走同一分派，失败时同样回退到默认浏览器。
    pub fn open_space(&self, uid: u64) -> Result<OpenOutcome> {
        let url = space_url(uid)?;
        self.open_url(&url, OpenKind::Space)
    }

    fn open_url(&self, url: &str, kind: OpenKind) -> Result<OpenOutcome> {
        open_url_with(self, url, kind, launch_program, launch_browser, detect_pilinara)
    }
}

// 注入探测与启动函数以便离线测试；显式路径校验失败直接返回，探测或启动失败才尝试浏览器。
fn open_url_with<P, B, D>(
    opener: &RoomOpener,
    url: &str,
    kind: OpenKind,
    launch_program: P,
    launch_browser: B,
    detect: D,
) -> Result<OpenOutcome>
where
    P: FnOnce(&Path, &str) -> Result<()>,
    B: FnOnce(&str) -> Result<()>,
    D: FnOnce() -> Option<PathBuf>,
{
    ensure!(!url.contains('\0'), "打开目标包含无效字符");
    let configured = opener.program.trim().trim_matches('"');
    let mode = RoomOpenMode::parse(&opener.mode)
        .ok_or_else(|| anyhow::anyhow!("直播间打开方式无效：{}", opener.mode))?;
    let program = match mode {
        RoomOpenMode::Browser => {
            launch_browser(url)?;
            return Ok(OpenOutcome { location: OpenLocation::Browser, kind, fallback_reason: None });
        }
        RoomOpenMode::PiliNara if configured.is_empty() => match detect() {
            Some(path) => Ok(path),
            None => Err(anyhow::anyhow!("未自动找到 PiliNara，请在设置中选择程序路径")),
        },
        RoomOpenMode::PiliNara | RoomOpenMode::Custom => {
            validate_program_path(configured)?;
            Ok(PathBuf::from(configured))
        }
    };
    let error = match program {
        Ok(path) => match launch_program(&path, url) {
            Ok(()) => {
                return Ok(OpenOutcome { location: OpenLocation::Program(path), kind, fallback_reason: None });
            }
            Err(error) => error,
        },
        Err(error) => error,
    };
    let reason = format!("{error:#}");
    match launch_browser(url) {
        Ok(()) => Ok(OpenOutcome {
            location: OpenLocation::Browser,
            kind,
            fallback_reason: Some(reason),
        }),
        Err(browser) => Err(browser.context(format!(
            "所选播放器启动失败（{reason}），回退到系统默认浏览器也失败"
        ))),
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

// ShellExecuteW 同步消费 UTF-16 参数；返回值仅作大于 32 的成功判定，不作为进程句柄关闭。
fn launch_program(program: &Path, url: &str) -> Result<()> {
    validate_program_path(&program.to_string_lossy())?;
    ensure!(program.is_file(), "找不到播放器程序：{}", program.display());
    let file = wide(program.as_os_str());
    let verb = wide(OsStr::new("open"));
    let arguments = wide(OsStr::new(&format!("\"{url}\"")));
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            arguments.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    ensure!(
        result as isize > 32,
        "无法启动 {}（错误码 {}）",
        program.display(),
        result as isize
    );
    Ok(())
}

// 通过系统的 open 关联请求打开 URL；成功只表示 Shell 接受请求，不证明页面加载完成。
fn launch_browser(url: &str) -> Result<()> {
    ensure!(!url.contains('\0'), "打开目标包含无效字符");
    let target = wide(OsStr::new(url));
    let verb = wide(OsStr::new("open"));
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    ensure!(result as isize > 32, "系统打开失败（错误码 {}）", result as isize);
    Ok(())
}

#[cfg(test)]
mod tests {
    // 启动、探测均以闭包替身核对调用和回退，不实际打开播放器或浏览器。
    use super::*;
    use std::cell::RefCell;

    fn executable() -> PathBuf {
        std::env::current_exe().unwrap()
    }

    #[test]
    fn room_open_defaults_and_validation_preserve_browser_compatibility() {
        let mut config = Config::default();
        assert_eq!(config.room_open_mode, "browser");
        assert!(config.room_open_program.is_empty());
        let mut old: Config = serde_json::from_str(r#"{"rooms":[123],"poll_seconds":60}"#).unwrap();
        old.validate().unwrap();
        assert_eq!(RoomOpener::from_config(&old), RoomOpener::default());
        config.room_open_mode = "custom".into();
        assert!(config.validate().is_err());
        config.room_open_mode = "pilinara".into();
        config.validate().unwrap();
        config.room_open_program = "relative\\pilinara.exe".into();
        assert!(config.validate().is_err());
        config.room_open_program = executable().to_string_lossy().into_owned();
        config.validate().unwrap();
        config.room_open_mode = "unknown".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn browser_mode_does_not_use_program_or_detection() {
        let seen = RefCell::new(Vec::new());
        let opener = RoomOpener::default();
        let outcome = open_url_with(
            &opener,
            "https://live.bilibili.com/123",
            OpenKind::Room,
            |_, _| panic!("must not start a program"),
            |url| {
                seen.borrow_mut().push(url.to_owned());
                Ok(())
            },
            || panic!("must not detect a program"),
        )
        .unwrap();
        assert_eq!(outcome.location, OpenLocation::Browser);
        assert!(outcome.fallback_reason.is_none());
        assert_eq!(seen.into_inner(), vec!["https://live.bilibili.com/123"]);
    }

    #[test]
    fn custom_program_receives_only_the_room_url() {
        let program = executable();
        let opener = RoomOpener { mode: "custom".into(), program: program.to_string_lossy().into_owned() };
        let seen = RefCell::new(None);
        let outcome = open_url_with(
            &opener,
            "https://live.bilibili.com/456",
            OpenKind::Room,
            |path, url| {
                seen.replace(Some((path.to_owned(), url.to_owned())));
                Ok(())
            },
            |_| panic!("browser must not be used on success"),
            || panic!("explicit path must not be replaced by detection"),
        )
        .unwrap();
        assert_eq!(outcome.location, OpenLocation::Program(program.clone()));
        assert!(outcome.fallback_reason.is_none());
        assert_eq!(seen.into_inner(), Some((program, "https://live.bilibili.com/456".into())));
    }

    #[test]
    fn space_link_uses_the_same_mode_and_reports_space() {
        assert_eq!(space_url(12345).unwrap(), "https://space.bilibili.com/12345");
        assert!(space_url(0).is_err());

        let program = executable();
        let opener = RoomOpener { mode: "custom".into(), program: program.to_string_lossy().into_owned() };
        let seen = RefCell::new(None);
        let outcome = open_url_with(
            &opener,
            &space_url(12345).unwrap(),
            OpenKind::Space,
            |path, url| {
                seen.replace(Some((path.to_owned(), url.to_owned())));
                Ok(())
            },
            |_| panic!("browser must not be used on success"),
            || panic!("explicit path must not be replaced by detection"),
        )
        .unwrap();
        assert_eq!(outcome.kind, OpenKind::Space);
        assert!(outcome.message().contains("打开个人空间"));
        assert_eq!(seen.into_inner(), Some((program, "https://space.bilibili.com/12345".into())));
    }

    #[test]
    fn space_link_failure_falls_back_to_browser_with_space_wording() {
        let opener = RoomOpener { mode: "pilinara".into(), program: String::new() };
        let urls = RefCell::new(Vec::new());
        let outcome = open_url_with(
            &opener,
            &space_url(42).unwrap(),
            OpenKind::Space,
            |_, _| Err(anyhow::anyhow!("播放器失败")),
            |url| {
                urls.borrow_mut().push(url.to_owned());
                Ok(())
            },
            || None,
        )
        .unwrap();
        assert_eq!(outcome.location, OpenLocation::Browser);
        assert!(outcome.message().contains("个人空间") && outcome.message().contains("默认浏览器"));
        assert_eq!(urls.into_inner(), vec!["https://space.bilibili.com/42"]);
    }

    #[test]
    fn pilinara_auto_detection_launches_without_setting_a_path() {
        let program = executable();
        let opener = RoomOpener { mode: "pilinara".into(), program: String::new() };
        let outcome = open_url_with(
            &opener,
            "https://live.bilibili.com/99",
            OpenKind::Room,
            |path, url| {
                assert_eq!(path, program);
                assert_eq!(url, "https://live.bilibili.com/99");
                Ok(())
            },
            |_| panic!("browser must not be used after successful detection"),
            || Some(program.clone()),
        )
        .unwrap();
        assert_eq!(outcome.location, OpenLocation::Program(program));
        assert!(outcome.message().contains("打开直播间") && outcome.fallback_reason.is_none());
    }

    #[test]
    fn failed_or_missing_program_falls_back_to_browser_with_reason() {
        for missing in [false, true] {
            let opener = if missing {
                RoomOpener { mode: "pilinara".into(), program: String::new() }
            } else {
                RoomOpener { mode: "pilinara".into(), program: executable().to_string_lossy().into_owned() }
            };
            let urls = RefCell::new(Vec::new());
            let outcome = open_url_with(
                &opener,
                "https://live.bilibili.com/777",
                OpenKind::Room,
                |_, _| Err(anyhow::anyhow!("测试启动失败")),
                |url| {
                    urls.borrow_mut().push(url.to_owned());
                    Ok(())
                },
                || None,
            )
            .unwrap();
            assert_eq!(outcome.location, OpenLocation::Browser);
            assert!(outcome.fallback_reason.as_deref().unwrap().contains(if missing { "未自动找到" } else { "测试启动失败" }));
            assert!(outcome.message().contains("默认浏览器"));
            assert_eq!(urls.into_inner(), vec!["https://live.bilibili.com/777"]);
        }
    }

    #[test]
    fn invalid_room_or_double_launch_failure_is_reported() {
        let opener = RoomOpener { mode: "pilinara".into(), program: String::new() };
        assert!(RoomOpener::default().open(0).is_err());
        assert!(RoomOpener::default().open_space(0).is_err());
        let result = open_url_with(
            &opener,
            "https://live.bilibili.com/777",
            OpenKind::Room,
            |_, _| Err(anyhow::anyhow!("播放器失败")),
            |_| Err(anyhow::anyhow!("浏览器失败")),
            || None,
        );
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("所选播放器启动失败") && error.contains("浏览器失败"));
    }

    #[test]
    fn auto_detection_only_considers_install_directories() {
        let local = Path::new(r"C:\Users\tester\AppData\Local");
        let roaming = Path::new(r"C:\Users\tester\AppData\Roaming");
        let programs = Path::new(r"C:\Program Files");
        let programs_x86 = Path::new(r"C:\Program Files (x86)");
        let candidates = install_candidates(Some(local), Some(programs), Some(programs_x86), Some(roaming));
        // 精确候选集同时锁定探测顺序，并防止重新加入任何盘符根目录候选。
        assert_eq!(candidates, vec![
            local.join("Programs").join("PiliNara").join("pilinara.exe"),
            local.join("PiliNara").join("pilinara.exe"),
            programs.join("PiliNara").join("pilinara.exe"),
            programs_x86.join("PiliNara").join("pilinara.exe"),
            roaming.join("PiliNara").join("pilinara.exe"),
        ]);
        assert!(install_candidates(None, None, None, None).is_empty());
    }

    #[test]
    fn room_open_mode_metadata_is_single_source_for_settings_and_model() {
        assert_eq!(
            ROOM_OPEN_OPTIONS.iter().map(|&(value, _)| value).collect::<Vec<_>>(),
            vec!["browser", "pilinara", "custom"]
        );
        assert_eq!(
            ROOM_OPEN_OPTIONS.iter().map(|&(_, label)| label).collect::<Vec<_>>(),
            vec!["系统默认浏览器", "PiliNara", "自定义程序"]
        );
        assert_eq!(RoomOpenMode::ALL.len(), ROOM_OPEN_OPTIONS.len());
        for mode in RoomOpenMode::ALL {
            assert_eq!(RoomOpenMode::parse(mode.as_str()), Some(mode));
            assert!(ROOM_OPEN_OPTIONS.contains(&(mode.as_str(), mode.label())));
        }
        assert_eq!(RoomOpenMode::parse("unknown"), None);
        assert_eq!(RoomOpenMode::parse("Browser"), None);

        assert_eq!(crate::settings::ROOM_OPEN_OPTIONS, ROOM_OPEN_OPTIONS);
        let def = crate::settings::SETTINGS.iter().find(|def| def.key == "room_open_mode").unwrap();
        match def.kind {
            crate::settings::SettingKind::Choice { options } => assert_eq!(options, ROOM_OPEN_OPTIONS),
            _ => panic!("room_open_mode 必须是选项"),
        }

        let mut config = Config::default();
        for mode in RoomOpenMode::ALL {
            config.room_open_mode = mode.as_str().into();
            config.room_open_program = if mode == RoomOpenMode::Custom {
                executable().to_string_lossy().into_owned()
            } else {
                String::new()
            };
            config.validate().unwrap();
        }
        config.room_open_mode = "unknown".into();
        assert_eq!(config.validate().unwrap_err().to_string(), "直播间打开方式无效");
    }

    #[test]
    fn unknown_mode_keeps_existing_error_message() {
        let opener = RoomOpener { mode: "unknown".into(), program: String::new() };
        let result = open_url_with(&opener, "https://live.bilibili.com/123", OpenKind::Room, |_, _| panic!("must not launch"), |_| panic!("must not launch"), || panic!("must not detect"));
        assert_eq!(result.unwrap_err().to_string(), "直播间打开方式无效：unknown");
    }
}
