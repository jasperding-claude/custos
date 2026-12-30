import { createApp } from 'vue'
import { createPinia } from 'pinia'
import { createRouter, createWebHashHistory } from 'vue-router'
import { http } from './http'
import { transport } from './session'
import App from './App.vue'
import Home from './Home.vue'
import Detail from './Detail.vue'
import Tasks from './Tasks.vue'
import Connections from './Connections.vue'
import ConnectionForm from './ConnectionForm.vue'
import ConnectionPage from './ConnectionPage.vue'
import Audit from './Audit.vue'
import { applyTheme, lastTab, read, theme } from './workspace'
import './style.css'
import './frame.css'
applyTheme(theme(read('custos.theme')))
const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: '/', component: Home },
    { path: '/action/:plugin/:action', component: Home },
    { path: '/views/:plugin/:view/:id', component: Home },
    { path: '/backups/:id(\\d+)?', component: Home },
    { path: '/tasks', component: Tasks },
    { path: '/connections', component: Connections },
    { path: '/connections/new', component: ConnectionForm },
    {
      path: '/connections/:id(\\d+)',
      component: ConnectionPage,
      props: (r) => ({ id: Number(r.params.id) }),
    },
    {
      path: '/connections/:id(\\d+)/edit',
      component: ConnectionForm,
      props: (r) => ({ id: Number(r.params.id) }),
    },
    { path: '/audit', component: Audit },
    {
      path: '/tasks/:id(\\d+)',
      component: Detail,
      props: (r) => ({ id: Number(r.params.id) }),
    },
  ],
})
async function start() {
  // 桌面端的代码单独打包，浏览器不加载。
  const desktop =
    '__TAURI_INTERNALS__' in window
      ? await Promise.all([import('./desktop'), import('./Desktop.vue')])
      : undefined
  await router.replace(window.location.hash ? router.options.history.location : lastTab())
  createApp(desktop ? desktop[1].default : App)
    .provide(transport, desktop ? desktop[0].transport : http)
    .use(createPinia())
    .use(router)
    .mount('#app')
}
void start()
