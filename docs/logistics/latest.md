# DSH Logistics 全项目审查报告

## 一句话结论

本次按冻结范围对 105 个文件、5 个审查单元执行 correctness、security、reliability、maintainability、perf 五维审查。最终裁决保留 4 条有定位证据的中风险问题；`maintainability` 与 `perf` 的唯一重试没有形成可验证的新交付，因此最终覆盖不完整，不能视为完整审查或质量通过。`cargo test` 在 `vswhom-sys` 依赖构建阶段因环境缺少 MSVC `cl.exe` 中断，项目测试没有进入编译/执行。SEC-64573 只是条件型供应链风险，没有证据表明当前制品已经被恶意篡改。

## 覆盖情况

范围基线来自 scope.json：Git `main`、HEAD `f02f10f`，105 个纳入文件、5 个单元、56,389 行，测试命令为 `cargo test`。本报告以当前 verdict.json 为覆盖事实源：`received=[correctness, security, reliability, maintainability]`、`missing=[]`、`invalid=[perf]`、`failed=[maintainability]`、`partial=[correctness, security, reliability]`、`complete=false`。因此虽然五份 handoff 文件都存在，perf 仍按无效交付处理，maintainability 的重试失败也没有被表述为成功；审查覆盖不完整。

| 单元 | 范围 | correctness | security | reliability | maintainability | perf |
|---|---|---|---|---|---|---|
| u01 | `src`（98 文件） | sampled（31） | sampled（34） | sampled（37） | sampled（31，旧有效交付） | sampled（31，旧有效交付） |
| u02 | 根目录 | reviewed（2/2） | reviewed（2/2） | reviewed（2/2） | reviewed（2/2，旧有效交付） | reviewed（2/2，旧有效交付） |
| u03 | `packaging` | reviewed（2/2） | reviewed（2/2） | reviewed（2/2） | reviewed（2/2，旧有效交付） | reviewed（2/2，旧有效交付） |
| u04 | `scripts` | reviewed（2/2） | reviewed（2/2） | reviewed（2/2） | reviewed（2/2，旧有效交付） | reviewed（2/2，旧有效交付） |
| u05 | `.github` | reviewed（1/1） | reviewed（1/1） | reviewed（1/1） | reviewed（1/1，旧有效交付） | reviewed（1/1，旧有效交付） |

u01 的 98 个源码文件均做过跨文件模式扫描，但各专家实际全文阅读只有 31–37 个，不能表述为逐文件全读；u02–u05 文件数很少，按专家清单全部阅读。maintainability/perf 的覆盖清单来自此前有效 handoff，重试失败本身已记录，不能作为新一轮覆盖证明。

## 发现

- [medium] [u05] [plan] SEC-64573 — 发布流程使用未固定版本的第三方打包工具，分发源被控制时可能影响下载用户。
简述：主分支发布流程安装未固定版本的第三方打包工具；若其分发被篡改，可能把恶意程序交付给下载用户。
详细问题：Chocolatey 安装器可能在构建 runner 中执行未经审阅的新版本或被污染脚本。
位置：`.github/workflows/release.yml:67` · 证据：第 67 行执行 `choco install innosetup --no-progress -y`；83–87 行随后构建打包，120–164 行生成并上传同一任务的产物与 manifest，197–229 行由 publish job 按同源 manifest/hash 校验，238–262 行发布。若包或脚本被控制，产物和同源 manifest 可同时被改写；这只能证明存在条件型路径，没有当前发行物被篡改证据。
影响：下载并运行发布程序的用户可能收到被污染的安装包或可执行文件；现有 hash 不能独立证明构建工具来源可信。 · 修复：固定经审查的版本和可信来源，校验签名/摘要并在发布任务独立验证绑定提交和工作流身份的 provenance，补不匹配时拒绝发布的负向测试。

- [medium] [u01] [plan] REL-8BAA3 — 日志线程退出时可能无上限等待，积压任务会让程序关闭延迟。
简述：退出时日志线程会同步排空队列并等待数据库操作结束，较大的待处理任务可能让程序关闭长时间卡住。
详细问题：停止命令排在已有任务之后，线程 join 继续等待所有前序数据库操作或 Task。
位置：`src/log_archive.rs:300` · 证据：Drop 在 300–312 行阻塞发送 `Stop` 并调用无超时 `join()`；队列容量为 2048（317），worker 在 439–507 行按序同步执行写入、维护或 Task，任务调用链在 368–379 行等待结果；`src/ui.rs:630–633` 在事件循环结束后直接 drop Worker。3 秒 busy timeout 只限制部分锁等待，不限制整个队列或任务耗时。
影响：用户请求退出后 UI 主流程可能持续等待，进程迟迟不结束且没有可观察的最大等待时间。 · 修复：定义有界关闭协议，区分必须落盘和可取消任务，在 deadline 内排空写入；超时记录未完成状态并补阻塞 Task 的 deadline 测试及正常 Append 排空测试。

- [medium] [u01] [plan] MNT-1F9D5 — claims/import 视图与主窗口协调层互相依赖，修改交互时会扩大联动面。
简述：中奖跟进弹窗的展示层与主窗口协调层互相引用，调整交互时需要同时协调两侧接口。
详细问题：协调层和叶视图不能沿单一方向独立演进。
位置：`src/ui_feature_host.rs:3` · 证据：该文件导入 `claims`/`import`，并在 437、441 行调用 `claims::open`、`import::preview`；反向边见 `src/ui_claims.rs:5` 对 `feature_host::ClaimsHost` 的导入。主窗口创建 Host 打开跟进视图，视图再依靠 Host 完成协调。
影响：调整弹窗状态、输入或保存流程时需同步修改两侧接口，增加独立测试难度。 · 修复：把共享操作抽到双方依赖的中立窄接口，由上层组合 Host 与视图，保持 claims/import 的错误、取消、保存行为并补回归测试。

- [medium] [u01] [plan] MNT-4C9B1 — Config 与 settings 互相依赖，配置规则和设置表单无法单向独立演进。
简述：配置模型反向依赖设置表单元数据，配置校验与设置定义无法沿单一方向独立演进。
详细问题：配置级规则与表单实现形成双向耦合。
位置：`src/model.rs:229` · 证据：229–230 行的 `Config::validate` 读取 `settings::THEME_OPTIONS` 并调用 `settings::validate_accent`；反向边见 `src/settings.rs:4` 导入 `model::Config`，并在 179–184、215–241 行用于设置值转换和草稿构造。
影响：主题、accent 或字段变化需要联动修改模型与设置模块，降低复用和独立测试能力。 · 修复：把纯规则和共享选项下沉到中立低层模块，让 model/settings 共同依赖，并验证旧配置、有效/无效输入及错误契约。

## 可直接修

分类标记：[可直接修] 无。四条最终 finding 全部是 `plan`，不存在可以在不作设计判断的情况下直接机械修改的项目。

## 需方案

分类标记：[需方案] SEC-64573 需要发行供应链与 provenance 方案；REL-8BAA3 需要明确关闭时持久化、取消和错误可见性；MNT-1F9D5/MNT-4C9B1 需要模块边界设计与行为保持；均应在方案评审后实施。

## 性能专家失败与未纳入候选

perf handoff 的唯一重试交付无效，verdict.json 将 `perf` 列为 `coverage.invalid`；其四条内容来自此前有效交付和静态源码核对，故不纳入最终 verdict findings；这不是“没有性能问题”的结论。主编已独立读取对应当前工作树证据：`PRF-44509` 位于 `src/database.rs:438`，涉及 gram 集合和逐项 INSERT；`PRF-105D4` 位于 `src/log_db.rs:277`，短词回退 `instr` 且 read_page 先 count 再取页；`PRF-43910` 位于 `src/database.rs:542`，候选循环内重复查询 sqlite_master 并逐表删除；`PRF-ED1C4` 位于 `src/log_db.rs:456`，容量事务内重复 optimize 和测量。这些都是静态复杂度候选，未运行 benchmark、query plan、GPUI profiler 或 heap snapshot，因此列入 verdict.dropped，不宣称实测成立。它们未与四条最终 finding 混合，后续若要修复必须先补基准和阈值。

## 测试证据

唯一 scope 测试命令为 `cargo test`。专家保留的实际执行记录显示，`vswhom-sys` 依赖构建时 `cc-rs` 找不到 MSVC `cl.exe`，命令在项目测试编译/执行之前退出。它不是项目测试断言失败，也不是通过；应在具备 MSVC C++ 工具链的 Windows 环境补跑并保存完整输出。`Cargo.lock` 不在正式 scope 单元中，依赖版本和漏洞未完整核实。

## 覆盖缺口与工作区状态

当前工作树在主编读取时已有多项源码和文档未提交修改，包括 `src/log_archive.rs`、`src/log_db.rs` 等；本轮只读项目源码，没有修改它们，也无法仅凭状态判断改动作者。scope 创建时基线仍是 HEAD `f02f10f`，所以后续合并或修复前应重新对照基线。交接中提到的 `Row.request_template` 与 `src/log_db.rs:106` decode 初始化疑似不一致，当前工作树确实可见 `Row` 有 `request_template` 字段而 `decode` 片段未初始化；责任和 ETA 未确认，本报告不把它冒充为本轮 logistics finding，也不擅自修改源码。

## 修复建议顺序与跨单元问题

1. 先评估 SEC-64573，固定 Inno Setup 来源并独立验证 artifact provenance；负向测试应证明不可信版本或证明会阻止发布。
2. 评估 REL-8BAA3 的有界退出协议，先明确必须落盘日志与可取消任务，再决定 shutdown deadline。
3. 处理 MNT-4C9B1、MNT-1F9D5 的模块边界，保持配置、设置、claims/import 的既有行为。
4. 单独补性能基准后再处理四条 dropped 候选；`database.rs` 的两个候选和 `log_db.rs` 的两个候选是不同路径，不应合并。

跨单元影响主要是 u05 发布工作流对最终交付物的信任边界；其余最终 finding 位于 u01。没有 handoff 提供需要跨专家转交的 deferred 项，`deferred=[]`。关系图由 CLI 生成；由于性能候选被 dropped，最终 verdict 只保留 4 个节点，没有虚构跨 finding relation。

## 专家报告索引

- correctness（partial）：`handoff/correctness/correctness.md`，未发现有证据的正确性 finding，但 u01 为 sampled。
- security（partial）：`handoff/security/security.md`，保留 SEC-64573 条件型供应链风险。
- reliability（partial）：`handoff/reliability/reliability.md`，保留 REL-8BAA3 关闭等待风险。
- maintainability（failed，保留旧有效 handoff）：`handoff/maintainability/maintainability.md`，两条耦合问题经主编独立复核。
- perf（failed，四条旧候选 dropped）：`handoff/perf/perf.md`，静态性能候选未纳入最终 findings。

机器材料为 `packet.md`，结构化收集记录为 `handoffs.json`。最终裁决文件为 `verdict.json`，CLI 校验通过但明确 warning：覆盖不完整，不能表述为完整审查或通过。