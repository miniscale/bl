//! 当前 Windows 用户的登录启动项。
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{fmt, path::Path, process::Command};
use windows_registry::CURRENT_USER;
use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "B站直播抽奖助手";
const RUN_PATH: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const OWNER_MARKER: &str = "BiliLotteryRust login task v2";
const TASK_EXE_NAME: &str = "bili-lottery-desktop.exe";
const TASK_SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false)
$name='BiliLotteryRust-AutoStart'; $marker='BiliLotteryRust login task v2'
function Sid([string]$v) {
  if ([string]::IsNullOrWhiteSpace($v)) { return '' }
  try { if ($v -match '^S-1-') { return $v.ToUpperInvariant() }; return ([Security.Principal.NTAccount]$v).Translate([Security.Principal.SecurityIdentifier]).Value.ToUpperInvariant() } catch { return '' }
}
function SamePath([string]$a,[string]$b) { return ([IO.Path]::GetFullPath($a).TrimEnd('\').Replace('/','\')).Equals(([IO.Path]::GetFullPath($b).TrimEnd('\').Replace('/','\')), [StringComparison]::OrdinalIgnoreCase) }
function GetTask() {
  try { return $svc.GetFolder('\').GetTask($name) }
  catch {
    $failure=$_.Exception
    while ($null -ne $failure) {
      if ($failure.HResult.ToString('X8') -in @('8004130F','80070002')) { return $null }
      $failure=$failure.InnerException
    }
    throw
  }
}
function Owned($t,[string]$exe) {
  $d=$t.Definition
  if ($d.Actions.Count -ne 1 -or $d.Triggers.Count -ne 1) { return $false }
  $a=$d.Actions.Item(1); $tr=$d.Triggers.Item(1); $identity=[Security.Principal.WindowsIdentity]::GetCurrent()
  $sid=$identity.User.Value.ToUpperInvariant()
  if ((Sid $d.Principal.UserId) -ne $sid -or [int]$d.Principal.LogonType -ne 3 -or [int]$d.Principal.RunLevel -ne 1) { return $false }
  if ([int]$tr.Type -ne 9 -or (Sid $tr.UserId) -ne $sid) { return $false }
  if ([string]::IsNullOrWhiteSpace($a.Path) -or -not [string]::IsNullOrEmpty($a.Arguments)) { return $false }
  $legacyPathOk=$false
  if ([string]::IsNullOrEmpty($exe)) {
    $legacyPathOk=[IO.Path]::GetFileName($a.Path).Equals('bili-lottery-desktop.exe',[StringComparison]::OrdinalIgnoreCase)
  } else {
    $legacyPathOk=SamePath $a.Path $exe
  }
  $legacy=([string]::IsNullOrEmpty($d.RegistrationInfo.Description) -and $legacyPathOk)
  $expectedName='bili-lottery-desktop.exe'
  if (-not [string]::IsNullOrEmpty($exe)) { $expectedName=[IO.Path]::GetFileName($exe) }
  $marked=($d.RegistrationInfo.Description -ceq $marker -and [IO.Path]::GetFileName($a.Path).Equals($expectedName,[StringComparison]::OrdinalIgnoreCase))
  if (-not ($legacy -or $marked)) { return $false }
  $wd=[string]$a.WorkingDirectory
  return ([string]::IsNullOrEmpty($wd) -or (SamePath $wd ([IO.Path]::GetDirectoryName($a.Path))))
}
$svc=New-Object -ComObject Schedule.Service; $svc.Connect(); $folder=$svc.GetFolder('\')
$mode=$startupMode; $exe=''
if (-not [string]::IsNullOrEmpty($startupExe)) { $exe=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($startupExe)) }
$t=GetTask
if ($mode -eq 'inspect') {
  if ($null -eq $t) { [Console]::Out.Write('MISSING'); exit 0 }
  $d=$t.Definition; $a=$null; $tr=$null
  if ($d.Actions.Count -eq 1) { $a=$d.Actions.Item(1) }
  if ($d.Triggers.Count -eq 1) { $tr=$d.Triggers.Item(1) }
  $me=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value.ToUpperInvariant()
  $triggerType=-1; $triggerUser=''; $triggerSid=''
  if ($null -ne $tr) { $triggerType=[int]$tr.Type; $triggerUser=[string]$tr.UserId; $triggerSid=Sid $tr.UserId }
  $out=@{owned=(Owned $t $exe); marker=([string]$d.RegistrationInfo.Description); actionPath=([string]$a.Path); arguments=([string]$a.Arguments); workingDirectory=([string]$a.WorkingDirectory); actionCount=[int]$d.Actions.Count; triggerCount=[int]$d.Triggers.Count; triggerType=$triggerType; principalUser=([string]$d.Principal.UserId); principalSid=(Sid $d.Principal.UserId); logonType=[int]$d.Principal.LogonType; runLevel=[int]$d.Principal.RunLevel; triggerUser=$triggerUser; triggerSid=$triggerSid; enabled=[bool]$t.Enabled; currentSid=$me}
  [Console]::Out.Write(($out | ConvertTo-Json -Compress -Depth 4)); exit 0
}
if ($mode -eq 'create' -and $null -ne $t) { throw '同名任务已存在，拒绝创建' }
if ($mode -ne 'create') {
  if ($null -eq $t) { if ($mode -eq 'disable' -or $mode -eq 'delete') { [Console]::Out.Write('OK'); exit 0 }; throw '登录任务不存在' }
  if (-not (Owned $t $exe)) { throw '拒绝操作归属无法验证的登录任务' }
}
if ($mode -eq 'delete') { $folder.DeleteTask($name,0); [Console]::Out.Write('OK'); exit 0 }
$d=$null
if ($mode -eq 'create') { $d=$svc.NewTask(0) } else { $d=$t.Definition }
if ($mode -eq 'disable') { $d.Settings.Enabled=$false }
if ($mode -eq 'create' -or $mode -eq 'enable') {
  $id=[Security.Principal.WindowsIdentity]::GetCurrent().Name
  $d.RegistrationInfo.Description=$marker
  $d.Principal.UserId=$id; $d.Principal.LogonType=3; $d.Principal.RunLevel=1
  if ($mode -eq 'create') { $tr=$d.Triggers.Create(9); $a=$d.Actions.Create(0) }
  else { $tr=$d.Triggers.Item(1); $a=$d.Actions.Item(1) }
  $tr.UserId=$id; $tr.Enabled=$true
  $a.Path=$exe; $a.Arguments=''; $a.WorkingDirectory=[IO.Path]::GetDirectoryName($exe)
  $d.Settings.Enabled=$true
}
$identity=[Security.Principal.WindowsIdentity]::GetCurrent().Name
$flags=if($mode -eq 'create'){2}else{4}
$null=$folder.RegisterTaskDefinition($name,$d,$flags,$identity,$null,3)
[Console]::Out.Write('OK')
"#;

#[derive(Debug)]
struct RegistryError {
    code: i32,
    source: anyhow::Error,
}
impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(&self.source, f) }
}
impl std::error::Error for RegistryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { Some(self.source.as_ref()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunRemoval { Removed, Missing, Foreign }
trait RunRegistry { fn remove_if_owned(&self, exe: &Path) -> std::result::Result<RunRemoval, RegistryError>; }
#[derive(Debug, Clone, PartialEq, Eq)]
enum TaskProbe { Missing, Owned { enabled: bool, exe: std::path::PathBuf }, Foreign }
trait LoginTask {
    fn probe(&self, exe: Option<&Path>) -> Result<TaskProbe>;
    fn create(&self, exe: &Path) -> Result<()>;
    fn enable(&self, exe: &Path) -> Result<()>;
    fn disable(&self) -> Result<()>;
    fn delete(&self, exe: &Path) -> Result<()>;
}

struct WindowsRun;
impl RunRegistry for WindowsRun {
    fn remove_if_owned(&self, exe: &Path) -> std::result::Result<RunRemoval, RegistryError> { remove_value_if_owned(RUN_KEY, exe) }
}
struct WindowsLoginTask;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskSnapshot {
    owned: bool,
    marker: String,
    action_path: String,
    arguments: String,
    working_directory: String,
    action_count: u32,
    trigger_count: u32,
    trigger_type: i32,
    principal_sid: String,
    logon_type: i32,
    run_level: i32,
    trigger_sid: String,
    enabled: bool,
    current_sid: String,
}
impl WindowsLoginTask {
    fn invoke(&self, mode: &str, exe: Option<&Path>) -> Result<String> {
        use base64::Engine as _;
        let encoded = exe.map(|path| base64::engine::general_purpose::STANDARD.encode(path.to_string_lossy().as_bytes())).unwrap_or_default();
        anyhow::ensure!(["inspect","create","enable","disable","delete"].contains(&mode),"未知登录任务操作");
        let script=format!("$startupMode='{mode}';$startupExe='{encoded}';{TASK_SCRIPT}");
        let bytes:Vec<u8>=script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let command=base64::engine::general_purpose::STANDARD.encode(bytes);
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &command])
            .output().with_context(|| format!("启动 Windows 任务计划程序 COM 操作失败：{mode}"))?;
        if !output.status.success() {
            anyhow::bail!("Windows 登录任务 {mode} 失败（HRESULT/退出码 {:?}）：{}", output.status.code(), String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}
impl LoginTask for WindowsLoginTask {
    fn probe(&self, exe: Option<&Path>) -> Result<TaskProbe> {
        let output=self.invoke("inspect",exe)?;
        if output=="MISSING" { return Ok(TaskProbe::Missing) }
        let snapshot:TaskSnapshot=serde_json::from_str(&output).context("解析登录任务结构快照失败")?;
        let marked=snapshot.marker==OWNER_MARKER;
        let path_owned=if marked {
            Path::new(&snapshot.action_path).file_name().is_some_and(|name|name.to_string_lossy().eq_ignore_ascii_case(TASK_EXE_NAME))
        } else if let Some(path)=exe {
            same_exe_path(&snapshot.action_path,path)
        } else {
            Path::new(&snapshot.action_path).file_name().is_some_and(|name|name.to_string_lossy().eq_ignore_ascii_case(TASK_EXE_NAME))
        };
        let action_parent=Path::new(&snapshot.action_path).parent().map(|p|p.to_string_lossy().into_owned()).unwrap_or_default();
        let wd_safe=snapshot.working_directory.is_empty() || same_path(&snapshot.working_directory,&action_parent);
        let valid = snapshot.action_count==1 && snapshot.trigger_count==1 && snapshot.trigger_type==9
            && !snapshot.current_sid.is_empty() && snapshot.principal_sid==snapshot.current_sid
            && snapshot.trigger_sid==snapshot.current_sid && snapshot.logon_type==3 && snapshot.run_level==1
            && snapshot.arguments.is_empty() && !snapshot.action_path.is_empty()
            && path_owned && wd_safe;
        Ok(if snapshot.owned && valid { TaskProbe::Owned { enabled: snapshot.enabled, exe: Path::new(&snapshot.action_path).to_path_buf() } } else { TaskProbe::Foreign })
    }
    fn create(&self, exe: &Path) -> Result<()> { anyhow::ensure!(self.invoke("create",Some(exe))?=="OK", "创建登录任务返回异常结果"); Ok(()) }
    fn enable(&self, exe: &Path) -> Result<()> { anyhow::ensure!(self.invoke("enable",Some(exe))?=="OK", "启用登录任务返回异常结果"); Ok(()) }
    fn disable(&self) -> Result<()> { anyhow::ensure!(self.invoke("disable",None)?=="OK", "禁用登录任务返回异常结果"); Ok(()) }
    fn delete(&self, exe: &Path) -> Result<()> { anyhow::ensure!(self.invoke("delete",Some(exe))?=="OK", "删除登录任务返回异常结果"); Ok(()) }
}

fn same_exe_path(value:&str,exe:&Path)->bool {
    let value=value.strip_prefix('"').and_then(|v|v.strip_suffix('"')).unwrap_or(value).replace('/',"\\");
    value.eq_ignore_ascii_case(&exe.to_string_lossy().replace('/',"\\"))
}
fn same_path(left:&str,right:&str)->bool {
    left.trim_end_matches(|c|c=='\\'||c=='/').replace('/',"\\").eq_ignore_ascii_case(&right.trim_end_matches(|c|c=='\\'||c=='/').replace('/',"\\"))
}
fn remove_value_if_owned(path: &str, exe: &Path) -> std::result::Result<RunRemoval, RegistryError> {
    let key=CURRENT_USER.options().read().write().open(path).map_err(|error| RegistryError{code:error.code().0,source:error.into()})?;
    match key.get_string(VALUE_NAME) {
        Err(error)=>Err(RegistryError{code:error.code().0,source:error.into()}),
        Ok(value)=>{
            if same_exe_path(&value,exe) {
                key.remove_value(VALUE_NAME).map_err(|error|RegistryError{code:error.code().0,source:error.into()})?;
                Ok(RunRemoval::Removed)
            } else { Ok(RunRemoval::Foreign) }
        }
    }
}
fn is_missing(error:&RegistryError)->bool { let code=error.code as u32; code==ERROR_FILE_NOT_FOUND || code==(0x8007_0000|ERROR_FILE_NOT_FOUND) }
fn run_value(exe:&Path)->String { format!("\"{}\"",exe.display()) }
fn finish(result:std::result::Result<RunRemoval,RegistryError>)->Result<()> { match result { Ok(RunRemoval::Foreign)=>anyhow::bail!("拒绝删除路径不匹配的 Windows Run 值（{RUN_PATH}\\{VALUE_NAME}）；请确认后重试"),Ok(_)=>Ok(()),Err(error) if is_missing(&error)=>Ok(()),Err(error)=>Err(anyhow::Error::new(error)).with_context(||format!("删除旧 Windows 开机启动项失败（{RUN_PATH}\\{VALUE_NAME}）")) } }

fn update(registry:&impl RunRegistry, task:&impl LoginTask, enabled:bool, exe:Option<&Path>)->Result<()> {
    if enabled { anyhow::ensure!(exe.is_some(), "获取软件路径失败"); }
    let probe=task.probe(if enabled { exe } else { None })?;
    match (enabled, probe) {
        (true,TaskProbe::Missing)=>{
            let exe=exe.expect("checked above"); task.create(exe)?;
            if let Err(error)=finish(registry.remove_if_owned(exe)) { let rollback=task.delete(exe); return Err(error.context(format!("清理旧 Run 失败；新任务回滚结果：{}",rollback.err().map(|e|format!("{e:#}")).unwrap_or_else(||"成功".into())))); }
            Ok(())
        }
        (true,TaskProbe::Owned { enabled: was_enabled, exe: previous_exe })=>{
            let exe=exe.expect("checked above"); task.enable(exe)?;
            if let Err(error)=finish(registry.remove_if_owned(exe)) {
                let rollback = if same_exe_path(&exe.to_string_lossy(), &previous_exe) {
                    if was_enabled { Ok(()) } else { task.disable() }
                } else {
                    task.enable(&previous_exe).and_then(|()| if was_enabled { Ok(()) } else { task.disable() })
                };
                return Err(error.context(format!("清理旧 Run 失败；任务路径和启用状态回滚结果：{}",rollback.err().map(|e|format!("{e:#}")).unwrap_or_else(||"成功".into()))));
            }
            Ok(())
        }
        (true,TaskProbe::Foreign)=>anyhow::bail!("拒绝覆盖同名 Windows 登录任务：归属或定义校验失败，已保留旧 Run 启动项"),
        (false,TaskProbe::Missing)=>match exe { Some(exe)=>finish(registry.remove_if_owned(exe)), None=>Ok(()) },
        (false,TaskProbe::Owned { enabled: was_enabled, exe: task_exe })=>{
            if was_enabled { task.disable()?; }
            if let Err(error)=finish(registry.remove_if_owned(&task_exe)) {
                if was_enabled { let rollback=task.enable(&task_exe); return Err(error.context(format!("清理旧 Run 失败；任务重新启用结果：{}",rollback.err().map(|e|format!("{e:#}")).unwrap_or_else(||"成功".into())))); }
                return Err(error.context("清理旧 Run 失败；已验证的登录任务仍保持禁用，可重试清理"));
            }
            Ok(())
        }
        (false,TaskProbe::Foreign)=>anyhow::bail!("拒绝禁用/删除归属无法验证的 Windows 登录任务"),
    }
}
pub fn apply(enabled:bool)->Result<()> {
    let current=std::env::current_exe();
    let exe=if enabled { Some(current.context("获取软件路径失败")?) } else { current.ok() };
    update(&WindowsRun,&WindowsLoginTask,enabled,exe.as_deref())
}
/// 安装器卸载调用路径不稳定时仍不碰 foreign task；有任务时先做同一套定义校验再删除。
pub fn remove_owned_task(exe:&Path)->Result<()> { match WindowsLoginTask.probe(Some(exe))? { TaskProbe::Missing=>Ok(()),TaskProbe::Owned { .. }=>WindowsLoginTask.delete(exe),TaskProbe::Foreign=>anyhow::bail!("拒绝删除归属无法验证的 Windows 登录任务") } }

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell,rc::Rc};
    const MISSING:u32=0x8007_0002; const DENIED:u32=0x8007_0005;
    #[derive(Debug,PartialEq,Eq)] enum Call { Probe(bool),Create(String),Enable(String),Disable,Delete(String),RunRead(String),RunRemove }
    #[derive(Clone,Copy)] enum RunValue { Missing,Owned,Foreign,Denied }
    struct FakeRegistry { events:Rc<RefCell<Vec<Call>>>,value:RunValue }
    impl RunRegistry for FakeRegistry { fn remove_if_owned(&self,exe:&Path)->std::result::Result<RunRemoval,RegistryError>{self.events.borrow_mut().push(Call::RunRead(run_value(exe))); match self.value { RunValue::Missing=>Err(failure(MISSING,"missing")),RunValue::Owned=>{self.events.borrow_mut().push(Call::RunRemove);Ok(RunRemoval::Removed)},RunValue::Foreign=>Ok(RunRemoval::Foreign),RunValue::Denied=>Err(failure(DENIED,"access denied"))} } }
    struct FakeTask { events:Rc<RefCell<Vec<Call>>>,state:RefCell<std::result::Result<TaskProbe,String>>,error:RefCell<Option<String>> }
    impl LoginTask for FakeTask {
        fn probe(&self,exe:Option<&Path>)->Result<TaskProbe>{self.events.borrow_mut().push(Call::Probe(exe.is_some()));self.state.borrow().clone().map_err(anyhow::Error::msg)}
        fn create(&self,exe:&Path)->Result<()>{self.events.borrow_mut().push(Call::Create(run_value(exe))); if let Some(e)=self.error.borrow_mut().take(){anyhow::bail!(e)} Ok(())}
        fn enable(&self,exe:&Path)->Result<()>{self.events.borrow_mut().push(Call::Enable(run_value(exe)));Ok(())}
        fn disable(&self)->Result<()>{self.events.borrow_mut().push(Call::Disable);Ok(())}
        fn delete(&self,exe:&Path)->Result<()>{self.events.borrow_mut().push(Call::Delete(run_value(exe)));Ok(())}
    }
    fn adapters(state:std::result::Result<TaskProbe,String>,value:RunValue)->(Rc<RefCell<Vec<Call>>>,FakeRegistry,FakeTask){let e=Rc::new(RefCell::new(Vec::new()));(e.clone(),FakeRegistry{events:e.clone(),value},FakeTask{events:e,state:RefCell::new(state),error:RefCell::new(None)})}
    fn failure(code:u32,message:&str)->RegistryError{RegistryError{code:code as i32,source:anyhow::anyhow!(message.to_owned())}}
    #[test]
    fn embedded_ownership_script_handles_legacy_and_marked_tasks() {
        use base64::Engine as _;
        // Execute the production functions with in-memory task definitions only.
        // Stop before the first Schedule.Service COM activation: no real task is read or changed.
        let functions = TASK_SCRIPT.split("$svc=New-Object -ComObject Schedule.Service").next().unwrap();
        let script = format!(r#"{functions}
function Collection($entry) {{
  $c=[pscustomobject]@{{Count=1;Entry=$entry}}
  $c | Add-Member -MemberType ScriptMethod -Name Item -Value {{ param($index) return $this.Entry }}
  return $c
}}
$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$path='C:\Program Files\抽奖 助手\bili-lottery-desktop.exe'
$action=[pscustomobject]@{{Path=$path;Arguments='';WorkingDirectory=[IO.Path]::GetDirectoryName($path)}}
$trigger=[pscustomobject]@{{Type=9;UserId=$sid}}
$definition=[pscustomobject]@{{Actions=(Collection $action);Triggers=(Collection $trigger);Principal=[pscustomobject]@{{UserId=$sid;LogonType=3;RunLevel=1}};RegistrationInfo=[pscustomobject]@{{Description=''}}}}
$task=[pscustomobject]@{{Definition=$definition}}
if (-not (Owned $task $path)) {{ throw 'legacy exact path rejected' }}
if (-not (Owned $task '')) {{ throw 'legacy disable probe rejected' }}
if (Owned $task 'C:\other\bili-lottery-desktop.exe') {{ throw 'foreign legacy path accepted' }}
$definition.RegistrationInfo.Description=$marker
if (-not (Owned $task 'C:\new\bili-lottery-desktop.exe')) {{ throw 'marked upgrade rejected' }}
$action.Arguments='--foreign'
if (Owned $task $path) {{ throw 'foreign arguments accepted' }}
$action.Arguments='';$trigger.UserId='S-1-0-0'
if (Owned $task $path) {{ throw 'foreign user accepted' }}
[Console]::Out.Write('PASS')
"#);
        let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
            .output().expect("launch Windows PowerShell for embedded script regression");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "PASS");
    }
    #[test]
    fn failed_reconcile_restores_enabled_task_path_and_state() {
        let old=Path::new(r"C:\old\bili-lottery-desktop.exe");
        let new=Path::new(r"C:\new\bili-lottery-desktop.exe");
        for value in [RunValue::Denied,RunValue::Foreign] {
            let(e,r,t)=adapters(Ok(TaskProbe::Owned{enabled:true,exe:old.into()}),value);
            assert!(update(&r,&t,true,Some(new)).is_err());
            assert_eq!(*e.borrow(),[Call::Probe(true),Call::Enable(run_value(new)),Call::RunRead(run_value(new)),Call::Enable(run_value(old))]);
        }
    }
    #[test]
    fn disable_missing_task_cleans_legacy_run_when_exe_available() {
        let x=Path::new(r"C:\app.exe");
        let(e,r,t)=adapters(Ok(TaskProbe::Missing),RunValue::Owned);
        update(&r,&t,false,Some(x)).unwrap();
        assert_eq!(*e.borrow(),[Call::Probe(false),Call::RunRead(run_value(x)),Call::RunRemove]);
    }
    #[test] fn enable_missing_creates_then_cleans_run(){let(e,r,t)=adapters(Ok(TaskProbe::Missing),RunValue::Owned);let x=Path::new(r"C:\Program Files\app.exe");update(&r,&t,true,Some(x)).unwrap();assert_eq!(*e.borrow(),[Call::Probe(true),Call::Create(run_value(x)),Call::RunRead(run_value(x)),Call::RunRemove]);}
    #[test] fn enable_owned_reconciles_before_run_cleanup(){let(e,r,t)=adapters(Ok(TaskProbe::Owned{enabled:false,exe:Path::new(r"C:\app.exe").into()}),RunValue::Owned);let x=Path::new(r"C:\app.exe");update(&r,&t,true,Some(x)).unwrap();assert_eq!(*e.borrow(),[Call::Probe(true),Call::Enable(run_value(x)),Call::RunRead(run_value(x)),Call::RunRemove]);}
    #[test] fn disable_owned_works_without_current_exe_and_cleans_task_run_path(){let x=Path::new(r"C:\old\app.exe");let(e,r,t)=adapters(Ok(TaskProbe::Owned{enabled:true,exe:x.into()}),RunValue::Owned);update(&r,&t,false,None).unwrap();assert_eq!(*e.borrow(),[Call::Probe(false),Call::Disable,Call::RunRead(run_value(x)),Call::RunRemove]);}
    #[test] fn disable_already_disabled_does_not_need_current_exe(){let x=Path::new(r"C:\old\app.exe");let(e,r,t)=adapters(Ok(TaskProbe::Owned{enabled:false,exe:x.into()}),RunValue::Owned);update(&r,&t,false,None).unwrap();assert_eq!(*e.borrow(),[Call::Probe(false),Call::RunRead(run_value(x)),Call::RunRemove]);}
    #[test] fn foreign_task_blocks_both_directions_without_touching_run(){for enabled in [true,false]{let(e,r,t)=adapters(Ok(TaskProbe::Foreign),RunValue::Owned);assert!(update(&r,&t,enabled,Some(Path::new(r"C:\app.exe"))).is_err());assert_eq!(*e.borrow(),[Call::Probe(enabled)]);}}
    #[test] fn query_error_blocks_without_other_mutation(){let(e,r,t)=adapters(Err("query failed".into()),RunValue::Owned);assert!(update(&r,&t,true,Some(Path::new(r"C:\app.exe"))).is_err());assert_eq!(*e.borrow(),[Call::Probe(true)]);}
    #[test] fn create_error_preserves_legacy_run(){let(e,r,t)=adapters(Ok(TaskProbe::Missing),RunValue::Owned);*t.error.borrow_mut()=Some("create failed".into());assert!(update(&r,&t,true,Some(Path::new(r"C:\app.exe"))).is_err());assert_eq!(*e.borrow(),[Call::Probe(true),Call::Create(r#""C:\app.exe""#.into())]);}
    #[test] fn missing_disable_without_exe_is_idempotent(){let(e,r,t)=adapters(Ok(TaskProbe::Missing),RunValue::Missing);update(&r,&t,false,None).unwrap();assert_eq!(*e.borrow(),[Call::Probe(false)]);}
    #[test] fn run_cleanup_failure_rolls_back_task_and_reports_outcome(){let x=Path::new(r"C:\app.exe");let(e,r,t)=adapters(Ok(TaskProbe::Owned{enabled:false,exe:x.into()}),RunValue::Denied);let error=update(&r,&t,true,Some(x)).unwrap_err();assert!(format!("{error:#}").contains("任务路径和启用状态回滚结果：成功"));assert_eq!(*e.borrow(),[Call::Probe(true),Call::Enable(run_value(x)),Call::RunRead(run_value(x)),Call::Disable]);}
    #[test] fn create_run_cleanup_failure_compensates_by_deleting_new_task(){let x=Path::new(r"C:\app.exe");let(e,r,t)=adapters(Ok(TaskProbe::Missing),RunValue::Denied);let error=update(&r,&t,true,Some(x)).unwrap_err();assert!(format!("{error:#}").contains("新任务回滚结果：成功"));assert_eq!(*e.borrow(),[Call::Probe(true),Call::Create(run_value(x)),Call::RunRead(run_value(x)),Call::Delete(run_value(x))]);}
    #[test] fn foreign_run_value_after_create_is_error_and_compensated(){let x=Path::new(r"C:\app.exe");let(e,r,t)=adapters(Ok(TaskProbe::Missing),RunValue::Foreign);let error=update(&r,&t,true,Some(x)).unwrap_err();assert!(format!("{error:#}").contains("请确认后重试"));assert!(format!("{error:#}").contains("新任务回滚结果：成功"));assert_eq!(*e.borrow(),[Call::Probe(true),Call::Create(run_value(x)),Call::RunRead(run_value(x)),Call::Delete(run_value(x))]);}
    #[test] fn foreign_run_value_after_enable_is_error_and_compensated(){let x=Path::new(r"C:\app.exe");let(e,r,t)=adapters(Ok(TaskProbe::Owned{enabled:false,exe:x.into()}),RunValue::Foreign);let error=update(&r,&t,true,Some(x)).unwrap_err();assert!(format!("{error:#}").contains("任务路径和启用状态回滚结果：成功"));assert_eq!(*e.borrow(),[Call::Probe(true),Call::Enable(run_value(x)),Call::RunRead(run_value(x)),Call::Disable]);}
    #[test] fn create_and_mutations_never_force_overwrite(){assert!(!TASK_SCRIPT.contains("/F"));assert!(TASK_SCRIPT.contains("$flags=if($mode -eq 'create'){2}else{4}"));}
}
