<script setup lang="ts">
import { onUnmounted, ref } from 'vue'
import { useSession } from './session'
import { useWorkspace } from './workspace'
defineProps<{ progress?: string }>()
const session = useSession(),
  workspace = useWorkspace(),
  clock = ref(new Date())
const timer = setInterval(() => (clock.value = new Date()), 1000)
onUnmounted(() => clearInterval(timer))
</script>
<template>
  <footer>
    <span :class="session.status === '已连接' ? 'ok' : 'error'"
      >{{ session.status === '已连接' ? '●' : '■' }} {{ session.status }}</span
    >
    <span v-if="workspace.counts"
      >任务 {{ workspace.counts.running }} 运行 / {{ workspace.counts.queued }} 排队</span
    >
    <span class="truncate">{{ progress }}</span>
    <time>{{ clock.toLocaleTimeString('zh-CN', { hour12: false }) }}</time>
    <slot />
  </footer>
</template>
