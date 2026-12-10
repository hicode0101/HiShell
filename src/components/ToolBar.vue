<script setup lang="ts">
import { ref } from 'vue'
import { useSessionsStore } from '../stores/sessions'
import { parseQuickConnect } from '../stores/profiles'
import { isValidHost } from '../utils/validate'
import { showContextMenu, toast } from '../ui'
import type { MenuItem } from '../ui'
import { t } from '../i18n'

const sessions = useSessionsStore()
const quickInput = ref('')
const addrEl = ref<HTMLInputElement | null>(null)

function emit(name: string) {
  window.dispatchEvent(new CustomEvent('hishell-command', { detail: name }))
}

/** 程序化改输入框值并同步 v-model（派发 input 事件），随后恢复光标 */
function setAddrValue(el: HTMLInputElement, value: string, caret: number) {
  el.value = value
  el.dispatchEvent(new Event('input', { bubbles: true }))
  el.focus()
  el.setSelectionRange(caret, caret)
}

/** 快速连接输入框右键菜单：全选 / 复制 / 粘贴 / 删除 */
function addrContextMenu(e: MouseEvent) {
  const el = addrEl.value
  if (!el) return
  e.preventDefault()
  const value = el.value
  const sel =
    el.selectionStart !== null && el.selectionEnd !== null && el.selectionStart !== el.selectionEnd
      ? el.value.slice(el.selectionStart, el.selectionEnd)
      : ''
  const items: MenuItem[] = [
    { label: t('menus.selectAll'), icon: 'edit', disabled: !value, onClick: () => el.select() },
    {
      label: t('menus.copy'),
      icon: 'copy',
      disabled: !value,
      onClick: () => navigator.clipboard.writeText(sel || value).catch(() => {}),
    },
    {
      label: t('menus.paste'),
      icon: 'paste',
      onClick: () => {
        navigator.clipboard
          .readText()
          .then((text) => {
            if (!text) return
            const s = el.selectionStart ?? value.length
            const e2 = el.selectionEnd ?? value.length
            setAddrValue(el, value.slice(0, s) + text + value.slice(e2), s + text.length)
          })
          .catch(() => {})
      },
    },
    {
      label: t('common.delete'),
      icon: 'trash',
      disabled: !value,
      onClick: () => {
        const s = el.selectionStart ?? 0
        const e2 = el.selectionEnd ?? 0
        if (s !== e2) setAddrValue(el, value.slice(0, s) + value.slice(e2), s)
        else setAddrValue(el, '', 0)
      },
    },
  ]
  showContextMenu(e, items)
}

/** 归一化：去所有空白、IPv6 去方括号、转小写 */
function normalizeHostInput(input: string): string {
  return input
    .replace(/\s+/g, '')
    .replace(/^\[/, '')
    .replace(/\]$/, '')
    .toLowerCase()
}

function quickConnect() {
  // 未带 ssh:// 前缀：整体视为主机地址（自动补 ssh://，用户名 root、端口 22），
  // 且必须通过格式分派校验（纯数字点分 → IPv4 严格；含冒号 → IPv6；其余 → 域名）
  if (!/^ssh:\/\//i.test(quickInput.value)) {
    const host = normalizeHostInput(quickInput.value)
    if (!isValidHost(host)) {
      toast(t('toolbar.parseError'), 'error')
      return
    }
    emit('quick-connect:' + JSON.stringify({ username: 'root', host, port: 22 }))
    quickInput.value = ''
    return
  }
  const info = parseQuickConnect(quickInput.value)
  if (!info) {
    toast(t('toolbar.parseError'), 'error')
    return
  }
  emit('quick-connect:' + JSON.stringify(info))
  quickInput.value = ''
}
</script>

<template>
  <div class="toolbar">
    <!-- 新建本地终端 -->
    <button class="tb-btn" :title="t('toolbar.newLocalTerminal')" @click="emit('new-local')">
      <svg class="ic-local" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round">
        <rect x="3" y="4.5" width="14" height="11" rx="1.5" /><path d="M6.5 8l2.8 2.3-2.8 2.3M11.2 13h3" />
      </svg>
    </button>
    <!-- 新建 SSH 连接 -->
    <button class="tb-btn" :title="t('toolbar.newConnection')" @click="emit('new-connection')">
      <svg class="ic-ssh" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round">
        <rect x="3" y="4.5" width="14" height="11" rx="1.5" />
        <text x="10" y="12.2" text-anchor="middle" font-size="6.2" font-weight="bold" fill="currentColor" stroke="none" font-family="sans-serif">SSH</text>
      </svg>
    </button>
    <!-- 新建 Serial 终端 -->
    <button class="tb-btn" :title="t('toolbar.newSerial')" @click="emit('new-serial')">

      <svg class="ic-serial" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor">
        <rect x="1" y="7" width="22" height="10" rx="5" ry="5" stroke="currentColor" stroke-width="1.4" fill="none"></rect>

        <circle cx="7" cy="11" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>
        <circle cx="9.5" cy="11" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>
        <circle cx="12" cy="11" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>
        <circle cx="14.5" cy="11" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>
        <circle cx="17" cy="11" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>

        <circle cx="8.25" cy="14" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>
        <circle cx="10.75" cy="14" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>
        <circle cx="13.25" cy="14" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>
        <circle cx="15.75" cy="14" r="0.6" stroke="currentColor" stroke-width="0.8" fill="none"></circle>
      </svg>
    </button>
    <!-- 新建 Telnet 终端 -->
    <button class="tb-btn" :title="t('toolbar.newTelnet')" @click="emit('new-telnet')">
      <svg class="ic-telnet" width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round">
        <rect x="3" y="4.5" width="14" height="11" rx="1.5" />
        <text x="10" y="12.2" text-anchor="middle" font-size="7" font-weight="bold" fill="currentColor" stroke="none" font-family="sans-serif">T</text>
      </svg>
    </button>

    <div class="tb-divider" />

    <!-- 会话管理 -->
    <button class="tb-btn" :title="t('toolbar.sessionManager')" @click="emit('session-manager')">
      <svg width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">
        <path d="M3.5 6.3c0-.7.6-1.3 1.3-1.3h3l1.8 1.8h5.6c.7 0 1.3.6 1.3 1.3v7.6c0 .7-.6 1.3-1.3 1.3H4.8c-.7 0-1.3-.6-1.3-1.3V6.3z" />
        <path d="M11 9.5 C9.8 8.8, 8.6 8.8, 8 9.7 C7.4 10.6, 7.8 11.5, 8.8 12 C9.8 12.5, 10.4 13, 10.2 13.8 C10 14.6, 9 15, 8.2 14.6" />
      </svg>
    </button>

    <!-- 用户密钥管理 -->
    <button class="tb-btn" :title="t('toolbar.userKeys')" @click="emit('user-keys')">
      <svg width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">
        <circle cx="6.8" cy="13.2" r="3.3" />
        <path d="M9.3 10.7l6.6-6.6M13.4 6.6l2.2 2.2M11.3 8.7l2.2 2.2" />
      </svg>
    </button>

    <div class="tb-spacer" />

    <div class="address-bar" :data-tip="t('toolbar.quickConnectTip')">
      <svg width="15" height="15" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" class="addr-lock">
        <rect x="5" y="9" width="10" height="7.5" rx="1.5" /><path d="M7.5 9V7a2.5 2.5 0 0 1 5 0v2" />
      </svg>
      <input
        ref="addrEl"
        v-model="quickInput"
        class="addr-input"
        :placeholder="t('toolbar.quickConnectPlaceholder')"
        spellcheck="false"
        @keydown.enter="quickConnect"
        @contextmenu.prevent="addrContextMenu"
      />
    </div>

    <button class="tb-btn" :title="t('toolbar.settings')" @click="emit('open-settings')">
      <svg width="18" height="18" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round">
        <circle cx="10" cy="10" r="2.1" />
        <path d="M10 3.2v2M10 14.8v2M16.8 10h-2M5.2 10h-2M14.65 5.35l-1.42 1.42M6.77 13.23l-1.42 1.42M14.65 14.65l-1.42-1.42M6.77 6.77L5.35 5.35" />
      </svg>
    </button>
  </div>
</template>

<style scoped>
.toolbar {
  display: flex;
  align-items: center;
  gap: 4px;
  height: 44px;
  padding: 0 8px;
  flex: none;
}
.tb-btn {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  height: 32px;
  min-width: 32px;
  padding: 0 7px;
  border: none;
  background: transparent;
  border-radius: var(--radius-sm);
  color: var(--text-primary);
  cursor: pointer;
}
.tb-btn:hover:not(:disabled) {
  background: var(--bg-alt-hover);
}
.tb-btn:disabled {
  color: var(--text-disabled);
  cursor: default;
}
/* 类型色图标（与对应标签顶线一致） */
.ic-local {
  color: var(--type-local);
}
.ic-ssh {
  color: var(--type-ssh);
}
.ic-serial {
  color: var(--type-serial);
}
.ic-telnet {
  color: var(--type-telnet);
}
.tb-divider {
  width: 1px;
  height: 20px;
  background: var(--stroke-divider);
  margin: 0 4px;
  flex: none;
}
.tb-spacer {
  flex: 1;
}
.address-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 32px;
  width: 380px;
  max-width: 34vw;
  padding: 0 10px;
  background: var(--bg-card);
  border: 1px solid var(--stroke-control);
  border-radius: var(--radius-sm);
  position: relative;
}
.address-bar:focus-within {
  border-color: var(--accent);
}
/* 冒泡悬浮提示：深色气泡 + 上指小箭头，悬停约半秒后出现（避免扫过工具栏时闪烁），
   移出立即消失；固定深色在浅/深主题下都可读，同 Fluent 深色 tooltip 惯例 */
.address-bar::after,
.address-bar::before {
  position: absolute;
  opacity: 0;
  visibility: hidden;
  pointer-events: none;
  z-index: 1000;
  transition: opacity 0.15s ease, visibility 0.15s ease;
}
.address-bar::after {
  content: attr(data-tip);
  top: calc(100% + 9px);
  right: 0;
  width: max-content;
  max-width: 420px;
  padding: 7px 11px;
  border-radius: var(--radius-md);
  background: #2b2b30;
  color: #f2f2f2;
  font-size: 12px;
  line-height: 1.55;
  white-space: pre-line;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.28);
}
.address-bar::before {
  content: '';
  top: calc(100% + 5px);
  right: 18px;
  width: 8px;
  height: 8px;
  background: #2b2b30;
  transform: rotate(45deg);
}
.address-bar:hover::after,
.address-bar:hover::before {
  opacity: 1;
  visibility: visible;
  transition-delay: 0.45s;
}
.addr-lock {
  color: var(--text-tertiary);
  flex: none;
}
.addr-input {
  flex: 1;
  min-width: 0;
  border: none;
  outline: none;
  background: transparent;
  font: inherit;
  font-size: 12.5px;
  color: var(--text-primary);
}
.addr-input::placeholder {
  color: var(--text-tertiary);
}
</style>
