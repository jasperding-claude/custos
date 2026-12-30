<script setup lang="ts">
import { computed, nextTick, ref, shallowRef } from 'vue'
import {
  ApiError,
  decode,
  pretty,
  type Preset,
  type PresetContent,
  type PresetSummary,
} from './api'
import { useWorkspace } from './workspace'
import { object } from './schema'
import { useSession } from './session'
const props = defineProps<{
  preset?: number
  plugin: string
  action: string
  /** 返回已校验的当前输入，不合格时返回 undefined。 */
  read: () => unknown
  /** 当前选择的连接，随配置保存。 */
  connection?: number
}>()
const emit = defineEmits<{ load: [input: unknown, connection?: number] }>()
const session = useSession(),
  workspace = useWorkspace()
const items = shallowRef<PresetSummary[]>([]),
  current = shallowRef<PresetSummary>(),
  name = ref(''),
  message = ref(''),
  failed = ref(false),
  busy = ref(false),
  removing = ref<number>()
// 名称未改时更新已载入的配置，改名则另存为新配置。
const updating = computed(() => current.value && current.value.name === name.value.trim())
function tell(text: string, error = false) {
  message.value = text
  failed.value = error
}
async function run(work: () => Promise<void>) {
  if (busy.value) return
  busy.value = true
  tell('')
  try {
    await work()
  } catch (e) {
    const where = e instanceof ApiError && e.path ? e.path + ' ' : ''
    const rule = e instanceof ApiError && e.rule ? ' ' + e.rule : ''
    tell(where + (e instanceof Error ? e.message : String(e)) + rule, true)
  } finally {
    busy.value = false
  }
}
async function refresh() {
  const all = (await session.api.presets()).items
  workspace.presets = all
  items.value = all.filter((p) => p.plugin === props.plugin && p.action === props.action)
}

const load = (id: number) =>
  run(async () => {
    const preset = await session.api.preset(id)
    if (!preset || preset.action !== props.action || preset.plugin !== props.plugin)
      throw new Error('已存配置不存在或不适用于此动作')
    current.value = preset
    name.value = preset.name
    emit('load', preset.input, preset.connection_id ?? undefined)
    tell('已载入「' + preset.name + '」')
  })
void run(refresh).then(() => {
  if (props.preset) void load(props.preset)
})
const save = () =>
  run(async () => {
    const input = props.read()
    if (input === undefined) return
    let saved: Preset
    if (updating.value && current.value) {
      const { id, version } = current.value
      saved = await session.api.updatePreset(id, version, name.value, input, props.connection)
    } else {
      const { plugin, action } = props
      const content = { name: name.value, plugin, action, input }
      saved = await session.api.createPreset(content, props.connection)
    }
    current.value = saved
    name.value = saved.name
    tell('已保存「' + saved.name + '」')
    await refresh()
  })
const remove = (p: PresetSummary) =>
  run(async () => {
    // 首次点击只要求确认，避免误删。
    if (removing.value !== p.id) {
      removing.value = p.id
      return
    }
    removing.value = undefined
    await session.api.deletePreset(p.id, p.version)
    if (current.value?.id === p.id) current.value = undefined
    tell('已删除「' + p.name + '」')
    await refresh()
  })

const dialog = ref<HTMLDialogElement>(),
  area = ref<HTMLTextAreaElement>(),
  text = ref(''),
  exporting = ref(false),
  problem = ref('')
async function show(content: string, out: boolean) {
  text.value = content
  exporting.value = out
  problem.value = ''
  dialog.value?.showModal()
  await nextTick()
  if (out) area.value?.select()
  else area.value?.focus()
}
const exportPreset = (id: number) =>
  run(async () => {
    const { name, plugin, action, input } = await session.api.preset(id)
    await show(pretty({ name, plugin, action, input }), true)
  })
async function copy() {
  area.value?.select()
  try {
    await navigator.clipboard.writeText(text.value)
    problem.value = '已复制'
  } catch {
    problem.value = '无法自动复制，内容已选中，请按 ⌘C 或 Ctrl+C'
  }
}
async function pick(event: Event) {
  const file = (event.target as HTMLInputElement).files?.[0]
  if (file) text.value = await file.text()
}
async function importPreset() {
  problem.value = ''
  let content: PresetContent
  try {
    const parsed = decode(text.value)
    if (!object(parsed) || typeof parsed.name !== 'string') throw new Error()
    content = parsed as unknown as PresetContent
  } catch {
    problem.value = '内容不是有效的配置'
    return
  }
  if (content.plugin !== props.plugin || content.action !== props.action) {
    problem.value = '该配置属于其他动作（' + content.plugin + ' / ' + content.action + '）'
    return
  }
  const { name: base, plugin, action, input } = content
  for (let i = 1; ; i++) {
    const unique = i === 1 ? base : base + ' (' + i + ')'
    try {
      const saved = await session.api.createPreset({
        name: unique,
        plugin,
        action,
        input,
      })
      dialog.value?.close()
      await run(refresh)
      tell('已导入「' + saved.name + '」')
      return
    } catch (e) {
      // 重名时自动编号，其他错误交给用户处理。
      if (e instanceof ApiError && e.code === 'preset_exists' && i < 50) continue
      const where = e instanceof ApiError && e.path ? e.path + ' ' : ''
      problem.value = where + (e instanceof Error ? e.message : String(e))
      return
    }
  }
}
</script>
<template>
  <section class="panel presets">
    <div class="spread">
      <h2>已存配置</h2>
      <button type="button" @click="show('', false)">导入</button>
    </div>
    <p v-if="!items.length"><small>还没有保存过配置</small></p>
    <ul>
      <li v-for="p in items" :key="p.id" class="spread">
        <strong>{{ p.name }}</strong>
        <span class="actions">
          <button type="button" :disabled="busy" @click="load(p.id)">载入</button>
          <button type="button" :disabled="busy" @click="exportPreset(p.id)">导出</button>
          <button
            type="button"
            :class="{ danger: removing === p.id }"
            :disabled="busy"
            @click="remove(p)"
            @blur="removing = undefined"
          >
            {{ removing === p.id ? '确认删除' : '删除' }}
          </button>
        </span>
      </li>
    </ul>
    <form class="save" @submit.prevent="save">
      <input
        v-model="name"
        aria-label="配置名称"
        placeholder="为当前填写的内容命名"
        maxlength="100"
      />
      <button type="submit" :disabled="busy || !name.trim()">
        {{ updating ? '更新' : '保存' }}
      </button>
    </form>
    <p :class="{ error: failed }" role="status">{{ message }}</p>
    <dialog ref="dialog" class="wide" aria-labelledby="preset-title">
      <h2 id="preset-title">{{ exporting ? '导出配置' : '导入配置' }}</h2>
      <input
        v-if="!exporting"
        type="file"
        accept="application/json,.json"
        aria-label="选择配置文件"
        @change="pick"
      />
      <textarea
        ref="area"
        v-model="text"
        rows="14"
        :readonly="exporting"
        :aria-label="exporting ? '配置内容' : '粘贴配置内容'"
      />
      <p role="status">{{ problem }}</p>
      <div class="spread">
        <button type="button" @click="dialog?.close()">关闭</button>
        <button v-if="exporting" type="button" @click="copy">复制</button>
        <button v-else type="button" :disabled="!text.trim()" @click="importPreset">
          确认导入
        </button>
      </div>
    </dialog>
  </section>
</template>
