<script setup lang="ts">
import { computed, ref } from 'vue'
import FIcon from './FIcon.vue'

const props = withDefaults(
  defineProps<{
    modelValue: string
    options: string[]
    placeholder?: string
    disabled?: boolean
    /** 可编辑模式：面板为输入框，聚焦弹出候选下拉；可选列表项，也可自由输入 */
    editable?: boolean
  }>(),
  { placeholder: '', disabled: false, editable: false },
)

const emit = defineEmits<{ (e: 'update:modelValue', v: string): void }>()

const open = ref(false)
/** 弹出来源：false=输入过滤（聚焦/键入时），true=点箭头查看全量列表 */
const showAll = ref(false)
const rootEl = ref<HTMLElement>()

function pick(v: string) {
  emit('update:modelValue', v)
  open.value = false
  showAll.value = false
}

/** 可编辑模式候选：聚焦/键入时按前缀过滤（tabby typeahead 同款语义）；
 * 点箭头时显示全量列表；无匹配时回退全量 */
const listOptions = computed(() => {
  if (!props.editable || showAll.value) return props.options
  const q = String(props.modelValue ?? '').trim().toLowerCase()
  const hit = props.options.filter((o) => !q || o.toLowerCase().startsWith(q))
  return hit.length ? hit : props.options
})

/** 键入：过滤候选并弹出 */
function openFiltered() {
  open.value = true
  showAll.value = false
}

/** 点箭头：无论输入框是否有值，展示全部可选项 */
function toggleByCaret() {
  if (open.value) {
    open.value = false
  } else {
    open.value = true
    showAll.value = true
  }
}

function onEditInput(e: Event) {
  emit('update:modelValue', (e.target as HTMLInputElement).value)
  openFiltered()
}

/** Enter 选中当前候选首项；Esc 仅收起下拉 */
function onEditKeydown(e: KeyboardEvent) {
  if (e.key === 'Enter') {
    e.preventDefault()
    const first = listOptions.value[0]
    if (first !== undefined && open.value) pick(first)
  } else if (e.key === 'Escape') {
    open.value = false
  }
}

function onDocClick(e: MouseEvent) {
  if (rootEl.value && !rootEl.value.contains(e.target as Node)) open.value = false
}
if (typeof document !== 'undefined') {
  document.addEventListener('click', onDocClick, true)
}
</script>

<template>
  <div ref="rootEl" class="f-combo" :class="{ disabled, editable }">
    <!-- 只读模式：按钮面板 -->
    <button v-if="!editable" class="f-combo-face" :disabled="disabled" type="button" @click="open = !open">
      <span class="f-combo-value" :class="{ placeholder: !modelValue }">{{ modelValue || placeholder || '请选择' }}</span>
      <FIcon name="chevron-down" :size="14" />
    </button>
    <!-- 可编辑模式：输入框 + 下拉箭头 -->
    <div v-else class="f-combo-face">
      <input
        class="f-combo-input"
        :value="modelValue"
        :placeholder="placeholder"
        :disabled="disabled"
        spellcheck="false"
        @input="onEditInput"
        @keydown="onEditKeydown"
      />
      <button class="f-combo-caret" type="button" tabindex="-1" @click="toggleByCaret">
        <FIcon name="chevron-down" :size="14" />
      </button>
    </div>
    <div v-if="open" class="f-combo-popup">
      <div
        v-for="opt in listOptions"
        :key="opt"
        class="f-combo-item"
        :class="{ selected: opt === modelValue }"
        @click="pick(opt)"
      >
        <span>{{ opt }}</span>
        <FIcon v-if="opt === modelValue" name="check" :size="14" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.f-combo {
  position: relative;
  width: 100%;
}
.f-combo-face {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  width: 100%;
  height: 30px;
  padding: 0 8px 0 10px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--stroke-control);
  border-bottom-width: 2px;
  background: var(--bg-card);
  color: var(--text-primary);
  font: inherit;
  font-size: 13px;
  cursor: pointer;
}
.f-combo-face:hover:not(:disabled) {
  background: var(--bg-alt-hover);
}
.f-combo.disabled .f-combo-face {
  background: var(--bg-alt-pressed);
  color: var(--text-disabled);
  cursor: default;
}
.f-combo.editable .f-combo-face {
  cursor: text;
}
.f-combo-input {
  flex: 1;
  min-width: 0;
  border: none;
  outline: none;
  background: transparent;
  padding: 0;
  color: var(--text-primary);
  font: inherit;
  font-size: 13px;
}
.f-combo-input:disabled {
  color: var(--text-disabled);
}
.f-combo-caret {
  flex: none;
  display: inline-flex;
  align-items: center;
  border: none;
  background: transparent;
  padding: 0;
  color: var(--text-secondary);
  cursor: pointer;
}
.f-combo-value.placeholder {
  color: var(--text-tertiary);
}
.f-combo-popup {
  position: absolute;
  top: calc(100% + 4px);
  left: 0;
  right: 0;
  z-index: 1000;
  max-height: 220px;
  overflow: auto;
  background: var(--bg-card);
  border: 1px solid var(--stroke-card);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-flyout);
  padding: 4px;
  animation: hishell-fade-in 0.12s ease;
}
.f-combo-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px;
  border-radius: var(--radius-sm);
  cursor: pointer;
  color: var(--text-primary);
}
.f-combo-item:hover {
  background: var(--bg-alt-hover);
}
.f-combo-item.selected {
  font-weight: 600;
  color: var(--accent);
}
</style>
