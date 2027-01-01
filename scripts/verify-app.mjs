import { spawn } from 'node:child_process'
import { chmodSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import path from 'node:path'
import { createInterface } from 'node:readline'

export async function appInterface(tools) {
  const { step, command, running, until, sleep, log, connections, work, target } = tools
  const data = path.join(work, 'ui-app-data')
  const runtimeDir = path.join(work, 'runtime')
  let built = false
  await step('App 界面：编译测试版', async () => {
    const show = /^error/
    await command('pnpm', ['--dir', 'web', 'install', '--frozen-lockfile'], { limit: 900, show })
    await command('pnpm', ['--dir', 'web', 'build'], { limit: 300, show })
    await command('bash', ['scripts/runtime.sh', 'debug', runtimeDir], { limit: 3600, show })
    const features = 'e2e,tauri/custom-protocol'
    await command('cargo', ['build', '--locked', '-p', 'custos-desktop', '--features', features], {
      limit: 3600,
      show,
    })
    built = true
  })
  if (!built) return

  const { runtime, received, tokenFile, closeOld } = await simulateOldService({ data })

  let child
  const waiting = new Map()
  let next = 0
  const evaluate = (script) =>
    new Promise((resolve, reject) => {
      const id = ++next
      const timer = setTimeout(() => {
        waiting.delete(id)
        reject(new Error('App 页面没有响应'))
      }, 5000)
      waiting.set(id, ({ ok, value }) => {
        clearTimeout(timer)
        if (ok) resolve(value)
        else reject(new Error(value))
      })
      child.stdin.write(JSON.stringify({ id, script }) + '\n')
    })
  const text = () => evaluate('document.body.innerText')
  const see = (expected, seconds = 20) =>
    until(
      async () => (await text().catch(() => '')).includes(expected),
      seconds,
      `出现“${expected}”`,
    ).catch(async (error) => {
      log('  页面内容：\n' + (await text().catch(() => '（无法读取）')))
      throw error
    })
  const find = (selector, label) => `[...(document.querySelector('dialog[open]') ?? document)
    .querySelectorAll(${JSON.stringify(selector)})].find((e) => e.getClientRects().length &&
    !e.disabled && e.textContent.trim().includes(${JSON.stringify(label)}))`
  const click = async (label, selector = 'button') => {
    await until(
      () => evaluate(`!!(${find(selector, label)})`).catch(() => false),
      15,
      `可点击的“${label}”`,
    ).catch(async (error) => {
      log('  页面内容：\n' + (await text().catch(() => '（无法读取）')))
      throw error
    })
    await evaluate(`(${find(selector, label)}).click()`)
  }
  const fill = async (field, value) => {
    const input = `document.querySelector('[data-path="${field}"] input')`
    await until(() => evaluate(`!!${input}`).catch(() => false), 15, `输入框 ${field}`)
    await evaluate(`(() => { const e = ${input}; e.value = ${JSON.stringify(String(value))};
      e.dispatchEvent(new Event('input', { bubbles: true })); return true })()`)
  }
  const open = async (title) => {
    await evaluate(`(location.hash = '#/', true)`)
    await click(title, 'nav button')
    await until(() => evaluate(`!!document.querySelector('main form')`), 15, '打开表单')
  }

  running.push(async () => {
    if (child && child.exitCode === null) {
      const done = new Promise((resolve) => child.on('exit', resolve))
      child.stdin.end()
      await Promise.race([done, sleep(5000)])
      child.kill('SIGKILL')
    }
    closeOld()
    const { port, pid } = runtime() ?? {}
    if (!pid) return
    await fetch(`http://127.0.0.1:${port}/api/shutdown`, {
      method: 'POST',
      headers: { authorization: 'Bearer ' + readFileSync(tokenFile, 'utf8') },
    }).catch(() => {})
    await until(() => !runtime(), 25, '停止服务')
  })

  await step('App 界面：版本不一致时提示并重启服务', async () => {
    child = spawn(path.join(target, 'debug/custos-desktop'), {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: {
        ...process.env,
        CUSTOS_DATA_DIR: data,
        CUSTOS_KEY_STORE: 'file',
        CUSTOS_RUNTIME_DIR: runtimeDir,
      },
    })
    child.stdin.on('error', () => {})
    createInterface({ input: child.stderr }).on('line', (line) => log('  app: ' + line))
    createInterface({ input: child.stdout }).on('line', (line) => {
      const reply = JSON.parse(line)
      waiting.get(reply.id)?.(reply)
      waiting.delete(reply.id)
    })
    await see('正在运行的服务版本为 0.0.1', 60)
    await click('重启服务')
    await until(() => runtime()?.pid, 60, '启动新服务')
    if (!received.includes('POST /api/shutdown')) throw new Error('没有先停止旧服务')
    await until(async () => !(await text().catch(() => '不同')).includes('不同'), 20, '提示消失')
    await see('● 已连接')
  })
  const ui = { step, evaluate, until, see, runtime, sleep, open, click, fill }
  await checkAppReload({ ...ui, connections })
  await checkAppShortcuts(ui)
  await checkAppTopology(ui)
  await checkAppBackups({ ...ui, tools, tokenFile, find })
  await checkAppShutdown({ ...ui, tokenFile, child })
}

async function simulateOldService({ data }) {
  mkdirSync(data, { recursive: true, mode: 0o700 })
  const token = 'ab'.repeat(32)
  const tokenFile = path.join(data, 'token')
  writeFileSync(tokenFile, token, { mode: 0o600 })
  const runtimeFile = path.join(data, 'runtime.json')
  const runtime = () =>
    existsSync(runtimeFile) ? JSON.parse(readFileSync(runtimeFile, 'utf8')) : undefined

  const received = []
  const old = createServer((request, response) => {
    received.push(request.method + ' ' + request.url)
    const json = (value) =>
      response.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(value))
    if (request.url === '/api/health') return json({ status: 'ok' })
    if (request.headers.authorization !== 'Bearer ' + token) return response.writeHead(401).end()
    if (request.url === '/api/info') return json({ version: '0.0.1' })
    if (request.url === '/api/plugins') return json({ plugins: [], errors: [] })
    if (
      ['/api/connections', '/api/presets', '/api/schedules', '/api/backups'].includes(request.url)
    )
      return json({ items: [] })
    if (request.url.startsWith('/api/tasks')) return json({ items: [], next: null })
    if (request.url === '/api/events')
      return response.writeHead(200, { 'content-type': 'text/event-stream' }).write(': \n\n')
    if (request.url === '/api/shutdown') {
      response.writeHead(202).end()
      rmSync(runtimeFile, { force: true })
      setTimeout(closeOld, 100)
    }
  })
  function closeOld() {
    old.close()
    old.closeAllConnections()
  }
  await new Promise((resolve) => old.listen(0, '127.0.0.1', resolve))
  writeFileSync(runtimeFile, JSON.stringify({ port: old.address().port, pid: 0 }), { mode: 0o600 })
  return { runtime, received, tokenFile, closeOld }
}
async function checkAppReload({ step, evaluate, until, see, connections, runtime, sleep }) {
  await step('App 界面：首页与网络诊断插件', async () => {
    const previous = await evaluate('performance.timeOrigin')
    await evaluate(`(location.reload(), true)`)
    await until(
      () => evaluate(`performance.timeOrigin !== ${previous}`).catch(() => false),
      30,
      '重新加载首页',
    )
    await see('网络诊断', 30)
    const count = await evaluate(`document.querySelectorAll('nav button[aria-level="2"]').length`)
    if (count < 13) throw new Error(`只显示了 ${count} 个动作`)
    return count + ' 个动作'
  })
  await step('App 界面：重新加载不残留连接', async () => {
    for (let i = 0; i < 3; i++) {
      const oldTime = await evaluate('performance.timeOrigin')
      await evaluate(`(location.reload(), true)`)
      await until(
        () => evaluate(`performance.timeOrigin !== ${oldTime}`).catch(() => false),
        30,
        '重新加载页面',
      )
      await see('● 已连接')
    }
    let count
    await until(async () => (count = await connections(runtime().port)) <= 2, 20, '释放旧连接')
    if (!count) throw new Error('没有找到 App 到服务的连接')
    return `重新加载 3 次后有 ${String(count)} 条连接`
  })
  await step('App 界面：安全限制', async () => {
    await evaluate(`(location.href = 'https://example.com/', true)`)
    await sleep(1000)
    const url = await evaluate('location.href')
    if (url.includes('example.com')) throw new Error('可以跳转到外部网站')
    await evaluate(`(window.__direct = 'pending', fetch('http://127.0.0.1:${runtime().port}/api/health',
      { mode: 'no-cors' }).then(() => (window.__direct = 'allowed'),
      () => (window.__direct = 'blocked')), true)`)
    const direct = await until(
      async () => {
        const value = await evaluate('window.__direct')
        return value !== 'pending' && value
      },
      10,
      '得到结果',
    )
    if (direct !== 'blocked') throw new Error('页面可以直接访问服务')
  })
}
async function checkAppShortcuts({ evaluate, step, until, click, open, fill, see }) {
  const shortcut = (key) =>
    evaluate(`(document.activeElement || window).dispatchEvent(new KeyboardEvent('keydown',
      {key:${JSON.stringify(key)}, ${process.platform === 'darwin' ? 'metaKey' : 'ctrlKey'}:true, bubbles:true, cancelable:true}))`)
  await step('App 界面：查找、标签与标题栏', async () => {
    if (
      process.platform === 'darwin' &&
      !(await evaluate(`!!document.querySelector('header[data-tauri-drag-region]') &&
        !document.querySelector('header :is(button,input,a,select)[data-tauri-drag-region]')`))
    )
      throw new Error('标题栏拖动区域不正确')
    await shortcut('k')
    await until(
      () =>
        evaluate(
          "document.activeElement?.role === 'combobox' || document.activeElement?.getAttribute('role') === 'combobox'",
        ),
      15,
      '聚焦查找框',
    )
    if ((await shortcut('w')) || (await shortcut('r'))) throw new Error('弹窗没有拦截关闭或重载')
    await click('关闭')
    await click('审计', 'nav button')
    await until(() => evaluate(`!!document.querySelector('main .filters')`), 15, '打开审计')
    await evaluate("document.querySelector('main').dataset.beforeRefresh = 'yes'")
    await shortcut('r')
    await until(
      () =>
        evaluate(
          "!!document.querySelector('main .filters') && !document.querySelector('main').dataset.beforeRefresh",
        ),
      15,
      '刷新审计视图',
    )
    await shortcut('1')
    await until(() => evaluate("location.hash === '#/'"), 15, '切换到总览')
    await shortcut('2')
    await until(() => evaluate("location.hash === '#/audit'"), 15, '切换到审计')
    await evaluate("document.querySelector('main .filters input').focus()")
    if (await shortcut('w')) throw new Error('输入框未拦截关闭窗口')
    await until(
      () =>
        evaluate("location.hash === '#/' && document.querySelectorAll('[role=tab]').length === 1"),
      15,
      '关闭审计标签',
    )
  })
  await step('App 界面：执行端口检测', async () => {
    await open('端口检测')
    await fill('/targets/0/host', '127.0.0.1')
    await fill('/targets/0/port', 1)
    await fill('/count', 2)
    await evaluate(`document.querySelector('[data-path="/targets/0/host"] input').focus()`)
    const origin = await evaluate('performance.timeOrigin')
    if (await shortcut('r')) throw new Error('未拦截页面重载')
    await until(
      () =>
        evaluate(
          `document.activeElement.value === '127.0.0.1' && performance.timeOrigin === ${origin}`,
        ),
      15,
      '保留参数和焦点',
    )
    await click('执行动作')
    await see('执行结果', 40)
    const table = await evaluate(`document.querySelector('table')?.innerText ?? ''`)
    if (!table.includes('拒绝连接')) throw new Error('结果表格不正确：' + table)
  })
}
async function checkAppTopology({ step, runtime, open, click, fill, see, evaluate, until }) {
  await step('App 界面：探测、选取、存为网络图并验证', async () => {
    const { port } = runtime()
    await open('探测网段与端口')
    await click('添加一行')
    await fill('/networks/0', '127.0.0.1')
    await fill('/ports', port)
    await fill('/count', 1)
    await click('执行动作')
    await see('确认执行')
    await click('确认执行')
    await see('执行结果', 60)
    if (!(await evaluate(`document.querySelectorAll('.canvas [data-node]').length`)))
      throw new Error('没有显示网络图')
    await click('显示列表')
    await until(
      () => evaluate(`!!document.querySelector('.nodes input[type=checkbox]')`),
      10,
      '显示可选取的节点',
    )
    await evaluate(`(document.querySelector('.nodes input[type=checkbox]').click(), true)`)
    await click('用所选 1 个节点创建网络图')
    await see('已存配置')
    await until(
      () => evaluate(`document.querySelectorAll('.canvas [data-node]').length === 2`),
      15,
      '显示创建的网络图',
    )
    await evaluate(`(() => { const e = document.querySelector('[aria-label="配置名称"]');
      e.value = '来自探测'; e.dispatchEvent(new Event('input', { bubbles: true })); return true })()`)
    await click('保存')
    await see('已保存「来自探测」')
    await click('执行动作')
    await see('执行结果', 40)
    await see('✓ 连通 1')
  })
}
async function checkAppBackups({
  step,
  tools,
  runtime,
  tokenFile,
  evaluate,
  find,
  until,
  see,
  click,
  fill,
}) {
  await step('App 界面：新增计划、立即备份、恢复验证与恢复新库', () =>
    tools.withDatabase(async (info, password) => {
      const name = '计划验证'
      const response = await fetch('http://127.0.0.1:' + runtime().port + '/api/connections', {
        method: 'POST',
        headers: {
          authorization: 'Bearer ' + readFileSync(tokenFile, 'utf8'),
          'content-type': 'application/json',
        },
        body: JSON.stringify({
          name,
          environment: 'production',
          plugin: 'custos.mysql',
          config: { host: '127.0.0.1', port: info.port, user: 'ops' },
          secrets: { password },
        }),
      })
      if (!response.ok) throw new Error('临时连接创建失败')
      const { id } = await response.json()
      const go = () => evaluate(`(location.hash='#/backups/${id}',true)`)
      const type = async (label, value) => {
        const selector = '[aria-label="' + label + '"],label'
        const input = `document.querySelector('[aria-label="${label}"]') ?? (${find(selector, label)})?.querySelector('input')`
        await until(() => evaluate(`!!(${input})`), 20, '显示' + label)
        await evaluate(`(() => {const e=${input}; e.value=${JSON.stringify(value)};
          e.dispatchEvent(new Event('input',{bubbles:true}));return true})()`)
      }
      await evaluate('(location.reload(),true)')
      await see(name, 40)
      await go()
      await click('新增计划')
      await type('计划名称', '每日副本')
      await see('接下来')
      await click('保存计划')
      await click('立即执行')
      await see('计划 · 每日副本', 90)
      await click('更多', 'main tbody button')
      await click('恢复验证')
      await click('执行动作')
      await click('确认执行')
      await see('可以恢复', 90)
      await go()
      await see('已恢复验证', 40)
      await click('恢复…', 'main tbody button')
      await click('高级选项', 'main summary')
      await fill('/database', 'custos_copy')
      await click('预览影响')
      await type('确认名称', name)
      await click('恢复', 'form .danger')
      await see('执行结果', 90)
      tools.checkCopy(info.port)
    }),
  )
}
async function checkAppShutdown({
  step,
  open,
  fill,
  click,
  see,
  until,
  evaluate,
  sleep,
  runtime,
  tokenFile,
  child,
}) {
  await step('App 界面：停止服务的确认与取消', async () => {
    await open('网卡流量')
    await fill('/seconds', 120)
    await click('执行动作')
    await see('第 2 次')
    await click('停止服务')
    await see('还有 1 个任务未完成')
    await click('取消')
    await until(() => evaluate(`!document.querySelector('dialog[open]')`), 5, '关闭对话框')
    await see('第 4 次')
    return '取消后任务继续运行'
  })
  await step('App 界面：确认停止后不自动启动', async () => {
    await click('停止服务')
    await click('仍要停止')
    await see('服务已停止', 40)
    await sleep(3000)
    if (runtime()) throw new Error('服务被自动启动')
    await see('启动服务')
  })
  await step('App 界面：启动失败的提示与重试', async () => {
    if (process.platform === 'win32') return ['跳过', '仅适用于 macOS 和 Linux']
    chmodSync(tokenFile, 0o644)
    await click('启动服务')
    await see('服务未能启动', 40)
    await see('custosd.log')
    chmodSync(tokenFile, 0o600)
    await click('重试')
    await see('● 已连接', 60)
  })
  await step('App 界面：被中断的任务', async () => {
    await evaluate(`(location.hash = '#/tasks', true)`)
    await see('已中断')
  })
  await step('App 界面：退出', async () => {
    const service = runtime().pid
    const done = new Promise((resolve) => child.on('exit', resolve))
    child.stdin.end()
    const code = await Promise.race([done, sleep(10000).then(() => '超时')])
    if (code !== 0) throw new Error('退出结果为 ' + code)
    if (runtime()?.pid !== service) throw new Error('服务随 App 一起退出了')
  })
}
