import { createRouter, createWebHistory, type RouteRecordRaw } from 'vue-router'
import { isTauriEnv } from './desktop'
import {
  hasOfflineQuery,
  hasOfflineSession,
  isLocalOfflineOrigin,
  markOffline,
  offlineState,
} from './offline'

const routes: RouteRecordRaw[] = [
  {
    path: '/',
    redirect: (to) =>
      to.query.setup === '1' ? { path: '/setup', query: to.query } : '/app/feed',
  },
  {
    path: '/index.html',
    redirect: (to) =>
      to.query.setup === '1' ? { path: '/setup', query: to.query } : '/app/feed',
  },
  { path: '/login', component: () => import('./views/Login.vue'), meta: { bare: true } },
  { path: '/setup', component: () => import('./views/Setup.vue'), meta: { bare: true } },

  // 阅读端（默认工作区）
  { path: '/app', redirect: '/app/feed' },
  { path: '/app/feed', component: () => import('./views/Feed.vue'), meta: { area: 'app' } },
  { path: '/app/messages', component: () => import('./views/Inbox.vue'), meta: { area: 'app' } },
  { path: '/app/pushes', component: () => import('./views/Pushes.vue'), meta: { area: 'app' } },
  { path: '/app/collectors', component: () => import('./views/Collectors.vue'), meta: { area: 'app' } },
  { path: '/app/me', component: () => import('./views/Me.vue'), meta: { area: 'app' } },

  // 管理端
  { path: '/admin', redirect: '/admin/overview' },
  { path: '/admin/overview', component: () => import('./views/Dashboard.vue'), meta: { area: 'admin' } },
  { path: '/admin/sources', component: () => import('./views/Sources.vue'), meta: { area: 'admin' } },
  { path: '/admin/rules', component: () => import('./views/Rules.vue'), meta: { area: 'admin' } },
  { path: '/admin/personas', component: () => import('./views/Personas.vue'), meta: { area: 'admin' } },
  { path: '/admin/bot', component: () => import('./views/Bot.vue'), meta: { area: 'admin' } },
  { path: '/admin/pushes', component: () => import('./views/Pushes.vue'), meta: { area: 'admin' } },
  { path: '/admin/settings', component: () => import('./views/Settings.vue'), meta: { area: 'admin' } },

  // 旧路径重定向兼容
  { path: '/dashboard', redirect: '/admin/overview' },
  { path: '/inbox', redirect: '/app/messages' },
  { path: '/sources', redirect: '/admin/sources' },
  { path: '/personas', redirect: '/admin/personas' },
  { path: '/bot', redirect: '/admin/bot' },
  { path: '/rules', redirect: '/admin/rules' },
  { path: '/pushes', redirect: '/app/pushes' },
  { path: '/settings', redirect: '/admin/settings' },
]

const OFFLINE_ALLOWED = new Set(['/app/feed', '/app/messages', '/app/pushes', '/app/me'])

const router = createRouter({ history: createWebHistory(), routes })

router.beforeEach((to) => {
  // 桌面引导 / 切换服务器页：无 token 且在离线源下也必须放行
  if (to.query.setup === '1' && to.path !== '/setup') {
    return { path: '/setup', query: to.query }
  }
  if (to.path === '/setup') {
    return true
  }

  const token = localStorage.getItem('flashhub.token')
  const localOffline = isLocalOfflineOrigin()
  const wantsOffline =
    offlineState.active ||
    to.query.offline === '1' ||
    hasOfflineQuery() ||
    (localOffline && hasOfflineSession())
  const canUseOffline = localOffline || Boolean(token)

  if (wantsOffline && canUseOffline) {
    if (!offlineState.active) markOffline()
    if (to.path === '/' || to.path === '/index.html' || to.path === '/login') {
      return '/app/feed'
    }
    const allowedInOffline =
      OFFLINE_ALLOWED.has(to.path) || (isTauriEnv() && to.path === '/app/collectors')
    if (!allowedInOffline) {
      return '/app/feed'
    }
    return true
  }

  if (!token && to.path !== '/login') return '/login'
  if (token && to.path === '/login') return '/app/feed'
  return true
})

export default router
