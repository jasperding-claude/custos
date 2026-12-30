<script setup lang="ts">
import type { Saved } from './api'
import StateLabel from './StateLabel.vue'
defineProps<{ test: Saved['last_test']; compact?: boolean }>()
</script>
<template>
  <small v-if="!test">尚未测试</small>
  <small v-else-if="!test.current">修改后尚未测试</small>
  <small v-else
    ><template v-if="!compact">上次测试：</template><StateLabel :state="test.state" />，{{
      new Date(test.at).toLocaleString()
    }}</small
  >
</template>
