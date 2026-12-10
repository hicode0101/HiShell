/**
 * HiShell 远程命令测试驱动（开发辅助，不参与构建）。
 * 通过 CDP 驱动应用页面：连接 profile → 向 PTY 终端写命令 → 收集 ssh-data 输出。
 * 用法：node scripts/cdp_remote_exec.mjs <profileId> <命令1> [命令2...]
 */
const PROFILE = process.argv[2]
const COMMANDS = process.argv.slice(3)

const b64 = (s) => Buffer.from(s, 'utf8').toString('base64')

const targets = await (await fetch('http://127.0.0.1:9222/json')).json()
const page = targets.find((t) => t.type === 'page' && t.url.includes('localhost:1420'))
if (!page) {
  console.error('未找到 HiShell 页面目标')
  process.exit(1)
}
const ws = new WebSocket(page.webSocketDebuggerUrl)
let seq = 0
const pending = new Map()
ws.onmessage = (ev) => {
  const m = JSON.parse(ev.data)
  if (m.id && pending.has(m.id)) {
    pending.get(m.id)(m)
    pending.delete(m.id)
  }
}
await new Promise((r) => (ws.onopen = r))
function send(method, params = {}) {
  return new Promise((res) => {
    const i = ++seq
    pending.set(i, res)
    ws.send(JSON.stringify({ id: i, method, params }))
  })
}
async function evalJs(expr) {
  const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true })
  if (r.result?.exceptionDetails) throw new Error(JSON.stringify(r.result.exceptionDetails).slice(0, 400))
  return r.result?.result?.value
}

const sid = await evalJs(`window.__TAURI_INTERNALS__.invoke('ssh_connect', { profileId: ${JSON.stringify(PROFILE)} })`)
console.log('sid =', sid)

await evalJs(`(async () => {
  const t = window.__TAURI_INTERNALS__
  window.__term = []
  const cb = t.transformCallback((e) => { if (e.payload.sid === ${sid}) window.__term.push(e.payload.data) })
  await t.invoke('plugin:event|listen', { event: 'ssh-data', target: { kind: 'Any' }, handler: cb })
  return 'ok'
})()`)

/* 等 shell 就绪 */
for (let i = 0; i < 40; i++) {
  await new Promise((r) => setTimeout(r, 1000))
  const n = await evalJs('window.__term.length')
  if (n > 0) break
}
const readTerm = async () => {
  /* 每个 chunk 独立 base64 编码，必须逐个解码（拼接会在 padding 处截断） */
  const chunks = (await evalJs('(function(){ const s = window.__term; window.__term = []; return s; })()')) ?? []
  return chunks.map((d) => Buffer.from(d, 'base64').toString('utf8')).join('')
}
let echoed = await readTerm()
process.stdout.write(echoed.split('\r\n').slice(0, 2).join('\n') + '\n')

for (const cmd of COMMANDS) {
  await evalJs(`window.__TAURI_INTERNALS__.invoke('ssh_write', { sid: ${sid}, data: ${JSON.stringify(b64(cmd + '\n'))} })`)
  /* 固定等待后一次性收集（测试命令都是 ls/du 级别） */
  await new Promise((r) => setTimeout(r, 2500))
  const out = await readTerm()
  console.log(`--- ${cmd}`)
  console.log(out.replace(/\u001b\[[0-9;?]*[a-zA-Z]/g, '').replace(/\r/g, '').trim())
}
ws.close()
