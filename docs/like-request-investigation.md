# 勋章点赞请求排查检查点（已实现并独立验证）

日期：2026-12-19。任务：`tree-d5dcc5a9594f8e92`。

## 当前状态

- 本会话前几轮受角色限制未能修改应用代码；2026-12-20 工作区中的可写执行会话已完成实现并通过其最终验证，版本升至 `0.7.1`。
- 主代理（lead）已独立读最终差异并重跑：`cargo check --locked --offline --bin bili-lottery-desktop` 成功；`buvid` 8、`api::medal_tests::` 11、`redaction::tests::` 3、`account::tests::` 1、`store::tests::` 13、`app_info::tests` 2 全部通过；元数据版本 `0.7.1`；日志见 `.build-temp/like-lead-verify/`。
- 实现要点：点赞 POST 增加 `Origin: https://t.bilibili.com`、`Accept`、`Accept-Language`；通过官方 SPI `/x/frontend/finger/spi` 获取 `buvid3`/`buvid4`，与账号会话一起 DPAPI 保存，换号迟到拒写，MAIN/LIVE 附加、TRACE 过滤，SPI 响应强制脱敏。
- 没有使用真实账号发送点赞，也没有复制抓包中的 Cookie、CSRF 或设备凭据到仓库。
- 边界：全部为本地回环测试；`-352` 是否在线上消除、平台是否接受仍未验证。下文“留给实现者的最小工作单”作为历史计划保留，其中未纳入本次实现的项（如 Brotli 响应解码）仍未完成。

## 已核对的实现

- `src/api.rs`：点赞为 POST `/xlive/app-ucenter/v1/like_info_v3/like/likeReportV3`；业务参数为 `click_time`、`room_id`、`anchor_id`、`uid`，由通用请求路径从当前 Cookie 追加 `csrf`，此端点不追加 `csrf_token`。
- 验证登录路径在 `src/login.rs:123-142` 将 `SESSION_FIELDS` 固定为 `SESSDATA`、`bili_jct`、`DedeUserID`，`src/login_web.rs:196` 调用 `CookieManager.GetCookies` 时查询的是 `https://api.bilibili.com/x/web-interface/nav`，并于 `:210-216` 只保留这三种字段；因此经内置网页登录保存的 Cookie 集合最多只有这三项。`Api::new` 会按传入字符串发送 Cookie，手动粘贴路径则保存用户输入的整个字符串；不能笼统推断所有账户来源都只有三项。
- `src/api.rs:449` 对所有 API 主机统一设置同一个 Cookie 字符串。若直接把更多 Cookie 拼入该字符串，会将它们发送到 `api.bilibili.com`、`api.live.bilibili.com`、trace 等所有请求主机，不能安全模拟浏览器按 Domain/Path 的选择行为。
- `like_medal` 保留 UID 检查和 `1..=300` 点击量限制；业务码非零按拒绝处理，`-352` 会启动共享保护性冷却。
- 当前读取 HTTP 响应的路径先累计最多 2 MiB 字节，再直接调用 `serde_json::from_slice`，此路径未显式处理 `Content-Encoding`。
- `Cargo.toml` 中 reqwest 关闭默认功能，仅开启 native-tls/json/form/query/multipart；已有 `brotli` 依赖目前用于弹幕协议。静态检查不足以确认最终特性合并后的 HTTP 解压行为，仍需运行验证。
- `src/medal.rs`：点赞前有心跳、间隔和房间身份检查；提交后不自动重发。不能为改变请求外观移除这些保护。

## 抓包对比与证据边界

用户抓包字段只读核对未把真实凭据或原始响应正文写入本记录。主代理已核对源码，并在本轮用只读 PowerShell 将压缩体按 Latin-1 单字节恢复、Brotli 解码，只输出 wire 字节数、JSON 业务码与顶层键名；这不是最终产品回归证据。

- 两条点赞记录的方法、路径和五个表单字段一致；一条 `click_time=304`，另一条为 `300`。样本值不构成提高程序 300 上限的依据。
- 一条具有 Origin、Sec-Fetch、Accept-Language 和压缩协商等浏览器上下文头，响应为 `Content-Encoding: br`。审查子代理报告：导出正文按 Latin-1 单字节恢复并 Brotli 解压后为 JSON，业务码为 `0`。
- 另一条缺少上述部分上下文头，响应为未压缩 JSON，业务码为 `-352`。它不是 JSON 解压错误，不能靠添加解压逻辑消除这条已经明确返回的业务拒绝。
- 用户补充的 DevTools 截图显示，一次请求 Cookie 面板计数为 27，另一次为 3；请求头计数分别为 42 与 11。截图可见的 27 个 Cookie 名称为：`theme-tip-show`、`buvid3`、`b_nut`、`_uuid`、`hit-dyn-v2`、`buvid4`、`fingerprint`、`buvid_fp_plain`、`home_feed_column`、`DedeUserID`、`DedeUserID相关校验Cookie`、`LIVE_BUVID`、`rpdid`、`CURRENT_QUALITY`、`buvid_fp`、`user_site`、`browser_resolution`、`bp_t_offset_<uid>`（对 UID 后缀做了脱敏）、`default_sites`、`bili_ticket`、`bili_ticket_expires`、`SESSDATA`、`bili_jct`、`sec_ck`、`CURRENT_FNVAL`、`PVID`、`b_lsid`；未抄录任何 Cookie 值。除当前保存的三个会话字段外，名称中也包含可能具有身份/请求上下文用途的 Cookie（如 `DedeUserID相关校验Cookie`、`bili_ticket`、`sec_ck`）和偏好、设备/浏览上下文字段。仅凭名字不能判定某项对点赞必要，也不能证明 Cookie 数量导致 `-352`。
- 两条抓包同时存在点击量、会话凭据与请求头差异，不能隔离证明某一个请求头是 `-352` 的原因；也不能据此认定或排除账号风控。
- 不能只手工添加 `Accept-Encoding` 而不确保对应解码能力和解压大小限制；不能盲目复制抓包会话值、固定样本 UID/房间或伪造签名。也不宜在没有 Cookie 名称、域、路径与用途依据时，不加筛选地持久化登录 WebView 的全部 Cookie。

## 留给实现者的最小工作单

1. `login_web.rs` 当前只取 nav URL 的 Cookie。为点赞对照时，应按**精确点赞 URL**（`https://api.live.bilibili.com/xlive/app-ucenter/v1/like_info_v3/like/likeReportV3`）在 WebView2 CookieManager 查询 Cookie，并与截图可见的名称/数量对照；仅记录名称、Domain、Path 和安全标志，不记录值。需要保持每个 API host 的 cookie scope（或使用正确配置的 cookie jar），不能直接将 API-live cookies 全部拼入当前全局字符串并发送到 MAIN、LIVE、TRACE 所有 host。对读取集合设数量/值长上限、拒绝重复/非法名称；必要会话字段须完整且 UID 一致。手动粘贴原有格式应保持兼容；用旧单字符串会话读取时保持原行为。继续使用 DPAPI，Cookie 值不进入日志。
2. 用本地回环 HTTP 桩复现最终 Api 路径收到 `Content-Encoding: br` 时的实际行为；固定使用合成 JSON 和假会话，不依赖或复制真实抓包凭据。
3. 若复现压缩响应不能解析，设计受限的响应解码修复；同时限制网络输入和解压输出，保留取消/超时语义、错误脱敏及未知结果不自动重提的边界。需评估同步解压的运行时占用，不能只有无界 `read_to_end`。
4. 对目标请求的安全字段与上下文逐项校准；任何 Origin/Fetch/语言头变更都需要明确理由和非目标隔离测试，不声称已证明可消除 `-352`。
5. 离线回归至少覆盖：未压缩成功、Brotli 成功、压缩正文损坏、解压超限、未知或组合编码的明确行为、明文 `-352` 拒绝与冷却、Cookie 名称/值传递与敏感值不入日志、非目标端点不被意外修改、表单与点击上限不变、写入不自动重发。
6. 唯一 Cargo 执行者按项目 `msvc-env.cmd` 初始化 MSVC，在工作区隔离 TEMP/TMP，运行最终 `cargo check --locked`、实际非零数量的 `api::medal_tests` 与点赞 Worker 相关测试；保存命令、退出码和输出。此前子代理尝试测试时报告缺少 `cl.exe`，未运行测试，不是回归通过。
7. 完成后交回独立审查。线上接受率、真实任务奖励和 UI/发布产物分别保留边界，不把回环模拟等同于真实平台接受。

## 版本与交付

本次仅完成排查记录，不升版。后续若完成兼容的用户可见修复，当前候选为 PATCH `0.7.1`；必须在最终验证后重读实时版本并由一个集成者决定。依照 `VERSIONING.md` 同步 Cargo、锁文件本包版本、更新日志及当前用法示例，重跑版本后验，再追加真实评估。未构建、打包、提交或发布。

## 第 3 轮基线检查（修改前）

- 安全重放抓包响应：第一条 `Content-Encoding: br`，42 wire bytes，解压 JSON 顶层键为 `code,message,ttl,data`，`code=0`；另一条 identity，39 bytes，键为 `code,message,ttl`，`code=-352`。脚本只输出以上元数据，没有输出响应正文或任何 Cookie 值。
- 在尚未修改应用代码的 `0.7.0` 上，使用 `BILI_VS_DIR=D:\Microsoft Visual Studio\18\Community`、项目隔离 TEMP/TMP 与离线依赖运行 `cargo test --locked --offline --bin bili-lottery-desktop api::medal_tests:: -- --nocapture --test-threads=1`：退出码 0，11 passed、0 failed、728 filtered。编译有一条既有 `src/ui_render_tests.rs:1010` 未使用变量警告；此工具输出未另存为持久日志。它是修改前基线，不是本次修复验证。
- 首次环境初始化误用相对 `msvc-env.cmd` 路径而失败；随后以绝对路径调用脚本后上述基线通过。该首次命令失败不是代码失败，也不算测试通过。
