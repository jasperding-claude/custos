<script setup lang="ts">
import { onUnmounted, ref } from 'vue'
import { stamp } from './backups'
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
    <span
      class="truncate next-plan"
      v-if="workspace.nextSchedule?.next_at && workspace.nextSchedule.next_at > clock.getTime()"
      >下次 {{ stamp(workspace.nextSchedule.next_at, workspace.nextSchedule.zone).slice(5, 16) }}
      {{ workspace.nextSchedule.zone }} · {{ workspace.nextSchedule.name }}</span
    >
    <time>{{ clock.toLocaleTimeString('zh-CN', { hour12: false }) }}</time>
    <slot />
  </footer>
</template>
