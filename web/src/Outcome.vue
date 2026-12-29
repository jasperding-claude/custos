<script setup lang="ts">
import type { Task } from './api'
import Result from './Result.vue'
import StateLabel from './StateLabel.vue'
/** 在当前页面内展示一次测试或预览的结果。 */
defineProps<{ task: Task; view?: string }>()
</script>
<template>
  <div class="outcome" role="status">
    <p class="spread">
      <strong><StateLabel :state="task.state" /></strong>
      <RouterLink :to="'/tasks/' + task.id">查看任务 #{{ task.id }}</RouterLink>
    </p>
    <Result
      v-if="task.state === 'succeeded'"
      :view="view"
      :data="task.result"
      :source="task"
    />
    <p v-else-if="task.error_message" class="error">{{ task.error_message }}</p>
  </div>
</template>
