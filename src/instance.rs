//! 在读取配置、账号或账本之前取得独占；内核句柄随正常或异常退出释放。
use anyhow::{Context, Result};
use std::path::Path;
use windows_sys::Win32::{Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE}, System::Threading::CreateMutexW};

// 独占命名互斥对象的句柄引用；不获取互斥所有权，因此析构只需 CloseHandle。
pub struct InstanceGuard(HANDLE);
impl InstanceGuard {
    /// 成功创建命名对象时返回守卫。已有实例占用目录时返回空值，系统错误则单独上报。
    pub fn acquire(directory: &Path) -> Result<Option<Self>> {
        // 先规范化目录，使相对路径、大小写和目录联接指向同一个锁。
        // 此处只建立目录，不读取、归档或修改任何共享数据文件。
        std::fs::create_dir_all(directory).context("创建用户数据目录失败")?;
        let path = std::fs::canonicalize(directory).context("解析用户数据目录失败")?;
        use std::os::windows::ffi::OsStrExt;
        // 对小写路径的 UTF-16 小端字节计算 FNV-1a，使对象名长度固定且不含路径分隔符。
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
            // 打开已有对象也会得到有效句柄，必须关闭本次引用，免得延长原实例的占用时间。
            if GetLastError() == ERROR_ALREADY_EXISTS { CloseHandle(handle); return Ok(None); }
            Ok(Some(Self(handle)))
        }
    }
}
impl Drop for InstanceGuard { fn drop(&mut self) { unsafe { CloseHandle(self.0); } } }

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader, Write}, process::{Child, Command, ExitStatus, Stdio},
        os::windows::io::AsRawHandle, sync::mpsc, time::Duration};
    use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject};

    const TIMEOUT: Duration = Duration::from_secs(15);
    // 测试进程守卫：失败路径也尝试终止子进程，并以有界等待避免测试清理永久卡住。
    struct TestChild(Child);
    impl TestChild {
        fn handshake(&mut self, timeout: Duration) -> Result<String> {
            let stdout=self.0.stdout.take().context("测试子进程缺少输出管道")?;
            let (tx,rx)=mpsc::channel();
            // 一直读到 EOF，避免测试框架的后续输出写入已关闭的管道。父线程只等握手。
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(std::result::Result::ok) {
                    if matches!(line.trim(),"ready"|"blocked") {let _=tx.send(line);}
                }
            });
            rx.recv_timeout(timeout).context("单实例测试握手失败，等待 ready 或 blocked")
        }
        fn exit(&mut self, phase: &str, timeout: Duration) -> Result<ExitStatus> {
            let result=unsafe {WaitForSingleObject(self.0.as_raw_handle(),timeout.as_millis() as u32)};
            anyhow::ensure!(result==WAIT_OBJECT_0,"单实例测试{phase}时等待退出失败或超时，状态 {result}");
            self.0.try_wait()?.context("子进程已发出退出信号但没有退出码")
        }
    }
    impl Drop for TestChild {
        fn drop(&mut self) {
            if !matches!(self.0.try_wait(),Ok(Some(_))) {
                let _=self.0.kill();
                if let Err(e)=self.exit("清理",Duration::from_secs(3)) {eprintln!("{e:#}");}
            }
        }
    }

    #[test]
    #[ignore = "仅由双进程回归以隔离目录启动"]
    fn child() {
        if let Ok(stage)=std::env::var("BILI_INSTANCE_STALL") {
            if stage=="exit" {println!("ready");std::io::stdout().flush().unwrap();}
            let _=std::io::stdin().read_line(&mut String::new());
            return;
        }
        let Some(root) = std::env::var_os("BILI_INSTANCE_TEST_ROOT") else { return; };
        let Some(_guard) = InstanceGuard::acquire(Path::new(&root)).unwrap() else { println!("blocked"); return; };
        let mut ledger = crate::ledger::Ledger::load().unwrap();
        let id = std::env::var("BILI_INSTANCE_TEST_ID").unwrap().parse().unwrap();
        if id == 1 { assert!(ledger.find(1, 2, "red", 1).is_none()); }
        else { assert_eq!(ledger.find(1, 2, "red", 1).unwrap().status, "uncertain"); }
        // 首个进程只保存「参与待确认」就被终止。接替者必须读到这条记录，以免重复提交。
        let status=if id==1 {"uncertain"}else{"joined"};
        ledger.put(crate::ledger::Record {uid:1,room:2,kind:"red".into(),id,title:"test".into(),status:status.into(),detail:String::new(),end:u64::MAX,updated:0,info:Default::default()}).unwrap();
        if id == 2 {
            let mut won=ledger.find(1,2,"red",1).unwrap().clone();won.status="win".into();ledger.put(won).unwrap();
        }
        // 父进程收到就绪信号后才尝试争用目录。等待标准输入让守卫在此期间一直存活。
        println!("ready"); std::io::stdout().flush().unwrap();
        let mut input = String::new(); std::io::stdin().read_line(&mut input).unwrap();
    }

    #[test]
    fn processes_block_before_loading_and_release_after_crash() {
        // 以独立 LOCALAPPDATA 和测试根目录运行子进程，覆盖争用、强杀恢复与账本保留。
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base=std::env::temp_dir().join(format!("bili-instance-{}-{stamp}",std::process::id()));
        let directory=base.join("BiliLotteryRust");
        let start=|id:&str| {
            let mut child=TestChild(Command::new(std::env::current_exe().unwrap())
                .args(["--exact","instance::tests::child","--ignored","--nocapture"])
                .env("BILI_INSTANCE_TEST_ROOT",&directory).env("LOCALAPPDATA",&base).env("BILI_INSTANCE_TEST_ID",id)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
            let output=child.handshake(TIMEOUT).unwrap();
            (child,output)
        };
        let (mut first,output)=start("1");assert_eq!(output,"ready");
        let before=crate::ledger::Ledger::open(&directory).unwrap().rows;
        let (mut second,output)=start("2");assert_eq!(output,"blocked");assert!(second.exit("争用",TIMEOUT).unwrap().success());
        assert_eq!(crate::ledger::Ledger::open(&directory).unwrap().rows,before);
        // 不同目录互不阻塞；同一目录即便有相对分量仍被阻止。
        let other=InstanceGuard::acquire(&base.join("other")).unwrap().unwrap();
        assert!(InstanceGuard::acquire(&directory.join(".")).unwrap().is_none());drop(other);
        first.0.kill().unwrap();first.exit("模拟崩溃",TIMEOUT).unwrap();
        let (mut recovered,output)=start("2");assert_eq!(output,"ready");
        recovered.0.stdin.take().unwrap().write_all(b"exit\n").unwrap();assert!(recovered.exit("恢复后",TIMEOUT).unwrap().success());
        let rows=crate::ledger::Ledger::open(&directory).unwrap().rows;
        assert_eq!(rows.len(),2);assert_eq!(rows[0].status,"win");assert_eq!(rows[1].id,2);
        assert!(InstanceGuard::acquire(&directory).unwrap().is_some());std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn stalled_children_time_out_in_the_correct_phase() -> Result<()> {
        for stage in ["handshake","exit"] {
            let mut child=TestChild(Command::new(std::env::current_exe()?)
                .args(["--exact","instance::tests::child","--ignored","--nocapture"])
                .env("BILI_INSTANCE_STALL",stage).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?);
            let short=Duration::from_millis(50);
            if stage=="handshake" {
                assert!(child.handshake(short).unwrap_err().to_string().contains("握手"));
            } else {
                assert_eq!(child.handshake(TIMEOUT)?,"ready");
                assert!(child.exit("正常退出",short).unwrap_err().to_string().contains("正常退出"));
            }
        }
        Ok(())
    }
}
