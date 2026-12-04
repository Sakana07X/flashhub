<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { api, type BindingRow, type PersonaInput, type PersonaRow } from '../api'

const personas = ref<PersonaRow[]>([])
const bindings = ref<BindingRow[]>([])
const loading = ref(true)
const busy = ref(false)
const err = ref('')
const editing = ref<string | null>(null)

const form = ref({ name: '', system_prompt: '', custom_error_message: '', sort_order: 0 })
const bindForm = ref({ persona_id: '', scope: 'global', target: '*', priority: 0 })

const nameOf = computed(() => {
  const m = new Map<string, string>()
  for (const p of personas.value) m.set(p.persona_id, p.name || p.persona_id)
  return (id: string) => m.get(id) || id
})

const scopeLabel: Record<string, string> = {
  global: '全局',
  platform: '平台',
  account: '账号',
  conversation: '会话',
}

async function load() {
  loading.value = true
  err.value = ''
  const [a, b] = await Promise.allSettled([api.personas(), api.bindings()])
  if (a.status === 'fulfilled') personas.value = a.value.items
  else err.value = a.reason?.message || '角色卡读取失败'
  if (b.status === 'fulfilled') bindings.value = b.value.items
  if (!bindForm.value.persona_id && personas.value.length) {
    bindForm.value.persona_id = personas.value[0].persona_id
  }
  loading.value = false
}

function openNew() {
  editing.value = '__new__'
  form.value = {
    name: '',
    system_prompt: '你是一个简洁、可靠的助手，回答尽量短。',
    custom_error_message: '',
    sort_order: personas.value.length,
  }
}

function openEdit(p: PersonaRow) {
  editing.value = p.persona_id
  form.value = {
    name: p.name,
    system_prompt: p.system_prompt,
    custom_error_message: p.custom_error_message || '',
    sort_order: p.sort_order,
  }
}

async function save() {
  const cur = personas.value.find((p) => p.persona_id === editing.value)
  const body: PersonaInput = {
    system_prompt: form.value.system_prompt.trim(),
    name: form.value.name.trim() || undefined,
    begin_dialogs: cur?.begin_dialogs ?? [],
    tools: cur?.tools ?? null,
    skills: cur?.skills ?? null,
    custom_error_message: form.value.custom_error_message.trim() || null,
    sort_order: Number(form.value.sort_order) || 0,
  }
  if (!body.system_prompt) {
    err.value = '系统提示词不能为空'
    return
  }
  busy.value = true
  err.value = ''
  try {
    if (editing.value === '__new__') await api.createPersona(body)
    else await api.updatePersona(editing.value as string, body)
    editing.value = null
    await load()
  } catch (e: any) {
    err.value = e?.message || '保存失败'
  } finally {
    busy.value = false
  }
}

async function remove(p: PersonaRow) {
  if (!window.confirm(`删除角色卡「${p.name || p.persona_id}」？`)) return
  busy.value = true
  err.value = ''
  try {
    await api.removePersona(p.persona_id)
    await load()
  } catch (e: any) {
    err.value = e?.message || '删除失败'
  } finally {
    busy.value = false
  }
}

async function addBinding() {
  if (!bindForm.value.persona_id) {
    err.value = '先选一张角色卡'
    return
  }
  const target = bindForm.value.scope === 'global' ? '*' : bindForm.value.target.trim()
  if (!target) {
    err.value = '填上作用域对应的目标'
    return
  }
  busy.value = true
  err.value = ''
  try {
    await api.addBinding({
      persona_id: bindForm.value.persona_id,
      scope: bindForm.value.scope,
      target,
      priority: Number(bindForm.value.priority) || 0,
    })
    bindForm.value.target = bindForm.value.scope === 'global' ? '*' : ''
    await load()
  } catch (e: any) {
    err.value = e?.message || '绑定失败'
  } finally {
    busy.value = false
  }
}

async function removeBinding(b: BindingRow) {
  busy.value = true
  err.value = ''
  try {
    await api.removeBinding(b.id)
    await load()
  } catch (e: any) {
    err.value = e?.message || '解绑失败'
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
        <h1 class="text-xl font-semibold tracking-tight">角色卡</h1>
        <p class="text-[12px] muted">问答时按会话 → 账号 → 平台 → 全局的顺序取第一张命中的卡</p>
      </div>
      <button class="btn btn-primary" :disabled="loading || busy" @click="openNew">新建</button>
    </header>

    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">{{ err }}</p>

    <section v-if="editing" class="glass space-y-3 px-4 py-4">
      <h2 class="text-[13px] font-medium">
        {{ editing === '__new__' ? '新建角色卡' : `编辑 · ${nameOf(editing)}` }}
      </h2>
      <div class="grid gap-3 md:grid-cols-2">
        <label class="block">
          <span class="text-[11px] muted">名字</span>
          <input v-model="form.name" class="field mt-1" placeholder="示例：实验室助手" />
        </label>
        <label class="block">
          <span class="text-[11px] muted">排序（小的在前）</span>
          <input v-model.number="form.sort_order" type="number" class="field mt-1" />
        </label>
      </div>
      <label class="block">
        <span class="text-[11px] muted">系统提示词</span>
        <textarea v-model="form.system_prompt" class="field mt-1" rows="6" />
      </label>
      <label class="block">
        <span class="text-[11px] muted">出错时的回话（可选）</span>
        <input v-model="form.custom_error_message" class="field mt-1" />
      </label>
      <div class="flex gap-2">
        <button class="btn btn-primary" :disabled="busy" @click="save">保存</button>
        <button class="btn" :disabled="busy" @click="editing = null">取消</button>
      </div>
    </section>

    <section class="space-y-2">
      <h2 class="px-1 text-[12px] font-medium">绑定 · {{ bindings.length }}</h2>
      <p v-if="!bindings.length" class="glass px-4 py-4 text-[13px] muted">
        没有绑定，全部会话使用默认角色卡
      </p>
      <article
        v-for="b in bindings"
        :key="b.id"
        class="glass flex flex-wrap items-center gap-2 px-4 py-3"
      >
        <span class="badge">{{ scopeLabel[b.scope] || b.scope }}</span>
        <span class="text-sm font-medium">{{ nameOf(b.persona_id) }}</span>
        <code class="text-[12px] muted">{{ b.target }}</code>
        <span v-if="b.priority" class="badge">优先级 {{ b.priority }}</span>
        <button
          class="btn ml-auto text-[11px]"
          :disabled="busy"
          @click="removeBinding(b)"
        >
          解绑
        </button>
      </article>
      <article class="glass space-y-3 px-4 py-4">
        <h3 class="text-[12px] font-medium">新增绑定</h3>
        <div class="grid gap-3 md:grid-cols-4">
          <label class="block md:col-span-2">
            <span class="text-[11px] muted">角色卡</span>
            <select v-model="bindForm.persona_id" class="field mt-1">
              <option v-for="p in personas" :key="p.persona_id" :value="p.persona_id">
                {{ p.name || p.persona_id }}
              </option>
            </select>
          </label>
          <label class="block">
            <span class="text-[11px] muted">作用域</span>
            <select v-model="bindForm.scope" class="field mt-1">
              <option value="global">全局</option>
              <option value="platform">平台</option>
              <option value="account">账号</option>
              <option value="conversation">会话</option>
            </select>
          </label>
          <label class="block">
            <span class="text-[11px] muted">优先级</span>
            <input v-model.number="bindForm.priority" type="number" class="field mt-1" />
          </label>
        </div>
        <label class="block">
          <span class="text-[11px] muted">
            目标（全局填 *；平台填 qq；账号填 QQ 号；会话填 qq:bot号:group:群号）
          </span>
          <input
            v-model="bindForm.target"
            class="field mt-1"
            :disabled="bindForm.scope === 'global'"
          />
        </label>
        <button class="btn btn-primary" :disabled="busy" @click="addBinding">绑定</button>
      </article>
    </section>

    <section class="space-y-2">
      <h2 class="px-1 text-[12px] font-medium">角色卡 · {{ personas.length }}</h2>
      <article v-for="p in personas" :key="p.persona_id" class="glass lift px-4 py-3">
        <div class="flex flex-wrap items-center gap-2">
          <span class="text-sm font-medium">{{ p.name || p.persona_id }}</span>
          <span v-if="p.persona_id === 'default'" class="badge">内置</span>
          <span class="badge">开场 {{ p.begin_dialogs.length }}</span>
          <span class="ml-auto text-[11px] muted">#{{ p.sort_order }}</span>
        </div>
        <p class="mt-1.5 line-clamp-2 text-[12px] muted">{{ p.system_prompt }}</p>
        <div class="mt-2 flex gap-2">
          <button class="btn text-[11px]" :disabled="busy" @click="openEdit(p)">编辑</button>
          <button
            class="btn text-[11px]"
            :disabled="busy || p.persona_id === 'default'"
            @click="remove(p)"
          >
            删除
          </button>
        </div>
      </article>
    </section>
  </div>
</template>
