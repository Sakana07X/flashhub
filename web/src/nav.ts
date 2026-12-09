import { nextTick } from 'vue'
import type { Component } from 'vue'
import type { Router } from 'vue-router'
import {
  BellRing,
  Bot,
  Cpu,
  Filter,
  Layers,
  LayoutDashboard,
  MessagesSquare,
  Rss,
  Settings,
  Sparkles,
  User,
} from 'lucide-vue-next'
import { isTauriEnv } from './desktop'

export type NavArea = 'app' | 'admin'

export interface NavItem {
  to: string
  label: string
  /** 图标组件本身，渲染端用 <component :is> 挂上，尺寸与颜色交给 class/currentColor */
  icon: Component
  desktopOnly?: boolean
}

const APP_NAV_ALL: NavItem[] = [
  { to: '/app/feed', label: '分类', icon: Layers },
  { to: '/app/messages', label: '消息', icon: MessagesSquare },
  { to: '/app/pushes', label: '推送', icon: BellRing },
  { to: '/app/collectors', label: '采集', icon: Cpu, desktopOnly: true },
  { to: '/app/me', label: '我的', icon: User },
]

export const adminNav: NavItem[] = [
  { to: '/admin/overview', label: '概览', icon: LayoutDashboard },
  { to: '/admin/sources', label: '来源', icon: Rss },
  { to: '/admin/rules', label: '规则', icon: Filter },
  { to: '/admin/personas', label: '角色', icon: Sparkles },
  { to: '/admin/bot', label: '机器人', icon: Bot },
  { to: '/admin/pushes', label: '推送', icon: BellRing },
  { to: '/admin/settings', label: '设置', icon: Settings },
]

export function getAppNav(): NavItem[] {
  const tauri = isTauriEnv()
  return APP_NAV_ALL.filter((item) => !item.desktopOnly || tauri)
}

export const appDockNav: NavItem[] = APP_NAV_ALL.filter((item) => !item.desktopOnly)

export function getNavForArea(area: NavArea): NavItem[] {
  return area === 'admin' ? adminNav : getAppNav()
}

export function findNavLabel(path: string): string {
  const found =
    APP_NAV_ALL.find((n) => n.to === path) ?? adminNav.find((n) => n.to === path)
  return found?.label ?? 'FlashHub'
}

function navIndex(path: string): number {
  const list = path.startsWith('/admin') ? adminNav : getAppNav()
  return list.findIndex((n) => n.to === path)
}

function direction(from: string, to: string): 'forward' | 'back' {
  const fromAdmin = from.startsWith('/admin')
  const toAdmin = to.startsWith('/admin')
  if (fromAdmin !== toAdmin) return toAdmin ? 'forward' : 'back'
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

  const wrap =
    <T extends (...args: any[]) => any>(fn: T) =>
    (...args: Parameters<T>) => {
      const from = router.currentRoute.value.path
      let result: unknown
      const transition = doc.startViewTransition!(async () => {
        result = await fn(...args)
        document.documentElement.dataset.nav = direction(from, router.currentRoute.value.path)
        await nextTick()
      })
      transition.finished.catch(() => {})
      return result
    }

  router.push = wrap(router.push.bind(router)) as typeof router.push
  router.replace = wrap(router.replace.bind(router)) as typeof router.replace
}
