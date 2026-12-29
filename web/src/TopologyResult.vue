<script setup lang="ts">
import { computed } from 'vue'
import { useRouter } from 'vue-router'
import type { Entry } from './api'
import { isTopology } from './schema'
import { useSession } from './session'
import { extract, type Graph } from './topology'
import TopologyView from './TopologyView.vue'
const props = defineProps<{ graph: Graph; logs?: Entry[] }>()
const session = useSession(),
  router = useRouter()
// 任何以网络图为输入的动作都可以接收选取的内容，不限定插件。
const target = computed(() => {
  for (const p of session.catalog?.plugins ?? [])
    for (const a of p.actions)
      for (const [field, s] of Object.entries(a.input_schema?.properties ?? {}))
        if (isTopology(s)) {
          const seed = Object.fromEntries(
            Object.entries(a.input_schema.properties ?? {})
              .filter(([, c]) => c.default !== undefined)
              .map(([k, c]) => [k, c.default]),
          )
          return { plugin: p.id, action: a.id, field, seed }
        }
})
function create(ids: Set<string>) {
  if (!target.value) return
  const { plugin, action, field, seed } = target.value
  session.repeat = {
    plugin,
    action,
    input: { ...seed, [field]: extract(props.graph, ids) },
  }
  void router.push('/action/' + plugin + '/' + action)
}
</script>
<template>
  <p v-for="(note, i) in graph.summary?.notes" :key="i" class="muted">
    {{ note }}
  </p>
  <TopologyView
    :graph="graph"
    :logs="logs"
    :pickable="!!target"
    @pick="create"
  />
</template>
