import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'
import { request } from 'node:http'
const token = process.env.CUSTOS_TOKEN
delete process.env.CUSTOS_TOKEN
const port = Number(process.env.CUSTOS_PORT)
export default defineConfig({
  server: {
    host: '127.0.0.1',
    strictPort: true,
    cors: false,
    headers: { 'X-Frame-Options': 'DENY' },
  },
  test: {
    coverage: {
      provider: 'v8',
      include: ['src/**'],
      exclude: ['src/main.ts', 'src/**/*.test.ts'],
      reporter: ['text', 'lcovonly'],
    },
  },
  plugins: [
    vue(),
    {
      name: 'custos-local',
      configureServer(server) {
        server.middlewares.use((req, res, next) => {
          const { host, origin, referer } = req.headers
          const site = req.headers['sec-fetch-site']
          const local = '127.0.0.1:' + req.socket.localPort
          if (
            host !== local ||
            (origin !== undefined && origin !== 'http://' + local) ||
            (site && site !== 'same-origin' && site !== 'none') ||
            (referer && !referer.startsWith('http://' + local + '/'))
          ) {
            res.writeHead(403).end()
            return
          }
          if (!req.url?.startsWith('/api/')) return next()
          if (!port || !token) {
            res.writeHead(503).end()
            return
          }
          const headers: Record<string, string> = {
            authorization: 'Bearer ' + token,
          }
          for (const key of ['content-type', 'last-event-id']) {
            const value = req.headers[key]
            if (typeof value === 'string') headers[key] = value
          }
          const upstream = request(
            {
              host: '127.0.0.1',
              port,
              path: req.url,
              method: req.method,
              headers,
            },
            (reply) => {
              res.writeHead(reply.statusCode ?? 502, reply.headers)
              res.flushHeaders()
              reply.on('error', () => res.destroy()).pipe(res)
            },
          )
          res.on('close', () => upstream.destroy())
          upstream.on('error', () => {
            if (!res.headersSent) res.writeHead(502)
            res.end()
          })
          req.pipe(upstream)
        })
      },
    },
  ],
})
