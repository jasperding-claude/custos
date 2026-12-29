<script setup lang="ts">
import type { Saved } from './api'
import StateLabel from './StateLabel.vue'
defineProps<{ test: Saved['last_test'] }>()
</script>
<template>
  <small v-if="!test">尚未测试</small>
  <small v-else-if="!test.current">修改后尚未测试</small>
  <small v-else
    >上次测试：<StateLabel :state="test.state" />，{{
      new Date(test.at).toLocaleString()
    }}</small
  >
</template>
