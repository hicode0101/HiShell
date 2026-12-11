/**
 * HiShell 端到端删除测试驱动（开发辅助，不参与构建）。
 * 通过 WebView2 远程调试端口（--remote-debugging-port=9222）驱动应用页面：
 *   1. invoke ssh_connect 连接指定 profile
 *   2. 挂 delete-progress / delete-done 事件监听
 *   3. invoke sftp_rm_start 删除远程目录
 *   4. 轮询打印已删计数直至完成；可选中途取消
 * 用法：node scripts/cdp_delete_test.mjs <profileId> <remotePath> [cancelAfterMs]
 */
const PROFILE = process.argv[2]
const REMOTE_PATH = process.argv[3]
const CANCEL_AFTER_MS = Number(process.argv[4] ?? 0)

const targets = await (await fetch('http://127.0.0.1:9222/json')).json()
const page = targets.find((t) => t.type === 'page' && t.url.includes('localhost:1420'))
if (!page) {
  console.error('未找到 HiShell 页面目标，确认应用已带调试端口启动')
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
  if (r.result?.exceptionDetails) {
    throw new Error(JSON.stringify(r.result.exceptionDetails).slice(0, 400))
  }
  return r.result?.result?.value
}

/* 1. 连接 */
const sid = await evalJs(`window.__TAURI_INTERNALS__.invoke('ssh_connect', { profileId: ${JSON.stringify(PROFILE)} })`)
console.log('ssh_connect -> sid =', sid)

/* 2. 事件监听 */
console.log(
  'listeners:',
  await evalJs(`(async () => {
    const t = window.__TAURI_INTERNALS__
    window.__rmProg = []
    window.__rmDone = []
    const cbP = t.transformCallback((e) => window.__rmProg.push(e.payload))
    const cbD = t.transformCallback((e) => window.__rmDone.push(e.payload))
    await t.invoke('plugin:event|listen', { event: 'delete-progress', target: { kind: 'Any' }, handler: cbP })
    await t.invoke('plugin:event|listen', { event: 'delete-done', target: { kind: 'Any' }, handler: cbD })
    return 'ok'
  })()`),
)

/* 3. 等会话就绪（SFTP 通道可用） */
let ready = false
for (let i = 0; i < 40; i++) {
  await new Promise((r) => setTimeout(r, 1000))
  const ok = await evalJs(
    `window.__TAURI_INTERNALS__.invoke('sftp_home', { sid: ${sid} }).then(() => true).catch(() => false)`,
  )
  if (ok) {
    ready = true
    break
  }
  if (i % 5 === 4) console.log(`等待连接就绪... ${i + 1}s`)
}
if (!ready) {
  console.error('40s 内 SFTP 通道未就绪（可能 shell 通道 EOF 导致会话被销毁）')
  process.exit(3)
}
console.log('会话就绪')

/* 4. 发起删除 */
const t0 = Date.now()
const started = await evalJs(
  `window.__TAURI_INTERNALS__.invoke('sftp_rm_start', { sid: ${sid}, path: ${JSON.stringify(REMOTE_PATH)} })`,
)
console.log('sftp_rm_start:', JSON.stringify(started))

let cancelled = false
for (;;) {
  await new Promise((r) => setTimeout(r, 2000))
  if (CANCEL_AFTER_MS && !cancelled && Date.now() - t0 > CANCEL_AFTER_MS) {
    cancelled = true
    await evalJs(`window.__TAURI_INTERNALS__.invoke('sftp_rm_cancel', { rid: ${started.rid} })`)
    console.log('>>> 已发起取消')
  }
  const st = JSON.parse(await evalJs(`JSON.stringify({ p: window.__rmProg, d: window.__rmDone })`))
  const last = st.p.at(-1) ?? null
  console.log(
    `进度事件=${st.p.length} 已删=${last?.deleted ?? 0} 当前=${last?.current ?? '-'} 用时=${((Date.now() - t0) / 1000).toFixed(0)}s`,
  )
  if (st.d.length) {
    console.log('delete-done:', JSON.stringify(st.d))
    break
  }
  if ((Date.now() - t0) / 1000 > 600) {
    console.error('600s 未完成，疑似挂起')
    process.exit(2)
  }
}
ws.close()
