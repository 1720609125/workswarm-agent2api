# build.ps1 — 编译 WorkSwarm Agent2API 插件并打包为可导入的 ZIP
# 用法：pwsh -File build.ps1 [-SdkPath <本地 Agent2Providers\wasm\sdk 路径>]
# 需要：Rust（含 wasm32-unknown-unknown 目标）。没有本地 SDK 时自动下载参考仓库。
param([string]$SdkPath)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot

# 1. 定位 cargo
$cargo = (Get-Command cargo -ErrorAction SilentlyContinue).Source
if (-not $cargo) { $cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe" }
if (-not (Test-Path -LiteralPath $cargo)) {
  throw '未找到 cargo。请先安装 Rust：rustup-init.exe -y --profile minimal --default-toolchain stable-x86_64-pc-windows-gnu --target wasm32-unknown-unknown'
}
$env:PATH = (Split-Path $cargo) + ";$env:PATH"

# 2. 准备 SDK（git 依赖需要 git；这里统一改用本地路径依赖，免装 git）
if (-not $SdkPath) {
  $cache = Join-Path $env:TEMP 'agent2api-workswarm-build'
  $SdkPath = "$cache\Agent2Providers-main\wasm\sdk"
  if (-not (Test-Path -LiteralPath $SdkPath)) {
    New-Item -ItemType Directory -Force -Path $cache | Out-Null
    $zip = "$cache\Agent2Providers.zip"
    Write-Host '下载 Agent2Providers 参考仓库（含 SDK）…'
    Invoke-WebRequest -Uri 'https://codeload.github.com/ProvidersPlugin/Agent2Providers/zip/refs/heads/main' -OutFile $zip -UseBasicParsing
    Expand-Archive -LiteralPath $zip -DestinationPath $cache -Force
  }
}
if (-not (Test-Path -LiteralPath "$SdkPath\Cargo.toml")) { throw "SDK 路径无效：$SdkPath" }

# 3. 复制到临时构建目录并把 git 依赖换成本地路径
$build = Join-Path $env:TEMP 'agent2api-workswarm-build\workswarm'
New-Item -ItemType Directory -Force -Path $build | Out-Null
Copy-Item -LiteralPath "$root\src" -Destination $build -Recurse -Force
$toml = Get-Content -LiteralPath "$root\Cargo.toml" -Raw
$sdkFwd = ($SdkPath -replace '\\', '/')
$toml = $toml -replace 'agent2api-wasm-sdk = \{[^\r\n]*\}', ('agent2api-wasm-sdk = { path = "' + $sdkFwd + '" }')
Set-Content -LiteralPath "$build\Cargo.toml" -Value $toml -Encoding utf8

# 4. 编译
Push-Location $build
try {
  & $cargo build --release --target wasm32-unknown-unknown
  if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（$LASTEXITCODE）" }
} finally { Pop-Location }
$wasm = "$build\target\wasm32-unknown-unknown\release\agent2api_wasm_workswarm.wasm"
if (-not (Test-Path -LiteralPath $wasm)) { throw "未找到产物：$wasm" }

# 5. 打包（pack.json / wasm.json / wasm / assets 位于 ZIP 根目录）
$pack = Get-Content -LiteralPath "$root\pack.json" -Raw | ConvertFrom-Json
$version = $pack.version
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist 'stage'
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item -LiteralPath "$root\pack.json", "$root\wasm.json" -Destination $stage
Copy-Item -LiteralPath "$root\assets" -Destination $stage -Recurse
Copy-Item -LiteralPath $wasm -Destination "$stage\workswarm.wasm"
$zipName = "$($pack.id)-$version-wasm32-unknown-unknown.zip"
$zipPath = Join-Path $dist $zipName
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
Compress-Archive -LiteralPath "$stage\pack.json", "$stage\wasm.json", "$stage\workswarm.wasm", "$stage\assets" -DestinationPath $zipPath
Remove-Item -LiteralPath $stage -Recurse -Force

$size = (Get-Item -LiteralPath $zipPath).Length
$hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLower()
"打包完成：$zipPath"
"大小：$size 字节（ZIP 上限 24 MiB，wasm 上限 16 MiB）"
"SHA256：$hash"