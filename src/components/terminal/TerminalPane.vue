<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from 'vue'
import type { SessionTab } from '../../api/types'
import { useSettingsStore } from '../../stores/settings'
import { useSessionsStore } from '../../stores/sessions'
import { t } from '../../i18n'
import { isTauri } from '../../api/adapter'
import { showContextMenu } from '../../ui'
import { onSshDataFor, onLocalDataFor, onProtoDataFor } from '../../stores/events'
import { localResize, localWrite, protoResize, protoWrite, sshResize, sshWrite } from '../../api/backend'
import { applySettingsToTerminals, attachTerminal, detachTerminal, terminalEntry } from './terminalRegistry'
import { COPY_SHORTCUT, PASTE_SHORTCUT } from '../../utils/platform'

const props = defineProps<{ tab: SessionTab }>()

const containerRef = ref<HTMLElement>()
const searchOpen = ref(false)
const searchText = ref('')
const settings = useSettingsStore()

let container: HTMLElement | null = null
let unlistenData: (() => void) | null = null
let unlistenLocal: (() => void) | null = null
let unlistenProto: (() => void) | null = null

/**
 * 终端状态横幅：必须用 \r\n 换行——xterm 的裸 LF 只下移不回列，
 * 会导致横幅和紧随其后的服务器输出从光标所在列开始（缩进错位）。
 */
function writeStatusLine(entry: ReturnType<typeof terminalEntry>, color: '91' | '92', text: string) {
  entry?.term.write(`\r\n\x1b[${color}m[HiShell] ${text}\x1b[0m\r\n\r\n`)
}

/** 当前本地时间，格式 YYYY-MM-DD HH:mm:ss，用于连接/断开横幅 */
function formatNow(): string {
  const d = new Date()
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`
}

/** 选项卡功能区事件（清屏/搜索/复制/粘贴/全选），按 tabId 过滤 */
function onTabCommand(e: Event) {
  const { tabId, cmd } = (e as CustomEvent<{ tabId: string; cmd: string }>).detail
  if (tabId !== props.tab.id) return
  const entry = terminalEntry(props.tab.id)
  switch (cmd) {
    case 'clear':
      entry?.term.clear()
      break
    case 'search':
      toggleSearch()
      break
    case 'copy':
      if (entry && entry.term.hasSelection()) {
        navigator.clipboard.writeText(entry.term.getSelection()).catch(() => {})
      }
      break
    case 'paste':
      if (entry) {
        navigator.clipboard
          .readText()
          .then((text) => {
            if (text) entry.term.input(text)
          })
          .catch(() => {})
      }
      break
    case 'select-all':
      entry?.term.selectAll()
      break
  }
}

/** 终端右键菜单：复制/粘贴/全选/清屏（替代被屏蔽的 WebView2 默认右键菜单） */
function onTermContextMenu(e: MouseEvent) {
  const entry = terminalEntry(props.tab.id)
  showContextMenu(e, [
    {
      label: t('menus.copy'),
      icon: 'copy',
      shortcut: COPY_SHORTCUT,
      disabled: !entry?.term.hasSelection(),
      onClick: () => {
        if (entry && entry.term.hasSelection()) {
          navigator.clipboard.writeText(entry.term.getSelection()).catch(() => {})
        }
      },
    },
    {
      label: t('menus.paste'),
      icon: 'paste',
      shortcut: PASTE_SHORTCUT,
      onClick: () => {
        navigator.clipboard
          .readText()
          .then((text) => {
            if (text) entry?.term.input(text)
          })
          .catch(() => {})
      },
    },
    { separator: true },
    { label: t('menus.selectAll'), onClick: () => entry?.term.selectAll() },
    {
      label: t('menus.clearScreen'),
      icon: 'filter',
      shortcut: 'Ctrl+L',
      onClick: () => entry?.term.clear(),
    },
  ])
}

onMounted(() => {
  window.addEventListener('hishell-tab-command', onTabCommand)
  if (!containerRef.value) return
  container = containerRef.value
  attachTerminal(props.tab, container)
  // 「正在连接」横幅由 sessions store 在发起连接前写入（含未 open 时缓冲的写入），
  // 这里不再重复打印——此前只在本钩子打印，导致第二个及之后的标签看不到该提示
})
// 尺寸变化同步到后端 PTY（SSH 会话、本地终端或 proto 会话的 NAWS）
watch(
  () => [props.tab.cols, props.tab.rows],
  ([cols, rows]) => {
    if (!isTauri || !cols || !rows) return
    if (props.tab.sid !== undefined) sshResize(props.tab.sid, cols, rows).catch(() => {})
    if (props.tab.lid !== undefined) localResize(props.tab.lid, cols, rows).catch(() => {})
    if (props.tab.pid !== undefined) protoResize(props.tab.pid, cols, rows).catch(() => {})
  },
)

// 连接状态行（tauri 模式：终端内可见连接过程与失败原因）。
// 全局仅一个 TerminalPane 实例，props.tab 随激活标签切换而整体换对象：
// 必须同时监听 tab.id，id 变化说明是切换标签而非状态流转，跳过写入，
// 否则上一个标签的旧状态会被当作本次变化，在其他终端里打出横幅。
watch(
  () => [props.tab.id, props.tab.status, props.tab.statusMessage] as const,
  ([tabId, status, message], [prevTabId, prevStatus]) => {
    if (!isTauri || tabId !== prevTabId || status === prevStatus) return
    const entry = terminalEntry(tabId)
    if (!entry) return
    if (status === 'connected') {
      if (props.tab.kind === 'local') return // 本地终端开箱即连，无需横幅
      writeStatusLine(entry, '92', t('terminal.connected', { time: formatNow() }))
    } else if (status === 'disconnected') {
      const text = props.tab.kind === 'local'
        ? message || t('terminal.localExited')
        : `${t('terminal.disconnected', { time: formatNow() })}${message ? ' — ' + message : ''}`
      writeStatusLine(entry, '91', text)
    }
  },
)

// 按 sid 动态解析目标终端（跨标签切换时不串线）
function resolveEntryBySid(sid: number) {
  const tab = useSessionsStore().tabs.find((t) => t.sid === sid)
  return tab ? terminalEntry(tab.id) : undefined
}

function resolveEntryByLid(lid: number) {
  const tab = useSessionsStore().tabs.find((t) => t.lid === lid)
  return tab ? terminalEntry(tab.id) : undefined
}

function resolveEntryByPid(pid: number) {
  const tab = useSessionsStore().tabs.find((t) => t.pid === pid)
  return tab ? terminalEntry(tab.id) : undefined
}

watch(
  () => props.tab.sid,
  (sid) => {
    if (!isTauri || sid === undefined) return
    // 重新注册（旧订阅先解除，避免累积）
    if (unlistenData) unlistenData()
    unlistenData = onSshDataFor(sid, (bytes) => {
      resolveEntryBySid(sid)?.term.write(bytes)
    })
    const entry = resolveEntryBySid(sid)
    if (entry && !entry.wired) {
      entry.wired = true
      const encoder = new TextEncoder()
      // 按标签 id（跨重连不变）动态解析当前 sid 写入——重连后旧闭包里的 sid 已失效
      const tabId = props.tab.id
      entry.term.onData((d) => {
        const tab = useSessionsStore().tabs.find((x) => x.id === tabId)
        if (tab?.sid !== undefined && isTauri) {
          sshWrite(tab.sid, encoder.encode(d)).catch(() => {})
        }
      })
    }
    // 首次尺寸同步
    if (entry) sshResize(sid, entry.term.cols, entry.term.rows).catch(() => {})
  },
  { immediate: true },
)

// 本地终端（lid）：订阅 local-data，输入/尺寸走 local_* 命令
watch(
  () => props.tab.lid,
  (lid) => {
    if (!isTauri || lid === undefined) return
    if (unlistenLocal) unlistenLocal()
    unlistenLocal = onLocalDataFor(lid, (bytes) => {
      resolveEntryByLid(lid)?.term.write(bytes)
    })
    const entry = resolveEntryByLid(lid)
    if (entry && !entry.localWired) {
      entry.localWired = true
      const encoder = new TextEncoder()
      entry.term.onData((d) => {
        const tab = useSessionsStore().tabs.find((x) => x.lid === lid)
        if (tab?.lid !== undefined) {
          localWrite(tab.lid, encoder.encode(d)).catch(() => {})
        }
      })
    }
    if (entry) localResize(lid, entry.term.cols, entry.term.rows).catch(() => {})
  },
  { immediate: true },
)

// proto 会话（serial/telnet，pid）：订阅 proto-data，输入走 proto_write、尺寸走 proto_resize
watch(
  () => props.tab.pid,
  (pid) => {
    if (!isTauri || pid === undefined) return
    if (unlistenProto) unlistenProto()
    unlistenProto = onProtoDataFor(pid, (bytes) => {
      resolveEntryByPid(pid)?.term.write(bytes)
    })
    const entry = resolveEntryByPid(pid)
    if (entry && !entry.protoWired) {
      entry.protoWired = true
      const encoder = new TextEncoder()
      // 按标签 id（跨重连不变）动态解析当前 pid 写入——重连后旧闭包里的 pid 已失效
      const tabId = props.tab.id
      entry.term.onData((d) => {
        const tab = useSessionsStore().tabs.find((x) => x.id === tabId)
        if (tab?.pid !== undefined && isTauri) {
          protoWrite(tab.pid, encoder.encode(d)).catch(() => {})
        }
      })
    }
    // 首次尺寸同步（telnet 的 NAWS 上报；serial 无 PTY 概念，后端忽略）
    if (entry) protoResize(pid, entry.term.cols, entry.term.rows).catch(() => {})
  },
  { immediate: true },
)

onUnmounted(() => {
  window.removeEventListener('hishell-tab-command', onTabCommand)
  if (unlistenData) unlistenData()
  unlistenData = null
  if (unlistenLocal) unlistenLocal()
  unlistenLocal = null
  if (unlistenProto) unlistenProto()
  unlistenProto = null
  detachTerminal(props.tab.id)
})

watch(
  () => props.tab.id,
  () => {
    if (container) attachTerminal(props.tab, container)
  },
)

watch(
  () => [settings.s.theme, settings.s.terminalColorScheme, settings.s.terminalFontFamily, settings.s.terminalFontSize],
  () => applySettingsToTerminals(),
)

function toggleSearch() {
  searchOpen.value = !searchOpen.value
  if (searchOpen.value) {
    requestAnimationFrame(() => document.getElementById('term-search-input')?.focus())
  } else {
    terminalEntry(props.tab.id)?.search.clearDecorations()
  }
}

function findNext() {
  const e = terminalEntry(props.tab.id)
  if (!e) return
  if (!e.search.findNext(searchText.value)) e.search.findNext(searchText.value)
}
function findPrev() {
  terminalEntry(props.tab.id)?.search.findPrevious(searchText.value)
}

defineExpose({ toggleSearch })
</script>

<template>
  <div class="term-pane">
    <div v-if="searchOpen" class="term-search">
      <input
        id="term-search-input"
        v-model="searchText"
        :placeholder="t('terminal.searchPlaceholder')"
        @keydown.enter="findNext"
        @keydown.esc="toggleSearch"
        @input="findNext"
      />
      <button :title="t('terminal.prev')" @click="findPrev">▲</button>
      <button :title="t('terminal.next')" @click="findNext">▼</button>
      <button :title="t('common.close')" @click="toggleSearch">✕</button>
    </div>
    <div ref="containerRef" class="term-container" @contextmenu="onTermContextMenu" />
  </div>
</template>

<style scoped>
.term-pane {
  position: relative;
  height: 100%;
  background: var(--term-bg);
}
.term-container {
  position: absolute;
  inset: 4px 2px 2px 2px;
}
.term-search {
  position: absolute;
  top: 6px;
  right: 14px;
  z-index: 10;
  display: flex;
  align-items: center;
  gap: 2px;
  background: var(--bg-layer);
  border: 1px solid var(--stroke-card);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-flyout);
  padding: 4px;
}
.term-search input {
  width: 170px;
  height: 26px;
  border: none;
  outline: none;
  background: var(--bg-card);
  border-radius: var(--radius-sm);
  padding: 0 8px;
  font: inherit;
  font-size: 12px;
  color: var(--text-primary);
}
.term-search button {
  width: 26px;
  height: 26px;
  border: none;
  background: transparent;
  border-radius: var(--radius-sm);
  color: var(--text-secondary);
  cursor: pointer;
  font-size: 11px;
}
.term-search button:hover {
  background: var(--bg-alt-hover);
}
</style>
