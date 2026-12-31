import assert from 'node:assert/strict'
import test from 'node:test'
import { check } from './check-comments.mjs'

const lines = check

test('注释一律拒绝，包括文档注释与说明原因的注释', () => {
  const text = '//! 说明\n/// 说明\n// 原因：旧版本不识别此选项\nlet a = 1; // SAFETY: 有效\n'
  assert.deepEqual(lines('a.rs', text), [1, 2, 3, 4])
})

test('字符串中的符号不是注释', () => {
  const rust = 'let a = "// x"; let b = r#"/* " */"#; let c = \'"\'; let d: &\'a str = "//";\n'
  assert.deepEqual(lines('a.rs', rust), [])
  assert.deepEqual(lines('a.rs', "let q = '\\''; // 说明\n"), [1])
  assert.deepEqual(lines('a.rs', '/* 外 /* 内 */ 外 */ let a = "x";\n'), [1])
  assert.deepEqual(lines('a.ts', 'const a = `// ${b /* 说明 */}`, r = /\\/\\/x/\n'), [1])
  assert.deepEqual(lines('a.sql', "SELECT '--x'; -- 说明\n"), [1])
  assert.deepEqual(lines('a.sh', '#!/bin/sh\necho "# x" \'# y\' ${#a} $#\n# 说明\n'), [3])
  assert.deepEqual(lines('a.toml', 'a = "#x" # 说明\n'), [1])
})

test('Vue 各部分的行号正确', () => {
  const text =
    '<script setup lang="ts">\nconst a = 1 // 说明\n</script>\n<template>\n  <!-- 说明 -->\n  <p>//</p>\n</template>\n<style>\n/* 说明 */\n</style>\n'
  assert.deepEqual(lines('a.vue', text), [2, 5, 9])
})

test('工具指令不受限制', () => {
  assert.deepEqual(lines('a.sh', 'a=1\n# shellcheck disable=SC2086\necho $a\n'), [])
  assert.deepEqual(lines('a.ts', '// @vitest-environment jsdom\n'), [])
})

test('没有扩展名的配置文件与 yaml 同样检查', () => {
  assert.deepEqual(lines('.gitignore', '/target/\n# 说明\n'), [2])
  assert.deepEqual(lines('web/a.yaml', 'a: 1 # 说明\n'), [1])
  assert.deepEqual(lines('.github/pull_request_template.md', '<!-- 说明 -->\n'), [1])
  assert.deepEqual(lines('docs/a.md', '<!-- 说明 -->\n'), [1])
})
