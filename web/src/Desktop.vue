<script setup lang="ts">
import { onUnmounted, computed, nextTick, ref, shallowRef } from 'vue'
import { failure, service, type Failure, type Status } from './desktop'
import { overlay, mac } from './workspace'
import App from './App.vue'
const status = shallowRef<Status>(),
  error = shallowRef<Failure>(),
  // 停止由用户主动发起，此后不自动启动。
  phase = ref<'starting' | 'running' | 'stopped' | 'failed'>('starting'),
  // 停止或重启期间保留当前页面，取消时不丢失正在填写的内容。
  busy = ref(false)
const outdated = computed(
  () => status.value?.running && status.value.version !== status.value.expected,
)
async function start() {
  phase.value = 'starting'
  error.value = undefined
  try {
    status.value = await service.start()
    phase.value = 'running'
  } catch (e) {
    error.value = failure(e)
    phase.value = 'failed'
  }
}
void start()
// 服务页尚未挂载工作区，仍需阻止窗口关闭与页面重载。
function protect(e: KeyboardEvent) {
  if (
    phase.value !== 'running' &&
    (mac ? e.metaKey : e.ctrlKey) &&
    ['r', 'w'].includes(e.key.toLowerCase())
  )
    e.preventDefault()
}
window.addEventListener('keydown', protect)
onUnmounted(() => window.removeEventListener('keydown', protect))

const prompt = ref<HTMLDialogElement>(),
  question = ref(''),
  pending = ref<'stop' | 'restart'>('stop')
async function change(kind: 'stop' | 'restart', confirmed = false) {
  if (busy.value) return
  busy.value = true
  prompt.value?.close()
  error.value = undefined
  pending.value = kind
  try {
    status.value = await service[kind](confirmed)
    phase.value = status.value.running ? 'running' : 'stopped'
  } catch (e) {
    error.value = failure(e)
    if (error.value.code === 'active_tasks') {
      question.value = error.value.message
      error.value = undefined
      await nextTick()
      prompt.value?.showModal()
    } else {
      // 以实际状态为准：停止失败时服务可能仍在运行。
      status.value = await service.status().catch(() => undefined)
      phase.value = status.value?.running ? 'running' : 'failed'
    }
  } finally {
    busy.value = false
  }
}
</script>
<template>
  <template v-if="phase === 'running'">
    <p v-if="outdated || error" class="notice" :class="{ overlay }" role="alert">
      <template v-if="error">{{ error.message }}</template>
      <template v-else>
        正在运行的服务版本为 {{ status?.version }}，与应用版本
        {{ status?.expected }} 不同，部分功能可能不可用。
        <button :disabled="busy" @click="change('restart')">重启服务</button>
      </template>
    </p>
    <App>
      <template #actions>
        <button class="stop" :disabled="busy" @click="change('stop')">
          {{ busy ? '请稍候…' : '停止服务' }}
        </button>
      </template>
    </App>
  </template>
  <main v-else class="service">
    <h1 :data-tauri-drag-region="overlay ? 'deep' : undefined">Custos</h1>
    <div class="panel" role="status" :class="{ loading: phase === 'starting' }">
      <template v-if="phase === 'starting'">
        <h2>正在启动服务…</h2>
        <p>安装或升级后首次启动，系统会进行安全检查，可能需要数秒。</p>
        <progress />
      </template>
      <template v-else-if="phase === 'stopped'">
        <h2>服务已停止</h2>
        <p>定时任务和后台任务在服务停止期间不会执行。</p>
        <button @click="start">启动服务</button>
      </template>
      <template v-else>
        <h2 class="error">服务未能启动</h2>
        <p>{{ error?.message }}</p>
        <p v-if="error?.log">
          日志位置：<code>{{ error.log }}</code>
        </p>
        <button @click="start">重试</button>
      </template>
    </div>
  </main>
  <dialog ref="prompt" aria-labelledby="stop-title" @cancel.prevent="prompt?.close()">
    <h2 id="stop-title">
      {{ pending === 'stop' ? '停止服务？' : '重启服务？' }}
    </h2>
    <p>{{ question }}</p>
    <div class="spread">
      <button autofocus @click="prompt?.close()">取消</button>
      <button class="danger" @click="change(pending, true)">
        {{ pending === 'stop' ? '仍要停止' : '仍要重启' }}
      </button>
    </div>
  </dialog>
</template>
