# 全项目审查报告

## 一句话结论

结论：本次确认五项 medium 与一项 low 问题，优先处理 WebDAV 明文传输、回归执行入口和数据层重复工作；没有证据支持 critical/high 结论，五专家完整交付未达成。

## 范围与覆盖

范围为整个工作区纳入的420个文件、6个审查单元、248754行，Git main / HEAD e31e153；审查的是当时磁盘内容，包含 tracked 与 untracked 文件，不是最近提交或 diff。工作区本身已有大量未提交开发内容，历史 .shared 快照属于审查范围，但不等于当前应用入口。检查期间观察到 medal_panel.rs 行数与 scope 快照有差异，说明存在并发或时间漂移；结论只定位实际阅读时的代码，不声称所有文件构成不可变快照。

正确性、安全、健壮性、可维护性四位专家有正式交付；安全为 partial（没有执行依赖漏洞数据库审计）。性能专家实际做过静态抽样分析并留下126文件记录及一个候选，但首次和唯一重试均 PI_AI_ERROR，未完成专家报告，正式计为失败。主编依据失败前归档的 packet.md、candidate-evidence.json 和独立源码阅读保留该低严重度候选。perf/perf.md 是主编失败说明，不伪装成专家成功交付。

| 单元 | 范围 | 正确性 | 安全 | 健壮性 | 可维护性 | 性能正式覆盖 |
| --- | --- | --- | --- | --- | --- | --- |
| u01 | .shared 120文件 | sampled(30) | sampled(30) | sampled(120) | sampled(30) | missing |
| u02 | .shared 120文件 | sampled(30) | sampled(30) | sampled(120) | sampled(30) | missing |
| u03 | src 90文件 | sampled(30) | sampled(30) | sampled(90) | reviewed(30) | missing |
| u04 | .shared 86文件 | sampled(30) | sampled(30) | sampled(86) | sampled(30) | missing |
| u05 | 根目录2文件 | reviewed(2) | reviewed(2) | reviewed(2) | reviewed(2) | missing |
| u06 | packaging 2文件 | reviewed(2) | reviewed(2) | reviewed(2) | reviewed(2) | missing |

sampled 表示读取指定文件或片段并做模式扫描，不是逐行全文检查。健壮性列举全单元路径，但人工重点复核核心与代表匹配项，因此仍标 sampled；reviewed(30)同样不表示src剩余60文件全文已读。失败前性能记录为u01/u02/u04各30、u03为32、u05/u06各2，不能据此把失败交付改为成功。

## 发现

确认发现按严重度排序（critical → high → medium → low）。


- [medium] [u03] [plan] SEC-A2BD8 — 简述：使用 HTTP WebDAV 时，网络路径上的观察者可能读到登录凭据和备份、同步内容。
  详细问题：WebDAV 允许 HTTP 并在明文连接中发送 Basic Auth 与业务备份
  位置：src/webdav.rs:39 · 证据：endpoint接受http/https，127-129调用basic_auth；src/webdav_sync.rs:45-53复用相同配置并附认证。src/ui_webdav.rs:108确有警告，但并不拒绝请求。主编逐处读取确认。
  影响：须由用户主动保存HTTP地址并执行连接、上传或同步；攻击者需能观察网络路径，影响限于WebDAV账户和相关业务数据。修复：非数值回环连接要求HTTPS，HTTP仅允许127/8或::1并绕过代理；保留旧配置可读可编辑，阻止其网络与自动任务，不自动改写用户文件。

- [medium] [u03] [plan] REL-A1CD1 — 简述：WebDAV 自动备份和本地失败保护的界面回归测试默认不会运行，相关改动可能在常规测试中漏检。
  详细问题：关键 WebDAV 自动备份与失败保护 UI 回归仅由默认测试忽略的 Windows 图形测试覆盖
  位置：src/ui_render_tests.rs:824 · 证据：823-825为ignored图形测试；974-977检查本地daily失败不上传，981-985检查busy抑制，1001-1008检查损坏配置原字节保留。现无专用运行脚本或CI入口。未把busy断言误写为HTTP请求恰为一次的计数证据。
  影响：普通cargo test不会执行该集成路径；这不是已证明产品会重复上传。修复：新增独立Windows图形回归脚本，精确过滤该测试、串行运行、总超时、保留日志和退出码；具备真实交互桌面后执行，不能虚构CI runner能力。

- [medium] [u03] [plan] MNT-D3041 — 简述：用户的本地中奖跟进和跨设备同步使用两处表结构定义，之后扩展字段时容易让两条路径不一致。
  详细问题：同步导入再次内联声明 lottery_claims 表结构
  位置：src/database_sync.rs:166 · 证据：src/database_claims.rs:8-11定义SCHEMA，write使用该常量；apply_tx再次内联相同DDL，导入和resolve都会调用。主编核对两份当前定义确实相同，因此是维护风险，不是宣称已出现数据结构不一致。
  影响：后续字段或约束变化可能遗漏一个创建入口。修复：claims模块提供唯一ensure_schema，两个事务内复用，保留懒建表和外层事务；验证列、主键、stage约束及resolve路径。

- [medium] [u03] [plan] MNT-81698 — 简述：添加或调整备份、中奖跟进和导入等界面功能时，维护者需要同时理解共享主窗口状态和多个功能模块，遗漏联动可能影响这些功能的用户。
  详细问题：UI 功能模块通过通配导入依赖主窗口的完整状态空间
  位置：src/ui_view.rs:5 · 证据：ui_view和ui_claims/ui_import/ui_backups均use super::*；src/ui_backups.rs:3还直接取父级restore_failure，LotteryApp聚合多个领域的运行和恢复状态。
  影响：编译依赖和状态授权边界隐含，维护理解范围大；未声称通配导入本身造成运行错误。修复：三个功能叶模块经窄host方法请求读写/提交/恢复，主窗口保留跨功能协调；真实拥有者显式导入，不用另一个大prelude掩盖耦合，保留根渲染器必要依赖。

- [medium] [u03] [plan] MNT-F164C — 简述：中奖账本和数据库层互相依赖，调整记录状态或存储结构时需要同步理解两边的规则。
  详细问题：ledger 与 database 形成直接双向模块依赖
  位置：src/ledger.rs:9 · 证据：ledger直接调用database；src/database.rs:3反向导入ledger记录和状态，208还调用ledger::legacy；database_sync使用ledger状态常量。主编读取确认。
  影响：模型和持久化职责不清，增大状态兼容和迁移维护成本。修复：Record/RecordId及共享状态原样移至独立record模块，ledger重导出保持使用方路径；持久化legacy读取归database，数据库生产代码不再反依赖ledger。

- [low] [u03] [plan] PRF-15E29 — 简述：已启用同步的用户修改一条中奖跟进备注时，程序会额外读取并整理整份账本，历史较多时增加保存等待。
  详细问题：记录单条跟进因果修订时在立即写事务中全库export并规范化无关记录
  位置：src/database_sync.rs:228 · 证据：claims::write:184取得Immediate事务，211调用record_claim_edit；后者export全部records/claims/variants/choices后才过滤目标Key。export:70-105及union/validate执行JSON解析、canonical和hash；UI在后台调用，不能据此宣称卡住UI线程。静态构造规模2万条×约1KiB，单记录扫描约19.5MiB；未测实机延迟。
  影响：成本随全库而非当前备注增长，延长写锁持有。修复：目标Key定点读取历史版本，按冲突ID取因果决定并安装id索引，保留256版本/4096因果上限、原哈希和同一事务。单条编辑仅验证该Key；全局导出/导入仍保留严格全库校验，这一失败边界调整必须明示并测试。

## 专家报告索引

- [正确性](handoff/correctness/correctness.md)：七面检查无确证发现，抽样范围已列档。
- [安全](handoff/security/security.md)：一项明文传输问题，供应链漏洞库审计未完成，partial。
- [健壮性](handoff/reliability/reliability.md)：一项ignored图形回归的执行缺口，非产品失败断言。
- [可维护性](handoff/maintainability/maintainability.md)：重复DDL与两项具体耦合问题，均需规划实施。
- [性能失败说明](handoff/perf/perf.md)：原专家和唯一重试失败；仅保留部分静态结论与限制。

## 可直接修

[可直接修] 无。六项均保留plan分类；用户已另行授权采用最优方案实施，并不因此把设计判断改标direct。

## 需方案

[需方案]

- SEC-A2BD8：HTTPS传输策略、数值回环例外及旧配置可编辑恢复。
- REL-A1CD1：专用Windows交互桌面回归入口、超时与失败退出码。
- MNT-D3041：单一DDL职责和事务内复用。
- MNT-81698：按跟进、导入、备份划分窄host接口，保持生命周期。
- MNT-F164C：独立记录领域类型、存储迁移职责归位。
- PRF-15E29：按Key和冲突ID读取，说明局部校验边界，验证索引和因果语义。

## 测试证据

1. `cargo test` — failed。正确性、安全、健壮性专家首次直接运行均在依赖编译阶段因PATH未装载cl.exe退出，测试本体未运行。该记录不是机器未安装MSVC的证明。
2. `call msvc-env.cmd && cargo test` — failed，主编加载已有MSVC 14.44和SDK后编译成功，运行695项：487 passed、189 failed、19 ignored，退出101。完整输出为[test-before.log](test-before.log)。大量用例在创建临时目录时返回os error5，另有注册表、快捷方式及互斥体访问拒绝和后续断言失败；未诊断的权限问题不能全部归因为源码问题，也不能将失败改为通过。权限修复未执行。
3. 性能、可维护性专家 `cargo test` — not-run：严格限制只写handoff，避免额外构建产物和并发运行；不冒用别人的结果。
4. ignored WebDAV绘制输入测试 — not-run；未验证Windows图形会话与隔离权限，不能用普通cargo test替代。
5. 性能p50/p95、CPU/RSS、真实账号或外部WebDAV传输 — not-run；没有接触真实账户或外部服务。本报告性能结论明确为静态成本分析。

## 系统性问题、关系与修复顺序

数据层的共享职责存在两种不同问题：表结构重复与领域模型反向依赖；单条编辑还复用了全库导出操作。它们并非同一根因，但修改范围重叠，安排同一数据实施者，先固定DDL和领域类型，再优化定点读取并运行同步因果回归。MNT-D3041与PRF-15E29明确same-file；其余真实关系写入verdict.relations，不杜撰共享根因。WebDAV安全与回归入口分别属于传输策略和验证机制，关联而不合并。

建议先处理SEC-A2BD8及REL-A1CD1，避免安全修改缺少失败保护；数据组并行处理同文件问题；维护性UI边界单独批次、保持行为，避免与WebDAV文件共同写入。无critical/high，不为顺序夸大级别。当前所有deferred为空；可维护性报告提到正确性/健壮性是未来验证建议，不是未收集的新增转交发现。打包多文件发布一致性曾有候选讨论，但无正式候选ID与故障复现，未混入本次确认finding。

## 缺口与交付状态

性能专家未完成正式交付、安全供应链部分未完成，coverage.complete=false，不应发布本次为完整默认latest。大单元均有抽样，不能写全量已读；测试存在实际失败，无法宣称整项目回归通过。工作区已有未提交改动应原样保留，任何后续修复只针对本次分配文件。版本当前0.5.0；仅审查不升版，修复后的MINOR/PATCH和验证缺口将在单独实施交付记录中重新评估。本报告是修复前裁决，不把待执行计划写成已修复。

