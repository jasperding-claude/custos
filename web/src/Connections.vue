<script setup lang="ts">
import { shallowRef, ref, watch } from 'vue'
import type { Saved } from './api'
import { brief } from './connections'
import { useSession } from './session'
import LastTest from './LastTest.vue'
const session = useSession(),
  items = shallowRef<Saved[]>(),
  error = ref('')
async function load() {
  try {
    items.value = (await session.api.connections()).items
    error.value = ''
  } catch (e) {
    error.value = String(e)
  }
}
watch(() => [session.epoch, session.reset], load, { immediate: true })
const plugin = (id: string) => session.catalog?.plugins.find((p) => p.id === id)
</script>
<template>
  <div class="spread">
    <h1>连接</h1>
    <RouterLink class="button primary" to="/connections/new">新增连接</RouterLink>
  </div>
  <p class="error">{{ error }}</p>
  <p v-if="items && !items.length">还没有连接。新增后即可执行需要连接的动作。</p>
  <div class="grid">
    <RouterLink
      v-for="c in items"
      :key="c.id"
      class="panel card"
      :to="'/connections/' + c.id"
    >
      <strong>{{ c.name }}</strong>
      <small>{{ plugin(c.plugin)?.name ?? c.plugin + '（未安装）' }}</small>
      <small>{{ brief(c, plugin(c.plugin)) }}</small>
      <LastTest :test="c.last_test" />
    </RouterLink>
  </div>
</template>
