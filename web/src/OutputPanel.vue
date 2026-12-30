<script setup lang="ts">
import { computed, inject, ref, shallowRef, onUnmounted, watch } from 'vue'
import type { Entry } from './api'
import { tabKey } from './workspace'
import { capacity } from './history'
import LogView from './LogView.vue'
const props = defineProps<{
  hidden?: boolean
  id?: number
  entries: Entry[]
  trimmed: boolean
  historyError?: string
}>()
const tab = inject(tabKey, undefined)
watch(
  () => props.entries,
  (items) => {
    if (!items.length) paused.value = undefined
  },
)
const narrow = globalThis.matchMedia?.('(max-width:899px)')
const collapsed = ref(narrow?.matches ?? false)
function resetPanel(e: MediaQueryListEvent) {
  collapsed.value = e.matches
}
narrow?.addEventListener?.('change', resetPanel)
onUnmounted(() => narrow?.removeEventListener?.('change', resetPanel))
const height = ref(132),
  paused = shallowRef<Entry[]>()
const shown = computed(() => paused.value ?? props.entries)
function resize(n: number) {
  height.value = Math.max(66, Math.min(n, maxHeight))
}
const logs = ref<InstanceType<typeof LogView>>()
const maxHeight = window.innerHeight * 0.5
let start = 0
function down(e: PointerEvent) {
  start = e.clientY + height.value
  ;(e.target as HTMLElement).setPointerCapture(e.pointerId)
}
</script>
<template>
  <Teleport defer to="#output" :disabled="!tab">
    <section v-show="!hidden" class="output">
      <div
        v-if="!collapsed"
        role="separator"
        aria-label="调整输出高度"
        tabindex="0"
        :aria-valuenow="height"
        aria-valuemin="66"
        :aria-valuemax="maxHeight"
        @pointerdown="down"
        @pointermove="
          (e) => {
            if ((e.target as HTMLElement).hasPointerCapture(e.pointerId)) resize(start - e.clientY)
          }
        "
        @keydown.up.prevent="resize(height + 22)"
        @keydown.down.prevent="resize(height - 22)"
      />
      <div class="tools">
        <button :aria-expanded="!collapsed" @click="collapsed = !collapsed">
          输出 {{ id ? '#' + id : '' }} {{ collapsed ? '▴' : '▾' }}
        </button>
        <small v-if="trimmed">输出已截断，最多 {{ capacity }} 条</small>
        <button
          v-if="!collapsed"
          class="push"
          :aria-pressed="!!paused"
          @click="paused = paused ? undefined : entries"
        >
          {{ paused ? '继续' : 'Ⅱ 暂停' }}
        </button>
        <button v-if="!collapsed" @click="logs?.copy()">⧉ 复制</button>
      </div>
      <p class="error">{{ historyError }}</p>
      <LogView v-if="!collapsed" ref="logs" :height="height" :entries="shown" />
    </section>
  </Teleport>
</template>
