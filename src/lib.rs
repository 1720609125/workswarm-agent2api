//! WorkSwarm (openJiuwen) 免费模型 Agent2API 提供商插件。
//!
//! 登录复用：WorkSwarm 桌面端用华为账号登录，本机保存加密的 refresh_token。
//! 本插件一次性粘贴该 refresh_token，之后全程经 HTTPS 在 aigw.openjiuwen.com
//! 换取/续期短时 id_token（华为 APIG 自定义鉴权，Bearer JWT）。
//! 对话上游为 OpenAI 兼容接口（LiteLLM），SSE 原样转发，不伪造结束帧。

use agent2api_wasm_sdk::{self as sdk, http, json, sse::SseDecoder, state::{self, Scope, Snapshot}, Error, Result, Value};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::io::Read;

sdk::export_provider!(handle);

const PROVIDER: &str = "workswarm";
const CONFIG_URL: &str = "https://aigw.openjiuwen.com/v1/config";
const DEFAULT_BASE: &str = "https://aigw.openjiuwen.com";
const DEFAULT_CLIENT_ID: &str = "118998093";
const DEFAULT_EXCHANGE: &str = "https://aigw.openjiuwen.com/account-kit/token";
/// id_token 有效期 1 小时，提前 10 分钟续期。
const REFRESH_LEAD_MS: i64 = 10 * 60 * 1000;
const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;

// ---------------------------------------------------------------- metadata

fn fallback_models() -> Vec<Value> {
    [
        ("DeepSeek-V4.1-Flash-1017", "DeepSeek V4.1 Flash"),
        ("GLM-5.3", "GLM 5.3"),
        ("GLM-5.2", "GLM 5.2"),
        ("openPangu-2.1-Pro", "openPangu 2.1 Pro"),
    ]
    .iter()
    .map(|(id, name)| {
        json!({ "id": id, "name": name, "context_length": 128000,
            "supportsToolCall": true, "supportsReasoning": true, "supportsImages": false })
    })
    .collect()
}

fn metadata() -> Value {
    let meta = json!({
        "id": PROVIDER,
        "label": "WorkSwarm 免费模型",
        "order": 1,
        "capabilities": {
            "chat": true, "stateful": false, "refresh": true, "model_refresh": true,
            "refresh_uses_account": true,
            "usage": true, "checkin": false, "claims": false, "web_login": true
        },
        "login_methods": [{
            "kind": "browser",
            "button": "华为账号网页登录",
            "hint": "浏览器完成华为账号授权后自动添加账号；远程面板可粘贴授权后的回调地址。"
        }, {
            "kind": "token",
            "label": "粘贴 refresh_token",
            "placeholder": "WorkSwarm 桌面端登录凭据（refresh_token）",
            "extra_fields": []
        }],
        "account_features": { "identifier": ["id"], "long_lived": true, "usage": true },
        "default_models": fallback_models()
    });
    // rate_limit / quota 默认动作就是 switch_account；把本地每分钟限流也归到这一类
    sdk::error_rules::attach(
        meta,
        vec![
            sdk::error_rules::class("rate_limit", &[429], &["rate_limited", "workswarm_tpm_limit"]),
        ],
        vec![],
    )
}

fn file_label(locale: &str) -> &'static str {
    match locale {
        "en" => "Import credential file",
        "ja" => "認証ファイルを取り込む",
        "ko" => "인증 파일 가져오기",
        "pt-BR" => "Importar arquivo de credenciais",
        "zh-Hant" => "匯入憑據檔案",
        _ => "导入凭据文件",
    }
}

fn auth_methods(locale: &str) -> Value {
    json!({ "methods": [{
        "methodIndex": 0, "type": "api", "label": "粘贴 refresh_token",
        "prompts": [{ "key": "refreshToken", "type": "text", "label": "refresh_token", "secret": true }],
        "instructions": "先在 WorkSwarm 桌面端登录华为账号，再运行配套的 extract-workswarm-token.ps1 提取 refresh_token（自动复制到剪贴板），粘贴到这里。插件会自动换取并续期 id_token，无需重复导入。"
    }, {
        "methodIndex": 1, "type": "oauth", "label": "华为账号网页登录",
        "prompts": [{ "key": "name", "type": "text", "label": "备注名", "optional": true }],
        "browserMode": "choice", "manualCallback": true, "callbackInput": "url", "validatesCallback": true,
        "instructions": "在浏览器完成华为账号授权后自动添加账号（插件轮询认领授权结果，与桌面端远程登录同一机制）；远程访问面板时，可粘贴授权后的回调地址。"
    }, {
        // 宿主把带 file 声明的 api 方法渲染成「导入凭据文件」页：可粘贴、拖拽或一次选多个文件，
        // 每个文件建一个账号（单文件文本走 authFileContent，多文件由宿主按份提交）。
        "methodIndex": 2, "type": "api", "label": file_label(locale),
        "file": { "field": "credentialJson", "accept": ".json,.txt,.info,.bin,.dsh", "maxBytes": 262144, "binary": false },
        "prompts": [{
            "key": "credentialJson", "type": "text", "label": "凭据 JSON",
            "placeholder": "{\"refresh_token\":\"…\"} 或提取脚本导出的会话 JSON"
        }],
        "instructions": "选择或粘贴 WorkSwarm 凭据文件即可导入账号：支持含 refresh_token 的 JSON（提取脚本产物、会话文件或 Agent2API 导出的账号文件），支持多选批量导入。"
    }] })
}

// ---------------------------------------------------------------- helpers

fn text(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| value[*key].as_str().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("")
        .to_string()
}

fn tail(value: &str) -> String {
    value.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect()
}

fn form_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 只解 JWT payload 取 exp/openid，不验签（验签是 APIG 鉴权器的事）。
fn jwt_claims(token: &str) -> Value {
    let part = token.split('.').nth(1).unwrap_or("");
    let mut padded = part.replace('-', "+").replace('_', "/");
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    match base64::engine::general_purpose::STANDARD.decode(&padded) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    }
}

fn join_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    if path.is_empty() { base.to_string() } else { format!("{base}/{path}") }
}

/// 宿主网络栈不一定解压 gzip/deflate（实测 Agent2API 原样透传压缩字节）。
/// 请求头保持桌面端的 Accept-Encoding: gzip, deflate，响应在这里自行解码。
fn decode_bytes(headers: &Value, bytes: Vec<u8>) -> Result<Vec<u8>> {
    let enc = headers["content-encoding"].as_str().unwrap_or("").to_ascii_lowercase();
    if enc.contains("gzip") {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes.as_slice()).read_to_end(&mut out)
            .map_err(|_| Error::http(502, "WorkSwarm 响应 gzip 解码失败"))?;
        Ok(out)
    } else if enc.contains("deflate") {
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(bytes.as_slice()).read_to_end(&mut out)
            .map_err(|_| Error::http(502, "WorkSwarm 响应 deflate 解码失败"))?;
        Ok(out)
    } else {
        Ok(bytes)
    }
}

// ---- 请求指纹：与 WorkSwarm 0.2.10 桌面端逐头对齐 ----
// 对话通道：openjiuwen OpenAIModelClient → AsyncOpenAI（openai 2.54.0 / httpx 0.28.1）
// 管理通道：agent_gateway 用 requests 2.34.2（config / models / usage / token 交换）
// 运行时：CPython 3.11.15，Windows x64（platform.machine()="AMD64" → other:amd64）
const OPENAI_SDK_VERSION: &str = "2.54.0";
const PYTHON_VERSION: &str = "3.11.15";
const REQUESTS_VERSION: &str = "2.34.2";

fn sdk_headers(token: &str) -> Value {
    json!({
        "authorization": format!("Bearer {token}"),
        "accept": "text/event-stream",
        "content-type": "application/json",
        "user-agent": format!("AsyncOpenAI/Python {OPENAI_SDK_VERSION}"),
        "accept-encoding": "gzip, deflate",
        "connection": "keep-alive",
        "x-stainless-lang": "python",
        "x-stainless-package-version": OPENAI_SDK_VERSION,
        "x-stainless-os": "Windows",
        "x-stainless-arch": "other:amd64",
        "x-stainless-runtime": "CPython",
        "x-stainless-runtime-version": PYTHON_VERSION,
        "x-stainless-async": "asyncio",
        "x-stainless-retry-count": "0",
        "x-stainless-read-timeout": "600.0"
    })
}

fn requests_headers(token: Option<&str>, content_type: Option<&str>, accept: &str) -> Value {
    let mut headers = json!({
        "user-agent": format!("python-requests/{REQUESTS_VERSION}"),
        "accept": accept,
        "accept-encoding": "gzip, deflate",
        "connection": "keep-alive"
    });
    if let Some(ct) = content_type {
        headers["content-type"] = json!(ct);
    }
    if let Some(t) = token {
        headers["authorization"] = json!(format!("Bearer {t}"));
    }
    headers
}

fn timestamp_ms(value: &Value) -> Option<i64> {
    if let Some(raw) = value.as_str() {
        if let Ok(at) = chrono::DateTime::parse_from_rfc3339(raw) {
            return Some(at.timestamp_millis()).filter(|at| *at > 0);
        }
    }
    value.as_f64()
        .filter(|at| *at > 0.0 && *at <= 8.64e15)
        .map(|at| if at < 1e12 { (at * 1000.0) as i64 } else { at as i64 })
}

// ---------------------------------------------------------------- gateway config

struct Gateway {
    base: String,
    models_path: String,
    quota_path: String,
    invoke_path: String,
    client_id: String,
    exchange_url: String,
    callback_url: String,
    claim_url: String,
    scope: String,
}

impl Default for Gateway {
    fn default() -> Self {
        Self {
            base: DEFAULT_BASE.into(),
            models_path: "/v1/models".into(),
            quota_path: "/v1/usage".into(),
            invoke_path: "/v1".into(),
            client_id: DEFAULT_CLIENT_ID.into(),
            exchange_url: DEFAULT_EXCHANGE.into(),
            callback_url: "https://aigw.openjiuwen.com/account-kit/callback".into(),
            claim_url: String::new(),
            scope: "openid profile".into(),
        }
    }
}

fn effective_claim_url(g: &Gateway) -> String {
    if !g.claim_url.is_empty() {
        return g.claim_url.clone();
    }
    if g.callback_url.is_empty() {
        return String::new();
    }
    // 与桌面端 urljoin(callback_url, "claim") 一致：替换最后一段路径，
    // 即 /account-kit/callback → /account-kit/claim（不是追加 /callback/claim）。
    if g.callback_url.ends_with('/') {
        return format!("{}claim", g.callback_url);
    }
    match g.callback_url.rfind('/') {
        Some(i) => format!("{}/claim", &g.callback_url[..i]),
        None => String::new(),
    }
}

/// 官网配置接口下发网关地址与登录参数；拉不到就用内置默认值（与现网一致）。
fn fetch_gateway() -> Gateway {
    let mut g = Gateway::default();
    let Ok(resp) = http::open_timeout("GET", CONFIG_URL, requests_headers(None, None, "application/json"), None, 8_000) else {
        return g;
    };
    if !(200..300).contains(&resp.status) {
        return g;
    }
    let headers = resp.headers.clone();
    let Ok(bytes) = resp.bytes(1024 * 1024) else { return g };
    let Ok(bytes) = decode_bytes(&headers, bytes) else { return g };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return g };
    let root = if v["v1.0"].is_object() { &v["v1.0"] } else { &v };
    if let Some(s) = root["gateway"]["base_url"].as_str().filter(|s| !s.is_empty()) {
        g.base = s.trim_end_matches('/').to_string();
    }
    for (key, field) in [
        ("models_path", &mut g.models_path),
        ("quota_path", &mut g.quota_path),
        ("invoke_path", &mut g.invoke_path),
    ] {
        if let Some(s) = root["gateway"][key].as_str().filter(|s| !s.is_empty()) {
            *field = s.to_string();
        }
    }
    if let Some(s) = root["huaweiaccount_login"]["client_id"].as_str().filter(|s| !s.is_empty()) {
        g.client_id = s.to_string();
    }
    if let Some(s) = root["huaweiaccount_login"]["exchange_url"].as_str().filter(|s| !s.is_empty()) {
        g.exchange_url = s.to_string();
    }
    if let Some(s) = root["huaweiaccount_login"]["callback_url"].as_str().filter(|s| !s.is_empty()) {
        g.callback_url = s.to_string();
    }
    if let Some(s) = root["huaweiaccount_login"]["claim_url"].as_str().filter(|s| !s.is_empty()) {
        g.claim_url = s.to_string();
    }
    if let Some(s) = root["huaweiaccount_login"]["scope"].as_str().filter(|s| !s.is_empty()) {
        g.scope = s.to_string();
    }
    g
}

fn gateway_from_secret(secret: &Value) -> Gateway {
    let mut g = Gateway::default();
    for (key, field) in [
        ("baseUrl", &mut g.base),
        ("modelsPath", &mut g.models_path),
        ("quotaPath", &mut g.quota_path),
        ("invokePath", &mut g.invoke_path),
        ("clientId", &mut g.client_id),
        ("exchangeUrl", &mut g.exchange_url),
        ("callbackUrl", &mut g.callback_url),
    ] {
        if let Some(s) = secret[key].as_str().filter(|s| !s.is_empty()) {
            *field = s.to_string();
        }
    }
    g
}

// ---------------------------------------------------------------- token exchange

/// refresh_token → id_token（ECS 鉴权服务补 client_secret 后转给华为）。
fn exchange_form(g: &Gateway, body: &str) -> Result<(String, String)> {
    let resp = http::open_raw_timeout(
        "POST",
        &g.exchange_url,
        requests_headers(None, Some("application/x-www-form-urlencoded"), "*/*"),
        Some(body.as_bytes()),
        15_000,
    )?;
    let status = resp.status;
    let headers = resp.headers.clone();
    let bytes = decode_bytes(&headers, resp.bytes(1024 * 1024)?)?;
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let detail = v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("");
        let mapped = if matches!(status, 400 | 401 | 403) { 401 } else { 502 };
        return Err(Error::http(mapped, format!("WorkSwarm 凭据交换失败（HTTP {status}）{detail}"))
            .with_code("login_required"));
    }
    let id = match v["id_token"].as_str().filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => {
            // 华为/ECS 有时把错误放在 200 响应体里；把原因带出来，别只说"未返回"。
            let detail = v["error_description"].as_str()
                .or(v["error"].as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).chars().take(200).collect());
            return Err(Error::http(502, format!("WorkSwarm 交换接口未返回 id_token（HTTP {status}）{detail}")));
        }
    };
    let new_refresh = v["refresh_token"].as_str().filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    Ok((id, new_refresh))
}

fn exchange(g: &Gateway, refresh_token: &str) -> Result<(String, String)> {
    let body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        form_encode(refresh_token),
        form_encode(&g.client_id)
    );
    let (id, new_refresh) = exchange_form(g, &body)?;
    Ok((id, if new_refresh.is_empty() { refresh_token.to_string() } else { new_refresh }))
}

/// 授权码 → token（网页登录；redirect_uri 必须与授权时逐字一致）。
fn exchange_code(g: &Gateway, code: &str, verifier: &str, redirect_uri: &str) -> Result<(String, String)> {
    let body = format!(
        "grant_type=authorization_code&code={}&code_verifier={}&redirect_uri={}&client_id={}",
        form_encode(code),
        form_encode(verifier),
        form_encode(redirect_uri),
        form_encode(&g.client_id)
    );
    exchange_form(g, &body)
}

fn build_secret(g: &Gateway, id_token: &str, refresh_token: &str) -> Value {
    let claims = jwt_claims(id_token);
    let user_id = claims["openid"].as_str().or(claims["sub"].as_str()).unwrap_or("").to_string();
    let user_name = claims["display_name"].as_str().or(claims["nickname"].as_str()).unwrap_or("").to_string();
    let expires_at = claims["exp"].as_i64().map(|s| s * 1000).unwrap_or(sdk::now() + 3_600_000);
    json!({
        "refreshToken": refresh_token, "idToken": id_token, "expiresAt": expires_at,
        "userId": user_id, "userName": user_name,
        "baseUrl": g.base, "modelsPath": g.models_path, "quotaPath": g.quota_path,
        "invokePath": g.invoke_path, "clientId": g.client_id, "exchangeUrl": g.exchange_url,
        "callbackUrl": g.callback_url,
        "refreshedAt": sdk::now()
    })
}

fn identity(secret: &Value) -> Result<String> {
    let user = secret["userId"].as_str().filter(|s| !s.is_empty())
        .ok_or_else(|| Error::http(401, "WorkSwarm 账号缺少用户标识，请重新导入").with_code("login_required"))?;
    Ok(format!("workswarm-{user}"))
}

fn view(secret: &Value) -> Value {
    let name = secret["userName"].as_str().filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("WorkSwarm {}", tail(secret["userId"].as_str().unwrap_or(""))));
    json!({
        "name": name,
        "tokenTail": tail(secret["refreshToken"].as_str().unwrap_or("")),
        "hasSession": true, "longLived": true, "canRefresh": true
    })
}

// ---------------------------------------------------------------- account

fn find_refresh(value: &Value, depth: usize) -> Option<String> {
    if depth > 5 {
        return None;
    }
    if let Some(s) = value["refresh_token"].as_str().or(value["refreshToken"].as_str()).filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    if let Some(arr) = value.as_array() {
        for item in arr {
            if let Some(found) = find_refresh(item, depth + 1) {
                return Some(found);
            }
        }
    }
    if let Some(obj) = value.as_object() {
        for (_, val) in obj {
            if val.is_object() || val.is_array() {
                if let Some(found) = find_refresh(val, depth + 1) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn extract_refresh(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_matches(['"', '\'', '`']).trim();
    if trimmed.is_empty() {
        return Err(Error::http(400, "请粘贴 WorkSwarm 的 refresh_token"));
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let v: Value = serde_json::from_str(trimmed).map_err(|_| Error::http(400, "凭据 JSON 格式无效"))?;
        return find_refresh(&v, 0).ok_or_else(|| Error::http(400, "JSON 里找不到 refresh_token 字段"));
    }
    Ok(trimmed.to_string())
}

fn normalize(params: &Value) -> Result<Value> {
    let source = &params["source"];
    let mut raw = match source["kind"].as_str() {
        Some("manual") => {
            // 宿主把表单字段放在 source.payload.inputs（新）或 source.payload 平铺（旧）
            let nested = text(&source["payload"]["inputs"],
                &["refreshToken", "refresh_token", "token", "credentialJson", "credentialText", "credential", "credentials"]);
            if nested.is_empty() {
                text(&source["payload"],
                    &["refreshToken", "refresh_token", "token", "credentialJson", "credentialText", "credential", "credentials"])
            } else {
                nested
            }
        }
        // 凭据文件：宿主把文件文本原样放进来（单文件 authFileContent / 多文件逐份提交）
        Some("file_text") => source["content"].as_str().unwrap_or("").to_string(),
        _ => String::new(),
    };
    if raw.trim().is_empty() {
        for candidate in [
            &params["authFileContent"],
            &params["payload"]["authFileContent"],
            &params["payload"]["credentialJson"],
            &params["payload"]["credentialText"],
            &params["payload"]["inputs"]["credentialJson"],
            &params["payload"]["inputs"]["credentialText"],
            &params["payload"]["inputs"]["credential"],
            &params["payload"]["inputs"]["credentials"],
            &source["content"],
            &source["payload"]["credentialJson"],
            &source["payload"]["credentialText"],
            &source["payload"]["credential"],
            &source["payload"]["credentials"],
        ] {
            if let Some(value) = candidate.as_str().filter(|s| !s.trim().is_empty()) {
                raw = value.to_string();
                break;
            }
        }
    }
    if raw.trim().is_empty() {
        return Err(Error::http(400, "请提供 refresh_token，或使用「导入凭据文件」上传账号凭据"));
    }
    // 桌面端 sessions.json 是 AES-256-GCM 密封包（install_key 在本机），插件侧无法解密
    if raw.contains("\"iv\"") && raw.contains("\"tag\"") && raw.contains("\"data\"") {
        return Err(Error::http(400,
            "这是桌面端加密的 sessions.json，插件无法解密；请用配套脚本提取 refresh_token，或上传含 refresh_token 的 JSON"));
    }
    let refresh = extract_refresh(&raw)?;
    if refresh.len() < 16 || refresh.len() > 8192 {
        return Err(Error::http(400, "refresh_token 长度异常，请确认复制完整"));
    }
    let g = fetch_gateway();
    let (id_token, new_refresh) = exchange(&g, &refresh).map_err(|e| redact(e, &[refresh.clone()]))?;
    let secret = build_secret(&g, &id_token, &new_refresh);
    if secret["userId"].as_str().unwrap_or("").is_empty() {
        return Err(Error::http(502, "id_token 缺少 openid，无法识别账号"));
    }
    // best-effort 校验：只有明确鉴权拒绝才拒绝导入，网络抖动不算凭据无效。
    let url = join_url(&g.base, &g.models_path);
    if let Ok(resp) = http::open_timeout("GET", &url, requests_headers(Some(&id_token), Some("application/json;charset=utf8"), "*/*"), None, 8_000) {
        if matches!(resp.status, 401 | 403) {
            return Err(Error::http(401, "WorkSwarm 网关拒绝了该凭据，请在桌面端重新登录后再提取")
                .with_code("login_required"));
        }
    }
    let mut public = view(&secret);
    let explicit = params["name"].as_str().unwrap_or("").trim();
    if !explicit.is_empty() {
        public["name"] = json!(explicit);
    }
    Ok(json!({ "identity": identity(&secret)?, "public": public, "secret": secret, "desktop": false }))
}

/// 取可用 id_token；快过期或 force 时用 refresh_token 续期并 CAS 写回。
fn ensure(force: bool) -> Result<String> {
    let before = sdk::account()?;
    let secret = before["secret"].clone();
    let current_id = secret["idToken"].as_str().unwrap_or("").to_string();
    let expires = secret["expiresAt"].as_i64().unwrap_or(0);
    if !force && !current_id.is_empty() && expires - sdk::now() > REFRESH_LEAD_MS {
        return Ok(current_id);
    }
    let _lock = sdk::AccountLock::acquire()?;
    let current = sdk::account()?;
    let secret = current["secret"].clone();
    let id = secret["idToken"].as_str().unwrap_or("").to_string();
    let expires = secret["expiresAt"].as_i64().unwrap_or(0);
    let recent = secret["refreshedAt"].as_i64().unwrap_or(0);
    if !id.is_empty() && ((expires - sdk::now() > REFRESH_LEAD_MS) || (recent > 0 && sdk::now() - recent < 5_000)) {
        return Ok(id);
    }
    let refresh = secret["refreshToken"].as_str().filter(|s| !s.is_empty())
        .ok_or_else(|| Error::http(401, "账号缺少 refresh_token，请重新导入").with_code("login_required"))?
        .to_string();
    let g = gateway_from_secret(&secret);
    let (id_token, new_refresh) = exchange(&g, &refresh).map_err(|e| redact(e, &[refresh.clone()]))?;
    let mut new_secret = build_secret(&g, &id_token, &new_refresh);
    if let Some(name) = secret["userName"].as_str().filter(|s| !s.is_empty()) {
        new_secret["userName"] = json!(name);
    }
    let result = sdk::host(
        "account.update",
        json!({ "expect": secret, "secret": new_secret, "public": view(&new_secret) }),
    )?;
    if result["updated"] != true {
        return Err(Error::http(409, "WorkSwarm 账号在续期期间已变化，请重试").with_code("account_changed"));
    }
    Ok(id_token)
}

fn expiring(params: &Value) -> bool {
    let Ok(record) = sdk::account() else { return false };
    let expires = record["secret"]["expiresAt"].as_i64().unwrap_or(0);
    let lead = sdk::expiring_lead(params, REFRESH_LEAD_MS);
    expires > 0 && expires - sdk::now() <= lead
}

// ---------------------------------------------------------------- models

fn models_list() -> Result<Value> {
    let cached = sdk::catalog::cached().unwrap_or(Value::Null);
    if cached["models"].is_array() && cached["meta"].is_object() {
        return Ok(json!({ "models": cached["models"], "meta": cached["meta"] }));
    }
    Ok(json!({ "models": fallback_models(), "meta": { "remote": false, "refreshed_at": 0 } }))
}

fn models_refresh() -> Result<Value> {
    let token = ensure(false)?;
    let secret = sdk::account()?["secret"].clone();
    let g = gateway_from_secret(&secret);
    let url = join_url(&g.base, &g.models_path);
    let resp = http::open_timeout("GET", &url, requests_headers(Some(&token), Some("application/json;charset=utf8"), "*/*"), None, 10_000)?;
    let status = resp.status;
    let headers = resp.headers.clone();
    let bytes = decode_bytes(&headers, resp.bytes(2 * 1024 * 1024)?)?;
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        if matches!(status, 401 | 403) {
            return Err(http_error(status, &v));
        }
        return Ok(sdk::catalog::failed(&format!("WorkSwarm 模型目录返回 HTTP {status}")));
    }
    let items = v["data"].as_array().or(v["models"].as_array()).or(v.as_array());
    let mut models: Vec<Value> = Vec::new();
    if let Some(items) = items {
        for item in items {
            let id = item["id"].as_str().or(item["model_name"].as_str()).unwrap_or("").trim();
            if id.is_empty() {
                continue;
            }
            models.push(json!({
                "id": id,
                "name": item["display_name"].as_str().filter(|s| !s.is_empty()).unwrap_or(id),
                "context_length": 128000,
                "supportsToolCall": true, "supportsReasoning": true, "supportsImages": false
            }));
        }
    }
    if models.is_empty() {
        return Ok(sdk::catalog::failed("WorkSwarm 模型目录为空"));
    }
    Ok(sdk::catalog::refreshed(models))
}

// ---------------------------------------------------------------- usage

fn usage_query() -> Result<Value> {
    let token = ensure(false)?;
    let secret = sdk::account()?["secret"].clone();
    let g = gateway_from_secret(&secret);
    let url = join_url(&g.base, &g.quota_path);
    let resp = http::open_timeout("GET", &url, requests_headers(Some(&token), Some("application/json;charset=utf8"), "*/*"), None, 10_000)?;
    let status = resp.status;
    let headers = resp.headers.clone();
    let bytes = decode_bytes(&headers, resp.bytes(1024 * 1024)?)?;
    let v: Value = serde_json::from_slice(&bytes)
        .map_err(|_| Error::http(502, "WorkSwarm 额度接口未返回有效 JSON"))?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &v));
    }
    let info = &v["info"];
    if !info.is_object() {
        return Err(Error::http(502, "WorkSwarm 额度接口缺少 info 字段，未当成零余额"));
    }
    let spend = info["spend"].as_f64().filter(|n| n.is_finite());
    let budget = info["max_budget"].as_f64().filter(|n| n.is_finite());
    let remaining = spend.zip(budget).map(|(s, b)| (b - s).max(0.0));
    let percent = remaining.zip(budget)
        .filter(|(_, b)| *b > 0.0)
        .map(|(r, b)| (r / b * 100.0).clamp(0.0, 100.0));
    let duration = info["budget_duration"].as_str().unwrap_or("");
    let (window, label) = match duration {
        "1d" => ("daily", "每日免费额度"),
        "7d" => ("weekly", "每周免费额度"),
        "30d" => ("monthly", "每月免费额度"),
        _ => ("daily", "免费额度"),
    };
    let mut usage = json!({
        "provider": PROVIDER, "unit": "USD", "plan": "免费开发者",
        "windows": [{
            "label": label, "window": window, "key": window, "unit": "USD",
            "amount": spend, "remaining": remaining, "limit": budget,
            "remainingPercent": percent, "resetsAt": timestamp_ms(&info["budget_reset_at"])
        }]
    });
    // 宿主的「限制器」判定（账号主额度·剩余额度）只认顶层标量：
    // totalLeft / available / 唯一非周期标量窗口；带 window/remainingPercent/resetsAt
    // 的窗口会被判成"滚动窗口"而提取不到余额，导致限额规则永远不触发。
    if let Some(left) = remaining {
        usage["totalLeft"] = json!(left);
    }
    Ok(usage)
}

// ---------------------------------------------------------------- errors

fn error_message(body: &Value) -> String {
    body["error"]["message"].as_str().filter(|s| !s.trim().is_empty())
        .or_else(|| body["message"].as_str().filter(|s| !s.trim().is_empty()))
        .or_else(|| body["error"].as_str().filter(|s| !s.trim().is_empty()))
        .or_else(|| body.as_str().filter(|s| !s.trim().is_empty()))
        .unwrap_or("WorkSwarm 上游错误")
        .chars()
        .take(8192)
        .collect()
}

fn classify(status: u16, body: &Value) -> Value {
    let raw = error_message(body);
    let lower = raw.to_ascii_lowercase();
    let code = body["error"]["code"].as_str()
        .or(body["code"].as_str())
        .or(body["error_code"].as_str())
        .or(body["error"]["type"].as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let apig_auth = ["apig.0305", "apig.0307", "apig.0316", "apig.0319"]
        .iter().any(|c| code == *c || lower.contains(c));
    let quota = status == 402 || [
        "budget_exceeded", "budget has been exceeded", "insufficient_quota",
        "insufficient quota", "balance is exhausted", "quota_exhausted", "arrears", "欠费", "额度",
    ].iter().any(|p| lower.contains(p));
    let rate = status == 429 || [
        "too many requests", "rate limit", "rate_limit", "throttl", "限流", "apig.0308",
    ].iter().any(|p| lower.contains(p));
    let (kind, mapped) = if apig_auth || status == 401 {
        ("token_expired", 401)
    } else if quota {
        ("quota_limited", 402)
    } else if rate {
        ("quota_limited", 429)
    } else {
        ("fatal", match status { 400 | 403 | 404 | 413 | 422 | 503 => status, _ => 502 })
    };
    json!({ "kind": kind, "status": mapped, "message": raw, "upstream_code": null, "reset_at": null })
}

fn http_error(status: u16, body: &Value) -> Error {
    let class = classify(status, body);
    let mapped = class["status"].as_u64().unwrap_or(502) as u16;
    let code = match class["kind"].as_str() {
        Some("token_expired") => "login_required",
        Some("quota_limited") => if mapped == 402 { "quota_exhausted" } else { "rate_limited" },
        _ => "upstream_error",
    };
    Error::http(mapped, class["message"].as_str().unwrap_or("WorkSwarm 上游错误")).with_code(code)
}

fn error_event(error: &Error) -> Value {
    let status = error.status.unwrap_or(502);
    json!({ "error": { "message": error.message, "status": status,
        "type": error.code, "code": error.code, "upstreamCode": error.upstream_code, "resetAt": error.reset_at } })
}

fn redact_text(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret.as_str(), "[redacted]");
        }
    }
    // 兜底：任何 JWT 形态的长串都不进错误消息。
    let mut result = String::new();
    let mut rest = out.as_str();
    while let Some(start) = rest.find("eyJ") {
        result.push_str(&rest[..start]);
        let after = &rest[start..];
        let len = after.bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || b"-_.".contains(b))
            .count();
        if len >= 20 {
            result.push_str("[redacted]");
        } else {
            result.push_str(&after[..len]);
        }
        rest = &after[len..];
    }
    result.push_str(rest);
    result.chars().take(4096).collect()
}

fn redact(mut error: Error, secrets: &[String]) -> Error {
    error.message = redact_text(&error.message, secrets);
    error
}

// ---------------------------------------------------------------- conversation

/// 流式响应解压器：宿主透传压缩字节时，按 Content-Encoding 边收边解。
/// ChunkFeed 是"网络分片喂入 + 解码器拉出"的缓冲；WouldBlock 表示需要更多网络字节。
struct ChunkFeed {
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl ChunkFeed {
    fn push(&mut self, chunk: &[u8]) {
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos >= 64 * 1024 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(chunk);
    }
}

impl Read for ChunkFeed {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.buf.len() {
            if self.eof {
                return Ok(0);
            }
            return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

enum BodyStream {
    Plain(ChunkFeed),
    Gzip(flate2::read::GzDecoder<ChunkFeed>),
    Deflate(flate2::read::ZlibDecoder<ChunkFeed>),
}

impl BodyStream {
    fn new(enc: &str) -> Self {
        let feed = ChunkFeed { buf: Vec::new(), pos: 0, eof: false };
        if enc.contains("gzip") {
            Self::Gzip(flate2::read::GzDecoder::new(feed))
        } else if enc.contains("deflate") {
            Self::Deflate(flate2::read::ZlibDecoder::new(feed))
        } else {
            Self::Plain(feed)
        }
    }

    fn feed(&mut self) -> &mut ChunkFeed {
        match self {
            Self::Plain(f) => f,
            Self::Gzip(d) => d.get_mut(),
            Self::Deflate(d) => d.get_mut(),
        }
    }

    fn pull(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(f) => f.read(out),
            Self::Gzip(d) => d.read(out),
            Self::Deflate(d) => d.read(out),
        }
    }
}

#[derive(Default)]
struct Output {
    pending: Vec<u8>,
    started: bool,
    finish: bool,
    done: bool,
}

impl Output {
    fn emit(&mut self, bytes: &[u8], useful: bool) -> Result<()> {
        if self.started {
            return sdk::stream_bytes(bytes);
        }
        if self.pending.len().saturating_add(bytes.len()) > 256 * 1024 {
            return Err(Error::http(502, "WorkSwarm 持续返回空事件，没有有效回答"));
        }
        self.pending.extend_from_slice(bytes);
        if useful {
            sdk::stream_head(200)?;
            self.started = true;
            sdk::stream_bytes(&self.pending)?;
            self.pending.clear();
        }
        Ok(())
    }

    fn event(&mut self, raw: &str) -> Result<()> {
        if self.done {
            return Ok(());
        }
        if raw.trim() == "[DONE]" {
            if !self.finish {
                return Err(Error::http(502, "WorkSwarm 流提前结束，缺少 finish_reason"));
            }
            self.emit(b"data: [DONE]\n\n", true)?;
            self.done = true;
            return Ok(());
        }
        let value: Value = serde_json::from_str(raw)
            .map_err(|_| Error::http(502, "WorkSwarm 流事件不是有效 JSON"))?;
        if value.get("error").is_some_and(|e| !e.is_null()) {
            return Err(http_error(200, &value));
        }
        let mut useful = false;
        if let Some(choices) = value["choices"].as_array() {
            for choice in choices {
                if choice["finish_reason"].as_str().is_some_and(|r| !r.is_empty()) {
                    self.finish = true;
                    useful = true;
                }
                for key in ["content", "reasoning_content", "reasoning"] {
                    if choice["delta"][key].as_str().is_some_and(|t| !t.is_empty()) {
                        useful = true;
                    }
                }
                if choice["delta"]["tool_calls"].as_array().is_some_and(|c| !c.is_empty()) {
                    useful = true;
                }
            }
        }
        if value.get("usage").is_some_and(|u| !u.is_null()) {
            tpm_record(usage_tokens(&value));
            if self.finish {
                useful = true;
            }
        }
        self.emit(format!("data: {raw}\n\n").as_bytes(), useful)
    }

    fn fail(&self, error: &Error) -> Result<()> {
        if self.started {
            sdk::stream_event(&error_event(error))?;
        }
        Ok(())
    }
}

/// 上游偶尔忽略 stream=true 返回整份 JSON 时，合成等价 SSE，不丢回答。
fn relay_json(v: Value) -> Result<()> {
    if v.get("error").is_some_and(|e| !e.is_null()) {
        return Err(http_error(502, &v));
    }
    let choice = &v["choices"][0];
    let message = &choice["message"];
    sdk::stream_head(200)?;
    let base = json!({
        "id": v["id"].as_str().unwrap_or("chatcmpl-workswarm"),
        "object": "chat.completion.chunk",
        "created": v["created"], "model": v["model"]
    });
    let mut first = base.clone();
    first["choices"] = json!([{ "index": 0,
        "delta": { "role": "assistant", "content": message["content"].as_str().unwrap_or("") },
        "finish_reason": null }]);
    sdk::stream_event(&first)?;
    let mut last = base;
    last["choices"] = json!([{ "index": 0, "delta": {},
        "finish_reason": choice["finish_reason"].as_str().unwrap_or("stop") }]);
    sdk::stream_event(&last)?;
    sdk::stream_bytes(b"data: [DONE]\n\n")?;
    tpm_record(usage_tokens(&v));
    Ok(())
}

// ---------------------------------------------------------------- 每分钟 token 限流
//
// 上游 WorkSwarm 的硬限制是 400 万 token/分钟。插件按账号独立记账，
// 本分钟用满 400 万后，下一次请求在发出前直接 429，宿主按 rate_limit 规则
// 冷却该账号并切到其他可用账号（不设 UI，无配置项）。

const TPM_KEY: &str = "workswarm-tpm-v1";
const TPM_WINDOW_MS: i64 = 60_000;
const TPM_DEFAULT: u64 = 4_000_000;

fn tpm_limit() -> u64 {
    TPM_DEFAULT
}

fn tpm_minute() -> i64 {
    sdk::now() / TPM_WINDOW_MS
}

/// 计数固定挂在账号作用域：宿主收到 429 会冷却并切到其他账号，各自计数互不影响。
fn tpm_used() -> u64 {
    let value = state::get(Scope::Account, TPM_KEY, 1).map(|s| s.value).unwrap_or(Value::Null);
    if value["minute"].as_i64().unwrap_or(-1) != tpm_minute() {
        return 0;
    }
    value["tokens"].as_u64().unwrap_or(0)
}

/// 发出上游请求之前判定：本分钟额度已用尽就不再花钱，直接 429 让宿主切号。
fn tpm_guard() -> Result<()> {
    let limit = tpm_limit();
    if limit == 0 {
        return Ok(());
    }
    let used = tpm_used();
    if used >= limit {
        return Err(Error::http(
            429,
            format!("WorkSwarm 每分钟 token 限额已用尽（{used}/{limit} tokens），本分钟暂停该账号，自动切换到其他可用账号"),
        )
        .with_code("workswarm_tpm_limit"));
    }
    Ok(())
}

fn tpm_record(tokens: u64) {
    if tokens == 0 || tpm_limit() == 0 {
        return;
    }
    let scope = Scope::Account;
    let minute = tpm_minute();
    for _ in 0..3 {
        let snapshot = match state::get(scope, TPM_KEY, 1) {
            Ok(s) => s,
            Err(_) => return,
        };
        let base = if snapshot.value["minute"].as_i64().unwrap_or(-1) == minute {
            snapshot.value["tokens"].as_u64().unwrap_or(0)
        } else {
            0
        };
        let value = json!({ "minute": minute, "tokens": base.saturating_add(tokens) });
        match state::compare_exchange(scope, TPM_KEY, 1, snapshot.revision, value, 120_000) {
            Ok(true) => return,
            Ok(false) => continue,
            Err(_) => return,
        }
    }
}

fn usage_tokens(value: &Value) -> u64 {
    let usage = &value["usage"];
    if usage.is_null() {
        return 0;
    }
    usage["total_tokens"].as_u64().unwrap_or_else(|| {
        usage["prompt_tokens"].as_u64().unwrap_or(0) + usage["completion_tokens"].as_u64().unwrap_or(0)
    })
}

fn conversation(params: &mut Value) -> Result<()> {
    tpm_guard()?;
    let token = ensure(false)?;
    let secret = sdk::account()?["secret"].clone();
    let g = gateway_from_secret(&secret);
    let protected = vec![
        token.clone(),
        secret["refreshToken"].as_str().unwrap_or("").to_string(),
    ];
    let mut body = sdk::take_body(params).unwrap_or_else(|| json!({}));
    body["stream"] = json!(true);
    // 让上游在流末尾补一帧 usage（completion_tokens），宿主据此算平均 tokens/s。
    // 只改请求体参数，不动请求头指纹；桌面端不发该参数，故默认流里没有 usage。
    if body.get("stream_options").is_none_or(Value::is_null) {
        body["stream_options"] = json!({ "include_usage": true });
    } else if let Some(options) = body["stream_options"].as_object_mut() {
        options.insert("include_usage".into(), json!(true));
    }
    let url = format!("{}/chat/completions", join_url(&g.base, &g.invoke_path));
    let headers = sdk_headers(&token);
    let mut response = http::open_timeout("POST", &url, headers, Some(&body), 600_000)
        .map_err(|e| redact(e, &protected))?;
    if !(200..300).contains(&response.status) {
        let status = response.status;
        let bytes = response.bytes(1024 * 1024).unwrap_or_default();
        let v: Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        return Err(redact(http_error(status, &v), &protected));
    }
    let content_type = response.headers["content-type"].as_str().unwrap_or("").to_ascii_lowercase();
    if content_type.contains("text/html") {
        return Err(Error::http(502, "WorkSwarm 返回了网页而不是模型回答").with_code("protocol_error"));
    }
    if content_type.contains("application/json") {
        let headers = response.headers.clone();
        let bytes = response.bytes(4 * 1024 * 1024).map_err(|e| redact(e, &protected))?;
        let bytes = decode_bytes(&headers, bytes).map_err(|e| redact(e, &protected))?;
        let v: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Error::http(502, "WorkSwarm 上游响应不是有效 JSON"))?;
        return relay_json(v).map_err(|e| redact(e, &protected));
    }
    let mut output = Output::default();
    let mut decoder = SseDecoder::default();
    let mut total = 0usize;
    let enc = response.headers["content-encoding"].as_str().unwrap_or("").to_ascii_lowercase();
    let mut body = BodyStream::new(&enc);
    let mut chunk_out = [0u8; 64 * 1024];
    let result = (|| -> Result<()> {
        loop {
            // 先拉出当前已可解码的字节；WouldBlock 表示要去网络再取一段。
            loop {
                match body.pull(&mut chunk_out) {
                    Ok(0) => {
                        if output.done {
                            return Ok(());
                        }
                        return Err(Error::http(502, "WorkSwarm 上游流提前中断，没有完整结束标记")
                            .with_code("workswarm_stream_incomplete"));
                    }
                    Ok(n) => {
                        total = total.saturating_add(n);
                        if total > MAX_STREAM_BYTES {
                            return Err(Error::http(502, "WorkSwarm 单次回答超过 64 MiB 限制"));
                        }
                        for raw in decoder.push(&chunk_out[..n])? {
                            output.event(&raw)?;
                            if output.done {
                                return Ok(());
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => return Err(Error::http(502, format!("WorkSwarm 响应解码失败：{e}"))),
                }
            }
            match response.read().map_err(|e| redact(e, &protected))? {
                Some(bytes) => body.feed().push(&bytes),
                None => body.feed().eof = true,
            }
        }
    })();
    match result {
        Ok(()) => Ok(()),
        Err(mut error) => {
            error = redact(error, &protected);
            if error.status.is_none() {
                error.status = Some(502);
            }
            if output.started && !output.done {
                let _ = output.fail(&error);
            }
            Err(error)
        }
    }
}

// ---------------------------------------------------------------- web login（华为账号 OAuth2 + PKCE）
// 与桌面端远程模式同一机制：浏览器打开华为 authorize 页，回调落在官方 ECS
// （redirect_uri 必须与 AGC 登记逐字一致，不能用本机随机端口），插件用
// state + claim_token 轮询 claim 认领授权码，再换 token。全程只访问 aigw 域名。

const OAUTH_KEY: &str = "workswarm.oauth";
const OAUTH_TTL_MS: i64 = 10 * 60 * 1000;
const AUTHORIZE_URL: &str = "https://oauth-login.cloud.huawei.com/oauth2/v3/authorize";
const CLAIM_SALT: &str = "jiuwen-account-kit-claim:";

fn random_b64url(len: usize) -> Result<String> {
    let raw = sdk::host("random.bytes", json!({ "length": len }))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.as_str().unwrap_or(""))
        .map_err(|_| Error::http(503, "主程序随机数据无效"))?;
    if bytes.len() != len {
        return Err(Error::http(503, "主程序随机数据长度无效"));
    }
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn claim_fingerprint(claim_token: &str) -> String {
    Sha256::digest(format!("{CLAIM_SALT}{claim_token}").as_bytes())
        .iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn oauth_replace(snapshot: &Snapshot, value: Value, ttl_ms: i64) -> Result<()> {
    if !state::compare_exchange(Scope::Login, OAUTH_KEY, 1, snapshot.revision, value, ttl_ms)? {
        return Err(Error::http(409, "登录状态已变化，请重新发起").with_code("account_changed"));
    }
    Ok(())
}

fn oauth_active(snapshot: &Snapshot, now: i64) -> bool {
    let created = snapshot.value["created_at"].as_i64().unwrap_or(0);
    snapshot.compatible && created > 0 && (0..OAUTH_TTL_MS).contains(&now.saturating_sub(created))
        && matches!(snapshot.value["phase"].as_str(), Some("pending" | "exchanging"))
}

fn login_flow(params: &Value) -> Result<String> {
    params["flow"].as_str()
        .filter(|f| !f.is_empty() && f.len() <= 256
            && f.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)))
        .map(str::to_string)
        .ok_or_else(|| Error::http(503, "主程序未提供有效登录流程"))
}

fn gateway_json(g: &Gateway) -> Value {
    json!({ "baseUrl": g.base, "modelsPath": g.models_path, "quotaPath": g.quota_path,
        "invokePath": g.invoke_path, "clientId": g.client_id, "exchangeUrl": g.exchange_url,
        "callbackUrl": g.callback_url })
}

fn login_start(params: &Value) -> Result<Value> {
    if let Some(hint) = params["method"].as_str() {
        if hint != "browser" {
            return Err(Error::http(400, "WorkSwarm 网页登录方式无效"));
        }
    }
    let flow = login_flow(params)?;
    let payload = &params["payload"];
    if payload.get("methodIndex").is_some_and(|i| i.as_u64() != Some(1)) {
        return Err(Error::http(400, "凭据导入请通过账号表单提交"));
    }
    let name: String = payload["inputs"]["name"].as_str().unwrap_or("").trim()
        .chars().filter(|c| !c.is_control()).take(100).collect();
    let locale = payload["locale"].as_str().unwrap_or("zh-CN").to_string();
    let g = fetch_gateway();
    if g.callback_url.is_empty() {
        return Err(Error::http(503, "官方配置未下发网页登录回调，请用粘贴 refresh_token 方式"));
    }
    let snapshot = state::get(Scope::Login, OAUTH_KEY, 1)?;
    if !snapshot.compatible || !snapshot.value.is_null() {
        return Err(Error::http(409, "已有进行中的登录，请先完成或取消"));
    }
    let verifier = random_b64url(32)?;
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let claim_token = random_b64url(32)?;
    let oauth_state = format!("{}.{}", random_b64url(24)?, claim_fingerprint(&claim_token));
    oauth_replace(&snapshot, json!({
        "phase": "pending", "created_at": sdk::now(), "flow": flow, "state": oauth_state,
        "verifier": verifier, "claim_token": claim_token, "gateway": gateway_json(&g),
        "name": name, "locale": locale
    }), OAUTH_TTL_MS)?;
    let url = format!(
        "{AUTHORIZE_URL}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256&access_type=offline",
        form_encode(&g.client_id), form_encode(&g.callback_url), form_encode(&g.scope),
        form_encode(&oauth_state), form_encode(&challenge)
    );
    Ok(json!({
        "flow": flow, "url": url, "poll_interval_ms": 2000,
        "instructions": "在浏览器完成华为账号授权后自动添加账号；远程面板可粘贴授权后的回调地址。",
        "external_browser": false, "allowed_hosts": [],
        "login_ui": { "browserMode": "choice", "manualCallback": true, "callbackInput": "url",
            "captureCallback": false, "cookieCapture": null, "loopbackTargets": [] }
    }))
}

/// 拿到授权码后：换 token → 组账号 → 清状态（CAS 防重复换码与迟到账号）。
fn finish_oauth(snapshot: &Snapshot, code: String) -> Result<Value> {
    let g = gateway_from_secret(&snapshot.value["gateway"]);
    let verifier = snapshot.value["verifier"].as_str().unwrap_or("").to_string();
    let attempt = random_b64url(16)?;
    let created = snapshot.value["created_at"].as_i64().unwrap_or(0);
    oauth_replace(snapshot, json!({
        "phase": "exchanging", "created_at": created, "attempt": attempt,
        "flow": snapshot.value["flow"], "name": snapshot.value["name"], "locale": snapshot.value["locale"]
    }), (created + OAUTH_TTL_MS - sdk::now()).max(1000))?;
    let result = (|| -> Result<Value> {
        let (id_token, refresh) = exchange_code(&g, &code, &verifier, &g.callback_url)
            .map_err(|e| redact(e, &[code.clone(), verifier.clone()]))?;
        if refresh.is_empty() {
            return Err(Error::http(502, "授权未返回 refresh_token，无法自动续期，请重新登录"));
        }
        let secret = build_secret(&g, &id_token, &refresh);
        if secret["userId"].as_str().unwrap_or("").is_empty() {
            return Err(Error::http(502, "id_token 缺少 openid，无法识别账号"));
        }
        let mut public = view(&secret);
        let note = snapshot.value["name"].as_str().unwrap_or("");
        if !note.is_empty() {
            public["name"] = json!(note);
        }
        Ok(json!({ "identity": identity(&secret)?, "public": public, "secret": secret, "desktop": false }))
    })();
    let current = state::get(Scope::Login, OAUTH_KEY, 1)?;
    if !oauth_active(&current, sdk::now()) || current.value["phase"] != "exchanging"
        || current.value["attempt"] != attempt {
        return Err(Error::http(409, "登录已取消或过期，未保存迟到的账号"));
    }
    oauth_replace(&current, Value::Null, 1000)?;
    match result {
        Ok(account) => Ok(sdk::login::done(account)),
        Err(e) => Ok(json!({ "state": "failed", "message": e.message })),
    }
}

fn login_poll(params: &Value) -> Result<Value> {
    let flow = login_flow(params)?;
    let snapshot = state::get(Scope::Login, OAUTH_KEY, 1)?;
    if !oauth_active(&snapshot, sdk::now()) || snapshot.value["flow"] != flow {
        let _ = oauth_replace(&snapshot, Value::Null, 1000);
        return Ok(json!({ "state": "failed", "message": "登录已过期或取消，请重新发起" }));
    }
    if snapshot.value["phase"] == "exchanging" {
        return Ok(json!({ "state": "pending" }));
    }
    let g = gateway_from_secret(&snapshot.value["gateway"]);
    let claim_url = effective_claim_url(&g);
    let form = format!(
        "state={}&claim_token={}",
        form_encode(snapshot.value["state"].as_str().unwrap_or("")),
        form_encode(snapshot.value["claim_token"].as_str().unwrap_or(""))
    );
    let resp = match http::open_raw_timeout(
        "POST", &claim_url,
        requests_headers(None, Some("application/x-www-form-urlencoded"), "*/*"),
        Some(form.as_bytes()), 15_000,
    ) {
        Ok(r) => r,
        Err(_) => return Ok(json!({ "state": "pending" })),
    };
    let status = resp.status;
    // 202=等待授权；429/5xx/网络抖动=下次再试（与桌面端一致）。
    if status == 202 || status == 429 || status >= 500 {
        return Ok(json!({ "state": "pending" }));
    }
    let bytes = resp.bytes(256 * 1024).unwrap_or_default();
    // 非 JSON（网关错误页等）与桌面端一致：下次轮询再试，不判死。
    let v: Value = match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) if v.is_object() => v,
        _ => return Ok(json!({ "state": "pending" })),
    };
    if status == 200 {
        if let Some(code) = v["code"].as_str().filter(|c| !c.is_empty()) {
            return finish_oauth(&snapshot, code.to_string());
        }
        let error = v["error"].as_str().unwrap_or("");
        if error == "access_denied" {
            let _ = oauth_replace(&snapshot, Value::Null, 1000);
            return Ok(json!({ "state": "failed", "message": "已取消华为账号授权" }));
        }
        if !error.is_empty() {
            let _ = oauth_replace(&snapshot, Value::Null, 1000);
            return Ok(json!({ "state": "failed", "message": format!("华为账号授权失败：{error}") }));
        }
        return Ok(json!({ "state": "pending" }));
    }
    let _ = oauth_replace(&snapshot, Value::Null, 1000);
    Ok(json!({ "state": "failed", "message": "登录请求无效或已过期，请重新发起" }))
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' => { out.push(b' '); i += 1; }
            b => { out.push(b); i += 1; }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 远程面板兜底：用户粘贴浏览器里授权后的 ECS 回调地址，直接取 code 兑换。
fn login_callback(params: &Value) -> Result<Value> {
    let flow = login_flow(params)?;
    let snapshot = state::get(Scope::Login, OAUTH_KEY, 1)?;
    if !oauth_active(&snapshot, sdk::now()) || snapshot.value["flow"] != flow {
        let _ = oauth_replace(&snapshot, Value::Null, 1000);
        return Ok(json!({ "state": "failed", "message": "登录已过期或取消，请重新发起" }));
    }
    if snapshot.value["phase"] != "pending" {
        return Err(Error::http(409, "授权正在处理，请勿重复提交"));
    }
    let g = gateway_from_secret(&snapshot.value["gateway"]);
    let raw = params["url"].as_str().unwrap_or("");
    let rest = raw.strip_prefix(g.callback_url.trim_end_matches('/')).unwrap_or("");
    if !rest.starts_with('?') {
        return Ok(json!({ "state": "pending", "retryable": true, "hint": "回调地址不属于本次登录" }));
    }
    let mut code = String::new();
    let mut state_ok = false;
    let mut denied = false;
    for pair in rest[1..].split('&') {
        let (key, val) = pair.split_once('=').unwrap_or((pair, ""));
        let val = percent_decode(val);
        match key {
            "code" => code = val,
            "state" => state_ok = val == snapshot.value["state"].as_str().unwrap_or(""),
            "error" => denied = val == "access_denied",
            _ => {}
        }
    }
    if denied {
        let _ = oauth_replace(&snapshot, Value::Null, 1000);
        return Ok(json!({ "state": "failed", "message": "已取消华为账号授权" }));
    }
    if !state_ok || code.is_empty() {
        return Ok(json!({ "state": "pending", "retryable": true, "hint": "回调与本次授权不匹配" }));
    }
    finish_oauth(&snapshot, code)
}

fn login_cancel(params: &Value) -> Result<Value> {
    let _ = login_flow(params)?;
    let snapshot = state::get(Scope::Login, OAUTH_KEY, 1)?;
    let _ = oauth_replace(&snapshot, Value::Null, 1000);
    Ok(Value::Null)
}

// ---------------------------------------------------------------- dispatch

fn handle(method: &str, mut params: Value) -> Result<Value> {
    match method {
        "init" => Ok(json!([metadata()])),
        "ping" => Ok(json!(true)),
        "provider.info" => Ok(metadata()),
        "admin.action" if params["action"] == "auth.methods" => Ok(auth_methods(
            params["payload"]["locale"].as_str().unwrap_or("zh-CN"))),
        "admin.action" if params["action"] == "quota.sources" => Ok(json!([])),
        "account.normalize" => normalize(&params),
        "account.view" => Ok(view(&params["secret"])),
        "account.identity" => Ok(json!({ "id": identity(&params["secret"])? })),
        "login.start" => login_start(&params),
        "login.poll" => login_poll(&params),
        "login.callback" => login_callback(&params),
        "login.cancel" => login_cancel(&params),
        "token.ensure" => Ok(json!(ensure(false)?)),
        "token.refresh" => Ok(json!(ensure(true)?)),
        "token.expiring" => Ok(json!(expiring(&params))),
        "models.list" => models_list(),
        "models.refresh" => models_refresh(),
        "usage.query" => usage_query(),
        "conversation" => {
            conversation(&mut params)?;
            Ok(Value::Null)
        }
        "classify" => Ok(classify(
            params["status"].as_u64().and_then(|n| u16::try_from(n).ok()).unwrap_or(502),
            &params["body"],
        )),
        "is_error_response" => Ok(json!(
            params["status"].as_u64().unwrap_or(502) >= 400
                || params["body"].get("error").is_some_and(|e| !e.is_null())
        )),
        "error.policy" => Ok(json!({ "stop": false })),
        "retry.decision" => Ok(json!({ "action": "default" })),
        "retry_advice" => Ok(Value::Null),
        "cooldown_models" => Ok(json!({ "models": [] })),
        "reasoning_patch" => Ok(json!({ "action": "skip", "reason": "保留 WorkSwarm 上游的思考参数与历史思考块" })),
        "images.capabilities" => Ok(json!({ "generation": false, "editing": false })),
        _ => Err(Error::unsupported()),
    }
}