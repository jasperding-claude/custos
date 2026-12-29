<script setup lang="ts">
import { computed, ref } from 'vue'
import { useRoute } from 'vue-router'
import { useSession } from './session'
import ActionPage from './ActionPage.vue'
import { visible } from './connections'
const session = useSession(),
  route = useRoute()
const mobile = ref(matchMedia('(max-width: 640px)').matches),
  q = ref('')
const action = computed(() =>
  session.catalog?.plugins
    .find((p) => p.id === route.params.plugin)
    ?.actions.find((a) => a.id === route.params.action),
)
const groups = computed(() =>
  session.catalog?.plugins
    .map((p) => ({
      ...p,
      actions: visible(p).filter(
        (a) =>
          (!mobile.value || a.mobile) &&
          [p.name, p.id, a.id, a.title]
            .join(' ')
            .toLowerCase()
            .includes(q.value.trim().toLowerCase()),
      ),
    }))
    .filter((p) => p.actions.length || (!mobile.value && !q.value)),
)
</script>
<template>
  <ActionPage
    v-if="action"
    :action="action"
    :plugin="String(route.params.plugin)"
    :connection="Number(route.query.connection) || undefined"
  />
  <p v-else-if="!session.catalog">正在加载插件…</p>
  <p v-else-if="route.params.action">未找到该动作</p>
  <template v-else>
    <h1>插件与动作</h1>
    <div class="spread">
      <input
        type="search"
        placeholder="搜索插件或动作"
        aria-label="搜索"
        v-model="q"
      /><label><input type="checkbox" v-model="mobile" /> 仅移动端动作</label>
    </div>
    <p class="error" v-for="e in session.catalog.errors" :key="e.path">
      {{ e.path }} · {{ e.message }}
    </p>
    <p v-if="!groups?.length">暂无匹配动作</p>
    <section v-for="p in groups" :key="p.id">
      <h2>
        {{ p.name }} <small>{{ p.id }} · v{{ p.version }}</small>
      </h2>
      <div class="grid">
        <RouterLink
          v-for="a in p.actions"
          :key="a.id"
          class="panel card"
          :to="'/action/' + p.id + '/' + a.id"
        >
          <div class="spread">
            <strong>{{ a.title }}</strong
            ><span>{{
              a.risk === 'dangerous'
                ? '需预览并确认'
                : a.risk === 'caution'
                  ? '谨慎执行'
                  : a.connection
                    ? '需选择连接'
                    : '↗'
            }}</span>
          </div>
          <small>{{ a.id }}</small>
        </RouterLink>
      </div>
    </section>
  </template>
</template>
