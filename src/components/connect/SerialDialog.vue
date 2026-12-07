<script setup lang="ts">
/**
 * Serial 连接对话框：端口/波特率/数据位/停止位/校验位/流控。
 * 参数对齐 tabby-serial（BAUD_RATES 预设一致）；
 * 停止位与校验位选项限定在后端 serialport-rs 能力范围内（1/2 位，none/odd/even）。
 */
import { computed, reactive, ref, watch } from 'vue'
import { FButton, FComboBox, FDialog, toast } from '../../ui'
import { serialList, type SerialPortInfo } from '../../api/backend'
import { useSessionsStore } from '../../stores/sessions'
import { isTauri } from '../../api/adapter'
import { isValidInt } from '../../utils/validate'
import { t } from '../../i18n'
import type { SerialOpenOpts } from '../../api/types'

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ (e: 'update:open', v: boolean): void; (e: 'connected'): void }>()

const sessions = useSessionsStore()

/** tabby-serial 同款波特率预设 */
const BAUD_RATES = [
  110, 150, 300, 1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600, 1500000,
]

const ports = ref<SerialPortInfo[]>([])
const portsLoading = ref(false)
const showErr = ref(false)
const form = reactive({
  port: '',
  baud: '115200',
  dataBits: '8',
  stopBits: '1',
  parityLabel: '',
  flowLabel: '',
})

const parityOptions = [
  { label: t('connect.parityNone'), value: 'none' },
  { label: t('connect.parityOdd'), value: 'odd' },
  { label: t('connect.parityEven'), value: 'even' },
]
const flowOptions = [
  { label: t('connect.flowNone'), value: 'none' },
  { label: t('connect.flowRtsCts'), value: 'rtscts' },
  { label: t('connect.flowXonXoff'), value: 'xonxoff' },
]

/** 实时校验 */
const errs = computed(() => {
  const e: Record<string, string> = {}
  if (!form.port.trim()) e.port = t('connect.serialPortRequired')
  if (!isValidInt(Number(form.baud), 1, 4_000_000)) e.baud = t('validate.baudInvalid')
  return e
})

watch(
  () => props.open,
  async (v) => {
    if (!v) return
    showErr.value = false
    portsLoading.value = true
    try {
      ports.value = await serialList()
    } catch (e) {
      ports.value = []
      toast(String(e), 'error')
    } finally {
      portsLoading.value = false
    }
    // 默认选中第一个可用端口；其余参数回到最常用默认值
    form.port = ports.value[0]?.name ?? ''
    form.baud = '115200'
    form.dataBits = '8'
    form.stopBits = '1'
    form.parityLabel = parityOptions[0]!.label
    form.flowLabel = flowOptions[0]!.label
  },
)

function portTitle(name: string): string {
  const p = ports.value.find((x) => x.name === name)
  return p?.description ? `${name}（${p.description}）` : name
}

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
  const parity = parityOptions.find((o) => o.label === form.parityLabel)?.value ?? 'none'
  const flow = flowOptions.find((o) => o.label === form.flowLabel)?.value ?? 'none'
  const opts: SerialOpenOpts = {
    port: form.port.trim(),
    baud: Number(form.baud),
    dataBits: Number(form.dataBits) as SerialOpenOpts['dataBits'],
    stopBits: Number(form.stopBits) as SerialOpenOpts['stopBits'],
    parity: parity as SerialOpenOpts['parity'],
    flow: flow as SerialOpenOpts['flow'],
  }
  if (!isTauri) {
    toast(t('main.mockOnly'), 'info')
    return
  }
  sessions.createSerialSession(opts)
  emit('update:open', false)
  emit('connected')
}
</script>

<template>
  <FDialog
    :open="open"
    :title="t('connect.serialTitle')"
    :width="480"
    :min-height="470"
    @update:open="(v) => emit('update:open', v)"
  >
    <div class="cd-grid">
      <span class="cd-label">{{ t('connect.serialPort') }}</span>
      <FComboBox v-if="ports.length" v-model="form.port" :options="ports.map((p) => p.name)" :title="portTitle(form.port)" />
      <span v-else class="cd-hint">{{ portsLoading ? t('sftp.loading') : t('connect.serialNoPorts') }}</span>
      <span class="cd-label">{{ t('connect.serialBaud') }}</span>
      <!-- 常用波特率下拉（tabby 预设）；聚焦弹出、按前缀过滤，也支持自由输入 -->
      <FComboBox
        v-model="form.baud"
        :options="BAUD_RATES.map(String)"
        editable
        placeholder="115200"
        :class="{ 'cd-invalid': showErr && errs.baud }"
      />
      <span class="cd-label">{{ t('connect.serialDataBits') }}</span>
      <FComboBox v-model="form.dataBits" :options="['5', '6', '7', '8']" />
      <span class="cd-label">{{ t('connect.serialStopBits') }}</span>
      <FComboBox v-model="form.stopBits" :options="['1', '2']" />
      <span class="cd-label">{{ t('connect.serialParity') }}</span>
      <FComboBox v-model="form.parityLabel" :options="parityOptions.map((o) => o.label)" />
      <span class="cd-label">{{ t('connect.serialFlow') }}</span>
      <FComboBox v-model="form.flowLabel" :options="flowOptions.map((o) => o.label)" />
    </div>
    <div v-if="showErr && errs.baud" class="cd-hint cd-err">{{ errs.baud }}</div>

    <template #footer>
      <FButton variant="subtle" @click="emit('update:open', false)">{{ t('common.cancel') }}</FButton>
      <FButton variant="accent" :disabled="!form.port" @click="confirm">{{ t('common.connect') }}</FButton>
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
.cd-hint {
  font-size: 12px;
  color: var(--text-tertiary);
}
.cd-err {
  color: var(--danger);
  margin-top: 8px;
}
.cd-invalid :deep(input),
.cd-invalid {
  border-color: var(--danger) !important;
}
</style>
