<script setup lang="ts">
import { computed, inject } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { tabKey, useWorkspace } from './workspace'
import { useSession } from './session'
import Backups from './Backups.vue'
import BackupOverview from './BackupOverview.vue'
import LiveView from './LiveView.vue'
import ActionPage from './ActionPage.vue'
import Connections from './Connections.vue'
import StateLabel from './StateLabel.vue'
import Rows from './Rows.vue'
const session = useSession(),
  workspace = useWorkspace(),
  route = useRoute()
const tab = inject(tabKey, undefined)
const position = useRouter().resolve(tab?.path ?? route.fullPath)
const plugin = String(position.params.plugin ?? '')
const view = computed(() =>
  workspace.plugin(plugin)?.views?.find((v) => v.id === position.params.view),
)
const id = String(position.params.action ?? '')
const action = computed(() =>
  workspace.plugin(plugin)?.actions.find((a) => a.id === (view.value?.action ?? id)),
)
const failed = computed(() =>
  workspace.tasks.filter((t) => ['failed', 'interrupted'].includes(t.state)).slice(0, 8),
)
</script>
<template>
  <Backups
    v-if="position.path.startsWith('/backups')"
    :connection="Number(position.params.id) || undefined"
  />
  <LiveView
    v-else-if="view && action"
    :plugin="plugin"
    :view="view"
    :action="action"
    :connection="Number(position.params.id)"
  />
  <ActionPage
    v-else-if="action"
    :plugin="plugin"
    :action="action"
    :connection="tab?.connection ?? (Number(position.query.connection) || undefined)"
    :preset="Number(position.query.preset) || undefined"
  />
  <p class="loading" v-else-if="!session.catalog">正在加载插件…</p>
  <p v-else-if="id || position.params.view">未找到该动作，请检查插件是否已安装。</p>
  <template v-else>
    <p class="error" v-for="e in session.catalog.errors" :key="e.path">
      {{ e.path }} · {{ e.message }}
    </p>
    <BackupOverview />
    <h2>最近失败的任务</h2>
    <Rows v-if="failed.length" name="failed"
      ><table>
        <thead>
          <tr>
            <th>状态</th>
            <th>时间</th>
            <th>对象</th>
            <th>任务</th>
            <th>处理</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="t in failed" :key="t.id" :data-row="t.id">
            <td data-label="状态"><StateLabel :state="t.state" /></td>
            <td data-label="时间">{{ new Date(t.created_at).toLocaleString() }}</td>
            <td data-label="对象">
              {{ t.connection_name ?? workspace.plugin(t.plugin)?.name ?? t.plugin }}
            </td>
            <td data-label="任务">#{{ t.id }} · {{ workspace.title(t.plugin, t.action) }}</td>
            <td><RouterLink :to="'/tasks/' + t.id" class="button">查看详情</RouterLink></td>
          </tr>
        </tbody>
      </table></Rows
    >
    <p class="muted" v-else>
      最近的任务中没有失败记录。<RouterLink to="/tasks">查看任务记录</RouterLink>
    </p>
    <Connections overview />
  </template>
</template>
