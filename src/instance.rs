//! 在读取配置、账号或账本之前取得独占；内核句柄随正常或异常退出释放。
use anyhow::{Context, Result};
use std::path::Path;
use windows_sys::Win32::{Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE}, System::Threading::CreateMutexW};

pub struct InstanceGuard(HANDLE);
impl InstanceGuard {
    pub fn acquire(directory: &Path) -> Result<Option<Self>> {
        // 先规范化目录，使相对路径、大小写和目录联接指向同一个锁。
        // 此处只建立目录，不读取、归档或修改任何共享数据文件。
        std::fs::create_dir_all(directory).context("创建用户数据目录失败")?;
        let path = std::fs::canonicalize(directory).context("解析用户数据目录失败")?;
        use std::os::windows::ffi::OsStrExt;
        let mut hash = 0xcbf29ce484222325u64;
        for unit in path.as_os_str().to_string_lossy().to_lowercase().encode_utf16() {
            for byte in unit.to_le_bytes() { hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3); }
        }
        // Global 跨 Windows 登录会话。访问失败须停止启动，不能回退为无锁运行。
        let name: Vec<u16> = std::ffi::OsStr::new(&format!("Global\\BiliLotteryRust-{hash:016x}"))
            .encode_wide().chain(Some(0)).collect();
        unsafe {
            // 不请求所有权：对象存活本身即代表已有实例，句柄持有至 main 返回。
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            anyhow::ensure!(!handle.is_null(), "建立进程独占失败：{}", std::io::Error::last_os_error());
            if GetLastError() == ERROR_ALREADY_EXISTS { CloseHandle(handle); return Ok(None); }
            Ok(Some(Self(handle)))
        }
    }
}
impl Drop for InstanceGuard { fn drop(&mut self) { unsafe { CloseHandle(self.0); } } }

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader, Write}, process::{Command, Stdio}};

    #[test]
    #[ignore = "仅由双进程回归以隔离目录启动"]
    fn child() {
        let Some(root) = std::env::var_os("BILI_INSTANCE_TEST_ROOT") else { return; };
        let Some(_guard) = InstanceGuard::acquire(Path::new(&root)).unwrap() else { println!("blocked"); return; };
        let mut ledger = crate::ledger::Ledger::load().unwrap();
        let id = std::env::var("BILI_INSTANCE_TEST_ID").unwrap().parse().unwrap();
        if id == 1 { assert!(ledger.find(1, 2, "red", 1).is_none()); }
        else { assert_eq!(ledger.find(1, 2, "red", 1).unwrap().status, "uncertain"); }
        // 第一次确认后进程被强制中止。下一实例不能将其当成未提交记录。
        let status=if id==1 {"uncertain"}else{"joined"};
        ledger.put(crate::ledger::Record {uid:1,room:2,kind:"red".into(),id,title:"test".into(),status:status.into(),detail:String::new(),end:u64::MAX,updated:0,info:Default::default()}).unwrap();
        if id == 2 {
            let mut won=ledger.find(1,2,"red",1).unwrap().clone();won.status="win".into();ledger.put(won).unwrap();
        }
        println!("ready"); std::io::stdout().flush().unwrap();
        let mut input = String::new(); std::io::stdin().read_line(&mut input).unwrap();
    }

    #[test]
    fn processes_block_before_loading_and_release_after_crash() {
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base=std::env::temp_dir().join(format!("bili-instance-{}-{stamp}",std::process::id()));
        let directory=base.join("BiliLotteryRust");
        let start=|id:&str| {
            let mut child=Command::new(std::env::current_exe().unwrap())
                .args(["--exact","instance::tests::child","--ignored","--nocapture"])
                .env("BILI_INSTANCE_TEST_ROOT",&directory).env("LOCALAPPDATA",&base).env("BILI_INSTANCE_TEST_ID",id)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            let mut output=BufReader::new(child.stdout.take().unwrap());let mut lines=String::new();
            loop { let mut line=String::new();assert!(output.read_line(&mut line).unwrap()>0,"child exited: {lines}");lines.push_str(&line);if line.trim()=="ready"||line.trim()=="blocked"{break;} }
            (child,lines,output)
        };
        let (mut first,output,_first_output)=start("1");assert!(output.contains("ready"));
        let before=crate::ledger::Ledger::open(&directory).unwrap().rows;
        let (mut second,output,_second_output)=start("2");assert!(output.contains("blocked"));assert!(second.wait().unwrap().success());
        assert_eq!(crate::ledger::Ledger::open(&directory).unwrap().rows,before);
        // 不同目录互不阻塞；同一目录即便有相对分量仍被阻止。
        let other=InstanceGuard::acquire(&base.join("other")).unwrap().unwrap();
        assert!(InstanceGuard::acquire(&directory.join(".")).unwrap().is_none());drop(other);
        first.kill().unwrap();first.wait().unwrap();
        let (mut recovered,output,_recovered_output)=start("2");assert!(output.contains("ready"));
        recovered.stdin.take().unwrap().write_all(b"exit\n").unwrap();assert!(recovered.wait().unwrap().success());
        let rows=crate::ledger::Ledger::open(&directory).unwrap().rows;
        assert_eq!(rows.len(),2);assert_eq!(rows[0].status,"win");assert_eq!(rows[1].id,2);
        assert!(InstanceGuard::acquire(&directory).unwrap().is_some());std::fs::remove_dir_all(base).unwrap();
    }
}
