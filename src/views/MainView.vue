<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import TitleBar from '../components/TitleBar.vue'
import MenuBar from '../components/MenuBar.vue'
import ToolBar from '../components/ToolBar.vue'
import TabStrip from '../components/TabStrip.vue'
import SessionToolbar from '../components/SessionToolbar.vue'
import StatusBar from '../components/StatusBar.vue'
import TerminalPane from '../components/terminal/TerminalPane.vue'
import SftpView from '../components/sftp/SftpView.vue'
import ConnectDialog from '../components/connect/ConnectDialog.vue'
import SerialDialog from '../components/connect/SerialDialog.vue'
import TelnetDialog from '../components/connect/TelnetDialog.vue'
import PortForwardDialog from '../components/ports/PortForwardDialog.vue'
import PromptDialog from '../components/PromptDialog.vue'
import ImportDialog from '../components/import/ImportDialog.vue'
import QuickConnectDialog from '../components/connect/QuickConnectDialog.vue'
import SessionManagerDialog from '../components/SessionManagerDialog.vue'
import LocalSessionDialog from '../components/LocalSessionDialog.vue'
import UserKeysDialog from '../components/UserKeysDialog.vue'
import SettingsView from './SettingsView.vue'
import McpActivityPanel from '../components/McpActivityPanel.vue'
import { FButton, FDialog, FTextBox, FConfirmDialog, toast } from '../ui'
import { useSessionsStore } from '../stores/sessions'
import { useTransfersStore } from '../stores/transfers'
import { useProfilesStore } from '../stores/profiles'
import { useSettingsStore } from '../stores/settings'
import { defaultProfile, type SessionTab } from '../api/types'
import { appInfo, openConfigDir, openUrl } from '../api/backend'
import { t } from '../i18n'
import { tauriWindow } from '../api/adapter'
import { joinLocalPath } from '../api/localpath'
import { useOverwriteConfirm } from '../ui/overwriteConfirm'
import { COPY_SHORTCUT, PASTE_SHORTCUT } from '../utils/platform'

const sessions = useSessionsStore()
const profiles = useProfilesStore()
const settings = useSettingsStore()

/* ---------- 命令调度 ---------- */

const renameDialogOpen = ref(false)
const renameValue = ref('')
const aboutOpen = ref(false)
const importDialogOpen = ref(false)
const serialDialogOpen = ref(false)
const telnetDialogOpen = ref(false)
const sessionManagerOpen = ref(false)
const localSessionsOpen = ref(false)
/** 正在重命名的目标标签 id（右键菜单指定，可能与当前激活标签不同） */
const renameTargetId = ref('')
const userKeysOpen = ref(false)
const hotkeysOpen = ref(false)
const quickOpen = ref(false)
const quickInfo = ref<{ username: string; host: string; port: number } | null>(null)
/** 按 SSH 会话标签 id 索引各自的 SftpView 实例（供工具菜单快捷上传/下载读取当前标签状态） */
const sftpRefs = new Map<string, InstanceType<typeof SftpView>>()
function setSftpRef(tabId: string, el: unknown) {
  if (el) sftpRefs.set(tabId, el as InstanceType<typeof SftpView>)
  else sftpRefs.delete(tabId)
}
function activeSftp(): InstanceType<typeof SftpView> | undefined {
  const id = sessions.activeTab?.id
  return id ? sftpRefs.get(id) : undefined
}
/** 后端真实版本号（关于界面显示用，随程序集版本走） */
const appVersion = ref('')

onMounted(() => {
  appInfo()
    .then((i) => (appVersion.value = i.version))
    .catch(() => {})
})

/** 向当前激活标签派发终端命令（清屏/复制/粘贴/全选/搜索） */
function activeTabCommand(cmd: string) {
  const tab = sessions.activeTab
  if (!tab) return
  window.dispatchEvent(new CustomEvent('hishell-tab-command', { detail: { tabId: tab.id, cmd } }))
}

/** 关于对话框：官网链接用系统默认浏览器打开 */
function openSite() {
  openUrl(t('main.aboutUrl')).catch((e) => toast(String(e), 'error'))
}

function command(raw: string) {
  // 携带参数的命令：name:payload
  const idx = raw.indexOf(':')
  const name = idx >= 0 ? raw.slice(0, idx) : raw
  const payload = idx >= 0 ? raw.slice(idx + 1) : ''

  switch (name) {
    case 'new-connection':
      sessions.openConnectDialog()
      break
    case 'quick-connect': {
      // payload 是 ToolBar 解析好的信息（JSON）；直接弹快速连接对话框（认证方式可选，配置为临时）
      try {
        quickInfo.value = JSON.parse(payload)
      } catch {
        quickInfo.value = null
      }
      if (!quickInfo.value) return
      quickOpen.value = true
      break
    }
    case 'new-sftp': {
      const first = profiles.profiles[0]
      if (!first) {
        toast(t('main.noProfileForSftp'), 'error')
        sessions.openConnectDialog()
        return
      }
      const tab = sessions.createSession(first)
      sessions.setViewMode(tab.id, 'sftp')
      break
    }
    case 'new-local':
      sessions.createLocalTab()
      break
    case 'new-serial':
      serialDialogOpen.value = true
      break
    case 'new-telnet':
      telnetDialogOpen.value = true
      break
    case 'import-sessions':
      importDialogOpen.value = true
      break
    case 'open-config-dir':
      openConfigDir().catch((e) => toast(String(e), 'error'))
      break
    case 'reconnect': {
      const tab = sessions.activeTab
      if (tab && (tab.kind === 'serial' || tab.kind === 'telnet')) {
        // serial/telnet：按标签存档的连接参数原样重开
        toast(t('main.reconnecting', { host: tab.title }))
        sessions.reconnectProto(tab.id).catch((e) => toast(t('main.reconnectFailed', { reason: String(e) }), 'error'))
      } else if (tab?.profileId) {
        // 快速连接的临时配置不进前端列表，这里不能查 profiles.byId 做门禁，
        // 直接凭 profileId 重连（后端按 id 读盘），失败时给出可见错误
        toast(t('main.reconnecting', { host: tab.title }))
        sessions.reconnect(tab.id).catch((e) => toast(t('main.reconnectFailed', { reason: String(e) }), 'error'))
      } else if (tab) {
        toast(t('main.noProfileForReconnect'), 'error')
      }
      break
    }
    case 'disconnect': {
      const tab = sessions.activeTab
      if (tab) {
        sessions.disconnectById(tab.id)
        toast(t('main.disconnected'))
      }
      break
    }
    case 'view-terminal':
      if (sessions.activeTab?.kind === 'session') sessions.setViewMode(sessions.activeTab.id, 'terminal')
      break
    case 'view-sftp': {
      const tab = sessions.activeTab
      if (tab?.kind !== 'session') {
        toast(t('main.noSessionForSftp'), 'error')
        break
      }
      // SFTP 需要真实通道：仅已连接会话可切换到「文件」视图
      if (tab.status !== 'connected') {
        toast(t('sftp.needConnected'), 'error')
        break
      }
      sessions.setViewMode(tab.id, 'sftp')
      break
    }
    case 'open-settings':
      sessions.openSettings()
      break
    case 'theme-light':
      settings.patch({ theme: 'light' })
      break
    case 'theme-dark':
      settings.patch({ theme: 'dark' })
      break
    case 'tab-next':
      sessions.cycleTab(1)
      break
    case 'tab-prev':
      sessions.cycleTab(-1)
      break
    case 'tab-close':
      if (sessions.activeTabId) sessions.closeTab(sessions.activeTabId)
      break
    case 'tab-close-others':
      if (sessions.activeTabId) sessions.closeOthers(sessions.activeTabId)
      break
    case 'activate-tab':
      sessions.activate(payload)
      break
    case 'rename-tab':
      renameTargetId.value = payload
      renameValue.value = sessions.tabs.find((t) => t.id === payload)?.title ?? ''
      renameDialogOpen.value = true
      break
    case 'confirm-rename':
      sessions.renameTab(renameTargetId.value || sessions.activeTabId, renameValue.value)
      renameDialogOpen.value = false
      break
    case 'edit-copy':
      activeTabCommand('copy')
      break
    case 'edit-paste':
      activeTabCommand('paste')
      break
    case 'edit-clear':
      activeTabCommand('clear')
      break
    case 'edit-select-all':
      activeTabCommand('select-all')
      break
    case 'help-hotkeys':
      hotkeysOpen.value = true
      break
    case 'session-manager':
      sessionManagerOpen.value = true
      break
    case 'local-sessions':
      localSessionsOpen.value = true
      break
    case 'user-keys':
      userKeysOpen.value = true
      break
    case 'forward-manager':
    case 'ports-manager': {
      if (sessions.activeTab?.kind === 'session') sessions.openPortsDialog()
      else toast(t('main.noSessionForSftp'), 'error')
      break
    }
    case 'quick-upload':
      quickUpload()
      break
    case 'quick-download':
      quickDownload()
      break
    case 'exit':
      tauriWindow().then((w) => w?.close())
      break
    case 'about':
      aboutOpen.value = true
      break
    case 'open-site':
      openSite()
      break
    default:
      if (name && !raw.includes(':')) toast(t('main.later', { name }))
  }
}

function onWindowCommand(e: Event) {
  command((e as CustomEvent<string>).detail)
}

/* ---------- 快捷上传/下载（工具菜单） ---------- */

const transfersStore = useTransfersStore()

/** 覆盖确认（快捷上传/下载目标端存在同名条目时先弹框） */
const {
  open: owOpen,
  message: owMessage,
  ensure: ensureOverwrite,
  settle: settleOverwrite,
} = useOverwriteConfirm()

/** 需要一个已连接的 SSH 会话（SFTP 视图可用时才可取到远程路径） */
function connectedSession() {
  const tab = sessions.activeTab
  if (!tab || tab.kind !== 'session' || tab.status !== 'connected' || tab.sid === undefined) {
    toast(t('main.needConnectedSession'), 'error')
    return null
  }
  return tab
}

async function quickUpload() {
  const tab = connectedSession()
  if (!tab) return
  const remotePath = activeSftp()?.getRemotePath()
  if (!remotePath) {
    toast(t('main.needConnectedSession'), 'error')
    return
  }
  const { open } = await import('@tauri-apps/plugin-dialog')
  const files = await open({ multiple: true, title: t('sftp.upload') })
  if (!files) return
  const list = Array.isArray(files) ? files : [files]
  const items = list.map((f) => {
    const name = f.split(/[\\/]/).pop() ?? f
    return {
      sid: tab.sid,
      name,
      isDir: false,
      direction: 'upload' as const,
      localPath: f,
      remotePath: `${remotePath.replace(/\/+$/, '')}/${name}`,
      total: 1,
    }
  })
  // 远程端已存在同名条目 → 确认后才继续
  if (!(await ensureOverwrite(items))) return
  for (const it of items) await transfersStore.submit(it)
  toast(t('sftp.paneLoadingToastUp', { n: list.length }), 'success')
}

async function quickDownload() {
  const tab = connectedSession()
  if (!tab) return
  const targets = activeSftp()?.getRemoteSelection() ?? []
  if (!targets.length) {
    toast(t('main.noSelectionForDownload'), 'error')
    return
  }
  const { open } = await import('@tauri-apps/plugin-dialog')
  const dir = await open({ directory: true, title: t('sftp.download') })
  if (typeof dir !== 'string' || !dir) return
  const remoteDir = activeSftp()?.getRemotePath() ?? '/'
  const items = targets.map((entry) => ({
    sid: tab.sid,
    name: entry.name,
    isDir: entry.kind === 'dir',
    direction: 'download' as const,
    localPath: joinLocalPath(dir, entry.name),
    remotePath: `${remoteDir.replace(/\/+$/, '')}/${entry.name}`,
    total: entry.size || 1,
  }))
  // 本地已存在同名条目 → 确认后才继续
  if (!(await ensureOverwrite(items))) return
  for (const it of items) await transfersStore.submit(it)
  toast(t('sftp.paneLoadingToast', { n: targets.length }), 'success')
}

/* ---------- 全局快捷键 ---------- */

function onKeydown(e: KeyboardEvent) {
  const ctrl = e.ctrlKey || e.metaKey
  if (ctrl && e.key === 'n') {
    e.preventDefault()
    command('new-connection')
  } else if (e.altKey && e.key.toLowerCase() === 'n') {
    e.preventDefault()
    command('new-connection')
  } else if (e.altKey && e.key.toLowerCase() === 'l') {
    e.preventDefault()
    command('new-local')
  } else if (ctrl && e.shiftKey && e.key.toLowerCase() === 'f') {
    e.preventDefault()
    command('view-sftp')
  } else if (ctrl && e.key === 'Tab') {
    e.preventDefault()
    command(e.shiftKey ? 'tab-prev' : 'tab-next')
  } else if (ctrl && e.key.toLowerCase() === 'w') {
    e.preventDefault()
    command('tab-close')
  }
}

onMounted(() => {
  window.addEventListener('hishell-command', onWindowCommand)
  window.addEventListener('keydown', onKeydown)
})
onUnmounted(() => {
  window.removeEventListener('hishell-command', onWindowCommand)
  window.removeEventListener('keydown', onKeydown)
})

/* 启动时仅加载连接配置（供会话管理器/快速连接使用），不自动打开会话 —— 显示欢迎页 */
onMounted(async () => {
  await profiles.init()
})

const activeTab = computed(() => sessions.activeTab)
/** 所有 SSH 会话标签：各自保持独立的 SftpView 实例，确保每个标签的本地/远程路径与导航历史互不干扰 */
const sftpTabs = computed(() => sessions.tabs.filter((t) => t.kind === 'session'))

/** 快捷键一览（与实际实现一致） */
const hotkeyRows = computed(() => [
  { action: t('menus.newConnection'), keys: 'Ctrl+N / Alt+N' },
  { action: t('menus.fileView'), keys: 'Ctrl+Shift+F' },
  { action: t('menus.newLocalTerminal'), keys: 'Alt+L' },
  { action: t('menus.copy'), keys: COPY_SHORTCUT },
  { action: t('menus.paste'), keys: PASTE_SHORTCUT },
  { action: t('menus.tabNext'), keys: 'Ctrl+Tab' },
  { action: t('menus.tabPrev'), keys: 'Ctrl+Shift+Tab' },
  { action: t('menus.tabClose'), keys: 'Ctrl+W' },
  { action: t('menus.clearScreen'), keys: 'Ctrl+L' },
])

/** 终端视图何时隐藏：SSH 会话按视图模式切换；本地终端永远显示终端 */
function isHidden(tab: { kind: SessionTab['kind']; viewMode: SessionTab['viewMode'] }) {
  return tab.kind === 'session' && tab.viewMode !== 'terminal'
}
</script>

<template>
  <div class="main-view">
    <TitleBar />
    <MenuBar @command="command" />
    <ToolBar />
    <TabStrip />

    <div class="main-content">
      <SettingsView v-if="activeTab?.kind === 'settings'" />
      <SessionToolbar v-if="activeTab && activeTab.kind !== 'settings'" :tab="activeTab" />
      <div v-show="activeTab && activeTab.kind !== 'settings'" class="pane-area">
        <!-- 终端按激活标签复用挂载（内部由 terminalRegistry 按 tab.id 切换 DOM）；
             文件视图按 SSH 标签各自独立挂载（v-for + :key），切标签/切设置均不重置各自本地与远程路径 -->
        <TerminalPane
          v-if="activeTab && activeTab.kind !== 'settings'"
          :tab="activeTab"
          :class="{ 'view-hidden': isHidden(activeTab) }"
        />
        <SftpView
          v-for="tab in sftpTabs"
          :key="tab.id"
          :ref="(el) => setSftpRef(tab.id, el)"
          :tab="tab"
          :active="activeTab?.id === tab.id && tab.viewMode === 'sftp'"
          :class="{ 'view-hidden': activeTab?.id !== tab.id || tab.viewMode !== 'sftp' }"
        />
      </div>
      <div v-if="!activeTab" class="empty-state">
        <div class="empty-logo">&gt;_</div>
        <div class="empty-title">{{ t('main.welcome') }}</div>
        <div class="empty-desc">{{ t('main.welcomeDesc') }}</div>
        <div class="empty-actions">
          <FButton variant="accent" icon="plus" @click="command('new-connection')">{{ t('common.newConnection') }}</FButton>
          <FButton icon="folder" @click="command('session-manager')">{{ t('menus.sessionManager') }}</FButton>
          <FButton icon="settings" @click="command('open-settings')">{{ t('main.openSettings') }}</FButton>
        </div>
      </div>
    </div>

    <McpActivityPanel />
    <StatusBar />
    <PortForwardDialog />
    <PromptDialog />
    <ImportDialog v-model:open="importDialogOpen" />
    <SerialDialog v-model:open="serialDialogOpen" />
    <TelnetDialog v-model:open="telnetDialogOpen" />
    <SessionManagerDialog v-model:open="sessionManagerOpen" />
    <LocalSessionDialog v-model:open="localSessionsOpen" />
    <UserKeysDialog v-model:open="userKeysOpen" />
    <QuickConnectDialog v-model:open="quickOpen" :initial="quickInfo" />

    <!-- 覆盖确认：快捷上传/下载目标端存在同名条目时 -->
    <FConfirmDialog
      :open="owOpen"
      :title="t('sftp.overwriteTitle')"
      :message="owMessage"
      :confirm-text="t('sftp.overwriteBtn')"
      @update:open="(v: boolean) => !v && settleOverwrite(false)"
      @confirm="settleOverwrite(true)"
    />
    <!-- 连接对话框需位于会话管理器/用户密钥对话框之上（从列表编辑时叠加打开）；
         从会话管理器的新建/编辑里点「连接」时，同步关闭管理器 -->
    <ConnectDialog @connected="sessionManagerOpen = false" />

    <FDialog v-model:open="hotkeysOpen" :title="t('menus.hotkeys')" :width="480">
      <div class="hotkeys-list">
        <div v-for="h in hotkeyRows" :key="h.action" class="hotkey-row">
          <span>{{ h.action }}</span>
          <span class="hotkey-keys">{{ h.keys }}</span>
        </div>
      </div>
      <template #footer>
        <FButton variant="accent" @click="hotkeysOpen = false">{{ t('common.close') }}</FButton>
      </template>
    </FDialog>

    <FDialog v-model:open="renameDialogOpen" :title="t('tabs.renameTitle')" :width="420">
      <FTextBox v-model="renameValue" :placeholder="t('tabs.renamePlaceholder')" @keydown.enter="command('confirm-rename')" />
      <template #footer>
        <FButton variant="subtle" @click="renameDialogOpen = false">{{ t('common.cancel') }}</FButton>
        <FButton variant="accent" @click="command('confirm-rename')">{{ t('common.confirm') }}</FButton>
      </template>
    </FDialog>

    <FDialog v-model:open="aboutOpen" :title="t('main.aboutTitle')" :width="420">
      <div class="about-body">
        <div class="about-logo">&gt;_</div>
        <div>
          <div class="about-name">
            {{ t('main.aboutName') }}<span v-if="appVersion" class="about-version">{{ appVersion }}</span>
          </div>
          <div class="about-desc">
            <div>{{ t('main.aboutDesc') }}</div>
            <div>
              {{ t('main.aboutSiteLabel') }}：<a class="about-link" href="#" @click.prevent="openSite">{{ t('main.aboutUrl') }}</a>
            </div>
            <div>{{ t('main.aboutAuthor') }}</div>
          </div>
        </div>
      </div>
      <template #footer>
        <FButton variant="accent" @click="aboutOpen = false">{{ t('common.close') }}</FButton>
      </template>
    </FDialog>
  </div>
</template>

<style scoped>
.main-view {
  height: 100%;
  display: flex;
  flex-direction: column;
  background: transparent;
}
.main-content {
  flex: 1;
  min-height: 0;
  background: var(--bg-base);
  position: relative;
  display: flex;
  flex-direction: column;
}
.main-content > :not(.session-toolbar) {
  flex: 1;
  min-height: 0;
}
.pane-area {
  flex: 1;
  min-height: 0;
  position: relative;
}
.pane-area > * {
  height: 100%;
}
.pane-area > .view-hidden {
  display: none !important;
}
.empty-state {
  height: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
}
.empty-logo {
  width: 72px;
  height: 72px;
  border-radius: 16px;
  background: var(--accent);
  color: var(--accent-text-on);
  font-family: 'Cascadia Mono', Consolas, monospace;
  font-size: 26px;
  font-weight: 700;
  display: flex;
  align-items: center;
  justify-content: center;
  margin-bottom: 6px;
}
.empty-title {
  font-size: 20px;
  font-weight: 600;
}
.empty-desc {
  color: var(--text-secondary);
  font-size: 13px;
  margin-bottom: 14px;
}
.empty-actions {
  display: flex;
  gap: 10px;
}
.about-body {
  display: flex;
  gap: 16px;
  align-items: flex-start;
}
.about-logo {
  width: 56px;
  height: 56px;
  border-radius: 12px;
  background: var(--accent);
  color: var(--accent-text-on);
  font-family: 'Cascadia Mono', Consolas, monospace;
  font-size: 20px;
  font-weight: 700;
  display: flex;
  align-items: center;
  justify-content: center;
  flex: none;
}
.about-name {
  font-weight: 600;
  margin-bottom: 6px;
}
.about-version {
  margin-left: 8px;
  font-size: 12px;
  font-weight: 500;
  color: var(--text-tertiary);
  font-family: 'Cascadia Mono', Consolas, monospace;
}
.hotkeys-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.hotkey-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 7px 6px;
  border-radius: var(--radius-sm);
  font-size: 12.5px;
}
.hotkey-row:hover {
  background: var(--bg-alt-hover);
}
.hotkey-keys {
  font-family: 'Cascadia Mono', Consolas, monospace;
  font-size: 11.5px;
  color: var(--text-secondary);
  background: var(--bg-alt-pressed);
  padding: 2px 8px;
  border-radius: 4px;
}
.about-desc {
  color: var(--text-secondary);
  font-size: 12.5px;
  line-height: 1.7;
}
.about-link {
  color: var(--accent);
  text-decoration: none;
  cursor: pointer;
  word-break: break-all;
}
.about-link:hover {
  text-decoration: underline;
}
</style>
