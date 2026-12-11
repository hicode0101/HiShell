/** 应用设置（主题/语言/终端外观），持久化 localStorage；文件栏收藏另存后端 sftp_favorites.json */
import { defineStore } from 'pinia'
import { watch } from 'vue'
import { setLanguagePref, type LangPref } from '../i18n'
import { isTauri } from '../api/adapter'
import { sftpFavoritesGet, sftpFavoritesSet, type SftpFavoriteSides } from '../api/backend'

export type ThemeMode = 'light' | 'dark'
/** 终端配色方案：固定深色 / 固定浅色 / 跟随应用主题 */
export type TerminalColorScheme = 'dark' | 'light' | 'followApp'

export interface AppSettings {
  theme: ThemeMode
  accent: string
  language: LangPref
  terminalFontFamily: string
  terminalFontSize: number
  terminalColorScheme: TerminalColorScheme
  /** 实时显示 AI 通过 MCP 执行的操作（主窗口右下角活动面板），默认关闭 */
  mcpShowActivity: boolean
  /** 快速删除：删除服务端文件夹时优先 exec rm -rf；关闭则仅走并发 SFTP 删除，默认开启 */
  fastDelete: boolean
}

export type SftpSide = 'local' | 'remote'
/** 文件栏收藏表：键为连接配置 id（profileId），同一配置开出的标签共用一份；无配置标签兜底 default */
export type SftpFavorites = Record<string, SftpFavoriteSides>

const LS_KEY = 'hishell.settings'

export const ACCENT_PRESETS = ['#005fb8', '#0078d4', '#00b294', '#498205', '#c239b3', '#ca5010', '#744da9', '#c42b1c']

function defaults(): AppSettings {
  return {
    theme: 'light',
    accent: '#005fb8',
    language: 'system',
    terminalFontFamily: "'Cascadia Mono', 'Cascadia Code', Consolas, monospace",
    terminalFontSize: 14,
    terminalColorScheme: 'dark',
    mcpShowActivity: false,
    fastDelete: true,
  }
}

function load(): AppSettings {
  try {
    const raw = localStorage.getItem(LS_KEY)
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<AppSettings> & { sftpFavorites?: unknown }
      // 收藏已迁至后端 sftp_favorites.json：从 localStorage 剥离，避免旧数据随 patch 回写
      delete parsed.sftpFavorites
      return { ...defaults(), ...parsed }
    }
  } catch {
    /* ignore */
  }
  return defaults()
}

/** 读取 localStorage 里的旧版收藏并归一化为分桶结构（更早版本为全局一份，包进 default 桶） */
function loadLegacyFavorites(): SftpFavorites | null {
  try {
    const raw = localStorage.getItem(LS_KEY)
    if (!raw) return null
    const fav = (JSON.parse(raw) as { sftpFavorites?: unknown }).sftpFavorites
    if (!fav || typeof fav !== 'object') return null
    const obj = fav as Record<string, unknown>
    const normalized: SftpFavorites = Array.isArray((obj as { local?: unknown }).local)
      ? { default: obj as SftpFavoriteSides }
      : (fav as SftpFavorites)
    const hasData = Object.values(normalized).some((b) => b.local?.length || b.remote?.length)
    return hasData ? normalized : null
  } catch {
    return null
  }
}

/** 清除 localStorage 中残留的旧收藏字段（迁移完成后调用） */
function stripLegacyFavorites() {
  try {
    const raw = localStorage.getItem(LS_KEY)
    if (!raw) return
    const parsed = JSON.parse(raw) as Record<string, unknown>
    if ('sftpFavorites' in parsed) {
      delete parsed.sftpFavorites
      localStorage.setItem(LS_KEY, JSON.stringify(parsed))
    }
  } catch {
    /* ignore */
  }
}

export const useSettingsStore = defineStore('settings', {
  state: () => ({
    s: load() as AppSettings,
    settingsNav: 'appearance',
    sftpFavorites: {} as SftpFavorites,
    /** 快速连接等临时配置 id：其收藏仅保留在内存，persistSftpFavorites 时剔除 */
    ephemeralFavKeys: {} as Record<string, true>,
  }),
  getters: {
    theme: (st) => st.s.theme,
    accent: (st) => st.s.accent,
  },
  actions: {
    /** 设置页当前子选项卡（内存态）：切换主 tab 不丢失，关 tab 随会话走 */
    setSettingsNav(id: string) {
      this.settingsNav = id
    },
    patch(p: Partial<AppSettings>) {
      this.s = { ...this.s, ...p }
      localStorage.setItem(LS_KEY, JSON.stringify(this.s))
    },
    /** 启动时加载收藏（Tauri 读后端 sftp_favorites.json；发现 localStorage 旧数据则一次性迁入） */
    async initSftpFavorites() {
      const legacy = loadLegacyFavorites()
      if (isTauri) {
        let stored: SftpFavorites = {}
        try {
          stored = await sftpFavoritesGet()
        } catch (e) {
          console.warn('读取收藏失败', e)
        }
        // 后端文件为空且 localStorage 有旧收藏时迁移；合并式写入兼顾初始化期间的新收藏
        if (!Object.keys(stored).length && legacy) {
          this.sftpFavorites = { ...this.sftpFavorites, ...legacy }
          this.persistSftpFavorites()
        } else {
          this.sftpFavorites = { ...this.sftpFavorites, ...stored }
        }
      } else {
        // 浏览器预览：仅内存态
        this.sftpFavorites = { ...this.sftpFavorites, ...(legacy ?? {}) }
      }
      if (legacy) stripLegacyFavorites()
    },
    /** 某连接配置某侧的收藏列表（无收藏返回空数组） */
    sftpFavoritesOf(key: string, side: SftpSide): string[] {
      return this.sftpFavorites[key]?.[side] ?? []
    },
    /** 收藏/取消收藏路径（已收藏则移除），返回 true = 新增收藏 */
    toggleSftpFavorite(key: string, side: SftpSide, path: string): boolean {
      const bucket = this.sftpFavorites[key] ?? (this.sftpFavorites[key] = { local: [], remote: [] })
      const list = bucket[side]
      const idx = list.indexOf(path)
      if (idx >= 0) list.splice(idx, 1)
      else list.push(path)
      this.persistSftpFavorites()
      return idx < 0
    },
    /** 从收藏列表中删除指定路径 */
    removeSftpFavorite(key: string, side: SftpSide, path: string) {
      const list = this.sftpFavorites[key]?.[side]
      const idx = list?.indexOf(path) ?? -1
      if (!list || idx < 0) return
      list.splice(idx, 1)
      this.persistSftpFavorites()
    },
    /** 标记临时配置（快速连接）：其收藏只留内存，不落盘 */
    markEphemeralFavKey(key: string) {
      this.ephemeralFavKeys[key] = true
    },
    /** 删除连接配置时清理其收藏，避免残留孤儿数据 */
    removeSftpFavoritesFor(key: string) {
      if (!this.sftpFavorites[key]) return
      delete this.sftpFavorites[key]
      delete this.ephemeralFavKeys[key]
      this.persistSftpFavorites()
    },
    persistSftpFavorites() {
      // 逐桶拷贝出新引用保证响应式更新；临时配置（快速连接）的桶只留内存不落盘
      const mem: SftpFavorites = {}
      const disk: SftpFavorites = {}
      for (const [k, v] of Object.entries(this.sftpFavorites)) {
        const copy = { local: [...v.local], remote: [...v.remote] }
        mem[k] = copy
        if (!this.ephemeralFavKeys[k]) disk[k] = copy
      }
      this.sftpFavorites = mem
      if (isTauri) sftpFavoritesSet(disk).catch((e) => console.warn('保存收藏失败', e))
    },
    applyToDocument() {
      const apply = () => {
        document.documentElement.dataset.theme = this.s.theme
        document.documentElement.style.setProperty('--accent', this.s.accent)
        // 深色主题下 accent 文字反色
        document.documentElement.style.setProperty(
          '--accent-text-on',
          this.s.theme === 'dark' ? '#002744' : '#ffffff',
        )
        // 语言：同步到 i18n 内核（t() 响应式刷新全部界面文案）
        setLanguagePref(this.s.language)
      }
      apply()
      watch(
        () => ({ ...this.s }),
        () => apply(),
        { deep: true },
      )
    },
  },
})
