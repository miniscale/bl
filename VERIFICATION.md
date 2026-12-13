# 验证记录（2026-12-13）

> 历史验收记录。旧程序、构建快照和临时日志已清理。当前版本请参阅[构建说明](README.md#构建)。

## 04:08 界面设置、动态房间与勋章合并交付

- 两个只读子代理分别审阅动态房间代次隔离、设置与窗口状态；与滚动及勋章会话分配文件范围后统一冻结。最终 28 个源码/构建输入（含 23 个 Rust 文件）复制至 `target/ui-final-source-20261213`，仅该副本的 Cargo.toml 增加独立二进制名；源码及副本的逐项 SHA-256 记录在 `.build-temp/ui-final-source-receipt.json`，构建后再次核对未变化。
- `cmd.exe /d /c .build-temp\verify-ui-final.cmd` 退出码 0：108 passed、0 failed、0 ignored，执行 1.22 秒；独立 debug 构建成功。覆盖监控中增删、删除后同号重加、排队写入失效、已发送请求响应保留、暂停及双运行时连接池隔离、勋章选择/日证据保留、旧配置兼容与高 DPI 可用窗口适配。完整日志 `.build-temp/ui-final-tests-preview-20261213.log`。
- `cmd.exe /d /c ".build-temp\verify-ui-final.cmd release"` 退出码 0，Release 构建耗时 3 分 48 秒；日志 `.build-temp/ui-final-release-20261213.log`。仅两个未使用方法警告：`Api::buvid`、`MedalPanel::set_account_api`。
- 最终程序 `target/ui-final/release/bili-lottery-desktop.exe`，20,705,280 字节，SHA-256 `3A13C9D4DFF0CED0484D7B07FE422F5DA92A3A2EA3809BB29C96AB6DF67A21CE`；`target/medals/release` 为同哈希副本。`mt.exe` 写入 resource #1 后直接提取核验 `BiliLotteryRust.Desktop`、`requireAdministrator`、`PerMonitorV2`。发布回执 `.build-temp/ui-final-release-receipt.json`；源码回执 SHA-256 `B78FCEB7B70B2D3AAC039D0131442497B897D1D74746DFF04AFD0914A326C9EC`。
- 发布脚本第一轮因 PowerShell XML 属性同时匹配兼容性与窗口设置下的 `application` 节点而误报 `DPI awareness missing`；已改用精确 XPath，原嵌入清单中的 PerMonitorV2 值正确，重新验证通过；没有修改应用源码或重建。
- 最终冻结源码 debug `--preview`（PID 9708、HWND 4198938）通过真实界面设置应用 960×640、18 号字、深色及青色主题；工作台导航、主播/标题分列、房间和运行动态列表可用。[最小窗口工作台截图](docs/ui-refresh/dashboard-final-minimum-font18.png)。预览仅修改内存，不读取账号及真实配置。
- 滚动协作会话实机确认房间列表下拖到末行、上拖回首行、滚轮后再拖动均正常，日志及设置页拖动通过。本主会话在同一最终预览验证勋章整体区域：滚轮回顶部、滑块下拖至“周末杂谈”及底部清理操作，再上拖回顶部，方向均正确；[顶部](docs/ui-refresh/medals-final-minimum-top.png)与[底部](docs/ui-refresh/medals-final-minimum-bottom.png)截图已保存。额外一次滚轮后拖动复测因 Windows 前台锁拒绝输入而未执行，没有绕过该限制。
- 勋章最终预览初始 6 项、选择 2 项；“直播中”=2、“已选择”=2；切回全部后搜索“猫咪”=1，选择当前列表使总选择数变为 3，点击保存后显示“已保存该账号的主播选择”。[搜索及保存截图](docs/ui-refresh/medals-final-search-saved.png)。刷新、进度查询、点赞和弹幕提交按钮均在预览禁用，没有发送真实请求。
- 点击最终预览的“退出程序”后 PID 9708 正常消失；用户原有 PID 2672、8528 仍运行。结束验收后冻结快照 28 个输入及最终 EXE 再次核对；交付哈希文件 `target/ui-final/release/SHA256SUMS.txt`。
- 依赖表包含 Windows 图形/ICU 系统库及 `VCRUNTIME140.dll`，跨机器运行尚未验证。真实账号的监控、参与、点赞和弹幕请求，以及带真实任务的托盘/退出，未做线上端到端验证。

## 02:56 接续网络复核与独立交付

- 三个子代理并行复核调度、API与交付；修正同房短号/正式号活动提示重复轮询、慢批次与单房间回退饥饿、队列背压延后相对截止时间、GET正文挂起时暂停等待四类遗漏。已发送POST继续完整等待响应并保留发送标记。
- 完整测试两次通过：82 passed、0 failed、0 ignored，新增6项边界回归；详情见 [性能修订说明](PERFORMANCE.md)。测试及发布输出保存在 `.build-temp/network-continue-tests-20261213.log` 和 `.build-temp/network-continue-release-20261213.log`。
- Release于02:53链接成功；Cargo随后覆盖 `target/gpui/release/bili-lottery-desktop.exe` 时因运行实例占用出现 `failed to remove file ... 拒绝访问。 (os error 5)`，该命令退出1。保留旧实例，从本轮链接程序复制到独立交付路径，再执行原 `mt.exe` 清单处理及直接提取核验。22个源码/构建输入SHA-256前后一致，回执 `.build-temp/network-continue-release-receipt.json` 已保存。
- 最新文件为 `target/network-performance/release/bili-lottery-desktop.exe`，同内容副本 `target/gpui/release/bili-lottery-desktop-network-optimized.exe`，均20,377,088字节、SHA-256 `61311A92324E091E55A2A8E08C40579E24AD25A69AF8C9DA7F089724A63B3940`。`requireAdministrator` / `PerMonitorV2` 嵌入清单验证通过；GPUI标准主程序路径仍是下方02:25旧产物。
- 本轮不涉及UI改动，真实账号WSS鉴权、参与/关注/中奖、系统托盘与通知、长期CPU/内存和跨机器运行仍未端到端实测。启用最新版本需退出旧程序后打开上方独立交付文件。

## 02:35 GPUI迁移与合并验证

- 当前界面为GPUI Kit 0.13.0，详见 [GPUI迁移与窗口验收](GPUI-MIGRATION.md)。下方Win32/Slint章节为历史记录。
- 本会话独立重跑冻结源码：`cmd.exe /d /c .build-temp\verify-network.cmd` 退出码0，76 passed、0 failed、0 ignored。Release复用下面02:25的同一合并构建，哈希与发布清单已独立复核。
- 实际运行独立 `--preview`，验证导航、倒计时到期归档、房间增删及JSON同步、数值越界拒绝与合法设置应用、草稿冲突提示、浅深色切换、最大化/还原及正常退出。示例数据不读取真实账号或配置、不发起网络请求。

## 02:10 47房间连接与轮询调度优化

- 网络调度改动和测量细节见 [性能修订说明](PERFORMANCE.md)。`cmd.exe /d /c .build-temp\verify-network.cmd`：76 passed、0 failed，包含 localhost 模拟47间批量返回、短号匹配、卡住一个房间时其他轮询及时完成、1秒内暂停及提高连接上限后2秒内发起连接信息查询。
- 使用原配置47间房测量公开状态接口：393ms、47/47返回，2间直播、45间未开播/轮播，无缺失。只读取公开状态；没有进行账号弹幕接收、真实参与和开奖端到端实测。
- 最终于02:25完成 `cmd.exe /d /c verify-gpui.cmd`，退出码0：76 passed、0 failed，Release构建成功（3m09s），仅既有 `Api::buvid` 未使用警告。已复制到独立交付路径 `target/network-performance/release/bili-lottery-desktop.exe`；两个EXE的SHA-256均为 `92FEE82BCDAD9F501DCBD13229E33AD671B4FA8649F6BB3691E8FDB4E440910D`，大小20,382,208字节。已有管理员实例未被操作或替换；新版需手动退出旧实例后运行。
- 直接从独立交付EXE提取并验证嵌入清单成功，`requireAdministrator` / `PerMonitorV2` 均保留。网络并发模拟曾因Windows接受的socket继承非阻塞模式发生读空、过早关闭；模拟服务器已明确切换阻塞模式，修复后定向场景连续20轮通过（每轮约0.31–0.33秒），全套76项再次通过。测试专用端点关闭系统代理并保留原始错误诊断，正式请求配置不受影响。
- 本次修改集中于 `src/engine.rs`、`src/api.rs`、`src/settings.rs` 及监控说明，保留另一会话的GPUI改动；界面验收由该会话记录。

## 01:26 界面精简与布局修订

- 两个子代理分别修改设置展示接线、只读审查布局，主会话整合。当前界面文件为 `ui/main.slint`，设置接线为 `src/ui.rs`；未修改网络或参与策略。
- 主导航由六项收敛为四项；三种记录在同页标签中切换。去除记录卡重复页标题、工作台重复记录跳转；固定导航/操作控件高度，内容列表承担伸展空间。设置类别改为左侧列表，设置项显示中文状态；布尔值以开启/关闭选择，保存后刷新列表；帮助文本使用已有元数据。高级 JSON 替换普通编辑内容，避免在小窗口中同时堆叠。
- 最终运行 `verify-ui.cmd`，退出码0：65 passed、0 failed、0 ignored，Release 成功。TEMP/TMP 指向项目 `.build-temp/tmp`；此前系统临时目录测试拒绝访问，以及 Git Bash 的路径转换问题已通过原生 cmd 路径解决，未修改系统权限。
- 当前发行文件：`target/verified/release/bili-lottery-desktop.exe`。Debug 同样构建成功；编译仅有既有未使用代码警告：`Api::buvid`、`SettingDef.default`、`settings::group_indices`。`git diff --check` 通过。
- 实际截图观察到新版记录页：四项侧栏、单页标题、已结束标签、36条记录及计数和直播间按钮均渲染。该截图来自桌面已有实例，不是本次调试启动实例，也不能证明本会话执行了监控操作。
- 发行版沿用原有 requireAdministrator，后台启动返回“请求的操作需要提升”，未绕过。随后 Debug 启动失败并输出“无法启动：托盘图标注册失败，请检查 Explorer 是否正在运行”；没有修改托盘模块。故尚未完成设置选择/保存、JSON切换、960×680窗口和键盘操作的实际验收；这些布局已通过源码审查及Slint编译。未为验收提交真实参与或关注请求。

## 00:33 抽奖状态面板与独立 Release 构建

- `cmd.exe /c "set CARGO_TARGET_DIR=target\lottery-panels-build&& verify-notifications.cmd"` 退出码0：65 passed、0 failed、0 ignored；Release成功，EXE 为 `target/lottery-panels-build/release/bili-lottery-desktop.exe`。原 `target/release` 构建遇到旧运行实例文件锁（Windows os error 5），因此改用独立 target，未操作该实例。
- 新增“正在参与”“已结束”“全部记录”页面及工作台入口和计数。显示列表受“参与记录显示条数”设置约束，计数为全量。全部记录含发现/参与/跳过及所有账号，记录保留 UID、原始状态和原始说明；可打开记录所属直播间。
- 历史启动时恢复，运行期间从引擎共享快照更新。开奖时间前显示倒计时；到开奖时间后进入已结束并提示等待补查；缺失时间不伪造状态；只有明确证据才显示中奖。
- 新增纯逻辑测试覆盖状态分类、开奖时间临界点、未知/缺失时间、账号/房间隔离去重、稳定排序及限制显示、房间前缀防伪；Ledger 测试覆盖恢复、重复写入、持久化失败不发布及快照状态保留。
- 构建有既有未使用代码警告：Api::buvid、SettingDef.default/help、settings::group_indices；无构建错误。未进行真实账号网络参与流程与旧运行实例的 UI 交互。
- 启动独立 Release 产物 `target/lottery-panels-build/release/bili-lottery-desktop.exe`，观察到主工作台显示“正在参与 / 已结束 / 全部记录”三个入口和对应计数，房间列表、运行状态及动态区域均正常渲染；截图中多数控件已收敛为固定行高。当前截图 SHA-256 `c00b2ddc0d664b4c128a294d7af41eed806ab305c420daee65d6ee5572ad9f8c`。试图点击“已结束”进行下一页验收时仍返回 `ELEVATED_TARGET_DENIED: the target window has a higher Windows integrity level than the input worker. No input was sent.`，未绕过权限；抽奖详情页、分类设置交互及 JSON 编辑器折叠状态因此未能实测。未启动账号监控或真实参与。

## 23:52 Slint迁移当前复验

- 当前源码通过 `cmd.exe /c verify-notifications.cmd`：52 passed、0 failed、0 ignored，Release成功；EXE 为 `target/release/bili-lottery-desktop.exe`。脚本把 TEMP/TMP 指向工程 `target/notification-test-temp`，避免本机系统 TEMP ACL 导致存储测试失败。
- 当前 Slint 界面实现房间、加密 Cookie 保存、运行启停、配置导入导出、参与记录查看、设置分类/单项编辑与严格保存校验；通知设置共6项，保存后应用于正在运行的 Runner。
- Windows 托盘模块通过独立编译检查并已由 Slint 主循环调用：隐藏前注册托盘；定时消费通知队列；提供恢复/暂停/退出事件；测试按钮发送原生 Windows 通知。通知入队、总开关/类别开关、声音及仅后台选项均由现有后端处理。
- Release程序启动后可观察到主窗口和独立托盘消息窗口。由于自动化输入对该窗口返回 `ELEVATED_TARGET_DENIED`，未点击界面控件；截图被其他窗口遮挡且内容为黑屏。因此本轮不能声称完成可视布局验收，也未手动确认测试通知、声音、托盘菜单或通知点击恢复。
- 构建仍报告 Slint Rectangle 上 padding 不生效的布局警告，以及少量未使用代码警告；不影响编译。尚需在可交互的普通权限窗口核对分类切换/字段保存，并实测通知显示与恢复行为。

## 23:09 并发界面迁移影响（当前工作区状态）

- 另一主会话 session-53427b3c-c9c3-4659-b266-41ec57a7330d 正在同目录将 Win32 UI 改为 Slint；它在下面57项通过的构建后替换了 src/ui.rs，并增加了 Slint 依赖及构建步骤。
- 最后一次 `cmd.exe /c verify-notifications.cmd` 退出码1：Slint 编译报 `ui/main.slint:87: Unknown property password in LineEdit`。不得将下面的历史通过结果视作当前工作区已通过。
- 复核时 Slint 界面 `on_test_notice` 仍为暂不可用占位、`on_hide_to_tray` 未实现、分类仅显示标题与默认值，尚未消费通知队列。本会话已向迁移会话发送合并要求并停止编辑 UI/Cargo/build 文件以避免覆盖；通知后端和六项配置仍保留。
- 需迁移会话完成真实通知及分类编辑整合、重新测试和构建后再交付。下述 EXE 是迁移前的已构建版本，并非当前源码的最终产物。

## 23:01 系统通知与分类设置修订（迁移前通过版本）

- 新增 Windows 托盘通知接口：中奖记录保存成功后入队，新活动首次发现时入队，后台非手动异常停止时入队。通知与日志过滤独立，UI线程每秒处理队列，即使隐藏窗口也处理；点击通知恢复主窗口。
- 新增6项通知设置，共31项，具有默认值、严格类型校验和配置导入导出支持。分类下拉按自动参与、筛选、资格过滤、监控频率、开奖补查、系统通知、日志、界面显示；切换分类不重建输入控件，保存遍历所有分类。
- 队列上限32条、事件提醒提交间隔10秒、超过5分钟丢弃，中奖与异常优先。测试通知使用已保存的总开关和声音设置，不受仅后台选项限制。
- `cmd.exe /c verify-notifications.cmd` 退出码0：57 passed、0 failed、1 ignored，Release成功。首次构建因系统TEMP目录写入拒绝导致存储测试失败；本次验证进程改用项目target下临时目录后通过，未更改系统目录权限。唯一警告为原有Api::buvid未使用。
- 本轮EXE：`target/release/bili-lottery-desktop.exe`；此前`target/verified/release`未更新。本轮未启动或替换用户运行实例。
- 自动覆盖通知开关与日志独立、发送前再校验、队列优先与上限、过期提醒、UTF-16安全截断、分类覆盖、通知设置默认和严格导入往返。未实测新版原生分类交互、Windows实际通知显示/声音、点击通知恢复、真实中奖端到端流程。

## 22:24 最大化、响应布局与25项设置验收（历史版本）

- 继续复用项目原生卡片、按钮与自绘列表；窗口启用最大化和可调整边框，WM_SIZE按共享ui_layout几何更新控件及卡片，房间/日志高度和宽度随客户区伸缩，底部操作锚定。启动外框按当前显示器工作区限制，最小虚拟客户区1008×640逻辑像素，工作区不足时显示窗口滚动条；本轮替代下面历史固定画布限制。
- 设置帮助改为只读多行EDIT，可自动换行、复制和滚动；全部25项说明补充作用、开关或数值含义、例子及优先关系。明确已关注账号无需开启自动关注；关闭勋章/大航海/等级过滤不代表已核验本人资格。
- 新增request_gap_ms（默认1500、范围1500–10000毫秒），全局HTTP读写请求共享，等待中调大间隔生效、调小保留既有gate；history_display_limit（默认300、范围20–1000）只限历史列表显示；close_to_tray（默认true）控制标题栏关闭是隐藏还是安全退出。均包含配置默认、保存读取、严格导入和范围检查。
- 首次构建job bash-97c18af796844027因ShowScrollBar未导入exit1；核对windows-sys 0.61.2文档后从UI::Controls补导入。最终统一verify-display.cmd job bash-562b29034aca467a exit0：52 passed、0 failed、1 ignored，Release成功；仍仅Api::buvid未使用警告。
- 最终EXE：target/verified/release/bili-lottery-desktop.exe。verify-release-manifest.cmd exit0，直接提取requireAdministrator、PerMonitorV2清单至.build-temp/bili-lottery-manifest-4357-310.xml。
- 只读示例预览job bash-4d611101a463489c、PID4020、HWND4915956：无账号读取、配置保存或网络。实际点击最大化，外框由1788×1380变为2544×1620（含系统边框），列表/卡片/底部操作随客户区展开；之后实际点击还原并截图确认恢复。临时截图未归档。
- 实际选择HTTP间隔检查默认1500/范围1500–10000；实际将历史显示改为20并打开参与记录，UIA完整列表确认DEMO-1至DEMO-20共20条，标题为“最近20条”。预览允许合法编辑仅更新内存用于验收，正式版本仍需保存；保存、账号、监控操作在预览保持禁用。
- 实际取消“关闭窗口时隐藏到托盘”，再点击标题栏关闭按钮，预览进程正常结束；该交互测试exit0、1 passed、52 filtered out、417.80秒。没有操作或退出用户真实实例。
- 尚未实测：低分辨率/跨显示器DPI变化下的窗口滚动、拖动缩放连续闪烁、托盘隐藏分支及带真实后台任务的关闭等待；共享几何已有640/752/900/1080高度测试。本次未进行真实账号参与/关注、长期稳定性和多房间占用测量。

以下为本次修订之前的历史记录：

## 21:47 UI与显示设置增量验收

- 新增日志自动跟随（默认开启）及界面刷新周期（默认1秒，范围1–10秒），共22项元数据设置；配置默认、严格导入、非默认值往返及元数据覆盖均有测试。界面刷新仅节流显示，暂停、退出和Runner完成处理仍每秒执行。
- 设置列表副标题显示当前输入值；文本和数值编辑、复选框点击更新缓存及未保存提示。输入框内距、帮助区域和主按钮按下对比度已调整；窗口按1008×752逻辑客户区计算DPI外框。
- 首次增量构建因新增常量导入位置错误失败（job bash-9935a328dc7243a0，exit1），已修正。最终统一入口仍为verify-display.cmd：job bash-bc724d1e8f1f4a6f，exit0；46 passed、0 failed、1 ignored，Release成功。唯一警告仍为Api::buvid未使用。
- 最终EXE：target/verified/release/bili-lottery-desktop.exe。verify-release-manifest.cmd直接提取清单exit0，requireAdministrator与PerMonitorV2验证通过；提取文件.build-temp/bili-lottery-manifest-30221-19171.xml。
- 显式启动只读预览PID19952（job bash-90336f72a41b4837），47个示例房间，无账号读取、配置保存或网络。截图检查22项列表当前值及新增设置帮助/默认范围；实际点击界面刷新周期，输入5后出现未保存提示；日志自动跟随由开启切为关闭，截图确认列表显示“关闭”、刷新周期显示5，保存按钮保持禁用。随后点击退出程序正常结束。
- UIA SelectionItem只改变列表选择，未触发原生LBN_SELCHANGE；使用实际鼠标点击后详情正确更新。未修改此既有行为。
- 日志跟随关闭后的滚动位置与保留上限裁剪有纯逻辑回归测试；未进行真实持续日志压力验收。刷新周期仍未进行带持续变化后台的计时测量。
- 固定画布保留，未实现滚动外壳；低分辨率、高缩放工作区仍可能容纳不下。主按钮按下对比度由源码修正，未捕获按住截图。未更改或退出用户真实运行实例。

以下为本次增量之前的历史验证记录：

## 最终构建

- 入口：`cmd.exe /c verify-display.cmd`。最终说明补充后任务 `bash-9dd267da3d2443aa` 退出码 0，Release 构建成功。此次仅细化七项设置说明，无后台逻辑变更。
- 自动测试：44 passed、0 failed、1 ignored。忽略项为显式启动的交互式只读布局预览，不影响普通测试退出。
- 输出：`target/verified/release/bili-lottery-desktop.exe`。这是最终新版；普通 `target/release` 中可能仍为此前版本。
- 仍有一条非阻断编译警告：`Api::buvid` 未使用。
- `verify-display.cmd` 将 TEMP/TMP 放到工程 `.build-temp`，解决本机此前链接临时文件 LNK1104。`build.cmd` 已正确显示 CARGO_TARGET_DIR 对应的输出路径。

## 覆盖范围

- 配置默认值与范围、20项设置元数据的 get/set、导入类型/范围校验及本版配置往返。
- 运行中设置发布、关键词/资格过滤、连接状态代际、防重和发送前取消。
- 参与请求只有开始发送后的失败才保持 uncertain；发送前已取消可重新判断。
- 日志开关、跳过日志去重、错误可见性、HTTP补查开关/周期热更新、WS中奖证据与到期归档保持。
- 本地日期时间日志及有界保留、房间/日志显示字段解析。

## 实机界面

- 使用测试程序显式启动 `ui::native_preview::read_only_layout`，PID 16044。该窗口使用标明的示例数据，不读取账号/配置、不连接网络、不保存设置。
- 实际截图检查：47条示例房间中的可见行分列对齐、直播状态标识、独立日期/时间及日志类型；设置页左侧列表、右侧控件、用途、范围和默认值显示正常。
- 实际鼠标选择“直播房间检查周期”，右侧更新为数值输入、10–600范围及默认60，验证原生选择通知接线。
- 点击预览窗口“退出程序”，随后确认PID16044已无窗口。
- 房间只替换变化行，日志保留已存在前缀/后缀并追加；内容不变不更新，保留滚动位置，单行使用缓冲绘制。持续真实监控下的闪烁程度尚未最终验收。
- 旧程序PID22304实际仍在运行47个房间。Windows工具返回 `ELEVATED_TARGET_DENIED`，拒绝自动化点击其退出按钮；未绕过该完整性限制，未替换其运行实例。用户需手动退出旧程序后打开新版。

## 正式EXE资源

- `cmd.exe /c verify-release-manifest.cmd` 退出码0；直接从最终EXE提取并验证嵌入清单成功。
- 已确认 `requireAdministrator`、`uiAccess=false`、`PerMonitorV2`。构建脚本Debug/普通测试使用asInvoker清单，Release保留管理员要求（`cargo test --release`同样会要求提权）。
- B站图标已编入EXE资源；同一构建的原生预览窗口实际显示B站图标。

## 尚未实测

- 新版真实账号参与、关注和中奖接口、长期运行稳定性及多房间内存占用。
- 未实现原脚本所有功能：付费礼物/预算、自动取关、完整资格核验、完整历史开奖恢复、系统中奖通知等仍以README范围为准。
