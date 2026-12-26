# Windows 安装版与便携版

[返回首页](../../README.md) · [文档索引](../README.md)

## 使用

- 安装版：运行 `bili-lottery-desktop-<版本>-windows-x64-setup.exe`，安装需要管理员权限（UAC 提升）。向导可选择安装目录、开始菜单文件夹及是否创建桌面快捷方式。默认安装到 `%LOCALAPPDATA%\Programs\BiliLotteryRust`。在 Windows“设置 → 应用”或开始菜单卸载，卸载同样需要管理员权限。
- 便携版：完整解压 `bili-lottery-desktop-<版本>-windows-x64-portable.zip`，再运行其中的 EXE。

两种版本均使用 `%LOCALAPPDATA%\BiliLotteryRust` 保存账号、配置、数据库和日志，卸载保留数据。便携版属于免安装分发，数据不随程序目录移动。DPAPI 凭据绑定 Windows 用户，换电脑或用户通常需重新登录。

更新前从托盘完全退出旧版，再安装或替换程序。同一安装身份会沿用之前选择的目录。若改用另一目录，请重新保存软件的开机启动设置。卸载只清理指向该安装路径的开机启动项和运行时通知快捷方式。

## 构建

除首页的 Rust/MSVC 构建环境外，同时生成两种包需要安装 [Inno Setup 6.5 或更高版本](https://jrsoftware.org/isdl.php)。脚本支持 PATH、标准安装目录，或环境变量 `BILI_ISCC_EXE` 指定 `ISCC.exe` 的完整路径。简体中文语言文件随仓库提供，来源及维护者信息保留在文件头。

```cmd
package.cmd
```

默认先调用 `build.cmd` 完成测试、Release 编译和管理员/DPI 清单校验，再生成两种版本和 SHA-256 校验文件到 `dist`。版本号取自 `Cargo.toml` 的 `[package].version`，安装身份固定，更新不会产生第二个卸载入口。

即使使用 `-SkipBuild`，也会检查 EXE 的产品版本是否与 Cargo 一致，并检查二进制是否包含当前日志库迁移 SQL。缺少迁移标记会拒绝打包，防止同版本号的旧程序覆盖支持新版日志库的程序。这个保守检查不能替代实际迁移、启动与完整构建验证。

```cmd
rem 仅将已有 dist EXE 打包（不会检查它是否来自最新源码）
package.cmd -SkipBuild
rem 只生成免安装 ZIP，不需要 Inno Setup
package.cmd -PortableOnly
rem 显式指定安装包编译器
package.cmd -IsccPath "C:\Program Files (x86)\Inno Setup 6\ISCC.exe"
```

打包只包含发布 EXE 和使用说明，不包含缓存、日志或本机用户数据。安装编译失败不会发布新 ZIP。产物目前未做代码签名，Windows 可能显示未知发布者提示。

## GitHub Actions 自动发布

首次部署时，先把 [调度入口模板](../../packaging/master-release.yml) 原样放入默认分支 `master` 的 `.github/workflows/release.yml`（保留空白 README），再提交并推送 `main` 的工作流文件。确认该仓库的 `GH_VISIBILITY_TOKEN` 仍有效，并具有仅限此仓库的 `Administration: read/write` 权限。

推送到 `main` 后，[准备工作流](../../.github/workflows/prepare.yml) 检查调度入口和提交，再将仓库设为公开，使用内置 `GITHUB_TOKEN` 的 `actions: write` 权限调度一条新的 [构建发布运行](../../.github/workflows/release.yml)。构建校验触发来源和完整提交 SHA，不支持直接手动调度或重跑第二阶段。准备工作流持有并发锁、监控对应运行 ID，在结束、失败或监控超时后尝试恢复并确认私有；快速连续推送时以最新排队提交为准。

若 `Worker:` 链接后出现 HTTP 404，新运行可能尚未可查。准备工作流只重试读取同一运行 ID，间隔 2、4、8、16 秒；查询成功后重置计数。连续 5 次读取失败或监控超时会请求取消该运行并进入恢复私有步骤。若仍失败，先确认仓库已恢复私有、原构建已结束，再重跑最新 `main` 提交的 **Prepare release**，不要单独重跑 **Build and Release**。工作流修复需通过包含修复的新提交触发，旧运行重跑仍使用旧定义。

1. 来源校验通过后，两个 Windows 作业检出同一提交，使用相同的 Rust MSVC 配置。只读测试作业运行 `build.cmd --test`（`cargo test --locked`）；构建作业安装 Inno Setup，读取 Cargo 版本，运行 `build.cmd --ci-release` 完成 `cargo build --release --locked` 和管理员/DPI 清单校验。此分支仅供 Actions 的 `build` 作业使用，不改变本地默认命令。
2. 构建作业通过 [测试结果检查脚本](../../packaging/wait-release-tests.ps1) 等待本次运行、同一次尝试、同一提交的 `Windows x64 Tests` 作业及 `Run locked tests` 步骤成功。失败、取消、跳过或无法确认结果均不打包。若更改这两个名称，需同步修改检查脚本。
3. 构建前若已存在发布 EXE 则拒绝继续。测试通过后，`package.cmd -SkipBuild` 只打包本次刚构建并校验的 EXE，不重复编译。仍在构建机核对提交、版本、文件清单、长度和 SHA-256，直接上传便携 ZIP、安装版和校验文件至 `v<版本>` 的 GitHub Release，不经过 Actions Artifact 存储。发布说明取自 `CHANGELOG.md` 中对应版本的段落。

并行缩短的是等待时间，需要两个可并发的 Windows 运行器；排队会影响收益，总运行器分钟数可能略增。默认只恢复已有 Cargo 下载缓存，不写入新缓存。

### 可选：复用已编译的第三方依赖

在 GitHub 仓库的 **Settings → Secrets and variables → Actions → Variables** 新建仓库变量 `BILI_CI_DEPS_CACHE`，值设为 `true`。不需要 Secret，也不需要额外写权限。删除变量或设为 `false` 即回到原来的只读策略。只应在 `main` 和默认分支均可信、允许保存编译缓存时开启。

- 第一次仍须正常编译。测试成功后保存测试依赖，发布成功后保存 Release 依赖。后续同配置的运行可分别命中；日志里的 `Verify and activate exact dependency cache` 显示复用的包数和未压缩体积。首次上传可能略慢，请对比第二次的测试与 Release 编译耗时，而非只看作业总时长。
- [缓存脚本](../../packaging/ci_deps.py) 只选锁文件中来自 crates.io 的按包编译目录。每个配置最多 2.5 GiB（压缩前），占用 GitHub Actions Cache，不上传中间 Artifact。不保存本包、仓库内的补丁包、`dist`、Cargo 用户目录和临时测试数据。只改应用版本或源码不改变键；工具链、托管镜像、依赖、特性、编译配置或补丁目录变化会重新建缓存。
- 只接受精确命中，在暂存区核对包名和内容摘要后才启用。未命中、恢复失败、布局不支持或校验失败时走普通编译；缓存步骤不决定测试或发布成功。若缓存异常，可在 **Actions → Caches** 删除对应 `windows-msvc-deps-v1-` 条目后重建。缓存不能代替对写入来源的信任。
- 缓存逻辑可用 Python 3.11+ 运行 `python -B packaging/test_ci_deps.py` 离线测试。应用本身仍由 Cargo 重新构建，不跳过测试、清单或发布保护。

### 发布保护与离线检查

本地可用 `bash packaging/test-release-dispatch.sh`（Git Bash）检查调度重试和来源校验，用 `pwsh -NoProfile -File .\packaging\test-parallel-release.ps1` 检查测试结果判定，用 `pwsh -NoProfile -File .\packaging\test-release-guard.ps1` 检查标签和发布保护。这些测试均离线运行，不会发布。

同一版本的 Release 只能由指向同一提交的运行更新；如果版本已绑定其他提交，发布会拒绝覆盖。构建和发布共用有 `contents: write` 和 `actions: read` 权限的任务。仅允许可信变更进入 `main`；检出不持久化凭据，Windows 任务仅在查询测试结果和发布步骤显式设置 `GH_TOKEN`。

公开期间，即使 README 为空，所有公开分支和历史仍可访问。请勿强制取消负责恢复私有的准备运行；如果 runner 丢失、令牌失效或 GitHub API 不可用，需在仓库 Settings 中手动恢复私有。公开状态下创建的新运行是否使用免费计算额度，需结合账户账单验证；仓库恢复私有后，同仓库的 Release 也不再公开下载。

注意：`package.cmd`、`packaging/`、`build.cmd`、`msvc-env.cmd`、`verify-admin-manifest.cmd` 必须一并提交到 GitHub，否则 Actions 中会直接失败。GitHub 托管运行器不会做人工安装/启动验证，且产物仍未签名。
