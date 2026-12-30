<script setup lang="ts">
import Rows from './Rows.vue'
import { computed, ref, onBeforeUnmount, onDeactivated, nextTick } from 'vue'
import { isLosslessNumber } from 'lossless-json'
import { useRouter } from 'vue-router'
import { pretty, type Entry, type Task } from './api'
import { useSession } from './session'
import { object } from './schema'
import { isGraph } from './topology'
import TopologyResult from './TopologyResult.vue'
const props = defineProps<{
  live?: { search: string; hierarchy: boolean }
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
  menu.value = undefined
  const { plugin, connection_id } = props.source!
  session.repeat = { plugin, action: id, input, connection_id }
  void router.push('/action/' + plugin + '/' + id)
}
function cell(v: unknown) {
  return v === null || ['string', 'number', 'boolean'].includes(typeof v) || isLosslessNumber(v)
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
  if (props.view === 'topology' && isGraph(d)) return { type: 'topology', graph: d } as const
  if (
    props.view === 'keyvalue' &&
    Array.isArray(d.items) &&
    d.items.every((i) => object(i) && typeof i.label === 'string' && cell(i.value))
  )
    return {
      type: 'kv',
      items: d.items as { label: string; value: unknown }[],
    } as const
  if (props.view === 'table' && Array.isArray(d.columns) && Array.isArray(d.rows)) {
    if (
      !d.columns.every((c) => object(c) && typeof c.key === 'string' && typeof c.title === 'string')
    )
      return
    const columns = d.columns as { key: string; title: string; format?: string }[]
    if (
      d.rows.length &&
      (!columns.length ||
        !d.rows.every(
          (row) =>
            object(row) && columns.every((c) => !Object.hasOwn(row, c.key) || cell(row[c.key])),
        ))
    )
      return
    return {
      type: 'table',
      columns,
      rows: d.rows as Record<string, unknown>[],
      notes: Array.isArray(d.notes) ? d.notes.filter((n) => typeof n === 'string') : [],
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
        s.points.every((p) => Array.isArray(p) && p.length === 2 && p.every(Number.isFinite)),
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
  () => result.value?.type === 'table' && result.value.rows.some((r) => actions(r).length),
)
type Row = Record<string, unknown>
const selected = ref<string>(),
  menu = ref<{ key: string; x: number; y: number }>()
const box = ref<HTMLElement>(),
  detail = ref<HTMLElement>(),
  popover = ref<HTMLElement>()
function rowKey(row: Row) {
  return row.id != null && cell(row.id) ? pretty(row.id) : pretty(row)
}
function level(row: Row) {
  return props.live?.hierarchy !== false && typeof row.level === 'number'
    ? Math.min(20, Math.max(0, Math.floor(row.level)))
    : 0
}
function tone(row: Row, key: string) {
  return object(row.tones) ? row.tones[key] : undefined
}
function formatted(row: Row, { key, format }: { key: string; format?: string }) {
  const value = row[key]
  if (format === 'duration' && typeof value === 'number' && Number.isFinite(value) && value >= 0) {
    const seconds = Math.floor(value)
    const pad = (n: number) => String(n).padStart(2, '0')
    const hours = Math.floor(seconds / 3600)
    return (hours ? hours + ':' : '') + pad(Math.floor(seconds / 60) % 60) + ':' + pad(seconds % 60)
  }
  return text(row, key)
}
function text(row: Row, key: string) {
  return Object.hasOwn(row, key) ? display(row[key], key) : '—'
}
const records = computed(() => {
  const t = result.value
  if (t?.type !== 'table') return []
  const query = props.live?.search.trim().toLowerCase()
  const comparison = query?.match(/^(.+?)\s*(>=|<=|>|<|=)\s*(-?\d+(?:\.\d+)?)$/)
  const column =
    comparison &&
    t.columns.find((c) => [c.key, c.title].some((label) => label.toLowerCase() === comparison[1]))
  return t.rows
    .filter((r) => {
      if (!query) return true
      if (!comparison || !column)
        return t.columns.some((c) => text(r, c.key).toLowerCase().includes(query))
      const v = Number(text(r, column.key)),
        threshold = Number(comparison[3])
      switch (comparison[2]) {
        case '>':
          return v > threshold
        case '>=':
          return v >= threshold
        case '<':
          return v < threshold
        case '<=':
          return v <= threshold
        default:
          return v === threshold
      }
    })
    .map((row, i) => ({ row, key: props.live ? rowKey(row) : String(i) }))
})
const current = computed(() => records.value.find((x) => x.key === selected.value)?.row)
function select(key: string, open = false) {
  if (!props.live) return
  menu.value = undefined
  selected.value = key
  if (open) void nextTick(() => detail.value?.focus())
}
function keydown(e: KeyboardEvent, i: number) {
  if (!props.live || e.target !== e.currentTarget || e.isComposing) return
  if (e.key === 'Enter') select(records.value[i].key, true)
  else if (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey))
    context(e, records.value[i].key)
  else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    const n = i + (e.key === 'ArrowDown' ? 1 : -1)
    if (records.value[n]) {
      select(records.value[n].key)
      box.value?.querySelectorAll<HTMLTableRowElement>('tbody tr')[n]?.focus()
    }
  } else return
  e.preventDefault()
}
function context(e: MouseEvent | KeyboardEvent, key: string) {
  if (!props.live) return
  e.preventDefault()
  select(key)
  const rect = (e.currentTarget as HTMLElement).getBoundingClientRect()
  menu.value = {
    key,
    x: e instanceof MouseEvent ? e.clientX : rect.left,
    y: e instanceof MouseEvent ? e.clientY : rect.top,
  }
  void nextTick(() => {
    if (!popover.value || !menu.value) return
    menu.value.x = Math.max(0, Math.min(menu.value.x, innerWidth - popover.value.offsetWidth))
    menu.value.y = Math.max(0, Math.min(menu.value.y, innerHeight - popover.value.offsetHeight))
    popover.value.querySelector('button')?.focus({ preventScroll: true })
  })
}
function outside(event: Event) {
  if (menu.value && !popover.value?.contains(event.target as Node)) menu.value = undefined
}
if (props.live) {
  document.addEventListener('pointerdown', outside)
  onBeforeUnmount(() => document.removeEventListener('pointerdown', outside))
  onDeactivated(() => (menu.value = undefined))
}
</script>
<template>
  <pre v-if="!result">{{ pretty(data) }}</pre>
  <pre v-else-if="result.type === 'text'">{{ result.text || '暂无数据' }}</pre>
  <TopologyResult v-else-if="result.type === 'topology'" :graph="result.graph" :logs="logs" />
  <template v-else-if="result.type === 'kv'">
    <p v-if="!result.items.length">暂无数据</p>
    <div v-if="live" class="instance">
      <table>
        <thead>
          <tr>
            <th>项目</th>
            <th>值</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="(item, i) in result.items" :key="i">
            <td data-label="项目">{{ item.label }}</td>
            <td data-label="值">{{ display(item.value, item.label) }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <template v-else>
      <dl v-for="(item, i) in result.items" :key="i">
        <dt>{{ item.label }}</dt>
        <dd>{{ display(item.value, item.label) }}</dd>
      </dl>
    </template>
  </template>
  <template v-else-if="result.type === 'table'">
    <p v-if="!result.rows.length">暂无数据<span v-if="live">，请稍后刷新或调整查询条件</span></p>
    <p v-else-if="!records.length">没有匹配的行，请调整筛选条件。</p>
    <div v-if="records.length" ref="box" :class="{ 'table-scroll live-grid': live }">
      <component :is="live ? 'div' : Rows" name="result">
        <table>
          <thead>
            <tr>
              <th v-for="c in result.columns" :key="c.key">{{ c.title }}</th>
              <th v-if="followed">操作</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="({ row, key }, i) in records"
              :key="key"
              :data-tone="row.tone"
              :tabindex="live ? (selected === key || (!current && !i) ? 0 : -1) : undefined"
              :aria-selected="live ? selected === key : undefined"
              @click="select(key)"
              @dblclick="select(key, true)"
              @keydown="keydown($event, i)"
              @contextmenu="context($event, key)"
            >
              <td
                v-for="(c, j) in result.columns"
                :key="c.key"
                :data-label="c.title"
                :data-tone="tone(row, c.key)"
              >
                <span
                  class="cell"
                  :style="
                    !j && level(row) ? { paddingLeft: (level(row) - 1) * 14 + 'px' } : undefined
                  "
                >
                  <span v-if="!j && level(row)" :aria-label="'层级 ' + level(row)">└ </span
                  >{{ formatted(row, c) }}
                </span>
              </td>
              <td v-if="followed" :data-label="actions(row).length ? '操作' : undefined">
                <button
                  v-for="a in actions(row)"
                  :key="a.action.id"
                  type="button"
                  :class="{ danger: a.action.risk === 'dangerous' }"
                  @click.stop="follow(a.action.id, a.input)"
                >
                  {{ a.action.title }}
                </button>
              </td>
            </tr>
          </tbody>
        </table>
      </component>
    </div>
    <div
      v-if="menu"
      ref="popover"
      role="menu"
      class="row-menu"
      :style="{ left: menu.x + 'px', top: menu.y + 'px' }"
      @keydown.esc="menu = undefined"
      @focusout="
        $event.relatedTarget &&
        !popover?.contains($event.relatedTarget as Node) &&
        (menu = undefined)
      "
    >
      <template v-if="current">
        <button role="menuitem" @click="select(menu.key, true)">行详情</button>
        <button
          v-for="a of actions(current)"
          :key="a.action.id"
          role="menuitem"
          :class="{ danger: a.action.risk === 'dangerous' }"
          @click="follow(a.action.id, a.input)"
        >
          {{ a.action.title }}
        </button>
      </template>
      <button v-else @click="menu = undefined">该行已不在列表中 · 关闭</button>
    </div>
    <section
      v-if="live && current"
      ref="detail"
      tabindex="-1"
      aria-label="行详情"
      class="row-details"
    >
      <div class="spread">
        <strong>行详情</strong
        ><button @click="selected = undefined" aria-label="关闭行详情">×</button>
      </div>
      <dl v-for="c of result.columns" :key="c.key">
        <dt>{{ c.title }}</dt>
        <dd>{{ formatted(current, c) }}</dd>
      </dl>
    </section>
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
          <polyline :points="s.coords" fill="none" stroke="currentColor" stroke-width="2" />
          <circle v-if="s.points.length === 1" cx="5" cy="115" r="4" fill="currentColor" />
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
