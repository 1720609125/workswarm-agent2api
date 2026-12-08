// 真实打一次上游 /v1/chat/completions，把响应头 + 每一帧 SSE 原样 dump 出来。
// 用法: node dump-upstream.mjs ["提示词"]
import { readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { createDecipheriv, createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { inflateSync, gunzipSync } from 'node:zlib';

const b64u = (s) => Buffer.from(s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - s.length % 4) % 4), 'base64');
const key = b64u(readFileSync(join(homedir(), '.jiuwenswarm', 'auth', '.install_key'), 'utf8').trim());
const archive = JSON.parse(readFileSync(join(homedir(), '.jiuwenswarm', 'auth', 'sessions.json'), 'utf8'));
const env = JSON.parse(archive.payload);
const dec = createDecipheriv('aes-256-gcm', key, b64u(env.iv));
dec.setAuthTag(b64u(env.tag));
const sessions = JSON.parse(Buffer.concat([dec.update(b64u(env.data)), dec.final()]).toString('utf8'));
const session = sessions.sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0))[0];
const creds = { refresh_token: session.credential.refresh_token, id_token: null };
console.log('[cred] 桌面账号:', session.user_name);

const GATEWAY = 'https://aigw.openjiuwen.com';
const UA_REQ = 'python-requests/2.34.2';
const UA_CHAT = 'AsyncOpenAI/Python 2.54.0';

function curl(args) {
  const r = spawnSync('curl', ['-sS', '--max-time', '90', ...args], { maxBuffer: 64 * 1024 * 1024 });
  return { status: r.status, out: r.stdout };
}
// refresh
{
  const form = new URLSearchParams({ grant_type: 'refresh_token', refresh_token: creds.refresh_token, client_id: '118998093' }).toString();
  const r = curl(['-X', 'POST', `${GATEWAY}/account-kit/token`, '-H', `User-Agent: ${UA_REQ}`, '-H', 'Content-Type: application/x-www-form-urlencoded', '--data-raw', form]);
  let body = r.out;
  try { body = gunzipSync(body); } catch { try { body = inflateSync(body); } catch {} }
  const j = JSON.parse(body.toString('utf8'));
  creds.id_token = j.id_token;
}
const prompt = process.argv[2] || '用一句话介绍你自己';
const body = JSON.stringify({
  model: 'GLM-5.3',
  messages: [{ role: 'user', content: prompt }],
  stream: true,
  stream_options: { include_usage: true },
});
const hdrFile = join(process.env.TEMP || '.', 'ws-upstream-headers.txt');
const r = curl([
  '-D', hdrFile,
  '-X', 'POST', `${GATEWAY}/v1/chat/completions`,
  '-H', `Authorization: Bearer ${creds.id_token}`,
  '-H', 'Content-Type: application/json',
  '-H', `User-Agent: ${UA_CHAT}`,
  '-H', 'X-Stainless-Lang: python', '-H', 'X-Stainless-Package-Version: 2.54.0',
  '-H', 'X-Stainless-OS: Windows', '-H', 'X-Stainless-Arch: other:amd64',
  '-H', 'X-Stainless-Runtime: CPython', '-H', 'X-Stainless-Runtime-Version: 3.11.15',
  '-H', 'X-Stainless-Async: asyncio', '-H', 'X-Stainless-Retry-Count: 0',
  '-H', 'X-Stainless-Read-Timeout: 600.0',
  '-H', 'Accept: text/event-stream', '-H', 'Accept-Encoding: gzip, deflate',
  '-H', 'Connection: keep-alive',
  '--data-raw', body,
]);
let raw = r.out;
let enc = '(无)';
const headers = readFileSync(hdrFile, 'utf8');
const m = /content-encoding:\s*(\S+)/i.exec(headers);
if (m) { enc = m[1]; try { raw = m[1].toLowerCase().includes('gzip') ? gunzipSync(raw) : inflateSync(raw); } catch {} }
console.log('===== 上游响应头 =====');
console.log(headers.trim());
console.log('\n===== 原始 body 编码:', enc, '| 解码后字节:', raw.length, '=====');
const text = raw.toString('utf8');
const frames = text.split('\n').filter((l) => l.startsWith('data:'));
console.log('SSE 帧数:', frames.length);
frames.forEach((line, i) => {
  const data = line.slice(5).trim();
  console.log(`\n--- 帧 ${i + 1} ---`);
  if (data === '[DONE]') { console.log('[DONE]'); return; }
  try { console.log(JSON.stringify(JSON.parse(data), null, 1)); } catch { console.log(data); }
});