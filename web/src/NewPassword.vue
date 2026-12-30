<script setup lang="ts">
import { computed, ref, onBeforeUnmount } from 'vue'

// 只在确认弹窗内持有，不进入动作参数、工作区或已存配置。
const first = ref(''),
  second = ref(''),
  visible = ref(false)
const classes = [
  'ABCDEFGHJKLMNPQRSTUVWXYZ',
  'abcdefghijkmnopqrstuvwxyz',
  '23456789',
  '!#$%&*+-=?@_',
]
const strength = computed(() => {
  const n = first.value.length
  const types = [/[a-z]/, /[A-Z]/, /[0-9]/, /[^a-zA-Z0-9]/].filter((r) =>
    r.test(first.value),
  ).length
  return n < 10 || types < 2 ? '弱' : n >= 16 && types >= 3 ? '强' : '中'
})
function generate() {
  const alphabet = classes.join('')
  // 拒绝采样，避免取模偏差，并确保各类字符至少出现一次。
  let value = ''
  do {
    value = ''
    while (value.length < 24) {
      for (const byte of crypto.getRandomValues(new Uint8Array(32))) {
        if (byte < 256 - (256 % alphabet.length)) value += alphabet[byte % alphabet.length]
        if (value.length === 24) break
      }
    }
  } while (!classes.every((chars) => [...value].some((c) => chars.includes(c))))
  first.value = second.value = value
  visible.value = true
}
function clear() {
  first.value = second.value = ''
  visible.value = false
}
const valid = computed(() => !!first.value && first.value === second.value)
function take() {
  const value = first.value
  clear()
  return value
}
window.addEventListener('pagehide', clear)
onBeforeUnmount(() => {
  window.removeEventListener('pagehide', clear)
  clear()
})
defineExpose({ valid, take })
</script>
<template>
  <div class="spread">
    <strong>新密码</strong>
    <small v-if="first">强度 · {{ strength }}</small>
    <button class="push" type="button" @click="generate">随机生成 24 位</button>
  </div>
  <input
    aria-label="新密码"
    type="password"
    autocomplete="new-password"
    v-model="first"
    @input="visible = false"
  />
  <label for="repeat-password">再次输入新密码</label>
  <input
    id="repeat-password"
    aria-label="再次输入新密码"
    type="password"
    autocomplete="new-password"
    v-model="second"
    @input="visible = false"
  />
  <small class="error" v-if="second && !valid">两次输入不一致</small>
  <template v-if="visible">
    <small class="warn">仅显示这一次，请现在复制并妥善保管。</small>
    <div class="spread">
      <code class="generated">{{ first }}</code
      ><button type="button" @click="visible = false">隐藏</button>
    </div>
  </template>
</template>
<style scoped>
.generated {
  user-select: all;
  overflow-wrap: anywhere;
}
</style>
