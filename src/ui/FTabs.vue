<script setup lang="ts">
/** 选项卡条：下划线高亮风格（与传输面板 tab 一致）；受控组件，当前 key 由父级持有 */
defineProps<{
  /** 选项卡定义（key 唯一，按数组顺序排列） */
  tabs: { key: string; label: string }[]
  /** 当前选中 key（v-model） */
  modelValue: string
}>()

defineEmits<{ (e: 'update:modelValue', v: string): void }>()
</script>

<template>
  <div class="f-tabs" role="tablist">
    <button
      v-for="tb in tabs"
      :key="tb.key"
      type="button"
      role="tab"
      class="f-tab"
      :class="{ on: tb.key === modelValue }"
      :aria-selected="tb.key === modelValue"
      @click="$emit('update:modelValue', tb.key)"
    >
      {{ tb.label }}
    </button>
  </div>
</template>

<style scoped>
.f-tabs {
  display: flex;
  align-items: center;
  gap: 2px;
}
.f-tab {
  border: none;
  background: transparent;
  font: inherit;
  font-size: 13px;
  padding: 7px 16px;
  color: var(--text-secondary);
  cursor: pointer;
  border-radius: 6px 6px 0 0;
  border-bottom: 2px solid transparent;
}
.f-tab:hover {
  color: var(--text-primary);
}
.f-tab.on {
  color: var(--text-primary);
  border-bottom-color: var(--accent);
  font-weight: 600;
}
</style>
