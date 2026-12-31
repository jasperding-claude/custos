<script setup lang="ts">
import { computed, ref, shallowRef, watch, onUnmounted } from 'vue'
import { ApiError, pretty, type Task, type Entry } from './api'
import { useSession, labels } from './session'
import { useTab } from './workspace'
import Result from './Result.vue'
import TaskOutput from './TaskOutput.vue'
const props = defineProps<{ id: number; inline?: boolean; hideResult?: boolean }>()
const emit = defineEmits<{ loaded: [task: Task]; missing: [] }>()
const session = useSession()
const task = shallowRef<Task>(),
  entries = shallowRef<Entry[]>([])
const error = ref(''),
  busy = ref(false)
const latest = shallowRef<Entry>()
const progress = computed(() => latest.value?.payload)
const action = computed(() =>
  session.catalog?.plugins
    .find((p) => p.id === task.value?.plugin)
    ?.actions.find((a) => a.id === task.value?.action),
)
let version = 0
const tab = useTab()
onUnmounted(() => version++)
watch(
  () => session.reset,
  () => {
    version++
    task.value = undefined
    tab.connection = undefined
    error.value = ''
  },
  { flush: 'sync' },
)
async function refresh() {
  const n = ++version
  try {
    const t = await session.api.task(props.id)
    if (n === version) {
      task.value = t
      if (!props.inline) tab.connection = t.connection_id ?? undefined
      emit('loaded', t)
      error.value = ''
    }
  } catch (e) {
    if (n !== version) return
    if (props.inline && e instanceof ApiError && e.status === 404) emit('missing')
    else error.value = String(e)
  }
}
async function cancel() {
  if (busy.value) return
  busy.value = true
  try {
    await session.api.cancel(props.id)
    await refresh()
  } catch (e) {
    if (e instanceof ApiError && e.status === 409) await refresh()
    else error.value = String(e)
  } finally {
    busy.value = false
  }
}
import StateLabel from './StateLabel.vue'
</script>
<template>
  <p class="error">{{ error }}</p>
  <template v-if="task">
    <section class="panel task-state" :data-task="id">
      <div class="spread">
        <small v-if="inline" class="mono"
          >#{{ id }} · {{ new Date(task.created_at).toLocaleString() }}　<StateLabel
            :state="task.state"
        /></small>
        <strong v-else
          >#{{ id }} · {{ action?.title || task.action }}　<StateLabel :state="task.state"
        /></strong>
        <RouterLink v-if="!inline" class="push" to="/tasks">任务记录</RouterLink>
        <button v-if="['running', 'queued'].includes(task.state)" :disabled="busy" @click="cancel">
          取消任务
        </button>
      </div>
      <small v-if="!inline" class="mono"
        >{{ task.plugin }} · {{ task.plugin_version }} /
        {{ new Date(task.created_at).toLocaleString()
        }}<template v-if="task.connection_name">
          / 连接：{{ task.connection_name }}</template
        ></small
      >
      <p v-if="task.backup_before">
        <RouterLink
          v-if="task.error_code === 'backup_before_failed' || !task.ended_at"
          :to="'/tasks/' + task.backup_before"
          >自动备份任务 #{{ task.backup_before }}</RouterLink
        >
        <RouterLink v-else :to="'/backups?backup=' + task.backup_before"
          >查看执行前自动备份 #{{ task.backup_before }}</RouterLink
        >
      </p>
      <template v-if="progress && !task.ended_at"
        ><p>
          {{ progress.message }}
          {{ progress.percent != null ? progress.percent + '%' : '' }}
        </p>
        <progress max="100" :value="progress.percent ?? undefined"
      /></template>
      <div v-if="['failed', 'interrupted'].includes(task.state)" class="error">
        <h2
          v-if="
            task.error_message?.includes('结果未知') ||
            ['cancel_timeout', 'closed', 'exited'].includes(task.error_code ?? '') ||
            task.state === 'interrupted'
          "
        >
          ⚠ 执行结果未知，请核实后再试
        </h2>
        {{ task.error_code }} {{ task.error_message || labels[task.state] }}
      </div>
    </section>
    <section v-if="!hideResult && task.state === 'succeeded'" class="panel">
      <h2>执行结果</h2>
      <Result :view="action?.result_view" :data="task.result" :logs="entries" :source="task" />
    </section>
    <section v-if="!inline" class="panel">
      <details>
        <summary>本次输入</summary>
        <pre>{{ pretty(task.input) }}</pre>
      </details>
      <RouterLink
        v-if="action"
        :to="'/action/' + task.plugin + '/' + task.action"
        @click="session.repeat = task"
        >以相同参数再次执行</RouterLink
      >
    </section>
  </template>
  <TaskOutput
    v-if="!tab.background"
    :id="id"
    @refresh="refresh"
    @update="
      (items, e) => {
        entries = items
        latest = e
      }
    "
  />
</template>
