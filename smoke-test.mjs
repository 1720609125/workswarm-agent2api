// smoke-test.mjs — 在没有 Agent2API 客户端的情况下端到端验证插件 WASM。
// 用 Node 模拟宿主 ABI（agent2api.call/read），HTTP 走系统 curl.exe 同步转发，
// 账号/时钟/锁/目录/流式输出都在内存里模拟。真实调用 aigw.openjiuwen.com。
// 用法：node smoke-test.mjs [workswarm.wasm 路径]
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { spawnSync } from 'node:child_process';

const wasmPath = process.argv[2] || path.join(import.meta.dirname, 'dist', 'workswarm.wasm');
const authDir = path.join(os.homedir(), '.jiuwenswarm', 'auth');
const b64url = (s) => Buffer.from(s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - s.length % 4) % 4), 'base64');
const mask = (t) => (t && t.length > 10 ? '…' + t.slice(-6) : '***');

// ---- 从桌面端解密 refresh_token ----
const key = b64url(fs.readFileSync(path.join(authDir, '.install_key'), 'utf8').trim());
const archive = JSON.parse(fs.readFileSync(path.join(authDir, 'sessions.json'), 'utf8'));
const env = JSON.parse(archive.payload);
const dec = crypto.createDecipheriv('aes-256-gcm', key, b64url(env.iv));
dec.setAuthTag(b64url(env.tag));
const sessions = JSON.parse(Buffer.concat([dec.update(b64url(env.data)), dec.final()]).toString('utf8'));
const session = sessions.sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0))[0];
const refreshToken = session.credential.refresh_token;
console.log('[cred] 桌面账号:', session.user_name, 'refresh_token', mask(refreshToken));

// ---- 宿主状态 ----
let account = null;
let catalog = {};
const streams = new Map();
const output = { head: null, chunks: [], events: [] };
let httpSeq = 0;
const stateStore = new Map();
// 插件写死：上游 WorkSwarm 硬限 400 万 token/分钟
const TPM_LIMIT = 4000000;
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'a2a-smoke-'));

function curl(method, url, headers, bodyBuf, timeoutMs) {
  const id = 'http-' + (++httpSeq);
  const hdrFile = path.join(tmp, id + '.hdr'), bodyFile = path.join(tmp, id + '.body');
  // 故意不用 --compressed：真实宿主（Agent2API）原样透传 gzip 字节，
  // 这里保持一致，验证插件自己的 Content-Encoding 解码。
  const args = ['-sS', '-X', method, url, '--max-time', String(Math.max(5, Math.ceil((timeoutMs || 30000) / 1000))), '-D', hdrFile, '-o', bodyFile];
  for (const [k, v] of Object.entries(headers || {})) args.push('-H', `${k}: ${v}`);
  if (bodyBuf && bodyBuf.length) {
    const reqFile = path.join(tmp, id + '.req');
    fs.writeFileSync(reqFile, bodyBuf);
    args.push('--data-binary', '@' + reqFile);
  }
  const r = spawnSync('curl.exe', args, { timeout: (timeoutMs || 30000) + 10000 });
  if (r.error) throw new Error('curl 失败: ' + r.error.message);
  const hdrText = fs.existsSync(hdrFile) ? fs.readFileSync(hdrFile, 'utf8') : '';
  const blocks = hdrText.split(/\r?\n\r?\n/).filter((b) => /^HTTP\//.test(b));
  const last = blocks[blocks.length - 1] || 'HTTP/1.1 502 Bad Gateway';
  const lines = last.split(/\r?\n/);
  const status = parseInt(lines[0].split(' ')[1], 10) || 502;
  const hdrs = {};
  for (const line of lines.slice(1)) {
    const i = line.indexOf(':');
    if (i > 0) hdrs[line.slice(0, i).trim().toLowerCase()] = line.slice(i + 1).trim();
  }
  const body = fs.existsSync(bodyFile) ? fs.readFileSync(bodyFile) : Buffer.alloc(0);
  streams.set(id, { body, offset: 0 });
  return { status, headers: hdrs, id };
}

function hostDispatch(method, params) {
  switch (method) {
    case 'clock.now': return Date.now();
    case 'account.get':
      if (!account) throw { message: '没有选中账号', code: 'no_account' };
      return account;
    case 'account.update': {
      const ok = JSON.stringify(params.expect) === JSON.stringify(account.secret);
      if (ok) { account.secret = params.secret; account.public = params.public; }
      return { updated: ok };
    }
    case 'catalog.get': return catalog;
    case 'lock.acquire': return 'lock-1';
    case 'lock.release': return {};
    case 'http.open': {
      const body = params.body ? Buffer.from(params.body, 'base64') : null;
      return curl(params.method, params.url, params.headers, body, params.timeout_ms);
    }
    case 'http.read': {
      const s = streams.get(params.id);
      if (!s) throw { message: '未知 http 句柄' };
      if (s.offset >= s.body.length) return { done: true };
      const chunk = s.body.subarray(s.offset, s.offset + 65536);
      s.offset += chunk.length;
      return { done: false, data: chunk.toString('base64') };
    }
    case 'http.close': streams.delete(params.id); return {};
    case 'stream.head': output.head = params; return {};
    case 'stream.chunk': output.chunks.push(Buffer.from(params.data, 'base64')); return {};
    case 'stream.event': output.events.push(params); return {};
    case 'resource.create': throw { message: '资源通道不可用', code: 'forbidden' };
    case 'random.bytes': return crypto.randomBytes(params.length).toString('base64');
    case 'account.get': return account ? JSON.parse(JSON.stringify(account)) : {};
    case 'state.get': {
      const e = stateStore.get(`${params.scope}:${params.key}`);
      return { revision: e?.revision || 0, schema: params.schema || 1, value: e?.value ?? null, compatible: true };
    }
    case 'state.compare_exchange': {
      const k = `${params.scope}:${params.key}`;
      const rev = stateStore.get(k)?.revision || 0;
      if (rev !== params.revision) return { updated: false };
      stateStore.set(k, { revision: rev + 1, value: params.value });
      return { updated: true };
    }
    default:
      console.log('[host] 未模拟的方法:', method);
      return {};
  }
}

// ---- 实例化 WASM ----
const wasmBytes = fs.readFileSync(wasmPath);
let instance, pending = null;
const imports = {
  agent2api: {
    call(ptr, len) {
      const req = JSON.parse(Buffer.from(instance.exports.memory.buffer, ptr, len).toString('utf8'));
      let reply;
      try { reply = { result: hostDispatch(req.method, req.params) }; }
      catch (e) { reply = { error: typeof e === 'object' && e.message ? e : { message: String(e) } }; }
      pending = Buffer.from(JSON.stringify(reply));
      return pending.length;
    },
    read(ptr, cap) {
      new Uint8Array(instance.exports.memory.buffer, ptr, cap).set(pending.subarray(0, cap));
      return pending.length;
    },
  },
};
const mod = await WebAssembly.instantiate(wasmBytes, imports);
instance = mod.instance;
console.log('[wasm] ABI 版本:', instance.exports.a2a_abi_version(), '消息上限:', instance.exports.a2a_message_limit());

function callPlugin(method, params) {
  const bytes = Buffer.from(JSON.stringify({ method, params }));
  const ptr = instance.exports.a2a_alloc(bytes.length);
  new Uint8Array(instance.exports.memory.buffer, ptr, bytes.length).set(bytes);
  const ret = instance.exports.a2a_call(ptr, bytes.length); // i64 → BigInt
  const len = Number(ret >> 32n), outPtr = Number(ret & 0xffffffffn);
  const reply = JSON.parse(Buffer.from(instance.exports.memory.buffer, outPtr, len).toString('utf8'));
  if (reply.error) throw new Error(`[${method}] ${reply.error.message} (${reply.error.code || '-'})`);
  return reply.result;
}

// ---- 测试序列 ----
const info = callPlugin('init', {})[0];
console.log('[init] provider:', info.id, '| 能力:', JSON.stringify(info.capabilities));
console.log('[init] 元数据键:', Object.keys(info).join(','));
if (info.settings_schema) throw new Error('0.1.0 不应再暴露插件设置项');
if (!info.error_rules?.some((r) => r.id === 'rate_limit' && r.action === 'switch_account')) {
  throw new Error('rate_limit 规则未声明 switch_account');
}
console.log('[rules] rate_limit →', info.error_rules.find((r) => r.id === 'rate_limit').action);
// 宿主握手校验：网页登录必须是 kind=browser + button（官方示例统一形状）
if (info.login_methods?.[0]?.kind !== 'browser' || !info.login_methods[0].button) throw new Error('login_methods 形状不符合宿主校验');
console.log('[ping]', callPlugin('ping', {}));

const normalized = callPlugin('account.normalize', {
  source: { kind: 'manual', payload: { methodIndex: 0, refreshToken } }, name: '',
});
console.log('[normalize] identity:', normalized.identity, '| 展示名:', normalized.public.name);
account = {
  id: 'acc-smoke-1', provider: 'workswarm', identity: normalized.identity, secret: normalized.secret,
  name: normalized.public.name,
};

const ensured = callPlugin('token.ensure', {});
console.log('[ensure] id_token:', mask(ensured), '| 过期时间:', new Date(normalized.secret.expiresAt).toLocaleString());

const refreshed = callPlugin('models.refresh', {});
catalog = { models: refreshed.models, meta: refreshed.meta };
console.log('[models] raw:', JSON.stringify(refreshed).slice(0, 600));
console.log('[models] refreshed:', refreshed.refreshed, 'count:', refreshed.count, '→', (refreshed.models || []).map((m) => m.id).join(', '));

const usage = callPlugin('usage.query', {});
const w = usage.windows[0];
console.log('[usage] plan:', usage.plan, '| 窗口:', w.label, '| 上限:', w.limit, w.unit, '| 已用:', w.amount, '| 重置:', new Date(w.resetsAt).toLocaleString());
console.log('[usage] totalLeft（限制器取值）:', usage.totalLeft, '| remaining:', w.remaining);
if (usage.totalLeft === undefined) throw new Error('缺少 totalLeft：宿主限制器取不到余额');

console.log('[expiring]', callPlugin('token.expiring', {}));

output.head = null; output.chunks = []; output.events = [];
let quotaOut = false;
try {
  callPlugin('conversation', { body: { model: 'GLM-5.3', messages: [{ role: 'user', content: '只回复两个字：收到' }], max_tokens: 200 } });
} catch (e) {
  if (!/quota_exhausted|Budget has been exceeded|额度/.test(e.message)) throw e;
  quotaOut = true;
  console.log('[chat] 上游额度已耗尽，跳过真实对话断言:', e.message.slice(0, 120));
}
const sse = Buffer.concat(output.chunks).toString('utf8');
let content = '', finish = null, done = false, usageFrame = null;
for (const line of sse.split('\n')) {
  if (!line.startsWith('data:')) continue;
  const data = line.slice(5).trim();
  if (data === '[DONE]') { done = true; continue; }
  const v = JSON.parse(data);
  for (const c of v.choices || []) {
    if (c.delta?.content) content += c.delta.content;
    if (c.finish_reason) finish = c.finish_reason;
  }
  if (v.usage) usageFrame = v.usage;
}
if (!quotaOut) {
  console.log('[chat] head:', output.head?.status, '| finish_reason:', finish, '| [DONE]:', done, '| 内容:', JSON.stringify(content));
  console.log('[chat] usage 帧:', usageFrame ? `prompt=${usageFrame.prompt_tokens} completion=${usageFrame.completion_tokens}（宿主可据此算 tokens/s）` : '无（tokens/s 会显示 —）');
}

const cls = callPlugin('classify', { status: 402, body: { error: { message: 'Budget has been exceeded' } } });
console.log('[classify 402]', cls.kind, cls.status);

// ---- 每分钟 token 限流：先看记账，再把本分钟用量灌到上限之上验证拦截 ----
const tpmSnap = stateStore.get('account:workswarm-tpm-v1');
console.log('[tpm] 计时器:', JSON.stringify(tpmSnap?.value ?? null));
if (usageFrame && (!tpmSnap || !(tpmSnap.value.tokens > 0))) throw new Error('usage 记账未生效');const minute = Math.floor(Date.now() / 60000);
console.log('[tpm] 固定上限:', TPM_LIMIT, '| 上游硬限 400 万/分钟');
stateStore.set('account:workswarm-tpm-v1', { revision: 2, value: { minute, tokens: TPM_LIMIT + 1 } });
const seqBefore = httpSeq;
let blocked = null;
try {
  callPlugin('conversation', { body: { model: 'GLM-5.3', messages: [{ role: 'user', content: 'hi' }], max_tokens: 8 } });
} catch (e) { blocked = e.message; }
if (!blocked || !/限额已用尽/.test(blocked)) throw new Error('限流未生效：' + blocked);
if (httpSeq !== seqBefore) throw new Error('限流拦截后仍向上游发起了请求');
console.log('[tpm] 拦截 ✔ 未发上游 |', blocked.slice(0, 90));
stateStore.delete('account:workswarm-tpm-v1');
const methods = callPlugin('admin.action', { action: 'auth.methods', provider: 'workswarm', payload: { locale: 'zh-CN' } });
console.log('[auth.methods]', methods.methods.map((m) => `${m.methodIndex}:${m.type}:${m.label}`).join(' | '));

// ---- 网页登录（回调认领）机制测试：真实浏览器授权无法自动化，这里验证协议形状 ----
const start = callPlugin('login.start', { flow: 'smokeflow1', method: 'browser', payload: { locale: 'zh-CN', methodIndex: 1, inputs: {} } });
const authUrl = new URL(start.url);
if (authUrl.host !== 'oauth-login.cloud.huawei.com') throw new Error('authorize 地址不对');
for (const p of ['response_type', 'client_id', 'redirect_uri', 'scope', 'state', 'code_challenge', 'code_challenge_method', 'access_type']) {
  if (!authUrl.searchParams.get(p)) throw new Error('authorize 缺少参数 ' + p);
}
if (authUrl.searchParams.get('redirect_uri') !== 'https://aigw.openjiuwen.com/account-kit/callback') throw new Error('redirect_uri 不是官方 ECS 回调');
if (authUrl.searchParams.get('code_challenge_method') !== 'S256' || authUrl.searchParams.get('access_type') !== 'offline') throw new Error('PKCE/offline 参数不对');
console.log('[login.start] authorize:', authUrl.host, '| state:', authUrl.searchParams.get('state').slice(0, 12) + '…', '| 轮询:', start.poll_interval_ms, 'ms');
const poll = callPlugin('login.poll', { flow: 'smokeflow1' });
console.log('[login.poll] 未授权时:', poll.state, poll.message ? `(${poll.message})` : '');
callPlugin('login.cancel', { flow: 'smokeflow1' });
console.log('[login.cancel] ok');

if (!quotaOut && (!done || !finish || !content)) throw new Error('对话流未完整结束');
console.log(quotaOut
  ? '\n全部通过 ✔（上游额度已耗尽，跳过真实对话断言）  插件可在 Agent2API 中导入使用。'
  : '\n全部通过 ✔  插件可在 Agent2API 中导入使用。');
fs.rmSync(tmp, { recursive: true, force: true });

