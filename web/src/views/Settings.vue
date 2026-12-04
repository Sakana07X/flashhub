<script setup lang="ts">
import { onMounted, ref, type Component } from 'vue'
import { Monitor, Moon, Sun } from 'lucide-vue-next'
import { api, type SettingsPatch } from '../api'
import { setTheme, themeState as theme, type Theme } from '../theme'

const loading = ref(true)
const saving = ref(false)
const err = ref('')
const msg = ref('')
const warn = ref('')
const info = ref<any>(null)
const editable = ref<Record<string, string>>({})

const form = ref({
  owner_qq: '',
  llm_base_url: '',
  llm_text_model: '',
  llm_vision_model: '',
  llm_api_key: '',
  push_max_per_minute: 6,
  quietText: '',
  push_important_threshold: 0.6,
  filter_min_length: 4,
  keywordsText: '',
})

const appearances: { value: Theme; label: string; icon: Component }[] = [
  { value: 'system', label: '跟随系统', icon: Monitor },
  { value: 'light', label: '浅色', icon: Sun },
  { value: 'dark', label: '深色', icon: Moon },
]

function covered(k: string) {
  return k in editable.value
}

async function load() {
  loading.value = true
  err.value = ''
  try {
    const d: any = await api.settings()
    info.value = d
    editable.value = d.editable || {}
    // 输入框留空表示不修改，当前值见下方提示
    form.value.llm_base_url = d.llm?.base_url || ''
    form.value.llm_text_model = d.llm?.text_model || ''
    form.value.llm_vision_model = d.llm?.vision_model || ''
    form.value.llm_api_key = ''
    form.value.push_max_per_minute = d.push?.max_per_minute ?? 6
    form.value.quietText = (d.push?.quiet_hours || []).join('\n')
    form.value.push_important_threshold = d.push?.important_threshold ?? 0.6
    form.value.filter_min_length = d.filter?.min_length ?? 4
    form.value.keywordsText = (d.filter?.keywords || []).join(', ')
  } catch (e: any) {
    err.value = e?.message || '加载失败'
  } finally {
    loading.value = false
  }
}

async function save() {
  saving.value = true
  err.value = ''
  msg.value = ''
  warn.value = ''
  try {
    const body: SettingsPatch = {
      llm_base_url: form.value.llm_base_url.trim(),
      llm_text_model: form.value.llm_text_model.trim(),
      llm_vision_model: form.value.llm_vision_model.trim(),
      push_max_per_minute: Number(form.value.push_max_per_minute) || 1,
      push_quiet_hours: form.value.quietText
        .split(/[\n,，]/)
        .map((s) => s.trim())
        .filter(Boolean),
      push_important_threshold: Number(form.value.push_important_threshold),
      filter_min_length: Number(form.value.filter_min_length) || 0,
      filter_keywords: form.value.keywordsText
        .split(/[,，\n]/)
        .map((s) => s.trim())
        .filter(Boolean),
    }
    if (form.value.owner_qq.trim()) body.owner_qq = form.value.owner_qq.trim()
    if (form.value.llm_api_key.trim()) body.llm_api_key = form.value.llm_api_key.trim()
    const r: any = await api.saveSettings(body)
    editable.value = r.editable || {}
    msg.value = `已保存并即时生效：${(r.saved || []).length} 项`
    if (r.warning) warn.value = r.warning
    form.value.llm_api_key = ''
    const d: any = await api.settings()
    info.value = d
  } catch (e: any) {
    err.value = e?.message || '保存失败'
  } finally {
    saving.value = false
  }
}

async function clearKey() {
  if (!window.confirm('删除面板里保存的 API Key？删除后会回退到服务端配置文件里的密钥。')) return
  saving.value = true
  err.value = ''
  try {
    const r: any = await api.saveSettings({ llm_api_key: '' })
    editable.value = r.editable || {}
    msg.value = 'API Key 已清除'
  } catch (e: any) {
    err.value = e?.message || '清除失败'
  } finally {
    saving.value = false
  }
}

const testing = ref(false)

async function testPush() {
  testing.value = true
  err.value = ''
  msg.value = ''
  try {
    await api.testPush()
    msg.value = '已入队：走一遍推送流水线，几秒后在「推送」页的发送记录里看结果'
  } catch (e: any) {
    err.value = e?.message || '测试推送失败'
  } finally {
    testing.value = false
  }
}

onMounted(load)
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-3 stagger">
    <header class="flex items-center justify-between gap-3">
      <div class="min-w-0">
        <h1 class="text-xl font-semibold tracking-tight">设置</h1>
        <p class="text-[12px] muted">面板里改的值存数据库，保存即生效，不必重启服务</p>
      </div>
      <div class="flex shrink-0 items-center gap-2">
        <button class="btn" :disabled="testing" @click="testPush">
          {{ testing ? '发送中…' : '测试推送' }}
        </button>
        <button class="btn btn-primary" :disabled="saving || loading" @click="save">
          {{ saving ? '保存中…' : '保存' }}
        </button>
      </div>
    </header>

    <section class="glass px-4 py-4">
      <h2 class="text-[13px] font-medium">外观</h2>
      <div class="mt-3 grid grid-cols-3 gap-2">
        <button
          v-for="o in appearances"
          :key="o.value"
          class="btn justify-center gap-2"
          :class="{ 'btn-primary': theme === o.value }"
          @click="setTheme(o.value)"
        >
          <component :is="o.icon" class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>{{ o.label }}</span>
        </button>
      </div>
    </section>

    <p v-if="err" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">{{ err }}</p>
    <p v-if="msg" class="glass px-4 py-3 text-[13px]" style="color: var(--ok)">{{ msg }}</p>
    <p v-if="warn" class="glass px-4 py-3 text-[13px]" style="color: var(--warn)">{{ warn }}</p>

    <div v-if="loading" class="glass px-4 py-8 text-center text-[12px] muted">加载中…</div>

    <template v-else>
      <section class="glass space-y-3 px-4 py-4">
        <h2 class="flex items-center gap-2 text-[13px] font-medium">
          模型
          <span v-if="info?.llm?.enabled" class="badge badge-ok">已启用</span>
          <span v-else class="badge badge-warn">未启用</span>
        </h2>
        <label class="block">
          <span class="text-[11px] muted">接口地址 base_url</span>
          <input v-model="form.llm_base_url" class="field mt-1" placeholder="https://api.example.com/v1" />
        </label>
        <div class="grid gap-3 md:grid-cols-2">
          <label class="block">
            <span class="text-[11px] muted">文本模型</span>
            <input v-model="form.llm_text_model" class="field mt-1" placeholder="deepseek-chat" />
          </label>
          <label class="block">
            <span class="text-[11px] muted">识图模型（可空）</span>
            <input v-model="form.llm_vision_model" class="field mt-1" placeholder="留空表示不用识图" />
          </label>
        </div>
        <label class="block">
          <span class="text-[11px] muted">
            API Key
            <span v-if="info?.api_key_set" class="badge badge-ok ml-1">已配置</span>
          </span>
          <div class="mt-1 flex gap-2">
            <input v-model="form.llm_api_key" type="password" class="field flex-1" placeholder="留空表示不修改" />
            <button class="btn" :disabled="saving" @click="clearKey">清除</button>
          </div>
        </label>
      </section>

      <section class="glass space-y-3 px-4 py-4">
        <h2 class="text-[13px] font-medium">主人</h2>
        <label class="block">
          <span class="text-[11px] muted">
            QQ 号 <span v-if="covered('owner.qq')" class="badge ml-1">面板覆盖</span>
          </span>
          <input v-model="form.owner_qq" class="field mt-1" :placeholder="info?.owner_qq || '填了才会接管问答'" />
        </label>
        <p class="text-[11px] muted">留空表示不修改。问答只接管这个 QQ 的私聊与群消息。</p>
      </section>

      <section class="glass space-y-3 px-4 py-4">
        <h2 class="text-[13px] font-medium">推送</h2>
        <div class="grid gap-3 md:grid-cols-2">
          <label class="block">
            <span class="text-[11px] muted">每分钟上限</span>
            <input v-model.number="form.push_max_per_minute" type="number" min="1" max="60" class="field mt-1" />
          </label>
          <label class="block">
            <span class="text-[11px] muted">重要阈值 0-1</span>
            <input
              v-model.number="form.push_important_threshold"
              type="number"
              step="0.05"
              min="0"
              max="1"
              class="field mt-1"
            />
          </label>
        </div>
        <label class="block">
          <span class="text-[11px] muted">静默时段（每行一个 HH:MM-HH:MM 区间，可写多行，支持跨午夜）</span>
          <textarea v-model="form.quietText" rows="2" class="field mt-1" placeholder="23:00-07:00"></textarea>
        </label>
      </section>

      <section class="glass space-y-3 px-4 py-4">
        <h2 class="text-[13px] font-medium">过滤</h2>
        <label class="block">
          <span class="text-[11px] muted">最短长度（少于此字数直接丢弃）</span>
          <input v-model.number="form.filter_min_length" type="number" min="0" class="field mt-1" />
        </label>
        <label class="block">
          <span class="text-[11px] muted">关键词（逗号或换行分隔，命中即送判定）</span>
          <textarea v-model="form.keywordsText" rows="3" class="field mt-1" placeholder="实验室, 作业, 报名"></textarea>
        </label>
      </section>

      <section class="glass space-y-1 px-4 py-3 text-[12px] muted">
        <p>版本：{{ info?.version || '—' }}</p>
        <p>QQ 通道：{{ info?.onebot?.small_http }} → {{ info?.onebot?.ws_bind }}</p>
        <p>识图：{{ info?.vision?.mode }}（最大边 {{ info?.vision?.max_edge_px }}px）</p>
        <p v-if="Object.keys(editable).length">面板覆盖项：{{ Object.keys(editable).join('、') }}</p>
      </section>
    </template>
  </div>
</template>
