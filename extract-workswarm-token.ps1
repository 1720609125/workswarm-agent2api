# extract-workswarm-token.ps1
# 从 WorkSwarm 桌面端本机登录态提取 refresh_token，自动复制到剪贴板，
# 用于粘贴到 Agent2API 的 WorkSwarm 插件登录框。不在屏幕上显示完整凭据。
# 前提：WorkSwarm 桌面端已登录华为账号（无需保持运行）。
$ErrorActionPreference = 'Stop'
$authDir = Join-Path $env:USERPROFILE '.jiuwenswarm\auth'

function B64UrlDecode([string]$s) {
  $s = $s.Replace('-', '+').Replace('_', '/')
  switch ($s.Length % 4) { 2 { $s += '==' } 3 { $s += '=' } }
  , [Convert]::FromBase64String($s)
}

if (-not (Test-Path -LiteralPath "$authDir\sessions.json")) {
  throw "找不到 $authDir\sessions.json —— 请先安装并登录 WorkSwarm 桌面端"
}
$key = B64UrlDecode ((Get-Content -LiteralPath "$authDir\.install_key" -Raw).Trim())
if ($key.Length -ne 32) { throw '.install_key 长度异常，WorkSwarm 版本可能已变化' }

$archive = Get-Content -LiteralPath "$authDir\sessions.json" -Raw | ConvertFrom-Json
if ($archive.v -ne 2) { throw "sessions.json 版本 $($archive.v) 不受支持（需要 v2）" }
$envelope = $archive.payload | ConvertFrom-Json
$iv = B64UrlDecode $envelope.iv; $tag = B64UrlDecode $envelope.tag; $ct = B64UrlDecode $envelope.data
$pt = [byte[]]::new($ct.Length)
[System.Security.Cryptography.AesGcm]::new($key, 16).Decrypt($iv, $ct, $tag, $pt)
$sessions = @([Text.Encoding]::UTF8.GetString($pt) | ConvertFrom-Json)
if ($sessions.Count -eq 0) { throw '没有已登录会话，请先在 WorkSwarm 桌面端登录' }

# 多个会话时取最近更新的一个
$s = $sessions | Sort-Object { [double]$_.updated_at } -Descending | Select-Object -First 1
$refresh = $s.credential.refresh_token
if (-not $refresh) { throw '会话里没有 refresh_token，请在桌面端重新登录' }

Set-Clipboard -Value $refresh
$tail = $refresh.Substring([Math]::Max(0, $refresh.Length - 6))
$exp = [DateTimeOffset]::FromUnixTimeSeconds([long]$s.credential.expires_at).ToLocalTime()
"已复制 refresh_token 到剪贴板（账号：$($s.user_name)，尾号 …$tail）"
"桌面端 id_token 有效期至：$exp（插件会自行续期，不影响桌面端）"
'现在到 Agent2API → WorkSwarm 插件 → 添加账号 → 粘贴即可。'