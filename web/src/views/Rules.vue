<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { api, type RuleInput, type RuleRow } from '../api'

const items = ref<RuleRow[]>([])
const loading = ref(true)
const busy = ref(false)
const err = ref('')
const form = ref<RuleInput>({ kind: 'keyword', pattern: '', action: 'include', priority: 0 })

const kindLabel: Record<string, string> = {
  keyword: '关键词',
  regex: '正则',
  mention: '@我',
  min_length: '最小长度',
}

const groups = computed(() => ({
  include: items.value.filter((r) => r.action === 'include'),
  exclude: items.value.filter((r) => r.action !== 'include'),
}))

async function load() {
  loading.value = true
  err.value = ''
  try {
    const res = await api.rules()
    items.value = res.items
  } catch (e: any) {
    err.value = e?.message || '加载失败'
  } finally {
    loading.value = false
  }
}

async function add() {
  if (!form.value.pattern.trim()) {
    err.value = form.value.kind === 'mention' ? '这次不需要填内容，pattern 随便填 self' : '内容不能为空'
    return
  }
  busy.value = true
  err.value = ''
  try {
    await api.addRule({
      kind: form.value.kind,
      pattern: form.value.pattern.trim(),
      action: form.value.action,
      priority: Number(form.value.priority) || 0,
    })
    form.value.pattern = ''
    await load()
  } catch (e: any) {
    err.value = e?.message || '新建失败'
  } finally {
    busy.value = false
  }
}

async function toggle(r: RuleRow) {
  busy.value = true
  err.value = ''
  try {
    const next = r.enabled ? false : true
    await api.setRule(r.id, next)
    r.enabled = next ? 1 : 0
  } catch (e: any) {
    err.value = e?.message || '切换失败'
  } finally {
    busy.value = false
  }
}

async function remove(r: RuleRow) {
  if (!window.confirm(`删除规则「${r.pattern}」？`)) return
  busy.value = true
  err.value = ''
  try {
    await api.removeRule(r.id)
    items.value = items.value.filter((x) => x.id !== r.id)
  } catch (e: any) {
    err.value = e?.message || '删除失败'
  } finally {
    busy.value = false
  }
}

onMounted(load)
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-4 stagger">
    <header class="flex items-end justify-between gap-3">
      <div>
        <h1 class="text-xl font-semibold tracking-tight">规则</h1>
        <p class="text-[12px] muted">决定哪些消息值得送去 LLM 判定</p>
      </div>
      <button class="btn" :disabled="loading" @click="load">刷新</button>
    </header>

    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">{{ err }}</p>

    <article class="glass space-y-2 px-4 py-3">
      <h2 class="text-[13px] font-medium">执行顺序</h2>
      <ol class="list-inside list-decimal space-y-0.5 text-[12px] muted">
        <li>命中任一「排除」规则 → 直接丢弃</li>
        <li>命中任一「放行」规则 → 送 LLM 判定</li>
        <li>再依次看配置关键词 → @我 → 含图片 → 最短长度</li>
        <li>都没命中 → 丢弃</li>
      </ol>
    </article>

    <article class="glass space-y-3 px-4 py-4">
      <h2 class="text-[13px] font-medium">新建规则</h2>
      <div class="grid gap-3 md:grid-cols-4">
        <label class="block">
          <span class="text-[11px] muted">类型</span>
          <select v-model="form.kind" class="field mt-1">
            <option v-for="(l, k) in kindLabel" :key="k" :value="k">{{ l }}</option>
          </select>
        </label>
        <label class="block md:col-span-2">
          <span class="text-[11px] muted">内容</span>
          <input
            v-model="form.pattern"
            class="field mt-1"
            :placeholder="form.kind === 'min_length' ? '8' : form.kind === 'regex' ? '作业|报名' : '通知'"
          />
        </label>
        <label class="block">
          <span class="text-[11px] muted">优先级</span>
          <input v-model.number="form.priority" type="number" class="field mt-1" />
        </label>
      </div>
      <div class="flex flex-wrap items-center gap-3">
        <label class="flex items-center gap-2 text-[12px]">
          <input v-model="form.action" type="radio" value="include" />
          放行
        </label>
        <label class="flex items-center gap-2 text-[12px]">
          <input v-model="form.action" type="radio" value="exclude" />
          排除
        </label>
        <button class="btn btn-primary ml-auto" :disabled="busy" @click="add">添加</button>
      </div>
    </article>

    <section v-for="g in ['include', 'exclude']" :key="g" class="space-y-2">
      <h2
        class="px-1 text-[12px] font-medium"
        :style="{ color: g === 'include' ? 'var(--ok)' : 'var(--danger)' }"
      >
        {{ g === 'include' ? '放行' : '排除' }} · {{ groups[g as 'include' | 'exclude'].length }}
      </h2>
      <p
        v-if="!groups[g as 'include' | 'exclude'].length"
        class="glass px-4 py-4 text-[13px] muted"
      >
        {{ g === 'include' ? '没有放行规则，只靠关键词与 @我' : '没有排除规则' }}
      </p>
      <article
        v-for="r in groups[g as 'include' | 'exclude']"
        :key="r.id"
        class="glass flex flex-wrap items-center gap-2 px-4 py-3"
        :style="{ opacity: r.enabled ? 1 : 0.5 }"
      >
        <span class="badge">{{ kindLabel[r.kind] || r.kind }}</span>
        <code class="text-[13px]">{{ r.pattern }}</code>
        <span class="badge">#{{ r.priority }}</span>
        <button class="btn ml-auto text-[11px]" :disabled="busy" @click="toggle(r)">
          {{ r.enabled ? '停用' : '启用' }}
        </button>
        <button class="btn text-[11px]" :disabled="busy" @click="remove(r)">删除</button>
      </article>
    </section>
  </div>
</template>
