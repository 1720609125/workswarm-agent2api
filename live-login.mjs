// live-login.mjs — 真实走一遍网页登录：打开浏览器授权页 → 轮询认领 → 打印交换结果。
// 用于诊断「交换接口未返回 id_token」：失败时输出服务端真实错误文本。
// 用法：node live-login.mjs [workswarm.wasm 路径]
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { spawnSync } from 'node:child_process';

const wasmArg = process.argv.slice(2).find((a) => !a.startsWith('--'));
const wasmPath = wasmArg || path.join(import.meta.dirname, 'dist', 'workswarm.wasm');
const mask = (t) => (t && t.length > 10 ? '…' + t.slice(-6) : '***');

let catalog = {};
const streams = new Map();
const stateStore = new Map();
let httpSeq = 0;
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'a2a-live-'));

function curl(method, url, headers, bodyBuf, timeoutMs) {
  const id = 'http-' + (++httpSeq);
  const hdrFile = path.join(tmp, id + '.hdr'), bodyFile = path.join(tmp, id + '.body');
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
    case 'account.get': throw { message: '没有选中账号', code: 'no_account' };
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
    case 'stream.head': case 'stream.chunk': case 'stream.event': return {};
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
    default: return {};
  }
}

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

function callPlugin(method, params) {
  const bytes = Buffer.from(JSON.stringify({ method, params }));
  const ptr = instance.exports.a2a_alloc(bytes.length);
  new Uint8Array(instance.exports.memory.buffer, ptr, bytes.length).set(bytes);
  const ret = instance.exports.a2a_call(ptr, bytes.length);
  const len = Number(ret >> 32n), outPtr = Number(ret & 0xffffffffn);
  const reply = JSON.parse(Buffer.from(instance.exports.memory.buffer, outPtr, len).toString('utf8'));
  if (reply.error) throw new Error(`[${method}] ${reply.error.message} (${reply.error.code || '-'})`);
  return reply.result;
}

const flow = 'liveflow' + crypto.randomBytes(4).toString('hex');
const start = callPlugin('login.start', { flow, method: 'browser', payload: { locale: 'zh-CN', methodIndex: 1, inputs: {} } });
console.log('[start] 授权页:', start.url.slice(0, 90) + '…');
if (process.argv.includes('--no-open')) {
  console.log('[url]', start.url);
} else {
  console.log('[start] 正在用默认浏览器打开华为授权页，请在浏览器里完成登录/授权…');
  spawnSync('cmd.exe', ['/c', 'start', '', start.url], { windowsHide: true });
}

const deadline = Date.now() + 240_000;
let result = null;
while (Date.now() < deadline) {
  await new Promise((r) => setTimeout(r, 2000));
  try {
    result = callPlugin('login.poll', { flow });
  } catch (e) {
    console.log('\n[poll] 异常:', e.message);
    result = { state: 'failed', message: e.message };
    break;
  }
  if (result.state === 'pending') { process.stdout.write('.'); continue; }
  break;
}
console.log('');
if (!result) {
  console.log('[超时] 4 分钟内未完成授权。');
} else if (result.state === 'done') {
  const a = result.account;
  console.log('[成功] identity:', a.identity, '| 展示名:', a.public?.name);
  console.log('[成功] refresh_token:', mask(a.secret?.refreshToken), '| id_token:', mask(a.secret?.idToken));
} else {
  console.log('[失败]', result.message || JSON.stringify(result));
}
fs.rmSync(tmp, { recursive: true, force: true });