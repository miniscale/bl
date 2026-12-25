# bili-lottery-desktop 全项目审查报告

## 一句话结论

建议先修复上传失败后默认预览可能读到旧备份的问题，再处理轮询退避和同版本发布的一致性；本次四位专家提交 12 条候选，合并后保留 10 条（中等 5、低 5），没有证据支持列为 critical 或 high。

## 范围与覆盖矩阵

project 模式，main，Git HEAD 9c03d70，范围清单 106 个文件 / 5 个审查单元 / 59195 行。审查对象是带未提交修改的工作区，不是该提交的固定副本，也不是最近一次改动。范围清单排除了 54 个跟踪文件。每位已交付专家均包含 19 个核心文件。

|单元|正确性 correctness|安全 security|健壮性 reliability|可维护性 maintainability|性能 perf|
|---|---|---|---|---|---|
|u01 src|sampled (31/99)|missing|sampled (30/99)|sampled (30/99)|sampled (30/99)|
|u02 (root)|reviewed|missing|reviewed|reviewed|reviewed|
|u03 packaging|reviewed|missing|reviewed|reviewed|reviewed|
|u04 scripts|reviewed|missing|reviewed|reviewed|reviewed|
|u05 .github|reviewed|missing|reviewed|reviewed|reviewed|

后四个单元分别检查 2、2、2、1 个文件。reviewed 表示针对性检查，sampled 表示跨文件检索后抽读；不同专家的文件有重叠，不能累加为全量阅读。安全专项未执行，不作安全结论。

分类：direct [可直接修]，plan [需方案]。

## 发现

- [medium] [u01] [plan] REL-8B300 — 简述：上传失败后，用户留空预览刚生成的备份时可能打开上一次的包。  
  详细问题：上传错误提前返回，已写入的本地包路径未更新到 last_path  
  位置：src/ui_backup_sync.rs:110 · 证据：109 行 bundle::write(&dir,&loaded)? 已成功；110 行 upload_bundle(...)).transpose()? 失败后走 115 行 Err，只有 Ok 更新 last_path；121 行留空使用 last_path.clone()。 src/ui_backup_sync.rs:19 明示留空使用刚生成的包；src/ui_backup_sync_tests.rs:75 只校验单包内容。  
  影响：先生成 A，再生成 B 且上传失败，默认预览仍读 A；首次失败则没有默认路径。确认应用前用户可能误选旧数据。 · 修复：分开传递本地生成和远端上传结果，本地落盘即更新默认预览路径。

- [medium] [u01] [plan] COR-28CF4 — 简述：直播查询失败后，用户若调短检查周期，助手可能在承诺的等待时间结束前重试。  
  详细问题：热更新按普通周期反推失败任务起点，丢失30秒退避下限  
  位置：src/lottery_timing.rs:148 · 证据：src/engine.rs:1133-1137 用 interval.max(if failed {30}else{0}) 排期；直播房间在100秒以60秒周期查询失败，next=160。第105秒将周期改为10，engine.rs:787 调用 reschedule，:148 的 due.saturating_sub(before).saturating_add(after).max(time) 得110，早于130。engine.rs:3050-3058 和 lottery_timing.rs:367-384 分别测试退避和改期。  
  影响：无新提示时也可在失败后10秒再次查询；反向从10调到60又会把原退避额外计入等待。 · 修复：分别保留上次查询完成时间和失败状态，用同一套规则重算到期时间。

- [medium] [u03] [plan] COR-CA30D — 简述：维护者重复打包时，若安装包被占用，输出目录会留下新便携包和旧校验表。  
  详细问题：同版本多文件发布逐个覆盖，后续移动失败不能保留上一套产物  
  位置：packaging/package.ps1:117 · 证据：:92、99、111 依次加入 ZIP、安装包和校验表；:112 注明失败保留上一套产物。若同版本新 ZIP 内容不同且旧安装包禁止替换，foreach 中 Move-Item -LiteralPath $source -Destination $destination -Force 第一次成功、第二次失败；:121-129 退出并清理暂存区，没有回滚 ZIP。  
  影响：脚本虽报错，但旧校验表不再匹配输出目录中的便携包，不能直接使用上一批结果。 · 修复：把同一构建的产物作为一组提交或一组回滚。

- [medium] [u05] [plan] COR-725C4 — 简述：同一版本再次发布时，下载者拿到的程序可能并非发布页标签所指源码构建的版本。  
  详细问题：已有 Release 仅按版本覆盖附件，未核对标签对应提交与构建提交  
  位置：.github/workflows/release.yml:254 · 证据：:4-7 main 推送触发；:216 仅校验 manifest.commit 与 TARGET_SHA。提交A已发布 vX，提交B沿用版本X时，:251-256 的 gh release view 成功后直接 gh release upload $tag @assets --repo $env:GH_REPO --clobber 并更新说明；只有创建分支 :260 传 --target，已有标签仍在A。  
  影响：B的附件与A的标签源码并存，使用发布页源码进行复现或排查会选错提交。 · 修复：在覆盖附件之前核实标签最终指向的提交，明确不同提交的发布策略。

- [medium] [u03] [plan] MNT-9592D — 简述：日志库维护者只调整建库语句的空格，也可能让打包人员无法正确核对版本。  
  详细问题：打包检查把 Rust 源文件布局和迁移 SQL 的精确拼写当作版本协议  
  位置：packaging/assert-log-schema.ps1:9 · 证据：package.ps1:75–77 传入 src/log_db.rs；检查脚本第 8–14 行先按首个 #[cfg(test)] 截断，再匹配 PRAGMA user_version=(\d+); 并在 EXE 搜索同一字串。log_db.rs:30/36/59/64 依次写入 1–4；仅把最高版本改写成 user_version = 4 时，正则仍能匹配 1–3，最大值降至 3。  
  影响：迁移作者需要同时知道 PowerShell 的解析约定；等价 SQL 重排可改变打包检查目标，且旧标记仍在时未必报错。 · 修复：让打包和数据库使用同一个明确的版本声明，保留旧二进制拒绝机制。

- [low] [u01] [direct] REL-3B50F — 简述：启动出错时，只看退出码的工具会把失败误判成正常退出。  
  详细问题：实例锁异常、导入回滚失败及界面启动失败均以正常状态退出  
  位置：src/main.rs:64 · 证据：53 行 fn main() 返回 ()；59 行锁错误及 63–64 行回滚失败均 startup_message 后 return；67–70 行 ui::run() 出错后直接结束。  
  影响：用户可见弹窗，但依靠进程退出码判断是否需要提示或重试的脚本无法区分错误与正常关闭。 · 修复：保留弹窗，改用 ExitCode 标明真正的启动失败。

- [low] [u05] [direct] REL-79A4D — 简述：发布查询遇到网络故障时，维护者只会看到后续创建步骤的结果。  
  详细问题：发布存在性查询丢弃诊断并将所有非零状态解释为需要创建  
  位置：.github/workflows/release.yml:251 · 证据：gh release view $tag --repo $env:GH_REPO *> $null；252–261 行未区分查询失败和不存在，非零一律进入 gh release create。  
  影响：已有版本在查询临时失败后会被再次尝试创建，后续重名错误可能掩盖最先发生的网络故障。 · 修复：仅在明确确认发布不存在时创建，其他查询错误保留原因并停止。

- [low] [u01] [plan] PRF-C676F — 简述：清理大量过期记录时，程序会为每条记录重复查询相同的表信息。  
  详细问题：历史清理在候选记录循环中反复检查相同三张表是否存在  
  位置：src/database.rs:558 · 证据：src/ledger.rs:145、158 和 src/engine.rs:642-645 在账本准备及每小时维护时调用清理。src/database.rs:553-558 的 for row in &candidates 内对 lottery_claims、sync_variants、sync_conflicts 执行 SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)。src/backup_sync_tests.rs:224-234 有6000条过期记录，C级静态估算为3×6000=18000次表存在性查询。  
  影响：同一事务内表结构不变，超过首次三次的17997次查询均可省去；额外工作集中在批量清理时，未测量实际延迟。 · 修复：按事务缓存三张关联表是否存在，保留原有删除与回滚语义。

- [low] [u01] [plan] MNT-ECB6C — 简述：字号比例分散在窗口启动、保存设置和恢复备份等位置，维护者调整布局时容易漏改其中一处。  
  详细问题：窗口 rem 换算和页面布局缩放分别硬编码同一基准字号  
  位置：src/ui.rs:1082 · 证据：启动和设置热更新分别在 ui.rs:1082、1368 调用 set_rem_size(px(...ui_font_size as f32 * 16. / 14.))；ui_backup_sync.rs:159 重载时重复，ui_view.rs:652、899、2266 另算 ui_font_size as f32 / 14.。  
  影响：变更基础字号时需要同步三处窗口更新及多处布局计算，遗漏会使视图的宽度估计与控件实际尺寸不一致。 · 修复：在布局模块集中基准字号与两种换算，保留各入口独立的生效时机。

- [low] [u01] [plan] MNT-3A114 — 简述：历史导出依赖日志库的表格处理函数，改动日志模块时维护者必须同时检查历史导出。  
  详细问题：纯 CSV 单元格编码由日志存储模块向主库导出提供  
  位置：src/database.rs:1062 · 证据：stream_history_csv 中 use crate::log_db::csv_cell;；src/log_db.rs:719–726 的 pub(crate) fn csv_cell(value: &str) -> String 仅执行字符串前缀与引号处理，不需要数据库连接。  
  影响：两个独立数据库在编译期产生无关依赖，日志存储拆分或导出规则变更时必须联动主库。这里没有跨库读写。 · 修复：保持规则只有一份，将共用的纯编码函数放到中立的导出模块。

## 主编取舍与跨单元问题

REL-D7D72 合并到 COR-CA30D：两个专家描述的是同一次移动失败，不是两起事故。REL-77400 作为 REL-8B300 的回归验收条件：先生成 A，修改设置生成 B，让 B 的上传失败，确认失败提示保留 B 的本地位置，留空预览读到 B 而非 A。预览后仍需确认，不能据此断言发生了自动覆盖。

u01 和 u03 都存在部分操作已经成功、后续步骤失败的情形。备份应分别报告本地与远端结果，而打包必须整体切换或恢复旧批次。u05 校验本次清单并不能证明已有标签仍对应本次源码；应在上传前核对，而不是移动历史标签。关系图见 [graph.html](graph.html)。

## 性能结论

只有历史清理的重复查询有明确的数量依据。6000 条样例对应 18000 次表检查，若移到事务内循环外最多需要 3 次；这是查询次数推算，不是实测提速。应先比较语句计数与清理前后数据，再评估耗时。

## 可直接修
- REL-3B50F — 保留弹窗，改用 ExitCode 标明真正的启动失败。
- REL-79A4D — 仅在明确确认发布不存在时创建，其他查询错误保留原因并停止。

## 需方案
- REL-8B300 — 分开传递本地生成和远端上传结果，本地落盘即更新默认预览路径。
- COR-28CF4 — 分别保留上次查询完成时间和失败状态，用同一套规则重算到期时间。
- COR-CA30D — 把同一构建的产物作为一组提交或一组回滚。
- COR-725C4 — 在覆盖附件之前核实标签最终指向的提交，明确不同提交的发布策略。
- MNT-9592D — 让打包和数据库使用同一个明确的版本声明，保留旧二进制拒绝机制。
- PRF-C676F — 按事务缓存三张关联表是否存在，保留原有删除与回滚语义。
- MNT-ECB6C — 在布局模块集中基准字号与两种换算，保留各入口独立的生效时机。
- MNT-3A114 — 保持规则只有一份，将共用的纯编码函数放到中立的导出模块。

## 建议修复顺序

1. 本次无已确认的严重或高危项。先补双备份回归并修复默认路径，再验证轮询周期双向切换，保留弹幕触发立即检查的例外。
2. 验证打包第二次替换失败时整批恢复；同一发布工作流的查询错误与标签核验合并改动，分别测试网络失败、标签不一致和同提交重跑。
3. 核对启动退出码，再独立测量历史清理。可维护性另开批次，先固定迁移版本协议，再集中字号和 CSV 规则，不将历史导出重构与同文件性能调整混在一起。

## 专家报告索引
- [正确性](handoff/correctness/correctness.md)：轮询改期与两处发布一致性问题。
- 安全：handoff/security/security.md 仅为主编缺失说明，未收到专家结论，五个单元均 missing。
- [健壮性](handoff/reliability/reliability.md)：备份部分失败、启动退出状态及发布诊断需改进。
- [可维护性](handoff/maintainability/maintainability.md)：打包与 SQL 文本耦合，字号和导出规则可集中管理。
- [性能](handoff/perf/perf.md)：过期清理重复查询，可按事务缓存。

## 测试证据
- cargo test — passed：主编统一运行，Cargo 离线，进程 TEMP、TMP 指向本次运行目录；854 项中 827 通过、0 失败、27 忽略，52.75 秒，退出码 0。专家各自的 not-run 不代表独立复测。
- cargo test — failed：此前首次编译在 src/ui_view.rs:1464 报 E0425，随后 src/ui_room_detail_tests.rs:14 已有 HEARTBEAT 定义。第二次默认临时目录下 856 项中 580 通过、249 失败、27 忽略；抽查 src/api_runtime_tests.rs:435 创建临时夹具返回 os error 5。两次失败退出码均为 101，不能把所有失败归为同一个原因。

## 覆盖缺口与未验证项
工作区在审查中变化，测试总数相差两项，不能断言前后完全同一份代码。未单独启动被忽略的图形环境测试、性能基准，未实做联网发布、安装包替换或上传失败注入。上述场景依据源码分支推演，不是已发生事故。安全专家缺失，其他四份材料有效；不更新 latest。本次只交付审查文档，不改源码、不升版。

## 跨专家转交 deferred
四份有效材料均无转交项。安全维度没有交付物，不代表已检查无问题。
