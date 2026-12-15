// test-credential-import.mjs — 离线验证「导入凭据文件」登录方式（WorkSwarm）
// 用法：node test-credential-import.mjs
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';

const wasmBytes = fs.readFileSync(path.join('dist', 'workswarm.wasm'));

const account = { id: 'acc-test', provider: 'workswarm', identity: '', name: '测试账号', public: {}, secret: {} };
const stateStore = new Map();
const streams = new Map();
let httpSeq = 0;
const seenUrls = [];
let exchangeCalls = 0;
let lastExchangeBody = '';

const b64url = (obj) => Buffer.from(JSON.stringify(obj)).toString('base64url');
const idToken = [b64url({ alg: 'none', typ: 'JWT' }),
  b64url({ openid: 'u-777', display_name: '阿杜', exp: Math.floor(Date.now() / 1000) + 3600 }),
  'sig'].join('.');

function hostDispatch(method, params) {
  switch (method) {
    case 'clock.now': return Date.now();
    case 'account.get': return account;
    case 'account.update': account.secret = params.secret; account.public = params.public; return { updated: true };
    case 'catalog.get': return {};
    case 'lock.acquire': return 'lock-1';
    case 'lock.release': return {};
    case 'random.bytes': return crypto.randomBytes(params.length).toString('base64');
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
    case 'http.open': {
      const url = String(params.url || '');
      seenUrls.push(url);
      let body; let status = 200; const headers = { 'content-type': 'application/json' };
      if (url.includes('/v1/config')) {
        body = Buffer.from(JSON.stringify({
          client_id: '118998093',
          huaweiaccount_login: {
            client_id: '118998093',
            callback_url: 'https://aigw.openjiuwen.com/account-kit/callback',
            exchange_url: 'https://aigw.openjiuwen.com/account-kit/token',
          },
          gateway: { base_url: 'https://aigw.openjiuwen.com' },
        }), 'utf8');
      } else if (url.includes('/account-kit/token')) {
        exchangeCalls++;
        const rawBody = String(params.body_b64 || params.body || '');
        lastExchangeBody = rawBody.includes('grant_type') ? rawBody
          : Buffer.from(rawBody, 'base64').toString('utf8');
        if (lastExchangeBody.includes('bad-refresh-token-value')) {
          status = 400;
          body = Buffer.from('{"error":"invalid_grant","error_description":"refresh token 无效"}', 'utf8');
        } else {
          body = Buffer.from(JSON.stringify({ id_token: idToken, refresh_token: 'rotated-refresh-token-0001' }), 'utf8');
        }
      } else if (url.includes('/v1/models')) {
        body = Buffer.from(JSON.stringify({ data: [{ id: 'GLM-5.3' }, { id: 'openPangu-2.0-Pro' }] }), 'utf8');
      } else {
        status = 404; body = Buffer.from('{}', 'utf8');
      }
      const id = 'h' + (++httpSeq);
      streams.set(id, { body, offset: 0 });
      return { status, headers, headers_raw: Object.entries(headers), id };
    }
    case 'http.read': {
      const s = streams.get(params.id);
      if (!s || s.offset >= s.body.length) return { done: true };
      const chunk = s.body.subarray(s.offset, s.offset + 65536);
      s.offset += chunk.length;
      return { done: false, data: chunk.toString('base64') };
    }
    case 'http.close': streams.delete(params.id); return {};
    default:
      console.log('[host] 未模拟:', method);
      return {};
  }
}

let instance, pending = null;
const imports = {
  agent2api: {
    call(ptr, len) {
      const req = JSON.parse(Buffer.from(instance.exports.memory.buffer, ptr, len).toString('utf8'));
      let reply;
      try { reply = { result: hostDispatch(req.method, req.params) }; }
      catch (e) { reply = { error: { message: String(e) } }; }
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

function callPlugin(method, params) {
  const bytes = Buffer.from(JSON.stringify({ method, params }));
  const ptr = instance.exports.a2a_alloc(bytes.length);
  new Uint8Array(instance.exports.memory.buffer, ptr, bytes.length).set(bytes);
  const ret = instance.exports.a2a_call(ptr, bytes.length);
  const len = Number(ret >> 32n), outPtr = Number(ret & 0xffffffffn);
  return JSON.parse(Buffer.from(instance.exports.memory.buffer, outPtr, len).toString('utf8'));
}
function okCall(method, params) {
  const r = callPlugin(method, params);
  if (r.error) throw new Error(`[${method}] ${r.error.message}`);
  return r.result;
}
function expectError(label, method, params, mustInclude) {
  const r = callPlugin(method, params);
  if (!r.error) throw new Error(`[${label}] 应当报错却成功: ` + JSON.stringify(r.result));
  if (mustInclude && !String(r.error.message).includes(mustInclude)) {
    throw new Error(`[${label}] 报错文案不含「${mustInclude}」: ` + r.error.message);
  }
  return r.error.message;
}
let pass = 0;
const check = (cond, msg) => { if (!cond) throw new Error('断言失败: ' + msg); pass++; };

// ---------- 1. 页签声明 ----------
const methodsZh = okCall('admin.action', { action: 'auth.methods', payload: { locale: 'zh-CN' } });
const listZh = Array.isArray(methodsZh) ? methodsZh : methodsZh.methods;
check(listZh.length === 3, '应有 3 个登录方式，实际 ' + listZh.length);
const imp = listZh.find((m) => m.methodIndex === 2);
check(!!imp, '缺少 methodIndex 2');
check(imp.file?.field === 'credentialJson', 'file.field 应为 credentialJson');
check(imp.label === '导入凭据文件', '中文标签不对: ' + imp.label);
check(imp.prompts?.[0]?.key === 'credentialJson', 'prompts 声明不对');
console.log('[PASS] zh-CN 页签：3 个方式，methodIndex 2 = 导入凭据文件');

const methodsEn = okCall('admin.action', { action: 'auth.methods', payload: { locale: 'en' } });
const impEn = (Array.isArray(methodsEn) ? methodsEn : methodsEn.methods).find((m) => m.methodIndex === 2);
check(/import credential file/i.test(impEn.label), 'en 标签不对: ' + impEn.label);
console.log('[PASS] 本地化标签：en =', impEn.label);

// ---------- 2. 文件导入：refresh_token 平铺 JSON ----------
let res = okCall('account.normalize', {
  name: '导入-A',
  source: { kind: 'file_text', content: JSON.stringify({ refreshToken: 'refresh-from-file-0001' }) },
});
check(res.secret?.refreshToken === 'rotated-refresh-token-0001', '未采用轮换后的 refresh_token: ' + res.secret?.refreshToken);
check(res.secret?.userId === 'u-777', 'userId 未解析: ' + res.secret?.userId);
check(res.identity === 'workswarm-u-777', 'identity 不对: ' + res.identity);
check(res.public?.name === '导入-A', '账号备注未生效: ' + res.public?.name);
check(lastExchangeBody.includes('client_id=118998093'), '未从 /v1/config 取 client_id: ' + lastExchangeBody);
console.log('[PASS] 文件导入（refreshToken）→ 换 id_token、自动轮换 refresh_token、备注生效');

// ---------- 3. 文件导入：Agent2API 导出/多层 JSON ----------
res = okCall('account.normalize', {
  source: { kind: 'file_text', content: JSON.stringify({ provider: 'workswarm', secret: { refresh_token: 'nested-refresh-0002' } }) },
});
check(res.secret?.userId === 'u-777', '嵌套 refresh_token 未识别');
console.log('[PASS] 文件导入（嵌套 secret.refresh_token）→ 识别成功');

// ---------- 4. 粘贴（manual + inputs）与批量（authFileContent） ----------
res = okCall('account.normalize', { payload: { methodIndex: 2, inputs: { credentialJson: '  "pasted-token-0003"  ' } } });
check(res.secret?.userId === 'u-777', '粘贴令牌未生效');
res = okCall('account.normalize', { payload: { authFileContent: JSON.stringify({ refresh_token: 'batch-second-0004' }) } });
check(res.secret?.userId === 'u-777', '批量第 2 份未生效');
console.log('[PASS] 粘贴导入 + 多文件逐份导入');

// ---------- 5. 错误分支 ----------
expectError('加密 sessions.json', 'account.normalize',
  { source: { kind: 'file_text', content: '{"iv":"xx","tag":"yy","data":"zz"}' } }, 'sessions.json');
expectError('坏 JSON', 'account.normalize', { source: { kind: 'file_text', content: '{oops' } }, '格式无效');
expectError('缺字段', 'account.normalize', { source: { kind: 'file_text', content: '{"foo":"bar"}' } }, '找不到 refresh_token');
expectError('空内容', 'account.normalize', { source: { kind: 'file_text', content: '  ' } }, '请提供 refresh_token');
const msg = expectError('上游拒绝', 'account.normalize',
  { source: { kind: 'file_text', content: 'bad-refresh-token-value' } }, '凭据交换失败');
check(!msg.includes('bad-refresh-token-value'), '报错里泄露了原始 refresh_token');
console.log('[PASS] 错误分支：加密包 / 坏 JSON / 缺字段 / 空内容 / 上游拒绝（已脱敏）');

// ---------- 6. 原有方式仍在 ----------
const pwd = listZh.find((m) => m.methodIndex === 0);
check(!pwd.file, '手动填写方式不应带 file 声明');
check(okCall('ping', {}) === true, 'ping 异常');
console.log('[PASS] 原有登录方式未被改动');

console.log(`\n全部通过：${pass} 项断言，token 交换 ${exchangeCalls} 次`);