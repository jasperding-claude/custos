<script setup lang="ts">
import { computed } from 'vue'
import { useWorkspace } from './workspace'
import { useBackups, capable, usable, status } from './backups'
import Rows from './Rows.vue'
const w = useWorkspace()
const { files, plans, error, ready, report, paused } = useBackups()
const problems = computed(() => plans.value.filter((s) => s.failures || s.problem))
const bad = computed(() => files.value.filter((b) => !usable(b)))
const rows = computed(() =>
  w.connections?.filter((c) => capable(w.plugin(c.plugin))).map((c) => ({ c, ...report(c.id) })),
)
</script>
<template>
  <section
    class="backups"
    v-if="(ready && (rows?.length || bad.length || problems.length)) || error"
  >
    <div class="bar">
      <h2>备份概况</h2>
      <button class="push" @click="paused = !paused">{{ paused ? '继续刷新' : '暂停刷新' }}</button>
    </div>
    <p v-if="error" role="alert" class="error">无法刷新备份概况 · {{ error }}</p>
    <div class="bar error" v-for="s in problems" :key="s.id">
      ■ {{ s.name }} {{ s.problem ? '需要处理 · ' + s.problem.message : '' }}
      {{ s.failures ? '连续失败 ' + s.failures + ' 次' : ''
      }}<RouterLink class="button push" to="/backups">查看计划</RouterLink>
    </div>
    <div class="bar error" v-for="b in bad" :key="b.id">
      ■ {{ b.connection_name }} · 备份 #{{ b.id }} {{ status(b)
      }}<RouterLink class="button push" :to="'/backups?backup=' + b.id">查看备份</RouterLink>
    </div>
    <Rows v-if="rows?.length" name="health"
      ><table>
        <thead>
          <tr>
            <th>连接</th>
            <th>最近备份</th>
            <th>恢复情况</th>
            <th>处理</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="r in rows" :key="r.c.id" :data-row="r.c.id">
            <td data-label="连接">{{ r.c.name }}</td>
            <td data-label="最近备份">{{ r.last || '—' }}</td>
            <td
              data-label="恢复情况"
              :class="r.errors.length ? 'error' : r.warnings.length ? 'warn' : 'ok'"
            >
              {{ r.errors.length ? '■' : r.warnings.length ? '◆' : '●' }} {{ r.summary }}
            </td>
            <td><RouterLink class="button" :to="'/backups/' + r.c.id">备份与计划</RouterLink></td>
          </tr>
        </tbody>
      </table></Rows
    >
  </section>
</template>
