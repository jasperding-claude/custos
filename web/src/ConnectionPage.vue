<script setup lang="ts">
import TaskOutput from './TaskOutput.vue'
import { computed, onUnmounted, ref, shallowRef, watch } from 'vue'
import { useRouter } from 'vue-router'
import { pretty, type CredentialSide, type Saved, type Summary, type Task } from './api'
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
const rotation = shallowRef<Task>()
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
    const failure =
      c.rotation_task && !c.rotation_active
        ? await session.api.task(c.rotation_task).catch(() => undefined)
        : undefined
    if (n !== version) return
    rotation.value = failure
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
const sides = { current: '原密码', staged: '新密码' } as const
const checks = ref<Partial<Record<CredentialSide, Task>>>({})
watch(
  () => workspace.connection(props.id),
  (next) => {
    if (
      next?.rotation_task !== saved.value?.rotation_task ||
      next?.rotation_active !== saved.value?.rotation_active
    )
      void load()
  },
)
watch(
  () => saved.value?.rotation_task,
  () => {
    checks.value = {}
    test.value = undefined
  },
)
function probe(side: CredentialSide) {
  return run(async () => {
    const rotation = saved.value?.rotation_task
    delete checks.value[side]
    const { id } = await session.api.testConnection(props.id, side)
    tab.output = id
    const task = await session.settled(id, () => alive)
    if (rotation === saved.value?.rotation_task) checks.value[side] = task
  })
}
function choose(side: CredentialSide) {
  return run(async () => {
    if (!saved.value || checks.value[side]?.state !== 'succeeded') return
    saved.value = await session.api.resolveRotation(props.id, side, saved.value.version)
    await workspace.loadConnections()
    await load()
  })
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
      <template v-if="saved.rotation_task">
        <h2 class="warn">◆ {{ saved.rotation_active ? '正在修改密码' : '密码待确认' }}</h2>
        <p>
          任务、计划与视图已暂停。查看
          <RouterLink :to="'/tasks/' + saved.rotation_task"
            >改密任务 #{{ saved.rotation_task }}</RouterLink
          >。 即使任务失败，密码也可能已经改变。
        </p>
        <template v-if="!saved.rotation_active">
          <p v-if="rotation?.error_message" class="error rotation-error">
            {{ rotation.error_message }}
          </p>
          <p>
            请分别测试，避免反复尝试导致账号锁定。选定可用密码后，另一份将从本地删除，计划恢复执行。
          </p>
          <div v-for="(label, side) in sides" :key="side" class="buttons recovery">
            <button :disabled="busy || !plugin" @click="probe(side)">测试{{ label }}</button>
            <StateLabel v-if="checks[side]" :state="checks[side]!.state" />
            <button
              class="push"
              :disabled="busy || checks[side]?.state !== 'succeeded'"
              @click="choose(side)"
            >
              选用{{ label }}
            </button>
            <span v-if="checks[side]?.error_message" class="error">{{
              checks[side]?.error_message
            }}</span>
          </div>
        </template>
      </template>
      <div v-else class="spread">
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
    <h2 v-if="!saved.rotation_task">可执行的动作</h2>
    <div v-if="!saved.rotation_task" class="action-list">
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
        <span class="buttons">
          <StateLabel :state="t.state" />
          <small>{{ new Date(t.created_at).toLocaleString() }}</small></span
        >
      </p>
    </div>
  </template>
  <TaskOutput v-if="tab.output" :key="tab.output" :id="tab.output" />
</template>
<style scoped>
.recovery {
  max-width: 32rem;
  margin: 8px 0;
}
.recovery .error {
  flex-basis: 100%;
}
</style>
