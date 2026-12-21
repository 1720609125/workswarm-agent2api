# WorkSwarm × Agent2API 提供商插件

把 openJiuwen **WorkSwarm 桌面端的免费模型额度**接入 Agent2API：支持**华为账号网页登录**（浏览器授权、回调自动认领，与桌面端远程登录同一机制），也可粘贴桌面登录的 `refresh_token`，或**导入凭据文件**（粘贴 / 拖拽 / 多选批量）；之后插件自动换取并续期 `id_token`，在 Agent2API 里直接用 WorkSwarm 的免费模型对话、看每日额度。

- 插件包：`dist/workswarm-agent2api-0.1.5-wasm32-unknown-unknown.zip`（153,989 字节）
  SHA256：`8c8bb42029b2b61641d74135424bd0b1e6137f533718f094292ba71674c4f8f9`
  （包 id 原为 `agent2api-wasm-workswarm`；因社区收录清单禁止占用官方前缀 `agent2api-wasm-`，发布版改为 `workswarm-agent2api`；provider id 不变）
- **每分钟 token 限流（固定 400 万，按账号独立）**：上游 WorkSwarm 的硬限制就是 400 万 token/分钟，
  插件按账号累计上游 `usage.total_tokens`，本分钟用满 400 万后，下一次请求在**发出前**直接返回
  `429 / workswarm_tpm_limit`，宿主按 `rate_limit` 规则冷却该账号并**自动切换其他可用账号**
  （规则动作已在 init 元数据中声明 `switch_account`）。无设置项、无需改账号名；只拦"下一次请求"，
  已开始的流式回答不会中途截断。
- 形态：Agent2API 标准 **Provider Plugin（Rust → WASM，wasm32-unknown-unknown）**，符合 [官方插件开发文档](https://github.com/aimod-cc/Agent2API/blob/main/docs/plugin-development.md) 与 [Agent2Providers 编写指南](https://github.com/ProvidersPlugin/Agent2Providers/blob/main/docs/writing-provider-plugin.en.md)
- 许可：AGPL-3.0-only（与 agent2api-wasm-sdk 一致）

## 发布与收录

- **0.1.5**：metadata 显式声明 `refresh_uses_account: true` —— WorkSwarm `/v1/models` 需要 id_token（无鉴权实测 401 APIG.0305），`models.refresh` 必须带账号；此前靠宿主契约库默认值兜底为 true，现显式声明避免依赖隐式默认。其余代码与 0.1.4 一致。
- **0.1.4**：适配 WorkSwarm 桌面端 0.2.11b1 —— 协议未变，仅把内置兜底模型列表里的 `openPangu-2.0-Pro` 更新为 `openPangu-2.1-Pro`（与官方 `/v1/models` 当前 4 个模型一致）。
- **0.1.3**：新增「导入凭据文件」登录方式（methodIndex 2，宿主 `file` 声明），登录面板现有 3 个页签。
- **Gitee Release**：`v0.1.2` 正式 Release 附 `workswarm-agent2api-0.1.2-wasm32-unknown-unknown.zip` 与同名 `.sha256`，匿名下载已校验。
- **自定义插件源（已上线）**：Agent2API → 插件 → 插件设置 → 插件源，填
  `https://gitee.com/agentmax/agent2api-plugin-source/raw/master/catalog.json`
- **社区自动收录（GitHub 通道）**：公开仓根目录清单 + 正式 Release 资产 + Topics `agent2api-plugin` 三件套；包 id 已避开官方前缀（`workswarm-agent2api`）。

## 已验证（2026-12-10，本机真实调用）

| 项目 | 结果 |
| --- | --- |
| 凭据导入（refresh_token → id_token） | ✔ 账号「沐白」 |
| 模型目录 | ✔ DeepSeek-V4.1-Flash-1017 / GLM-5.3 / GLM-5.2 / openPangu-2.1-Pro |
| 额度查询 | ✔ 每日 30 USD，北京时间 08:00 重置 |
| 流式对话 | ✔ SSE 完整转发，finish_reason=stop + [DONE] |
| 错误分类（402 额度耗尽） | ✔ quota_limited |
| 限流规则声明 | ✔ error_rules `rate_limit → switch_account`（不暴露任何设置项） |
| 每分钟计数 | ✔ 一次对话后计时器累计 96~154 tokens（prompt 17 + completion 79~137） |
| 超限拦截 | ✔ 固定上限 4,000,000；计数器灌到 4,000,001 后请求前即 429，未向上游发出任何请求 |
| 网页登录协议（authorize URL / PKCE / claim 轮询） | ✔ ECS 真实返回 202 等待授权；浏览器授权一步需在客户端里人工完成 |

## 安装与登录

1. **导入插件**：Agent2API → 插件页 → 导入本地插件包 → 选择 `dist/workswarm-agent2api-0.1.5-wasm32-unknown-unknown.zip`。
2. **添加账号**（三选一）：
   - **方式 A：华为账号网页登录（推荐）**：添加账号 → 选「华为账号网页登录」→ 浏览器打开华为官方授权页 → 登录并授权 → 插件每 2 秒向官方 ECS 认领授权结果，成功后自动添加账号，全程不用复制粘贴。远程访问面板时，也可把授权后浏览器里的回调地址粘贴进来兜底。
   - **方式 B：粘贴 refresh_token**：确保 WorkSwarm 桌面端已登录华为账号（无需保持运行），执行：
     ```powershell
     pwsh -File extract-workswarm-token.ps1
     ```
     脚本用本机 `.install_key` 解密 `~/.jiuwenswarm/auth/sessions.json`，把 `refresh_token` 复制到剪贴板（屏幕上只显示尾号），粘贴到「粘贴 refresh_token」方式里。
   - **方式 C：导入凭据文件**（0.1.3 起）：选「导入凭据文件」页签，把含 `refresh_token` 的 JSON **粘贴**进来，或**拖拽 / 多选多个文件**批量导入（每个文件建一个账号）。支持 Agent2API 导出账号文件（`{"provider":"workswarm","secret":{"refresh_token":"…"}}`）等任意嵌套结构，插件会递归找 `refreshToken` / `refresh_token` / `token`。桌面端加密的 `sessions.json`（`iv`/`tag`/`data`）插件无法解密，会直接提示改用方式 B 的提取脚本。
3. 插件会立即换取 id_token 并拉取模型目录，之后每小时自动续期，无需再管。

## 功能

- **对话**：OpenAI 兼容 `/v1/chat/completions`，SSE 原样转发；支持工具调用与思考内容透传；上游异常不伪造成功结束帧。
- **模型目录**：`/v1/models` 远程刷新 + 内置 4 模型兜底。
- **额度卡片**：`/v1/usage`（LiteLLM 预算），显示每日上限/已用/剩余/重置时间。
- **自动续期**：id_token 有效期 1 小时，提前 10 分钟用 refresh_token 续期，CAS 写回账号存储，带账号锁防并发重复续期。
- **错误分类**：401/APIG 鉴权码 → 提示重新登录；402/额度文案 → 额度耗尽；429 → 限流。

## 工作原理

```
WorkSwarm 桌面端（华为账号 OAuth）
  └─ ~/.jiuwenswarm/auth/sessions.json（AES-256-GCM 加密）
       └─ extract-workswarm-token.ps1 解密 → 剪贴板 refresh_token
            └─ Agent2API 插件（WASM 沙箱，仅允许 https://aigw.openjiuwen.com）
                 ├─ POST /account-kit/token   grant_type=refresh_token → id_token（1h）
                 ├─ GET  /v1/config           网关地址/登录参数（有内置默认值兜底）
                 ├─ GET  /v1/models           模型目录
                 ├─ GET  /v1/usage            每日预算
                 └─ POST /v1/chat/completions Bearer id_token，SSE 转发
```

网关是华为 APIG + LiteLLM，鉴权只看 `Authorization: Bearer <id_token>`，无设备指纹/HMAC 签名，因此纯 HTTPS 即可复用桌面登录态。

## 网页登录原理（与桌面端远程模式逐参数一致）

```
login.start：生成 PKCE verifier/challenge(S256) + claim_token + state
  state = random(24B).b64url + "." + sha256("jiuwen-account-kit-claim:"+claim_token)[:32]
  ↓ 宿主浏览器打开
https://oauth-login.cloud.huawei.com/oauth2/v3/authorize
  ?response_type=code&client_id=118998093&scope=openid profile
  &redirect_uri=https://aigw.openjiuwen.com/account-kit/callback
  &code_challenge_method=S256&access_type=offline&state=…
  ↓ 用户授权后华为 302 到官方 ECS 回调（redirect_uri 必须与 AGC 登记逐字一致，
    所以不能用本机随机端口；ECS 暂存授权码，浏览器显示授权成功页）
login.poll（每 2s）：POST https://aigw.openjiuwen.com/account-kit/claim
  form: state + claim_token
  202 {"pending":true} → 继续等；429/5xx/网络抖动 → 下次再试
  200 {"code":…} → POST /account-kit/token（authorization_code + code_verifier）
  → id_token + refresh_token → 自动添加账号
```

- claim 地址按桌面端 `urljoin(callback_url, "claim")` 语义推导：`/account-kit/callback` → `/account-kit/claim`。
- 登录中间态存宿主 `state.v1`（Login 作用域，CAS 防重复换码），10 分钟过期；verifier/claim_token 不落账号、不进错误消息。
- 插件网络白名单仍只有 `aigw.openjiuwen.com`：authorize 页由宿主浏览器打开，插件不 fetch 华为域名。
- 用户取消授权（error=access_denied）→ 明确提示已取消；超时/状态失效 → 提示重新发起。

## 请求指纹（与 WorkSwarm 0.2.11b1 桌面端逐头对齐）

版本号均取自本机安装包实测：openai **2.54.0**、requests **2.34.2**、httpx 0.28.1、CPython **3.11.15**（python311.dll）。

- **对话通道**（桌面端走 openjiuwen `OpenAIModelClient` → `AsyncOpenAI`）：
  `User-Agent: AsyncOpenAI/Python 2.54.0`、`Accept: text/event-stream`、`Accept-Encoding: gzip, deflate`、`Connection: keep-alive`，以及完整 `X-Stainless-*` 组：
  `Lang: python` / `Package-Version: 2.54.0` / `OS: Windows` / `Arch: other:amd64`（Windows 下 platform.machine()="AMD64" 的 SDK 实际取值）/ `Runtime: CPython` / `Runtime-Version: 3.11.15` / `Async: asyncio` / `Retry-Count: 0` / `Read-Timeout: 600.0`。
- **管理通道**（config / models / usage / token 交换，桌面端走 requests）：
  `User-Agent: python-requests/2.34.2`、`Accept-Encoding: gzip, deflate`、`Connection: keep-alive`；模型/额度请求带 `Content-Type: application/json;charset=utf8`（与 apig.py 一致），config 请求 `Accept: application/json`，交换请求 form 编码。

**边界说明**：HTTP 头层面与本版桌面客户端一致；TLS 指纹（JA3）由 Agent2API 宿主网络栈决定，无法在 WASM 里伪装成 Python httpx。网关现行鉴权只校验 Bearer JWT，头对齐用于让请求特征与官方客户端一致。

## 风险与限制（务必知悉）

- **非官方客户端**：免费 token 来自官方开发者活动，绕过桌面端调用可能违反服务条款，存在风控/封号风险（magpie 社区的 antigravity 插件就因封号被撤下）。建议只用自己账号的赠送额度，不要共享凭据。
- **refresh_token 轮换**：若华为侧轮换 refresh_token，插件保存的是新值，桌面端旧值可能失效——桌面端提示重新登录时，重跑提取脚本再粘贴一次即可。
- **额度**：每日 30 USD（LiteLLM 计价），北京时间 08:00 重置；耗尽返回 402，插件会明确提示而不是静默失败。
- **版本漂移**：WorkSwarm 0.2.11b1（2026-12-21 更新）实测通过，协议与 0.2.10 一致；官方改接口/加密格式后需更新插件。
- 插件运行在 Agent2API WASM 沙箱中，**不能读本地文件**；网页登录走官方 OAuth 回调认领，粘贴方式作为兜底；凭据由 Agent2API 加密保管。

## 从源码构建

需要 Rust（含 wasm32 目标）。本机已装好（windows-gnu，免 VS）：

```powershell
# 若未安装：
.\rustup-init.exe -y --profile minimal --default-toolchain stable-x86_64-pc-windows-gnu --target wasm32-unknown-unknown --no-modify-path
# 构建 + 打包（自动下载 SDK，免装 git）：
pwsh -File build.ps1
```

产物在 `dist/`。`Cargo.toml` 里 SDK 用 git 依赖（发布规范），`build.ps1` 构建时自动换成本地路径依赖。

## 离线冒烟测试（无需 Agent2API 客户端）

```powershell
node smoke-test.mjs dist\workswarm.wasm
```

用 Node 模拟宿主 ABI（`agent2api.call/read`，含 random/state 宿主能力），HTTP 经系统 curl 真实转发，跑通 导入→续期→目录→额度→对话→错误分类→网页登录协议 全链路。

凭据导入专项（离线打桩，不连上游）：

```powershell
node test-credential-import.mjs
```

覆盖 页签声明与本地化标签、四种凭据形态（平铺 / 嵌套 / 裸令牌 / 批量 `authFileContent`）、
五类错误分支（加密 `sessions.json`、坏 JSON、缺字段、空内容、上游拒绝且脱敏），共 17 项断言。

## 文件清单

| 文件 | 用途 |
| --- | --- |
| `src/lib.rs` | 插件全部逻辑（约 1100 行，含网页登录与凭据文件导入） |
| `Cargo.toml` / `pack.json` / `wasm.json` | 构建与插件 manifest（能力/origin 白名单） |
| `assets/workswarm.svg` / `workswarm.png` | 图标（WorkSwarm 原版，取自桌面端安装包） |
| `build.ps1` | 一键构建打包 |
| `extract-workswarm-token.ps1` | 桌面凭据提取（复制到剪贴板） |
| `smoke-test.mjs` | Node 宿主模拟端到端测试 |
| `test-credential-import.mjs` | 凭据文件导入离线测试 |
| `dist/*.zip` | 可导入的插件包 |

## 发布到社区（可选）

按 [Agent2Providers](https://github.com/ProvidersPlugin/Agent2Providers) 规范，把本目录作为 `wasm/workswarm/` 提 PR 即可进入官方插件列表；`pack.json`/`wasm.json` 已按命名与能力声明规范写好（`verified: false` 为第三方插件默认值）。


