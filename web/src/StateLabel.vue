<script setup lang="ts">
import { labels } from './session'
defineProps<{ state: string }>()
const icons: Record<string, string> = {
  succeeded: '✓',
  failed: '✕',
  interrupted: '⚠',
  cancelled: '⊘',
}
</script>
<template>
  <span :data-state="state">{{ icons[state] }} {{ labels[state] ?? state }}</span>
</template>
