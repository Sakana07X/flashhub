import { createApp } from 'vue'
import App from './App.vue'
import router from './router'
import { setToken } from './api'
import './style.css'

// 支持 ?token=xxx 一次性注入（桌面壳 / 扫码分享用），注入后从地址栏抹掉
const params = new URLSearchParams(location.search)
const injected = params.get('token')
if (injected) {
  setToken(injected)
  params.delete('token')
  const qs = params.toString()
  history.replaceState(null, '', location.pathname + (qs ? '?' + qs : '') + location.hash)
}

createApp(App).use(router).mount('#app')
