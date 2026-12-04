import { createApp } from 'vue'
import App from './App.vue'
import router from './router'
import { setToken } from './api'
import './style.css'
import { installBackdrop } from './gpu/backdrop'
import { installTheme } from './theme'

// 支持 ?token=xxx 一次性注入（桌面壳 / 扫码分享用），注入后从地址栏抹掉
const params = new URLSearchParams(location.search)
const injected = params.get('token')
if (injected) {
  setToken(injected)
  params.delete('token')
  const qs = params.toString()
  history.replaceState(null, '', location.pathname + (qs ? '?' + qs : '') + location.hash)
}

// 深浅模式：套用已存选择并在 system 模式下跟随系统
installTheme()

createApp(App).use(router).mount('#app')

// 背景由 WebGL2 接管；不可用时自动回退 CSS 极光
installBackdrop()

// PWA：仅 HTTPS 下注册，外壳可离线，每小时检查一次更新
if ('serviceWorker' in navigator && location.protocol === 'https:') {
  window.addEventListener('load', () => {
    navigator.serviceWorker
      .register('/sw.js')
      .then((reg) => {
        setInterval(() => void reg.update(), 60 * 60 * 1000)
      })
      .catch(() => {
        /* 离线能力不可用不影响主流程 */
      })
  })
}
