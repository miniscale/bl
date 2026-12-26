# 版本评估记录

## 2026-12-26：系统、桌面与数据维护（0.23.0 → 0.24.0）

- MINOR：启动耗时、健康日报、账号状态、迷你窗、全局热键、显示方案增强、旧图片清理、数据库预演、备份验证和数据目录迁移与回退。默认不注册热键、不切换数据目录；保留原目录，回退不合并。迁移后需重新登录。无依赖升级、无新增主库格式。
- 以已推送的 `596ee58` 为基线在独立工作树组装本版。`cargo update -p bili-lottery-desktop --offline` 仅修改锁文件本包，锁定元数据、清单、日志首项和 README 一致。共享工作区并行的 0.24.1、房间和勋章等变更未纳入本次提交，未将其测试结果算作本版通过。
- 过程：共享树一度因缺少并行子模块及 Rust 2021 语法问题不能编译。隔离开发时目录检查缺少返回值，补齐后 `cmd /d /c "call .\msvc-env.cmd && cargo check --locked"` 通过；`.\build.cmd --test` 995 项中 965 通过、0 失败、30 忽略（56.40 秒）。另用 `cargo test --locked -- hidden_room_batch_selection native_registration_conflict_release_and_pending_cancellation --ignored --test-threads=1` 补跑 2 项通过，涵盖 14 个工具页签及系统热键的注册冲突与释放。新增模块格式、`git diff --check` 通过。仍有编译警告。
- 仅用临时数据演练迁移、回退、异常标记、清理保护及备份验证。未操作真实账号或用户账本，未进行多屏 DPI 人工验收、8/24 小时长测、Release 构建、清单、签名、安装或发布。版本号不代表发布已验收。
- 前版推送补记：本地远端跟踪分支的 reflog 记录 `dc4a71b` 和 `596ee58` 两次 `update by push`，后者为前一项记录中 `872ae6d` 修订后的提交；保留原失败记录。

## 2026-12-26：数据分析与使用体验（0.22.0 → 0.23.0）

- MINOR：新增本机参与与跳过分析、日历和账号汇总、周期报表、中奖奖品台账、通知历史持久化、全局搜索及工作台布局设置。通知历史采用按账号隔离的本地文件，仅保存固定类别、时间和已读状态；旧配置与数据库结构保持兼容。
- 验证：`cmd /d /c "call .\msvc-env.cmd && cargo check --locked"` 通过；`.\build.cmd --test` 通过，967 项中 938 通过、0 失败、29 忽略（183.11 秒）；`git diff --check` 通过。构建输出含既有及新增测试代码的编译警告，未阻断构建。
- 范围与待验：新增模块单测包含日期边界、旧库读取、CSV 分类、奖品状态、搜索过期结果和通知历史白名单；未执行完整桌面人工验收、真实数据目录迁移演练或发布构建。未触碰其他并行改动，须以本次提交文件清单为准。
- 版本与发布：Cargo.toml、Cargo.lock 本包版本、CHANGELOG 首标题及 README 当前版本示例同步至 `0.23.0`，未更新依赖。已提交 872ae6d；推送两次均因 GitHub HTTPS 连接失败（连接重置/无法连接）未完成，网络恢复后需推送 feature/desktop-022-024。不创建标签或发布安装包。

## 2026-12-26：性能与稳定性（0.21.1 → 0.22.0）

- MINOR：新增自适应刷新、智能缓存、极简挂机、内存增长趋势、进程告警、长测对比、连接健康、离线恢复、唤醒检查及异常退出摘要。保留已有配置与数据库格式，仅启用已有 Windows 绑定的 WinSock 功能；`cargo update -p bili-lottery-desktop --offline` 只更新锁文件中本包版本。
- 升版后按项目环境执行 `cargo check --locked` 成功（11 条警告）；`.\build.cmd --test` 为 924 通过、0 失败、29 忽略，另跑 `hidden_room_batch_selection -- --ignored --test-threads=1` 通过 1 项，预览绘制六页签、检查极简模式与缓存。包含模拟时间跳变、恢复门禁、断线计数、三小时样本缺口、阈值冷却、基线读写和退出标记测试。`git diff --check` 通过。
- 待验：未使用真实账号、强杀应用或切换物理网络，未进行休眠唤醒和 8/24 小时连续实机对照，不能断言资源降幅。按用户要求在独立开发分支提交推送；不推送触发自动发布的 main，不打标签，未验收 Release 与安装包。

## 2026-12-26：兼容性与同步可靠性修复（0.21.0 → 0.21.1）

- 分类：PATCH。修复房间状态别名匹配受配置顺序影响、历史分页总数/重复请求/过期结果处理、旧数据库缺少房间与勋章附表时的兼容、备份和历史导出目标保护、WebDAV 发布前冲突预检及同哈希清单缺失对象补传，并修正取关诊断名称。未改依赖。
- 修复前与集成期：`.\build.cmd --test` 修复前为 878 通过、0 失败、28 忽略。集成期间出现恢复接口尚未交付（E0599）、测试程序链接失败（LNK1104）和通知字段私有访问（E0616）；接口和访问方式已补齐，等占用进程退出后重新验证。
- 版本同步：Cargo.toml、Cargo.lock 本包记录、CHANGELOG 首标题和 README 当前版本示例同步至 `0.21.1`，未升级依赖。同批补入自动弹幕按主播每日预占、恢复期间阻止新任务并重新加载偏好、旧账号通知失效、计划提醒与筛选计数修复，不再重复升版。
- 最终补验：加载 MSVC 环境后 `cargo check --locked` 成功（11 项警告）；`.\build.cmd --test` 成功（测试构建 4 项警告），937 项中 **908 通过、0 失败、29 忽略**。`git diff --check` 通过。验证前后比对 src 下在册及非忽略未跟踪源码、Cargo 清单、锁文件与更新日志的内容，未见变化。
- 单项补验：`cargo test --locked hidden_restore_drains_save_without_starting_work_and_reloads_medal_preferences -- --ignored --test-threads=1` 通过 1 项，验证 Windows 隐窗恢复时旧保存收尾、阻止新工作与偏好重载。该项属于前述 29 项，另 28 项未在本次最终补验中运行。
- 仍待验：真实账号、外部 WebDAV 服务、断电与权限故障、长时间桌面交互、Release 构建与安装包验收；未提交、打标签或发布。

## 2026-12-26：运行工具功能扩展（0.20.2 → 0.21.0）

- 分类：MINOR。当前批次实现资源采样与诊断导出、8/24 小时长测记录、每周自动监控与天选提醒、本机统计维护快照、显示配置方案，以及低资源模式的展示刷新节流；兼容既有配置与数据。版本按新增用户可用功能从 `0.20.2` 升至 `0.21.0`，没有修改依赖。
- 文档：新增 [运行工具说明](runtime-tools.md)，README 与文档索引增加入口。按源码校正文档：低资源模式对待参与/正在参与页以外的前台展示快照设置至少 3 秒间隔、通知后台至少 10 秒间隔，实际取设置值与该下限的较大值；不改变约 5 秒资源采样节奏。长测 elapsed_seconds 每轮从开始时计时。日志缓存计费字节受 10,000 条及 8 MiB 预算约束，计入行文本、响应正文 JSON 文本和请求模板，不是堆占用测量。
- 升版前后分别运行 `.\build.cmd --test`，两次均退出 0，906 项中 **878 通过、0 失败、28 忽略**（分别用时 57.31 秒、82.36 秒）。测试构建有 4 项警告。升版后复测曾等待构建目录锁，随后正常完成，内置日志版本匹配用例通过。版本依据为 `cmd /d /c "call .\msvc-env.cmd && cargo metadata --locked --no-deps --format-version 1"` 返回本包 `0.21.0`；`git diff --check` 通过。
- 据构建协作者补验记录，0.21.0 曾遇到链接错误 LNK1104，重试后默认套件 878 通过、0 失败、28 忽略。单独运行 `hidden_room_batch_selection` 通过 1 项。Windows 进程指标读取与模拟长测截止时间测试均通过；模拟截止不等同于实际连续挂机。
- 版本同步：`Cargo.toml`、`Cargo.lock` 本包记录、`CHANGELOG.md` 首个版本标题及 README 当前版本示例均为 `0.21.0`；未更新其他锁定依赖。十项工作区功能源码由其实现者提供；本记录只陈述源码核对和全套测试结果，不声称已做人工桌面验收。
- 待验与发布边界：8 小时/24 小时实机长测、真实桌面交互与通知、Release 构建、Windows 清单、安装包构建及安装验证均未执行；没有发布、提交或创建标签。源码升版不表示这些验收已完成。


### 运行工具集成补验（源码 0.21.1，同批不再升版）

- 同一快照复测（0.21.1）：测试前后对 src 下受版本控制及未忽略的新增文件，以及 Cargo.toml、Cargo.lock、build.rs、CHANGELOG.md 共 111 个文件做 SHA-256 对比，差异为 0。`cargo metadata --locked --no-deps --format-version 1` 确认版本。经项目 MSVC 环境运行 `cargo check --locked` 通过（11 条警告）；`.\build.cmd --test` 908 通过、0 失败、29 忽略（213.85 秒）。另跑 `cargo test --locked hidden_room_batch_selection -- --ignored --test-threads=1` 通过 1 项，覆盖预览窗口四页签绘制与房间行缓存复用/失效。此轮仅补验，不再升版；未做 8/24 小时连续实机对照，不推断 CPU 或内存降幅。

- 后续复核：通知队列并行修改期间先后出现 E0616、E0502，保留此前失败证据。源码 0.21.1 重新执行 `cmd /d /c "call .\msvc-env.cmd && cargo check --locked"` 成功（有警告），`hidden_room_batch_selection` 单独通过 1 项（含四个工具页签预览绘制和缓存失效）；`.\build.cmd --test`：test result: ok. 908 passed; 0 failed; 29 ignored; 0 measured; 0 filtered out; finished in 186.81s。较早一次专项运行 5 项均通过，覆盖旧库提醒计数、恢复暂停、导出防覆盖和两项勋章偏好重试。没有实际执行 8/24 小时实机长测或发布验收。

- 已补充恢复后暂停与旧统计清除、跟进提醒单次聚合、隔离目录导出防覆盖、预览窗口四页签绘制和房间缓存失效检查。脱敏报告为 TXT，长测为 CSV。
- 过程中测试宏递归、链接占用及并行改动缺少恢复接口一度影响编译；修复接线后默认套件曾出现 899 通过、2 失败、28 忽略。缺表自动补建导致勋章偏好读取失败夹具失效，改为在临时库中模拟正文列不可读，保留原断言。
- 本次命令退出码：cargo check --locked 为 101，专项测试为 0，hidden_room_batch_selection 单独测试为 0，.\build.cmd --test 为 0。默认套件：test result: ok. 906 passed; 0 failed; 28 ignored; 0 measured; 0 filtered out; finished in 175.48s。并行工作区结果不等于其他业务改动均已验收。
- 未运行 8/24 小时连续挂机、真实账号操作或完整人工界面验收，未构建发布包。

## 2026-12-26：跟进编辑按 Esc 返回（0.20.1 → 0.20.2）

- PATCH：允许未改动的跟进编辑按 Esc 返回列表或下层详情，有未保存内容时提示，保存期间保持锁定。源码检查其他弹窗，保留数据库恢复锁定。为避免依赖更新仅手动同步本包锁版本。
- `cargo metadata --locked --no-deps --format-version 1` 与 `git diff --check` 通过。`.\build.cmd --test` 858 通过、2 失败、28 忽略，跟进取消分支测试通过。未逐窗实测键盘焦点、草稿提示及嵌套退出，待桌面复验。
- **发布风险**：数据库恢复与跨文件回滚仍报 Windows 原子替换拒绝访问（错误 5），需检查测试目录权限和占用后复测。未打包发布。

## 2026-12-26：房间批量选择与勋章墙同步（合入 0.20.1）

- PATCH：从 0.20.0 开始检查，期间工作区已升至 0.20.1，同批不再递增。房间批量核验改为按目标查找，重绘不再构建有序房间集合；保存标记后清理隐藏选择。勋章墙只同步数字身份。不改配置、数据格式及监控策略。
- 初次新增测试出现属性宏递归，移至独立测试模块后修正。最终 `.\build.cmd --test` 859 通过、0 失败、28 默认忽略；单独运行 `hidden_room_batch_selection --ignored --nocapture` 1 通过，覆盖下播、筛选、批量勾选及移出分组。Cargo 锁定元数据与日志、README 一致，锁文件仅本包版本变化。
- 待验收：`hidden_viewport_builds_only_visible_items` 两次在详情弹窗无障碍树为空处失败（含 GPUI_A11Y_ACTIVE=1，退出 0xc0000409），保留原断言，需核对 GPUI 可访问性树初始化后复测。未量化整机 CPU、常驻内存和长期挂机表现，未使用真实账号，未构建 Release 或安装包、未发布。

## 2026-12-26：中奖跟进仅限天选（0.20.0 → 0.20.1）

- PATCH：修复红包误入跟进详情入口、列表与计数的问题，保留旧备注及中奖记录。不改同步格式。为避免更新依赖，仅手动同步本包锁版本；`cargo metadata --locked --no-deps --format-version 1`、`git diff --check` 通过。
- 两次 `.\build.cmd --test` 均为 856 通过、2 失败、27 忽略。跟进测试通过，包括混合分页、旧红包备注隔离和拒绝红包编辑。未人工验收桌面界面，未构建发布包或发布。
- **发布风险**：数据库恢复与跨文件回滚两项测试均在 Windows 原子替换时报拒绝访问（错误 5），需排查测试库文件占用及权限后复验。

## 2026-12-26：已开奖旧记录归档补验（当前工作区 0.20.0）

- PATCH 修复已记入 0.19.2，当前同批工作区已升至 0.20.0，不再重复升版。释放构建空间后，回归测试改用项目独立测试目录，补充对账前后重开账本及无名单对照。
- `.\build.cmd --test` 857 通过、0 失败、27 忽略，含七人名单、无开奖时间、跳过原因保留、重复对账与持久化；此前两项恢复错误本轮未复现。`cargo metadata --locked --no-deps`、`git diff --check` 通过。未用用户真实数据库验证，未打包或发布。

## 2026-12-26：页面分组与历史工具收纳（0.19.2 → 0.20.0）

- MINOR：新增五个界面设置子页、可独立展开的历史工具和备份内容快捷入口，调整工作台、记录、勋章墙、账号与日志布局。不改变配置格式。保留工作区已有改动，不代表并行工作已验收。
- Cargo 离线元数据解析同步了本包锁版本，完整解析因缺 accesskit_atspi_common 0.19.1 未完成；`cargo metadata --locked --no-deps --format-version 1` 通过，锁文件无依赖变动。首次编译测试属性递归已修正；`.\build.cmd --test` 重跑编译成功，855 通过、2 失败、27 忽略，新增子页覆盖测试通过。
- 单独运行 6 项隐藏窗口测试均通过：虚拟列表与显示方案、勋章进度切换、最小窗口日志、工作台宽窄与全屏、账号七页与本地 WebDAV、房间历史跳转/分页/导出/清除（开启 room-records-ui-test）。覆盖深浅色、960×640 与字号 18，未逐项人工验收全部子页和真实账号流程。
- **发布风险**：数据库恢复与跨文件回滚测试串行复测仍报 Windows 原子替换拒绝访问（错误 5），需排查文件占用及权限并重新验证恢复和回滚。未构建 Release 或安装包，未发布。

## 2026-12-26：悬浮刷新补查（合入 0.19.2）

- PATCH：同批补齐「最近开播 / 最近下播」汇总行的稳定 ID，不重复升版。已核对项目内 17 处悬浮样式和 2 处悬浮回调，其他位置已有标识。
- `rustfmt --edition 2021 --emit stdout src/ui_room_history.rs` 语法解析、`cargo metadata --locked --no-deps` 和 `git diff --check` 通过。复查 D 盘仅余约 71 MiB，低于已有测试程序约 89 MiB，未重编或运行旧程序充当验证。释放空间后需运行 `./build.cmd --test`，实测汇总行与历史行之间快速移入移出；未构建发布产物。
- 补验：磁盘空间恢复后 `./build.cmd --test` 编译成功，854 通过、27 忽略，数据库恢复及跨文件回滚 2 项仍报 Windows 错误 5。两个隐藏图形测试同进程运行时出现 0xC0000005，按要求分进程复测，详情与历史 13 项、勋章悬浮 1 项均通过。未量测汇总行高亮延迟，同进程崩溃原因未定。

## 2026-12-26：直播间详情左栏悬浮高亮（0.19.1 → 0.19.2）

- PATCH：左侧字段行使用稳定 ID，支持 GPUI 在移入、移出时通知重绘。不改变数据和操作。Cargo 仅同步本包，元数据、日志与 README 一致。
- 同批修复：启动恢复时扫描现有完整/部分获奖日志，将有有效获奖者记录的 found/skipped 项归档为 ended；保留跳过原因，不判定个人输赢。回归用例覆盖7人名单、旧记录持久化、重复对账及无开奖时间。
- 本次定向测试编译被 D 盘空间不足阻断（剩余约 70 MB，`rustc` 报 `no space on device`）；测试尚未运行。`cargo fmt --check` 因现有 WebDAV 文件格式差异未通过；`cargo metadata --locked --no-deps` 与 `git diff --check` 通过。
- `./build.cmd --test` 首次因并发改动引用未声明的 log 编译失败；隔离副本 853 通过、2 失败、27 忽略，两项数据库恢复与回滚串行复测仍报 Windows 错误 5。并发修改后工作区重跑 844 通过、11 失败、27 忽略，备份、勋章、图片缓存等失败待独立复查，不作为发布通过依据。
- 工作区 `room_detail_tests --include-ignored --test-threads=1` 9 项全过，含隐藏窗口点击、滚动、关闭。仍需实机快速跨行及移出对比左右栏高亮；未构建 Release、打包或发布。

## 2026-12-26：安装完成启动错误 740（0.19.0 → 0.19.1）

- PATCH：主程序清单要求管理员权限，完成页用 `runascurrentuser` 继承管理员安装器权限，保留默认勾选与静默跳过。
- Windows MSVC 离线 `cargo metadata --locked`、`git diff --check` 通过，`-VersionOnly` 与日志首项为 0.19.1，Cargo 仅同步本包版本。
- PATH 和打包候选位置未找到 ISCC。未跑 Rust 全套测试、Release 构建或产物清单检查，未打包发布。启动路径尚待实机验收：从普通桌面启动安装器并确认 UAC，核对勾选后无 740 且启动成功，取消勾选和静默安装均不启动。

## 2026-12-26：扩展滚动区内圆角（合入 0.19.0）

- PATCH：补齐勋章墙、抽奖卡片、设置、账号、侧栏和弹窗，沿用同批 MINOR 0.19.0，不重复升版。
- ` .\build.cmd --test` 离线 4 线程编译成功，853 通过，27 忽略；原有备份恢复与跨文件回滚两项仍因 Windows 错误 5 失败。待实机核对不同缩放和主题下滚动边缘，未打包发布。

## 2026-12-26：列表背景内圆角（合入 0.19.0）

- PATCH：在直播间、抽奖记录及日志面板上固定绘制与底色一致的圆角内沿，滚动时行背景和悬停高亮不再呈直角。与工作区 0.18.1 → 0.19.0 的 MINOR 合并，不重复升版。Cargo 元数据、锁文件、日志和 README 示例均为 0.19.0。
- ` .\build.cmd --test`（离线，4 线程）853 通过、2 失败、27 忽略。单线程复测首次遇 E0425，重试编译成功，备份恢复及跨文件回滚仍因 Windows 原子替换拒绝访问（错误 5）失败，需在允许替换的环境复验。界面文件及更新日志差异检查通过。
- 待实机检查不同 DPI、深浅主题下滚动半行和悬停的四角显示；未构建发布包或发布。

## 2026-12-25：验证码拒绝不再触发共享冷却（0.18.0 → 0.18.1）

- PATCH：业务码 -352 保留当前参与拒绝和人工验证提醒，不启动共享冷却；其他限流码和 HTTP 412/429 的保护不变。无配置或数据迁移。
- 验证：`.\build.cmd --test` 854 通过、0 失败、27 忽略。回环测试确认 -352 拒绝参与但共享监控仍可通过请求检查，-412 仍触发共享冷却。Cargo 元数据为 0.18.1，`git diff --check` 通过。
- 未实测真实账号，未构建 Release 或安装包，未发布。并行界面改动不在本次验收范围内。

## 2026-12-25：配置导出防覆盖与高级 JSON 差异确认（0.17.0 → 0.18.0）

- 分类：MINOR。已保存配置重复导出时另存带时间戳及碰撞序号的副本；高级 JSON 应用和退出前保存复用配置差异预览，并在确认时复核草稿、配置基线与运行限制。旧配置格式不变。
- 验证：`rustfmt --edition 2021` 覆盖本次 Rust 修改文件；`git diff --check` 通过；Cargo 元数据显示 `0.18.0`。两次 ` .\build.cmd --test` 均完成编译；最终一轮 851 项通过、2 项失败、27 项忽略。本次导出防覆盖、失败保留旧文件、JSON 草稿/基线复核及导出占用统计用例通过。
- 失败与待测：`database::backups::tests::restore_apply_revalidates_preview_and_keeps_rollback_snapshot` 和 `database::sync::tests::backup_sync_cross_file_second_commit_failure_and_startup_recovery_restore_every_component` 因 Windows 原子替换返回 `拒绝访问 (os error 5)` 失败；错误涉及数据库测试恢复路径，与配置导出和 JSON 预览无关。不同 DPI 手工视觉验收、Release 与安装包构建尚未执行；未提交、打标签或发布。

## 2026-12-25：通知中心分类、免打扰时长与安全清空（0.16.0 → 0.17.0）

- 分类：MINOR。新增用户可见的通知分类、分类计数、可选免打扰时长和按分类清空确认；不改变既有通知派发、跳转和数据格式，旧配置可继续使用。
- 验证：`rustfmt --edition 2021 src/ui_inbox.rs` 完成；` .\build.cmd --test` 完成编译并执行测试，849 通过、2 失败、27 忽略。本次新增的 `categories_partition_notices`、`clear_keeps_other_categories_and_incoming_notices`、`remaining_mute_minutes_round_up_until_expiry` 均通过。
- 失败与待测：两个既有数据库回滚测试因 Windows `os error 5`（拒绝访问）失败，疑似测试数据目录/文件锁环境问题，未据此宣称全量通过；未构建 Release、安装包，未做不同 DPI 的手工视觉验收，未提交、打标签或发布。

## 2026-12-25：直播间详情设置同步及同行操作（并入 0.16.0）

- 分类：PATCH。修复工作台和勋章墙共用详情的设置状态滞留；将现有操作移到对应信息行，不变更配置格式。并入工作区尚未交付的 0.16.0，不重复升版，已补更新日志。
- 验证：`build.cmd --test` 编译成功，846 项通过、27 项忽略；两项数据库恢复用例在 Windows 原子替换时报拒绝访问（错误 5），串行复测仍失败。本批未修改数据库恢复逻辑。
- 隐藏 Windows 窗口详情专项通过，覆盖点击置顶、取消置顶、按钮文案和状态同步、清空分组和备注后的刷新及编辑入口。运行环境未提供无障碍树；未用真实账号从勋章墙走完整路径，也未构建或发布 Release / 安装包。

## 2026-12-25：统一工作台及各页界面与详情交互（并入 0.16.0）

- 分类：MINOR。兼容现有数据和配置；修复直播间首次按键与拖选误开详情，扩展 Enter／空格至抽奖记录、勋章墙和实时／历史日志，并统一页面面板、导航和表单标题。当前工作区已为并行功能升至 0.16.0，本批并入同一版本，不重复递增或调整依赖。
- 验证：` .\build.cmd --test` 退出 0，848 通过、0 失败、27 忽略。另单独执行 Windows 隐藏窗口回归：直播间首次键盘激活、拖选、关闭和行内按钮，工作台 18px 字号在浅深色与宽窄窗口的布局矩阵，勋章卡片／列表、历史和实时日志最小窗口，均通过。
- 尚未逐页手工审查不同 DPI 的窗口外观，未独立实测抽奖记录、指标卡、反馈条及勋章外链的键盘路径；未构建 Release 或安装包，未提交、打标签或发布。

## 2026-12-25：开奖名单暂未公布时优化补查提示（并入 0.16.0）

- 分类：PATCH。兼容现有账本和配置；将开奖接口成功但 `data:null` 的暂时状态与真正结构异常区分，保留原有补查退避和结果未知保护，不会把空响应判为未中奖。
- 版本同步：工作区当前版本已由并行勋章墙功能升至 0.16.0，本修复并入该版本，不重复升版，也未更新依赖。
- 初验：并行 UI 调整期间缺少 detail_key/detail_click，直接调用 Cargo 还遇到 rc.exe 缺失；后续链接测试程序遇到 LNK1104。全库格式检查存在大量既有差异，未做全库格式化。
- 补验：最终仅对天选核对显式 null 调整响应摘要，缺字段仍告警。加载 MSVC 后专项 3 项通过（本地回环先空后中奖、补查退避与换场、身份异常）。`git diff --check` 通过。`.\build.cmd --test` 846 通过、2 失败、27 忽略，数据库原子替换及回滚遇 Windows 错误 5，需在允许替换的环境补验。未实测线上开奖，未构建发布包或发布。

## 2026-12-25：保存勋章墙手动任务范围（0.15.1 → 0.16.0）

- MINOR：新增手动任务范围偏好，首次及旧配置缺少字段时默认「全部已选」；切换后自动写入界面偏好并跨页面、重启保留。保持勋章勾选名单、弹幕预览和自动任务行为不变。
- 已运行：`cargo update --offline -p bili-lottery-desktop`，锁文件仅同步本包至 0.16.0；`cargo metadata --locked --no-deps --format-version 1` 返回 0.16.0；`git diff --check` 无输出。
- 待测：` .\build.cmd --test` 退出 1，因现有并发改动缺少 `crate::ui::detail_key`、`detail_click`（E0425，分布于 `src/medal_panel.rs` 与 `src/ui_view.rs`）而无法编译。完成并发 UI 接线后重跑；本次测试未通过，未验证安装包或发布。

## 2026-12-25：精简后台任务进度通知（并入 0.15.1）

- PATCH：仅在 Windows 进度通知中移除「整墙已刷新」及前置分隔符，不改勋章墙刷新和应用内状态。沿用并行升版 0.15.0 → 0.15.1，不重复递增。
- 验证：从源码提取通知格式化函数及新增测试，用 `rustc --test` 独立运行，1 项通过。两次 ` .\build.cmd --test` 均因并行界面代码缺少 `crate::ui::detail_key`、`detail_click`（E0425）未能编译，待界面改动完成后重跑。未实测 Windows 通知，未构建发行包或发布。

## 2026-12-25：启动时不弹出 PowerShell（0.15.0 → 0.15.1）

- PATCH：登录任务脚本使用 CREATE_NO_WINDOW，保留自启动逻辑和错误回传。Cargo 离线同步仅更新本包，已同步日志和 README。
- 验证：`.\build.cmd --test` 847 通过、0 失败、27 忽略；含共用无窗口启动路径的 PowerShell 内存任务脚本测试。未实测桌面冷启动、真实登录任务变更与重新登录，未构建 Release 或安装包，未发布。

## 2026-12-25：请求详情关闭隐藏后完整显示（并入 0.15.1）

- 分类：PATCH。修正关闭「隐藏请求详情字段和值」后仍只显示白名单字段、且提示文案误导的问题。关闭后展示采集到的完整请求字段和值；开启时继续脱敏。设置和详情提示明确说明关闭后本机未加密日志及复制内容可能包含可重放凭据，建议仅本机短时排查并在分享前检查内容。
- 版本同步：工作区已有并行的 Windows 启动修复将 Cargo.toml、Cargo.lock 本包记录、CHANGELOG 首项和 README 当前版本示例更新至 0.15.1；本修复并入该版本，不重复升版、不覆盖并行修改，也未更新依赖。
- 验证：请求模板专项 `cargo test --locked --bin bili-lottery-desktop -- request_template --test-threads=1` 退出 0，15 passed、0 failed；最终 `build.cmd --test` 退出 0，847 passed、0 failed、27 ignored（0.15.1）。关闭隐藏后模板可含 Cookie、CSRF、签名及敏感参数，并写入本机未加密日志。未构建 Release 或安装包，未提交、打标签或发布。

## 2026-12-25：-352 人工验证引导（0.14.1 → 0.15.0）

- 分类：MINOR。新增用户可见的验证提醒；参与接口返回 -352 时发出高优先级提醒，点击打开关联直播间供用户手动验证。该次被拒绝请求保持 rejected，不会自动重提；程序不读取、保存或重放 GAIA 验证令牌。抓包中的 Sec-CH-UA / Sec-Fetch-* 为浏览器上下文提示，不向独立 HTTP 客户端添加伪造值。现有 0.14.1 网络日志修复并入本次版本日志。
- 版本同步：Cargo.toml、Cargo.lock 本包记录、CHANGELOG 首项和 README 当前版本示例更新至 0.15.0；未更新依赖。
- 验证：`.\build.cmd --test` 退出 0，846 passed、0 failed、27 ignored；包含验证提醒通知路由回归。请求详情字段和值开关修复包含 15 项请求模板专项测试，通过 `cargo test --locked --bin bili-lottery-desktop -- request_template --test-threads=1`。关闭隐藏后模板可含 Cookie、CSRF、签名及敏感参数，并写入本机未加密日志；设置页明确警告凭据风险。`git diff --check` 退出 0。未构建 Release 或安装包，未提交、打标签或发布。

## 2026-12-25：请求详情脱敏提示与显示不一致（0.14.0 → 0.14.1）

- 分类：PATCH。请求模板关闭脱敏时，允许显示接口白名单中的普通参数值，但 cURL 标题仍固定称“字段值与凭据已隐藏”，与正文不一致。标题现按采集模式区分；敏感字段、凭据和敏感 URL 继续强制隐藏，旧日志不变。
- 版本同步：Cargo.toml、Cargo.lock 本包记录、CHANGELOG 首项和 README 当前版本示例更新至 0.14.1；未更新依赖。工作区原有发布工作流与本文件其他记录保留。
- 验证：`build.cmd --test` 退出 0，845 passed、0 failed、27 ignored；包含 `request_detail_can_show_public_values_but_never_credentials` 对开关关闭/开启标题与参数值的断言。`cargo metadata --locked --offline --no-deps --format-version 1` 返回 0.14.1。`git diff --check` 退出 0；未构建 Release 或安装包，未提交、打标签或发布。

## 2026-12-25：Actions 构建期间临时公开仓库（待配置）

- 范围：发布工作流增加独立的公开准备与最终恢复私有任务。配置仓库 Secret `GH_VISIBILITY_TOKEN`（仅授权此仓库的 fine-grained PAT，Administration: read/write）后，构建和发布期间仓库公开；构建、发布成功或失败后由 `always()` 恢复任务尝试转为私有。未配置 Secret 时维持原可见性并照常构建。该工作流变更属于开发/发布基础设施，不改变应用或安装包行为，保持版本 0.14.0。
- 当前状态：本地工作流已修改，尚未推送、尚未配置 Secret、尚未把仓库设为私有，远程仓库目前仍为公开。已有 Actions 运行 `51769446830` 在修改前已进入打包步骤；本次没有切换它的仓库权限。
- 风险与待办：恢复任务依赖 GitHub runner 与 API 可用，取消整条运行、服务故障或令牌失效仍可能使仓库保持公开；需要配置 Secret、先将仓库手动设为私有，再推送本工作流并验证一次成功与失败恢复路径。私有状态下同仓库 Release 不能公开下载。

## 2026-12-25：列表面板圆角溢出（0.13.0 → 0.13.1，后续并行集成 0.14.0）

- PATCH：直播间、记录、运行动态及历史日志的固定视口统一内缩，工具栏上沿匹配圆角。无数据迁移。并行功能随后升至 0.14.0，保留该版本和本次日志，不重复升版。
- 首轮因并行勋章代码括号错误中断；隔离副本修正补丁遗漏、排除并行引用后，默认测试 838 通过、2 失败、27 忽略，单线程复测两项仍失败。主工作区并行升版时锁文件短暂不同步，同步后在 0.14.0 重跑 `.\build.cmd --test`（离线、4 线程）：842 通过、2 失败、27 忽略，UI 测试无失败。
- 待测：数据库备份恢复和跨文件回滚测试均遇 Windows 原子替换拒绝访问（错误 5），需在有替换权限的环境复测。未做实机不同 DPI、滚动半行和悬停截图验收；未构建发布包或发布。

## 2026-12-25：Windows PowerShell 打包脚本编码修复

- 范围：为 `packaging/package.ps1` 恢复 UTF-8 BOM，避免 Windows PowerShell 5.1 按系统代码页读取中文路径；`package.cmd` 从该入口执行。打包事务回归增加 BOM 检查，防止后续移除。仅修复构建工具兼容性，不改变应用或分发内容，本次提交保持主分支版本 `0.13.0`，不包含工作区并行升版至 `0.13.1` 的改动。
- 已验证：Windows PowerShell 5.1 运行 `packaging/test-package-transaction.ps1`，两项事务回归通过；独立 PowerShell 5.1 复制检查保留 `使用说明.txt` 文件名。目标文件 `git diff --check` 通过。
- 未完成：`package.cmd -SkipBuild -PortableOnly` 已进入脚本，但因现有 EXE 产品版本 `0.12.3.0` 与并发更新后的 Cargo `0.13.1` 不一致而按保护逻辑拒绝；未重建 EXE，未验证最终 ZIP。需在 `dist` 中有与 Cargo 同版本的真实构建产物后重跑打包。

## 2026-12-25：Windows 开发环境初始化

- 仅调整开发脚本的进程 PATH 和调用说明，不改变应用或发布产物；当前 0.13.0，不单独升版。
- 裸命令调用环境脚本失败，未进入 Cargo 检查；显式 `call .\msvc-env.cmd` 后找到 vswhere、MSVC 14.44.35207 和 SDK 10.0.26100.0 的 rc、mt、fxc，未再报 vswhere 缺失。离线 `.\build.cmd --test`（4 测试线程）退出 0：840 通过、0 失败、27 忽略。未另跑 cargo check、全特性或 Release 打包，未发布。

本记录保存每次交付的版本判断。旧结论保留，补验或后续交付以追加记录说明。版本依据见 [版本管理规则](../VERSIONING.md)。

## 2026-12-25：勋章墙开播点赞与下播弹幕（0.12.7 → 0.13.0）

- MINOR：扩展已保存名单的自动点赞，新增按账号保存的自动弹幕与离线分钟阈值。原自动点赞开关也适用于新开播查询；自动弹幕默认关闭，旧缓存缺失阈值按 60 分钟读取。已同步 Cargo、锁文件本包、更新日志和 README 示例，无依赖升级。
- 验证：初次编译缺 rc.exe，相对路径调用环境脚本失败，绝对路径加载 MSVC 后默认测试链接遇到 LNK1104。`cargo check --locked` 在升版前通过。改用本包测试 debug=0 后，默认临时目录拒绝写入导致 83 项失败；将 TMP/TEMP 指向工程内独立测试目录后勋章回归 168 通过、6 忽略。再增加发送及重启回环测试，运行 `cargo test --offline --locked --config profile.test.package.bili-lottery-desktop.debug=0 --quiet -- --test-threads=4`，840 通过、0 失败、27 忽略。Cargo 元数据和首个日志标题均为 0.13.0。本次文件差异检查通过；全仓检查另有并行报告的行尾空格，未代改。
- 待验：未用真实账号现场核验启动、托盘跨天、开播点赞及弹幕送达，未运行忽略项、Release 构建、清单和安装验证，未发布。下播时间依赖本机观测，记录缺失时不发送；异常退出或缓存写入失败时不能保证尝试记录落盘。

## 2026-12-25：弹幕连接重置退避补强（并入 0.12.7）

- PATCH：同批工作区已升至 0.12.7，不重复递增。仅 WebSocket I/O 连接重置使用 8–120 秒退避。稳定心跳后重置累计等待；普通关闭和查询节点时的 HTTP 错误不套用该策略。此前取消的观看上报与播放器联动未保留。
- 已运行 `cargo test --offline --locked --quiet -- --test-threads=4`，838 通过、0 失败、27 忽略。覆盖 10054 错误日志、可信节点轮换、重置退避上限、稳定恢复及节点查询隔离。全仓差异检查另有并行报告 docs/logistics/latest.md 的行尾空格，未修改该报告。
- 未进行真实弹幕连接、多房间同时断线、全特性构建、Release 打包或安装验证；未发布。

## 2026-12-25：十项修复补验（保留并行版本 0.13.0）

- 本批 PATCH 已记入 0.12.7。并行功能随后将 Cargo、锁文件、更新日志首标题及 README 示例同步至 0.13.0，不回退、不再递增，保留历史记录。
- 在独立进程临时目录复测 `cargo test --locked --offline --all-targets`：839 通过、0 失败、27 忽略，含全字号公式及日志库实际迁移版本与独立标记一致性。加载 MSVC 环境后在 0.13.0 加 `--all-features` 复测：839 通过、0 失败、28 忽略。下文早期测试构造编译阻断已消失，本批未改勋章面板。
- 隔离模拟：首次投放第三项失败不留残件，重复投放第二项失败恢复旧集，正常投放与替换通过；日志标记与 SQL 格式无关，旧标记或缺失均拒绝。离线发布脚本共 9 个场景通过，含只有标签没有发布页的同提交及异提交分支。未构建 Release、打包或发布；未验真实账号、外部进程启动退出码或正式 EXE 标记。

## 2026-12-25：可靠性与维护修复（0.12.6 → 0.12.7）

- 分类：兼容性修复（PATCH）。修正备份上传部分成功后的默认预览、直播失败退避的周期热更新、启动错误退出码、打包整批回滚、同版本发布标签来源核验和发布查询诊断；另收敛日志 schema 协议、过期清理表检查、字号换算及 CSV 编码归属。保留既有数据格式、导出内容和用户操作。
- 已通过：轮询改期定向测试 11 项；备份隔离 UI 回归 2 项（浅/深主题、生成 A/B、B 上传 401 后空路径预览 B）；数据库/CSV 定向测试 13 项；启动退出码 3 项。打包故障注入脚本验证第二项移动失败后完整恢复旧产物；日志 schema 脚本验证当前版本标记接受、SQL 空白调整仍接受、旧版本拒绝。发布流程由 `packaging/test-release-guard.ps1` 动态提取 workflow 代码并 mock `gh`，离线覆盖不存在、HTTP 503、超时、多段响应、轻量/附注标签、同提交更新和异提交拒绝；7 个场景通过，未联网发布。字号代理报告字号区间测试通过，但有两项测试受默认临时目录权限影响，复用旧测试二进制的结果不作为本次新代码验证。
- 全量测试：`cargo test --locked --offline --all-targets -- --test-threads=4`（设置工作区 `target/final-test-temp` 为进程 `TEMP`/`TMP`，通过绝对路径加载 `msvc-env.cmd`）退出 0，`834 passed; 0 failed; 27 ignored`。`--all-features` 额外编译检查未通过：已有未提交的 `src/medal_panel.rs` 三个 `CacheChange::Options` 测试构造缺少 `auto_danmaku` 与 `auto_danmaku_offline_seconds` 字段；未改动该文件，以免越出本次保留项。首次调用未加载 SDK 环境导致 `rc.exe` 缺失，随后成功加载 SDK 并完成默认功能测试。
- 版本同步：Cargo.toml、Cargo.lock 本包记录、CHANGELOG 首标题及 README 当前示例统一为 `0.12.7`；没有修改依赖。源码版本不代表已构建或发布。
- 未验证/发布边界：未构建 Release、未执行真实联网发布、未生成或安装安装包、未进行真实直播/账号验收；未提交、打标签或上传。全功能编译阻断需先修复 medal_panel 测试初始化，再重跑全套测试。

## 2026-12-25：请求头与资源下载边界修复（0.12.5 → 0.12.6）

- 分类：兼容性与可靠性修复（PATCH）。补齐普通 API 的 JSON、语言和同源 POST 请求头，补充弹幕节点页面位置参数，收紧扫码响应大小、头像与奖品图格式/状态/跳转校验，并为握手和资源请求使用明确的版本标识。按用户要求未加入“不播放上报 LiveTrace”的功能，避免把监控行为伪装成观看造成账号风控。
- 验证：使用工作区 `target/tmp` 和 MSVC 环境运行 `cargo test --offline --quiet -- --test-threads=4`，`826 passed; 0 failed; 27 ignored`；包含新增请求头、登录响应、图片跳转测试。运行时提示未找到 `vswhere.exe`，但工具链已加载且测试完成。`git diff --check` 通过；Cargo 元数据、锁文件、CHANGELOG 和 README 已同步为 `0.12.6`。
- 待验证：真实账号扫码、真实弹幕握手和 CDN 资源加载未执行；Release 构建、Windows 清单和安装包未执行。未提交或发布。

## 2026-12-25：同房间红包高峰期参与优化

- 分类：兼容修复（PATCH）。纳入同批 `0.12.4 → 0.12.5`，不重复升版。红包列表先去重，再按近期截止优先处理；合并重复弹幕建档提示，为轮询预留容量，保留原有参与条件、冷却及防重规则。
- 验证：初次构建缺少 SDK 环境；加载 MSVC 环境后，默认临时目录的 26 项临时账本测试遇到 Windows 拒绝访问。将本次测试的临时目录指向工作区后，`cargo test --locked engine:: --quiet` 最终 116 项全部通过。锁定 Cargo 元数据版本、日志和 README 均为 `0.12.5`；`git diff --check` 通过。
- 待验证：真实直播间高峰参与、完整测试套件、Release 构建、清单与安装包均未执行。高峰期实际结果仍受平台请求限制、响应耗时和活动剩余时间影响。未提交或发布。

## 2026-12-25：弹幕预览漏选（0.12.4 → 0.12.5）

- PATCH：点赞或房间变化后保留同日已查弹幕的预览资格，发送前复查；跳过提示区分任务。旧缓存缺少标记且详情未确认时仍需重新查询。Cargo 同步锁文件，仅本包版本变化，日志和 README 示例已同步。
- 验证：直接测试缺 rc.exe，相对路径调用环境脚本失败，改用绝对路径加载 MSVC 后 `cargo test --locked medal -- --test-threads=1` 编译成功，系统临时目录拒绝访问导致 82 项失败。按构建脚本设置 TEMP、TMP 为项目 target/tmp，重跑同一测试程序 `medal --quiet --test-threads=4`：164 通过、0 失败、6 忽略，包含轮播 0/10、跨日排除和发送前复查。锁定元数据确认 0.12.5，`git diff --check` 通过。
- 未运行忽略的图形测试、全量测试、真实账号验收及 Release 构建和安装验证；未发布。并行引擎改动不属于本次验收范围。

## 2026-12-24：勋章墙高亮边框左侧裁切补修

- 范围：高亮轮廓改为完全绘制在高亮画布边界内，避免向外溢出的左侧描边被画布裁切；不改变筛选、数据或偏好格式。
- 分类：兼容现有操作的用户可见界面修复，PATCH；源码由 `0.12.3` 升至 `0.12.4`。
- 已通过：`git diff --check` 退出 0；`cargo metadata --no-deps --format-version 1 --locked` 核对版本 `0.12.4` 成功。
- 未通过/未完成：`cargo test --locked medal_selection::tests -- --test-threads=1` 退出 101，因工作区既有 `src/default-red-envelope.png` 缺失以及 `src/ui_room_history.rs` 的 `IntoIterator::rev` 类型错误，未进入测试执行；真实窗口视觉验证、Release EXE 和安装包未执行。未提交 Git、创建标签或发布。

## 2026-12-24：工作台布局与后台调度优化

- 范围与分类：窄窗工具栏为输入框留出更多空间；退出批量模式后忽略旧选择回调，普通浏览时不建立批量选择集合；等待队列单次遍历完成清理、更新时间和优先级判断。数据格式、参与条件和网络请求策略不变。兼容的界面、逻辑与性能修正，PATCH：`0.12.2 → 0.12.3`。
- 同步：Cargo 清单、锁文件本包条目、日志首个版本与 README 当前示例同步，未更新依赖；`cargo metadata --no-deps --format-version 1 --locked` 核对版本成功，`git diff --check` 通过。
- 验证：默认系统临时目录的早期基线遇到 Windows 拒绝访问；改用工作区内隔离的 `TEMP`/`TMP` 后基线 807 通过。首次最终回归有一项勋章测试返回 SQLite `database is locked`，测试工作器改用独立临时目录后，`cargo test --locked --all-targets --all-features` 复跑 808 通过、0 失败、28 默认跳过（含图形专项），实际视口专项 `hidden_live_time_real_viewport_draw_scroll_refresh_expand_and_close` 单独执行通过。构建环境仍打印既有警告。
- 待测与发布边界：未对进程 CPU、内存做同条件前后采样，也未逐页人工验收或登录真实账号验证。未生成 Release EXE、验证发布清单或制作安装包；未提交 Git、创建标签或发布。

## 2026-12-24：直播间详情闭包所有权编译修复

- 范围与分类：置顶按钮闭包捕获独立的 `WeakEntity` 克隆，避免移动 `owner` 后编辑按钮再次克隆它而触发 E0382；不改变运行时操作，属于兼容构建修复，按 PATCH 从 `0.12.1` 升至 `0.12.2`。
- 版本同步：Cargo.toml、Cargo.lock 本包版本、CHANGELOG 首个版本标题和 README 当前用法示例同步为 `0.12.2`；依赖版本未改动。
- 验证：`cmd /d /c "call .\msvc-env.cmd && cargo check --locked"` 退出 0，验证 E0382 修复及当前工作区可检查；输出包含既有警告，且 `vswhere.exe` 未识别但未阻断构建。`cargo metadata --no-deps --format-version 1 --locked` 确认包版本为 `0.12.2`；`git diff --check` 退出 0。
- 发布边界：未进行完整测试套件、Release EXE 或安装包验证；未提交 Git、创建标签或发布。

## 2026-12-24：勋章墙高亮边框左侧显示修复

- 范围：扩展首个高亮颜色分段的左侧裁剪范围，保留向外溢出的 2px 描边；不改变筛选、勋章数据或偏好格式。
- 分类：兼容现有操作的用户可见界面修复，PATCH；源码由 `0.12.0` 升至 `0.12.1`。
- 已通过：待运行验证后填写。
- 未执行与发布边界：真实窗口视觉路径、Release EXE 和安装包未验证；未提交 Git、创建标签或发布。

## 2026-12-23：弹幕任务确认弹窗信息补充

- 范围：确认发送任务弹幕弹窗改为显示当前账号昵称；候选主播行增加最近一次本机观测到的下播时间，无记录时显示“暂无记录”。UID 仍保留在候选行的身份与无障碍标识中，用于去重和后台校验，不改变发送目标或数据格式。
- 分类：新增用户可见显示信息，按规则归类 MINOR；当前源码由 `0.8.3` 升至 `0.9.0`。
- 已通过：`cargo check --locked` 退出 0；`cargo test --locked medal_selection::tests -- --test-threads=1` 退出 0，13 项通过、0 失败；`cargo metadata --no-deps --format-version 1 --locked` 退出 0 并返回版本 `0.9.0`；`git diff --check` 退出 0。
- 未执行与发布边界：真实窗口视觉/交互路径未执行，未构建 Release EXE/安装包，未提交 Git、创建标签或发布；不能将源码修改表述为已完成发布。编译输出仅有仓库既有未使用项警告。

## 2026-12-22：修复 Windows 开机启动未生效

- 范围：修复「开机启动」开启后 Windows 登录未能可靠启动的问题。发布 EXE 的清单声明 `requireAdministrator`，原实现只写 `HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run`；Run 项不能自动提供 UAC 同意，因此登录时可能被 UAC 阻断。当前注册表值曾实际存在且指向有效 `D:\\BiliLotteryRust\\bili-lottery-desktop.exe`，证明旧逻辑保存成功但不能保证启动成功。
- 实现：改为 `schtasks.exe /Create /SC ONLOGON /RL HIGHEST /IT /F` 创建固定任务 `BiliLotteryRust-AutoStart`，任务动作使用当前 EXE 的引号路径；启用成功后才清理旧 Run 值。关闭先幂等删除旧 Run 值，再删除任务；启动时在已启用配置下重新校准任务，覆盖升级或安装路径变化；卸载脚本清理同名任务。注册失败不删除旧 Run 值，错误反馈到界面。
- 分类：兼容现有配置和操作的用户可见可靠性修复，PATCH；源码版本由 `0.8.0` 升至 `0.8.1`。
- 已通过：`cmd /d /c "call msvc-env.cmd && cargo test --locked startup::tests -- --test-threads=1"` 退出 0，9 项通过；覆盖任务参数、引号路径、启用/禁用顺序、旧 Run 清理、迁移失败保留旧项、本地化缺失任务幂等和隔离注册表后端。`cmd /d /c "call msvc-env.cmd && cargo check --locked"` 退出 0。任务计划程序命令参数的隔离回归在测试中不触碰真实任务。
- 平台验证限制：当前非提权会话执行隔离 `schtasks /Create` 返回 `ERROR: Access is denied.`，随后按 finally 清理也收到“找不到指定文件”；因此未在本会话取得真实任务查询、手动运行或注销/登录证据，也未声称真实重启已验证。需在管理员发布程序中执行开关并用 `schtasks /Query /TN BiliLotteryRust-AutoStart /V /FO LIST`、`schtasks /Run` 和注销/登录完成用户路径验收。
- 版本同步：Cargo、Cargo.lock 本包版本、CHANGELOG 首标题和 README 当前版本示例均为 `0.8.1`；未升级依赖。未构建 Release/安装包、未提交 Git、未创建标签或发布。

## 2026-12-16：建立版本规则并评估版本与日志功能

- 当前源码版本：`0.1.0`。
- 本次规则、代理指引与 README 导航属于文档变更，单独不触发升版。
- 上一轮新增侧栏版本入口、离线更新日志弹窗，属于用户可见新功能；按本规则，待验证完成后的候选版本为 `0.2.0`。
- 已有证据：独立 `cargo check --locked` 退出码 0；内置日志版本及分组的两项独立测试通过。编译仍有原有未使用导入/函数警告。具体输出位于 `target/version-changelog-review-check.log`、`target/version-changelog-tests.log`，范围说明位于 `target/version-changelog-verification.md`。这些是本地验证产物，清理缓存前应将需要长期留存的证据归档。
- 尚未满足：本次代码的版本入口点击、正文滚动、关闭与 Esc 的实际运行验证；最小窗口、大字号、浅深主题及折叠侧栏的实际布局验证。源码阅读与编译检查不能替代这些验证。
- 本次结论：保留 `0.1.0`，尚未达到 `0.2.0` 条件。既有打包功能及其他会话的工作不在本次验收范围，未将其算作通过。
- 下一步：用本次源码生成可执行程序，使用隔离数据/离线预览完成上述 UI 检查；补验通过且没有范围内阻断问题后，由集成者将 Cargo、锁文件本包版本、日志首项和当前说明同步为 `0.2.0`，执行版本同步检查并追加记录。
- 发布状态：本轮未构建或发布新 EXE、安装包，也未创建 Git 标签。
- 本轮规则文档复核：已阅读新增规则及代理指引；`git diff --check -- README.md AGENTS.md VERSIONING.md docs/version-review.md` 通过，`cargo metadata --no-deps --format-version 1 --offline` 退出码 0，返回本包版本 `0.1.0`；人工核对 Cargo 配置、锁文件本包段和更新日志首个标题均为 `0.1.0`。本轮只改文档，未重新编译应用或将旧编译结果标为新执行。

## 后续记录模板

每次追加时填写实际日期、任务范围、当前版本、变更级别、候选/实际新版本、验证命令和退出码、证据位置、未满足条件、是否升版及发布状态。没有运行的检查写“未执行”，不要使用模板示例冒充实测。

## 2026-12-16：安装版与便携版打包

- 范围：新增 `package.cmd`、PowerShell 打包流程、Inno Setup 中文向导与使用说明。配置包含目录选择、开始菜单文件夹、可选桌面快捷方式、固定安装身份及保留用户数据的卸载逻辑；免安装 ZIP 共用现有数据目录。
- 变更级别：MINOR，候选 `0.2.0`。当前仍保留 `0.1.0`，未改 Cargo、锁文件和日志版本，避免将未完成运行验证的安装功能标为通过。
- 已通过：Windows PowerShell 入口实际调用；Inno Setup 6.7.4 编译；`package.cmd -SkipBuild` 退出码 0；ZIP 仅含 EXE 和说明，包内 EXE 的 SHA-256 与源 EXE 一致；安装包和 ZIP 的校验文件均匹配；故意指定不存在的编译器返回非零且保留已有 ZIP。
- 实际产物：`dist/bili-lottery-desktop-0.1.0-windows-x64-setup.exe`、对应 portable ZIP 和 SHA256SUMS。包内采用已有 `dist/bili-lottery-desktop.exe`（2026-12-15 21:33:14，版本 0.1.0.0），不是本次源码的完整新构建，也不是新版本发布。
- 未通过：本轮 `build.cmd` 测试出现 `startup::tests::real_backend_removes_only_selected_value_and_never_creates_missing_key` 失败，随后测试进程因线程创建“拒绝访问”异常退出；Release 最终因无法移除已有目标 EXE 而失败。未将这次测试或 Release 构建记录为成功，未改动该测试以绕过问题。
- 未验证：隔离安装验证没有取得安装日志与成功证据，已终止等待；桌面工具访问安装向导超时且未获授权，已停止该应用的 UI 操作。因此选择目录、快捷方式、安装后启动、覆盖更新、卸载清理均仍需运行验收。源码配置检查不等同于这些路径通过。未运行本轮 `cargo check --locked`。
- 补验条件：在可运行安装向导的环境完成上述安装路径；解决构建占用及测试环境问题后运行完整构建和清单验证；按版本规则由集成者统一升版、同步日志并重新构建。工具产物及日志暂存于 `.build-temp`，不包含在分发包中。

## 2026-12-16：勋章墙任务进度与提示显示设置（补验前）

- 范围：勋章墙顶部增加「显示任务进度与提示」，默认开启；卡片及宽窄列表统一隐藏或显示点赞、观看、弹幕进度与任务备注，隐藏时收紧布局；作为本机界面偏好保存，旧偏好缺字段时保持显示。仅影响展示，不改任务和勋章数据。
- 分类：新增用户可见设置，属于 MINOR，候选版本 `0.2.0`。当前保留 `0.1.0`，待本次路径验证通过后重新评估；不将其他会话的未验收功能计为通过。
- 已有证据：执行者首轮 `cargo check --locked` 退出 0（`target/medal-task-details-check.log`）；根代理独立检查持久化事件、默认值、卡片和列表条件绘制；相关文件 `git diff --check` 通过。首轮编译后补充了真实绘制测试，因此仍须在最终代码上重新编译。
- 根代理实跑 `cargo test --locked ui_layout::tests -- --test-threads=1` 退出 101（`target/medal-display-review-preferences.log`），未执行测试。发现本次两处 Stateful 测试采样 hook 与界面库 API 不兼容，已交执行者修复，改为在 Div 阶段采样子元素边界。
- 返工编译已不再报本次 hook 错误，但仍因并行开发的 WebDAV 绘制用例调用不存在的 `is_masked()` 退出 101（`target/medal-task-details-preferences-rework.log`）。已通知对应会话修复并协调串行 Cargo；未改其代码或调高宏递归限制。
- 待补验：最终 `cargo check --locked`、偏好保存/加载与旧文件兼容测试、保存失败重试测试，以及 `hidden_medal_task_details_toggle` 的浅深主题、最小窗口字18、宽窄列表、真实点击、切页保持、恢复显示和页尾滚达。上述运行验证尚未通过，不能以源码检查替代。
- 发布状态：本次未构建或发布新的 EXE、安装包，未创建提交或标签。补验达标后追加新记录并统一同步版本，不覆盖本条历史结论。

## 2026-12-16：中奖趋势图切换与状态保存

- 范围：中奖趋势增加柱状图／折线图图标切换，中奖次数和本人确认电池所得同步切换；复用现有快照，保留周期与滚动，沿用独立界面偏好保存及失败重试。旧偏好缺字段默认柱状图，未知模式字符串回退且保留其余偏好。
- 分类：新增用户可见功能，MINOR，源码由 `0.1.0` 升至 `0.2.0`。本次仅验收趋势切换，不将并发的安装、勋章展示、WebDAV 或旧版本入口需求宣称为已验收；以上历史缺口继续保留。
- 主会话独立验证：`cargo check --locked` 退出 0；`cargo test --locked trend -- --include-ignored --test-threads=1 --nocapture` 9 项通过，包含真实隐藏 Windows 窗口绘制及鼠标、滚轮、Escape 输入；`cargo test --locked ui_layout::tests -- --test-threads=1` 8 项通过；`cargo test --locked preference_write -- --test-threads=1` 2 项通过；`cargo test --locked app_info::tests` 2 项通过。完整脚本退出 0，日志分别在 `target/trend-review-{check,tests,layout,retry,version}.log`。
- 用户路径：隔离 LOCALAPPDATA 和 SQLite 样例，960×640、18 字号、浅深主题；两图同步、7/30 天、刷新、滚轮、Escape 关闭及重开、每日悬浮信息均通过；全新 LotteryApp 通过正式加载路径从真实偏好文件恢复 line。无真实账号或业务请求。图形测试有完成断言，避免事件循环提前退出造成误通过。
- 前序独立重跑曾被并发测试代码编译错误阻断，未记为成功；对应代码被各执行者修正后，上述最终独立重跑通过。本次代码已审查并修正折线悬浮遮挡与零值基线，相关最终趋势文件无新编译警告；两个既有警告位于 database.rs 和 lottery_info.rs。
- 版本同步已完成：Cargo 为唯一人工版本来源，通过 `cargo check --offline` 同步锁文件本包版本，随后 `cargo check --locked` 和 `cargo test --locked app_info::tests` 均退出 0（日志测试 2 项通过）。README 当前版本示例、Cargo、锁文件本包版本和日志首项均为 0.2.0，历史日志保留。勋章显示会话协调将其已验收条目纳入同批 0.2.0，不再次递增；具体勋章证据由该会话独立记录。
- 证据归档：上述独立命令输出及升版后日志保存于 `docs/verification/trend-switch/`，临时完整验收说明为 `target/trend-switch-acceptance.md`。本次未新增或升级依赖，锁文件既有的其他依赖差异属于工作区原有修改。
- 发布状态：仅源码交付，未构建新的 Release EXE 或安装包、未发布、未提交 Git 或创建标签；已有 dist 产物不代表本次源码。未导出截图，视觉交互证据来自实际 GPUI 绘制与输入测试。

## 2026-12-16：勋章墙显示设置补验通过

- 本次默认开启的「显示任务进度与提示」已完成源码交付。作为新增设置归类 MINOR，与同批中奖趋势功能共用 `0.2.0`，不再次递增。趋势会话完成 Cargo、锁文件及 README 同步，本会话在同一版本日志追加已验证的勋章条目，保留全部历史版本与上述失败记录。
- 根代理独立执行 `cargo test --locked ui_layout::tests -- --test-threads=1`：退出0，8通过、0失败，包括关闭偏好保存重载、旧嵌套配置默认显示与筛选保留。日志：`target/medal-display-review-preferences-final.log`。
- 根代理独立执行 `cargo test --locked hidden_medal_task_details_toggle -- --ignored --nocapture --test-threads=1`：退出0，1用例、6场景全部通过；浅深主题分别核对卡片960×640字18、列表960×640字18及1510×1000字14。实际GPUI鼠标输入验证开关、偏好事件、切页保持、恢复和滚动到页尾；隐藏后的行高分别由360.57降至208.57、264.57降至198.29、124.57降至92.57像素，未保留任务区空白。日志：`target/medal-display-review-render.log`。
- 在同步后的 `0.2.0` 最终源码上独立执行 `cargo test --locked preference_write_ -- --test-threads=1`（2通过）、`cargo check --locked`（成功）、`cargo test --locked app_info::tests -- --test-threads=1`（2通过），完整脚本退出0。日志：`target/medal-display-review-version-check.log`。编译仅有原有 database.rs 未用导入及 lottery_info.rs 未用函数警告，与本设置无关。
- 在并行升版进行中的首次最后检查曾因 Cargo 与锁文件暂未同步退出101（`target/medal-display-review-final-check.log`），同步后上述完整重跑通过。相关源文件、说明与日志 `git diff --check` 通过。
- 可长期阅读的验证说明见 `docs/guides/medal-task-display-verification.md`。任务数据、查询执行和账号隔离未改动；运行用离线示例及临时偏好文件，未向平台提交业务请求。此结论仅覆盖本次勋章设置，不替代共享工作区其他功能的验收。
- 发布状态：仅源码交付，本会话未生成新的 Release EXE、安装包或发布产物，未提交 Git、打标签或上传。

## 2026-12-16：WebDAV 数据备份（用户路径补验中）

- 范围：在账号与数据页面新增 WebDAV 目录、用户名和密码配置，独立 DPAPI 加密保存、只读连接测试、手动创建本地校验副本后上传，以及按本机日期自动上传与失败退避。沿用本地备份恢复格式，不导出 WebDAV 凭据，不清理远端文件。
- 分类：新增用户可见功能，属于 MINOR。与当前批次共用已经统一的 `0.2.0`，不再次递增；截至本条记录，WebDAV 的真实界面路径尚未验收，未把它写入已验收更新条目。
- 根代理独立通过：`cargo test --locked webdav -- --test-threads=1 --nocapture` 的 7 项非 GUI 测试通过，覆盖 URL 与路径编码、DAV XML 目录判定、认证/重定向/超时与错误脱敏、独立 SQLite 字节上传、配置加密保存与失败保留、每日重试判定。日志为 `target/webdav-lead-final-verification.log`。
- 根代理独立通过：备份界面状态 4 项、配置读写 12 项和 `cargo check --locked`，完整脚本退出 0。日志为 `target/webdav-lead-config-regression.log`；编译仅有既有 database.rs 未用导入与 lottery_info.rs 未用函数警告。
- 数据库回归：20 项中 13 项通过，7 项并发新增恢复隔离用例均在共享 fixture 的 `data.db-shm` 不存在断言失败，尚未进入各故障注入路径。已通知负责恢复修复的会话处理，未把这次完整数据库回归标为通过。日志为 `target/webdav-lead-backup-regression.log`。
- 用户路径未通过：两次独立 GUI 重跑在每日自动上传开关真实点击断言失败，诊断定位到既有测试根布局强制 1200×820、原生窗口却为 960×640，控件位于真实客户区之外；已撤回无效的产品尺寸调整，并修正专测视口、增加真实客户区边界断言及浅深主题完成哨兵。修正后下一轮在密码框键盘删除断言失败，仍在排查焦点与光标；不得以之前的绘制或源码检查替代完整用户路径。日志为 `target/webdav-lead-gui-rework.log` 与 `target/webdav-gui-viewport-fix.log`。
- 待补验：最终 GUI 在 960×640、18 字号、浅深主题下完成真实输入、保存、连接、手动/自动上传、成功日持久化、门禁和滚动；恢复隔离回归修复后重新运行；最终受影响代码重跑编译并补充已验收日志。补验达标后追加结论，保留本条失败历史。
- 发布状态：仅源码开发与测试，未构建或发布本次 Release EXE、安装包，未提交 Git 或创建标签；现有 dist 产物不能代表本次功能。

## 2026-12-16：修正分发程序日志库兼容性

- 用户截图报日志库版本不匹配。只读核对本机日志库为 BLOG/schema 3，在线快照 quick_check=ok；原0.1.0分发EXE缺少第3版迁移SQL。保留数据库与在线备份，不降低数据库版本或删除历史数据。
- 打包新增日志迁移标记保守检查（包括SkipBuild），实测拒绝旧EXE、接受兼容程序；仍保留Cargo与产品版本一致性检查。修复Windows PowerShell中文脚本编码问题并经真实入口打包通过。
- 在独立 `.build-temp/log-compat-build` 执行0.2.0 Release构建成功，管理员/DPI清单通过；0.2.0安装包与便携ZIP生成成功，SHA-256、ZIP内容与包内EXE一致性通过。上轮不兼容0.1.0包已移出dist并保留本地副本。证据见 `.shared/packaging-log-compat-20261216.md`。
- 已编译日志测试程序在项目TEMP下17通过、1手工基准忽略；不是最终源码全量回归。安装、更新与卸载运行验收仍未完成。
- 本次不另行递增版本。集中验收主会话 session-e9c0b8c7-35fd-4b47-b9f6-342b21c3a601 接手数据库/filter/隔离恢复GUI与本批PATCH评估；本会话不启动共享target Cargo。当前0.2.0包为兼容性修正候选，集中回归及最终升版后须按最终源码重建，未宣称正式发布。

## 2026-12-16：旧版备份兼容与恢复失败补偿修复

- Timeline：`tree-e3f0f7e12d187480` / `version`；父代理集中验收，版本代理仅同步版本文件，不改应用源码。升版前重读 Cargo、锁文件、日志与本记录，最新源码版本为 `0.2.0`；本批兼容性与可靠性修复统一升一次 PATCH 至 `0.2.1`，不采用早期记录中的过时 `0.1.1` 候选。
- 本批范围：有效旧 v1 备份缺少可选附表时仍可列出并只读预览；损坏或缺失主库恢复中，元数据、类型检查、隔离移动或安装失败统一逆序补偿，保留原始错误及未还原文件路径。共用检索 DDL、停止新增五个闲置列但保留已有列和值、room_filter 共享模块路径与 JSON 兼容属于另三项内部维护，不各自递增版本。数据库版本、备份格式、现有查询与偏好 JSON 保持兼容。
- 父代理独立最终编译：`cargo check --locked` 退出 0，证据为 [pre-version-final-check.log](../.shared/logi-fixes-20261216/final-evidence/pre-version-final-check.log)；仅保留原有 LotteryInfo 未用导入和 can_match_red_title 未用函数警告。MSVC 初始化的 vswhere 警告未阻止命令成功。
- 父代理独立相关回归：database::tests 26 通过、1 手工基准忽略；claims 5、trends 5、room_filter 5、ui_layout 9、room_groups 3 均通过，各命令退出 0。备份专项 21/21 通过；随后完整测试运行也逐项通过最终 `database_backups.rs`（SHA-256 `E21E7B6D43EE016089FFCA088A513A5ECC4C40B56C08AF7DCE5057FDFFCF72A5`）的全部 21 项备份回归。命令与退出码见 [results.txt](../.shared/logi-fixes-20261216/final-evidence/results.txt)，原始输出见同目录 database-core、claims、trends、room-filter、layout、room-groups、backups 与 full-tests 日志。
- 父代理独立用户路径：`cargo test --locked hidden_restore_wizard_reloads_selected_backup -- --ignored --nocapture --test-threads=1` 退出 0、1 项通过，见 [restore-gui.log](../.shared/logi-fixes-20261216/final-evidence/restore-gui.log)。使用隔离数据及隐藏 Windows 窗口，实际 SQLite 备份的 3 条记录恢复、读租约阻止和界面重载均完成，并由新增 restore_completed 哨兵阻止事件循环提前退出的假通过；未使用真实账号或发起线上业务。
- 完整测试限制：`cargo test --locked -- --test-threads=1` 未通过，startup 独立临时注册表键创建报拒绝访问 `0x80070005`，随后 toast 阶段进程以 `0xc0000005`（有符号退出值 `-1073741819`）异常结束；没有完整测试成功汇总。startup 单独重跑仍退出 101，toast 单独重跑 1 项通过、退出 0；不能据此声称完整测试问题已修复。证据为同目录 full-tests、startup-isolated、toast-isolated 日志。本批未改这两文件，也未删除、忽略必要断言。
- 版本同步：Cargo 唯一人工版本改为 `0.2.1`，用 `cargo check --offline` 实际同步本包锁文件，作业 `pwsh-92e7c607f30a4922` 退出 0；README 当前示例、日志首项同步，保留 `0.2.0` 与全部历史。运行前无共享 Cargo/rustc/cl/link 进程，沿用项目 TEMP/TMP、4 个编译任务、dev/test debug=0 和 incremental=0。同步前版本文件完整副本在 `.shared/logi-fixes-20261216/final-evidence/version-pre-edit/`，本代理最终差异与哈希见 [version-result.md](../.shared/logi-fixes-20261216/version-result.md)。
- 升版后的 `cargo check --locked` 与 `cargo test --locked app_info::tests` 由父代理集中最终执行；本条不预记为通过，完成后由父代理在最终报告记录实际命令和结果。并发 WebDAV 的未验收 GUI 不计入本批日志或通过项，之前的待验收记录保留。
- 发布状态：本次为源码 PATCH 同步，未构建或发布新的 `0.2.1` Release EXE、安装包，未提交 Git、创建标签或上传。现有 `0.2.0` 兼容性候选包不代表 `0.2.1`；正式发布仍受完整测试失败、最终版本检查、Release/清单及安装运行验收条件限制。

### 本批升版后主编独立复验

- 作业 `pwsh-0c121e4a876a4a77` 完整退出0：`cargo check --locked` 退出0；`cargo test --locked app_info::tests -- --test-threads=1` 退出0、2项通过，实际测试编译版本为0.2.1。证据为 [version-check.log](../.shared/logi-fixes-20261216/final-evidence/version-check.log) 与 [version-tests.log](../.shared/logi-fixes-20261216/final-evidence/version-tests.log)。主编独立diff确认锁文件对本批写前副本仅本包版本变化，Cargo/日志首项/README同步正确。
- 上述源码升版检查已完成，不能据此覆盖前述默认完整测试与正式发布限制。并发WebDAV仍单独验收，不算作本批已通过功能。
- 主编追加作业 `pwsh-eb8af1fd791044ef` 退出0：在0.2.1及并发测试文件最新快照上再次运行隔离恢复GUI，1项通过；Cargo metadata返回0.2.1。证据为 [version-restore-gui.log](../.shared/logi-fixes-20261216/final-evidence/version-restore-gui.log) 和同目录metadata-version.txt。完整默认测试限制、候选包实际0.2.0及未生成0.2.1分发产物的状态保持不变。

### 0.2.1 修复批次最终归档

- 升版后编译与版本测试已完成，不再处于待执行状态：上述 version-check、version-tests 的退出码均为0，app_info为2/2。旧主编另已独立核读原始输出，并严格核对本批Cargo、锁文件、日志首版本与README均为0.2.1，锁文件仅本包版本变化。该结论对应已归档的0.2.1修复批次，不覆盖后续WebDAV独立版本记录。
- 最终验证索引为 [修复验证记录](../.shared/logi-fixes-20261216/verification.md) 和 [命令退出码](../.shared/logi-fixes-20261216/final-evidence/results.txt)。新增双GUI独立复验及其实际源码快照、运行前后哈希、日志校验值见 [独立GUI验收记录](../.shared/logi-fixes-20261216/webdav-independent-20261216/acceptance.md)。恢复及WebDAV两项各自退出0，WebDAV结果作为后续功能批次证据，不追溯并入0.2.1 PATCH。
- 完整默认测试依旧未通过，无完整成功汇总；startup注册表测试失败及0xc0000005异常历史原样保留。最后输出位于native XML测试附近不能确认崩溃根因，单独通过也不能证明整套问题已闭合。原性能专家交付缺口和审查CLI未通过同样保留，不以本次回归替代。
- 本次收口只追加文档并归档，不再运行回归、派生代理或改动应用、版本及原始失败日志。源码升版与正式发布分开；本批没有生成或发布0.2.1分发产物。

## 2026-12-16：WebDAV 云端备份

- 分类为新增用户可用功能，MINOR；独立验收通过后重读当前基线 `0.2.1`，统一升至 `0.3.0`。保留已交付 `0.2.1`、`0.2.0` 的历史，不把 WebDAV 追溯计入旧版本。本次数据库格式、普通配置 JSON 与本地恢复流程保持兼容。
- 新增服务器目录、用户名和密码配置，DPAPI 整体加密保存、只读连接测试、已校验的独立 SQLite 副本上传及每日自动上传。每日功能可独立开启，成功日期落盘，同日重启不重复，失败退避 5 分钟。已有远端目录由用户预先建立，不自动清理；单份上限 256 MiB，副本未额外加密。
- 根代理最终源码检查及相关普通回归：作业 `pwsh-b3158785cf47498c` 中 `cargo check --locked` 与 `cargo test --locked webdav -- --test-threads=1` 均退出 0，7 项普通回归通过。日志为 [pre-version-check-tests.log](../.shared/webdav-final-20261216/pre-version-check-tests.log)。保留原有两个未用项警告，未增加影响本功能的编译错误。
- 用户路径独立复验：作业 `pwsh-de3318273cb04892` 串行运行恢复及 WebDAV 两个 ignored GUI，均退出 0、各 1 项通过。WebDAV 在 960×640、字号18、175%缩放、同一窗口浅深主题完成真实鼠标聚焦、密码键盘删除、开关、保存、连接、手动/自动上传、成功日持久化、滚轮、门禁与异常保留检查；完成哨兵均通过。全部 src/Cargo 运行前后哈希无差异，详情与原始日志见 [独立验收记录](../.shared/logi-fixes-20261216/webdav-independent-20261216/acceptance.md)。
- 既有本地备份恢复 21 项、备份界面状态 4 项、配置读写 12 项均有实际通过记录；测试可靠性修正及失败历史见 [WebDAV 验证记录](../.shared/webdav-final-20261216/verification.md)。最终 GUI 测试文件 SHA-256 为 `4D9865A0E201F6480056AF59CC4F3E7E9EC40CA15D647AF0CA764B4E732CD824`。
- 升版同步 Cargo、Cargo 生成的本包锁记录、日志首版本与 README 当前用法。升版后 check/app_info 及元数据核对尚待执行，结果在本节后追加，不提前记为通过。
- 保留限制：回环服务验证不代表所有真实 WebDAV 服务商兼容；未接入用户真实凭据。双应用窗口测试曾出现 GPUI 重复无障碍节点断言，最终按实际单窗口主题切换路径验证，不宣称通用多窗口问题已修复。完整默认套件仍有 startup 临时注册表键权限失败与 `0xc0000005` 进程异常，崩溃根因未确定，不称全套通过。
- 发布状态：仅源码 MINOR 交付，未生成新的 Release EXE、安装包，未提交 Git、创建标签或上传；已有0.2.0候选包不能代表0.3.0。正式发布仍需完整构建及产物/安装验证。

### WebDAV 升版后最终复验

- 作业 `pwsh-bb6fddd86c1245fb` 整体退出 0：`cargo check --offline` 实际同步本包锁文件成功，`cargo check --locked` 成功，`cargo test --locked app_info::tests -- --test-threads=1` 的 2 项均通过，测试编译版本为0.3.0。日志为 [version-check-tests.log](../.shared/webdav-final-20261216/version-check-tests.log)。
- 相对本次写前快照，锁文件仅本包版本由0.2.1变为0.3.0，没有无关依赖升级；Cargo、锁文件、日志首标题和 README 当前示例一致。`cargo metadata --locked --offline --no-deps` 返回0.3.0；`git diff --check` 通过。
- 作业 `pwsh-bd6496ff25134aae` 退出0，逐个比较全部 src 文件与独立GUI验收结束时哈希，无差异。证据为 [metadata-version.txt](../.shared/webdav-final-20261216/metadata-version.txt)、[source-consistency.txt](../.shared/webdav-final-20261216/source-consistency.txt)、final-source-hashes.csv、final-version-hashes.csv，均在同一证据目录。
- 至此 WebDAV 源码功能、相关回归、独立用户路径与版本评估已完成。完整测试失败与真实服务器/正式发布限制保持不变。
- 追加最终0.3.0冻结基线的独立双GUI复验：作业 `pwsh-7776b955e5814285` 外层及两命令均退出0，恢复向导1项通过（0.59秒）、WebDAV1项通过（2.77秒），浅深主题均完成并保留真实输入及完成哨兵。全部src及Cargo共78文件前后与落盘前哈希一致，根代理再次比较当前文件仍无差异。见 [最终冻结独立验收](../.shared/logi-fixes-20261216/gui-final-freeze-20261216/acceptance.md)。本次仅补证据，不重复升版或重跑已通过且源码未变的编译检查，既有全套/发布限制保持不变。

## 2026-12-16：网络响应正文脱敏开关（待验证）

- 范围：在「偏好设置 → 日志 → 网络诊断」增加「隐藏响应中的敏感内容」开关，默认开启。开启时沿用现有递归脱敏；关闭后只影响之后采集的响应 JSON，不影响接口业务数据和已有日志。设置提示明确说明关闭可能暴露 Cookie、Token 和签名链接，若开启正文保存会写入未加密的本地日志。
- 判断规则：响应字段名会做 ASCII 小写与 `-` / `_` 归一化后匹配敏感关键词和敏感短字段；字符串值命中 Cookie、Token、签名等关键词或 `//` 时整值替换为「[已隐藏]」；包含 `= ? : /` 等结构符的动态键直接移除。截图中 `live_url`、`cover`、`background` 的 URL 因字符串含 `//` 命中，`[已隐藏]` 是诊断正文副本的展示标记，不改变业务响应。
- 分类：新增用户可用设置，属于 MINOR；按当前基线 `0.3.0`，候选版本为 `0.4.0`。当前保留 `0.3.0`，本记录不将工作区其他未提交改动计入本次验收。
- 已完成：通过项目 `build.cmd --debug`（退出码 0）和经 `msvc-env.cmd` 初始化后的 `cargo check --locked`（退出码 0）。编译只有既有 `database.rs` 未使用导入与 `lottery_info.rs` 未使用函数两项警告；未增加新依赖。第一次未加载 MSVC 环境的直接 `cargo check --locked` 因找不到 `cl.exe` 失败，按项目环境入口重跑后通过。
- 待验证：未运行设置保存/旧配置兼容/响应脱敏开关专项回归，也未实际操作运行界面验证保存、重开后的状态和后续响应显示。完成这些回归与用户路径检查后再评估是否升版并同步 Cargo、锁文件、CHANGELOG 与 README。未完成前不得将候选版本写作已升版。
- 发布状态：未构建或发布新版本 EXE、安装包，未提交 Git 或创建标签。

## 2026-12-16：隐藏已完成的点赞和弹幕进度（实现待承接）

- 用户需求：增加独立设置，开启后隐藏已完成的点赞和弹幕任务进度；观看、未完成任务及原有提示维持展示逻辑。现有整体「显示任务进度与提示」开关不能替代该需求。
- 本轮仅完成只读定位及实现/验收简报，见 [实施简报](../.shared/medal-completed-tasks/implementation-brief.md)。未修改应用或测试源码，未启动 Cargo；已交已有会话按其权限确认承接，尚无实现或运行验证结果。
- 分类：新增用户可见设置，MINOR。当前读取源码为 0.3.0，候选 0.4.0；未升版。最终应由集成者重读实时版本并协调并发交付，不重复升版。
- 待满足：完成实现、旧偏好默认值与保存回读兼容回归、真实 GPUI 点击及卡片/宽窄列表绘制检查、最终 cargo check --locked。旧版整体显示开关的历史通过证据不能替代本项验证。
- 本项不包含 feed 分母或 hover 调整，该需求已由其他会话负责。本轮未构建、发布、提交 Git 或创建标签。
- 依赖复查：已有9ae会话回报自身仍为编排角色，且其协调结果为已知模型并发达到用户上限10，未唤醒实现者。本项仍未实现；仅本记录的 git diff --check 通过，不能视为功能验证。

## 2026-12-17：详情按房间查询全部记录（补版本同步）

- 分类：新增用户可见入口，MINOR；当前版本基线为0.3.0，候选0.4.0。0.4.0尚未保留，等待升版后的版本检查可编译运行。
- 范围：详情保留原日志查询入口，新增精确房间号查询本机保存的所有账号记录；清除旧类型、状态、日期和关键词条件并回到第一页。分页、汇总、CSV共用房间条件；可清除房间或重置全部条件。无数据格式变更。
- 主代理独立检查：最终 cargo check --locked退出0；database::tests为28通过、1既有手动基准忽略，history_toolbar_tests、history_tools::tests、record_detail::tests均退出0。新增两项精确房间回归涵盖跨账号/类型/状态/旧记录、u64边界、相似房间与文本数字排除、复合筛选、分页汇总CSV和缓存失效。证据见[命令结果](../.shared/room-records-20261216/results.txt)及同目录日志。
- 实际用户路径：开启仅测试用room-records-ui-test feature，hidden_room_records_navigate_filter_export_and_clear退出0，1项通过。真实960×640客户区、字号18、浅深主题，正在参与的等待详情、已结束和全部记录三来源共六组，验证点击入口、关详情、查询首页、下一页、CSV内容、清除应用草稿、重置、滚轮、Escape、日志草稿保持、零房间和门禁；完成哨兵通过。证据见[GUI输出](../.shared/room-records-20261216/room-history-gui-viewport.log)。
- 失败历史：首次GUI测试受通配导入的GPUI test属性宏影响而编译递归失败，改显式导入；随后旧测试root固定1200×820导致真实客户区断言失败，改仅此测试按实际viewport绘制后重跑通过，未放宽断言、未调高全局递归限制。
- 首次尝试0.4.0同步时，`cargo check --offline`退出0并将锁文件本包版本同步为0.4.0；随后`cargo check --locked`退出0。但`cargo test --locked app_info::tests -- --test-threads=1`退出101，未进入app_info用例：共享工作区并发的`src/medal_panel.rs:1228`调用不存在的`on_children_prepainted`（编译器建议`on_prepaint`）。该错误与房间查询无关，但版本专项未能完成，因此已将Cargo及锁文件恢复到0.3.0，移除未达标的0.4.0日志标题，并保留0.4.0候选待阻塞消除后重评。锁文件相对版本同步前副本仅本包版本字段变化；无依赖升级。
- 版本同步阻塞解除后，重读当前版本并再次同步，运行`cargo check --locked`、`cargo test --locked app_info::tests -- --test-threads=1`及版本元数据/日志标题核验；通过后再将本功能更新条目加入CHANGELOG并升至0.4.0。
- 再次复查：原Stateful采样方法错误已修复；在0.3.0基线上运行app_info专项仍退出101，当前阻塞为`src/medal_feed_display_tests.rs:4`的`#[test]`宏递归，未进入用例。该模块第2行`use super::*`可能引入GPUI同名属性宏，已交现有feed实现会话改为显式导入，不提高递归限制。日志见[基线复查](../.shared/room-records-20261216/app-info-baseline-recheck.log)。Cargo已释放；保持0.3.0和0.4.0候选，等待实现会话修复通知后再复验。
- 发布限制：本轮未运行全量测试或生成Release EXE、安装包，未发布、提交Git或创建标签。既有全套测试限制保持，不以本次相关回归替代。

### 补验完成：0.3.0 → 0.4.0

- 并发测试模块已由9ae会话改为显式导入，主代理在0.3.0基线上独立执行app_info专项，2项通过、退出0，原编译阻塞解除。证据：[导入修复后复验](../.shared/room-records-20261216/app-info-import-fixed.log)。
- 重新读取Cargo、锁文件、日志与README后统一升MINOR至0.4.0，更新日志只纳入本次已验收的精确房间查询。旧版本与失败历史保留。锁文件由Cargo离线同步，相对升版前副本仅本包版本0.3.0→0.4.0，无依赖更新。
- 最终0.4.0上`cargo check --offline`、`cargo check --locked`均退出0；`cargo test --locked app_info::tests -- --test-threads=1`退出0，2项通过。证据：[最终编译](../.shared/room-records-20261216/version-check-final.log)、[最终版本测试](../.shared/room-records-20261216/version-tests-final.log)。既有未使用导入/函数警告未新增；MSVC探测提示不影响退出结果。
- 六个房间查询源码SHA-256与已通过数据库/GUI验收时一致；最终Cargo元数据、锁文件本包记录、首个更新日志标题及README当前版本例子一致为0.4.0，git diff --check通过。本项版本阻塞已闭合；之前候选0.4.0与暂留0.3.0的记录为过程历史。
- 本次完成源码升版，不代表Release或安装包发布；未构建发布包、上传、提交Git或创建标签。

## 2026-12-17：中奖与事件通知文案（实现待承接）

- 用户要求：中奖标题改为“中奖提醒”，正文改为“主播名 · 抽奖标题 · 中奖详情”，删除正文中额外拼接的抽奖编号；所有事件通知去掉昵称前展示性“主播 ”前缀。日志文案保留。若有可靠本人奖品图片来源则显示，否则继续文字提醒。
- 本轮完成只读定位，任务和实施简报见 [通知实施简报](../.shared/notice-presentation/implementation-brief.md)。未修改应用源码，未执行编译、测试或界面验证。现有中奖快照未保存奖品图片，图片接入可行性仍待核实，不能以开播头像代替。
- 当前源码读取为0.4.0。文案修复候选PATCH 0.4.1；若实现新增奖品图片展示则按MINOR候选0.5.0。尚未达版本验证条件，不升版；执行时应重读实时版本并协调并发交付。
- 当前依赖：已知可见运行会话达到用户并发上限，尚未启动实现者。待有明确余量后派发共享任务task-1，再独立复核、执行相关回归和用户路径验证，完成后重新评估版本。未构建或发布EXE、安装包，无提交或标签。

## 2026-12-17：feed冻结点补充独立复验

- 本轮仅按冻结点执行验证与记录，无应用/测试源码修改，不另升版；当前源码版本0.4.0。feed功能的用户变更条目由其原集成者纳入所属交付批次，本条不擅自二次递增版本。
- 执行前核对两份SHA256与冻结回报一致：medal_feed_display_tests.rs为C0A6693B1C359511FE3A3800F099B7A5DCBBB3CAC299031C0A77CFA1661C016E，medal_panel.rs为DBE838392EE59F2CBE4651B97FCD98C1443E4EE383548BF74E3DAEF914E2E977。
- 串行cargo check --locked退出0；feed_display_uses_100_through_boundary_and_preserves_unknown_limit专项1项通过；hidden_medal_feed_hover_switches_same_line真实绘制与鼠标专项1项通过（--ignored单独运行）。浅深主题各覆盖卡片960×640字号18、窄列表960×640字号18、宽列表1510×1000字号14，共六组；每组七种边界、鼠标进入/离开、原值不变、页尾滚达及挂起清空悬浮通过，完成哨兵通过。
- 证据：[独立复验报告](../.shared/feed-verification/acceptance.md)、[GUI日志](../.shared/feed-verification/gui.log)、[逻辑回归](../.shared/feed-verification/logic.log)、[编译日志](../.shared/feed-verification/check.log)。编译仅既有两项无关警告。未运行全量测试、Release或安装验证，无提交/发布操作；本轮Cargo/GUI已释放。

## 2026-12-17：中奖与事件通知文案完成验证

- 范围：仅局部修改engine.rs，中奖通知标题改「中奖提醒」，正文为「主播名 · 抽奖标题 · 中奖详情」，去掉额外拼接的抽奖编号；发现和参与结果通知同样直接展示昵称，不额外添加「主播 」前缀。保留真实昵称中的字样、未知昵称回退、完整活动键与点击跳转；日志仍保留原主播标签和编号。本次不会重写已生成的近期通知。
- 图片评估：当前中奖快照/个人奖品解析未保留可核验的奖品图片，现有通知图片仅用于开播头像；公开来源核实未取得可靠字段样例，因此本次未实现奖品图片，继续文字通知，不宣称官方接口无图片。未将此条件性需求计作新增图片功能。
- 分类：用户可见通知展示修复，PATCH，源码从0.4.0升至0.4.1。已向并发勋章展示会话告知版本同步范围，不触碰wall_header或scope_controls，不将其他未验收改动算入本次发布条目。
- 根代理独立验证：cargo check --locked退出0；notice专项14通过；中奖持久化/推送重放去重专项1通过；hidden_viewport_builds_only_visible_items实际Windows GPUI绘制与输入1通过，覆盖提示不挤压页面、点击导航、详情关闭、滚动及浅深主题工作台；app_info专项2通过。日志与准确边界见[验收说明](../.shared/notice-presentation/acceptance.md)。未发送真实Windows通知，未逐条截图核验新文案；文案内容由上游集成回归断言核对。
- 失败历史：执行者首轮check被其他并发范围medal_panel.rs的tooltip参数类型错误阻断，未进入测试；对应问题修复后根代理完整复跑通过。根代理第一次脚本环境入口缺绝对路径失败，修正入口后完整执行退出0，失败记录未冒充通过。
- 升版后cargo check --offline同步锁文件、cargo check --locked及cargo test --locked app_info::tests均退出0（2项通过）；证据见[同步](../.shared/notice-presentation/version-sync.log)、[编译](../.shared/notice-presentation/version-check.log)、[版本测试](../.shared/notice-presentation/version-tests.log)。仅已有database.rs未用导入、lottery_info.rs未用函数警告。锁文件相对升版前副本只变更本包0.4.0→0.4.1，未更新依赖；Cargo元数据、锁文件、日志首项和README示例一致。
- 最终通知源码SHA256为599F7E3B21087AFACB572F5FAA40CBD4EDEFC4917CA643CC43C320FADF2BF25C，与已通过专项/GUI时一致。保留大量既有脏改动，未全文件格式化。只完成源码交付及相关验证，未执行全量测试、Release/安装包构建、安装验收、真实业务或发布，未提交Git或创建标签。

## 2026-12-17：工作台显示直播开播时间（验证受阻）

- 范围：从房间状态接口读取 `live_time`，支持批量接口的中国标准时间日期字符串与单房间回退接口的 Unix 秒；统一转成本机时区，拒绝零/负数、占位日期和非法值。时间随已确认直播快照传入工作台，首次查询已开播也可显示；下播、换房或换主播时清除；接口暂时省略时间时只保留同一场次已确认的服务器值。宽列表增加时间列，窄布局将时间放在标题下方，并补充离线预览样例。没有用本机发现时刻代替服务端开播时间。
- 接口证据：[只读 API 取证](../.shared/live-time/api-evidence.md)，包含截图三房间有效样例及同一房间批量日期与回退 Unix 秒对照；未使用真实账号或业务写请求。
- 分类：新增用户可见功能，属 MINOR。当前版本 `0.4.1`，候选 `0.5.0`；本次保留 `0.4.1`，不把未验证的功能写入 `CHANGELOG.md`。
- 编译检查：MSVC 路径确认后，`cargo check --tests --locked` 进入 Rust 编译，但被工作区已有的 `src/backup_bundle.rs` 类型错误和 `src/ui_log_center.rs` 测试模块路径错误阻断，见 [cargo check --tests](../.shared/live-time-check-tests.log)。`cargo check --locked` 也曾失败；对应 [cargo check 日志](../.shared/live-time-check.log) 是中间尝试，仍含后来已修正的临时 `ui_view.rs` 导入错误，不作为最终源码诊断依据。初次缺少 `cl.exe` 的环境尝试未进入项目检查，后已找到 D 盘 MSVC 工具链并重试。`cargo check --lib --locked` 不适用此无 library target 的 crate。没有运行 `cargo test` 或 GUI 测试。
- 主代理只读复核了字段从接口解析、Room/RoomSnapshot 投影到列表行的路径，以及状态切换清理逻辑；复核后移除了时间文本禁止换行样式，避免窄窗口大字号时挤压操作列。该最后布局修正未再次编译。既有编译阻塞未解除，源代码检查不作为编译或交互验收通过的证据；最小窗口、字体缩放、浅深主题、滚动及真实列表显示均未运行验证。
- 下一步：先修复并验证当前工作区中阻断编译的 `backup_bundle.rs` 与测试模块路径问题；随后在最终源码上运行 `cargo check --locked` 并通过可执行预览验证宽窄布局、时间显示与滚动。达标后重读 Cargo、锁文件、README 与日志版本，再统一升至 `0.5.0` 并补版本检查。本次未改版本号、锁文件或更新日志。
- 发布状态：未构建 Release EXE 或安装包，未发布、提交 Git 或创建标签。

### 开播时间补验进展

- 在此前最后一处换行修正后的实时工作区中，主代理独立运行 `cargo check --locked` 退出 0，日志为 [本轮编译](../.shared/live-time/check-round1.log)。此前备份组件类型错误已经由其负责范围修复；没有为此删减或禁用测试。现有五项警告位于 database、lottery_info 和 WebDAV 旧入口，与开播时间无关。
- 编译通过仅闭合生产代码编译缺口。时间解析/状态回归、宽窄列表实际绘制与输入验证继续进行；在取得这些结果以前保持 `0.4.1`，不提前记录界面验收通过。

## 2026-12-17：勋章任务耗时实时显示（待补专项验证）

- 范围：修复执行中“已耗时”只在状态变化时重算、长时间停留在旧秒数的问题。批次耗时改由内存中的单调时钟计时器提供；复用界面现有每秒 tick 更新轻量计时快照和状态文本，不推进业务/持久化版本、不复制整墙；暂停及隐藏页面期间按既有墙钟语义继续累计，任务结束后冻结最终秒数。完成、失败和冷却日志沿用冻结计时。
- 分类：兼容现有操作的用户可见修复，PATCH；当前版本 `0.4.1`，候选 `0.4.2`。本次未升版，未改 `Cargo.toml`、锁文件、`CHANGELOG.md` 或 README。
- 主代理独立执行 `cargo check --locked`：退出 0，最终源码检查成功，生成5项既有警告，涉及 `database.rs` 未用导入、`lottery_info.rs` 未用函数以及 `webdav.rs` 未用项。命令输出见 [最终编译日志](../.shared/elapsed-timer-20261217/check-final.log)。首次调用未找到 `msvc-env.cmd`，未进入编译；随后改用绝对路径初始化 D 盘 MSVC，最终命令成功。`git diff --check` 对四个计时文件退出 0。
- 计时回归：主代理最终源码上运行 `cargo test --locked medal_timer -- --nocapture --test-threads=1`，退出0，1项通过、GUI项按默认配置忽略；再运行 `cargo test --locked early_failure_freezes_elapsed_and_next_direct_run_restarts_timer -- --nocapture --test-threads=1`，退出0，1项通过。日志见 [计时单测](../.shared/elapsed-timer-20261217/timer-tests-final.log) 与 [Worker 生命周期回归](../.shared/elapsed-timer-20261217/timer-worker-final.log)。
- 实绘验证未通过：独立运行 `cargo test --locked hidden_medal_timer_ticks_pause_restore_and_freeze -- --ignored --nocapture --test-threads=1` 后，隐藏窗口和 `show=true, focus=false` 两种配置均未取得无障碍树；可见窗口重跑进入测试，但在 `src/medal_timer_tests.rs:56` 获取无障碍树时返回 None，随后进程以 `0xc0000409 STATUS_STACK_BUFFER_OVERRUN` 退出。重跑日志见 [窗口实绘](../.shared/elapsed-timer-20261217/timer-gui-final.log)。该用例没有到达秒数递增、页面隐藏恢复或结束冻结断言，不能作为用户路径通过证据。静态审查确认该 GUI 测试在等待后手动调用 `panel.tick`，即使修复 a11y 获取问题，也不覆盖父 UI 的真实自动 tick 调度。
- 结论：生产源码编译与两项计时单测通过；用户可见路径证据仍缺失，因此不升版，保留 `0.4.1`、候选 `0.4.2`。不将实绘失败归因于计时生产逻辑，也不将其记录为通过。
- 下一步：修复/替换实绘观测方式，以可复核证据覆盖真实状态显示逐秒变化、页面隐藏与恢复、任务完成后的冻结；确认自动 UI tick 后再重读 Cargo/锁文件/日志/README，若其余版本门槛也满足，再统一同步 `0.4.2`。未达标则继续保持 `0.4.1`。
- 发布状态：仅源码修改；未构建 Release EXE 或安装包、未发布、未提交 Git 或创建标签。工作区另有大量先前未提交修改，本记录只评估本次计时修复。

## 2026-12-17：勋章墙顶部布局（独立补验未通过）

- 范围：`wall_header` 与 `scope_controls` 的兼容性布局调整；分类为用户可见的小范围界面纠错，PATCH 候选 `0.4.2`，当前版本仍为 `0.4.1`。本次不纳入弹幕、WebDAV 或其他并行改动。
- 当前快照与证据：`.shared/medal-header-layout/independent-validation.md`；独立命令为 `cmd /c .shared\\medal-header-layout\\verify-review.cmd`（作业 `pwsh-eeb38127b89744c4`）。`cargo check --locked` 退出 0，范围回归 11/11、app_info 2/2；日志分别为 `review-check.log`、`review-scope.log`、`review-app-info.log`。
- 用户路径条件未满足：`review-gui.log` 记录 960×640 浅色 Cards/List 通过，但宽屏场景在实际客户区 `1442.2858×939.4286` 与请求 `1510×1000` 不一致处失败并出现 `STATUS_STACK_BUFFER_OVERRUN`。脚本外层虽然返回 0，阶段日志证明真实绘制专项失败，不能记为通过。
- 结论：不升版，保留 `0.4.1`。尚未满足 VERSIONING.md 的完整用户路径验证与风险闭合条件；不得把 0.4.2 写入 Cargo、锁文件、CHANGELOG 或 README。
- 下一步：由负责会话修正测试视口和失败退出处理，重新冻结当前快照后重跑浅深主题、960×640 字号18及宽屏字号14的真实绘制和输入检查；通过后再由集成者统一评估并同步 PATCH。未构建或发布 EXE/安装包，未提交 Git 或创建标签。

## 2026-12-17：工作台显示直播开播时间（补验通过并升版）

- 范围：工作台直播间列表显示服务端开播时间，支持批量接口 CST 日期和单房间回退接口 Unix 秒；使用本机时区显示，无效/缺失值不以发现时间代替。宽布局增加时间列，窄布局放在标题下；下播、轮播、换房及换主播会清理旧场次值。同场次暂缺时保留已确认的服务端时间。
- 分类：新增用户可见功能，MINOR；最终验收后从 `0.4.1` 升至 `0.5.0`。数据库、配置格式及既有操作保持兼容。工作区其他并发功能不计入本次验收。
- 最终工作区复验：`cargo check --locked` 退出0；`cargo test --locked engine::live_time_tests` 4/4通过；显式 ignored 的 `hidden_live_time_real_viewport_draw_scroll_refresh_expand_and_close` 1/1通过。GUI在字号18、浅/深主题及窄960×640、宽实际1442.2858×900视口完成四格矩阵，覆盖实际绘制、时间更新/清除、滚动、全屏/Esc和关闭哨兵。完整输出见 [.shared 最终验证日志](../.shared/live-time/final-workspace-verification.log)；API与源码复核及独立二进制复跑见 [.shared 验收报告](../.shared/live-time/acceptance.md)。未使用真实账号或发送业务写请求。
- 初次宽视口断言曾因宿主将请求宽度限制为1442.2858而失败；已改为依据实测视口断点验证宽布局后重跑通过。此前最终工作区检查曾因并发勋章测试文件未落盘而阻断，文件落盘后串行复验通过。两项历史失败均保留，不计为通过。
- 版本同步与复验：`cargo check --offline` 退出0并同步锁文件；升版后 `cargo check --locked` 退出0；`cargo test --locked app_info::tests -- --test-threads=1` 2/2通过；`cargo metadata --locked --offline --no-deps --format-version 1` 返回0.5.0；`git diff --check` 退出0。对应日志在 [.shared/live-time](../.shared/live-time/)。Cargo 包、锁文件本包记录、CHANGELOG 首项与 README 当前版本示例一致为 `0.5.0`。工作区本已有其他依赖差异和未提交修改，未将其作为本功能变更或验收范围。
- 并发测试编译期间还修复了 `src/ui_log_center.rs` 测试符号作用域和 `src/medal_timer_tests.rs` 对 `crate::medal` 的导入；这两处仅用于恢复工作区测试编译，不属于开播时间生产功能。
- 发布状态：完成源码 MINOR 升版；未运行全量测试、Release EXE/安装包构建、安装验收或发布，未提交 Git、创建标签或上传。现有发布产物不代表 `0.5.0`。

## 2026-12-17：勋章任务耗时实时显示（0.5.0 基线补验）

- 本次只补验“执行期间已耗时不更新”的修复；共享工作区已由开播时间功能从 `0.4.1` 升至 `0.5.0`，本会话未修改版本文件。该修复若通过完整用户路径验收，当前 PATCH 候选相应为 `0.5.1`；在此之前不升版、不把它并入已验收更新条目。
- 当前 `0.5.0` 源码上串行复验：`cargo test --locked --bin bili-lottery-desktop medal_timer -- --nocapture --test-threads=1` 退出 0，计时快照用例 1 项通过、实绘用例默认忽略；`cargo test --locked --bin bili-lottery-desktop early_failure_freezes_elapsed_and_next_direct_run_restarts_timer -- --nocapture --test-threads=1` 退出 0，Worker 冻结/下一轮重置 1 项通过；`cargo check --locked` 退出 0。输出分别见 [计时回归](../.shared/elapsed-timer-20261217/timer-tests-0.5-final.log)、[Worker 回归](../.shared/elapsed-timer-20261217/timer-worker-0.5-final.log) 和 [最终编译](../.shared/elapsed-timer-20261217/check-0.5-final.log)。编译有 5 项既有未使用项警告，未发现本次编译错误。
- 按 gpui-kit 本机 integration test 约定，用 `current_exe()` 重启精确目标测试，并仅对子进程预设 `GPUI_A11Y_ACTIVE=1`；父进程检查目标测试成功标记，避免误报零测试通过。实测仍在 `debug_a11y_tree_json()` 返回 `None` 处失败，父测试退出 101，未到达耗时增长、隐藏恢复或冻结断言。原始结果见 [隔离实绘日志](../.shared/elapsed-timer-20261217/timer-gui-isolated.log)。因此隔离修正保留为更准确的诊断方式，但没有使实绘证据通过。
- 验收边界：该实绘 fixture 单独构建 `MedalPanel`，等待后手动调用 `panel.tick`，不证明生产 `LotteryApp` 的一秒自动调度，也不驱动真实 Worker 完成或真实页面导航隐藏/恢复。主应用调度链仍须由后续独立用户路径测试覆盖；不得把本次单元回归或手动 tick 结果替代该证据。
- 结论：当前计时逻辑回归和编译通过，GUI 用户路径/自动调度证据未通过；保持共享基线 `0.5.0`，暂不升至 PATCH 候选 `0.5.1`。待无障碍实绘观测通道可用后，以真实页面自动 tick、隐藏/恢复及完成冻结验证，再依据当时实际版本重评。未运行全量测试、Release/安装包构建、发布或 Git 提交/标签。

### 最终冻结源码 GUI 专项尝试

- 在 hide-setting 源冻结后，唯一启动计时实绘专项：`cargo test --locked --bin bili-lottery-desktop -- --ignored --exact medal_panel::medal_timer_tests::hidden_medal_timer_ticks_pause_restore_and_freeze --nocapture --test-threads=1`。该命令在测试二进制编译阶段退出 101，未启动 GPUI 窗口，也未到达计时断言；原始日志为 [最终 GUI 尝试](../.shared/elapsed-timer-20261217/timer-gui-final-round.log)。
- 编译器报告 41 个错误，涉及 `ledger.rs` 的可见性重导出、`ui_feature_host.rs` / `ui_claims.rs` 的缺失类型或私有项、`ui_import.rs` 的 `Disableable` trait 未导入，以及 `webdav_transport_tests.rs` 的 `Child` 未声明为可变等。它们阻止本次 UI 验证，但本会话未改动这些源码，也未尝试修复。
- 本轮测试进程已结束且未进入窗口阶段；Cargo/GUI 槽现已释放。此次结果不改变前述结论：该修复此前单测和生产编译通过，但当前冻结工作树无法构建测试目标，实绘与自动调度证据仍未通过，因此保持 `0.5.0`，不升 PATCH。

## 2026-12-17：直播 API 请求头与 HAR 对齐

- 范围：将 B 站 API 客户端 User-Agent 对齐指定 HAR 的 Chrome 99 / HBPC 标识；API 请求 Referer 改为 HAR 中的 `https://live.bilibili.com/21692711`，并添加 HAR 实际出现的 `DNT` 与 `sec-ch-ua*` 请求头。HAR 这 13 条 API 请求均未发送 `Origin`，因此移除客户端 API 请求上的固定 Origin。没有复制 HAR 中的 Cookie、CSRF 或账号数据；未触及弹幕 WebSocket、头像下载或 WebDAV 请求头。
- 分类：兼容现有操作的用户可见网络兼容性修复，PATCH 候选 `0.5.1`。当前源码基线 `0.5.0`；暂不升版，需在最终共享工作区上完成 `cargo check --locked` 与相关 HTTP 请求回归后再评估。
- HAR 证据：`D:\miniscale\下载\live.bilibili.com.har` 共 13 条请求，含 12 条 GET 与 1 条 POST；HAR 中一致的 User-Agent、Referer、DNT、sec-ch-ua、sec-ch-ua-mobile、sec-ch-ua-platform 已作为依据。Content-Type 仅在表单 POST 中出现，由 reqwest 的 form 编码器继续按实际请求生成；HAR 未提供 Origin、Accept、Accept-Language 或 Accept-Encoding 的显式值，本次未伪造这些头。
- 验证：本轮未执行编译或测试。共享工作区已有大量未提交改动，且本次开始时 `src/api.rs` 与 `src/room_socket.rs` 已被修改；已限定编辑在 API 客户端请求头及本条评估记录，交付前需核对最终差异。当前尚无最终代码编译或 HTTP 请求运行证据。
- 发布状态：未修改 Cargo、锁文件、CHANGELOG 或 README；未构建、发布、提交 Git 或创建标签。

## 2026-12-17：隐藏已完成点赞和弹幕进度（独立复验未完成）

- 范围：新增本机显示偏好 `hide_completed_task_progress`；默认关闭并兼容旧偏好 JSON，仅隐藏同日且 `Progress.done=true` 的点赞/弹幕任务行。观看进度、跨日待获取、原有空任务语义和备注/失败文案保留；卡片、宽列表、窄列表在全部可隐藏行消失时不附加任务容器/任务列。事件发布沿用父 UI 的 dirty 保存和 `PreferenceWrite` 重试路径。
- 分类：新增用户可见设置，属 MINOR。共享工作区已由其他批次同步到 `0.5.0`；本轮不重复升版，不修改 `Cargo.toml`、`Cargo.lock`、`CHANGELOG.md` 或 README。
- 当前 `0.5.0` 独立 Cargo 复验：`cargo check --locked` 退出 0；完成语义单测 1/1；`ui_layout::tests` 9/9；`preference_write` 2/2。日志和本轮源码指纹见 [hide-setting 最终复验目录](../.shared/medal-completed-tasks/verification-20261217-final/)。编译只有 5 项既有未使用项警告。
- GUI 证据未通过：显式运行隐藏窗口实绘与鼠标切换用例时，进程以 Windows `0xc0000409`（记录为 `-1073740791`）退出，未到达可访问性树、几何、点击和完成哨兵断言。结果见 [GUI 结果](../.shared/medal-completed-tasks/verification-20261217/gui-result.json)。因此没有把浅/深主题、卡片/窄/宽列表、实际空容器尺寸或端到端点击持久化标为通过。
- 源码只读复核确认 Option 任务容器补丁已覆盖卡片与两种列表的空区域结构，事件链仍接入 `MedalFilters`、父 UI dirty 和既有 flush/retry。剩余缺口包括真实 GUI 观测、anchor=3 几何断言、点击到父 UI 偏好及磁盘重载的专项证据、整体详情开关组合和切页保留。
- 结论：保持 `0.5.0`，当前不宣称 hide-setting 完整验收，也不升至新版本。若未来作为独立批次补齐用户路径证据，应以当时实时版本重新评估 MINOR 候选（当前基线下通常为 `0.6.0`，合并交付时按同批最高级别统一处理）。未构建或发布安装包，未提交 Git、创建标签或上传。
- 续做复核补充：新增几何/开关组合测试后，主代理对完成语义测试、偏好 roundtrip、显式 ignored GUI 用例及 `cargo check --locked` 各发起一次独立命令；四条均退出 101，分别在 crate 编译阶段被其他工作区模块错误阻断（测试构建报告 40 项、普通构建报告 34 项），未到达 hide-setting 测试函数。日志、文件指纹及错误边界见 [续做编译阻断记录](../.shared/medal-completed-tasks/verification-20261217-final/followup-compile-block.md)。因此本轮新增测试未能编译或运行；早先成功验证仅适用于当时的测试源码快照。当前仍保持 `0.5.0`，不升版。
- 解除共享槽冻结后的再复验：当前源码上 `cargo check --locked` 退出 0（12.64 秒，10 项未使用项警告）。随后用完整模块前缀运行 `cargo test --locked --bin bili-lottery-desktop "medal_panel::medal_completed_tasks_tests::" -- --nocapture --test-threads=1`，退出 101；test binary 构建因 `ledger.rs` 中 5 处 `legacy` 未定义调用及 `webdav_transport_tests.rs` 的 `child` 未声明为可变而失败，共 6 项错误，未执行任何 hide-setting 测试。本次未重跑 GUI。原始日志及复验后源码指纹见 [续做复验记录](../.shared/medal-completed-tasks/verification-20261217-resume/resumption-report.md)。本次生产构建成功不抵消测试构建阻断；不修复外围源码、不升版，版本保持 `0.5.0`。

## 2026-12-17：WebDAV GUI runner cmd quoting fix

- 范围：修复 `scripts/test-webdav-gui.ps1` 启动 `cmd.exe` 时的参数传递；保留带空格 `msvc-env.cmd` 路径、PowerShell 5.1/7 兼容、标准输出/错误捕获和原生退出码行为。同步更新 `scripts/test-webdav-gui.md` 说明。
- 分类：开发测试脚本修复，不改变应用用户行为或发布产物；不升版，保持当前源码版本。未修改 Cargo、锁文件、CHANGELOG 或 README。
- 已验证：PowerShell parser 通过；Windows PowerShell 5.1 使用 `-ExecutionPolicy Bypass` 的 `-DryRun` 与 `-ValidateOnly` 均退出 0；PowerShell 7 的 parser、`-DryRun` 与 `-ValidateOnly` 均退出 0。两种 DryRun/ValidateOnly 输出均明确 `Cargo was not started`。
- 未执行：Cargo、GUI、MSVC 初始化和真实带空格路径运行均未执行，故不将脚本实际启动测试记为通过。旧失败日志 [webdav-gui-test-20261217-192252.log](../target/tmp/webdav-gui-test-20261217-192252.log) 保留作为修复前证据。

## 2026-12-17：工作台直播间批量管理

- 范围：在工作台直播间列表增加批量管理模式，支持按当前筛选结果全选/取消、批量开启或关闭开播提醒，以及确认后从监控配置移除所选房间；删除会同步清理对应提醒配置并保留历史抽奖记录。筛选变化会收缩现有选择，执行操作及确认删除时重新验证选择仍属于当前筛选和分组。
- 分类：新增用户可见功能，候选 MINOR `0.6.0`；当前 `0.5.0` 不升版。
- 已验证：中间一轮使用项目 MSVC 环境脚本运行 `cargo check --locked` 退出 0；`cargo test --locked --bin bili-lottery-desktop room_filter::tests -- --test-threads=1` 通过 5/5；`rustfmt --check --edition 2021 src/ui_room_batch.rs` 退出 0。筛选测试只验证筛选算法，不等同于批量操作端到端覆盖。
- 未通过/缺口：最新一次 `cargo check --locked --bin bili-lottery-desktop` 失败，报错在当前未跟踪的 `src/ui_feature_host.rs:151`：`id` 在异步闭包中 move 后又使用。该文件不属于本次批量管理改动，本轮未修改它；因此当前工作树不能确认整体构建通过。隐藏窗口 UI 回归 `hidden_viewport_builds_only_visible_items` 也运行失败，GPUI entity update 报“LotteryApp while it is already being updated”，随后测试进程以 `0xc0000409` 退出；无法据此确认批量选择、提醒保存或批量删除的真实 UI 路径。尚无独立批量操作状态测试或可执行程序鼠标路径证据。两项失败的来源尚未确认，故按未闭合验证缺口处理。
- 结论：保持 `0.5.0`；补齐针对批量选择范围、提醒配置更新/保存失败、删除确认与取消行为的回归，并在可运行的 GUI 测试中验证入口、筛选收缩选择和操作结果后，重新评估 `0.6.0`。本轮未构建或发布安装包，未提交 Git、创建标签或上传。

## 2026-12-18：隐藏已完成点赞和弹幕进度（追加独立复验）

- 当前工作区版本仍为 `0.5.0`，本轮不改版本文件。该设置是新增用户可见入口，候选级别仍为 MINOR；由于用户路径/GUI 验收未完成，不满足 `VERSIONING.md` 的升版门槛。
- 独立执行 `cargo check --locked` 退出 0（10.13 秒）；专项非 GUI 模块 `medal_completed_tasks_tests` 为 2 passed、0 failed、1 ignored；偏好保存/重载与旧 JSON 默认值各 1/1 通过；PreferenceWrite 重试及退出补写各 1/1 通过。逐项命令、退出码、时长和日志见 [2026-12-18 hide-setting 复验目录](../.shared/medal-completed-tasks/verification-20261218/) 及其中 [`round-result.md`](../.shared/medal-completed-tasks/verification-20261218/round-result.md)。
- 本轮再次运行 ignored 的真实 GUI 用例。窗口和 a11y 树已建立；测试在 `src/medal_completed_tasks_tests.rs:79` 以 `0xc0000409` 退出。随后只读复核发现此处通过全树 `contains("弹幕进度")` 判断任务行，但设置控件文案“隐藏已完成的点赞和弹幕进度”包含相同子串，故当前失败更可能是断言范围过宽；此结论须经修正后的实测确认，当前 GUI 证据不计通过。未修改应用/测试源码，也未重复启动 GUI。
- 剩余门槛：由授权实现/测试编辑者将 GUI 文本断言限定到实际任务行或节点，重跑后检查 anchor=3 几何、卡片及宽窄列表/主题/字号矩阵和两开关交互；另需补正式 LotteryApp 父层事件至 preference dirty、磁盘 flush、重载的独立验证。具体返工项见 [2026-12-18 返工单](../.shared/medal-completed-tasks/rework-20261218.md)。生产编译与非 GUI 回归通过不能替代这些用户路径证据。
- 版本及发布状态：保持 `0.5.0`，MINOR 候选未升版；未构建发布产物、未提交 Git、未创建标签。

## 2026-12-18：存储单位显示项（真实 UI 路径未验收）

- 基线与源码：Cargo 当前基线保持 `0.5.0`。独立复验材料记录本项源码 SHA-256 为 `1833836C13241760385D7A2E6694DD64199A4E4102FE6F61AA1A871CF39E7978`，与冻结值一致；本条不重复计算。
- 验证：`cargo check --locked` 退出 0；存储单位专项 5 项测试通过（5 passed、0 failed），另有 `malformed_names_and_byte_boundaries` 单项复跑通过（1/1）。命令输出见 [cargo-check.log](../.shared/storage-units-review-20261218/cargo-check.log)、[storage-tests.log](../.shared/storage-units-review-20261218/storage-tests.log) 与 [unit-test.log](../.shared/storage-units-review-20261218/unit-test.log)。编译有 5 项既有未使用项警告；测试构建有 1 项未使用导入警告。
- 未通过/缺口：真实 UI 用户路径尚未验收。曾尝试启动现有 `target/debug/bili-lottery-desktop.exe`，未观察到窗口，随后未找到该进程；没有保存原生退出码或启动错误，不能据此诊断启动失败，也不能作为 UI 通过证据。因此不能将 UI 路径或功能整体标记为通过。更完整的限制与待执行 GPUI 路径见 [独立复验更新](../.shared/storage-units-review-20261218.md#L50-L60)。
- 结论：存储单位项的 PATCH 候选为 `0.5.1`，但保持当前版本 `0.5.0`，本轮不升版。待应用可稳定启动后，在最终共享源码上实测存储单位页面/路径并留存结果，再重评 PATCH；未满足前述验证条件不得升版或宣称完整验收。未据此构建 Release、发布产物、提交 Git 或创建标签。

## 2026-12-18：存储单位复验结论补记

- 版本评估：当前 `0.5.0`，本项为兼容现有操作的用户可见显示修复，PATCH 候选为 `0.5.1`。
- 相关验证：存储专项 5 项测试、完整 `ui::view::storage::tests::` 测试和精确 `malformed_names_and_byte_boundaries` 测试均退出 0；`cargo check --locked` 也退出 0。可复核日志见 [storage-units-review-20261218](../.shared/storage-units-review-20261218/)。
- 用户路径缺口：当前 `target/debug/bili-lottery-desktop.exe` 启动后立即退出，未形成可观察的存储弹窗窗口，因此入口、十进制单位显示、关闭、重开和滚动均未完成真实用户路径验收。该缺口不能由源码测试或编译结果替代。
- 结论与补验条件：本轮保持 `0.5.0`，不升版、不宣称完成。待当前源码可稳定启动后，使用隔离数据实际打开“账号与数据 → 数据占用”，核对总量/分类/最近备份的 `KB`、`MB` 等单位，并验证关闭、重开和滚动；留存运行结果后再重新评估 `0.5.1`。本补记未修改 Cargo、CHANGELOG、README 或其他并发会话的版本变更。

- 实绘设施复核：已确认 `storage-usage` 可调用 `show_storage`，`storage-scroll` 可捕获实际滚动句柄，且 `window.has_active_dialog` 可确认对话框状态；但现有隐藏测试没有 GPUI 文本/无障碍树采样接口，也没有 `storage-close` 按钮的绘制边界或可定位句柄。因此在不增加专用 `cfg(test)` hook 的前提下，仍不能可靠证明实际绘制出的单位文字或完成实际关闭点击；这些能力缺口也不能记为 UI 通过证据。

- 后续补验记录：隐藏 GUI 测试现已通过无障碍树检查实绘 `MB`/`KB`，并以测试专用 bounds 捕获关闭按钮；同时修正异步 `window.update` 的嵌套 `Result` 传播。定向测试串行复跑两次均退出 1，最后日志 `.shared/storage-units-review-20261218/storage-gui-final.log` 明确失败于“存储正文滚轮输入未移动 DIALOG_SCROLL”；增加第二帧重绘仍未解决。此失败不证明产品滚动功能本身失效，但测试尚未证明滚动验收项，因此完整 UI 路径仍未通过。本轮未运行 `cargo check --locked`。`Cargo.toml` 当前显示 `0.5.1`；本记录未修改版本文件，且未核验该版本变更与本项是否由同一集成批次完成，故不据此宣称本项已满足升级验证门槛或完成交付。

- 2026-12-18 后续滚动诊断：独立复跑 `.shared/storage-units-review-20261218/storage-gui-mousemove.log` 先在旧版绘制采样断言退出 1；修正采样代码后，`.shared/storage-units-review-20261218/storage-gui-sampling.log` 确认实绘无障碍树中存在 `MB`/`KB` 且关闭按钮 bounds 已采集，但仍在滚动 offset 断言退出 1。去除 MouseMove 预定位后，`.shared/storage-units-review-20261218/storage-gui-final-2.log` 再次于“存储正文滚轮输入未移动 DIALOG_SCROLL”退出 1。另有较早的 `.shared/storage-units-review-20261218/storage-gui.log` 记录该测试曾通过一次；因随后同测试多次失败，结果不稳定，不能视为可重复的完整路径验收。
- 结论维持：单位文本与关闭按钮的实绘检查已通过，但滚动交互没有稳定通过，PATCH 候选仍未满足完整用户路径门槛；不据此升版或宣称完成。需继续诊断 GPUI 当前 hit-test 路由/事件时序，或在稳定可观察的实际窗口中复验入口、单位文本、滚动及关闭。未运行新的 `cargo check --locked`，本补记未改 Cargo、锁文件、CHANGELOG、README 或其他版本文件。

## 2026-12-18：勋章 API Referer 按 HAR 补充对齐

- 本条是对 2026-12-17「直播 API 请求头与 HAR 对齐」记录的独立补充。基于 `likeReportV3.har`、`webHeartBeat.har` 和 `GetActivatedMedalInfo.har`，勋章点赞 `likeReportV3`、网页心跳 `webHeartBeat`、勋章详情 `GetActivatedMedalInfo` 以及勋章墙 `MedalWall` 的 API Referer 使用 `https://t.bilibili.com/`；其他 API 保留 `https://live.bilibili.com/21692711`。
- 本轮只增加 `src/api.rs` 的静态 endpoint Referer 条件；未复制 HAR 中的 Cookie 或 CSRF 值，未改 WebSocket Origin 或其他代码。当前源码版本仍为 `0.5.0`，兼容性修复的 PATCH 候选为 `0.5.1`，本轮不升版。
- 验证：未运行测试、编译或构建；待集成者在最终共享工作区上完成相关 HTTP 请求回归及版本门槛检查后再评估 `0.5.1`。未构建或发布安装包，未提交 Git 或创建标签。

## 2026-12-18：仓库改动审阅续验与编译阻断修复

- 工作区包含大量跨会话未提交改动，本轮没有冻结最终提交，审查覆盖为差异盘点与风险导向抽样；不能将抽样审查描述为逐行审完所有修改。
- 修复 `src/database.rs:706` 检索候选构造缺少闭合括号导致的编译错误。该处仅补齐语法括号，不改变运行逻辑。修改前精确同步测试构建报 `mismatched closing delimiter`；修改后 `cargo check --locked` 退出 0（5 项未使用/死代码警告）。
- 默认系统 TEMP 下，`backup_sync_` 测试因 `src/webdav.rs:246` 的测试 Sandbox `create_dir_all` 报 Windows `PermissionDenied`，没有进入数据库同步业务逻辑。将子进程 `TEMP`/`TMP` 指向工作区隔离目录后，精确同步测试 1/1 通过，完整 `cargo test --locked backup_sync_ -- --nocapture --test-threads=1` 退出 0：22 passed、0 failed、1 ignored（ignored UI 测试需要 Windows 图形环境）。环境根因未独立确诊，没有修改系统 ACL。
- 正确性只读审阅者按风险抽样检查同步导出/应用、备份恢复、账号登录与自动取关等路径，没有发现新的可确证逻辑、并发、数据完整性或契约缺陷；这不是全量逐行证明。性能审查仅完成数据库/日志/定时器窄范围静态复核，状态 partial；本轮没有 CPU、RSS、功耗、端到端延迟实测，不声称优化或降耗效果。详情及限制见 `.shared/performance-review-close-20261218.md` 与 `.shared/verification-resume-20261218.md`。
- **版本：保持 0.5.0。** 语法修复本身不改变用户行为；虽然本轮同步核心专项通过，但本次修改没有形成全批次交付验收。版本规则中的最终工作区 `cargo check --locked`、所有本批功能相关回归、用户路径验证和范围风险闭合条件尚未整体满足，工作区仍有未验收并发改动。若后续单独完成兼容的用户可见修复，PATCH 候选为 `0.5.1`；若与本批新增功能一起验收，则按最高变更级别重评，候选可能为 `0.6.0`。没有改 Cargo.toml/Cargo.lock/CHANGELOG 版本，没有构建 Release、打包、提交、打标签或发布。

## 2026-12-18：HAR 请求头校准

- 本批范围限定为 `src/api.rs` 的 HTTP API 请求头及 `src/medal_api_tests.rs` 的回环回归测试。四个 HAR 覆盖的勋章端点（点赞、观看心跳、已激活勋章信息、勋章墙）使用 `https://t.bilibili.com/` Referer；其他 API 使用 `https://live.bilibili.com/`，不再把样本房间 `21692711` 固定套给所有请求。HTTP API 不添加 Origin；弹幕 WebSocket 的 Origin 未改动。
- HAR 对照确认 User-Agent 为 Chrome 99/HBPC 值，DNT 为 `1`，`sec-ch-ua*` 仅包含 `sec-ch-ua`、`sec-ch-ua-mobile`、`sec-ch-ua-platform` 三项，值与代码一致；HAR 请求均未出现 Origin，也未复制 Cookie 或 CSRF 会话值。
- 独立验证：最终 `0.5.1` 代码的 `cargo check --locked` 退出 0（日志 `.shared/har-headers-review-20261218/final-version-verification.log`）；`cargo test --locked api::medal_tests::har_headers_use_t_referer_only_for_target_medal_endpoints -- --exact --nocapture --test-threads=1` 实际 1 passed、0 failed，覆盖 7 个本地回环 HTTP 请求；`cargo test --locked app_info::tests -- --nocapture --test-threads=1` 实际 2 passed、0 failed（两项测试日志 `.shared/har-headers-review-20261218/verified-tests.log`）。最初短测试名配合 `--exact` 的命令实际运行 0 个测试，已用上述完整名称重跑，不作为通过证据。
- `git diff --check` 通过，`cargo metadata --locked --no-deps --format-version 1` 确认本包版本为 `0.5.1`，锁文件本包版本、更新日志首个标题及 README 示例一致。编译仍有非本批的未使用导入/死代码警告，MSVC 初始化输出 vswhere 查找提示但后续编译和测试均成功；未进行真实账号联网操作，未构建 Release 或发布安装包，未提交 Git 或创建标签。
- **版本：`0.5.0` → `0.5.1`。** 这是兼容现有配置和操作的用户可见请求兼容性修复，已完成本批编译、实际请求回归与版本信息检查，满足 PATCH 条件；工作区其他未验收改动不纳入本批声明。

## 2026-12-18：复验接续与工具链阻塞

- 本轮保持应用源码冻结，未运行 Cargo，也未更改版本文件。只读检查确认 `src/database_sync.rs` 的旧同步决定恢复逻辑及对应 `src/backup_sync_tests.rs` 回归用例已在工作区；两文件均未跟踪，`git diff --check` 对它们不提供内容校验。记录的 SHA-256：database_sync.rs 为 `7AEA67E35FE9FFDADDA324436C2582D39743E35D3638D7A4511E9A8669674C6E`，backup_sync_tests.rs 为 `1AFA082458421DD6F6B11B92942CD2282E2FBCA537C7012C0D2530C16276C5BA`。
- `git diff --check -- src/database_sync.rs src/backup_sync_tests.rs src/ui_feature_host_tests.rs src/record.rs` 退出 0；因相关 Rust 文件含未跟踪文件，该结果仅覆盖 Git 纳入差异检查的内容。脚本 `pwsh -NoProfile -File .\\scripts\\test-webdav-gui.ps1 -ValidateOnly -TimeoutMinutes 30` 退出 0，且脚本明确报告 Cargo 未启动；它只验证 GUI 测试命令与交互会话前置条件。
- 最新可用的最终快照复验日志中，`cargo check --locked` 与 Data、WebDAV、feature-host 测试都在进入应用代码编译前被 `vswhom-sys` 找不到 `cl.exe` 阻断；日志为 `.shared/final-cargo-test-current.log`、`.shared/verify-data-sync-20261218-023759.log`、`.shared/verify-webdav-20261218-023803.log`、`.shared/verify-feature-host-20261218-023808.log`。随后只读探测以 `BILI_VS_DIR=D:\Microsoft Visual Studio\18\Community` 调用 `msvc-env.cmd`，确认 `cl.exe`、`rc.exe`、`mt.exe`、`fxc.exe` 均可用；脚本仍报告缺少 `vswhere.exe`，但不影响这四个工具的发现。此前命令没有给出有效应用编译或业务测试结果，旧业务通过数不能视为当前快照结果。GUI 测试本轮未运行。
- 既有 Data 专项 22 passed、1 ignored 与历史 `cargo check` 退出 0 是较早快照证据；旧 WebDAV 专项曾有 3 项失败；历史 GUI 回归有断言失败并以 `STATUS_STACK_BUFFER_OVERRUN` 退出。这些结果均未由本轮复验收敛，仍是验收缺口。
- 性能审查范围仍为 `.shared/performance-review-close-20261218.md` 所述局部静态分析及历史合成查询测量；没有当前整应用 CPU、RSS、端到端延迟或功耗数据。WebDAV 静态安全复核见 `.logistics/runs/20261217-043108-2b8ba0-master/security-final-review.md`，不代表动态测试通过。
- **版本：保持 `0.5.1`。** 旧同步决定兼容性修复暂列 PATCH 候选 `0.5.2`；当前 `cargo check --locked`、对应回归和整批最终快照验证未满足，且 UI/GUI 缺口仍在，按 `VERSIONING.md` 不升版。MSVC x64 与 Windows SDK 工具现已可由项目脚本探测；待解除现有 Cargo 冻结后，需在源码冻结状态下串行运行最终 check、Data/WebDAV/feature-host 专项及 WebDAV GUI 回归，保存每条命令的真实退出码和日志，再重新评估版本。
- 2026-12-18 03:14 起检测到另一会话正在同一工作区运行 `cargo test --locked database::tests::short_search_postings_upgrade_v1_atomically_and_follow_writes -- --exact --nocapture --test-threads=1`（Cargo PID 23788/18176，Rustc PID 11192）。本协调会话未启动或终止该作业，也未将其结果计入本批验收；必须等该作业结束后再做独占串行复验。

## 2026-12-18：授权后的最终快照复验

- 用户已明确解除 Cargo 冻结；应用源码在复验期间保持冻结。复验前置 SHA-256 已记录，关键文件包括 `src/database.rs`=`32860E44F16DF2848E22A2CFC62CB1C915C27059347CD0251F9E27B7C572C293`、`src/database_sync.rs`=`7AEA67E35FE9FFDADDA324436C2582D39743E35D3638D7A4511E9A8669674C6E`、`src/webdav.rs`=`4ECA1A2D6C06CDEB51753A7703BB6A67C45670BD0EF46E678EEF39F182568BA1`、`src/ui_feature_host_tests.rs`=`029DBACA4674216D25725BC78A232C73105E28BCAC00938396849B44AC4B1CA3`、`src/record.rs`=`2292B27445B4DCF63547259C6B3DBC59ECCEF225632DDBCD573A731ED7CF316D`。工作区其他既有修改和未跟踪文件均保留。
- 串行 `cargo check --locked` 退出 0，日志为 `.shared/revalidation-check-20261218-0315.log`；完成应用编译，仅有既有未使用代码警告。
- 串行 Data 专项 `cargo test --locked backup_sync_ -- --test-threads=1` 退出 101，日志为 `.shared/revalidation-data-20261218-0316.log`：24 项中 2 passed、21 failed、1 ignored。21 项均在 `src/webdav.rs:246` 因 Windows `PermissionDenied`（OS code 5）失败，不能判为业务通过。
- 串行 WebDAV 专项 `cargo test --locked webdav_ -- --test-threads=1` 退出 101，日志为 `.shared/revalidation-webdav-20261218-0317.log`：9 项中 3 passed、5 failed、1 ignored；5 项同样在 `src/webdav.rs:246` 因 Windows `PermissionDenied`（OS code 5）失败。
- 串行 feature-host 专项 `cargo test --locked feature_host::tests:: -- --test-threads=1` 退出 0，日志为 `.shared/revalidation-feature-host-20261218-0318.log`：10 passed、0 failed。
- 实际 GUI 脚本 `pwsh -NoProfile -File .\\scripts\\test-webdav-gui.ps1 -TimeoutMinutes 30` 退出 1，协调日志为 `.shared/revalidation-gui-20261218-0319.log`，原始证据为 `target/tmp/webdav-gui-test-20261218-032358.log`。`hidden_webdav_controls_draw_input_save_test_and_upload` 断言“应发布可恢复备份清单”失败，随后 Cargo 以 `STATUS_STACK_BUFFER_OVERRUN`（`0xc0000409`）退出；GUI 回归未通过。
- 性能审查仍限于 `.shared/performance-review-close-20261218.md` 记录的局部静态分析与历史合成查询数据；本轮没有当前整应用 CPU、RSS、端到端延迟或功耗测量。WebDAV 安全静态复核仍见 `.logistics/runs/20261217-043108-2b8ba0-master/security-final-review.md`，不能替代动态回归。
- **版本：继续保持 `0.5.1`。** 旧同步决定兼容性修复仍只是 `0.5.2` PATCH 候选；虽然 check 与 feature-host 专项通过，但 Data/WebDAV 动态专项和 GUI 回归均失败，不能声称全项目验收通过，也不升版。
- 本轮复验已在当前共享源码上完成独占串行窗口：隔离 `TEMP/TMP` 后短词 posting 专项 `1 passed、0 failed`，20,000 行历史检索 benchmark `1 passed、0 failed`；真实输出与哈希见 [五项复验摘要](../.shared/repair-validation-20261218/round-result.md)。默认 TEMP 的同一短词专项在夹具目录创建处返回 Windows `PermissionDenied (code 5)`，未修改 ACL。
- 启动项真实后端测试仍为 `6 passed、1 failed`，失败在创建隔离易失注册表键时 `0x80070005`，未进入产品删除路径；Toast 隔离子进程三项测试 `3 passed`、退出码均为 0，但旧同进程 `0xc0000005` 没有 WER、dump 或调用栈；viewport ignored GUI 测试在无障碍树 hook 处以 `0xc0000409 / STATUS_STACK_BUFFER_OVERRUN` 退出，真实身份断言未执行。
- **版本保持 `0.5.1`。** 本轮未闭合启动项、viewport、全套 Cargo 或完整用户路径门槛，不升版、不构建发布包、不提交 Git、不创建标签；合成 benchmark 不能作为整应用性能达标证据。

### 2026-12-18 复验失败只读定位补记

- 复用最终快照失败证据：Data 21 项及 WebDAV 5 项均在 `Sandbox::new()` 创建测试临时目录时收到 Windows `PermissionDenied`；GUI 在检查 UI 上传错误消息前先因缺少 `/bili-backup-` 清单 panic，随后进程以 `0xc0000409` 结束。没有 Cargo 重跑或应用源码改动。详细证据边界与只读诊断见 [复验失败定位记录](../.shared/revalidation-diagnosis-20261218.md)。
- Temp/TMP 指向用户 Local Temp，当前 ACL 显示用户有 FullControl；仍未确证目录创建失败根因，也没有证据区分 GUI 上传失败来自产品业务、fixture 或运行环境。后续隔离 TEMP/TMP 的独立结果仅涵盖数据库短词检索用例和合成基准，未重跑 `backup_sync_` / `webdav_`；不能将其外推为 WebDAV fixture 错误已解决。不能据此宣称 WebDAV 业务缺陷已定位或 GUI 回归通过。
- 已记录 WebDAV 及 GUI 测试源码哈希，保持 `0.5.1` 与 `0.5.2` PATCH 候选。后续复验仍受用户此前 Cargo 冻结要求约束；只有明确授权后，才可串行诊断实际测试进程 Temp/TMP 与完整 OS 错误，之后重跑 check、Data/WebDAV/feature-host 专项及 GUI 回归，并根据结果重新评估版本。性能范围仍以 `.shared/performance-review-close-20261218.md` 为准，不包含当前整应用资源测量。

## 2026-12-18：隐藏已完成勋章任务进度续验与版本评估

- 本项只读审查确认 `src/medal_panel.rs` 仅在开关开启且 `Progress.done` 为真时隐藏点赞/弹幕任务，观看任务、未完成任务、跨日待获取提示与失败备注仍保留；`src/ui_layout.rs` 新字段以默认 `false` 兼容旧配置，`src/ui.rs` 订阅更新筛选偏好并标记待写入。独立静态审查未发现应用过滤或事件接线缺陷。
- 修复了 `src/medal_completed_tasks_tests.rs` 的 GUI 断言：原先对整棵无障碍 JSON 搜索“点赞进度/弹幕进度”会误命中设置项文案；现按 root/children 遍历可达节点，并匹配 Label 的精确 aria.value。修正后文件 SHA-256 为 `DF4E52FA07FEB6F1C2361229BD37DEF1327A8D1475E3DD602F58457DDE644C42`。该文件当前未跟踪，审查基于直接读取和哈希，不把普通 `git diff` 空结果当作内容证据。
- 当前快照 `cargo check --locked` 退出 0，日志为 `.shared/medal-completed-tasks/verification-20261218/continued-cargo-check.log`；有 5 条现有未使用/死代码警告，初始化阶段还报告找不到 `vswhere.exe`，但后续编译成功。应用相关快照 SHA-256：`src/medal_panel.rs`=`4650ABFA170162C904116B02DFC5DAA4AEBB2AE432E10131DEA51902CE7627F8`、`src/ui_layout.rs`=`EF0584005F03E90A16A6974EF124F82C9344DC799CCA62E840AF31E9B17A007D`、`src/ui.rs`=`61E622E89CCFD48934BC67EF6A730E00AFD6D7AD8EC65C10E033202CD723A16A`。
- 当前快照专项纯逻辑/偏好测试已实际通过：2 passed、0 failed、1 ignored，日志为 `.shared/medal-completed-tasks/verification-20261218/continued-unit-tests.log`；ignored 项是本项真实绘制/点击回归。首次运行 ignored GUI 用例因测试直接替换列表后未清空 SearchCache，测试已补上夹具缓存失效（SHA-256 `D94B59EC412676757018175F78EEE5E3AAC3A479F91ADD00A51C5D9D98170D30`）。随后增加列表顶部复位及滚动到第三条数据行的夹具（SHA-256 `35ED88259985DC5C9ADBC0781ADA3B2CB7B0B98519305E45DFA418A9DD71FBEE`），重跑仍因 GPUI debug a11y 检查 `Duplicate a11y node id: #12486189419619495199` panic，进程以 `3221226505`（`0xC0000409`）退出；日志为 `.shared/medal-completed-tasks/verification-20261218/continued-gui-test-scroll-fixed.log`。开启 `RUST_BACKTRACE=1` 重跑确认相同 ID 冲突，但裁剪后的 Rust 回溯只到 GPUI 的 `A11yNodeBuilder::can_push` 和 `Stateful<Div>::prepaint`，未给出应用元素调用点；日志为 `.shared/medal-completed-tasks/verification-20261218/continued-gui-a11y-backtrace.log`。GUI 证据仍未通过，重复节点具体来源待定位。夹具当前 SHA-256 经复核为 `35ED88259985DC5C9ADBC0781ADA3B2CB7B0B98519305E45DFA418A9DD71FBEE`。当前仍没有 LotteryApp 父层点击→dirty→磁盘 flush→`Preferences::load` 端到端证据。
- **版本：保持 `0.5.1`。** “新增隐藏已完成点赞和弹幕进度设置”属用户可见新增功能，完整验收后的候选为 MINOR `0.6.0`。目前 GUI 矩阵和父层持久化验证未完成，暂不修改版本号、更新日志首标题或版本示例；补验并冻结交付快照后重新评估。没有构建 Release、打包、提交 Git、创建标签或发布。

## 2026-12-18：待参与红包显示计划参与时间

- 范围：待参与红包存在有效的自动参与计划时，卡片时间显示本机本地时区格式的“计划参与 YYYY-MM-DD HH:MM:SS”；只对仍为 `found`、开奖时间在未来且计划时间尚未到达的记录显示。计划到期、取消、出队、记录结束或刷新参与后不保留陈旧显示。计划时间只存于进程内映射，不进入账本记录、JSON、备份或同步格式。
- 分类：修复现有待参与卡片缺少已调度时间的用户可见问题，兼容修复，PATCH 候选 `0.5.2`。
- 独立验证：最终快照 `cargo check --locked` 退出 0（`.shared/lottery-plan-cargo-check.log`）；`cargo test --locked planned_time_mapping_follows_shortening_pop_cancel_and_drop -- --nocapture` 退出 0，1 passed（`.shared/lottery-plan-map-test.log`）；`cargo test --locked refresh_deadlines_skip_static_rows_but_cover_counts_and_visible_timing -- --nocapture` 退出 0，1 passed（`.shared/lottery-plan-display-test.log`）；`cargo test --locked record_json_keeps_the_legacy_field_order_and_omits_empty_info -- --nocapture` 退出 0，1 passed（`.shared/lottery-plan-record-test.log`）；新增展示断言 `cargo test --locked planned_participation_time_is_visible_only_for_actionable_discoveries -- --nocapture` 退出 0，1 passed（`.shared/lottery-plan-visible-label-test.log`），验证计划文案只对可执行的 found 发现显示；`git diff --check -- src/record.rs src/lottery_timing.rs src/lottery_display.rs src/engine.rs` 退出 0。编译包含工作区已有未使用导入和死代码警告，没有本补丁新增错误。
- 未满足：没有用本次最终源码和实际桌面窗口执行待参与红包卡片的真实显示/更新时间交互路径验证；没有验证完整应用启动、窗口布局或真实参与链路。单元测试与编译不能替代这些界面证据。
- 版本结论：保持 `0.5.1`，候选 `0.5.2`。根据 `VERSIONING.md`，界面补丁尚未达到版本升级所需的用户路径验证条件，因此不改 Cargo、锁文件、更新日志首标题或版本用法示例。补充实际界面验证后重新评估；未构建 Release、打包或发布。

## 2026-12-18：接手跨会话工作区后的定向修复（保持 0.5.1）

- 范围：只处理当前源码可证实的逻辑、可靠性、安全与资源问题：计划参与时间只对 `red`/`anchor` 生效；旧类型记录不再使同步导出和可选备份包失败；备份包配置导入强制恢复系统浏览器并清空播放器程序路径；恢复确认弹窗复用滚动句柄；房间快照、监控启停或配置保存后收缩批量选择并按可见选择禁用操作；勋章任务指标标签 ID 纳入指标名，修复重复无障碍节点；日志归档容量检查限频到 60 秒并将超限删除批次上限提高到 65536 行；备份回滚错误保留自动回滚错误链；WebDAV GUI 脚本保留原生退出码。
- 分类：兼容现有配置、账本和同步格式的用户可见缺陷修复及性能/安全修复，PATCH 候选 `0.5.2`。当前保持 `0.5.1`，未修改 `Cargo.toml`、`Cargo.lock`、`CHANGELOG.md` 或 README 当前版本示例。
- 已验证：`cargo check --locked` 退出 0，仅保留既有 5 项未使用/死代码警告；`app_info::tests` 2/2；记录计划时间回归 1/1；`backup_sync_` 完整专项 24 passed、0 failed、1 ignored，含新增旧类型导出/备份包回归与配置净空断言；`log_db` 容量回收 1/1；`log_archive::tests` 16/16；勋章真实 GUI `hidden_completed_task_progress_draws_and_toggles_in_wall_layouts` 1/1（此前重复无障碍节点导致 `0xc0000409`）；恢复向导 GUI `hidden_restore_wizard_reloads_selected_backup` 1/1；日志详情 GUI 滚轮路径 1/1；WebDAV GUI runner `-DryRun` 通过且未启动 Cargo。命令输出保存在本轮会话的 `target/tmp/verify-*.log`、`target/tmp/storage-debug.log` 与 `target/tmp/log-detail-gui.log`。
- 性能证据边界：日志容量整理改为低频检查并减少单轮删除批次数，但未执行整应用 CPU、RSS、功耗或前后延迟基准；不能声称已量化降低整机资源占用。安全残余风险仍包括：受控回环 HTTP Basic Auth 明文、WebDAV 远端副本未做应用层加密、用户关闭响应脱敏后可能保存原文、发布包未签名。
- 未通过/缺口：存储弹窗真实 GUI 用例 `hidden_storage_capacity_units_scroll_and_close_button` 仍退出 101，实绘 MB/KB 和可滚动范围正常，但在正文中心派发滚轮后 `DIALOG_SCROLL.offset()` 仍为 0；未确认是测试输入命中还是产品嵌套滚动问题，不把该路径记为通过。批量房间选择裁剪与恢复弹窗滚动句柄修复没有各自独立的 GUI 交互断言；未运行全量默认测试、WebDAV GUI 实际运行、Release 构建或安装验证。
- 版本结论：保持 `0.5.1`，`0.5.2` 仅保留为候选；待补齐存储弹窗与批量管理用户路径、在最终共享快照上重跑相关回归后再重评。未构建发布产物、未提交 Git、未创建标签或上传。

## 2026-12-18：验收收尾、版本 0.6.0 与 Windows 安装包交付

- 范围：本批统一验收并合并交付工作区已有改动。新增用户可见功能为工作台直播间批量管理（按当前筛选全选/取消、批量开关开播提醒、确认移除房间并保留历史记录、筛选/状态/配置变化后收缩选择）与勋章墙「隐藏已完成的点赞和弹幕进度」设置（默认关闭、本机保存、兼容旧偏好，保留观看进度、未完成任务、跨日待获取及备注提示）。同时包含兼容性修复：计划参与时间仅对 `red`/`anchor` 生效且只显示于可执行的待参与发现；旧类型记录在同步导出/可选备份包中保留合法类型；备份包导入强制系统浏览器并清空播放器程序路径；恢复确认弹窗复用滚动句柄；备份自动回滚失败保留原始错误与回滚错误链；勋章任务指标无障碍节点 ID 纳入指标名；日志容量检查降频到 60 秒、单轮删除上限提高到 65536 行；WebDAV GUI runner 保留 Cargo 原生退出码。另修复 WebDAV 同步与回环代理测试夹具在 Windows 上 `accept` 继承非阻塞模式导致偶发连接中止的问题，以及勋章计时 GUI 夹具的实绘状态采样。
- 分类：新增用户可用功能与同批修复合并交付，按最高级别 MINOR，源码由 `0.5.1` 升至 `0.6.0`。`Cargo.toml`、`Cargo.lock`、`CHANGELOG.md` 首个版本标题与 README 当前版本示例已同步为 `0.6.0`，未升级无关依赖。
- 编译与全量测试：最终源码 `cargo check --locked` 退出 0（5 项既有未使用/死代码警告）；`cargo test --locked --bin bili-lottery-desktop app_info::tests -- --nocapture --test-threads=1` 2 passed、0 failed；最终 `build.cmd` 退出 0，完整默认测试 709 passed、0 failed、20 ignored（日志 `.shared/final-20261218/final-build.log`、`full-test-3.log`）。
- 真实 GUI 回归：15 项 ignored GUI 用例均已单独执行并通过，包括勋章已完成任务进度、勋章任务详情开关、弹幕候选选择/滚动/取消、勋章 feed hover、勋章计时暂停/恢复/冻结、备份同步 GUI、直播开始时间视口、日志页面最小窗口、日志详情滚轮、恢复向导、存储容量单位/滚动/关闭、工作台可见项与批量选择状态、趋势图切换持久化、房内全部记录（`--features room-records-ui-test`）、WebDAV 控件输入/保存/连接/手动与自动上传（`scripts/test-webdav-gui.ps1` 实际运行 1 passed/0 failed，浅深主题 960x640 字号 18），以及 WebView2 登录隐藏窗口启动。证据位于 `.shared/final-20261218/gui-*.log`、`.shared/final-20261218/gui-webdav.log`、`target/tmp/storage-gui-640.log`、`target/tmp/viewport-gui-batch.log`、`target/tmp/log-detail-gui.log` 与 `target/tmp/verify-*.log`。此前记录中存储 GUI 滚动失败的结论已由后续 960x640/字号 18 实跑通过更新，不再作为未通过项。
- Release 与打包：最终 `build.cmd` 完成全量测试、Release 构建和 `verify-admin-manifest.cmd` 清单校验（退出 0，嵌入 `requireAdministrator` 与 `PerMonitorV2`）；`dist\bili-lottery-desktop.exe` 文件/产品版本均为 `0.6.0.0`，SHA-256 为 `E935E5BB341D9B6735556762FBA890B5136652ECF68C977439F502FD4C252057`。`package.cmd -SkipBuild` 退出 0，生成最终 `bili-lottery-desktop-0.6.0-windows-x64-portable.zip`（SHA-256 `a5cef705bf8593c3c9587e024be6b009b2c90e429084b59045936c1483828e8a`）与 `bili-lottery-desktop-0.6.0-windows-x64-setup.exe`（SHA-256 `76c4280339291aabe6d5e8ea46d504542ff542898c1f3431ffaffe4cb188ada9`），`SHA256SUMS.txt` 与实算一致；ZIP 仅含 EXE 与使用说明，包内 EXE 哈希与 `dist` 一致。`-SkipBuild` 复用的是此前同一最终源码刚由 `build.cmd` 生成的 Release EXE，不是旧版本改名。
- 安装权限与隔离验证：按用户要求将 `packaging/windows.iss` 的 `PrivilegesRequired` 由 `lowest` 改为 `admin`，同步更新安装说明与打包文档。非管理员静默运行安装包在当前会话会因 Inno Setup 6.7.4 创建 HKCU 卸载键/临时目录被拒（错误 5；最小 Inno Setup 探针与旧 0.3.0 安装包同样复现）而失败，属于当前环境限制；UAC 提升后管理员安装成功（`.shared/final-20261218/installer-test/install-final.log` 记录 `User privileges: Administrative`、`Administrative install mode: Yes`、写入 HKLM 卸载项），隔离目录安装文件齐全且版本为 `0.6.0.0`。以隔离 `LOCALAPPDATA` 启动安装后的 EXE，进程保持运行并创建窗口「B站直播抽奖助手」，隔离数据目录生成 `BiliLotteryRust\logs.db`；管理员卸载退出 0（`uninstall-final.log`），安装目录与 HKLM 卸载项被清理，隔离数据目录保留。强制 `RunAsInvoker` 非管理员兼容启动时出现托盘图标注册拒绝访问提示，正常管理员启动路径不受影响。
- 发布状态与边界：完成源码 MINOR 升版、最终 Release、便携 ZIP、管理员安装包、SHA-256 清单和隔离安装/启动/卸载验证。未提交 Git、未创建标签、未上传发布；未执行真实账号业务请求，未做整应用 CPU/RSS/功耗基准。发布包仍未签名；已记录残余风险仍包括受控回环 HTTP Basic Auth 明文、WebDAV 远端副本未做应用层加密、用户关闭响应脱敏后可能保存原文。

## 2026-12-18：GitHub Actions 自动打包与发行版工作流

- 范围：新增 `.github/workflows/release.yml`，推送到 `main` 或手动触发时在 `windows-latest` 上安装 Rust MSVC 工具链与 Inno Setup，解析 `Cargo.toml` 的 `[package].version`，运行 `package.cmd` 完成测试、Release 构建、清单校验与打包，再创建或更新 `v<版本>` GitHub Release，上传安装版、便携 ZIP 与 SHA-256 校验文件，发布说明取自 `CHANGELOG.md` 对应版本段落。同步在 `docs/guides/packaging.md` 与 `VERSIONING.md` 记录自动发布入口。属于开发工具与 CI 变更，不改变应用行为或发布产物内容。
- 分类：不升版，保持 `0.6.0`；未修改 `Cargo.toml`、`Cargo.lock`、`CHANGELOG.md` 或源码。
- 已验证：本地 `pwsh` 对工作流中全部 5 个 `run` 块做语法解析均通过；`Cargo.toml` 版本解析得到 `0.6.0`，`CHANGELOG.md` 版本段落提取成功，`release-notes.md` 模板生成内容正确。未在 GitHub 托管运行器上实际执行该工作流，Windows 运行器上的 Inno Setup 安装、测试与发布创建行为尚未实测。
- 交付边界：工作区中 `packaging/`、`package.cmd`、`build.cmd`、`msvc-env.cmd` 等仍为未跟踪或已修改状态，需随本次改动一并提交并推送到 GitHub 后工作流才能运行；未执行 Git 提交、打标签或发布。安装包仍未签名，CI 不包含人工安装/启动验证。

## 2026-12-18：日志中心界面与其他页面风格统一

- 范围：仅调整 `src/ui_log_center.rs` 的日志中心界面：`运行动态 / 历史日志` 分段切换改为与其他页面一致的分段切换器（`p_1`、`gap_1`、`rounded_lg`、描边容器、选中项主题强调色、按钮 `rounded_md`）；筛选卡片内边距统一为 `p_3`；`上次运行` 开关改为与「只看中奖」「即将开奖优先」一致的 ghost 切换按钮。不改变筛选、查询、分页、导出或清理逻辑。
- 分类：兼容现有操作的界面一致性修正，PATCH，由 `0.6.0` 升至 `0.6.1`；`Cargo.toml`、`Cargo.lock`、`CHANGELOG.md` 首个版本标题与 README 当前版本示例同步为 `0.6.1`，未升级依赖。
- 编译与回归：最终源码 `cargo check --locked` 退出 0（5 项既有未使用/死代码警告），日志 `.shared/logcenter-ui-check.log`；`cargo test --locked ui::view::log_center::tests` 9 passed、0 failed、2 ignored，日志 `.shared/logcenter-ui-unit-tests.log`；隐藏窗口 GUI 用例 `hidden_log_pages_render_at_minimum_window_size` 1 passed（960x640、字号 18、浅深主题，含日志归档查询与行选择），日志 `.shared/logcenter-ui-gui-test.log`；`hidden_lottery_network_history_search_and_detail_at_minimum_viewport` 1 passed（960x640、字号 18、浅深主题，含搜索、异步详情、复制、滚轮与 Esc），日志 `.shared/logcenter-ui-gui-test2.log`。
- 说明与边界：测试期间其他并发会话正在修改 `src/ui_view.rs` 等文件，本次修改的 `src/ui_log_center.rs` 保持独立；没有运行全量默认测试、Release 构建、打包或发布，也未直接启动受保护的桌面程序截图；界面外观一致性依据代码样式对照与上述真实绘制/输入测试确认。

## 2026-12-18：直播间列表标题与开播时间分列

- 范围：仅调整 `src/ui_view.rs` 中工作台直播间列表与表头：移除窄宽度/大字号下把标题和开播时间叠进同一单元格的堆叠分支，始终显示「主播 / 房间号」「直播间标题」「开播时间」「直播状态」「连接」「操作」六列；列宽按当前字号 rem 自适应压缩（可用宽度不足 48rem 时使用紧凑列宽并隐藏工具栏文字标签），标题列使用正文色单行截断，表头与数据行对齐，批量管理的勾选框列与表头对齐。`src/ui_live_time_tests.rs` 同步更新真实绘制断言与测试钩子；不改变筛选、分组、批量管理、开播时间数据来源与保存逻辑。
- 分类：兼容现有操作的小范围界面纠错/优化，PATCH，由 `0.6.1` 升至 `0.6.2`；`Cargo.toml`、`Cargo.lock` 本包版本、`CHANGELOG.md` 首个版本标题与 README 当前版本示例同步为 `0.6.2`，未升级依赖。并发会话已在本轮期间完成其 0.6.1 日志中心改动，本记录只评估本项列布局改动。
- 验证（最终代码）：`cargo check --locked` 退出 0（5 项既有未使用/死代码警告），日志 `.shared/room-columns-final-check.log`；`cargo test --locked app_info::tests -- --nocapture --test-threads=1` 2 passed、0 failed，日志 `.shared/room-columns-app-info.log`；`cargo test --locked ui::view::room_column_tests -- --nocapture` 1 passed、0 failed，日志 `.shared/room-columns-final-unit.log`；隐藏窗口 GUI 回归 `ui::view::live_time_tests::hidden_live_time_real_viewport_draw_scroll_refresh_expand_and_close` 1 passed（浅深主题 × 960×640/字号 18 与 1700×900 折叠侧栏，共 4 组；断言 5 列不重叠、开播时间与表头对齐且独立于标题列、滚轮、刷新、全屏/Esc），日志 `.shared/room-columns-final-gui.log`。
- 预览验证：用本次源码构建 debug EXE 并以隔离 `LOCALAPPDATA` 启动 `--preview`（1200×820 逻辑窗口），实际截图确认「主播 / 房间号」「直播间标题」「开播时间」「直播状态」「连接」「操作」各自成列且对齐，截图存档 `docs/room-columns/room-list-columns-preview.png`；预览进程已关闭。
- 发布状态：未运行全量默认测试、Release 构建、打包或发布，未提交 Git 或创建标签；测试期间其他并发会话正在修改工作区文件，本记录只对应上述列布局改动。

## 2026-12-18：自动发布脚本中文路径编码修复

- 范围：仅为 packaging/package.ps1 恢复 UTF-8 BOM；package.cmd 使用 Windows PowerShell 5.1，原无 BOM 的 UTF-8 脚本会按运行器 ANSI 编码读取，使“使用说明.txt”路径乱码。远端运行 50308869825 已完成默认测试、Release 编译和清单校验，在 Copy-Item 使用说明处失败。
- 验证：Windows PowerShell 5.1 在 .build-temp/packaging-encoding-20261218 隔离目录运行 package.ps1 -SkipBuild -PortableOnly 及完整安装包打包均退出 0；ZIP 含 EXE 和正确中文名称的使用说明，两种包 SHA-256 与清单一致。复用既有 0.6.0 EXE 仅用于脚本验证，不视为当前应用代码已重新编译或发布。未安装该测试包。
- 版本：纯脚本编码兼容修复，保持工作区应用版本，未修改 Cargo、锁文件或更新日志；远端仅有已提交的 0.1.0 源码，自动发布仍以该版本为准。遵照用户要求只提交相关脚本，不提交此本地记录及其他应用改动。远端修复后全流程结果待核验。

## 2026-12-18：勋章墙顶部紧凑布局与调试构建栈溢出修复

- 范围：仅调整勋章墙界面与对应实绘测试（`src/medal_panel.rs`、`src/medal_selection.rs`、`src/ui_render_tests.rs`）。顶部卡片改为紧凑多行：账号统计与已开启的自动任务状态合并，常用操作按钮同行；移除单独占一行的「弹幕与选项」折叠入口，任务弹幕输入与手动任务范围同排并自适应换行，自动任务设置改为标签与复选框同行，本轮执行标签与统计胶囊同行；内外边距由 12/8 收紧至 8/4，移除多层分隔线占位，筛选卡片同步收紧。业务事件、禁用条件、tooltip、任务范围与弹幕预览确认逻辑保持不变。
- 崩溃修复：用户反馈调试程序点击勋章墙闪退。事件日志显示异常 `0xc000041d`（崩溃转储位于系统 CrashDumps），以隔离 `LOCALAPPDATA` 启动 `--preview` 并实际点击勋章墙稳定复现，stderr 报 `thread 'main' has overflowed its stack`。临时追踪点定位到 `wall_header` 内构造任务范围按钮时主线程栈耗尽；将顶部卡片拆分为 `wall_summary`、`wall_actions`、`wall_task_row`、`wall_auto`、`wall_stats`、`wall_status`、`wall_filter_card`、`wall_empty` 等小函数并改用分段构建，降低单帧调用栈占用。修复后同一点击路径不再闪退，`RUST_MIN_STACK=1048576` 下实绘测试也通过。
- 分类：兼容现有操作的界面优化与用户可见闪退修复，PATCH，由 `0.6.2` 升至 `0.6.3`；`Cargo.toml`、`Cargo.lock` 本包版本、`CHANGELOG.md` 首个版本标题与 `README.md` 当前版本示例同步为 `0.6.3`，未升级依赖。
- 编译与版本一致性（最终源码）：`cargo check --locked` 退出 0（5 项既有未使用/死代码警告），日志 `.shared/medal-compact-20261218/version-check.log`；`cargo build --locked` 退出 0（调试程序更新为 0.6.3），日志 `final-build.log`；`cargo test --locked app_info::tests -- --nocapture --test-threads=1` 2 passed、0 failed，日志 `version-app-info.log`；`cargo metadata --no-deps --format-version 1 --offline` 返回 `0.6.3`，`CHANGELOG.md` 首个版本标题与 README 示例均已核对；相关文件 `git diff --check` 退出 0。
- 真实 GPUI 回归：`hidden_medal_task_details_toggle -- --ignored --nocapture --test-threads=1` 在最终源码上 1 passed、0 failed，覆盖浅深主题 × 卡片 960×640/字 18、列表 960×640/字 18、列表 1510×1000/字 14 共 6 组，包含实际鼠标切换、偏好事件、切页保持、页尾滚达及新增的宽屏「手动任务范围与任务弹幕同排」「自动任务设置标签与开关同排」实绘断言，日志 `final-render.log`；`RUST_MIN_STACK=1048576` 下同一用例通过，日志 `render-stack1m.log`。另三项真实绘制回归 `hidden_medal_feed_hover_switches_same_line`、`hidden_completed_task_progress_draws_and_toggles_in_wall_layouts`、`hidden_danmaku_candidates_select_scroll_and_cancel` 各 1 passed、0 failed，日志 `render-feed.log`、`render-completed.log`、`render-danmaku.log`。单元测试 `medal_selection` 11 passed/1 ignored、`medal_panel::tests` 20 passed、`medal::tests` 8 passed，日志 `unit-selection.log`、`unit-panel.log`、`unit-medal.log`。
- 预览验证：用最终源码构建的 0.6.3 调试 EXE，以隔离 `LOCALAPPDATA` 与内存预览数据启动 `--preview`，通过无障碍点击进入勋章墙并切换浅深主题，进程保持存活响应，无网络或真实账号业务请求。最终浅色截图 `preview-light-v0.6.3.png`（侧栏显示 `v0.6.3`，顶部操作区紧凑、范围与弹幕同排、自动设置同行）；修复后另存 `preview-light.png`、`preview-dark.png` 供深浅主题对照，均位于 `.shared/medal-compact-20261218/`。预览进程已关闭。
- 未验证/边界：未运行全量默认测试、Release 构建、安装包打包或安装行为验证；预览模式禁用真实点赞、查询任务和弹幕发送，真实账号任务执行路径不在本次验证范围。工作区原有大量未提交改动未纳入本次记录或宣称验收。
- 发布状态：仅源码与调试构建验证，未构建或发布新的 Release EXE/安装包，未提交 Git、创建标签或上传。

## 2026-12-19：中奖通知奖品图片与本地缓存

- 范围：中奖系统通知读取对应开奖记录里的奖品图片来源，并在 Windows Toast 使用 hero 图片；中奖记录和发现红包通知将图片地址随通知队列携带，避免账本视图尚未刷新时因查询不到记录而漏图。人气红包（含发现提示）使用指定固定图 `https://i0.hdslb.com/bfs/live/3ac6dc0ee94f052aa58a502762ab4c8ea77e07f3.png`；亲密度红包不显示奖品图。主播头像仍保留独立圆形展示。图片只请求官方 `hdslb.com` HTTPS 子域、禁止重定向、不带账号 Cookie；限制响应与解码尺寸、缓存 256×256 PNG，按来源摘要复用并最多保留 128 个缓存文件。图片下载失败时继续显示文字通知。
- 分类：新增用户可见的系统中奖通知图片功能，属于 MINOR；以本次读取的 `0.6.3` 为基线，候选 `0.7.0`。尚未升版，未改 Cargo、锁文件、CHANGELOG 或 README。
- 最终编译：项目 `msvc-env.cmd` 环境下 `cargo check --locked` 退出 0。输出日志为 [奖品图片最终验证日志](../target/prize-image-final.log)。初始化时脚本提示缺少 `vswhere.exe`，但找到 MSVC 编译工具并完成检查；仅有现存 `ledger.rs`、`lottery_info.rs`、`webdav.rs` 警告，没有本次新增编译错误。
- 最终专项回归：同一日志中，奖品来源/红包固定图/亲密度无图 1/1；天选中奖图片安全校验 1/1；缓存来源校验、PNG 尺寸限制、命中复用、坏缓存拒绝与最多 128 项清理 4/4；通知图片随入队和应用内回退保留 1/1；通知发现记录完整身份与红包固定图 1/1；中奖持久化/重放去重 1/1；Windows Toast XML 的 hero 图片 1/1；`app_info::tests` 2/2。另一次首次 discovery 测试因新测试夹具未复制主播名而失败，修正夹具后上述最终重跑通过；失败不是产品代码路径的通过证据。
- 独立只读审查指出派发时重新从 `shared.records` 查询会与发现先通知、后写入账本形成竞态；已改为将经校验的可选图片 URL 放在 Notice 中并增加待取图门禁，修复该竞态和队列通知重复派发顺序风险。另为哈希缓存增加 128 项上限；两项均有本批专项回归覆盖。
- 未验证/边界：未实际触发 Windows 系统通知或用最终桌面窗口核对 hero 图片显示；未对当前真实直播开奖响应执行图片下载。当前实现只为系统 Toast 与兼容托盘气泡使用奖图，应用内 Footer 通知仍为原有文字展示。现有输入截图证明红包 `icon_url` 与奖项 `gift_pic` 字段样例，但未验证其他响应变体。没有运行全量测试、Release 构建、安装包打包/安装验证。
- 版本结论：按 `VERSIONING.md` 新增用户可用展示能力应升 MINOR，但缺少最终用户路径验证，因此保持 `0.6.3`，暂不升至候选 `0.7.0`。补做桌面系统通知实际显示检查后重新评估，并按最终验收结果决定是否更新 Cargo、锁文件、CHANGELOG 与 README。
- 发布状态：仅源码与定向回归验证；未生成/发布新 EXE 或安装包，未提交 Git、创建标签或上传。

### 集成复验补充

- 在隔离的 `TEMP`、`TMP`、`LOCALAPPDATA`、`APPDATA` 和 `USERPROFILE` 目录中，按 `call .\\msvc-env.cmd && cargo check --locked` 编译通过；仅有既有未使用变量/未使用项警告。未隔离环境的首次全量测试因系统临时目录 ACL 返回“拒绝访问”，不作为代码失败结论。
- 修正两处既有断言以明确奖品图片这一新增持久化展示元数据：稀疏红包记录现在允许固定红包图使 `LotteryInfo` 非空；部分/超限开奖名单回归只比较除图片元数据外的状态字段。最终 `cargo test --locked --bin bili-lottery-desktop -- --test-threads=1` 退出 0，`717 passed、0 failed、20 ignored`。
- 该复验仍未触发真实 Windows Toast 或下载真实直播开奖图片，故不改变 `0.6.3` 基线及 `0.7.0` 候选，不提前写入 CHANGELOG 或升版；Release/安装包未重新构建。

## 2026-12-19：修复通知奖品图取图触发 panic 导致自动退出

- 现象与定位：用户反馈最新版隐藏到托盘或保持窗口显示，运行一段时间后程序自动退出。事件日志 Application Error 记录 `bili-lottery-desktop.exe` 0.6.3.0 异常代码 `0xc0000409`（`ucrtbase.dll`，时间戳 `0x6b258e12` 的本地构建，与 `D:\BiliLotteryRust` 当前旧 0.6.3 可执行文件不同）；`%LOCALAPPDATA%\CrashDumps` 中 16:04:55、16:26:09、16:38:09、16:50:12、16:53:42 五份转储的崩溃线程均为 Rust panic 展开后进入 `__scrt_unhandled_exception_filter` → `ucrtbase!terminate` → `ucrtbase!abort` → `__fastfail(FAST_FAIL_FATAL_APP_EXIT)`。`logs.db` 显示各次崩溃前 1–3 秒均出现“发现抽奖”或“红包开奖核对”日志，即新加入的奖品图片通知派发路径。对照源码，`src/ui.rs` 在 GPUI `background_executor()` 上直接 `.await` 了 `prize_image::cached_image`，后者在非 Tokio 运行时中调用 `tokio::time::timeout` 与 `reqwest`，会触发 panic；GPUI `BackgroundExecutor` 使用自有调度器，项目其他网络任务均通过 `login::run`、`medal_avatar::live_profile`、`webdav_sync` 自建 Tokio 运行时。
- 修复：`src/prize_image.rs` 拆出内部异步 `cached_image_async`，公开同步入口 `cached_image` 自建单线程 Tokio 运行时并 `block_on` 后 `shutdown_background`，保留 6 秒超时、官方 CDN 校验、256×256 PNG 缓存与 128 项上限；`src/ui.rs` 后台任务改为调用同步入口，结果仍交回界面线程派发通知。图片下载失败仍回退文字通知。
- 分类：用户可见崩溃修复，PATCH；当前源码同时包含尚未升版的奖品图片通知 MINOR 功能（上一记录候选 `0.7.0`，仍缺真实 Windows Toast 奖品图显示验证），合并评估最高级别为 MINOR，候选仍为 `0.7.0`。本次未升版，保持 `0.6.3`，未改 Cargo、锁文件、CHANGELOG、README。
- 验证（最终源码）：`cargo check --locked` 退出 0（既有 5 项未使用/死代码警告），日志 `.shared/crash-exit-20261219/final-check.log`；`cargo test --locked prize_image::tests` 5 passed / 0 failed / 1 ignored（新增普通后台线程无 Tokio 上下文用例通过），日志 `final-tests.log`；`cargo test --locked prize_image::tests -- --ignored --nocapture` 1 passed（真实 GPUI 后台执行器运行缓存命中路径），日志 `final-tests.log`；`cargo test --locked notification::tests` 11 passed；`cargo test --locked lottery_result::tests` 14 passed；`cargo test --locked app_info::tests -- --test-threads=1` 2 passed。`cargo build --release --locked` 退出 0，生成含修复的本地 Release EXE，日志 `final-release-build.log`。
- 未验证/边界：未在真实账号直播开奖或红包发现上触发系统通知；未执行真实 Windows Toast 奖品图显示检查（上一功能缺口仍在）；未运行全量测试、打包或安装验证；未替换 `D:\BiliLotteryRust` 中正在运行的旧 0.6.3 安装或执行发布。
- 发布状态：仅源码修复、定向回归和本地 Release 构建；未提交 Git、创建标签或上传发布。

## 2026-12-19：升版 0.7.0

- 范围：按用户要求将本批包含系统中奖与发现红包通知奖品图片功能（上一记录候选 `0.7.0`）及通知后台取图触发 panic 自动退出修复（PATCH）的变更合并升版。
- 分类：合并评估取最高级别 MINOR，由 `0.6.3` 升至 `0.7.0`；`Cargo.toml`、`Cargo.lock` 本包版本、`CHANGELOG.md` 首个版本标题与 `README.md` 当前版本示例同步为 `0.7.0`，未升级依赖，历史记录保留。
- 编译与版本一致性（最终源码）：隔离 `TEMP`/`TMP` 等环境变量下 `cargo check --locked` 退出 0；`cargo test --locked app_info::tests -- --test-threads=1` 2 passed、0 failed；`cargo metadata --no-deps --format-version 1 --offline` 返回 `0.7.0`。日志 `.shared/crash-exit-20261219/version-0.7.0-check.log`。
- 相关回归：同日志 `cargo test --locked prize_image::tests` 5 passed、0 failed、1 ignored；`--ignored --nocapture` 的 GPUI 后台执行器用例 1 passed；此前同源修复验证的 `notification::tests` 11 passed、`lottery_result::tests` 14 passed。未隔离 `TEMP` 时曾因系统临时目录 ACL 返回拒绝访问导致 3 项缓存测试失败，改用 `.shared/test-env-0.7.0` 隔离目录后全部通过，失败不作为代码通过证据。
- 未验证/边界：未执行真实 Windows Toast 奖品图显示检查，未运行全量测试、Release 构建、安装包打包或安装验证。
- 发布状态：本地源码与版本记录已更新，按用户明确要求提交并推送至 `origin/main`；推送后由 GitHub Actions 自动构建与创建/更新 `v0.7.0` Release，远端结果待核验。

## 2026-12-19：勋章点赞请求排查（实现受阻，未升版）

- 范围：对照用户抓包只读核对点赞请求和响应处理路径，排查业务码 `-352`，没有修改应用源码、测试、依赖或版本。具体证据边界与后续工作单见 [点赞排查检查点](like-request-investigation.md)。
- 分类与版本：本轮只有排查文档，不触发升版，保持 `0.7.0`。后续若完成并验证兼容的用户可见请求/响应修复，候选为 PATCH `0.7.1`，须依据届时实时工作区重新评估。
- 发现：两条抓包点赞字段一致，但请求上下文及响应编码不同；主代理用只读脚本独立将一条 Brotli 响应解码为 `code=0`，另一条明文响应是 `-352`。用户后续 DevTools 截图显示对应请求的 Cookie 数量为 27 与 3、请求头数量为 42 与 11，并可见额外 Cookie 名称（见排查检查点，UID 后缀已脱敏，未记录值）；源码核对发现内置验证登录流程只从 nav URL 提取 `SESSDATA`、`bili_jct`、`DedeUserID` 三项。Api 随后对不同 API 主机复用同一 Cookie 字符串；因此简单把额外值追加到全局 Cookie 会扩大到其他主机的发送范围。具体应按目标 URL 对照 Cookie 的作用域并安全设计按主机发送，尚未证明哪个额外字段为点赞所需或导致 `-352`。主代理核对当前 Api 响应路径直接将接收字节交给 JSON 解析，没有显式按 Content-Encoding 解码。潜在 Cookie/压缩兼容差异均须通过安全字段对照和本地回环验证，不能宣称已证明任一项能消除明确返回的明文 `-352`.
- 验证状态：文档编辑后 `git diff --check` 退出 0；应用源码无差异。主代理在未修改的 `0.7.0` 基线上用绝对路径调用 `msvc-env.cmd`、隔离 TEMP/TMP 与离线依赖运行 `cargo test --locked --offline --bin bili-lottery-desktop api::medal_tests:: -- --nocapture --test-threads=1`，退出 0、11 passed、0 failed、728 filtered。该结果只确认当前基线，不是修复后验证；没有最终代码变更可编译/回归。此前子代理使用不正确的相对脚本路径导致 MSVC 初始化失败，未运行测试，不作通过证据。
- 阻塞：当前会话及通用子代理均限于编排与验收，不能修改应用代码；独立执行器调用失败，没有代码修复可验收。待有实现权限的执行者接手本地回环复现、受限解码与契约校准后，需完成最终编译、相关成功/失败路径回归和独立审查，再评估升版。
- 发布状态：未进行真实账号业务请求，未构建、打包、提交、打标签或发布；不把本次文档作为问题已修复的声明。

## 2026-12-20：直播间点击详情（执行受阻，未升版）

- 需求：列表隐藏房间号，点击主播或标题查看详情；详情显示原始/规范房间号、完整标题、直播和连接状态、服务端开播时间及开播时长。
- 本轮只完成源码定位与验证方案，没有修改本需求的应用代码。独立 Codex 执行器以 product-error 失败，Claude Code 执行器以 invalid-result / exit code 1 失败；失败后 git status 与基线一致，既有 API 等并发修改保留，不属于本轮验收。
- 时间约束：engine.rs 的 room_live_time_in 已将服务端日期/时间戳转为系统本地时区显示字符串，时长不能再次按上海时区解析；必须处理非法、未来、离线与 DST 歧义，不以本机观测时间冒充开播时间。
- 分类：计划新增用户可用功能属于 MINOR，候选 0.8.0；当前保持 0.7.0。本轮未执行 cargo check、相关测试或真实绘制/输入验证，未达到升版条件。
- 接续：实现点击入口与独立详情展示，补时间边界和隐藏窗口输入绘制回归，再独立执行最终编译、相关测试与浅深主题/最小窗口/字号18的点击、关闭和滚动验证；届时重新读取工作区版本并评估，不覆盖并发编辑。
- 发布状态：未构建、打包、提交、打标签或发布。

### 实现与验证续记（同日）

- 已由可写执行会话在 `src/ui_view.rs` 实现：列表行不再显示房间号，表头改为“主播”；主播/标题信息区可点击并支持 Enter/Space 打开详情；详情显示原始与规范房间号、完整标题、直播/连接状态、服务端开播时间、开播时长、分组、备注及提醒状态。开播时长只基于直播中的服务端场次时间，使用系统时区解析并拒绝 DST 歧义、非法或未来时间，不以本机观测时间代替开播时间。相关实现回归在 `src/ui_room_detail_tests.rs`。
- 主代理独立运行 `cargo check --locked` 退出 0；`cargo test --locked --offline room_detail -- --test-threads=1` 3 passed、0 failed、1 ignored（忽略项为真实 Windows 图形测试）。时长/DST边界单测通过。`git diff --check` 对本需求文件通过。编译有既有警告；工具输出曾提示 `vswhere.exe` 未识别，但 `cargo check` 最终成功。
- 真实隐藏窗口交互回归未通过：测试确认点击主播/标题打开详情；随后测试发现 A11y 树调试接口在该隐藏窗口返回 `None`，因此无法完成 A11y 树断言。测试避免对 `None` 直接 `unwrap` 后继续到可见性检查，发现 960×480 视口中的提醒按钮 bounds 为 x=1046.8572、宽24px，超出视口；提醒按钮点击/不冒泡及之后的关闭、滚动、Esc/键盘断言未完成。未取得 1280px 对照或真实主窗口截图，故不能判定更宽窗口实际操作路径，也不能将其表述为通过。A11y 树不可用亦记为未验证，不以 `DETAIL_LINES` 的文本内容采样替代无障碍验证。
- 结论：此功能属于新增用户可用功能，候选 MINOR `0.8.0`；但用户路径/最小窗口/完整交互和 A11y 验证未闭合，保持 `0.7.0`，不改 Cargo、锁文件、CHANGELOG 或 README。后续需修复或解释 960px 控件溢出、在可用的图形环境验证点击/提醒/关闭/滚动/键盘路径，并重新核查无障碍及最终代码。
- 发布状态：未构建或打包发布产物，未提交 Git、创建标签或上传发布。

### 真实窗口回归续记

- 后续真实隐藏窗口回归改用 `1200×480` 视口；已观测到点击主播/标题可打开详情，并绘制原始/规范房间号、主播、完整标题、直播状态、开播时间、非未知时长、连接状态、分组、备注和提醒。实际滚动、Esc 关闭、行内提醒不打开详情以及关闭按钮路径均通过该轮测试报告。该轮测试最终仍失败：Enter 键打开详情断言失败；焦点句柄报告聚焦，但行级 `on_key_down` 未收到事件，事件记录为空，Space 也未完成验证。A11y 调试树接口返回 None，未能独立核验树。
- 960×480 真实窗口运行另发现提醒按钮 bounds 左缘约 `1046.86px`，宽 `24px`，超出该测试视口；这仅证明该尺寸下控件区域在视口外。没有取得足以裁定更宽实际窗口行为的对照截图或成功完整交互结果。
- 因键盘入口、960px可视布局和 A11y 验证仍有缺口，详情功能继续不计入已验收版本。并发工作区随后将 Cargo/README/CHANGELOG 升为 `0.7.1`，归属于勋章请求头与设备指纹补丁，不包含本详情功能；本轮没有修改该升版或其版本文件。

## 2026-12-20：勋章点赞请求与设备指纹补丁（验证受工具链阻塞，未升版）

- 范围：在既有 `0.7.0` 工作区中，按用户提供的浏览器请求对照，为勋章点赞 POST 增加 `Origin: https://t.bilibili.com`、`Accept` 和 `Accept-Language`；不手写 `Content-Length`，不声明未验证的 Brotli/`Accept-Encoding`，也不伪造 `Sec-Fetch-*`。通过官方 `/x/frontend/finger/spi` 读取 `data.b_3`，按需缓存并以 DPAPI 保存；已有 `buvid3` 时复用，TRACE 心跳不发送设备 Cookie。
- 账号隔离：默认 `Api` 不直接写全局凭据；正常账号客户端注入“原会话仍为当前会话”的保存门禁，换号后的迟到设备指纹不能覆盖新账号；保存与手动换号共用写锁。响应字段 `b_3`/`b_4` 已加入响应脱敏字段集合，避免设备指纹进入日志正文。
- 验证证据：最终独立 `cargo test --locked --offline --bin bili-lottery-desktop buvid3 -- --nocapture --test-threads=1` 在项目隔离 TEMP/TMP 下退出 0，7 项通过，覆盖 SPI 获取/复用、失败不发送点赞、TRACE 过滤、未认证门禁、保存失败、Cookie 分隔符校验及 DPAPI 重读/旧会话迟到拒写。`cargo test ... medal_like` 曾在 4/4 通过；随后最终重跑被工作区并发 `ui_view.rs` 的未完成详情改动阻断，未进入测试；该阻塞及其修正尝试不计为本批通过。`git diff --check` 退出 0。
- 用户新增要求 `data.b_4` 也持久化：已加入 `buvid4` 状态、同一 DPAPI 会话保存、重建复用、MAIN/LIVE 附加及 TRACE 过滤；SPI 缺失/非法 b_4 或保存失败均 fail-closed，不发送点赞。b_3/b_4 的 SPI 响应强制走脱敏。
- 版本结论：兼容性用户可见修复候选 PATCH `0.7.1`，但最终 b_3/b_4 专项首次运行有 6/7 通过（唯一失败是新增的 b_4 分号测试构造与宽松 Cookie 分割器不匹配，待修正测试或解析契约），且最终 `cargo test` 后续受并发 UI 工作区变更/`vswhom-sys` MSVC 环境阻塞，保持 `0.7.0`，不改 Cargo、锁文件、CHANGELOG 或 README。未发送真实 B 站请求，未验证 `-352` 已由任何单一头部或 Cookie 因素消除。
- 发布状态：未构建 Release、安装包或发布；未提交 Git、创建标签或上传。

### 同日最终补验：点赞与双设备标识补丁升至 0.7.1

- 归属范围：本次 PATCH 只验收点赞 POST 的 Origin/Accept/Accept-Language、官方 SPI 获取 b_3/b_4、同一账号 DPAPI 保存/重载复用、MAIN/LIVE 附加与 TRACE 双过滤、旧账号迟到保存保护及相关脱敏。没有新增依赖，不改数据格式。完整设备标识已存在时跳过 SPI；任一字段缺失/非法或持久化失败时不发送本次点赞。
- 最终独立命令：在 `BILI_VS_DIR=D:\Microsoft Visual Studio\18\Community`、项目隔离 TEMP/TMP 下，串行运行 `cargo test --locked --offline --bin bili-lottery-desktop <filter> -- --nocapture --test-threads=1`，其中 `buvid` 为 8 passed、`api::medal_tests::` 为 11 passed、`redaction::tests::` 为 3 passed、`account::tests::` 为 1 passed、`store::tests::` 为 13 passed，全部退出 0。存储套件重复包含一项设备标识测试，不以相加次数宣称独立用例总数。旧点赞三例回环夹具已补齐双字段，原头部、CSRF、表单、点击边界与未知响应/拒绝判定保持。上述结果替代前述本轮中间失败，历史记录仍保留。
- 最终 `cargo check --locked --offline --bin bili-lottery-desktop` 退出 0，`git diff --check` 退出 0。五个范围源码文件及版本基线的运行前后 SHA-256 相同；升版前后再次核对五个补丁源码哈希仍与已验证快照一致。命令、退出码与原始日志见 [最终验证结果](../.shared/like-device-final-20261220/results.json)、同目录 buvid/medal-api/redaction/account/store/check 日志和 source-before/source-after.csv。限定审查与未覆盖分支见 [复核边界](../.shared/like-device-final-20261220/review.md)。
- 分类与同步：已满足本补丁相关编译与回归条件，由 `0.7.0` 升 PATCH 至 `0.7.1`；Cargo 为唯一人工版本来源，Cargo 离线同步锁文件，本包版本是锁文件唯一差异，无依赖升级。CHANGELOG 首项和 README 当前版本示例均为 `0.7.1`，历史版本未改。升版后 `cargo check --offline --bin bili-lottery-desktop`、`cargo check --locked --bin bili-lottery-desktop`、`cargo test --locked --bin bili-lottery-desktop app_info::tests -- --nocapture --test-threads=1` 均退出 0，app_info 为 2 passed；元数据返回 `0.7.1`，最终差异检查退出 0。原始日志为同目录 version-sync/version-check/version-tests.log、metadata-version.txt 与 version-diff-check.log。
- 现有警告：测试有 `ui_render_tests.rs` 未用 window，生产检查有 ledger 未用导入、lottery_info 未用函数及 webdav 未用项；MSVC 环境脚本提示 vswhere 未识别但命令最终成功。未通过全仓格式化清理这些无关项。
- 并发排除：工作区仍保留 `src/ui_view.rs` 与 `src/ui_room_detail_tests.rs` 的直播间详情改动；其 960px 路径、1200px Enter 路径及 A11y 树验证尚未闭合，不归属本次 0.7.1 验收，未写入本补丁更新日志。源码编译成功不等于该 UI 功能通过。其独立候选 MINOR `0.8.0` 须由负责会话后续评估，本次不覆盖或回滚其文件。
- 外部边界：全部请求测试仅访问本地回环，未发送真实 B 站点赞，不能宣称平台已接受、获得奖励或 `-352` 已消除；也未验证完整默认测试、Release EXE、安装包或安装路径。当前仅源码 PATCH 同步，未提交 Git、创建标签、推送或发布；含未验收 UI 的共享工作区不视为可发布产物。

### 主代理（lead）独立验收（同日）

- 本会话复核工作区发现另一可写执行会话已落地上述补丁并通过其最终验证；我独立读取最终差异并在当前源码上重跑，不把执行者自验作为唯一证据，也没有改动应用代码或版本文件。
- 独立读取确认：`Origin`/`Accept`/`Accept-Language` 仅加到点赞 POST；`buvid3`/`buvid4` 经官方 SPI `/x/frontend/finger/spi` 按需获取，同一 DPAPI 会话保存（与手动保存共用写锁并拒绝旧会话迟到覆盖），仅 MAIN/LIVE 附加、TRACE 过滤；SPI 响应在关闭普通脱敏时仍强制脱敏，`b_3`/`b_4` 已列入敏感字段。应用源码 5 个文件与执行者验证快照哈希一致；`Cargo.toml`/`Cargo.lock` 的当前差异仅为版本号 `0.7.0 → 0.7.1`。
- 主代理独立运行环境：`BILI_VS_DIR=D:\Microsoft Visual Studio\18\Community`、隔离 TEMP/TMP、离线依赖，通过脚本 `.build-temp/like-lead-verify/run.cmd` 串行执行；全部退出 0。结果：`cargo check --locked --offline --bin bili-lottery-desktop` 成功；`buvid` 8 passed；`api::medal_tests::` 11 passed；`redaction::tests::` 3 passed；`account::tests::` 1 passed；`store::tests::` 13 passed；`app_info::tests` 2 passed；`cargo metadata --locked --offline --no-deps` 返回 `0.7.1`；`git diff --check` 退出 0。原始日志与元数据保存在 `.build-temp/like-lead-verify/`。
- 首次以长内联 `cmd /c` 加引号重定向组合运行因命令拼写/目录参数报错在编译前退出；改用文件脚本后上述结果全部按预期通过，该首次失败不是代码失败，也不计入证据。编译仅有既有未使用告警（`RESULT_RECOVERY_SECONDS` 未用导入、测试中未使用的 `window`）。
- 结论：本批点赞请求头与双设备标识 PATCH 的源码实现、回归与版本同步已独立验证通过，版本为 `0.7.1`。仅限本地回环测试，未发送真实 B 站请求，不能保证 `-352` 已在线上消除或平台接受率；同工作区并发 UI 详情与通知补丁不属本次验收范围。未构建 Release、打包或发布。

## 2026-12-20：通知延迟与漏发修复（回归通过，真机未验，未升版）

- 范围：修复红包/中奖等系统通知延迟与漏发——删除界面 10 秒全局出队门控与可选资源全局阻塞（改为 4 槽位有界并发，仅带图/开播提醒按需暂缓）；奖品图取图 6 秒总预算覆盖 CACHE_LOCK 等待；托盘请求队列改共享有界队列并支持唤醒失败按 id 取回恰好一次回退；兼容气泡占用不再排队（立即应用内回退）并加 30 秒看门狗显式撤回与原通知年龄校验；Toast 失败携带 HRESULT 且 exactly-once 回退；active 满额不再 Hide 旧通知。涉及 `src/ui.rs`、`src/notification.rs`、`src/tray.rs`、`src/toast.rs`、`src/prize_image.rs`、`src/ui_render_tests.rs`。两个执行器子代理先以 product-error/invalid-result 失败且无改动；实现由第三个执行器子代理完成，编译期 3 处小错误（tray 测试通道类型、ui_render_tests 实体类型、toast Notice 导入）分别由执行者与主代理以最小 diff 修复，均仅测试/导入层面。
- 分类：兼容现有数据的用户可见修复，属于 PATCH，候选 `0.7.2`。当前保留 `0.7.1`：真实 Windows 横幅送达（T14 32 条真机 smoke、T15 系统禁用/专注助手/quiet time、T16b Explorer 重启）未验证，未满足升版条件 4，不以「Show 接受」冒充已显示。
- 已通过（主代理独立串行执行，MSVC 经 `msvc-env.cmd`、TEMP/TMP 隔离至项目 target\tmp）：`cargo check --locked --bin` 退出 0（check-after-fix2.log）；定向回归 notification 12、prize_image 6（1 ignored）、tray 14、toast 5、`ui::tests` 18、inbox 2 全部通过（tests-after-fix3/4.log、notification-ui-regression.log）；真实 `LotteryApp.tick`→托盘生产路径 GUI 测试 `notification_burst_reaches_tray_without_gating_or_resource_blocking`（--ignored，隐藏窗口）32 条按序全部入托盘、无重复滞留（notification-burst-gui.log）。`git diff --check` 退出 0。首次 prize_image 4 项失败为系统 TEMP 目录 ACL 环境问题（历史已知），隔离 TEMP 后复跑通过，不计为代码失败。
- 独立审查：四个只读审查子代理产出根因与验收清单（ui-review.md、native-review.md、engine-review.md、independent-review.md），实现后由独立审查代理逐行复核最终 diff（6 文件 +532/−149）与 5 份日志，R1-R6 全部通过、无返工单；结论与 5 条非阻塞观察见 independent-review.md §9。
- 未验证/剩余条件：上述 T14/T15/T16b 真机项；engine 审查发现的同源根因 F1（join_window=0 时红包发现通知被详情查询与限速串行推迟）与 F4（弹幕事件队列满整条断连）本轮未实施，需单独返工；免打扰下带图提醒最多多等一个取图预算（≤6s，已评审接受）；混合优先级突发、持续 ≤1 条/秒负载下 WinRT 行为未实测。
- 发布状态：仅源码与测试交付，未构建 Release EXE/安装包，未提交 Git、打标签、推送或发布；dist 既有产物不代表本修复。补验达标后由集成者统一升版 `0.7.2` 并同步 Cargo/锁文件/CHANGELOG/README。

## 2026-12-20：直播间点击详情（真实界面回归通过，候选 MINOR 0.8.0）

- 范围：`src/ui_view.rs` 中直播间列表隐藏房间号并把表头改为「主播」；点击主播/标题信息区或聚焦后按 Enter/Space 打开详情，详情展示原始/规范房间号、主播、完整标题、直播与连接状态、服务端开播时间、开播时长、分组、备注、开播提醒。开播时长仅依据直播中且非未来的服务端场次时间，按系统时区解析并拒绝非法值与 DST 歧义，不以本机观测时间补齐。新增 `src/ui_room_detail_tests.rs` 覆盖时间边界与隐藏窗口真实绘制/输入回归。
- 实现修复：一是键盘焦点句柄此前在 `room_rows` 每帧由 `cx.focus_handle()` 新建并 `track_focus`，聚焦后重绘换 id，导致按键分发不到行处理器；改为依赖稳定元素 id 的 `focusable()` 缓存。二是详情对话框补齐 `#[cfg(test)]` 的 `DialogEntrance::None`，与记录详情测试一致，隐藏窗口才能点击对话框内按钮。`ui_room_detail_tests` 的键盘用例改为真实 Tab 遍历定位并验证重绘后焦点保持。
- 验证（最终代码，主代理独立执行；MSVC 经 `msvc-env.cmd`，TEMP/TMP 隔离 `.shared/room-detail-temp`）：`cargo check --locked --offline` 退出 0（仅既有 5 项警告），日志 `.shared/room-detail-verify-final2.log`；`cargo test --locked --offline room_detail_tests -- --test-threads=1` 3 passed、0 failed、1 ignored（时长/未来/DST 边界）；真实隐藏窗口 `hidden_room_detail_real_click_scroll_escape_and_close -- --ignored` 1 passed、退出 0，覆盖鼠标点击打开、详情绘制文本（含完整标题与非未知时长）、真实滚动、关闭按钮、Esc 关闭、行内提醒按钮不误触详情、Tab 聚焦后 Enter/Space 打开与 Esc 关闭。`cargo test --locked --offline live_time_ -- --test-threads=1` 4 passed；`hidden_live_time_real_viewport_draw_scroll_refresh_expand_and_close -- --ignored` 1 passed，浅/深主题 × 960×640/1700×900、字号 18 的列表绘制、滚动、刷新、展开/Esc/关闭全部通过（日志 `.shared/room-detail-verify-final.log`）。`git diff --check` 对本需求文件通过。
- 未验证/边界：详情对话框本身未单独跑深色主题/字号 18 矩阵（同一套 Palette 令牌与 rem 布局，列表矩阵通过）；隐藏窗口下 `debug_a11y_tree_json()` 返回 None，因此无障碍树断言仅记录未执行，源码保留 `Role::Button`、`aria_label`、`tab_stop`；未做整窗截图与真实 Win32 焦点/HiDPI 检查；未运行全量测试、Release 构建、打包或安装验证。
- 版本结论：新增用户可用功能属于 MINOR，候选 `0.8.0`。当前工作区 `0.7.1` 由点赞请求头/设备指纹补丁升版，不含本功能；工作区同时存在尚未升版的并发通知修复候选 `0.7.2`。本功能因仍有上述主题/无障碍补验缺口且需与其他并发改动统一集成，保持版本 `0.7.1`，不改 Cargo、锁文件、CHANGELOG 或 README。
- 发布状态：未构建 Release EXE/安装包，未提交 Git、创建标签、推送或发布。

### 主代理（lead）独立复验（同日，最终代码）

- 工作树范围：`src/ui_view.rs`（列表隐藏房间号与详情弹窗，含 `#[cfg(test)] DialogEntrance::None`）及新增 `src/ui_room_detail_tests.rs`。版本文件保持并发会话已同步的 `0.7.1`（归属勋章点赞补丁），本次未改 Cargo、锁文件、CHANGELOG 或 README，未提交 Git 或打标签。
- 独立命令与退出码（MSVC 经 `msvc-env.cmd`，均带 `--locked`）：`cargo check --locked` 退出 0（仅既有 5 项未使用警告）；`cargo test --locked room_detail_tests -- --test-threads=1 --nocapture` 退出 0（3 passed：时长边界/DST/系统时区，1 ignored 图形用例）；`cargo test --locked hidden_room_detail_real_click_scroll_escape_and_close -- --ignored --test-threads=1 --nocapture` 退出 0（1 passed）；`cargo test --locked hidden_live_time_real_viewport_draw_scroll_refresh_expand_and_close -- --ignored --test-threads=1 --nocapture` 退出 0（1 passed，matrix=4：浅/深主题 × 960×640 与 1442.2858×900，字号 18）；`cargo test --locked live_time_tests -- --test-threads=1` 4 passed/1 ignored；`cargo test --locked app_info::tests -- --test-threads=1` 2 passed。
- 图形用例覆盖：真实隐藏窗口点击主播/标题打开详情；详情绘制原始/规范房间号、主播、完整标题、直播与连接状态、服务端开播时间、非未知时长、分组、备注与开播提醒；滚轮使详情滚动 offset 实际变化；Escape 关闭；行内提醒按钮点击不冒泡开详情；关闭按钮关闭；真实 Tab 遍历定位后 Enter/Space 打开详情并 Escape 关闭。列表隐藏房间号与表头改为「主播」后，既有开播时间列表四格矩阵回归仍通过。
- 过程：修复前该图形用例停在关闭按钮（bounds 有效但点击 handler 计数 0，`active_before=true`），原因为入场动画使 prepaint 采样 bounds 与点击命中区错位；并发会话已在 `ui_view.rs` 为测试补 `DialogEntrance::None`。主代理遗漏并发落盘后误加同款调用，发现重复即移除，保留单处，并在清理后的最终代码重跑以上全部命令均退出 0。
- 未验证/边界：隐藏窗口 `debug_a11y_tree_json()` 返回 None，A11y 树断言只记录未执行（源码保留 `Role::Button`、`aria_label`、`tab_stop`）；详情弹窗未单独跑深色主题/字号 18 矩阵；未做整窗截图、真实 Win32 焦点/HiDPI 检查；未运行全量测试、Release 构建、打包或安装验证。
- 结论不变：新增用户可用功能属 MINOR，候选 `0.8.0`；当前保持 `0.7.1`（并发批次），本次未改版本号。

## 2026-12-20：勋章工作器测试夹具补齐设备指纹（测试修复，不升版）

- 现象：CI 日志 `test result: FAILED. 727 passed; 10 failed; 23 ignored`，失败全部为 `medal::worker_tests::*`（含 `adapt_tests`）中的点赞批次用例，报错 `unexpected request: GET /x/frontend/finger/spi`。原因：0.7.1 在 `like_medal` 前新增按需获取 buvid3/buvid4 的 SPI 请求，`src/medal_worker_tests.rs` 的 `worker()` 夹具 Cookie 仍只有 `DedeUserID`/`bili_jct`，未预置设备指纹，导致点赞前多出 SPI 请求，打乱各用例预定的回环请求序列；同一提交已为 `medal_api_tests.rs` 补夹具，但遗漏了 `worker()`。
- 修改：`src/medal_worker_tests.rs` 的 `worker()` 夹具 Cookie 增加预置的 `buvid3`/`buvid4` 设备指纹字段（取值与 `medal_api_tests.rs` 现有夹具一致）；不改生产代码、不改断言、不改版本文件。`git diff --check` 退出 0。
- 验证：`cargo test --locked --offline --bin bili-lottery-desktop medal::worker_tests -- --test-threads=1` 退出 0（66 passed，0 failed，694 filtered），日志 `.build-temp/fix-tests/worker-tests.log`；随后完整 `build.cmd --test` 得到 735 passed、2 failed、23 ignored（日志 `.build-temp/fix-tests/full-test-after.log`），10 项勋章工作器失败全部消除。剩余 2 项 `database::backups::tests::restore_apply_revalidates_preview_and_keeps_rollback_snapshot` 与 `database::sync::tests::backup_sync_cross_file_second_commit_failure_and_startup_recovery_restore_every_component` 为本机环境问题：在隔离目录用独立脚本调用 `ReplaceFileW` 也返回 `lastError=5`（拒绝访问）；CI 日志显示这两项在 GitHub Actions 上通过（本地修复前 725 passed 与 CI 727 passed 之差即这两项）。未改动数据库代码，本地全量测试因此仍退出 1。
- 分类与版本：仅测试夹具修复，不改用户可见行为与发布产物，按 `VERSIONING.md` 不升版，保持 `0.7.1`；未提交 Git、打标签或发布。

## 2026-12-20：带图通知 hero 裁切修复与图片测试通知按钮（回归通过，未升版）

- 范围一（修复带图系统通知显示异常）：真机实测运行中的已安装程序（`D:\BiliLotteryRust\bili-lottery-desktop.exe`，0.7.1，06:31 构建）发出的带图 Toast 只显示了图片局部。PowerShell WinRT 探针对照确认 `file:///` 本地 hero 图在未打包桌面应用中被系统接受，根因是系统 hero 区域按 16:9 裁切方形奖品图/红包图标。`src/prize_image.rs` 改为将奖品图等比缩放并居中放进 728×360 透明画布后落盘，`valid_png` 要求固定 hero 尺寸，旧 256px 方形缓存自动失效重取；新增离线生成示例 hero 图的 `test_image`（`test-notification-image.png`）。
- 范围二（新增图片测试入口）：设置页「系统通知」分组在「发送测试通知」旁新增「发送图片测试通知」按钮（`src/ui_view.rs`，flex_wrap 换行防溢出）；`ui.rs` 新增 `test_notice_image`，`tray.rs` 的 `send_test` 支持可选图片参数并区分「图片通知测试」/「通知测试」标题，`Event::TestSent` 改为 `{ native, image }`，四种反馈文案区分原生/兼容渠道与带图/纯文字。新增 `prize_image` 示例图测试、`tray` 测试入队测试、隐藏窗口 GUI 测试（真实滚动到按钮、真实鼠标点击两个按钮并校验托盘队列载荷）。
- 根因补充：用户此前运行的已安装程序（06:31 构建）早于 12-20 13:00 的通知重构提交 `ef957c9`，可能仍含旧的带图通知阻塞逻辑；需以新构建程序运行验证。测试中曾出现的 Toast 文字乱码来自主代理临时 PowerShell 探针脚本（UTF-8 无 BOM 被 Windows PowerShell 5.1 按 ANSI 读取），非应用代码问题；带 BOM 探针与截图确认应用 DOM 文本链路正常。
- 验证（主代理独立执行，MSVC 经 `msvc-env.cmd`，TEMP/TMP 隔离至项目 target\tmp，DEV/TEST debug=0 与 incremental=0 规避 PDB 链接异常）：`cargo check --locked --bin` 退出 0；`cargo test --locked --bin` 定向回归 notification 12、prize_image 7（1 ignored）、tray 15、toast 5、`ui::tests` 18、inbox 2 全部通过；`notification_burst_reaches_tray_without_gating_or_resource_blocking -- --ignored` 1 通过；新增 `settings_image_test_notice_button_sends_detached_image_request -- --ignored` 1 通过（真实滚动、真实点击文字/图片按钮、图片请求携带本地示例图、队列与页脚反馈符合预期）；`cargo build --locked --bin` 调试程序构建通过；`git diff --check` 退出 0。真机 Windows Toast 截图为 `.shared/image-notify-20261220/real-toast-padded-image-after.png`（完整显示示例图与中文文案），修复前裁切对照 `real-toast-hero-cropped-before.png`；日志与代码见同目录。
- 未验证/剩余条件：新构建的 Release 程序（含管理员清单）已按 build.cmd 步骤写入 `dist\bili-lottery-desktop.exe`，并部署到 `D:\BiliLotteryRust\bili-lottery-desktop.exe`（旧 06:31 程序备份为同目录 `bili-lottery-desktop.exe.old-20261220-194053`，当前运行中的旧进程需用户退出后重新启动才会加载新程序）；尚未在重启后的真实主窗口中点击图片测试按钮确认横幅，也未运行全量默认测试与安装包/升级验证；旧 `prize-images` 方形缓存需联网重新下载（离线时按既有降级只发文字）。
- 分类与版本：修复 + 新增用户可见入口，最高为 MINOR，候选 `0.8.0`（同时覆盖前序通知可靠性修复 PATCH 候选与已提交的直播间详情候选）；当前保持 `0.7.1`，不改 Cargo、锁文件、CHANGELOG 或 README。
- 发布状态：已本地构建 Release 程序、写入并校验管理员/PerMonitorV2 清单并部署到安装目录；未提交 Git、打标签、推送或发布安装包。版本保持 `0.7.1`，候选 `0.8.0`。

## 2026-12-20：0.8.0 升版（通知可靠性、带图通知与图片测试入口、直播间详情）

- 用户确认：真机验证带图系统通知（红包/图片测试）显示正常后要求「更新版本」；按 `VERSIONING.md` 在同一交付中统一升一次版。
- 范围与级别：本批自 `0.7.1` 起包含通知可靠性修复（重构提交 `ef957c9`/`d67c628`：移除 10 秒全局节流出队与可选资源全局阻塞、取图总预算含锁等待、托盘请求取回恰好一次回退、兼容气泡不排队与 30 秒看门狗过期校验、Toast HRESULT 与一次性回退、满 32 条不再撤回旧通知）、本轮带图通知修复（hero 16:9 裁切改为 728×360 透明画布适配并失效旧方形缓存）、新增「发送图片测试通知」按钮（离线示例图、四类渠道/图片反馈）及已提交的直播间点击详情（隐藏房间号、详情弹窗、键盘打开、开播时长）。修复 + 新增用户可见入口/功能，最高为 MINOR，由 `0.7.1` 升至 `0.8.0`。
- 版本同步：`Cargo.toml` 的 `[package].version` 改为 `0.8.0`（唯一人工版本来源）；`cargo check --offline --bin` 同步 `Cargo.lock` 本包版本（diff 仅该一行，无依赖变化）；`CHANGELOG.md` 顶部新增 `## 0.8.0`（含系统通知、工作台直播间两组）并保留 `0.7.1` 及全部历史；`README.md` 当前用法示例更新为 `v0.8.0 · 更新日志`。未修改依赖版本。
- 最终代码独立验证（主代理串行执行，MSVC 经 `msvc-env.cmd`，项目 TEMP/TMP 隔离，日志 `target/version-080-sync-check.log`）：`cargo check --offline` 与 `cargo check --locked --bin` 退出 0；`cargo test --locked app_info::tests` 2 通过（更新日志首项与 Cargo 版本一致）；`notification::` 12 通过、`prize_image::` 7 通过（1 ignored）、`tray::` 15 通过、`toast::` 5 通过、GUI `settings_image_test_notice_button_sends_detached_image_request`（--ignored）1 通过；`cargo metadata --offline` 返回本包 `0.8.0`；`git diff --check` 此前通过。Release 构建与安装目录部署见同批构建记录。
- 未验证/剩余条件：未运行本机全量默认测试（已知两项环境 ACL 失败）与安装包/升级/卸载运行验证；其余功能（勋章测试夹具等）未单独计入本批验收。
- 发布状态：已完成 `0.8.0` Release 本地构建（`target/version-080-release-build.log`，退出 0），按 build.cmd 步骤写入管理员/PerMonitorV2 清单并校验通过（`dist\bili-lottery-desktop.exe`，SHA-256 `D4D32D00…E0989F`），随后部署到 `D:\BiliLotteryRust\bili-lottery-desktop.exe`（文件版本 0.8.0.0，与 dist 哈希一致；上一版 0.7.1 备份为同目录 `bili-lottery-desktop.exe.old-20261220-202104`）。未提交 Git、打标签、推送或发布安装包/上传；运行中的旧进程需用户退出后重新打开即加载 0.8.0。

## 2026-12-21：后台任务进度通知与应用归属图标（实现受阻，未升版）

- 范围：拟为点赞（含快捷点赞）和弹幕批次增加后台/失焦时的 Windows 可更新进度条通知；修复通知顶部归属区域应用图标显示默认方框。任务进度新增功能属于 MINOR，图标兼容修复属于 PATCH，合批候选版本为 `0.9.0`，当前保留 `0.8.0`。
- 已完成：主代理读取微软通知管理、内容、进度栏文档，独立定位共享任务状态、UI 每秒 tick、原生后台判定、托盘和 Toast 链路；代理核对 windows 0.62.2 的 NotificationData、UpdateWithTagAndGroup 和按 tag/group 删除 API。设计与接续证据见 `.shared/notification-progress-20261221/implementation.md`，此文件明确不是实现完成证明。
- 实现阻塞：Codex 执行器多次以 product-error 结束，Claude Code 执行器以 invalid-result/exit 1 结束，均无应用实现产物；继承编排角色约束的普通代理仅完成设计，不具应用源码修改权限。未绕过角色边界，未将旧有工作区差异归为本轮实现。
- 验证状态：本轮未修改应用源码、依赖、图标资源或版本文件，未执行 cargo check、专项测试、构建或真实 Shell 图标/进度通知验收。仅保存基线 diff、哈希与状态，未把此前版本的通知验证当成本轮证据。四维验收（功能/审美/性能/无障碍）均尚未满足。
- 补验条件：具备实现权限的执行器恢复后完成稳定批次身份、独立有界合并通道、首次 Show 后数据绑定更新、前台/禁用/退出撤回、失败/用户关闭抑制重弹与图标身份配置；随后主代理独立检查并运行相关回归、真实 Windows 显示和交互验收。Windows App SDK 官方快速入门注明 elevated 应用限制，但本项目使用 Windows.UI.Notifications 且此前有管理员发布程序实际显示记录，不能未经针对性验证就把 SDK 限制当作本次图标根因或擅改管理员清单。
- 发布状态：本轮没有新的 EXE、安装包、部署、提交、标签或发布；现有 `0.8.0` 产物不包含这项尚未实现的需求。

## 2026-12-21：后台任务进度通知与应用归属图标（续接仍缺实机证据）

- 续接范围：核对交接材料与当前仓库，确认源码已包含任务进度状态机、独立任务通知邮箱、WinRT 原位进度更新/撤回、任务点击导航和本地归属图标候选；不重做实现或离线研究。
- 仓库现状：`Cargo.toml` 当前版本仍为 `0.8.0`；当前 `git status --short --branch` 仅显示 `main...origin/main`，工作区无 dirty 文件。这与交接摘要中“保留其他会话 dirty 修改”不一致，本条以实时仓库为准，未恢复或覆盖任何文件。
- 已确认：交接所列 `final-cargo-check3.log`、`final-focused-tests5.log` 及 `native-smoke4/5/6.log` 是既有证据；本续接没有把它们重复执行或扩大为新验证。源码 grep 仅证明实现符号存在，不等于用户路径通过。
- 未满足：当前没有用户提供的不受 DSH 子进程限制的真实 Windows 桌面执行上下文，因此不能运行最终程序或受控 ignored native smoke。横幅、通知中心、归属图标、点击导航、前后台/失焦/隐藏/最小化、系统禁用和用户关闭后不重弹，以及浅深/高对比/缩放、Narrator、长时间性能均未取得本次真实证据。历史 `0x80073D54` 仅说明受限子进程身份阻塞，不能判定生产程序实机失败或通过。
- 版本结论：任务进度属于 MINOR，图标修复属于 PATCH，合批候选仍为 `0.9.0`；因 `VERSIONING.md` 用户路径和风险闭合条件未满足，保持 `0.8.0`，不修改 Cargo、锁文件、CHANGELOG 或 README 当前版本示例。
- 发布状态：本续接未运行程序、未构建/部署/发布新产物、未提交 Git、未创建标签；待提供真实桌面上下文并取得四维证据后，再独立复核最终差异、重跑 `cargo check --locked` 与聚焦回归并重新评估升版。

### 自动接续第1轮补验：仅现有基线编译通过

- 对上一检查点「未执行 cargo check」作时序补充：主代理已使用绝对路径调用 `msvc-env.cmd` 和 `D:\Rust\.cargo\bin\cargo.exe`，运行 `cargo check --locked --manifest-path D:\miniscale\Documents\bili-lottery-desktop\Cargo.toml`，退出0；原始日志 `.shared/notification-progress-20261221/baseline-cargo-check-absolute.log` 第39行记录 dev 检查完成（7.47秒），退出码另存 `baseline-check-absolute-result.txt`。
- 命令边界：第一次相对脚本调用失败退出1，不计为编译结果；绝对脚本启动时报告 `vswhere.exe` 不可识别，但回退后 Cargo 实际成功。保留全部启动及检查证据。实际日志含5项既有未使用警告，未顺便修改应用代码。
- 实现依赖仍未解除：本轮 Claude Code 再次 invalid-result/exit 1，无应用实现产物；没有运行中的实现代理。上述检查仅证明需求实现前基线可编译，不是最终功能验证，不能据此认定通知或归属图标已修复。
- 再评估：仍缺应用实现、相关回归、真实 Windows 用户路径与四维验收；实际版本保持 `0.8.0`，合批候选仍为 `0.9.0`。未新增 EXE/安装包、部署、Git 提交、标签或发布。

### 自动接续第2轮补验：现有通知链路27项离线测试通过

- 主代理先读取相关测试，核实不发送点赞/弹幕业务请求或系统通知；Toast原生测试只验证XML和临时目录快捷方式，沿既有隔离子进程机制运行，不更改真实开始菜单注册。
- 实际串行执行（均带绝对 `--manifest-path`）：`cargo test --locked --offline notification:: -- --test-threads=1` 12通过；`cargo test --locked --offline ui::tray:: -- --test-threads=1` 15通过（内含5项Toast测试），均0失败/0忽略，合并退出0。原始日志在 `.shared/notification-progress-20261221/round2-notification-tests.log`、`round2-tray-toast-tests.log`；退出码见 `round2-tests-result.txt`。
- 检查边界：测试编译2项既有未使用警告，启动器vswhere诊断保留；共27项是需求实现前基线，不覆盖新增进度状态机、NotificationData更新/撤回或真实归属图标。仅生成/复用target下测试目标，不构建、部署或发布应用交付程序。
- 再评估仍不升版：缺应用实现、最终代码相关回归和真实Windows四维验收；保持 `0.8.0`，候选 `0.9.0` 不变。

### 第2轮研究返回：归属图标候选有实现先例，仍未修复

- 研究交付 `.shared/notification-progress-20261221/icon-proof.md` 已由主代理完整回读：Toolkit将持久PNG的原始绝对路径写入REG_SZ IconUri；Windows App SDK存在REG_EXPAND_SZ及BMP/ICO/JPG/PNG实现分支。固定commit、blob、行号和边界均已记录；这不是「PNG唯一格式」或OS完整注册契约。
- 主代理独立访问两个固定blob成功HTTP200，但raw URL及另行PowerShell解码抓取网络失败；没有把未成功的全文摘录算作独立复核证据。研究论证审定与真实Shell效果验收严格区分。
- 候选已补入实现交接：保留legacy shortcut+AUMID，以稳定本地PNG绝对路径补充IconUri，成功落盘后注册，并处理路径/缓存/失败边界；尚未实施。默认不改变管理员清单、不迁移通知API、不无据加入ShowInSettings。
- 仅补充研究文档，不触发升版；实际保持 `0.8.0`，候选 `0.9.0` 等待实现、最终回归及真实四维验收，无新增应用交付产物或发布。

### 自动接续第3轮：实现依赖连续阻塞，保持版本

- 主代理重新核对Goal、Timeline、代理/作业状态及9项源码/配置/图标哈希，均无新应用实现交付；没有运行中的实现执行者。原始哈希复核见 `.shared/notification-progress-20261221/round3-source-recheck.txt`。
- 同一阻塞已持续三轮：独立实现后端product-error/invalid-result后未恢复，编排/验收代理不能越权代写应用。已保存设计、图标研究、现有基线check及27项离线回归证据，不进行重复无效派发或把旧验证算作新功能验收。
- 结论：本需求未完成，实际保持 `0.8.0`；候选 `0.9.0` 待可用实现执行器完成代码、最终相关回归及真实Windows四维验收后重新评估。无应用发布构建、部署、Git提交、标签或发布。

### 自动接续第4轮：极小只读后端探测仍失败

- 运行时重新激活目标后，仅派发一次Codex只读探测 `notify-backend-probe-r4`，范围为当前目录、Cargo版本和交接文档读取；执行器仍在turn阶段product-error，无正常读取报告或closing message，因此未继续派发完整实现。
- 探测期间9项应用基线哈希仍一致；另有外部并发文档改动，未触碰或计入本需求。实现依赖未解除，候选 `0.9.0` 不具升版条件，实际保持 `0.8.0`；未新增本需求应用交付物、部署或发布。

### 自动接续第6轮：禁止Codex，Claude Code狭窄实现仍失败

- 用户明确要求不使用Codex，本轮仅派发Claude Code归属图标子任务 `notify-icon-claude-r6`，未派发共享Toast文件的进度任务；Claude Code在query-run阶段invalid-result/exit 1，无报告或日志产物。
- 9项应用基线哈希独立复核未变，未有本需求实现。工作区另外出现packaging/package.ps1和src/policy.rs并发改动，不属于本次派发、未触碰且不纳入验收；此前check/27项测试是其发生前的基线证据，不声称当前整个工作区通过验证。
- 持续缺少可用非Codex实现执行器、最终相关回归和真实Windows四维验收；实际仍 `0.8.0`，候选 `0.9.0` 不变，无本需求应用构建/部署/发布。

## 2026-12-21：/logi 五项修复（验证阻塞，保持版本）

- 范围：实施 `/logi` 报告中的五项兼容性修复：红包 `need_follow` 异常值保守拒绝（COR-96CE9）；发布 workflow 的 action SHA/权限/产物交接加固（SEC-D1C76）；同步历史按业务 key 的索引与旧库迁移（PRF-80772）；本地与同步导入共用跟进备注校验（MNT-FB59F）；打包脚本与发布 workflow 共用 `cargo metadata --locked` 版本解析器（MNT-2E36B）。不构建安装包、不签名、不发布。
- 当前版本：实时 [Cargo.toml](../Cargo.toml) 为 `0.8.0`；该文件、[Cargo.lock](../Cargo.lock)、[CHANGELOG.md](../CHANGELOG.md) 和 README 在本交付前已存在 dirty 修改，未被本修复会话覆盖。候选版本为 `0.8.1`（兼容性修复），但未升版。
- 已完成的静态/脚本证据：目标文件 `git diff --check` 通过；PowerShell parser 对 `packaging/package.ps1` 与 `scripts/get-cargo-package-version.ps1` 通过；resolver 与 `package.ps1 -VersionOnly` 均返回 `0.8.0`；`cargo metadata --locked --offline --no-deps --format-version 1` 退出 0。官方 GitHub API 已核验 workflow 中五个 pinned action 的完整 SHA 与签名状态；未运行 GitHub Actions，`actionlint` 未安装。
- 测试限制：最终 `cargo test --locked` 实际退出 101，在 `vswhom-sys v0.1.3` build script 阶段找不到 `cl.exe`（`VCINSTALLDIR=None`、`VCToolsVersion=None`），没有进入项目测试用例。`rustfmt --check` 也未通过，但输出包含工作区既有未格式化区域；为避免覆盖用户 dirty 变更，未进行全仓格式化。不能以源码审阅或隔离 SQL 测试替代编译/回归验证。
- 版本判断：未满足版本规则的编译通过、相关回归和风险闭合条件，保留 `0.8.0`，不写入 `0.8.1` 标题、不同步锁文件版本。待 MSVC 可用后，在最终代码上重跑 `cargo check --locked`、相关 COR/数据库回归与 `cargo test`；通过后由集成者重新评估并按规则一次性升 PATCH。
- 发布状态：仅源码/脚本修复，未构建或发布 EXE、安装包，未创建提交、标签或上传 Release。既有 dirty 修改和本次新增修复必须由后续集成者按文件范围分别审阅。

### 主编最终独立复核与测试口径

- 独立审阅最终工作树：红包显式 `need_follow` 仅接受 bool、0/1、`"0"`/`"1"`，异常在引擎调用参与接口之前被拒绝；同步表按 key 索引与旧表幂等补齐、共享 Unicode 标量备注校验、固定完整 Action SHA/拆分只读构建与发布权限/制品校验、Cargo metadata 单一版本解析均已落盘。发布三文件最终 SHA-256 与冻结记录一致，`package.ps1` 保留 UTF-8 BOM；未发现阻断性静态缺陷。
- 主编实际命令：`git diff --check` 退出 0；`cargo metadata --locked --offline --no-deps --format-version 1` 退出 0、返回本包 `0.8.0`。
- 主编实际运行 `cargo test --locked --offline --bin bili-lottery-desktop policy::tests -- --nocapture --test-threads=1` 与 `cargo check --locked --offline`：均为 **failed，退出码 1**，解阻塞点为 `vswhom-sys v0.1.3` build script 找不到 `cl.exe`（`VCINSTALLDIR=None`、`VCToolsVersion=None`），没有进入项目测试或编译检查。此退出码按本次实测记录；前条历史命令的退出码不作为本次证据，二者均不代表测试用例失败或通过。
- 未验证边界：受控 GitHub Actions 权限/发布流程、真实 Windows runner 下的 PowerShell 与 `package.cmd` 兼容路径、真实用户数据库/磁盘 WAL 代表性性能、安装包/签名/发布均未运行；结构级与脚本检查不能替代这些验证。
- 版本结论不变：保持 `0.8.0`，候选兼容修复 `0.8.1`；待可用的 MSVC 环境完成最终编译和相关回归后再按 `VERSIONING.md` 重新评估。未构建安装包、未签名、未提交、未打标签或发布。
- 主编补做的独立隔离 SQLite 结构验证：使用最终索引列序，在内存库每表放 6,000 行并只删除一个目标 key；无索引时两条 DELETE 的计划均为 `SCAN`，建最终索引后为 `SEARCH ... USING COVERING INDEX sync_variants_by_key (key=?)` 和 `SEARCH ... USING COVERING INDEX sync_conflicts_by_key (key=?)`，两表各余 5,999 行，目标 key 两表余 0 行。原始临时输出在 `C:\Users\minis\AppData\Local\Temp\bili-logi-sqlite-verify.txt`。该证据仅证明最终索引定义的计划与目标删除隔离，不覆盖 Rust `maintenance` 事务、`prune_orphan_choices` 决策因果、真实用户库、20,000 行/上限规模、WAL 或 GUI 性能。

## 2026-12-21：弹幕任务执行列表遗漏（验证部分通过，保持版本）

- 范围：勋章墙任务弹幕预览固定从全部已勾选主播生成候选，不再受当前分类、搜索词或查询/点赞的范围开关限制；保留真实可见索引用于仅标注真正筛选外的主播。移除此前对 UID `1703797642` 的硬编码排除，仍排除已完成、未查询/跨日、无弹幕任务、直播中及未知状态主播。用户说明截图时该 UID 为未开播、已勾选、未完成状态，之后已手动完成。更新 `docs/guides/medals.md`、候选回归和真实弹窗测试预期。
- 分类：用户可见行为修复，候选版本为 `0.8.1`（PATCH）；因最终用户路径回归未完整通过，当前保持 `0.8.0`，未修改 Cargo、锁文件、CHANGELOG 或 README 版本示例。
- 已通过：`cargo test --locked medal_selection::tests -- --test-threads=1` 退出 0，13 项通过，覆盖全部已勾选、筛选无结果、仅标注真实筛选外项、未完成/状态过滤以及 UID `1703797642` 作为正常候选且可被本次勾选。
- 失败历史：第一次 `medal_selection::tests::danmaku_preview` 因新断言错误把计划内 UID 10 排除而失败，修正断言后 4 项通过；第一次隐藏弹窗 GUI 回归在勾选后计数断言失败（原预期 6 未随候选从 7 增至 8 改为 7），失败进程退出 `0xc0000409`。修正计数后重跑：
  `cargo test --locked hidden_danmaku_candidates_select_scroll_and_cancel -- --ignored --nocapture --test-threads=1` 因“实绘后应有无障碍树”断言失败（进程退出 `0xc0000409`），直接重跑已编译测试程序同样失败。未将 GUI 回归记为通过。
- 环境阻塞：共享工作区一度因 `src/database_claims.rs::validate_note` 可见性与 `src/tray.rs` 测试夹具缺少 `task_mailbox` 无法编译测试，为解阻塞做了最小修正；日志显示 `vswhere.exe` 不可识别但 MSVC 回退成功；磁盘曾满导致链接 PDB 失败，清理 `target/debug/incremental` 中 24 小时前旧缓存后编译与普通回归完成。以上共享工作区问题和清理不代表本次功能验收。
- 未验证与剩余条件：真实隐藏 GPUI 弹窗的浅深主题、960×640 字号 18 绘制、点击、滚动、零选择禁用和取消路径在本次最终代码上未通过；未运行完整测试套件、Release/安装包构建或真实账号弹幕发送。待图形环境恢复无障碍树后重跑 ignored GUI 用例，确认最终代码后由集成者统一重评并决定是否将本批升至 `0.8.1`。
- 发布状态：仅源码与文档补丁，未构建或发布新 EXE、安装包，未提交 Git、创建标签或上传。

## 2026-12-21：后台任务进度通知与通知归属图标（实现与离线回归完成，实机验收受阻，保持版本）

- 范围：新增点赞/自动快捷点赞/任务弹幕的显式批次状态与后台可更新进度通知，包含独立有界 latest-only 邮箱、轻量共享状态读取、稳定 tag/group 与 `NotificationData` 更新、前台/禁用/退出按任务撤回、任务通知点击返回勋章页，以及前台已结束批次不补发；通知归属应用图标增加从既有 `app.ico` 提取的稳定本地 PNG 与 `IconUri` 候选配置。改动集中在 `src/notification.rs`、`src/medal.rs`、`src/medal_panel.rs`、`src/tray.rs`、`src/toast.rs`、`src/ui.rs`、`src/ui_view.rs`、`src/ui_inbox.rs`，并新增 `notification-icon.png`。为共享工作区可编译，对并发改动 `src/database_sync.rs:31` 做了 `Claim::validate_note` 限定的最小编译修复。保留工作区原有与其他会话的未提交修改。
- 分类：用户可用进度通知属于 MINOR，归属图标修复属于 PATCH，合批候选为 `0.9.0`；因真实 Windows 用户路径、视觉和无障碍验收未完成，**当前保持 `0.8.0`**，未修改 Cargo、锁文件、CHANGELOG 或 README 版本示例。
- 最终编译与离线回归：`cargo check --locked` 退出 0，日志 `.shared/notification-progress-20261221/final-cargo-check.log`，有 5 项既有未使用警告。测试二进制构建退出 0，日志 `final-test-build.log`。以最终测试二进制执行聚焦回归退出 0，日志 `final-focused-tests3.log`：`notification::tests` 12 项、`ui::tray::` 21 项（另 1 项原生冒烟 ignored）、`ui::tests::` 20 项、`medal::tests::task_progress` 3 项、`medal::tests::readonly_batch` 1 项，共 57 项通过；测试使用离线内存队列、Mock 状态、COM 隔离 XML 和临时文件，不发送真实业务请求或真实系统通知。曾尝试全量串行回归，因无关大数据量数据库测试耗时过长而停止，停止前已运行部分不计入全量通过。并发会话报告其其他范围有失败项，本次未覆盖、未归因于本需求。
- 实机阻塞：尝试运行受 `#[ignore]` 门控的原生进度 Toast 冒烟，但 DSH 启动的测试子进程写入开始菜单快捷方式返回 `os error 5 / 拒绝访问`，未显示任何真实 Toast；日志 `native-smoke.log`、`native-smoke2.log`。开始菜单快捷方式已临时移开后恢复，恢复文件 SHA-256 与测试前备份一致（`906C35A1…`）；`IconUri` 注册值仍为空，未留下测试通知或测试图标副作用。改用桌面启动工具的尝试被用户拒绝，未绕过。当前无本次实现的真实 Windows 横幅、通知中心、归属图标或进度条截图；一次桌面截图为空白，不作为视觉证据。
- 未验证与升版缺口：真实 Windows 11 归属图标是否从默认方框变为应用图标；横幅及通知中心的进度数值、暂停/失败文字、更新原位与撤回；任务通知点击后可恢复窗口并进入勋章页；真实前台/失焦/隐藏/最小化切换、系统通知关闭、用户关闭后不重弹；浅色/深色/高对比/缩放和 Narrator 可读性；长时间运行性能与完整应用可执行程序路径均未验证。写值成功或离线 XML 测试不能替代这些证据。待非受限的本机运行环境恢复后，按 `implementation.md`/`icon-proof.md` 原验收清单补齐；通过后由集成者一次性评估升版并同步版本文件。
- 发布状态：仅源码、图标资源和离线验证，未构建或发布新 EXE、安装包，未提交 Git、打标签或发布。

### 自动接续第1轮：继续隔离真实 Toast 验证，WinRT 身份仍被运行环境阻断

- 为区分文件沙箱与通知平台问题，给 `src/toast.rs` 的 ignored 手动测试新增 `manual_prepare_native_smoke_shortcut`：只在共享目录生成指向当前测试可执行文件的 AUMID 快捷方式；另调整 `manual_native_task_progress_smoke`，预置 COM/notifier 以跳过测试内写快捷方式和注册表。生产路径未改。最终 `cargo check --locked` 仍退出 0（`final-cargo-check2.log`）；Toast 8 项测试通过、2 项手动原生测试 ignored；两条前台终态/撤回测试通过（`final-focused-tests4.log`）。
- 独立操作：PowerShell 临时将开始菜单快捷方式替换为测试 exe 的 AUMID 快捷方式，预置 `LOCALAPPDATA` 下的本地 PNG 并以 `REG_SZ` 写入 `IconUri`；`Get-StartApps` 可见 `BiliLotteryRust.Desktop`。测试子进程仍调用 `CreateToastNotifierWithId` 时立即返回 `0x80073D54 该进程没有程序包标识符`，未进入 Preparing 阶段，无真实 Toast/截图。证据：`native-smoke4.log`、`native-smoke5.log`、`native-smoke6.log`、`native-prepare` 产物。
- 已恢复原快捷方式（目标 `D:\BiliLotteryRust\bili-lottery-desktop.exe`，SHA-256 `906C35A18771D9052CE9968623DED0C0C1D497935ED3661523D8EF8F3DC5034E`），删除测试 `IconUri` 与 `LOCALAPPDATA` 图标，注册表恢复为仅 `DisplayName`。该轮未获得视觉/无障碍/点击证据，版本仍为 `0.8.0`；待可在不受限桌面上下文运行最终程序的验证环境继续。

### 自动接续第2轮：补齐进度通知静默语义，实机验证继续受限

- 审查发现普通 Toast 遵循 `notification_sound` 而任务进度 Toast 的 `task_document()` 未写 `<audio>`，首次后台展示会触发系统默认提示音，即使设置关闭了提示音；进度属于非紧急状态，现已在 `task_document()` 明确加入 `<audio silent="true"/>`，并在原生 XML 测试中断言。该修改只影响进度通知首次 `Show`，不改变普通提醒、声音设置或更新语义。
- 最终 `cargo check --locked` 退出 0，5 项既有警告（`final-cargo-check3.log`）；重建测试二进制成功；最终聚焦回归 `final-focused-tests5.log`：Toast 8 项通过、2 项手动原生 ignored，UI 20 项通过，任务进度 3 项通过，只读批次清理 1 项通过。未重试被拒绝的桌面启动工具，也未再尝试会写开始菜单或 WinRT 身份注册的原生冒烟。
- 实机视觉、点击导航、浅深/高对比/缩放/Narrator 仍未验证，版本保持 `0.8.0`，候选 `0.9.0` 待不受限桌面上下文验证后再评估。

### 自动接续第2轮：版本一致性复核，实机条件未改变

- 本轮重新读取 Goal、Timeline、`VERSIONING.md`、`README.md`、`Cargo.lock` 和当前 Git 状态。Goal 仍为 active（round 2/3）；Timeline 中真实桌面证据与无障碍/性能任务仍 blocked，版本后复验仍 pending。
- 版本一致性核对：`Cargo.toml`、`Cargo.lock` 本包记录、`CHANGELOG.md` 首标题和 README 当前版本示例均为 `0.8.0`；`git diff --check` 退出 0。当前可见工作区改动只有本续接的 `docs/version-review.md`，未发现应用源码或版本文件并发变化。
- 本轮没有用户提供的不受 DSH 子进程限制的真实 Windows 桌面执行上下文，因此未运行最终程序、桌面控制或 native smoke。横幅、通知中心、归属图标、点击导航、前后台/关闭门控、浅深/高对比/缩放、Narrator 和长时间性能证据仍未取得；本需求保持 `0.8.0`，`0.9.0` 仍仅为候选，不升版。

## 2026-12-21：弹幕任务通知进度条按条数变化（返工待实现）

- 用户新增要求：弹幕任务通知进度条应按本批实际要发的弹幕数及已发送进度变化，不能只按主播数在主播整轮完成后跳变。
- 只读预审：`Action::Danmaku` 的 `send()` 每次 `medal_danmaku` POST 发送一条，单主播可循环多次；当前 `TaskProgress` 将主播维度 `Stats.done/total` 原样投影到 Toast，所以出现进度不变化。`Stats.sent` 已按实际进入发送阶段的 POST 计数，可作为分子语义参考。详细返工单为 `.shared/notification-progress-20261221/danmaku-progress-rework.md`。
- 返工要求：新增或等价提供 Danmaku 专用条数级 `done/total`，分母按有效目标的任务缺口计算并受单主播上限/本地已接受下限约束；每个已进入发送阶段的 POST 立即推进一次，明确拒绝和结果未知算已尝试，写前跳过不算；Like 保持主播维度，暂停/停止/冷却/详情收紧/不重发语义不变，并补齐相关回归。
- 当前状态：本协调/验收会话及继承其角色约束的代理不能直接修改应用源码，尚无实现或测试结果；未改变版本文件。当前版本保持 `0.8.0`，本次修复及原通知图标实机验收均未满足升版门槛。

### 自动接续第3轮：源码未变，返工仍等待实现职责

- 本轮重新核对 Goal、Timeline、返工单和 Git 状态：Goal 仍 active（round 3/4），`git diff --name-only -- src` 为空；`Cargo.toml`、锁文件、更新日志和 README 版本基线仍为 `0.8.0`，`git diff --check` 退出 0。
- 弹幕通知条数级进度尚未实现或测试；只读预审和返工单不作为功能证据。当前会话及继承其角色约束的代理不能直接修改应用源码，需由具备应用实现职责的执行者按 `.shared/notification-progress-20261221/danmaku-progress-rework.md` 落地。
- 本轮不升版、不运行真实 B 站请求、Windows Toast 或 native smoke；原有真实通知/图标/无障碍/性能缺口继续保持。

### 自动接续第1轮：版本元数据复核，实机上下文未提供

- 本轮重新读取最新交接与实时工作区；Goal 为 active（round 1/6），Timeline 的实机上下文与四维证据仍 blocked。未发现用户提供的不受 DSH 子进程限制的真实 Windows 桌面执行上下文。
- 独立核对 `Cargo.toml`、`Cargo.lock` 本包记录、`CHANGELOG.md` 首项、README 当前版本示例及 `cargo metadata --locked --offline --no-deps --format-version 1`，版本均为 `0.8.0`；`git diff --check` 退出 0。此项仅确认版本一致性，不代表重新编译、功能回归或真实桌面验收通过。
- 横幅/通知中心/归属图标、交互与点击导航、前后台/关闭门控、浅深/高对比/缩放、Narrator 和长时间性能的真实证据仍缺失；保持 `0.8.0`，候选 `0.9.0`，不升版。未运行最终程序、桌面控制、native smoke、`cargo check` 或测试。

### 自动接续第2轮：桌面上下文未提供，保持验收阻塞

- 本轮重新检查 Goal（active，round 2/6）、Timeline、最新状态记录与 Git 状态；未收到可用的不受 DSH 子进程限制的真实 Windows 桌面执行上下文。功能、审美、性能与无障碍实机验收继续 blocked。
- 实时 `Cargo.toml` 仍为 `0.8.0`；`git diff --check` 退出 0，唯一可见工作区改动仍为本版本评估记录。此轮没有重复版本元数据检查，也没有运行最终程序、桌面控制、native smoke、Cargo 或测试。
- 真实通知横幅/通知中心/归属图标、点击导航、前后台及关闭门控、浅深/高对比/缩放、Narrator 与长时间性能证据均仍缺；保持 `0.8.0`，`0.9.0` 仍仅为候选，不升版。Goal 保持 active。

### 自动接续第3轮：发现弹幕条数进度返工仍待实现

- 本轮重读 Goal（active，round 3/6）、Timeline、状态文件和实时 Git 状态；仍无用户提供的不受 DSH 子进程限制的真实 Windows 桌面执行上下文。未运行最终程序、桌面控制、native smoke、Cargo 或测试。
- 当前状态材料另记录了弹幕通知进度条按本批弹幕条数推进的返工要求；现有 `TaskProgress` 仍投影主播级 `Stats.done/total`，返工尚未实现且没有相关测试证据。既有57项聚焦离线测试不覆盖此项。后续执行者应将该返工完成后的最终快照作为最终回归与实机验收对象；本会话不修改应用源码。
- 因此版本条件除实机上下文外，还缺条数级进度实现与相关回归，以及通知/图标的功能、审美、性能、无障碍证据。保持 `0.8.0`，候选 `0.9.0`，不升版；Goal 继续 active。

### 自动接续第4轮：源码复核确认条数级进度尚未落地

- 本轮重新读取 `src/notification.rs`、`src/medal.rs`、`src/toast.rs` 与弹幕发送路径。`TaskProgress.done/total`、`MedalState::sync_task()` 和 Toast `task_progress_values()` 仍按主播显示；`Worker::count_write()` 只更新 `Stats.sent/accepted/rejected`，未发布新的任务进度快照。由源码可确认，单主播多条 POST 不会逐条推进现有通知进度；该返工仍未实现，且本轮没有运行测试。
- 实时 Git 状态仍仅显示 `docs/version-review.md` 修改；`Cargo.toml` 当前 `0.8.0`。未收到真实 Windows 桌面上下文，未运行程序、桌面控制、native smoke、Cargo 或测试。此源码核对只确认缺口，不替代回归或用户路径验证。
- 升版仍不满足：待条数级进度实现及相关失败路径回归、真实通知与图标四维实机证据闭合后，才按 `VERSIONING.md` 重新评估；目前 `0.8.0` 不变，`0.9.0` 仅为候选。
- 并发差异边界：后续 Git 状态复核新出现 `src/log_archive.rs` 与 `src/log_db.rs` 修改，不属于本通知任务；本会话未读取差异、未修改、未纳入验证。此前“仅版本评估文档修改”只描述先前检查时点，不代表当前工作区；最终集成前需独立复核并发差异。
- 第4轮收尾复查再发现 `src/medal_panel.rs`、`src/logging.rs` 变为 dirty；本会话未读取或改动这些并发差异。当前可见修改为本文件及 `src/log_archive.rs`、`src/log_db.rs`、`src/logging.rs`、`src/medal_panel.rs`；通知核心源文件未显示 dirty，但无本轮 Cargo 或测试证据。版本继续保持 `0.8.0`。

## 2026-12-21：勋章墙列表行视觉整理（验证未完成）

- 范围：`src/medal_panel.rs::medal_list_row` 将选中行从粗左边线/底部分隔改为圆角细描边与柔和主题衬底，微调行内间距；列表列布局、滚动测高、框选及任务数据逻辑不变。属于兼容现有操作的小范围用户可见界面改善，分类 PATCH，候选 `0.8.1`。
- 当前版本保持 `0.8.0`：`cargo test --locked hidden_medal_task_details_toggle -- --ignored --nocapture --test-threads=1` 在编译 `vswhom-sys` 时失败，环境没有 `cl.exe`；未运行测试及实际界面路径。`cargo fmt --check` 和对 `src/medal_panel.rs` 的 `rustfmt --check --edition 2021` 均因工作区既有多文件格式差异失败，未运行格式化以免改动无关文件；本文件的 `git diff --check` 通过。
- 升版条件仍缺：可用 MSVC 环境下的 `cargo check --locked`、勋章墙列表实绘与交互滚动验证，以及最终代码对应的验证证据。未改版本文件、更新日志或 README；未构建/发布程序。工作区同时存在其他会话的 dirty 源码与本记录变化，不将它们纳入本项验收。

## 2026-12-22：三项请求间隔下限调整为100毫秒（验证受并发编译阻塞）

- 范围：监控 HTTP 请求、勋章墙 HTTP 请求和批量点赞的可配置下限统一为 100 毫秒；HTTP 间隔上限仍为 10000 毫秒，批量点赞仍允许到 `u64::MAX`；三个默认值保持监控 1500、勋章墙 1500、批量点赞 5000 毫秒。相关生产与设置边界改动仅计入 `src/model.rs`、`src/settings.rs`，导入边界回归同步修正于 `src/store.rs`；未改 `src/medal.rs`、`src/medal_panel.rs` 或其他设置逻辑。
- 分类：兼容现有配置和操作的用户可见修复，PATCH 候选 `0.8.1`。当前版本仍保持 `0.8.0`，不修改 `Cargo.toml`、`Cargo.lock`、`CHANGELOG.md` 或 README 当前版本示例。
- 独立审查：约 2026-12-21 23:07（+08:00）的只读快照覆盖 `src/model.rs`、`src/settings.rs`、`README.md` 及三份设置/勋章说明；未发现范围内问题。审查核对三项常量、`Config.validate` 归一化、99→100/100保留/HTTP上限/点赞无额外上限，以及四处现行文案；该审查未编译，也未进行真实设置 UI 路径验证，仅作为时间点快照证据。
- 编译环境：`call msvc-env.cmd && where cl.exe/rc.exe/mt.exe/fxc.exe` 退出码 0；MSVC 路径已确认。最终快照上的 `cargo check --locked`、`cargo test --locked model::tests -- --test-threads=1` 和 `cargo test --locked settings::tests -- --test-threads=1` 均退出码 101，未进入目标用例。`cargo check` 被并发 `src/log_db.rs:106` 的 `Row` 缺少 `request_template` 字段阻断；两项测试另被并发 `src/logging_tests.rs:398`、`:404` 调用不存在的 `LogBuffer::push` 阻断。原始日志在 `target/interval-100-final/`。
- 用户路径与结论：真实设置界面入口、99 被拒绝及 100 被接受的输入路径未执行；源码检查和独立审查不能替代该验证。由于编译、相关回归及用户路径条件未闭合，保留 `0.8.0`，`0.8.1` 仅为候选，待并发编译错误解除后在最终快照重跑检查并补做设置 UI 验证。未构建或发布新程序，未提交 Git、创建标签或上传。

### 追加复测说明

- 上述首轮日志记录了当时的并发阻塞；在默认值和导入边界最小修正完成后，第二轮最终快照复测使用 `target/interval-100-final2/`。`cargo check --locked`、`cargo test --locked model::tests -- --test-threads=1` 和 `cargo test --locked settings::tests -- --test-threads=1` 仍均退出码 101，未进入目标用例。
- 第二轮当前并发阻塞为 `src/medal.rs:1199` 的 `Action::AutoDanmaku(_)` 非穷举匹配；两项测试构建另受 `src/logging_tests.rs:398`、`:404` 调用不存在的 `LogBuffer::push` 阻断。该会话未修改或修复这些文件，且不把它们归入100毫秒下限范围。版本结论不变：保持 `0.8.0`，`0.8.1` 仍仅为候选。

## 2026-12-22：日志请求模板与归档改动复核（回归受拒绝访问阻断）

- 范围：对共享工作区日志/API改动作独立静态复核与最终编译/聚焦回归；未修改应用源码。当前 HEAD 为 `f02f10fb445d0ce08203c47955c71d1e0907ca7c`，版本仍为 `0.8.0`。工作区另有勋章、设置、模型及文档改动，本次未将其纳入日志/API验收，也未覆盖或重写既有记录。
- 静态链路核对：`src/api.rs` 构造隐藏参数值与凭据的请求模板；`src/logging.rs` 将模板写入独立字段；`src/log_db.rs` 的分页 decode 不加载模板，详情由单独 getter 懒加载，v2/v3→v4迁移断言存在。未找到请求模板脱敏正向落盘/复制的专用回归；cURL 单引号参数形式未验证 Windows CMD/PowerShell 可直接重放，界面明确提示模板不能直接重放。此为源码抽样结论，不是安全审计或 UI 验收。
- 编译：首次直接 `cargo check --locked` 因当前 shell 未初始化 MSVC、找不到 `cl.exe` 退出 1；按项目 `msvc-env.cmd` 初始化后重跑 `cargo check --locked` 退出 0。成功输出有 8 项警告，包括日志 `log_response` 死代码及并发勋章/WebDAV未用项；未新增依赖。
- 聚焦回归：`cargo test --locked logging -- --test-threads=1` 退出 1，18项通过、2项忽略，`log_archive::tests::winner_list_is_searchable_exportable_and_restored_without_network_logging` 因 `拒绝访问。 (os error 5)` 失败；按完整测试名单独复跑仍为同一错误。`cargo test --locked log_db::tests -- --test-threads=1` 退出 1，18项测试全部在初始化阶段因相同 OS error 5 失败、1项基准忽略。没有证据定位拒绝访问的具体文件或根因；不得把这些命令记为通过，也未通过改变临时目录/权限绕过失败。迁移及请求模板正向行为因此没有本轮运行时通过证据。
- 其他边界：未做真实 UI/复制交互测试、完整测试套件或发布构建；工作树其他并发修改不在本次回归范围。最终 `git diff --check` 退出 0；Cargo 版本保持 `0.8.0`。因相关回归和用户路径条件未闭合，不升版，未构建或发布新程序、未提交 Git 或创建标签。后续应先由负责执行者查明并修复测试环境的拒绝访问原因，再在不改动并发范围的冻结快照上重跑日志/数据库迁移与请求模板回归；UI路径若纳入版本交付，另需独立验证。

## 2026-12-22：最终工作区续验（默认测试通过，用户路径与性能仍未覆盖）

- 范围：不重置共享脏工作树；仅由实现者恢复 `src/logging_tests.rs` 对 0/30/45/76 秒的可控时间序列（经当前 `LogBuffer::push_template`），在 `src/medal_panel.rs` 为 tooltip 闭包克隆 `name` 以保留后续无障碍标签借用，并修正 `src/api.rs`、`src/store.rs` 三处仍期待旧 1500ms 下限的测试断言。没有改产品逻辑来迎合测试；显式 `readRequestGapMs=500` 仍断言导入后保持 500，旧配置默认仍为 1500。
- 最终快照独立验证：`cmd /c build.cmd --debug` 退出 0；经 `msvc-env.cmd` 初始化后 `cargo check --locked` 退出 0；`cmd /c build.cmd --test` 退出 0，**763 passed、0 failed、26 ignored**。全量结果含恢复后的日志时间边界用例和三个请求间隔用例。首轮测试在断言更新前有三项旧下限预期失败（实现下限 100ms、测试仍期待 1500ms），修正测试后全量重跑通过。`stored_request_gap_roundtrip_and_old_file_defaults` 首次在系统 TEMP 下因 Windows OS error 5 无法创建测试目录，按 `build.cmd` 的 `target\\tmp` TEMP/TMP 隔离后同用例通过；此为测试夹具临时目录访问失败，不是断言失败。
- `git diff --check` 退出 0；仅有 `src/model.rs`、`src/settings.rs` 的 CRLF→LF 提示。Cargo 版本仍为 `0.8.0`。这只证明当前默认测试套件与编译状态，不把 26 项 ignored GUI/手工检查算作通过；没有执行整项目真实用户路径、CPU/RSS/功耗或延迟 profile，也不声称已量化改善资源性能。
- 另在该测试二进制上执行两个显式 ignored 的微基准（各 1 passed，仅合成数据）：`compare_refresh_costs` 的 10,000 行×200 次刷新中，全量比较/复制累计 437.3331ms、增量刷新 177.2196ms；1,000 项设置×20 轮中逐项草稿累计 2.1775303s、批量草稿 38.2903ms。`compare_smart_trim_costs` 的满载 10,000 行×100 次单行淘汰中，直接调用批量裁剪累计 246.4112ms、单行裁剪 503.1µs；生产 `trim()` 在每次仅多一行且未超字节预算时会选 `trim_smart_one()`，批量路径对应容量骤缩/字节溢出，不把该基准差异外推为日常热路径回归。以上是单次进程内计时，无前后版本基线、置信区间、CPU/RSS profile 或真实工作负载，不能据此声称整应用性能提升。
- 版本结论：三项请求间隔断言修正与面板闭包所有权修复不改变用户行为；共享工作区仍有多文件并发 dirty 修改且没有逐项冻结/验收，设置入口真实交互及性能测量尚缺。保留 `0.8.0`，不把其他未验收改动合并升版。若将 100ms 请求间隔下限作为独立用户可见交付，应在冻结源码上补真实设置 UI 输入验证并按 `VERSIONING.md` 重新评估 PATCH 候选 `0.8.1`。
- 发布边界：未构建 Release、安装包或新分发产物，未提交 Git、创建标签、推送或发布。

## 2026-12-22：共享工作区后续复验（复制路径仍未验收）

- 当前版本复核：`Cargo.toml` 的 `[package].version`、`Cargo.lock` 本包记录、`CHANGELOG.md` 首标题及 README 当前版本示例均为 `0.8.1`。本轮不改版本文件；剪贴板用户路径仍失败，不能以 provider patch 或编译通过代替风险闭合，也不将未验收共享改动合并升版。
- provider 补丁：`Cargo.toml` 通过 `[patch.crates-io]` 指向本地 `vendor/gpui-pre-windows`。独立核对依赖解析使用本地 provider；写剪贴板路径把 `WindowsPlatform::handle` 作为 HWND 传给 `OpenClipboard`，读路径仍传 `None`。Microsoft 文档说明 `OpenClipboard(NULL)` 后 `EmptyClipboard` 会把 owner 置空并使之后 `SetClipboardData` 失败；此补丁针对该可复核根因。Cargo 锁文件的 gpui-pre-windows registry 来源/checksum 被移除，本包版本仍为 0.8.1；未升级其他依赖。
- 已通过：实现者报告 `startup::tests` 7 项通过及 `cargo check --locked` 退出 0；主代理独立运行的 `cargo test --locked log_db::request_template_tests -- --test-threads=1` 为 2 项通过。完整串行 `cargo test --locked -- --test-threads=1` 作业 `pwsh-2695d823cc7b4a94` 退出 0，原始输出 [job output](C:/Users/minis/AppData/Local/Temp/dsh-spill-HNbYpB/session-c75b6a232198/3f4da265c72c-job_output.txt) 报 `running 802 tests`；逐项输出计数为 776 `ok`、26 `ignored`、0 `FAILED`。日志末尾没有标准 `test result` 汇总行，故计数以逐项状态为据；26 个 ignored 测试（含隐藏日志中心 GUI）未计作通过。`git diff --check` 退出 0。
- 未通过的复制用户路径：独立复跑 `hidden_lottery_network_history_search_and_detail_at_minimum_viewport` 仍在 `src/ui_log_center.rs:1370` 断言处失败，panic 于 `:1405`，报告“实际复制详情失败”。因此没有证据区分点击回调未触发与剪贴板访问被系统拒绝，不能宣称日志详情复制已修复或用户路径验收通过。
- 平台边界：provider 自带原生剪贴板测试在有 HWND 与无 HWND 两种情形均从 `OpenClipboard` 得到 `HRESULT(0x80070005)`（Access denied）。这是本机桌面环境拒绝访问的证据，不是补丁写入成功或失败的产品结论；真实剪贴板写入尚未验证。当前缺少可用的本机剪贴板实机路径，且没有整应用 CPU/RSS/功耗 profile；不把合成微基准外推为整应用性能改善。
- 结论与下一步：保持 `0.8.1`，暂不写入 `0.8.2`。先取得允许剪贴板访问的 Windows 运行环境，独立复验 provider 的实际写入/读取，再重跑最小视口日志详情复制路径；若路径仍失败，返工单仅针对证实失败项。确认最终共享快照后再按 `VERSIONING.md` 重新评估版本。未构建 Release/安装包、未发布、未提交 Git、未创建标签。

## 2026-12-22：登录自启动归属校验续修（保持 0.8.1）

- 分类：兼容性修复，候选 PATCH `0.8.2`；本轮未达到安装/启动用户路径验证条件，因此保留 `0.8.1`，不将其他共享改动一并视为验收。
- 修复：嵌入 PowerShell 的旧任务分支不再把 `(if ...)` 作为命令执行；卸载器改用独立 `WScript.Network` COM 对象获取用户名；已有任务启用后清理旧 Run 失败时恢复原路径及启用状态；关闭时尽力获取当前 EXE，使仅存在旧 Run 项的情况能进入归属校验清理。所有同名外来任务/Run 值仍拒绝操作。
- 最终验证：加载 `msvc-env.cmd` 后串行运行 `cargo test --locked startup::tests -- --test-threads=1`，16 通过、0 失败（`target/startup-followup-tests.log`）；随后 `cargo check --locked` 退出 0（`target/startup-followup-final-check.log`，12 项现有警告）。实际 Windows PowerShell 回归执行生产 `Owned` 函数，使用内存任务定义覆盖旧任务、标记任务、路径、外来参数和用户；在创建 Schedule.Service 之前截断，不读写真实计划任务或注册表。首轮专项 12 通过、2 失败来自回滚步骤的调用断言不一致，已修正同路径多余恢复调用并在最终16项中通过，不隐去该失败。
- 尚缺：Inno 安装器构建及隔离安装/升级/卸载、登录自启实际路径、图片修复最终专项及通知用户路径；本轮未运行全量回归，未创建或删除真实启动项，未构建 Release/安装包、未发布。静态性能抽样无可证明瓶颈，未测 CPU/RSS/功耗，不宣称性能收益。

## 2026-12-22：登录自启动续验图片专项与安装器可用性

- 图片/通知专项：加载 `msvc-env.cmd` 后串行运行 `lottery_info::tests`（5 passed）、`lottery_result::tests`（16 passed）、`notification::tests`（12 passed）、`prize_image::tests`（7 passed、1 ignored，忽略项需要 Windows 图形环境）、`app_info::tests`（命令退出 0）。五组命令均未修改真实任务、注册表或用户数据。
- Inno 可用性：当前会话 `ISCC.exe` 不在 PATH，标准 `Program Files`/`Program Files (x86)` Inno Setup 6 路径也未发现；因此未构建安装包，不能进行隔离安装/升级/卸载验证。后续需提供已安装 Inno 或单独构建环境，再以临时安装目录和隔离用户配置完成验证。
- 版本结论：本次仅补充测试证据和工具可用性检查，不改变源码版本；安装器、登录自启真实路径仍未验收，保持 `0.8.1`，候选 PATCH `0.8.2` 不升版。未构建 Release/安装包、未发布、未提交 Git 或创建标签。

## 2026-12-22：续 1 奖图、弹幕进度、详情入口与日志索引

- 分类：兼容性用户可见修复及有证据的日志查询性能修复，候选 PATCH `0.8.2`；保持 `0.8.1`，因为真实桌面通知/详情路径、剪贴板及安装验收仍缺。
- 修复：发现通知仅使用记录自身经官方 CDN 校验的奖图，不再要求无来源记录携带旧默认 URL；弹幕任务通知按 `TaskKind` 显示已尝试条数与可确定计划，勋章 `Stats` 仍按主播统计，拒绝/未知结果计尝试且写前跳过不计；勋章墙 `OpenRoomDetail` 事件接入详情桥并校验账号、主播及房间快照；日志模板 partial index 在新建及既有 v4 重开时补建。
- 验证：`cargo check --locked` 退出 0；奖图专项 1/1；日志专项 21 passed、1 ignored；弹幕匹配专项 31 passed、1 ignored；完整串行测试与实际绘制/通知用户路径仍待运行或受 Windows 图形环境限制。旧程序 schema 白名单拒绝 v4，不能宣称无损降级。
- 发布状态：未升版、未构建 Release/安装包、未发布、未提交或创建标签。剩余条件是完整串行回归、可执行程序中的详情/通知交互核验及安装/启动验收。

## 2026-12-22：0.8.2 源码升版（桌面及安装验收待完成）

- 分类与版本：兼容性用户可见修复及日志查询性能修复，PATCH；从 `0.8.1` 升至 `0.8.2`。按当前版本规则，未完成全部真实桌面/安装验收不再阻止源码版本更新；这不代表发布验收完成。
- 纳入范围：发现奖图通知的来源归属修正；弹幕通知按尝试条数及已确认计划显示进度，Stats 仍按主播统计；勋章墙直播详情事件接入 UI 订阅和视图桥；日志模板部分索引及既有 v4 数据库重开补建。
- 已有验证证据（来自本轮交接记录）：`cargo check --locked` 通过；完整串行 `cargo test --locked -- --test-threads=1` 为 789 passed、26 ignored、0 failed；专项日志数据库 21 passed/1 ignored、弹幕匹配 31 passed/1 ignored、奖图专项 1 passed；`git diff --check` 通过。此处引用已完成结果，不代表本次重新运行 Cargo。
- 尚需测试/验收：①在真实 Windows 绘制与输入中验证 `OpenRoomDetail` 点击、详情关闭和滚动，以及过期账号分支；②验证真实通知 Toast/奖图路径和剪贴板读写；③验证登录自启动的任务注册、实际登录启动及关闭清理；④在具备 Inno Setup 的环境构建安装包并隔离验证安装、升级、卸载。上述项目未在本轮确认通过，不影响本次源码升版，但必须在发布/安装交付前完成并追加证据。
- 兼容性与发布边界：旧程序 schema 白名单拒绝 v4，不能宣称无损降级。未构建 Release/安装包，未提交 Git、创建标签或发布；`0.8.2` 是源码版本，不代表已有对应分发产物。
- 版本文件：Cargo.toml、Cargo.lock 本包版本、CHANGELOG 首标题及 README 当前版本示例均更新至 `0.8.2`；未改依赖。按本次用户要求未重新运行 Cargo，版本同步仅做文本核对。

## 2026-12-22：修复 0.8.2 安装脚本编译错误

- CI 日志 137984219448：Release 构建及清单检查完成，Inno Setup 6.7.1 在 `windows.iss:102:58` 报 `Identifier expected`。改用 `IDispatchInvoke` 读取保留字 `Type`，保留登录触发器类型 9 和任务归属校验。属于同批次构建语法修正，未改变预期安装或卸载行为，维持 `0.8.2`。
- 本地 `packaging/package.ps1 -VersionOnly` 返回 `0.8.2`；`-SkipBuild -PortableOnly` 因旧 EXE 为 `0.8.0.0` 被拒绝（退出 1）。未找到 ISCC，未重新构建或发布。待在有 Inno Setup 的环境执行完整 `package.cmd`，并隔离验证卸载时仅清理归属匹配的登录任务。

## 2026-12-22：数据库恢复失败的权限对照补证（保持 0.8.2）

- 失败证据：在隔离临时根 `target/tmp/restore-investigation` 下，串行执行两个定向用例的受限运行（命令为 `call msvc-env.cmd && cargo test --locked --offline --bin bili-lottery-desktop -- database::backups::tests::restore_apply_revalidates_preview_and_keeps_rollback_snapshot database::sync::tests::backup_sync_cross_file_second_commit_failure_and_startup_recovery_restore_every_component --test-threads=1 --nocapture`）退出 101，结果为 `0 passed; 2 failed`。日志 [restore-investigation-repro.log](../target/restore-investigation-repro.log) 第 75–97 行显示：备份恢复在 Windows 原子替换处返回 `os error 5`；跨文件同步的整包回滚随后在同一原子替换处失败，保留了原始错误链。
- 对照证据：切换完全权限后，使用同一个已构建测试程序、同一 `TEMP/TMP` 根目录和同样的两个测试名串行复测，退出 0，`2 passed; 0 failed`；日志 [restore-investigation-control.log](../target/restore-investigation-control.log) 第 2–6 行。该对照支持受限运行环境触发拒绝访问，但当前证据不足以区分 ACL、目录权限、文件属性或外部句柄，不能据此修改生产恢复原子替换逻辑或把全量回归标为通过。
- 代码与版本边界：当前 HEAD `806aa61` 已仅增强 `src/backup_sync_tests.rs` 的失败错误链、保留原回滚断言，并修正 Windows 测试连接的阻塞模式；未改生产恢复逻辑、不放宽断言。上述权限对照是在原交接快照上的两项定向结果，不代表当时完整回归通过。
- 当前 HEAD 定向复验：在 `target/tmp/restore-current-head` 隔离 `TEMP/TMP` 下运行 `call msvc-env.cmd && cargo test --locked --offline --bin bili-lottery-desktop -- database::backups::tests::restore_apply_revalidates_preview_and_keeps_rollback_snapshot database::sync::tests::backup_sync_cross_file_second_commit_failure_and_startup_recovery_restore_every_component --test-threads=1 --nocapture`，外层退出 0；两项均通过（2 passed、0 failed、814 filtered out）。完整日志为 [restore-current-head.log](../target/restore-current-head.log)。本次结果表明两个定向用例在当前运行环境/HEAD通过，但不单独确定此前 `os error 5` 的具体权限机制。
- 版本与验收边界：版本保持 `0.8.2`，测试夹具/诊断改动不触发升版。此处仅验证两项数据库定向用例，不代表完整测试套件、GUI、安装或发布验收通过；发布待验仍按本记录前述条目执行。本段追加结果，不覆盖先前失败记录。

## 2026-12-23：澄清请求模板与响应正文脱敏（0.8.3 → 0.9.0）

- 分类：MINOR（与本批其他用户可见功能合并升版）。兼容旧配置：新增 `log_request_redact` 默认开启；响应正文脱敏开关仅影响后续采集，不改写历史。关闭请求详情开关后可显示已知接口的非敏感参数值，但 Cookie、CSRF、签名、敏感字段和敏感 URL 仍强制隐藏。
- 回归：首次定向编译因测试引用了错误的模块路径失败（E0433）；改为检查实际日志条目后，`call msvc-env.cmd && cargo test --locked --offline --bin bili-lottery-desktop -- response_redaction_changes_only_future_bodies_not_request_templates request_template lottery_api_archive_respects_stage_capture_and_persistence_switches --test-threads=1` 通过（14 passed、0 failed、803 filtered out）。新用例覆盖开启→关闭→开启，确认工作台和归档正文保留采集时的状态，请求模板保持相同且不含测试凭据或参数值。
- 源码版本：Cargo.toml、Cargo.lock 本包记录、CHANGELOG 首个版本标题、README 当前版本示例均同步到 `0.8.3`，未更新依赖；`cargo metadata --locked --offline --no-deps --format-version 1` 返回 `0.8.3`。
- `cargo fmt --all -- --check` 返回 1，包含仓库既有的格式差异（例如未修改的 build.rs）；未全量重排。未运行完整测试套件、真实 Windows 界面及剪贴板手验，也未构建 Release 或安装包；未提交、打标签或发布。正式发布前仍需完成对应验收。

## 2026-12-23：主播详情与房间记录完善（0.9.0 → 0.10.0）

- 范围：主播详情只显示规范房间号；详情增加最近开播/下播时间（仅本机观测，未知显示“未知”）、观测说明、开播提醒开关（按当前配置实时读取）、来自勋章墙的加入直播列表入口及编辑分组/备注/置顶入口（复用既有标签编辑器）；详情异步读取并展示该房间本机抽奖记录摘要（全部账号、中奖数、电池所得，旧记录收入明确标注为估计值），提供按房间号精确查询全部记录的入口；修复详情弹窗覆盖页面时滚动内容节点无障碍 ID 冲突（内容节点 ID 改为随视口区分）。属于新增用户可见功能，按规则归类 MINOR，与本工作区已有的 0.9.0 改动（勋章墙弹窗、网络诊断脱敏）分开作为本批交付升版；旧配置与既有数据格式保持兼容。
- 本批验证：`call msvc-env.cmd && cargo test --locked live_duration -- --nocapture` 退出 0，`2 passed; 0 failed`（`live_duration_requires_streaming_valid_local_time_and_non_future_instant`、`live_duration_rejects_dst_gap_and_overlap_instead_of_guessing`）；首次按 `ui_room_history` 过滤运行了 0 项测试（`820 filtered out`，不作为通过），改用实际模块路径 `room_history::tests` 重跑后退出 0，`2 passed; 0 failed`（`summary_uses_shared_battery_units`、`legacy_income_is_explicitly_an_estimate`）。日志分别保存为 [room-detail-live-duration.log](../target/room-detail-live-duration.log)、[room-history-summary-tests.log](../target/room-history-summary-tests.log)。
- 编译与差异检查：`cmd /d /c "call msvc-env.cmd && cargo check --locked"` 退出 0，保存于 [room-detail-cargo-check.log](../target/room-detail-cargo-check.log)；`git diff --check` 退出 0（仅输出仓库既有 `src/model.rs`、`src/settings.rs` 的 CRLF 提示），保存于 [room-detail-diff-check.log](../target/room-detail-diff-check.log)。编译输出仅有仓库既有未使用项警告。
- 隐藏 GUI 回归证据：修复前 [room-detail-hidden-rerun.log](../target/room-detail-hidden-rerun.log) 与 [room-detail-hidden-content-id-fix.log](../target/room-detail-hidden-content-id-fix.log) 均显示 `Duplicate a11y node id` 触发 panic，测试进程以 `0xc0000409`（`STATUS_STACK_BUFFER_OVERRUN`）退出；修复滚动内容节点 ID 后 [room-detail-a11y-provenance.log](../target/room-detail-a11y-provenance.log) 显示 `1 passed; 0 failed; 0 ignored`，且日志保留 `ROOM_DETAIL_A11Y_UNAVAILABLE debug_a11y_tree_json returned None; accessibility-tree validation not executed` 与 `ROOM_DETAIL_EDITOR_A11Y_UNAVAILABLE editor field validation not executed`，因此无障碍树字段断言和编辑器字段校验未实际执行，不能表述为已通过；本会话未重跑该隐藏 GUI 用例，仅引用并保留上述真实日志。
- 版本同步：升版前重读工作区版本文件，`Cargo.toml`、`Cargo.lock` 本包段、`CHANGELOG.md` 首项和 README 当前示例均为 `0.9.0`，`Cargo.lock` 相对 HEAD 仅本包版本一行变化，无依赖升级；确认本批可归属后同步为 `0.10.0`，并保留其他会话既有改动（网络日志、脱敏、api/model/settings、勋章墙等）。升版后 `cargo metadata --locked --no-deps --format-version 1` 退出 0 且返回 `0.10.0`（[room-detail-version-meta.log](../target/room-detail-version-meta.log)），再次运行 `cargo check --locked` 退出 0（[room-detail-cargo-check-post-version.log](../target/room-detail-cargo-check-post-version.log)）。
- 未执行与发布边界：未运行完整测试套件、真实 Windows 界面手验及无障碍树断言；未构建 Release EXE 或安装包，未提交 Git、创建标签或发布。源码升版不代表已发布，正式发布前仍需完成完整测试、界面验收、构建与安装包验证。

## 2026-12-23：共享直播间详情与开下播历史（0.10.0 → 0.11.0）

- 分类：新增本机开下播历史浏览能力，按 MINOR 升版；同时修复勋章墙与工作台详情数据不一致，将勋章卡片和列表的加入操作移入详情。历史使用 SQLite 兼容附表，仅保存确认的状态切换，不从旧版的最近开下播时间推造历史；已有配置和记录不需迁移。
- 版本同步：升版前确认版本文件无并发改动；`cargo metadata --locked --no-deps --format-version 1` 返回 `0.11.0`，与锁文件、日志首项和 README 一致；锁文件只改本包版本，无依赖升级。
- 集成检查：`build.cmd --test` 首次因界面接线中的 Rust 类型和借用错误退出 1，第二次因测试缺少 `merge_times` 导入退出 1；两次均未执行测试，保留 [首次日志](../target/room-stream-full-tests.log) 和 [第二次日志](../target/room-stream-final-tests.log)。修复后以隔离的应用数据目录重跑，退出 0，主套件 **801 通过、0 失败、26 忽略**，包含旧库兼容、本地历史去重/分页、工作台和勋章墙分别写入及详情快照解析回归；见 [最终测试日志](../target/room-stream-verified.log)。`git diff --check` 通过。
- 隐藏窗口回归：单独运行 `cargo test --locked hidden_room_detail_real_click_scroll_escape_and_close -- --ignored --test-threads=1 --nocapture`，退出 0，**1 通过**，验证两列不重叠、工作台详情打开/滚动/关闭、键盘激活、提醒独立操作，以及分组编辑入口；见 [窗口测试日志](../target/room-stream-hidden.log)。未用真实账号手动走完整的勋章墙加入流程；其余忽略用例未在本批运行。
- 发布边界：本批为源码变更，不制作 Release EXE 或安装包，不提交 Git、不建标签、不发布。

## 2026-12-24：人气红包封面获取优化（0.11.2 → 0.11.3）

- 范围与分类：红包图片请求从完全禁止重定向改为仅允许 HTTPS `hdslb.com` 官方域名内最多三次跳转，并对请求错误最多重试三次；仍限制响应大小、图片格式和来源域名，失败时继续使用内置红包封面。属于兼容的用户可见可靠性修复，按 PATCH 升版。
- 版本同步：Cargo.toml、Cargo.lock 本包版本、CHANGELOG 首个版本标题及 README 当前版本示例同步为 `0.11.3`。
- 验证：首次测试使用系统临时目录时因拒绝访问（`os error 5`）有 5 项失败；将 `TEMP`/`TMP` 指向工作区 `target/tmp` 后重跑，`cargo test --locked prize_image -- --test-threads=1` 退出 0，**10 passed、0 failed、1 ignored**，覆盖封面生成、自修复和图片缓存路径。`git diff --check` 通过。
- 发布边界：未进行真实 CDN 重定向网络验收、Windows Toast 视觉验收、Release 构建或安装包验证；未提交 Git、创建标签或发布。

## 2026-12-23：后台任务通知文案精简（0.11.0 → 0.11.1）

- 范围与分类：仅在 Windows Toast 展示层精简点赞/弹幕任务通知：标题统一为“点赞”或“弹幕”，点赞进度去掉“位主播”，状态行去掉重复动作标题及开头的主播人数，删除固定副标题“查看当前处理进度”；保留处理结果、当前主播以及弹幕已尝试/计划条数。兼容现有任务、配置和数据，按用户可见兼容修复归类 PATCH，由 `0.11.0` 升至 `0.11.1`。
- 版本同步：接手时重读版本文件并检查 Git 状态，确认版本文件无并发变更；Cargo.toml、Cargo.lock 本包版本、CHANGELOG 首个版本标题及 README 当前用法示例同步为 `0.11.1`，历史条目保留。锁文件手动仅修改本包版本一行，无依赖升级；随后 `cargo metadata --no-deps --format-version 1 --locked` 退出 0，确认本包版本为 `0.11.1`。元数据保存于 [toast-progress-0111-metadata.json](../target/toast-progress-0111-metadata.json)。
- 历史失败与本轮差异：交接记录中的前序 `cargo test --locked task_progress -- --test-threads=1` 曾被并发 `src/medal_panel.rs` 的私有字段 `drag` 访问和不存在的 `Div::on_click` 阻断，未执行测试。本轮仓库现状已不再复现该编译阻断；未修改或回退其他会话的 `src/medal_panel.rs`、`src/ui.rs`、`src/ui_room_detail_tests.rs`、`src/ui_view.rs`，不将其并发功能算作本次验收范围。
- 本轮测试：`cmd /d /c "call msvc-env.cmd && cargo test --locked task_progress -- --test-threads=1"` 退出 0，**4 passed、0 failed、2 ignored**，见 [任务进度日志](../target/toast-progress-0111-test.log)。为覆盖过滤名未命中的新增断言，再执行 `cmd /d /c "call msvc-env.cmd && cargo test --locked --bin bili-lottery-desktop -- like_progress_removes_action_and_duplicate_count_from_toast danmaku_progress_uses_attempted_lines_and_never_host_fallback task_progress_xml_has_bound_progress_and_zero_total_is_safe --test-threads=1"`，退出 0，**3 passed、0 failed、0 ignored**，见 [具名回归日志](../target/toast-progress-0111-regression.log)。后者的 XML 用例与前一轮重合，不将两轮数字相加当作不同测试总数。
- 差异与格式：`git diff --check` 退出 0；已复核 `src/toast.rs` 的文案转换、XML 及回归断言差异。`cargo fmt -- --check` 退出 1，见 [格式检查日志](../target/toast-progress-0111-fmt.log)，包含 `build.rs`、多处源码及 `src/toast.rs` 的格式差异；与交接中“仅 WebDAV/winner_list 文件”的描述不同，不能声称通知源码已通过格式检查。未全量重排文件，避免无关变更与覆盖并发编辑。
- 待验与发布边界：未运行完整测试套件、真实 Windows 短横幅视觉验收或手动原生 Toast 冒烟；过滤中忽略的隐藏窗口与原生 Toast 用例未执行。格式检查仍未通过，发布前需处理或评估格式差异，补完通知视觉验收及完整测试、Release 构建、清单和安装包验证。本次仅完成源码版本与修复交付，未构建新的 Release EXE/安装包，未提交 Git、创建标签或发布。

## 2026-12-23：电池红包通知默认封面（0.11.1 → 0.11.2）

- 范围与分类：为电池红包通知内置红包封面；接口图片优先，缺图、下载失败或图片无效时回退到内置 PNG。兼容现有配置、记录和通知行为，按用户可见兼容修复归类 PATCH。
- 版本同步：Cargo.toml、Cargo.lock 本包版本、CHANGELOG 首个版本标题及 README 当前版本示例同步为 `0.11.2`。
- 验证：构建测试尝试启动并完成编译诊断，但因目标磁盘空间不足，rustc 报 `IO failure on output stream: no space on device`，未完成测试执行；`git diff --check` 待补跑。未进行真实 Windows Toast 视觉验收或 Release 构建。
- 发布边界：仅源码与内置资源变更，未制作安装包、未提交 Git、未创建标签或发布；需清理磁盘后补跑相关测试及视觉验收。

## 2026-12-23：后台任务通知长度边界补强（保持当前 0.11.2）

- 范围与分类：Toast 展示层将任务状态限制为 48 个 Unicode 字符；长结果优先保留成功、跳过、异常和未入队计数，长主播名及其他状态在字符边界省略；控制字符归一为空格，短文案和弹幕条数语义保持。属于同批兼容性修复，不再次升版。仓库现状已由并发改动升至 `0.11.2`，本次不回退或覆盖该版本。
- 测试与证据：`git diff --check` 退出 0。定向 `cargo test --locked --bin bili-lottery-desktop -- like_progress_removes_action_and_duplicate_count_from_toast danmaku_progress_uses_attempted_lines_and_never_host_fallback task_status_is_bounded_and_preserves_short_unicode_and_result_summary task_status_normalizes_controls_and_empty_status_uses_phase --test-threads=1` 未执行测试，先因 D 盘无空间（`no space on device`）阻断；改用 C 盘目标目录又因权限错误 `os error 5` 阻断。未将源码检查替代测试通过。
- 发布边界：真实 Windows Toast 横幅视觉、完整测试、Release 构建、安装包和发布均未执行；本记录不承诺横幅全显。工作区其他会话文件保持原状，未提交、打标签或发布。

## 2026-12-23：勋章墙详情与列表交互完善（保持当前 0.11.2）

- 范围与分类：勋章墙和直播列表复用主播详情、历史开下播信息；将“加入直播列表”放入详情，room=0 时后台按主播身份补查并将有效房间号缓存供添加，迟到结果会校验账号、页面、当前主播与请求代次。勋章卡片/列表行可点击打开详情，复选框与列表拖框选需隔离点击事件；列表卡片保持白色面板并统一圆角、间距。兼容既有配置与操作，按用户可见修复归类 PATCH；当前工作区版本已有并发 0.11.2 版本变更，本批不再重复升版。
- 首轮失败历史：最终定向测试最初因 `src/medal_panel.rs` 在 `Stateful<Div>` 调用不存在的 `on_children_prepainted` 退出 101，已移至 Div builder；此前全量测试因链接器 PDB 空间不足报 `LNK1318 Unexpected PDB error`，清理了 15.11 GiB 本仓库生成 PDB 后重跑。首次全量最终执行为 805 通过、1 失败、27 忽略，唯一失败是与勋章墙无关的 Toast 长结果摘要测试；修复结果标签与数字间缺失空格后，Toast 专项通过。
- 尚未完成：真实账号 API 补查、桌面页面视觉及“加入直播列表”完整用户路径未手工验收；未构建 Release/安装包。
- 当时发布边界：该检查点尚未完成最终全量测试；后续补验结果见下文。人工 UI 验收、Release 构建与安装包验证仍未执行；仅源码交付，不提交、不打标签、不发布。

### 本次补验结果

- 隐藏 Windows 窗口实绘回归 `cargo test --locked hidden_medal_card_click_checkbox_and_drag_do_not_conflict -- --ignored --test-threads=1 --nocapture` 退出 0，1 项通过；浅色卡片和深色列表均实测整项点击打开 room=0 详情、复选框不冒泡，列表拖框选不误开详情。首轮窗口客户区为 0×0，测试增加 resize/等待后通过；最新证据：[交互日志](../target/medal-hidden-interaction-viewport.log)。
- 定向回归退出 0：主播详情快照 2/2、版本/内置日志 2/2、开下播历史 5/5、Toast 12/12（另 2 项忽略）；日志分别为 [详情](../target/medal-detail-regressions.log)、[版本](../target/medal-version-regressions.log)、[历史](../target/medal-stream-history-regressions.log)、[Toast](../target/toast-tests-final.log)。
- 最终 `cargo test --locked -- --test-threads=1` 退出 0，806 通过、0 失败、27 忽略；完整输出：[全量测试](../target/medal-ui-full-tests-final.log)。`git diff --check` 退出 0。首次全量的 Toast 失败和前述编译/链接失败仍作为过程证据保留，不用最终重跑覆盖。
- 版本评估：兼容性 UI 修复按 PATCH；当前工作区已经处于 `0.11.2` 且同批已升版，本项不重复递增。Cargo、Cargo.lock 本包版本、CHANGELOG 首标题和 README 示例均保持 `0.11.2`；本次未构建或发布新的分发产物。

## 2026-12-24：红包详情显示开始时间（0.11.3 → 0.12.0）

- 范围与分类：新记录保存接口提供的红包开始时间，详情在开奖时间上方以系统本地时间显示；缺少字段的旧记录显示「未记录」，天选详情不变。兼容现有记录，按新增用户可见功能升 MINOR。
- 版本同步：Cargo.toml、Cargo.lock 本包版本、CHANGELOG 首标题和 README 当前版本示例同步为 `0.12.0`，未升级依赖。`cargo metadata --locked --no-deps --format-version 1` 确认版本，`git diff --check` 通过。
- 验证：直接运行 `cargo test --locked lottery_` 因缺少 `cl.exe` 中止。改用 `build.cmd --test` 两次进入项目编译，均被工作区并行的房间置顶改动调用私有 `save_room_label`（E0624）阻断；新增回归未运行。待并行改动修复后重跑，并实测红包详情弹窗。
- 发布边界：未进行桌面视觉验收，未构建 Release EXE 或安装包，未提交、打标签或发布。

## 2026-12-25：直播列表与勋章墙协同（0.13.1 → 0.14.0）

- 新增双向定位、直播行勋章等级、监控筛选和精确搜索，修正短号重复添加、身份冲突与详情状态回退。兼容原配置，按 MINOR 同步 Cargo、锁文件本包、日志及 README；保留并行的 0.13.1 圆角修复，不代表对其他会话独立验收。
- `cargo update --offline -p bili-lottery-desktop` 仅更新本包，`cargo metadata --offline --locked --no-deps --format-version 1` 确认 0.14.0。`git diff --check` 通过。根目录 ` .\build.cmd --test` 初次 844 通过，补充状态时序用例后最终 845 通过、0 失败、27 忽略。
- 单独执行隐藏窗口测试：房间详情点击滚动关闭通过；勋章任务详情切换首次退出 0xc0000409，带 --nocapture 复现为 header-auto 实际 4 组而断言 3 组。将既有自动弹幕组纳入断言，详情切换及勋章点击、勾选与拖动测试分别复跑通过。
- 待验：真实登录下双向定位、后台刷新切换账号、短号加入和窄屏勋章按钮；其余忽略项目未单独执行。未构建 Release、校验清单、打包安装或发布。

## 2026-12-25：Actions 发布中间产物清理（0.18.0 → 0.18.0）

- 仅调整 CI 存储策略，不改变程序或发布附件，不升版。新中间产物保留一天，发布成功后由独立任务按构建输出 ID 删除，失败时警告并等待到期。
- 核对正式附件后清理 13 份远端中间产物，保留两份无对应发布的 0.6.3。Bash 模拟正常删除、非法 ID 拒绝与删除失败警告通过。运行 51790733075 使用旧工作流，不能验证新增任务；待推送后在 Actions 验证保留期和自动清理。本次未重新编译、打包或发布。

## 2026-12-25：开奖推送归档未参与活动（0.18.0 → 0.18.1）

- PATCH，并入同批 0.18.1，不重复升版。收到同场有效获奖名单后将 found、skipped 归档，不推断本人未中，不从旧日志回填历史记录。Cargo 元数据、锁文件、更新日志及 README 版本一致。
- `.\build.cmd --test`：852 通过、2 失败、27 忽略。开奖推送回归覆盖无开奖时间、7 人名单、重载后归入已结束及无效账号和错房间不归档。备份恢复和跨文件同步回滚两项因 Windows 原子替换数据库拒绝访问（错误 5）失败，发布前需在允许数据库替换的环境复测。
- 未验证实际直播推送和桌面刷新，未单独运行忽略项，未构建 Release、校验清单、打包、安装或发布。

## 2026-12-25：直播间详情样式与滚动条标识（0.18.0 → 0.18.1）

- PATCH：固定主播名和已知 UID、分栏标题及悬停高亮，保留现有操作和数据格式。并入同批 0.18.1，不重复升版；Cargo 元数据、锁文件、日志和 README 版本一致。
- 隐藏窗口测试 `hidden_room_detail_real_click_scroll_escape_and_close` 首次因重复无障碍节点退出 0xc0000409，按视口区分滚动条 ID 后复跑 1 通过。无障碍树不可用，未执行树及编辑器字段断言；待人工检查浅深主题悬停和长主播名。
- `git diff --check` 通过；两轮 `.\build.cmd --test` 均 852 通过、2 失败、27 忽略。数据库恢复、跨文件同步回滚均因 Windows 原子替换拒绝访问（错误 5）失败，发布前需在允许替换的环境复测。未构建 Release、校验清单、打包或发布。

## 2026-12-26：两阶段构建调度（0.18.1 → 0.18.1）

- 仅改 CI 与离线发布保护测试，不改变应用和安装包，不升版。准备工作流锁定并发，检查默认分支模板后临时公开，按返回的运行 ID 监控独立构建，超时请求取消，独立任务恢复并核实私有。构建校验来源和提交，保留一天制品策略和发布后清理。
- actionlint 1.7.12 检查三份定义、发布保护离线回归 9 项、Bash 模拟成功、取消、失败、无效运行 ID、超时、恢复重试与重试耗尽均通过。未运行应用构建或发布；旧流程的运行不能证明新流程生效。待部署默认分支入口和 main 变更后核验两次运行、实际计费和可见性恢复。准备任务等待期间也可能计费；强制取消、平台故障或权限失效时可能需要人工恢复私有。

## 2026-12-26：Windows 同机直接发布（0.18.1 → 0.18.1）

- 运行 51814720103 在上传 Artifact 时因存储配额失败，父运行恢复私有成功。现改在同一 Windows 任务直接发布三个附件，不再上传、下载和删除中间 Artifact；构建任务具有 contents: write。仅调整 CI 和指南，不改变应用行为，不升版。
- actionlint 1.7.12、9 项离线发布保护回归、本地样本暂存校验和修改安装包后拒绝测试通过。未在本地编译或发布；实际 Release 附件、恢复私有及计费待远端核实。

## 2026-12-26：日志中心网络请求页（0.18.1 → 0.19.0）

- MINOR：新增独立的网络请求查看、搜索和诊断设置入口。复用监控与勋章任务现有日志，列表仅追加白名单请求元信息，不改变采集、脱敏、保存选项或数据库结构。
- `./build.cmd --test` 通过 855 项，失败 0 项，默认忽略 27 项；另单独运行 `hidden_log_pages_render_at_minimum_window_size -- --ignored --test-threads=1` 通过，覆盖 960×640、18 号字体、浅深主题下的网络筛选、增量更新和切页恢复。全平台离线元数据解析缺少 accesskit_atspi_common 0.19.1；限定 Windows MSVC 后通过。Cargo 仅同步本包锁记录，版本与更新日志首项一致。
- 未使用真实账号联机验收，未执行其余忽略用例、Release 构建、清单与安装包验证，未发布。发布前需核对真实监控请求及分发产物。

## 2026-12-26：安装完成后可选启动（并入 0.19.0）

- 新增用户可见安装选项，属 MINOR；工作区同批已从 0.18.1 升至 0.19.0，不重复递增。不改变开机启动设置。
- `git diff --check`、Windows MSVC 离线锁定 Cargo 元数据检查通过，打包脚本 `-VersionOnly`、本包锁记录与日志首项均为 0.19.0。静态核对了启动路径、中文文案及 `postinstall nowait skipifsilent`。
- PATH、打包脚本候选位置及工作区未找到 ISCC。本次未运行 Rust 全套测试、Release 构建、清单或安装验证，未发布。待在有 Inno Setup 的环境重新打包，实测默认启动、取消不启动和静默不启动。

## 2026-12-26：弹幕后台通知补齐计划条数（并入 0.19.0）

- PATCH：复用发送流程的任务详情补齐整批计划；未查齐时显示已知部分，不拿主播数当条数。发送限速及请求顺序不变。工作区同批已升至 0.19.0，不重复递增。
- `git diff --check` 和离线锁定 Cargo 元数据检查通过；本包版本、锁文件及更新日志首项一致。`./build.cmd --test` 在编译测试程序时遭遇 `no space on device`，复查 D 盘剩余不足 1 MiB，测试未运行。待腾出空间后重跑全套测试并复核真实 Windows 通知；未构建分发包，未发布。

### 2026-12-26 补验：弹幕计划条数（保持 0.19.0）

- 空间恢复后，`cargo test --locked danmaku` 通过 37 项，失败 0 项，默认忽略 1 项图形测试，覆盖首次详情回填、连续发送、自动任务和通知文本。差异检查及锁定离线元数据通过。仅补验，不另升版。
- `./build.cmd --test` 通过 853 项，失败 2 项，忽略 27 项。数据库恢复和跨文件回滚在 Windows 原子替换时均报拒绝访问（错误 5），沙箱内单独串行复现；本轮沙箱外对照未执行。发布前需在正常权限环境复核两项恢复行为及真实 Windows 弹幕通知。未打包或发布。

## 2026-12-26：账号与数据分组导航（并入 0.19.0）

- MINOR：新增七个子页入口，复用设置导航，切换保留草稿，失效提醒定位登录。不改数据格式；同批已从 0.18.1 升至 0.19.0，不重复递增。Cargo 元数据、本包锁记录和更新日志首项一致。
- `./build.cmd --test` 在沙箱内通过 853 项，忽略 27 项，原子替换及跨文件回滚两项因 Windows 拒绝访问失败。独立 Cargo 调试链接遇到 LNK1318，改用本轮项目脚本生成的测试程序。沙箱外用项目内临时目录复测，恢复通过；回滚曾因磁盘满失败，系统临时目录也报拒绝访问，清除本轮失败链接的残缺符号文件后在项目临时目录复测通过。
- 单独运行隐藏窗口 WebDAV、备份同步和数据库恢复三个用例均通过，覆盖七个标签的点击、草稿保留及滚动。未做真实账号联机、其余忽略测试、发布构建或安装验证，未发布。磁盘空间不足，待腾出空间后对包含其他并发改动的最终工作区重跑全套测试。
