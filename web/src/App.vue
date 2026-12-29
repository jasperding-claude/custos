<script setup lang="ts">
import { onUnmounted, ref } from 'vue'
import { useSession } from './session'
const session = useSession(),
  open = ref(false)
onUnmounted(session.start())
</script>
<template>
  <header>
    <div class="wrap bar">
      <button class="menu" aria-label="导航" @click="open = !open">☰</button>
      <RouterLink class="brand" to="/">◈ Custos</RouterLink>
      <nav :class="{ open }" @click="open = false">
        <RouterLink to="/">插件与动作</RouterLink
        ><RouterLink to="/connections">连接</RouterLink
        ><RouterLink to="/tasks">任务记录</RouterLink
        ><RouterLink to="/audit">审计</RouterLink>
      </nav>
      <span class="status" :class="{ error: session.status !== '已连接' }"
        >● {{ session.status }}</span
      >
      <slot name="actions" />
    </div>
  </header>
  <main class="wrap">
    <p v-if="session.error" class="error">
      {{ session.error }} <button @click="session.refresh">重试</button>
    </p>
    <RouterView :key="$route.fullPath" />
  </main>
</template>
