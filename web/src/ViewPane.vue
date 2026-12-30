<script setup lang="ts">
import { onMounted, onUnmounted, provide, ref } from 'vue'
import { tabKey, type Tab } from './workspace'
const props = defineProps<{ tab: Tab }>()
provide(tabKey, props.tab)
const box = ref<HTMLElement>(),
  content = ref<HTMLElement>()
let observer: ResizeObserver | undefined
onMounted(() => {
  const el = box.value!,
    top = props.tab.scroll
  if (!top) return
  function restore() {
    el.scrollTop = top!
    if (el.scrollTop >= top! - 1) observer?.disconnect()
  }
  if (globalThis.ResizeObserver) {
    observer = new ResizeObserver(restore)
    observer.observe(content.value!)
  }
  restore()
})
onUnmounted(() => observer?.disconnect())
function scroll() {
  if (box.value) {
    props.tab.scroll = box.value.scrollTop
  }
}
</script>
<template>
  <main
    ref="box"
    role="tabpanel"
    id="current-view"
    tabindex="0"
    @scroll="scroll"
    @wheel="observer?.disconnect()"
    @touchstart="observer?.disconnect()"
  >
    <div ref="content" class="view"><slot /></div>
  </main>
</template>
