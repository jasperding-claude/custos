<script setup lang="ts">
import TaskOutput from './TaskOutput.vue'
import { computed, onUnmounted, ref, shallowRef, watch } from 'vue'
import { useRouter } from 'vue-router'
import { pretty, type Saved, type Summary, type Task } from './api'
import { environments, explain, split, visible } from './connections'
import { useSession } from './session'
import { useTab, useWorkspace } from './workspace'
import LastTest from './LastTest.vue'
import Outcome from './Outcome.vue'
import StateLabel from './StateLabel.vue'
const props = defineProps<{ id: number }>()
const tab = useTab(),
  workspace = useWorkspace()
const session = useSession(),
  router = useRouter()
const saved = shallowRef<Saved>(),
  tasks = shallowRef<Summary[]>([]),
  test = shallowRef<Task>(),
  error = ref(''),
  busy = ref(false),
  removing = ref(false)
let alive = true,
  version = 0
onUnmounted(() => (alive = false))
async function load() {
  const n = ++version
  try {
    const [c, page] = await Promise.all([
      session.api.connection(props.id),
      session.api.tasks(undefined, props.id),
    ])
    if (n !== version) return
    saved.value = c
    error.value = ''
    tasks.value = page.items.slice(0, 10)
  } catch (e) {
    if (n === version) {
      saved.value = undefined
      error.value = explain(e)
    }
  }
}
watch(() => [session.epoch, session.reset], load, { immediate: true })
const plugin = computed(() => session.catalog?.plugins.find((p) => p.id === saved.value?.plugin))
const actions = computed(() =>
  plugin.value
    ? visible(plugin.value).filter((a) => a.connection && a.id !== plugin.value!.connection?.test)
    : [],
)
const title = (id: string) => plugin.value?.actions.find((a) => a.id === id)?.title ?? id
const fields = computed(() => {
  const c = saved.value
  if (!c) return []
  const schema = plugin.value?.connection?.schema ?? {}
  const known = split(schema)
  return [
    ...Object.entries(c.config).map(([k, v]) => [
      schema.properties?.[k]?.title ?? k,
      typeof v === 'string' ? v : pretty(v),
    ]),
    ...known.secrets.map((s) => [s.title, c.secrets.includes(s.key) ? '已设置' : '未设置']),
  ]
})
async function run(work: () => Promise<void>) {
  if (busy.value) return
  busy.value = true
  error.value = ''
  try {
    await work()
  } catch (e) {
    error.value = explain(e)
  } finally {
    busy.value = false
  }
}
const tryOut = () =>
  run(async () => {
    test.value = undefined
    const { id } = await session.api.testConnection(props.id)
    tab.output = id
    test.value = await session.settled(id, () => alive)
    await workspace.loadConnections()
    if (alive) await load()
  })
const remove = () =>
  run(async () => {
    if (!removing.value) {
      removing.value = true
      return
    }
    removing.value = false
    await session.api.deleteConnection(props.id, saved.value!.version)
    await workspace.loadConnections()
    await router.push('/connections')
  })
</script>
<template>
  <RouterLink to="/connections">← 全部连接</RouterLink>
  <p v-if="!saved" class="error">{{ error }}</p>
  <template v-else>
    <h1>{{ saved.name }} · {{ environments[saved.environment] }}</h1>
    <section class="panel">
      <div class="spread">
        <LastTest :test="saved.last_test" />
        <span class="buttons">
          <button :disabled="busy || !plugin" @click="tryOut">
            {{ busy ? '请稍候…' : '测试连接' }}
          </button>
          <RouterLink class="button" :to="'/connections/' + id + '/edit'">编辑</RouterLink>
          <button
            :class="{ danger: removing }"
            :disabled="busy"
            @click="remove"
            @blur="removing = false"
          >
            {{ removing ? '确认删除' : '删除' }}
          </button>
        </span>
      </div>
      <p class="error" role="alert">{{ error }}</p>
      <Outcome
        v-if="test"
        :task="test"
        :view="plugin?.actions.find((a) => a.id === plugin?.connection?.test)?.result_view"
      />
      <dl v-for="[label, text] in fields" :key="label">
        <dt>{{ label }}</dt>
        <dd>{{ text }}</dd>
      </dl>
    </section>
    <p v-if="session.catalog && !plugin" class="error">
      此连接所属的插件未安装：{{ saved.plugin }}
    </p>
    <h2>可执行的动作</h2>
    <div class="action-list">
      <RouterLink
        v-for="a in actions"
        :key="a.id"
        class="action-link"
        :to="'/action/' + saved.plugin + '/' + a.id + '?connection=' + id"
      >
        <strong>{{ a.title }}</strong>
        <small>{{ a.risk === 'dangerous' ? '需预览并确认' : a.id }}</small>
      </RouterLink>
    </div>
    <h2>最近的任务</h2>
    <div class="panel">
      <p v-if="!tasks.length">还没有使用此连接执行过任务</p>
      <p v-for="t in tasks" :key="t.id" class="spread">
        <RouterLink :to="'/tasks/' + t.id">#{{ t.id }} · {{ title(t.action) }}</RouterLink>
        <span
          ><StateLabel :state="t.state" />
          <small>{{ new Date(t.created_at).toLocaleString() }}</small></span
        >
      </p>
    </div>
  </template>
  <TaskOutput v-if="tab.output" :key="tab.output" :id="tab.output" />
</template>
