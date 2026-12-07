<script setup lang="ts">
/**
 * Telnet 连接对话框：主机 + 端口（默认 23，RFC 854 标准端口）。
 * 连接后的协议协商由后端 telnet 模块自动完成（对齐 tabby-telnet）。
 */
import { computed, reactive, ref, watch } from 'vue'
import { FButton, FTextBox, FDialog, toast } from '../../ui'
import { useSessionsStore } from '../../stores/sessions'
import { isTauri } from '../../api/adapter'
import { isValidHost, isValidPort } from '../../utils/validate'
import { t } from '../../i18n'
import type { TelnetOpenOpts } from '../../api/types'

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ (e: 'update:open', v: boolean): void; (e: 'connected'): void }>()

const sessions = useSessionsStore()
const showErr = ref(false)
const form = reactive({ host: '', port: '23' })

const errs = computed(() => {
  const e: Record<string, string> = {}
  if (!form.host.trim()) e.host = t('connect.hostRequired')
  else if (!isValidHost(form.host)) e.host = t('validate.hostInvalid')
  if (!isValidPort(form.port)) e.port = t('validate.portInvalid')
  return e
})

watch(
  () => props.open,
  (v) => {
    if (!v) return
    showErr.value = false
    form.host = ''
    form.port = '23'
  },
)

function validate(): boolean {
  showErr.value = true
  if (Object.keys(errs.value).length) {
    toast(Object.values(errs.value)[0]!, 'error')
    return false
  }
  return true
}

function confirm() {
  if (!validate()) return
  if (!isTauri) {
    toast(t('main.mockOnly'), 'info')
    return
  }
  const opts: TelnetOpenOpts = { host: form.host.trim(), port: Number(form.port) }
  sessions.createTelnetSession(opts)
  emit('update:open', false)
  emit('connected')
}
</script>

<template>
  <FDialog :open="open" :title="t('connect.telnetTitle')" :width="480" @update:open="(v) => emit('update:open', v)">
    <div class="cd-grid">
      <span class="cd-label">{{ t('connect.host') }}</span>
      <FTextBox
        v-model="form.host"
        :placeholder="t('connect.hostPlaceholder')"
        :class="{ 'cd-invalid': showErr && errs.host }"
      />
      <span class="cd-label">{{ t('connect.port') }}</span>
      <FTextBox
        v-model="form.port"
        :placeholder="t('connect.telnetPortPlaceholder')"
        :class="{ 'cd-invalid': showErr && errs.port }"
      />
    </div>

    <template #footer>
      <FButton variant="subtle" @click="emit('update:open', false)">{{ t('common.cancel') }}</FButton>
      <FButton variant="accent" @click="confirm">{{ t('common.connect') }}</FButton>
    </template>
  </FDialog>
</template>

<style scoped>
.cd-grid {
  display: grid;
  grid-template-columns: 110px 1fr;
  gap: 10px 12px;
  align-items: center;
}
.cd-label {
  font-size: 12.5px;
  color: var(--text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.cd-invalid :deep(input),
.cd-invalid {
  border-color: var(--danger) !important;
}
</style>
