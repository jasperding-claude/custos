<script setup lang="ts">
import { computed } from 'vue'
import { isLosslessNumber } from 'lossless-json'
import { useRouter } from 'vue-router'
import { pretty, type Entry, type Task } from './api'
import { useSession } from './session'
import { object } from './schema'
import { isGraph } from './topology'
import TopologyResult from './TopologyResult.vue'
const props = defineProps<{
  view?: string
  data: unknown
  logs?: Entry[]
  /** 产生此结果的任务，用于从表格行进入后续动作。 */
  source?: Pick<Task, 'plugin' | 'connection_id'>
}>()
const session = useSession(),
  router = useRouter()
/** 行内可用的后续动作，忽略不存在的动作。 */
function actions(row: Record<string, unknown>) {
  if (!props.source || !Array.isArray(row.actions)) return []
  const known = session.catalog?.plugins.find((p) => p.id === props.source!.plugin)
  return row.actions.flatMap((a) => {
    const action = object(a) && known?.actions.find((x) => x.id === a.id)
    return action ? [{ action, input: a.input }] : []
  })
}
function follow(id: string, input: unknown) {
  const { plugin, connection_id } = props.source!
  session.repeat = { plugin, action: id, input, connection_id }
  void router.push('/action/' + plugin + '/' + id)
}
function cell(v: unknown) {
  return (
    v === null ||
    ['string', 'number', 'boolean'].includes(typeof v) ||
    isLosslessNumber(v)
  )
}
function display(v: unknown, key?: string) {
  if (v === null) return '—'
  if (key === 'status') {
    switch (v) {
      case 'ok':
        return '✓ 正常 (ok)'
      case 'unstable':
        return '△ 不稳定 (unstable)'
      case 'failed':
        return '✕ 失败 (failed)'
      case 'unverified':
        return '? 未验证 (unverified)'
    }
  }
  return String(v)
}
function line(points: number[][]) {
  let minX = Infinity,
    maxX = -Infinity,
    minY = Infinity,
    maxY = -Infinity
  for (const [x, y] of points) {
    minX = Math.min(x, minX)
    maxX = Math.max(x, maxX)
    minY = Math.min(y, minY)
    maxY = Math.max(y, maxY)
  }
  return {
    minY,
    maxY,
    coords: points
      .map(([x, y]) =>
        [
          5 + (490 * (x - minX)) / (maxX - minX || 1),
          115 - (110 * (y - minY)) / (maxY - minY || 1),
        ].join(','),
      )
      .join(' '),
  }
}
const result = computed(() => {
  const d = props.data
  if (!object(d)) return
  if (props.view === 'text' && typeof d.text === 'string')
    return { type: 'text', text: d.text } as const
  if (props.view === 'topology' && isGraph(d))
    return { type: 'topology', graph: d } as const
  if (
    props.view === 'keyvalue' &&
    Array.isArray(d.items) &&
    d.items.every(
      (i) => object(i) && typeof i.label === 'string' && cell(i.value),
    )
  )
    return {
      type: 'kv',
      items: d.items as { label: string; value: unknown }[],
    } as const
  if (
    props.view === 'table' &&
    Array.isArray(d.columns) &&
    Array.isArray(d.rows)
  ) {
    if (
      !d.columns.every(
        (c) =>
          object(c) && typeof c.key === 'string' && typeof c.title === 'string',
      )
    )
      return
    const columns = d.columns as { key: string; title: string }[]
    if (
      d.rows.length &&
      (!columns.length ||
        !d.rows.every(
          (row) =>
            object(row) &&
            columns.every((c) => !Object.hasOwn(row, c.key) || cell(row[c.key])),
        ))
    )
      return
    return {
      type: 'table',
      columns,
      rows: d.rows as Record<string, unknown>[],
      notes: Array.isArray(d.notes)
        ? d.notes.filter((n) => typeof n === 'string')
        : [],
    } as const
  }
  if (
    props.view === 'chart' &&
    Array.isArray(d.series) &&
    d.series.every(
      (s) =>
        object(s) &&
        typeof s.name === 'string' &&
        Array.isArray(s.points) &&
        s.points.every(
          (p) => Array.isArray(p) && p.length === 2 && p.every(Number.isFinite),
        ),
    )
  ) {
    return {
      type: 'chart',
      series: (d.series as { name: string; points: number[][] }[]).map((s) => ({
        ...s,
        ...line(s.points),
      })),
    } as const
  }
})
const followed = computed(
  () =>
    result.value?.type === 'table' &&
    result.value.rows.some((r) => actions(r).length),
)
</script>
<template>
  <pre v-if="!result">{{ pretty(data) }}</pre>
  <pre v-else-if="result.type === 'text'">{{ result.text || '暂无数据' }}</pre>
  <TopologyResult
    v-else-if="result.type === 'topology'"
    :graph="result.graph"
    :logs="logs"
  />
  <template v-else-if="result.type === 'kv'">
    <p v-if="!result.items.length">暂无数据</p>
    <dl v-for="(item, i) in result.items" :key="i">
      <dt>{{ item.label }}</dt>
      <dd>{{ display(item.value, item.label) }}</dd>
    </dl>
  </template>
  <template v-else-if="result.type === 'table'">
    <p v-if="!result.rows.length">暂无数据</p>
    <div v-else class="table-scroll"><table>
      <thead>
        <tr>
          <th v-for="c in result.columns" :key="c.key">{{ c.title }}</th>
          <th v-if="followed">操作</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="(row, i) in result.rows" :key="i">
          <td v-for="c in result.columns" :key="c.key" :data-label="c.title">
            <span class="cell">{{ Object.hasOwn(row, c.key) ? display(row[c.key], c.key) : "—" }}</span>
          </td>
          <td v-if="followed" :data-label="actions(row).length ? '操作' : undefined">
            <button
              v-for="a in actions(row)"
              :key="a.action.id"
              type="button"
              :class="{ danger: a.action.risk === 'dangerous' }"
              @click="follow(a.action.id, a.input)"
            >
              {{ a.action.title }}
            </button>
          </td>
        </tr>
      </tbody>
    </table></div>
    <ul v-if="result.notes.length" class="muted">
      <li v-for="note in result.notes" :key="note">{{ note }}</li>
    </ul>
  </template>
  <template v-else>
    <p v-if="!result.series.length">暂无数据</p>
    <div v-for="(s, i) in result.series" :key="i">
      <strong>{{ s.name }}</strong>
      <template v-if="s.points.length">
        <small>范围 {{ s.minY }} – {{ s.maxY }}</small>
        <svg viewBox="0 0 500 120" role="img" :aria-label="s.name">
          <polyline
            :points="s.coords"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
          />
          <circle
            v-if="s.points.length === 1"
            cx="5"
            cy="115"
            r="4"
            fill="currentColor"
          />
        </svg>
        <details>
          <summary>时间与数值</summary>
          <pre>{{ pretty(s.points) }}</pre>
        </details>
      </template>
      <p v-else>暂无数据</p>
    </div>
  </template>
</template>
