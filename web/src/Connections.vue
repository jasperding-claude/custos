<script setup lang="ts">
import { useWorkspace } from './workspace'
import { marker, environments, address } from './connections'
import LastTest from './LastTest.vue'
import Rows from './Rows.vue'
const workspace = useWorkspace()
</script>
<template>
  <h2>连接</h2>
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
