<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { useWorkspace } from './workspace'
import { address } from './connections'
import { useSession } from './session'
const router = useRouter(),
  workspace = useWorkspace(),
  session = useSession()
const query = ref(''),
  mobile = ref(globalThis.matchMedia?.('(max-width:639px)').matches ?? false),
  index = ref(0)
const dialog = ref<HTMLDialogElement>(),
  input = ref<HTMLInputElement>()
const results = computed(() => {
  const list = [
    ...(workspace.connections ?? []).map((c) => ({
      title: c.name,
      info: address(c),
      path: '/connections/' + c.id,
    })),
    ...workspace.graphs.map((p) => ({
      title: p.name,
      info: '网络图',
      path: '/action/' + p.plugin + '/' + p.action + '?preset=' + p.id,
    })),
    ...workspace.actions
      .filter(({ a }) => !mobile.value || a.mobile)
      .map(({ a, p, path }) => ({
        title: a.title,
        info: [
          p.name,
          p.id,
          'v' + p.version,
          a.id,
          a.risk === 'dangerous' ? '需预览并确认' : a.risk === 'caution' ? '谨慎执行' : '',
        ].join(' '),
        path,
      })),
    ...workspace.tasks.map((t) => ({
      title: '#' + t.id + ' · ' + workspace.title(t.plugin, t.action),
      info: t.connection_name ?? '最近任务',
      path: '/tasks/' + t.id,
    })),
  ]
  return list.filter((x) =>
    (x.title + ' ' + x.info).toLowerCase().includes(query.value.trim().toLowerCase()),
  )
})
watch(results, () => (index.value = 0))
function key(e: KeyboardEvent) {
  if (e.isComposing || e.keyCode === 229 || !results.value.length) return
  if (e.key === 'Enter') return go(results.value[index.value].path)
  if (!['ArrowDown', 'ArrowUp'].includes(e.key)) return
  e.preventDefault()
  const n = results.value.length
  index.value = (index.value + (e.key === 'ArrowDown' ? 1 : n - 1)) % n
  void nextTick(() =>
    document.getElementById('choice-' + index.value)?.scrollIntoView?.({ block: 'nearest' }),
  )
}
function go(path: string) {
  dialog.value?.close()
  void router.push(path)
}
function show() {
  query.value = ''
  index.value = 0
  dialog.value?.showModal()
  input.value?.focus()
}
defineExpose({ show })
</script>
<template>
  <dialog class="finder" ref="dialog" aria-label="查找">
    <div class="tools">
      <input
        type="search"
        ref="input"
        role="combobox"
        v-model="query"
        aria-label="搜索"
        aria-autocomplete="list"
        aria-expanded="true"
        aria-controls="choices"
        :aria-activedescendant="results.length ? 'choice-' + index : undefined"
        placeholder="查找连接、动作、网络图或最近任务"
        @keydown="key"
      />
      <button @click="dialog?.close()">关闭</button>
    </div>
    <label><input type="checkbox" v-model="mobile" /> 仅移动端动作</label>
    <p v-for="e in session.catalog?.errors" :key="e.path" class="error">{{ e.message }}</p>
    <div role="listbox" id="choices" aria-label="查找结果">
      <div
        v-for="(item, i) in results"
        :key="item.path"
        :id="'choice-' + i"
        role="option"
        :aria-selected="i === index"
        @click="go(item.path)"
      >
        <span>{{ item.title }}</span><small>{{ item.info }}</small>
      </div>
    </div>
    <p v-if="!results.length">没有匹配项，请修改关键词或筛选条件。</p>
  </dialog>
</template>
