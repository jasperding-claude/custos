<script setup lang="ts">
import { computed, ref, watch, shallowRef, onMounted } from 'vue'
import { labels } from './session'
import type { Entry } from './api'
const props = defineProps<{ entries: Entry[] }>()
const box = ref<HTMLElement>(),
  start = ref(0),
  follow = ref(true),
  selected = shallowRef<Entry>()
function scroll() {
  const el = box.value!
  start.value = Math.max(0, Math.floor(el.scrollTop / 36) - 2)
  follow.value = el.scrollHeight - el.clientHeight - el.scrollTop < 5
}
function followTail() {
  if (box.value && follow.value) {
    box.value.scrollTop = box.value.scrollHeight
    scroll()
  }
}
onMounted(followTail)
watch(
  () => props.entries,
  (items) => {
    if (selected.value && !items.some((e) => e.id === selected.value?.id))
      selected.value = undefined
    followTail()
  },
  { flush: 'post' },
)
const visible = computed(() =>
  props.entries.slice(start.value, start.value + 14),
)
function message(e: Entry) {
  return [
    new Date(e.created_at).toLocaleTimeString(),
    e.payload.level === 'warn' ? '⚠ warn' : e.payload.level === 'error' ? '✕ error' : e.payload.level,
    e.payload.message ?? labels[e.payload.state ?? ''],
  ].join(' ')
}
</script>
<template>
  <small>选择一行查看完整内容</small>
  <div ref="box" class="logs" @scroll="scroll">
    <div
      :style="{
        height: entries.length * 36 + 'px',
        paddingTop: start * 36 + 'px',
      }"
    >
      <button v-for="e in visible" :key="e.id" :data-level="e.payload.level" @click="selected = e">
        {{ message(e) }}
      </button>
    </div>
  </div>
  <pre v-if="selected">{{ message(selected) }}</pre>
</template>
