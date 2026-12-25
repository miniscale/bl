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

1. 安装 Rust MSVC 工具链和 Inno Setup，读取 `Cargo.toml` 的 `[package].version` 作为版本号。
2. 运行 `package.cmd`：先执行 `cargo test --locked` 与 Release 构建、管理员/DPI 清单校验，再生成便携 ZIP、安装版安装包与 SHA-256 校验文件。
3. 在同一台 Windows 运行器上核对提交、版本、文件清单、长度和 SHA-256，直接将上述三个附件上传至 `v<版本>` 的 GitHub Release，不经过 Actions Artifact 存储。发布说明取自 `CHANGELOG.md` 中对应版本的段落。

同一版本的 Release 只能由指向同一提交的运行更新；如果版本已绑定其他提交，发布会拒绝覆盖。构建和发布共用有 `contents: write` 权限的任务，不再具备独立任务的权限隔离。仅允许可信变更进入 `main`；检出不持久化凭据，Windows 任务仅在发布步骤显式设置 `GH_TOKEN`。

公开期间，即使 README 为空，所有公开分支和历史仍可访问。请勿强制取消负责恢复私有的准备运行；如果 runner 丢失、令牌失效或 GitHub API 不可用，需在仓库 Settings 中手动恢复私有。公开状态下创建的新运行是否使用免费计算额度，需结合账户账单验证；仓库恢复私有后，同仓库的 Release 也不再公开下载。

注意：`package.cmd`、`packaging/`、`build.cmd`、`msvc-env.cmd`、`verify-admin-manifest.cmd` 必须一并提交到 GitHub，否则 Actions 中会直接失败。GitHub 托管运行器不会做人工安装/启动验证，且产物仍未签名。
