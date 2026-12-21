# `/logi` 全项目审查报告

## 一句话结论

本次审查确认 **5 项计划型发现（3 项 medium、2 项 low）**，没有证据支持 critical/high 或已被利用的安全事件；这不是“安全完整通过”，因为安全专家为 partial，依赖已知漏洞状态未做在线数据库核验，且项目测试未进入测试用例阶段。

## 范围与覆盖情况

审查以项目范围文件 [scope.json](<D:/miniscale/Documents/bili-lottery-desktop/.logistics/runs/20261221-000923-e8282b-master/scope.json>) 为准：mode=project，覆盖 104 个纳入审查的文件、5 个单元、54,981 行和 18 个核心路径；分支为 `main`，HEAD 为 `f031175`。这是全项目范围审查，不是最近提交的 diff 审查。审查开始时工作树已 dirty，存在用户已有的 11 个修改文件；本次没有覆盖这些修改，也没有修改应用源码、版本文件或发布配置。

| 单元 | correctness | security | reliability | maintainability | perf |
|---|---|---|---|---|---|
| u01 `src` | sampled(30) | sampled(30) | sampled(43) | sampled(30) | sampled(32) |
| u02 `root` | reviewed(2) | reviewed(2) | reviewed(2) | reviewed(2) | reviewed(2) |
| u03 `packaging` | reviewed(2) | reviewed(2) | reviewed(2) | reviewed(2) | reviewed(2) |
| u04 `.github` | reviewed(1) | reviewed(1) | reviewed(1) | reviewed(1) | reviewed(1) |
| u05 `scripts` | reviewed(1) | reviewed(1) | reviewed(1) | reviewed(1) | reviewed(1) |

`u01` 是保守抽样：不能表述为 98 个文件逐行审读。正确性专家将首版不可核实的 43 改为可核实的 30 个实读文件；可维护性专家说明多数文件只读开头 60–100 行及具体发现行，性能专家核实了 32 个关键片段，其余路径只做模式扫描。u02–u05 按交接记录全读。五位专家均列出全部 18 个核心路径。

## 发现

- [medium] [u01] [plan] [COR-96CE9](#COR-96CE9) — 红包接口返回异常关注条件时，程序可能仍尝试参与。
  详细问题：红包 need_follow 异常值在常见类型分支被当作无需关注 · 简述：红包返回无法识别的关注条件时，助手可能仍发起参与，而不是安全跳过。
  位置：[src/policy.rs:101](<D:/miniscale/Documents/bili-lottery-desktop/src/policy.rs#L101>) · 证据：`rp_type` 0..3 的分支先通过；严格的 no_follow 检查只覆盖类型 4。对 `need_follow=2`（或其他不可识别值）推导为 false，`api.rs:130` 的数值解析对不可解析值回落为 0；引擎把 false 当作无需关注后继续参与。
  影响：未知资格条件可能跳过关系/关注核验并发起参与尝试；服务端仍可能拒绝，尚未证明付费、绕过服务端或造成实际平台影响。修复：统一显式解析 bool/0/1/"0"/"1"，对 null、其他数字和其他类型采取 UnsafeData/保守拒绝；保留类型 4 约束，补齐 0..3/5 的合法与异常回归测试。

- [medium] [u04] [plan] [SEC-D1C76](#SEC-D1C76) — 具有发布权限的工作流依赖可移动的 GitHub Action 标签。
  详细问题：具有发布权限的工作流依赖可变 GitHub Action 标签 · 简述：发布流水线使用可移动的第三方 action 标签，并拥有直接发布权限；若上游标签或 action 被攻陷，可能影响正式发布物。
  位置：[.github/workflows/release.yml:26](<D:/miniscale/Documents/bili-lottery-desktop/.github/workflows/release.yml#L26>) · 证据：工作流级 `contents: write`，并使用 `actions/checkout@v4`、`dtolnay/rust-toolchain@stable`、`actions/cache@v4`、`actions/upload-artifact@v4`；发布阶段将 `github.token` 注入 `GH_TOKEN` 并执行 release upload/edit/create。
  影响：若可信 action 标签被上游供应链攻击者重指向，恶意代码可在发布 runner 运行并影响 Release 资产；没有证据表明已被利用，也没有证据表明任意外部用户可直接触发该路径。修复：核验并固定所有 action 的完整官方 SHA；拆分只读构建 job 与发布 job，后者才保留必要权限；对产物版本/哈希交接做验证。GitHub Actions 不支持把 workflow-level 权限收窄到某一个 step。

- [medium] [u01] [plan] [PRF-80772](#PRF-80772) — 历史清理逐 key 删除同步行，而相关表缺少按 key 的索引。
  详细问题：历史维护逐个按 key 删除同步行，但相关表没有 key 索引 · 简述：大批量历史清理会反复扫描同步表，维护事务可能随共同规模显著变慢。
  位置：[src/database.rs:540](<D:/miniscale/Documents/bili-lottery-desktop/src/database.rs#L540>) · 证据：候选记录循环分别执行 `DELETE ... WHERE key=?`；[src/database_sync.rs:73](<D:/miniscale/Documents/bili-lottery-desktop/src/database_sync.rs#L73>) 附近的 `sync_variants` 主键为 `(domain,key,hash)`，key 不是最左前缀，`sync_conflicts` 仅以 id 为主键。主编独立内存 SQLite 复核（每表 6,000 行）得到两个 DELETE 均为 `SCAN`，逐 key 清理 3.3748s；新增单列 key 索引后均为 `SEARCH`，耗时 0.0797s，约 42.3 倍对照差异。
  影响：候选数 C、变体数 V 和冲突数 F 同时较大时，清理工作可接近 O(C×(V+F))，延长维护事务锁持有并造成卡顿；这只是结构级 SQL 隔离测量，不是用户库、磁盘/WAL、GUI 或端到端速度保证。修复：结合迁移和查询分布评估 key 索引/键序，或改为批量删除；用 6,000、20,000 及接近上限的代表性库验证 EXPLAIN、耗时和同步保留语义。

- [low] [u01] [plan] [MNT-FB59F](#MNT-FB59F) — 本地保存和同步导入重复维护跟进备注的同一套校验规则。
  详细问题：跟进备注的长度与单行校验在本地保存和同步导入中重复实现 · 简述：两条入口当前等价，但未来只改一处会造成行为漂移。
  位置：[src/database_sync.rs:28](<D:/miniscale/Documents/bili-lottery-desktop/src/database_sync.rs#L28>) · 证据：[src/database_claims.rs:53](<D:/miniscale/Documents/bili-lottery-desktop/src/database_claims.rs#L53>) 使用 `chars().nth(200).is_none()` 并拒绝控制字符及 U+2028/U+2029；同步入口独立使用 `chars().count() <= 200` 和同一拒绝集。
  影响：当前未证明已有用户数据损失；未来调整长度或字符规则时，漏改一处会使本地保存和跨设备导入边界不一致。修复：保留 200 个 Unicode 标量和单行边界，抽取共享内部校验函数并让两个入口共用；补 199/200/201 及控制字符边界测试。

- [low] [u03] [plan] [MNT-2E36B](#MNT-2E36B) — 本地打包脚本和发布工作流各自解析 Cargo package 版本。
  详细问题：打包脚本与发布工作流重复维护 Cargo package 版本解析规则 · 简述：当前三段稳定版本规则一致，但格式变化需要同时维护两处。
  位置：[packaging/package.ps1:52](<D:/miniscale/Documents/bili-lottery-desktop/packaging/package.ps1#L52>) · 证据：打包脚本和 [release.yml:47](<D:/miniscale/Documents/bili-lottery-desktop/.github/workflows/release.yml#L47>) 都读取 `[package]` 并以相同三段数字正则提取版本。
  影响：当前支持的三段稳定版本下没有证明现有打包已坏；以后解析策略变化若只改一个入口，可能造成本地包、CI tag 和资产版本不一致。修复：评估由 Cargo 唯一来源导出可被 PowerShell 与 CI 共同调用的版本接口，保留失败处理，并验证 EXE、包名、tag 和资产一致。

## 专家报告索引

- [correctness.md](<D:/miniscale/Documents/bili-lottery-desktop/.logistics/runs/20261221-000923-e8282b-master/handoff/correctness/correctness.md>)：正确性完成，保留 1 项 logic 计划发现；`cargo test` 因当前环境找不到 `cl.exe` 在测试编译前失败。
- [security.md](<D:/miniscale/Documents/bili-lottery-desktop/.logistics/runs/20261221-000923-e8282b-master/handoff/security/security.md>)：安全 partial，保留 1 项供应链发现；未做在线依赖漏洞数据库审计。
- [reliability.md](<D:/miniscale/Documents/bili-lottery-desktop/.logistics/runs/20261221-000923-e8282b-master/handoff/reliability/reliability.md>)：健壮性完成，未达到新增发现证据门槛。
- [maintainability.md](<D:/miniscale/Documents/bili-lottery-desktop/.logistics/runs/20261221-000923-e8282b-master/handoff/maintainability/maintainability.md>)：可维护性完成，保留 2 项低严重度计划发现。
- [perf.md](<D:/miniscale/Documents/bili-lottery-desktop/.logistics/runs/20261221-000923-e8282b-master/handoff/perf/perf.md>)：性能完成，保留 1 项数据访问计划发现及结构级 SQL 对照限制。

## 可直接修 [可直接修]

本次没有 `direct` 发现（0 项）。上述项目均为 `plan`，不是已实施修复，也不是已修复结论。

## 需方案 [需方案]

- **COR-96CE9**：先把异常 `need_follow` 转为保守拒绝，再补资格分支和引擎调用回归。
- **SEC-D1C76**：先加固发布供应链和权限边界，再在受控仓库验证 workflow。
- **PRF-80772**：核对真实 schema/迁移与查询分布后选择索引或批量删除，并以代表性数据库复测。
- **MNT-FB59F**：抽取备注规则的单一实现，保持现有接受边界不变。
- **MNT-2E36B**：消除 u03/u04 的版本解析多头维护，验证本地与 CI 产物版本一致。

## 覆盖缺口

没有 missing/invalid/failed 的专家交接，但 coverage.complete=false，因为 security 是 partial：没有在线漏洞数据库审计，依赖已知漏洞状态未知。源码 [u01](<D:/miniscale/Documents/bili-lottery-desktop/src>) 为抽样而非 98 个文件逐行全读；COR-96CE9 是静态确定性推导而非实际平台请求；SQL 对照是内存隔离实验而非真实用户库或 GUI 端到端测量。安装包、签名、发布 workflow、受控 GitHub Actions 和在线依赖审计均未运行，不能将覆盖写成完整或安全通过。

## 测试证据

按 scope 要求实际运行的唯一项目测试命令是 `cargo test`，结果为 **failed，退出码 101**：构建 `vswhom-sys v0.1.3` 的 build script 报 `ToolNotFound: failed to find tool "cl.exe"`，当前环境 `VCINSTALLDIR=None`、`VCToolsVersion=None`。因此没有执行任何项目测试用例；这不是“测试用例失败”，也不是通过。没有安装或更改工具链。

主编另做的内存 SQLite 验证 **passed** 仅表示结构级查询计划和隔离耗时对照：无索引时两条 DELETE 为 SCAN，加索引后为 SEARCH，余行均为 0。它不代表应用、真实用户数据库、GUI、安装包或发布 workflow 已通过。安装包构建、GUI/端到端验证、受控 GitHub Actions 验证和在线依赖漏洞审计均 **not-run**。

## 跨单元与关系

已确认两组 `same-file` 关系，但不是同根问题：

1. **PRF-80772 ↔ MNT-FB59F**：两项都涉及 [src/database_sync.rs](<D:/miniscale/Documents/bili-lottery-desktop/src/database_sync.rs>)，一项是同步表 schema/删除访问路径，一项是备注校验重复；应协调同一文件的编辑窗口，但不能合并根因。
2. **SEC-D1C76 ↔ MNT-2E36B**：两项都涉及 [release.yml](<D:/miniscale/Documents/bili-lottery-desktop/.github/workflows/release.yml>)，一项是 action/权限供应链，一项是版本解析耦合；安全加固优先，维护问题单独低优先批次。

跨 u03/u04 的版本解析重复是已证实的系统性维护风险；不能把 SEC-D1C76 与 MNT-2E36B 说成同根，也没有证据据此泛化出其他鉴权或注入缺口。

## 修复顺序与限制

没有 critical/high，因此建议顺序为：先处理 COR-96CE9 的保守参与规则与 SEC-D1C76 的发布加固；随后在真实代表性库上验证 PRF-80772；最后协调同文件的 MNT-FB59F 和 MNT-2E36B 低优先重构。修复前应先让 MSVC `cl.exe` 在当前环境可用并重新运行 `cargo test`，不能用当前环境失败替代回归验证。

所有专家 `deferred` 均为空，没有跨专家转交项。首轮格式不合格交接均各只返工一次；父编者仅对安全 Markdown 做纯格式整理，没有改变其结论。合同校验只说明产物结构可被机器读取，不是质量、安全或覆盖完整性证明。

本次未改源码、版本或版本评估记录，未构建/签名/发布安装包；裁决 CLI 已按 contract 校验结果生成 [latest.md](<D:/miniscale/Documents/bili-lottery-desktop/docs/logistics/latest.md>)，但这不代表覆盖完整或项目通过。由于安全 partial、覆盖为 sampled 且测试阻塞，不能把本次审查描述为完整或通过；版本规则下不触发升版，发布仍需另行完成构建、清单和安装包验证。

关系图已由裁决 CLI 在 contract 校验成功后生成：[graph.html](<D:/miniscale/Documents/bili-lottery-desktop/.logistics/runs/20261221-000923-e8282b-master/graph.html>)。
