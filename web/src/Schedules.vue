<script setup lang="ts">
import { computed, ref, shallowRef } from 'vue'
import { type Schedule, type ScheduleRun } from './api'
import { useWorkspace } from './workspace'
import { labels, useSession } from './session'
import { problem, stamp } from './backups'
import ScheduleEditor from './ScheduleEditor.vue'
import Rows from './Rows.vue'
const props = defineProps<{ items: Schedule[]; connection?: number }>()
const emit = defineEmits<{ changed: []; run: [id: number] }>()
const w = useWorkspace(),
  api = useSession().api
const editing = shallowRef<Schedule | null>(),
  error = ref(''),
  busy = ref(false)
const dialog = ref<HTMLDialogElement>(),
  selected = shallowRef<Schedule>(),
  runs = shallowRef<ScheduleRun[]>([]),
  next = ref<number | null>(),
  removing = ref(false)
const available = computed(() =>
  w.actions.some(
    (x) =>
      x.a.risk !== 'dangerous' &&
      (!props.connection || (x.a.connection && x.p.id === w.connection(props.connection)?.plugin)),
  ),
)
async function execute(fn: () => Promise<void>) {
  if (busy.value) return
  busy.value = true
  error.value = ''
  try {
    await fn()
  } catch (e) {
    error.value = problem(e)
  } finally {
    busy.value = false
  }
}
function toggle(s: Schedule) {
  const { id, version, name, connection_id, input, cron, zone, catch_up, keep_count, keep_days } = s
  void execute(async () => {
    await api.updateSchedule(id, version, {
      name,
      connection_id,
      input,
      cron,
      zone,
      catch_up,
      keep_count,
      keep_days,
      enabled: !s.enabled,
    })
    emit('changed')
  })
}
function run(s: Schedule) {
  void execute(async () => {
    const task = await api.runSchedule(s.id)
    emit('run', task.id)
    emit('changed')
  })
}
function history(s: Schedule) {
  selected.value = s
  runs.value = []
  next.value = null
  removing.value = false
  dialog.value?.showModal()
  more(s)
}
function more(s: Schedule) {
  void execute(async () => {
    const page = await api.runs(s.id, next.value ?? undefined)
    runs.value = [...runs.value, ...page.items]
    next.value = page.next
  })
}
function remove(s: Schedule) {
  void execute(async () => {
    await api.deleteSchedule(s.id, s.version)
    dialog.value?.close()
    emit('changed')
  })
}
const kinds: Record<string, string> = { scheduled: '按时', manual: '手动', catch_up: '补跑' }
const outcomes: Record<string, string> = {
  skipped: '跳过',
  missed: '错过',
  blocked: '需要处理',
  started: '已启动',
}
function closed() {
  selected.value = undefined
  error.value = ''
}
</script>
<template>
  <div class="bar">
    <h2>自动执行</h2>
    <button class="push" v-if="available" @click="editing = null">＋ 新增计划…</button>
  </div>
  <p class="error" role="alert" v-if="!selected">{{ error }}</p>
  <Rows v-if="items.length" name="schedules"
    ><table>
      <thead>
        <tr>
          <th>内容</th>
          <th>时间</th>
          <th>保留规则</th>
          <th>下次</th>
          <th>状态</th>
          <th>操作</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="s in items" :key="s.id" :data-row="s.id">
          <td data-label="内容">
            <strong>{{ s.name }}</strong>
            <small
              >{{ connection ? '' : s.connection_name }} {{ w.title(s.plugin, s.action) }}</small
            >
          </td>
          <td data-label="时间">{{ s.description || s.cron }} · {{ s.zone }}</td>
          <td data-label="保留规则">
            {{
              [s.keep_count && s.keep_count + ' 份', s.keep_days && s.keep_days + ' 天']
                .filter(Boolean)
                .join(' 或 ') || '—'
            }}
          </td>
          <td data-label="下次">{{ s.next_at ? stamp(s.next_at, s.zone).slice(5, 16) : '—' }}</td>
          <td data-label="状态">
            <span v-if="s.problem" class="error">■ 需要处理 · {{ s.problem.message }}</span
            ><span v-else :class="s.enabled ? 'ok' : 'muted'">{{
              s.enabled ? '● 已启用' : '已停用'
            }}</span>
            <div class="error" v-if="s.failures">连续失败 {{ s.failures }} 次</div>
          </td>
          <td>
            <div class="buttons">
              <button @click="editing = s">修改</button
              ><button :disabled="busy" @click="toggle(s)">{{ s.enabled ? '停用' : '启用' }}</button
              ><button :disabled="busy || !!s.problem" @click="run(s)">立即执行</button
              ><button :disabled="busy" data-detail @click="history(s)">历史</button>
            </div>
          </td>
        </tr>
      </tbody>
    </table></Rows
  >
  <p v-else class="muted">
    暂无计划{{ available ? '，可新增计划自动执行。' : '，请检查插件是否可用。' }}
  </p>
  <ScheduleEditor
    v-if="editing !== undefined"
    :schedule="editing ?? undefined"
    :connection="connection"
    @close="editing = undefined"
    @changed="emit('changed')"
  />
  <dialog ref="dialog" class="wide" aria-label="执行历史" @close="closed">
    <template v-if="selected">
      <h2>执行历史 · {{ selected.name }} · {{ selected.zone }}</h2>
      <p v-if="!runs.length && !busy">暂无执行记录。</p>
      <div v-for="r in runs" :key="r.id" class="bar">
        <time
          >{{ stamp(r.scheduled_at, selected.zone)
          }}{{ r.until_at ? ' 至 ' + stamp(r.until_at, selected.zone) : '' }}</time
        >
        {{ kinds[r.kind] || r.kind }} ·
        {{ r.state ? labels[r.state] : outcomes[r.outcome] || r.outcome }} {{ r.detail }}
        <RouterLink v-if="r.task_id" :to="'/tasks/' + r.task_id" @click="dialog?.close()"
          >任务 #{{ r.task_id }}</RouterLink
        >
      </div>
      <button v-if="next" :disabled="busy" @click="more(selected)">加载更多</button>
      <p class="error" role="alert">{{ error }}</p>
      <div class="buttons">
        <button @click="dialog?.close()">关闭</button>
        <button class="danger push" v-if="!removing" @click="removing = true">删除计划</button>
        <template v-else
          >仅删除计划，保留已有备份。<button
            class="danger"
            :disabled="busy"
            @click="remove(selected)"
          >
            确认删除计划
          </button></template
        >
      </div>
    </template>
  </dialog>
</template>
