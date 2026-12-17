/** 传输队列：tauri 环境由后端事件驱动进度；浏览器环境用模拟定时器 */
import { defineStore } from 'pinia'
import { isTauri } from '../api/adapter'
import { sftpRmCancel, sftpRmFetchDone, sftpRmStart, transferCancel, transferEnqueue, transferPause, transferResume, type EnqueueItem, type RmStarted } from '../api/backend'
import type { TransferDirection, TransferItem, TransferStatus } from '../api/types'
import { formatBytes, formatDuration } from '../utils/format'
import { t } from '../i18n'
import { useSettingsStore } from './settings'

function transferTid(frontendId: string): number {
  return Number(frontendId.replace('xfer-', ''))
}

let nextId = 1

interface StoredTransfer extends TransferItem {
  /** 目录批次任务：retry 时按目录整体重新入队（后端展开/续传都在批次内处理） */
  isDir?: boolean
  timer?: number
}

/** 后台删除任务（远程递归删除在后台执行，队列行展示已删计数，可取消） */
export interface RmTask {
  id: string
  rid: number
  sid?: number
  /** 路径末段，列表显示用 */
  name: string
  path: string
  /** 服务器端 rm -rf 快速通道 */
  fastPath: boolean
  deleted: number
  /** 正在删除的路径（进度事件携带） */
  current: string
  status: 'running' | 'done' | 'cancelled' | 'failed'
  error?: string
  startedAt: number
  elapsedMs: number
}

function rmTid(frontendId: string): number {
  return Number(frontendId.replace('rm-', ''))
}

export const useTransfersStore = defineStore('transfers', {
  state: () => ({
    items: [] as StoredTransfer[],
    /** 后台删除任务（与传输条目分列，展示与操作逻辑不同） */
    rmItems: [] as RmTask[],
    /** sid 标记日志归属的会话；组件按当前 tab 的 sid 过滤展示 */
    logs: [] as { time: string; text: string; kind: 'info' | 'error' | 'success'; sid?: number }[],
    expanded: true,
    /** 传输列表区域高度（px），拖顶部边框线调整；收起时不占用 */
    queueHeight: 210,
    activeTab: 'transfer' as 'transfer' | 'log',
  }),
  getters: {
    runningCount: (st) =>
      st.items.filter((i) => i.status === 'running' || i.status === 'queued').length +
      st.rmItems.filter((i) => i.status === 'running').length,
    totalCount: (st) => st.items.length + st.rmItems.length,
    hasActive(): boolean {
      return this.runningCount > 0
    },
  },
  actions: {
    log(text: string, kind: 'info' | 'error' | 'success' = 'info', sid?: number) {
      const time = new Date().toLocaleTimeString('zh-CN', { hour12: false })
      this.logs.unshift({ time, text, kind, sid })
      if (this.logs.length > 500) this.logs.pop()
    },
    /** tauri 真实传输：调后端入队，展开结果建条目，进度由事件驱动 */
    async enqueueReal(sid: number, item: EnqueueItem, name: string) {
      try {
        const results = await transferEnqueue(item)
        for (const r of results) {
          const it: StoredTransfer = {
            id: `xfer-${r.tid}`,
            name,
            direction: item.direction,
            isDir: item.isDir,
            localPath: r.localPath,
            remotePath: r.remotePath,
            total: Math.max(r.size, 1),
            transferred: 0,
            speed: 0,
            startedAt: Date.now(),
            elapsedMs: 0,
            status: 'running',
            sid,
          }
          this.items.unshift(it)
        }
        this.log(
          item.direction === 'upload'
            ? t('transfer.log.enqueuedUp', { name, size: formatBytes(item.size) })
            : t('transfer.log.enqueuedDown', { name, size: formatBytes(item.size) }),
          'info',
          sid,
        )
        this.expanded = true
      } catch (e) {
        this.log(`${name}: ${String(e)}`, 'error', sid)
      }
    },

    /** 远程后台删除：调后端启动任务并建队列条目，进度由 delete-progress 事件驱动 */
    async startRm(sid: number, path: string, name: string) {
      let started: RmStarted
      try {
        started = await sftpRmStart(sid, path, useSettingsStore().s.fastDelete)
      } catch (e) {
        this.log(`${name}: ${String(e)}`, 'error', sid)
        throw e
      }
      this.rmItems.unshift({
        id: `rm-${started.rid}`,
        rid: started.rid,
        sid,
        name,
        path,
        fastPath: started.mode === 'shell',
        deleted: 0,
        current: path,
        status: 'running',
        startedAt: Date.now(),
        elapsedMs: 0,
      })
      this.log(t('transfer.log.rmEnqueued', { name }), 'info', sid)
      this.expanded = true
      // 对账：小目录 rm -rf 可能在建行前就完成，delete-done 事件先到被丢弃，拉一次终态兜底
      try {
        const done = await sftpRmFetchDone(started.rid)
        if (done) this.applyRmDone(done.rid, done.ok, done.deleted, done.error)
      } catch {
        /* 任务仍在运行属预期（返回 null / 报错都交给事件驱动） */
      }
    },

    /** 后端删除进度事件（终态条目不再回落为进行中） */
    applyRmProgress(rid: number, deleted: number, current: string) {
      const it = this.rmItems.find((i) => i.rid === rid)
      if (!it || it.status !== 'running') return
      const now = Date.now()
      it.deleted = deleted
      it.current = current
      it.elapsedMs = now - it.startedAt
      it.status = 'running'
    },

    /** 后端删除完成事件 */
    applyRmDone(rid: number, ok: boolean, deleted: number, error?: string) {
      const it = this.rmItems.find((i) => i.rid === rid)
      if (!it) return
      // 已完成不重复处理；已取消仅在快速通道实际跑完（rm -rf 无法中断，ok 改判为完成）时覆盖
      if (it.status === 'done' || (it.status === 'cancelled' && !ok)) return
      it.deleted = deleted
      it.elapsedMs = Date.now() - it.startedAt
      if (ok) {
        it.status = 'done'
        if (it.fastPath && deleted === 0) {
          this.log(t('transfer.log.rmDoneFast', { name: it.name, duration: formatDuration(it.elapsedMs) }), 'success', it.sid)
        } else {
          this.log(t('transfer.log.rmDone', { name: it.name, n: deleted, duration: formatDuration(it.elapsedMs) }), 'success', it.sid)
        }
      } else if (error && error.includes('取消')) {
        it.status = 'cancelled'
        this.log(t('transfer.log.rmCancelled', { name: it.name, n: deleted }), 'error', it.sid)
      } else {
        it.status = 'failed'
        it.error = error
        this.log(`${it.name}: ${error ?? 'unknown'}`, 'error', it.sid)
      }
    },

    /** 取消后台删除任务（已删部分不可恢复，剩余保留） */
    cancelRm(id: string) {
      const it = this.rmItems.find((i) => i.id === id)
      if (!it || it.status !== 'running') return
      sftpRmCancel(rmTid(id)).catch(() => {})
      it.status = 'cancelled'
      it.elapsedMs = Date.now() - it.startedAt
      this.log(t('transfer.log.rmCancelled', { name: it.name, n: it.deleted }), 'error', it.sid)
    },

    /** 后端进度事件 */
    applyProgress(frontendId: string, transferred: number, total: number) {
      const it = this.items.find((i) => i.id === frontendId)
      if (!it) return
      const now = Date.now()
      const dt = (now - it.startedAt - it.elapsedMs) / 1000
      if (dt > 0.05) it.speed = Math.max(0, (transferred - it.transferred) / dt)
      it.transferred = transferred
      it.total = Math.max(total, it.transferred)
      it.elapsedMs = now - it.startedAt
      it.status = 'running'
    },

    /** 后端完成事件 */
    applyDone(frontendId: string, ok: boolean, error?: string) {
      const it = this.items.find((i) => i.id === frontendId)
      if (!it) return
      it.elapsedMs = Date.now() - it.startedAt
      if (ok) {
        it.transferred = it.total
        it.speed = 0
        it.status = 'done'
        this.log(t('transfer.log.done', { name: it.name, duration: formatDuration(it.elapsedMs) }), 'success', it.sid)
      } else if (error && error.includes('取消')) {
        it.status = 'cancelled'
        this.log(t('transfer.log.cancelled', { name: it.name }), 'error', it.sid)
      } else {
        it.status = 'failed'
        // 失败原因保留在条目上，队列行状态列悬停可见
        it.error = error
        this.log(`${it.name}: ${error ?? 'unknown'}`, 'error', it.sid)
      }
    },

    enqueue(opts: {
      name: string
      direction: TransferDirection
      localPath: string
      remotePath: string
      total: number
      startPaused?: boolean
      sid?: number
    }) {
      const item: StoredTransfer = {
        id: `xfer-${nextId++}`,
        name: opts.name,
        direction: opts.direction,
        localPath: opts.localPath,
        remotePath: opts.remotePath,
        total: Math.max(opts.total, 1024),
        transferred: 0,
        speed: 0,
        startedAt: Date.now(),
        elapsedMs: 0,
        status: opts.startPaused ? 'paused' : 'queued',
        sid: opts.sid,
      }
      this.items.unshift(item)
      this.log(
        opts.direction === 'upload'
          ? t('transfer.log.enqueuedUp', { name: opts.name, size: formatBytes(opts.total) })
          : t('transfer.log.enqueuedDown', { name: opts.name, size: formatBytes(opts.total) }),
        'info',
        opts.sid,
      )
      this.expanded = true
      if (!opts.startPaused) this.start(item.id)
      return item.id
    },

    /** 统一入口：tauri → 后端；浏览器 → 模拟。返回首条任务 id（便于跟踪完成状态） */
    async submit(opts: {
      sid?: number
      name: string
      direction: TransferDirection
      localPath: string
      remotePath: string
      total: number
      isDir: boolean
    }): Promise<string | undefined> {
      if (isTauri) {
        // 桌面模式必须有真实通道：无 sid 绝不落入浏览器模拟路径（否则假进度、假成功）
        if (opts.sid === undefined) {
          this.log(t('transfer.log.noChannel', { name: opts.name }), 'error', opts.sid)
          return undefined
        }
        await this.enqueueReal(opts.sid, {
          sid: opts.sid,
          direction: opts.direction,
          isDir: opts.isDir,
          size: opts.total,
          localPath: opts.localPath,
          remotePath: opts.remotePath,
        }, opts.name)
        const first = this.items.find((i) => i.name === opts.name && i.localPath === opts.localPath)
        return first?.id
      }
      return this.enqueue(opts)
    },
    start(id: string) {
      // 从响应式数组中取代理对象，直接改原始对象不会触发视图更新
      const it = this.items.find((i) => i.id === id)
      if (!it || it.timer) return
      it.status = 'running'
      // 模拟传输速率：8~14 MB/s
      const base = 8_000_000 + Math.random() * 6_000_000
      it.timer = window.setInterval(() => {
        if (it.status !== 'running') {
          window.clearInterval(it.timer)
          it.timer = undefined
          return
        }
        const remaining = it.total - it.transferred
        const step = Math.min(remaining, base / 10 + (Math.random() * base) / 20)
        it.transferred += step
        it.speed = step * 10
        it.elapsedMs = Date.now() - it.startedAt
        if (it.transferred >= it.total) {
          this.finish(it.id, 'done')
        }
      }, 100)
    },
    pause(id: string) {
      const it = this.items.find((i) => i.id === id)
      if (it && it.status === 'running') {
        it.status = 'paused'
        this.log(t('transfer.log.paused', { name: it.name }), 'error', it.sid)
        if (isTauri) transferPause(transferTid(id)).catch(() => {})
      }
    },
    resume(id: string) {
      const it = this.items.find((i) => i.id === id)
      if (it && it.status === 'paused') {
        it.startedAt = Date.now() - it.elapsedMs
        if (isTauri) {
          transferResume(transferTid(id)).catch(() => {})
          it.status = 'running'
        } else {
          this.start(id)
        }
      }
    },
    cancel(id: string) {
      const it = this.items.find((i) => i.id === id)
      if (it && (it.status === 'running' || it.status === 'queued' || it.status === 'paused')) {
        if (isTauri) {
          transferCancel(transferTid(id)).catch(() => {})
          this.finish(id, 'cancelled')
        } else {
          this.finish(id, 'cancelled')
        }
      }
    },
    /** 断点续传重试：失败/取消的任务以 resume 重新入队（目标端已有部分文件时从偏移继续） */
    async retry(id: string) {
      const old = this.items.find((i) => i.id === id)
      if (!old || !isTauri || old.sid === undefined) return
      if (old.status !== 'failed' && old.status !== 'cancelled') return
      // 原任务已结束后端清理；保留条目作占位，拿新 tid 继续驱动进度
      try {
        const results = await transferEnqueue({
          sid: old.sid,
          direction: old.direction,
          isDir: old.isDir ?? false,
          size: old.total,
          localPath: old.localPath,
          remotePath: old.remotePath,
          resume: true,
        })
        const r = results[0]
        if (!r) return
        old.id = `xfer-${r.tid}`
        old.status = 'running'
        old.transferred = 0
        old.speed = 0
        old.startedAt = Date.now()
        old.elapsedMs = 0
        old.error = undefined
        this.log(t('transfer.log.resuming', { name: old.name }), 'info', old.sid)
      } catch (e) {
        this.log(`${old.name}: ${String(e)}`, 'error', old.sid)
      }
    },
    finish(id: string, status: TransferStatus) {
      const it = this.items.find((i) => i.id === id)
      if (!it) return
      if (it.timer) {
        window.clearInterval(it.timer)
        it.timer = undefined
      }
      it.status = status
      if (status === 'done') {
        it.speed = 0
        this.log(t('transfer.log.done', { name: it.name, duration: formatDuration(it.elapsedMs) }), 'success', it.sid)
      } else if (status === 'cancelled') {
        this.log(t('transfer.log.cancelled', { name: it.name }), 'error', it.sid)
      }
    },
    /** 清理已完成条目；传入 sid 时只清理该会话的（面板按钮按当前 tab 操作） */
    clearFinished(sid?: number) {
      const finished = (i: StoredTransfer) => i.status === 'done' || i.status === 'cancelled' || i.status === 'failed'
      const rmFinished = (i: RmTask) => i.status !== 'running'
      const matchSid = (i: { sid?: number }) => sid === undefined || i.sid === sid
      this.items = this.items.filter((i) => !matchSid(i) || !finished(i))
      this.rmItems = this.rmItems.filter((i) => !matchSid(i) || !rmFinished(i))
    },
  },
})
