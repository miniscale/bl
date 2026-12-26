//! 启动标记只记录本次运行，不保存账号、房间、请求或账本副本。
//! 主程序取得 InstanceGuard 并回滚未完成的导入后才调用 begin。账本仍由
//! LotteryApp::restore_ledger 恢复；这里不判断提交结果，也不触发重试。
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{ErrorKind, Read, Seek, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};

const MARKER: &str = "run-state.json";
const MAX_BYTES: u64 = 256;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    started_at: u64,
    version: String,
}

#[derive(Default)]
pub(super) struct Recovery {
    // 不在 Drop 中清理：启动失败、panic 和进程终止都应留下未正常退出的证据。
    file: Option<File>,
    warning: Option<String>,
}

impl Recovery {
    pub(super) fn begin(preview: bool) -> Self {
        if preview || cfg!(test) {
            return Self::default();
        }
        Self::begin_in(&crate::store::dir())
    }

    fn begin_in(dir: &Path) -> Self {
        // 文件可能被占用、损坏或不属于本程序。保留原件，不回显路径、内容或解析错误。
        Self::open(&dir.join(MARKER)).unwrap_or_else(|_| Self {
            file: None,
            warning: Some(format!("无法确认上次退出状态，请检查数据目录中的 {MARKER}")),
        })
    }

    fn open(path: &Path) -> Result<Self> {
        // 只有独占新建成功才视为没有旧标记。旧文件先原样打开，检查前不可截断。
        let mut options = File::options();
        options
            .read(true)
            .write(true)
            .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let (mut file, existing) = match options.create_new(true).open(path) {
            Ok(file) => (file, false),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                (options.create_new(false).open(path)?, true)
            }
            Err(e) => return Err(e.into()),
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // 安全条件：file 始终持有独占句柄，info 是可写的同类型结构体。
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        ensure!(
            ok != 0
                && info.dwFileAttributes
                    & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)
                    == 0
                && info.nNumberOfLinks == 1,
            "运行标记不是独立普通文件"
        );
        let warning = if existing {
            Some(previous_run(&file)?)
        } else {
            None
        };
        let bytes = serde_json::to_vec(&Run {
            started_at: crate::model::now(),
            version: crate::app_info::VERSION.into(),
        })?;
        file.rewind()?;
        file.write_all(&bytes)?;
        file.set_len(bytes.len() as u64)?;
        file.sync_all()?;
        Ok(Self {
            file: Some(file),
            warning,
        })
    }

    /// 含无法可靠判定的情形。仅取消这一次自动监控，不更改用户保存的偏好。
    pub(super) fn interrupted(&self) -> bool {
        self.warning.is_some()
    }

    pub(super) fn status(&self) -> String {
        match &self.warning {
            Some(message) => message.clone(),
            None if self.file.is_some() => "未发现上次运行中断".into(),
            None => "未启用异常退出检测".into(),
        }
    }

    /// 仅在事件循环及后台收尾成功后调用。按句柄删除，不关闭后再按路径删除别人的标记。
    pub(super) fn finish(&mut self) -> Result<()> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // 安全条件：句柄以 DELETE 权限打开；结构体及其大小与 FileDispositionInfo 匹配。
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                std::ptr::from_ref(&disposition).cast(),
                std::mem::size_of_val(&disposition) as u32,
            )
        };
        ensure!(ok != 0, "运行标记清理失败，下次启动时请核对参与记录");
        Ok(())
    }
}

fn previous_run(file: &File) -> Result<String> {
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "运行标记过大");
    let Run {
        started_at,
        version,
    } = serde_json::from_slice(&bytes)?;
    ensure!(
        (1..=jiff::Timestamp::MAX.as_second() as u64).contains(&started_at),
        "运行标记时间无效"
    );
    // 不把未知版本字段当作可信的展示文本。只接受项目的三段数字版本。
    ensure!(
        version.split('.').count() == 3
            && version.split('.').all(|part| {
                (1..=10).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
            }),
        "运行标记版本无效"
    );
    let time = crate::model::local_timestamp(Some(started_at));
    Ok(if time.is_empty() {
        format!("上次运行未正常退出（v{version}）")
    } else {
        format!("上次运行未正常退出（v{version}，{time} 启动）")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webdav::tests::Sandbox;
    use std::fs;

    #[test]
    fn preview_tests_and_default_are_inert() -> Result<()> {
        for mut state in [
            Recovery::default(),
            Recovery::begin(true),
            Recovery::begin(false),
        ] {
            assert!(!state.interrupted());
            assert!(state.file.is_none());
            state.finish()?;
        }
        Ok(())
    }

    #[test]
    fn only_explicit_success_clears_the_marker() -> Result<()> {
        let dir = Sandbox::new();
        let path = dir.0.join(MARKER);
        let first = Recovery::begin_in(&dir.0);
        assert!(!first.interrupted());
        drop(first);
        let saved: Run = serde_json::from_slice(&fs::read(&path)?)?;
        assert!(saved.started_at > 0);
        assert_eq!(saved.version, crate::app_info::VERSION);
        let mut restart = Recovery::begin_in(&dir.0);
        assert!(restart.interrupted());
        assert!(restart.status().contains(&saved.version));
        restart.finish()?;
        assert!(!path.try_exists()?);
        let mut clean = Recovery::begin_in(&dir.0);
        assert!(!clean.interrupted());
        restart.finish()?;
        clean.finish()?;
        assert!(!path.try_exists()?);
        Ok(())
    }

    #[test]
    fn concurrent_open_does_not_acknowledge_the_owner() -> Result<()> {
        let dir = Sandbox::new();
        let owner = Recovery::begin_in(&dir.0);
        assert!(!owner.interrupted());
        let mut other = Recovery::begin_in(&dir.0);
        assert!(other.interrupted());
        assert!(other.status().contains("无法确认"));
        other.finish()?;
        drop(owner);
        assert!(dir.0.join(MARKER).try_exists()?);
        Ok(())
    }

    #[test]
    fn unknown_or_linked_files_are_preserved_without_echoing_content() -> Result<()> {
        let dir = Sandbox::new();
        let path = dir.0.join(MARKER);
        for original in [
            Vec::new(),
            vec![b'x'; MAX_BYTES as usize + 1],
            br#"{"started_at":18446744073709551615,"version":"1.0.0"}"#.to_vec(),
            br#"{"started_at":1,"version":"private"}"#.to_vec(),
            br#"{"started_at":1,"version":"1.0.0","extra":"private"}"#.to_vec(),
        ] {
            fs::write(&path, &original)?;
            let mut state = Recovery::begin_in(&dir.0);
            assert!(state.interrupted());
            assert!(!state.status().contains("private"));
            state.finish()?;
            assert_eq!(fs::read(&path)?, original);
        }
        let original = br#"{"started_at":1,"version":"1.0.0"}"#;
        fs::write(&path, original)?;
        fs::hard_link(&path, dir.0.join("other.json"))?;
        let mut state = Recovery::begin_in(&dir.0);
        assert!(state.status().contains("无法确认"));
        state.finish()?;
        assert_eq!(fs::read(path)?, original);
        Ok(())
    }
}
