import { createRouter, createWebHistory } from 'vue-router'
import {
  hasOfflineQuery,
  hasOfflineSession,
  isLocalOfflineOrigin,
  markOffline,
  offlineState,
} from './offline'

const routes = [
  { path: '/', redirect: '/dashboard' },
  { path: '/index.html', redirect: '/dashboard' },
  { path: '/login', component: () => import('./views/Login.vue'), meta: { bare: true } },
  { path: '/inbox', component: () => import('./views/Inbox.vue') },
  { path: '/sources', component: () => import('./views/Sources.vue') },
  { path: '/pushes', component: () => import('./views/Pushes.vue') },
  { path: '/dashboard', component: () => import('./views/Dashboard.vue') },
  { path: '/personas', component: () => import('./views/Personas.vue') },
  { path: '/rules', component: () => import('./views/Rules.vue') },
  { path: '/settings', component: () => import('./views/Settings.vue') },
]

const OFFLINE_ALLOWED = new Set(['/dashboard', '/inbox', '/pushes'])

const router = createRouter({ history: createWebHistory(), routes })

router.beforeEach((to) => {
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
    if (to.path === '/' || to.path === '/index.html' || to.path === '/login') return '/dashboard'
    if (!token && !OFFLINE_ALLOWED.has(to.path)) return '/dashboard'
    return true
  }

  if (!token && to.path !== '/login') return '/login'
  if (token && to.path === '/login') return '/inbox'
  return true
})

export default router
