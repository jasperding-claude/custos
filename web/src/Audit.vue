<script setup lang="ts">
import Rows from './Rows.vue'
import { useTab } from './workspace'
import { ref, shallowRef, watch } from 'vue'
import type { AuditEntry, AuditFilter, Saved } from './api'
import { labels, useSession } from './session'
const session = useSession(),
  tab = useTab()
const events: Record<string, string> = {
  'task.created': '创建任务',
  'task.finished': '任务结束',
  'task.cancel_requested': '请求取消',
  'task.cancelled': '任务取消',
  'connection.created': '新增连接',
  'connection.updated': '修改连接',
  'connection.deleted': '删除连接',
  'connection.test': '测试连接',
  'credential.selected': '选定密码',
  'credential.resolved': '人工确认密码',
  'secret.changed': '修改敏感字段',
  'preset.deleted': '删除已存配置',
  'schedule.created': '新建计划',
  'schedule.updated': '修改计划',
  'schedule.deleted': '删除计划',
  'backup.expired': '按计划清理备份',
  'backup.before': '执行前自动备份',
  'backup.skipped': '跳过自动备份',
  'backup.updated': '修改备份',
  'backup.delete_requested': '请求删除备份',
  'backup.deleted': '删除备份',
  'service.started': '服务启动',
  'service.stopped': '服务停止',
  'audit.cleanup': '清理审计',
}
const connection = ref<number | undefined>(tab.audit?.connection),
  event = ref(tab.audit?.event ?? ''),
  action = ref(tab.audit?.action ?? ''),
  from = ref(tab.audit?.from ?? ''),
  to = ref(tab.audit?.to ?? ''),
  before = ref<number | undefined>(tab.before),
  next = ref<number | null>(),
  rows = shallowRef<AuditEntry[]>([]),
  connections = shallowRef<Saved[]>([]),
  error = ref('')
watch(before, (v) => (tab.before = v))
let version = 0
const time = (text: string) => {
  const n = text ? new Date(text).getTime() : NaN
  return Number.isNaN(n) ? undefined : n
}
async function load() {
  const n = ++version
  const until = time(to.value)
  const filter: AuditFilter = {
    before: before.value,
    connection_id: connection.value,
    event: event.value || undefined,
    action: action.value.trim() || undefined,
    from: time(from.value),
    // 输入精确到分钟，包含所选的这一分钟。
    to: until === undefined ? undefined : until + 59_999,
  }
  try {
    const page = await session.api.audit(filter)
    if (n !== version) return
    rows.value = page.items
    next.value = page.next
    error.value = ''
  } catch (e) {
    if (n === version) error.value = String(e)
  }
}
watch([connection, event, action, from, to], () => {
  tab.audit = {
    connection: connection.value,
    event: event.value,
    action: action.value,
    from: from.value,
    to: to.value,
  }
  if (before.value) before.value = undefined
  else void load()
})
watch([before, () => session.epoch, () => session.reset], load, { immediate: true })
session.api.connections().then(
  (r) => (connections.value = r.items),
  () => {},
)
function title(r: AuditEntry) {
  const found = session.catalog?.plugins
    .find((p) => p.id === r.plugin)
    ?.actions.find((a) => a.id === r.action)
  return found?.title ?? r.action ?? '—'
}
function detail(r: AuditEntry) {
  const text = r.detail
  if (text === 'previous_unclean_shutdown') return '上次没有正常停止'
  if (text.startsWith('version ')) return '版本 ' + text.slice(8)
  if (text.startsWith('error ')) return '错误码 ' + text.slice(6)
  if (text.startsWith('deleted ')) return '已删除 ' + text.slice(8) + ' 条'
  if (r.event === 'secret.changed') return '字段 ' + text
  if (r.event === 'preset.deleted') return '编号 ' + text.replace('preset ', '')
  return ''
}
</script>
<template>
  <h1>审计</h1>
  <div class="tools filters">
    <select v-model="connection" aria-label="连接">
      <option :value="undefined">全部连接</option>
      <option v-for="c in connections" :key="c.id" :value="c.id">{{ c.name }}</option>
    </select>
    <select v-model="event" aria-label="事件">
      <option value="">全部事件</option>
      <option v-for="(label, id) in events" :key="id" :value="id">{{ label }}</option>
    </select>
    <input v-model="action" aria-label="动作标识" placeholder="动作标识，例如 kill_session" />
    <label>从 <input v-model="from" type="datetime-local" /></label>
    <label>到 <input v-model="to" type="datetime-local" /></label>
  </div>
  <p class="error">{{ error }}</p>
  <Rows name="list">
    <table>
      <thead>
        <tr>
          <th>时间</th>
          <th>事件</th>
          <th>动作</th>
          <th>连接</th>
          <th>结果</th>
          <th>说明</th>
          <th>任务</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="r in rows" :key="r.id" :data-row="r.id">
          <td data-label="时间">{{ new Date(r.created_at).toLocaleString() }}</td>
          <td data-label="事件">{{ events[r.event] ?? r.event }}</td>
          <td data-label="动作">{{ title(r) }}</td>
          <td data-label="连接">{{ r.connection_name ?? '—' }}</td>
          <td data-label="结果">{{ labels[r.result] ?? r.result }}</td>
          <td data-label="说明">{{ detail(r) || '—' }}</td>
          <td data-label="任务">
            <RouterLink v-if="r.task_id" :to="'/tasks/' + r.task_id">#{{ r.task_id }}</RouterLink>
            <template v-else>—</template>
          </td>
        </tr>
      </tbody>
    </table>
    <p v-if="!rows.length">没有符合条件的记录</p>
  </Rows>
  <p>
    <button v-if="before" @click="before = undefined">最新记录</button>
    <button v-if="next" @click="before = next">更早记录</button>
  </p>
</template>
