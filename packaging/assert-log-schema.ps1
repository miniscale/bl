param(
    [Parameter(Mandatory = $true)][string]$Executable,
    [Parameter(Mandatory = $true)][string]$SchemaSource
)
$ErrorActionPreference = 'Stop'
# 发布版中的建库/迁移 SQL 必须至少含当前源码的日志库版本标记。
# 这是旧二进制误打包的保守拒绝检查，不替代迁移测试或完整构建验证。
$source = ([IO.File]::ReadAllText($SchemaSource) -split '(?m)^#\[cfg\(test\)\]', 2)[0]
$versions = [regex]::Matches($source, 'PRAGMA user_version=(\d+);') |
    ForEach-Object { [int]$_.Groups[1].Value }
if (-not $versions) { throw 'Cannot determine the required log schema from source.' }
$required = ($versions | Measure-Object -Maximum).Maximum
$image = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Executable))
if (-not $image.Contains("PRAGMA user_version=$required;")) {
    throw "Executable lacks log schema $required migration SQL. Refusing to package an older program; rebuild first."
}
