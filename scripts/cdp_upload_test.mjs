/**
 * HiShell 端到端上传测试驱动（开发辅助，不参与构建）。
 * 通过 WebView2 远程调试端口（--remote-debugging-port=9222）驱动应用页面：
 *   1. invoke ssh_connect 连接指定 profile
 *   2. 挂 transfer-progress / transfer-done 事件监听
 *   3. invoke transfer_enqueue 上传本地目录到远程
 *   4. 轮询打印聚合进度直至完成
 * 用法：node scripts/cdp_upload_test.mjs <profileId> <localDir> <remoteDir>
 */
const PROFILE = process.argv[2] ?? 'import-xshell-192-168-209-130-22-root'
const LOCAL_DIR = process.argv[3] ?? 'D:\\AiWork\\HiCMS'
const REMOTE_DIR = process.argv[4] ?? '/opt/HiCMS'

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
    window.__progress = []
    window.__done = []
    const cbP = t.transformCallback((e) => window.__progress.push(e.payload))
    const cbD = t.transformCallback((e) => window.__done.push(e.payload))
    await t.invoke('plugin:event|listen', { event: 'transfer-progress', target: { kind: 'Any' }, handler: cbP })
    await t.invoke('plugin:event|listen', { event: 'transfer-done', target: { kind: 'Any' }, handler: cbD })
    return 'ok'
  })()`),
)

/* 3. 等会话就绪（sftp_home 可用即 SFTP 通道建立） */
let home = null
for (let i = 0; i < 40; i++) {
  await new Promise((r) => setTimeout(r, 1000))
  home = await evalJs(`window.__TAURI_INTERNALS__.invoke('sftp_home', { sid: ${sid} }).then(v => v).catch(() => null)`)
  if (home) break
  if (i % 5 === 4) console.log(`等待连接就绪... ${i + 1}s`)
}
if (!home) {
  console.error('40s 内连接未就绪')
  process.exit(1)
}
console.log('会话就绪，主目录 =', home)

/* 4. 发起目录上传 */
const itemJson = JSON.stringify({
  sid,
  direction: 'upload',
  isDir: true,
  size: 0,
  localPath: LOCAL_DIR,
  remotePath: REMOTE_DIR,
  resume: false,
})
const t0 = Date.now()
const enqueued = await evalJs(`window.__TAURI_INTERNALS__.invoke('transfer_enqueue', { item: ${itemJson} })`)
console.log('入队（应仅 1 个批次任务）:', JSON.stringify(enqueued))

/* 5. 轮询进度 */
let lastPrint = ''
for (;;) {
  await new Promise((r) => setTimeout(r, 3000))
  const st = JSON.parse(
    await evalJs(`JSON.stringify({ p: window.__progress, d: window.__done })`),
  )
  const last = st.p.at(-1) ?? null
  const pct = last ? ((last.transferred / Math.max(last.total, 1)) * 100).toFixed(1) : '0.0'
  const line = `事件=${st.p.length} 已传=${last?.transferred ?? 0}/${last?.total ?? 0} (${pct}%) 用时=${((Date.now() - t0) / 1000).toFixed(0)}s`
  if (line !== lastPrint) {
    console.log(line)
    lastPrint = line
  }
  if (st.d.length) {
    console.log('transfer-done:', JSON.stringify(st.d))
    break
  }
}
ws.close()
