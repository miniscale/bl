@echo off
rem 保留旧构建入口，所有参数原样转交给统一构建脚本。
rem 此兼容入口不另设测试或清单流程，实际行为及退出码由 build.cmd 决定。
"%~dp0build.cmd" %*
