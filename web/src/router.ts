import { createRouter, createWebHashHistory } from 'vue-router'

const routes = [
  { path: '/', redirect: '/dashboard' },
  { path: '/login', component: () => import('./views/Login.vue'), meta: { bare: true } },
  { path: '/inbox', component: () => import('./views/Inbox.vue') },
  { path: '/sources', component: () => import('./views/Sources.vue') },
  { path: '/pushes', component: () => import('./views/Pushes.vue') },
  { path: '/dashboard', component: () => import('./views/Dashboard.vue') },
  { path: '/personas', component: () => import('./views/Personas.vue') },
  { path: '/rules', component: () => import('./views/Rules.vue') },
  { path: '/settings', component: () => import('./views/Settings.vue') },
]

const router = createRouter({ history: createWebHashHistory(), routes })

router.beforeEach((to) => {
  const token = localStorage.getItem('imhub.token')
  if (!token && to.path !== '/login') return '/login'
  if (token && to.path === '/login') return '/inbox'
  return true
})

export default router
