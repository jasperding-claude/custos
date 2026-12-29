import { createApp } from 'vue'
import { createPinia } from 'pinia'
import { createRouter, createWebHashHistory } from 'vue-router'
import { http } from './http'
import { transport } from './session'
import App from './App.vue'
import Home from './Home.vue'
import Detail from './Detail.vue'
import Tasks from './Tasks.vue'
import 'element-plus/theme-chalk/base.css'
import './style.css'
const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: '/', component: Home },
    { path: '/action/:plugin/:action', component: Home },
    { path: '/tasks', component: Tasks },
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
  createApp(desktop ? desktop[1].default : App)
    .provide(transport, desktop ? desktop[0].transport : http)
    .use(createPinia())
    .use(router)
    .mount('#app')
}
void start()
