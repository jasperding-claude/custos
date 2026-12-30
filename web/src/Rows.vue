<script setup lang="ts">
import { nextTick, onMounted, onUnmounted, ref, shallowRef } from 'vue'
import { useTab } from './workspace'
const props = defineProps<{ name: string }>()
const tab = useTab(),
  box = ref<HTMLElement>(),
  dialog = ref<HTMLDialogElement>()
const actions = shallowRef<HTMLElement[]>([]),
  cells = ref<string[][]>([])
let previous: HTMLTableRowElement | undefined
// 只更新前后两行，移动焦点无需重新渲染整张结果表。
function select(row: HTMLTableRowElement, focus = true) {
  if (previous !== row) {
    if (!previous) {
      const first = box.value?.querySelector<HTMLTableRowElement>('tr[tabindex="0"]')
      if (first) first.tabIndex = -1
    }
    previous?.setAttribute('aria-selected', 'false')
    if (previous) previous.tabIndex = -1
    previous = row
  }
  row.tabIndex = 0
  row.setAttribute('aria-selected', 'true')

  ;(tab.selected ??= {})[props.name] = Number(row.dataset.row ?? row.sectionRowIndex)
  if (focus) row.focus()
}
function restore() {
  const rows = box.value?.querySelectorAll<HTMLTableRowElement>('tbody tr')
  if (!rows?.length) return
  if (previous && !previous.isConnected) previous = undefined
  const id = tab.selected?.[props.name]
  const row =
    id === undefined
      ? undefined
      : Array.from(rows).find((r) => Number(r.dataset.row ?? r.sectionRowIndex) === id)
  if (row) select(row, false)
  else rows[0].tabIndex = 0
}
const observer = new MutationObserver(restore)
onMounted(() => {
  restore()
  observer.observe(box.value!, { childList: true, subtree: true })
})
onUnmounted(() => observer.disconnect())
function event(e: MouseEvent | KeyboardEvent) {
  const target = e.target as Element
  const row = target.closest<HTMLTableRowElement>('tbody tr')
  if (!row || target.closest('button,a,input,select')) return
  if (e instanceof KeyboardEvent) {
    if (e.isComposing) return
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault()
      const next = e.key === 'ArrowDown' ? row.nextElementSibling : row.previousElementSibling
      if (next instanceof HTMLTableRowElement) select(next)
      return
    }
    if (e.key !== 'Enter' && e.key !== 'ContextMenu' && !(e.shiftKey && e.key === 'F10')) return
  }
  select(row)
  if (e.type === 'click') return
  e.preventDefault()
  const link = row.querySelector<HTMLElement>('[data-detail],a')
  if (link && (e.type === 'dblclick' || (e instanceof KeyboardEvent && e.key === 'Enter')))
    return link.click()
  actions.value = Array.from(row.querySelectorAll<HTMLElement>('button,a'))
  cells.value = Array.from(row.cells)
    .filter((td) => !td.querySelector('button,a'))
    .map((td) => [td.dataset.label ?? '', td.textContent ?? ''])
  dialog.value?.showModal()
  void nextTick(() => dialog.value?.querySelector('button')?.focus())
}
function invoke(action: HTMLElement) {
  dialog.value?.close()
  action.click()
}
</script>
<template>
  <div
    class="table-scroll"
    ref="box"
    @keydown="event"
    @click="event"
    @dblclick="event"
    @contextmenu="event"
  >
    <slot />
  </div>
  <dialog ref="dialog" aria-label="行详情">
    <h2>行详情</h2>
    <dl v-for="([title, value], i) in cells" :key="i">
      <dt>{{ title }}</dt>
      <dd>{{ value }}</dd>
    </dl>
    <div class="buttons">
      <button @click="dialog?.close()">关闭</button>
      <button
        v-for="(a, i) in actions"
        :key="i"
        :disabled="a.matches(':disabled')"
        :class="{ danger: a.classList.contains('danger') }"
        @click="invoke(a)"
      >
        {{ a.textContent }}
      </button>
    </div>
  </dialog>
</template>
