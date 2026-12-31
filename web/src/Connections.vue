<script setup lang="ts">
import { computed } from 'vue'
import { useHistory, number } from './metrics'
import Curve from './Curve.vue'
import { useWorkspace } from './workspace'
import { marker, environments, address } from './connections'
import LastTest from './LastTest.vue'
import Rows from './Rows.vue'
const props = defineProps<{ overview?: boolean }>()
const workspace = useWorkspace()
const targets = computed(() =>
  props.overview
    ? (workspace.connections?.filter((c) => workspace.plugin(c.plugin)?.metrics) ?? [])
    : [],
)
const { data, errors } = useHistory(targets, () => 1)
const columns = computed(() => {
  const series = Object.values(data.value).flatMap((h) => h.series.slice(0, 2))
  return [...new Set(series.map((s) => s.title))]
})
</script>
<template>
  <h2>{{ targets.length ? '实例 · 过去 1 小时' : '连接' }}</h2>
  <p class="loading" v-if="!workspace.connections">正在加载连接…</p>
  <p v-else-if="!workspace.connections.length" class="muted">
    还没有连接。<RouterLink to="/connections/new">新连接</RouterLink> 保存后即可执行需要连接的动作。
  </p>
  <Rows name="connections" v-else
    ><table>
      <thead>
        <tr>
          <th>名称</th>
          <th>环境</th>
          <th>地址</th>
          <th>类型</th>
          <th v-for="title in columns" :key="title">{{ title }}</th>
          <th v-if="targets.length && !columns.length">指标</th>
          <th>上次测试</th>
          <th>操作</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="c in workspace.connections" :key="c.id" :data-row="c.id">
          <td data-label="名称">
            <RouterLink :to="'/connections/' + c.id"
              ><span :class="marker(c).tone" :aria-label="marker(c).label">{{
                marker(c).icon
              }}</span>
              <strong class="connection-name">{{ c.name }}</strong></RouterLink
            >
          </td>
          <td data-label="环境" :class="{ error: c.environment === 'production' }">
            {{ environments[c.environment] }}
          </td>
          <td data-label="地址">{{ address(c) }}</td>
          <td data-label="类型">
            {{ workspace.plugin(c.plugin)?.name ?? c.plugin + '（未安装）' }}
          </td>
          <template v-if="targets.length">
            <td
              v-if="
                !columns.length ||
                !data[c.id]?.series.length ||
                data[c.id]?.waiting_unlock ||
                data[c.id]?.failed ||
                errors[c.id] ||
                !c.metrics_enabled ||
                c.rotation_task
              "
              :colspan="columns.length || 1"
              data-label="指标"
            >
              <span v-if="!workspace.plugin(c.plugin)?.metrics">—</span>
              <span v-else-if="!c.metrics_enabled">采集已关闭</span>
              <span v-else-if="c.rotation_task">采集已暂停</span>
              <span v-else-if="data[c.id]?.auth_failed" class="warn"
                >认证失败，测试连接成功或重新保存后恢复采集</span
              >
              <span v-else-if="data[c.id]?.waiting_unlock"
                >等待解锁凭据：执行一次连接测试后开始采集</span
              >
              <span v-else-if="errors[c.id]" class="warn">指标不可用</span>
              <span v-else-if="data[c.id]?.failed" class="warn">采集不可用，请检查连接</span>
              <span v-else>等待首次采集</span>
            </td>
            <td v-else v-for="title in columns" :key="title" :data-label="title">
              <span
                class="trend"
                v-for="s in data[c.id].series.slice(0, 2).filter((m) => m.title === title)"
                :key="s.id"
                :class="{ warn: s.max && Number(s.points.at(-1)?.[1]) > s.max * 0.8 }"
              >
                <Curve :series="s" :now="data[c.id].now" :hours="1" mini />
                {{ number(s.points.at(-1)?.[1]) }}{{ s.max ? '/' + s.max : '' }}
              </span>
            </td>
          </template>
          <td data-label="上次测试">
            <strong v-if="c.rotation_task" class="warn">◆ {{ marker(c).label }}</strong
            ><LastTest v-else compact :test="c.last_test" />
          </td>
          <td>
            <RouterLink v-if="c.rotation_task" class="button" :to="'/connections/' + c.id"
              >处理</RouterLink
            >
            <RouterLink v-else class="button" :to="'/connections/' + c.id + '/edit'"
              >编辑</RouterLink
            >
          </td>
        </tr>
      </tbody>
    </table></Rows
  >
</template>
<style scoped>
.trend {
  display: inline-flex;
  align-items: center;
  gap: 9px;
}
</style>
