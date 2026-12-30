<script setup lang="ts">
import BackupPicker from './BackupPicker.vue'
import { type Schema, pretty } from './api'
import { initial, pointer, type Fields } from './schema'
import { computed, ref, watchEffect } from 'vue'
import { isTopology } from './schema'
import type { Graph } from './topology'
import TopologyView from './TopologyView.vue'
const p = defineProps<{
  plugin?: string
  schema: Schema
  path: string
  errors: Record<string, string>
  required: boolean
  name: string
}>()
const model = defineModel<unknown>()
const fields = computed(() => model.value as Fields)
const rows = computed(() => model.value as unknown[])
const choices = computed(
  () => p.schema.enum ?? (p.schema.type === 'boolean' ? [true, false] : undefined),
)
const groups = computed(() => {
  const entries = Object.entries(p.schema.properties ?? {})
  const mandatory = new Set(p.schema.required)
  return [
    entries.filter(
      ([key, s]) => mandatory.has(key) || (p.path === '/config' && s.default !== undefined),
    ),
    entries.filter(
      ([key, s]) => !mandatory.has(key) && !(p.path === '/config' && s.default !== undefined),
    ),
  ]
})
const advanced = ref<HTMLDetailsElement>()
watchEffect(() => {
  const invalid = groups.value[1].some(([key]) => {
    const prefix = pointer(p.path, key)
    return Object.keys(p.errors).some((path) => path === prefix || path.startsWith(prefix + '/'))
  })
  if (advanced.value && invalid) advanced.value.open = true
})
</script>
<template>
  <div class="field" :data-path="path">
    <strong v-if="name" :title="schema.description"
      >{{ schema.title || name }}{{ required ? ' *' : '' }}</strong
    >
    <small v-if="schema.description && !path.startsWith('/config/')">{{
      schema.description
    }}</small>
    <BackupPicker
      v-if="plugin && schema.format === 'custos-backup'"
      :key="plugin"
      :label="schema.title || name"
      :plugin="plugin"
      v-model="model"
    />
    <TopologyView
      v-else-if="isTopology(schema)"
      editable
      :graph="model as Graph"
      @update:graph="model = $event"
    />
    <template v-else-if="schema.type === 'object'">
      <div v-if="groups[0].length" class="fields">
        <Field
          :plugin="plugin"
          v-for="[key, child] in groups[0]"
          :key="key"
          v-model="fields[key]"
          :name="key"
          :schema="child"
          :path="pointer(path, key)"
          :errors="errors"
          :required="schema.required?.includes(key) ?? false"
        />
      </div>
      <details v-if="groups[1].length" ref="advanced" :open="!groups[0].length">
        <summary>高级选项</summary>
        <div class="fields">
          <Field
            :plugin="plugin"
            v-for="[key, child] in groups[1]"
            :key="key"
            v-model="fields[key]"
            :name="key"
            :schema="child"
            :path="pointer(path, key)"
            :errors="errors"
            :required="false"
          />
        </div>
      </details>
    </template>
    <template v-else-if="schema.type === 'array' && schema.items">
      <div class="row" v-for="(_, i) in rows" :key="i">
        <Field
          :plugin="plugin"
          v-model="rows[i]"
          :name="'第 ' + (i + 1) + ' 行'"
          :schema="schema.items"
          :path="pointer(path, i)"
          :errors="errors"
          required
        />
        <button type="button" @click="rows.splice(i, 1)">删除</button>
      </div>
      <button
        type="button"
        :disabled="rows.length >= (schema.maxItems ?? Infinity)"
        @click="rows.push(initial(schema.items))"
      >
        ＋ 添加一行
      </button>
    </template>
    <select
      v-else-if="choices"
      v-model="model"
      :title="schema.description"
      :aria-label="schema.title || name"
    >
      <option :value="undefined">请选择</option>
      <option v-for="item in choices" :key="pretty(item)" :value="item">
        {{ item === true ? '是' : item === false ? '否' : String(item) }}
      </option>
    </select>
    <input
      v-else
      :title="schema.description"
      :aria-label="schema.title || name"
      :inputmode="
        schema.type === 'integer' ? 'numeric' : schema.type === 'number' ? 'decimal' : undefined
      "
      :value="model == null ? '' : String(model)"
      @input="model = ($event.target as HTMLInputElement).value"
      :placeholder="
        schema.minimum != null || schema.maximum != null
          ? (schema.minimum ?? '不限') + ' 至 ' + (schema.maximum ?? '不限')
          : ''
      "
    />
    <span class="error" v-if="errors[path]">{{ errors[path] }}</span>
  </div>
</template>
