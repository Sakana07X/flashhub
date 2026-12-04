import { nextTick } from 'vue'
import type { Component } from 'vue'
import type { Router } from 'vue-router'
import { BellRing, Bot, Filter, LayoutDashboard, MessagesSquare, Rss, Settings } from 'lucide-vue-next'

export interface NavItem {
  to: string
  label: string
  /** 图标组件本身，渲染端用 <component :is> 挂上，尺寸与颜色交给 class/currentColor */
  icon: Component
}

export const nav: NavItem[] = [
  { to: '/dashboard', label: '看板', icon: LayoutDashboard },
  { to: '/inbox', label: '消息', icon: MessagesSquare },
  { to: '/sources', label: '来源', icon: Rss },
  { to: '/personas', label: '角色', icon: Bot },
  { to: '/rules', label: '规则', icon: Filter },
  { to: '/pushes', label: '推送', icon: BellRing },
  { to: '/settings', label: '设置', icon: Settings },
]

export function navIndex(path: string): number {
  return nav.findIndex((n) => n.to === path)
}

function direction(from: string, to: string): 'forward' | 'back' {
  const a = navIndex(from)
  const b = navIndex(to)
  if (a < 0 || b < 0) return 'forward'
  return b >= a ? 'forward' : 'back'
}

type VTDocument = Document & {
  startViewTransition?: (cb: () => Promise<void> | void) => { finished: Promise<void> }
}

let installed = false

/**
 * 让路由切换走 View Transitions：侧栏顺序即空间顺序，前进从右侧轻推入，后退从左侧。
 * 不支持、或用户要求减少动效时保持原样。
 */
export function installViewTransitions(router: Router) {
  if (installed) return
  const doc = document as VTDocument
  if (typeof doc.startViewTransition !== 'function') return
  if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
  // 移动端地址栏一收一放就重排，两块快照会并排露出来；这里只在桌面启用
  if (!window.matchMedia('(min-width: 768px)').matches) return
  installed = true

  const wrap = <T extends (...args: any[]) => any>(fn: T) =>
    (...args: Parameters<T>) => {
      const from = router.currentRoute.value.path
      let result: unknown
      const transition = doc.startViewTransition!(async () => {
        result = await fn(...args)
        document.documentElement.dataset.nav = direction(from, router.currentRoute.value.path)
        await nextTick()
      })
      // 不等 finished：一旦某次过渡没收敛，router 会一直挂在 await 上，
  // 屏幕上的过渡层也会留在原地吃掉滚动手势。
  transition.finished.catch(() => {})
  return result
    }

  router.push = wrap(router.push.bind(router)) as typeof router.push
  router.replace = wrap(router.replace.bind(router)) as typeof router.replace
}
