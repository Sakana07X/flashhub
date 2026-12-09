import { createApp } from 'vue'
import App from './App.vue'
import router from './router'
import { setToken, UNAUTHORIZED_EVENT } from './api'
import { detectCustomTitlebar, isTauriEnv } from './desktop'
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

function mountApp() {
  createApp(App).use(router).mount('#app')

  window.addEventListener(UNAUTHORIZED_EVENT, () => {
    if (router.currentRoute.value.path !== '/login') {
      void router.replace('/login')
    }
  })

  /* 首屏遮罩：样式表与模块脚本都在路上时先盖一层纯背景色，
     等应用挂载完成再淡出——避免闪出未排版好的裸 DOM */
  const boot = document.getElementById('boot')
  if (boot) {
    requestAnimationFrame(() => {
      boot.style.opacity = '0'
      window.setTimeout(() => boot.remove(), 280)
    })
  }
}

if (isTauriEnv()) {
  void Promise.race([
    detectCustomTitlebar(),
    new Promise<void>((resolve) => window.setTimeout(resolve, 150)),
  ]).finally(mountApp)
} else {
  mountApp()
}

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
