<script setup lang="ts">
import { computed, nextTick, onActivated, onUnmounted, ref, shallowRef, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { pretty, type Backup, type Action } from './api'
import { address, environments } from './connections'
import { useSession, labels } from './session'
import { useWorkspace, useTab } from './workspace'
import {
  create,
  restore,
  verify,
  problem,
  size,
  source,
  stamp,
  status,
  statuses,
  usable,
  useBackups,
  capable,
} from './backups'
import { initial, object } from './schema'
import Rows from './Rows.vue'
import TaskOutput from './TaskOutput.vue'
import Schedules from './Schedules.vue'
import './backups.css'
const props = defineProps<{ connection?: number }>()
const w = useWorkspace(),
  tab = useTab(),
  session = useSession(),
  api = session.api,
  route = useRoute(),
  router = useRouter()
const { files, tasks, plans, ready, error, paused, now, refresh, changed, report } = useBackups(
  props.connection,
)
const target = computed(() => w.connection(props.connection))
const overview = computed(() => (props.connection ? report(props.connection) : undefined))
const available = computed(() => w.connections?.filter((c) => capable(w.plugin(c.plugin))))
const list = computed(() =>
  files.value.filter((b) => !tab.backupFilter || b.status === tab.backupFilter),
)
const limit = ref(8)
watch(
  list,
  (rows) => {
    if (!rows.length) return
    const selected = (tab.selected ??= {})
    if (selected.backups == null) selected.backups = rows[0].id
    const index = rows.findIndex((row) => row.id === selected.backups)
    if (index >= limit.value) limit.value = index + 1
  },
  { immediate: true },
)
const active = computed(() => tasks.value.filter((t) => ['running', 'queued'].includes(t.state)))
const progress = ref<Record<number, string>>({})
onUnmounted(
  session.listen((e) => {
    if (tab.background || e.kind !== 'progress' || !active.value.some((t) => t.id === e.task_id))
      return
    const { message, percent } = e.payload
    progress.value[e.task_id] = [message, percent == null ? '' : percent + '%'].join(' ')
  }),
)
watch(active, (rows) => {
  for (const id of Object.keys(progress.value))
    if (!rows.some((t) => t.id === Number(id))) delete progress.value[Number(id)]
})
const output = ref<number>()
const monitor = computed(
  () => active.value[0]?.id ?? output.value ?? tab.selected?.backups ?? tasks.value[0]?.id,
)
watch(
  () => tab.selected?.backups,
  () => (output.value = undefined),
)
watch(monitor, () => (tab.progress = undefined))
const days = computed(() => {
  const end = new Date(now.value)
  end.setHours(0, 0, 0, 0)
  return Array.from({ length: 14 }, (_, i) => {
    const date = new Date(end)
    date.setDate(date.getDate() + i - 13)
    const stamp = date.getTime()
    date.setDate(date.getDate() + 1)
    const items = tasks.value.filter((t) => t.created_at >= stamp && t.created_at < date.getTime())
    const failed = items.some((t) => ['failed', 'interrupted'].includes(t.state))
    const ok = items.some((t) => t.state === 'succeeded')
    return {
      date: new Date(stamp),
      items,
      tone: failed ? 'bad' : ok ? 'ok' : items.length ? 'warn' : '',
    }
  })
})
const recent = computed(() => days.value.flatMap((x) => x.items))
function actions(plugin: string, kind: string) {
  return w.plugin(plugin)?.actions.filter((a) => a.implements === kind) ?? []
}
function launch(b: Backup, a: Action) {
  const field = Object.entries(a.input_schema.properties ?? {}).find(
    ([, s]) => s.format === 'custos-backup',
  )
  if (!field || !usable(b)) return
  const defaults = initial(a.input_schema)
  const connection_id = b.current_connection_name ? b.connection_id : null
  session.repeat = {
    plugin: b.plugin,
    action: a.id,
    connection_id,
    input: { ...(object(defaults) ? defaults : {}), [field[0]]: b.id },
  }
  dialog.value?.close()
  void router.push(
    '/action/' + b.plugin + '/' + a.id + (connection_id ? '?connection=' + connection_id : ''),
  )
}
const selected = shallowRef<Backup>(),
  dialog = ref<HTMLDialogElement>(),
  note = ref(''),
  typed = ref(''),
  removing = ref(false)
const owner = computed(() => w.connection(selected.value?.connection_id ?? undefined))
const name = computed(
  () => selected.value?.current_connection_name ?? selected.value?.connection_name,
)
const message = ref(''),
  info = ref(''),
  busy = ref(false)
async function work(fn: () => Promise<void>) {
  if (busy.value) return
  busy.value = true
  message.value = ''
  try {
    await fn()
  } catch (e) {
    message.value = problem(e)
  } finally {
    busy.value = false
  }
}
async function show(id: number) {
  await work(async () => {
    const b = await api.backup(id)
    if (tab.background) return
    selected.value = b
    note.value = b.note
    typed.value = ''
    removing.value = false
    await nextTick()
    dialog.value?.showModal()
  })
}
function deepLink() {
  if (tab.background || route.path !== tab.path || !route.query.backup) return
  const id = Number(route.query.backup)
  if (Number.isSafeInteger(id) && id > 0) void show(id)
  void router.replace(route.path)
}
onActivated(deepLink)
watch(() => route.fullPath, deepLink)
function patch(b: Backup, changes: { locked?: boolean; note?: string }) {
  void work(async () => {
    const updated = await api.patchBackup(b.id, b.version, changes)
    if (selected.value?.id === b.id) selected.value = { ...updated, directory: b.directory }
    await changed(b.id, updated)
  })
}
function remove(b: Backup) {
  if (b.locked || !name.value || typed.value !== name.value) return
  void work(async () => {
    await api.deleteBackup(b.id, typed.value)
    dialog.value?.close()
    await changed(b.id)
  })
}
function verifyFile(b: Backup) {
  void work(async () => {
    const t = await api.verifyBackup(b.id)
    dialog.value?.close()
    output.value = t.id
    await router.push('/tasks/' + t.id)
  })
}
const download = shallowRef<AbortController>()
onUnmounted(() => download.value?.abort())
async function save(b: Backup, i: number) {
  if (download.value) return
  const controller = new AbortController()
  download.value = controller
  info.value = '正在下载 #' + b.id
  try {
    info.value = await api.download(b.id, i, controller.signal)
  } catch (e) {
    info.value = problem(e)
  } finally {
    download.value = undefined
  }
}
const confirmation = ref<HTMLInputElement>()
async function confirmDelete() {
  removing.value = true
  await nextTick()
  confirmation.value?.focus()
}
function choose(input: HTMLSelectElement) {
  void router.push('/backups/' + input.value)
  input.selectedIndex = 0
}
function closed() {
  selected.value = undefined
  message.value = ''
}
function cancelDelete() {
  removing.value = false
  typed.value = ''
}
</script>
<template>
  <section class="backups">
    <div class="bar lead">
      <template v-if="target">
        <div v-if="overview && ready">
          <strong
            :class="overview.errors.length ? 'error' : overview.warnings.length ? 'warn' : 'ok'"
            >{{ overview.title }}</strong
          >
          <small class="block"
            >最近执行 {{ overview.last || '—' }}
            <span
              >· 14 天内成功 {{ recent.filter((t) => t.state === 'succeeded').length }}，失败
              {{ recent.filter((t) => ['failed', 'interrupted'].includes(t.state)).length }}</span
            ></small
          >
        </div>
        <div class="calendar">
          <div
            v-for="d in days"
            :key="d.date.getTime()"
            :title="
              d.date.toLocaleDateString() +
              ' ' +
              (d.items.map((t) => labels[t.state]).join('、') || '无记录')
            "
            :data-day="d.tone"
          >
            <span>{{ d.tone === 'bad' ? '■' : d.tone === 'ok' ? '●' : d.tone ? '◆' : '' }}</span>{{
              d.date.getDate()
            }}
          </div>
        </div>
        <div class="buttons push">
          <RouterLink
            v-for="(a, i) in actions(target.plugin, create)"
            :key="a.id"
            class="button"
            :class="{ primary: i === 0 }"
            :to="'/action/' + target.plugin + '/' + a.id + '?connection=' + target.id"
            >{{ i === 0 ? '立即' + a.title : a.title + '…' }}</RouterLink
          >
        </div>
      </template>
      <template v-else>
        <h2>备份与计划</h2>
        <select
          aria-label="按连接筛选"
          :value="''"
          @change="choose($event.target as HTMLSelectElement)"
        >
          <option value="" disabled>选择连接查看或发起备份</option>
          <option v-for="c in available" :key="c.id" :value="c.id">{{ c.name }}</option>
        </select>
        <RouterLink v-if="!available?.length" to="/connections/new">新连接</RouterLink>
        <strong class="warn" v-if="connection && w.connections">原连接已删除或不可用</strong>
      </template>
    </div>
    <p v-if="error" role="alert" class="error">无法刷新 · {{ error }}</p>
    <p class="loading" v-else-if="!ready">正在加载备份…</p>
    <div v-for="t in active" :key="t.id" class="bar">
      <RouterLink :to="'/tasks/' + t.id"
        >{{ t.connection_name }} · {{ w.title(t.plugin, t.action) }} #{{ t.id }}</RouterLink
      >
      {{ labels[t.state] }} {{ progress[t.id] ?? (monitor === t.id ? tab.progress : '') }}
    </div>
    <div class="bar">
      <h2>备份文件</h2>
      <select aria-label="筛选备份状态" v-model="tab.backupFilter">
        <option :value="undefined">全部状态</option>
        <option v-for="(text, id) in statuses" :value="id" :key="id">
          {{ id === 'available' ? '可用' : text }}
        </option>
      </select>
      <small class="push"
        >{{ list.length }} 份 ·
        {{ size(list.reduce((n, b) => n + b.size, 0)) }}　文件未加密，请妥善保管</small
      >
      <button @click="paused = !paused">{{ paused ? '继续刷新' : '暂停刷新' }}</button>
    </div>
    <p role="alert" class="error" v-if="!selected">{{ message }}</p>
    <div v-if="info && !selected" class="bar" role="status">
      {{ info
      }}<button v-if="!download" class="push" aria-label="关闭下载提示" @click="info = ''">×</button
      ><button v-if="download" @click="download.abort()">取消下载</button>
    </div>
    <Rows v-if="list.length" name="backups"
      ><table>
        <thead>
          <tr>
            <th>时间</th>
            <th v-if="!connection">连接</th>
            <th>大小</th>
            <th>来源</th>
            <th>状态</th>
            <th>按天保留至</th>
            <th>SHA-256</th>
            <th>操作</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="b in list.slice(0, limit)" :key="b.id" :data-row="b.id">
            <td data-label="时间">
              <strong :title="stamp(b.created_at)">{{ stamp(b.created_at).slice(5) }}</strong>
            </td>
            <td data-label="连接" v-if="!connection">
              {{ b.current_connection_name || b.connection_name }}
              {{ b.connection_id && !b.current_connection_name ? '（已删除）' : '' }}
            </td>
            <td data-label="大小">{{ size(b.size) }}</td>
            <td data-label="来源">
              <span class="cell">{{ source(b) }} {{ b.note }}</span>
            </td>
            <td data-label="状态" :class="usable(b) ? 'ok' : 'error'">{{ status(b) }}</td>
            <td data-label="按天保留至">
              <span class="warn" v-if="b.locked">锁定</span
              ><span v-else :title="b.retain_until ? stamp(b.retain_until) : ''">{{
                b.retain_until ? stamp(b.retain_until).slice(5, 10) : '—'
              }}</span>
            </td>
            <td data-label="SHA-256" class="muted">
              {{
                b.files.length === 1
                  ? b.files[0].sha256.slice(0, 4) + '…' + b.files[0].sha256.slice(-4)
                  : b.files.length + ' 个文件'
              }}
            </td>
            <td>
              <div class="buttons">
                <button
                  class="danger"
                  v-for="a in actions(b.plugin, restore)"
                  :key="a.id"
                  :disabled="!usable(b)"
                  @click="launch(b, a)"
                >
                  {{ a.title }}…
                </button>
                <button
                  :disabled="!usable(b) || !!download"
                  @click="b.files.length === 1 ? save(b, 0) : show(b.id)"
                >
                  下载
                </button>
                <button data-detail @click="show(b.id)">更多</button>
              </div>
            </td>
          </tr>
        </tbody>
      </table></Rows
    >
    <p v-else-if="ready" class="muted">
      {{
        tab.backupFilter
          ? '没有符合当前状态的备份，请调整筛选。'
          : '暂无备份，请选择连接并执行备份。'
      }}
    </p>
    <button v-if="list.length > limit" @click="limit += 50">加载更多备份</button>
    <Schedules :items="plans" :connection="connection" @changed="refresh" @run="output = $event" />
    <TaskOutput v-if="monitor && !tab.background" :id="monitor" :key="monitor" />
    <dialog ref="dialog" aria-label="备份详情" :class="{ confirm: removing }" @close="closed">
      <template v-if="selected">
        <h2 class="spread">
          <span
            >{{ owner ? environments[owner.environment] + ' · ' : '' }}{{ name }} · 备份 #{{
              selected.id
            }}</span
          ><code v-if="owner">{{ address(owner) }}</code>
        </h2>
        <p class="warn" v-if="selected.connection_id && !selected.current_connection_name">
          原连接已删除。删除时输入备份登记的连接名称，恢复时请另选目标。
        </p>
        <form v-if="removing" class="field" @submit.prevent="remove(selected)">
          <h3>永久删除备份 #{{ selected.id }}</h3>
          <p>
            {{ stamp(selected.created_at) }} · {{ source(selected) }} ·
            {{ selected.files.length }} 个文件 · {{ size(selected.size) }}
          </p>
          <strong class="error">将删除登记的文件与备份记录，无法撤销。</strong>
          <label
            >请输入「{{ name }}」以确认删除<input
              ref="confirmation"
              v-model="typed"
              aria-label="确认连接名称"
              autocomplete="off"
          /></label>
          <div class="buttons">
            <button class="push" type="button" @click="cancelDelete">取消</button
            ><button class="danger" :disabled="busy || !name || typed !== name || selected.locked">
              确认删除
            </button>
          </div>
        </form>
        <template v-else>
          <p>
            {{ stamp(selected.created_at) }} · {{ source(selected) }} · {{ status(selected) }} ·
            文件未加密
          </p>
          <p>
            文件校验 · {{ stamp(selected.verified_at) }}
            {{ selected.verified ? '通过' : '失败' }}（仅核对文件）
          </p>
          <p>
            恢复验证 ·
            {{
              selected.tested_at ? stamp(selected.tested_at) + ' 实际恢复并核对成功' : '尚未验证'
            }}
          </p>
          <p v-if="selected.retain_until">
            按天保留至
            {{ stamp(selected.retain_until) }}，锁定、保留份数或最近成功保护可能使实际保留更久。
          </p>
          <p class="mono">{{ selected.directory }}</p>
          <div v-for="(f, i) in selected.files" :key="i">
            <div class="spread">
              {{ f.path }} · {{ size(f.size)
              }}<button :disabled="!!download || !usable(selected)" @click="save(selected, i)">
                下载文件
              </button>
            </div>
            <small class="mono">SHA-256 {{ f.sha256 }}</small>
          </div>
          <p role="status">
            {{ info }} <button v-if="download" @click="download.abort()">取消下载</button>
          </p>
          <details>
            <summary>备份摘要</summary>
            <pre>{{ pretty(selected.summary) }}</pre>
          </details>
          <div class="tools">
            <label>备注<input v-model="note" /></label
            ><button :disabled="busy || note === selected.note" @click="patch(selected, { note })">
              保存备注</button
            ><button :disabled="busy" @click="patch(selected, { locked: !selected.locked })">
              {{ selected.locked ? '解除锁定' : '锁定' }}
            </button>
          </div>
          <p v-if="selected.locked" class="warn">已锁定，不会自动清理，解除锁定后才能删除。</p>
          <div class="buttons">
            <button @click="dialog?.close()">关闭</button>
            <button
              :disabled="busy || !['available', 'corrupt'].includes(selected.status)"
              @click="verifyFile(selected)"
            >
              校验文件
            </button>
            <button
              v-for="a in actions(selected.plugin, verify)"
              :key="a.id"
              :disabled="!usable(selected)"
              @click="launch(selected, a)"
            >
              {{ a.title }}
            </button>
            <button class="danger push" :disabled="busy || selected.locked" @click="confirmDelete">
              删除
            </button>
          </div>
        </template>
        <p role="alert" class="error">{{ message }}</p>
      </template>
    </dialog>
  </section>
</template>
