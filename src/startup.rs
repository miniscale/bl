//! 当前 Windows 用户的登录启动项。
use anyhow::{Context, Result};
use std::{fmt, path::Path};
use windows_registry::CURRENT_USER;
use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "B站直播抽奖助手";
const RUN_PATH: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// 保留注册表错误的数值代码用于幂等判断，原始 Windows 错误仍作为 source 上抛。
#[derive(Debug)]
struct RegistryError {
    code: i32,
    source: anyhow::Error,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.source, f)
    }
}

impl std::error::Error for RegistryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

// 将实际注册表访问与决策逻辑分离，测试可注入返回码，不受 Windows 错误文案语言影响。
trait RunRegistry {
    fn set(&self, value: &str) -> std::result::Result<(), RegistryError>;
    fn remove(&self) -> std::result::Result<(), RegistryError>;
}

// 只操作当前用户的指定 Run 值，不需要编辑系统级启动项；键句柄由注册表包装对象释放。
struct WindowsRun;

impl RunRegistry for WindowsRun {
    fn set(&self, value: &str) -> std::result::Result<(), RegistryError> {
        let result = (|| -> windows_registry::Result<()> {
            let key = CURRENT_USER.create(RUN_KEY)?;
            key.set_string(VALUE_NAME, value)
        })();
        result.map_err(|error| RegistryError {
            code: error.code().0,
            source: error.into(),
        })
    }

    fn remove(&self) -> std::result::Result<(), RegistryError> {
        let result = remove_value(RUN_KEY);
        result.map_err(|error| RegistryError {
            code: error.code().0,
            source: error.into(),
        })
    }
}

// 普通 open 仅有读取权限，删除值必须申请写权限；不调用 create，缺失键交由幂等判断处理。
fn remove_value(path: &str) -> windows_registry::Result<()> {
    let key = CURRENT_USER.options().write().open(path)?;
    key.remove_value(VALUE_NAME)
}

// 同时接受原始 Win32 错误码和 HRESULT 包装的文件不存在码，不通过错误文字猜测。
fn is_missing(error: &RegistryError) -> bool {
    let code = error.code as u32;
    code == ERROR_FILE_NOT_FOUND || code == (0x8007_0000 | ERROR_FILE_NOT_FOUND)
}

/// 引号是注册表值的一部分，登录时 Windows 需要把含空格的路径作为一个程序名解析。
fn run_value(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

// 仅关闭启动项时把“不存在”视为幂等成功；开启失败或其他错误均保留原因与目标路径。
fn finish(enabled: bool, result: std::result::Result<(), RegistryError>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if !enabled && is_missing(&error) => Ok(()),
        Err(error) => {
            let action = if enabled { "写入" } else { "删除" };
            Err(anyhow::Error::new(error)).with_context(|| {
                format!("{action} Windows 开机启动项失败（{RUN_PATH}\\{VALUE_NAME}）")
            })
        }
    }
}

// 开启前必须取得可执行文件路径；关闭只删除值，不依赖程序路径是否还能取得。
fn update(registry: &impl RunRegistry, enabled: bool, exe: Option<&Path>) -> Result<()> {
    if enabled {
        let exe = exe.context("获取软件路径失败")?;
        finish(true, registry.set(&run_value(exe)))
    } else {
        finish(false, registry.remove())
    }
}

/// 将当前可执行文件写入或移除当前用户的 Run 注册表项。
pub fn apply(enabled: bool) -> Result<()> {
    let exe = if enabled {
        Some(std::env::current_exe().context("获取软件路径失败")?)
    } else {
        None
    };
    update(&WindowsRun, enabled, exe.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const MISSING: u32 = 0x8007_0002;
    const DENIED: u32 = 0x8007_0005;

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Set(String),
        Remove,
    }

    // 仅模拟注册表返回结果，测试不会读取或改写真实 Run 启动项。
    #[derive(Default)]
    struct FakeRegistry {
        calls: RefCell<Vec<Call>>,
        set_error: RefCell<Option<RegistryError>>,
        remove_error: RefCell<Option<RegistryError>>,
    }

    impl RunRegistry for FakeRegistry {
        fn set(&self, value: &str) -> std::result::Result<(), RegistryError> {
            self.calls.borrow_mut().push(Call::Set(value.to_owned()));
            match self.set_error.borrow_mut().take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        fn remove(&self) -> std::result::Result<(), RegistryError> {
            self.calls.borrow_mut().push(Call::Remove);
            match self.remove_error.borrow_mut().take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }
    }

    fn failure(code: u32, message: &str) -> RegistryError {
        RegistryError {
            code: code as i32,
            source: anyhow::anyhow!("{message}"),
        }
    }

    #[test]
    fn enable_writes_quoted_executable_to_run_value() {
        let registry = FakeRegistry::default();
        let exe = Path::new(r"C:\Program Files\抽奖 助手\app.exe");
        update(&registry, true, Some(exe)).unwrap();
        assert_eq!(
            *registry.calls.borrow(),
            [Call::Set(
                r#""C:\Program Files\抽奖 助手\app.exe""#.into()
            )]
        );
    }

    #[test]
    fn enable_without_executable_path_does_not_touch_registry() {
        let registry = FakeRegistry::default();
        let error = update(&registry, true, None).unwrap_err();
        assert_eq!(error.to_string(), "获取软件路径失败");
        assert!(registry.calls.borrow().is_empty());
    }

    #[test]
    fn enable_failure_is_never_treated_as_missing() {
        for code in [MISSING, DENIED] {
            let registry = FakeRegistry::default();
            *registry.set_error.borrow_mut() = Some(failure(code, "Zugriff verweigert."));
            let error = update(&registry, true, Some(Path::new(r"C:\app.exe"))).unwrap_err();
            let text = format!("{error:#}");
            assert!(text.contains("写入 Windows 开机启动项失败"));
            assert!(text.contains("Zugriff verweigert."));
            let source = error
                .chain()
                .find_map(|cause| cause.downcast_ref::<RegistryError>())
                .unwrap();
            assert_eq!(source.code, code as i32);
            assert_eq!(*registry.calls.borrow(), [Call::Set(r#""C:\app.exe""#.into())]);
        }
    }

    #[test]
    fn disable_calls_remove_once() {
        let registry = FakeRegistry::default();
        update(&registry, false, Some(Path::new(r"C:\ignored.exe"))).unwrap();
        assert_eq!(*registry.calls.borrow(), [Call::Remove]);
    }

    #[test]
    fn disable_treats_missing_key_or_value_as_success_in_any_locale() {
        for (code, message) in [
            (MISSING, "系统找不到指定的注册表项或值。"),
            (MISSING, "Das System kann die angegebene Datei nicht finden."),
            (MISSING, "拒绝访问。"),
            (ERROR_FILE_NOT_FOUND, "The system cannot find the file specified."),
        ] {
            let registry = FakeRegistry::default();
            *registry.remove_error.borrow_mut() = Some(failure(code, message));
            update(&registry, false, None).expect("不存在的键或值应按幂等成功处理");
            assert_eq!(*registry.calls.borrow(), [Call::Remove]);
        }
    }

    #[test]
    fn disable_surfaces_other_failures_regardless_of_message_locale() {
        for (message, expected) in [
            ("拒绝访问。", "删除 Windows 开机启动项失败"),
            ("Zugriff verweigert.", "删除 Windows 开机启动项失败"),
            ("系统找不到指定的注册表项或值。", "删除 Windows 开机启动项失败"),
        ] {
            let registry = FakeRegistry::default();
            *registry.remove_error.borrow_mut() = Some(failure(DENIED, message));
            let error = update(&registry, false, None).unwrap_err();
            let text = format!("{error:#}");
            assert!(text.contains(expected));
            assert!(text.contains(message));
            let source = error
                .chain()
                .find_map(|cause| cause.downcast_ref::<RegistryError>())
                .unwrap();
            assert_eq!(source.code, DENIED as i32);
            assert_eq!(*registry.calls.borrow(), [Call::Remove]);
        }
    }

    #[test]
    fn real_backend_removes_only_selected_value_and_never_creates_missing_key() -> Result<()> {
        // 真实后端仅访问独立测试键，不调用 apply，也不读取或修改用户的 Run 键。
        struct TestKey(String);
        impl Drop for TestKey {
            fn drop(&mut self) { let _ = CURRENT_USER.remove_tree(&self.0); }
        }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let path = format!(r"Software\BiliLotteryRust-StartupTests-{}-{stamp}", std::process::id());
        let key = match CURRENT_USER.options().read().write().create().open(&path) {
            Ok(key) => key,
            Err(error) if error.code().0 as u32 == DENIED => {
                // 受限测试会话可能禁止创建隔离注册表键；此时不触碰真实 Run 键，明确记录跳过。
                eprintln!("跳过真实注册表后端测试：当前测试进程无权创建隔离测试键（0x80070005）");
                return Ok(());
            }
            Err(error) => return Err(error).context("创建隔离测试键失败"),
        };
        let cleanup = TestKey(path.clone());
        key.set_string(VALUE_NAME, r#""C:\测试目录\app.exe""#)?;
        key.set_string("keep", "untouched")?;
        drop(key);
        // 原来的只读打开确实没有删除权限，确保此测试能捕获权限回归。
        let read_only = CURRENT_USER.open(&path)?;
        assert!(read_only.remove_value(VALUE_NAME).is_err());
        drop(read_only);
        remove_value(&path).context("写权限打开并删除测试值失败")?;
        let key = CURRENT_USER.open(&path)?;
        assert_eq!(key.get_string("keep")?, "untouched");
        assert!(key.get_string(VALUE_NAME).is_err());
        drop(key);
        for missing in [path.clone(), format!(r"{path}\missing")] {
            let error = remove_value(&missing).unwrap_err();
            let error = RegistryError { code: error.code().0, source: error.into() };
            assert!(is_missing(&error));
            finish(false, Err(error))?;
        }
        assert!(CURRENT_USER.open(format!(r"{path}\missing")).is_err());
        drop(cleanup);
        assert!(CURRENT_USER.open(path).is_err());
        Ok(())
    }
}
