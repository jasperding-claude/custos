import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)))
const load = createRequire(path.join(root, 'web/package.json'))
const DIRECTIVE =
  /^(shellcheck (disable|source|shell)=|oxlint-disable|@vitest-environment |@ts-expect-error |\/ <reference )/

function matchAll(text, pattern, pick) {
  const found = []
  for (const m of text.matchAll(pattern)) {
    const comment = pick(m)
    if (comment) found.push({ start: m.index, end: m.index + m[0].length, ...comment })
  }
  return found
}

export function rust(text) {
  const found = []
  const skip =
    /\b(?:b|c)?r(#*)"[\s\S]*?"\1|\b[bc]?"(?:\\[\s\S]|[^"\\])*"|"(?:\\[\s\S]|[^"\\])*"|b?'(?:\\(?:u\{[^}]*\}|x..|.)|[^\\'])'|\/\/[^\n]*|\/\*/g
  let m
  while ((m = skip.exec(text))) {
    if (m[0].startsWith('//')) {
      found.push({ start: m.index, end: skip.lastIndex, body: m[0].replace(/^\/\/[/!]?/, '') })
    } else if (m[0] === '/*') {
      const edge = /\/\*|\*\//g
      edge.lastIndex = skip.lastIndex
      let depth = 1
      let e
      while (depth && (e = edge.exec(text))) depth += e[0] === '/*' ? 1 : -1
      skip.lastIndex = depth ? text.length : edge.lastIndex
      const body = text.slice(m.index + 2, skip.lastIndex - 2)
      found.push({ start: m.index, end: skip.lastIndex, body })
    }
  }
  return found
}

export function script(text, name = 'file.ts') {
  const ts = load('typescript')
  const file = ts.createSourceFile(name, text, ts.ScriptTarget.Latest, true)
  const found = new Map()
  const add = (ranges) => {
    for (const { pos, end } of ranges ?? [])
      found.set(pos, {
        start: pos,
        end,
        body: text.slice(pos, end).replace(/^\/\/|^\/\*+|\*\/$/g, ''),
      })
  }
  const visit = (node) => {
    const children = node.getChildren(file)
    if (!children.length) {
      add(ts.getLeadingCommentRanges(text, node.pos))
      add(ts.getTrailingCommentRanges(text, node.end))
    }
    children.forEach(visit)
  }
  visit(file)
  return [...found.values()].sort((a, b) => a.start - b.start)
}

export const css = (text) =>
  matchAll(
    text,
    /"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\/\*([\s\S]*?)\*\//g,
    (m) => m[1] !== undefined && { body: m[1] },
  )

export const markup = (text) => matchAll(text, /<!--([\s\S]*?)-->/g, (m) => ({ body: m[1] }))

export const sql = (text) =>
  matchAll(
    text,
    /'(?:''|[^'])*'|"(?:""|[^"])*"|--([^\n]*)|\/\*([\s\S]*?)\*\//g,
    (m) => (m[1] ?? m[2]) !== undefined && { body: m[1] ?? m[2] },
  )

export const hash = (text) =>
  matchAll(
    text,
    /"""[\s\S]*?"""|"(?:\\[\s\S]|[^"\\])*"|'[^']*'|(?<=^|[\s;])#([^\n]*)/g,
    (m) => m[1] !== undefined && !(m.index === 0 && m[1].startsWith('!')) && { body: m[1] },
  )

export function vue(text) {
  const { descriptor } = load('vue/compiler-sfc').parse(text)
  const shift = (list, offset) =>
    list.map((c) => ({ ...c, start: c.start + offset, end: c.end + offset }))
  const block = (b, parse) => (b ? shift(parse(b.content), b.loc.start.offset) : [])
  return [
    ...block(descriptor.script, script),
    ...block(descriptor.scriptSetup, script),
    ...block(descriptor.template, markup),
    ...descriptor.styles.flatMap((s) => block(s, css)),
  ]
}

const PARSERS = {
  '.rs': rust,
  '.ts': script,
  '.mjs': script,
  '.vue': vue,
  '.css': css,
  '.html': markup,
  '.plist': markup,
  '.svg': markup,
  '.md': markup,
  '.sql': sql,
  '.sh': hash,
  '.toml': hash,
  '.yml': hash,
  '.yaml': hash,
  '.gitignore': hash,
  '.gitattributes': hash,
  '.prettierignore': hash,
}

const kind = (name) => path.extname(name) || path.basename(name)

export function check(name, text) {
  const parse = PARSERS[kind(name)]
  if (!parse) return []
  return parse(text)
    .filter((c) => !DIRECTIVE.test(c.body.trim()))
    .map((c) => text.slice(0, c.start).split('\n').length)
}

function main() {
  const files = execFileSync('git', ['ls-files', '-z', '-co', '--exclude-standard'], {
    cwd: root,
    encoding: 'utf8',
    maxBuffer: 1 << 26,
  })
  let count = 0
  for (const name of files.split('\0').filter((f) => kind(f) in PARSERS)) {
    let text
    try {
      text = readFileSync(path.join(root, name), 'utf8')
    } catch (error) {
      if (error.code === 'ENOENT') continue
      throw error
    }
    for (const line of check(name, text)) {
      console.error(`${name}:${line}: 不允许写注释`)
      count++
    }
  }
  if (count) {
    console.error(`共 ${count} 处注释。用命名、测试或 docs/ 说明，见 AGENTS.md。`)
    process.exitCode = 1
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) main()
