# 勋章墙任务进度显示设置验证

本记录仅覆盖「显示任务进度与提示」，不代表共享工作区的其他功能均已验收。

## 行为与兼容性

- 顶部复选框控制卡片及列表内的点赞、观看、弹幕任务进度和任务提示；亲密度、今日获取和直播状态继续显示。
- 默认开启。偏好写入本机 `ui-preferences.json` 的 `medal_filters.show_task_details`，旧文件缺少该字段时采用 `true`。
- 切换只发布显示偏好，不修改账号缓存、任务目标或正在执行的任务。
- 隐藏时去除任务元素、分隔线和备注；宽列表释放任务列，虚拟列表根据新的高度估计重新测量。

## 根代理独立实测

`cargo test --locked ui_layout::tests -- --test-threads=1`：退出0，8通过、0失败。覆盖关闭后的偏好保存重载、旧嵌套偏好默认开启及原有筛选保留。日志：`target/medal-display-review-preferences-final.log`。

`cargo test --locked hidden_medal_task_details_toggle -- --ignored --nocapture --test-threads=1`：退出0，1用例通过，其中六组真实隐藏窗口绘制与鼠标事件全部通过。验证了开关处于可点击视口、偏好事件、隐藏与恢复、切页保持、页尾滚达和收紧布局。日志：`target/medal-display-review-render.log`。

| 主题 | 视图与窗口 | 字号 | 显示时行高 | 隐藏时行高 |
| --- | --- | --- | --- | --- |
| 浅色 | 卡片，960×640 | 18 | 360.57 px | 208.57 px |
| 浅色 | 列表，960×640 | 18 | 264.57 px | 198.29 px |
| 浅色 | 列表，1510×1000 | 14 | 124.57 px | 92.57 px |
| 深色 | 卡片，960×640 | 18 | 360.57 px | 208.57 px |
| 深色 | 列表，960×640 | 18 | 264.57 px | 198.29 px |
| 深色 | 列表，1510×1000 | 14 | 124.57 px | 92.57 px |

`cargo test --locked preference_write_ -- --test-threads=1`：版本0.2.0上退出0，2通过、0失败。覆盖保存失败后的退避重试和退出时补存最新偏好。日志：`target/medal-display-review-version-check.log`。

## 边界与产物

使用离线预览数据和隐藏 GPUI 窗口，不依赖真实账号，也未发起点赞或弹幕业务请求。保存重载由真实临时目录回归验证；界面点击验证偏好事件和切页保持。未生成发布 EXE 或安装包，已有分发目录不等同于此次源码交付。

最终0.2.0代码上的 `cargo check --locked` 及 `cargo test --locked app_info::tests -- --test-threads=1` 均通过，日志测试2通过，完整脚本退出0。记录位于 `target/medal-display-review-version-check.log`；编译只有原有的未使用导入和函数警告。

本次与同批趋势功能共用0.2.0，没有再次递增；Cargo、锁文件本包版本、日志首项及README示例一致。最初失败及返工过程保留在版本评估记录中。
