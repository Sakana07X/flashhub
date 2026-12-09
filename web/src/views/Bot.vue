<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { RouterLink } from 'vue-router'
import {
  ArrowRight,
  BellRing,
  Bot,
  Radio,
  RefreshCw,
  Save,
  Sparkles,
} from 'lucide-vue-next'
import {
  api,
  fmtTime,
  type BotPolicyConfig,
  type OneBotOnlineInstance,
  type SettingsPatch,
  type SettingsResp,
  type StatusResp,
} from '../api'
import { isTauriEnv } from '../desktop'

const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f]/

const BUILTIN_COMMANDS = [
  '/help',
  '/ping',
  '/status',
  '/important',
  '/search',
  '/sources',
  '/persona',
  '/reset',
]

const isDesktop = isTauriEnv()

const loading = ref(true)
const refreshingStatus = ref(false)
const saving = ref(false)
const clearingOwnerQq = ref(false)
const testing = ref(false)

const err = ref('')
const msg = ref('')
const warn = ref('')

const status = ref<StatusResp | null>(null)
const info = ref<SettingsResp | null>(null)
const editable = ref<Record<string, string>>({})

const botForm = ref<BotPolicyConfig>({
  enabled: true,
  builtin_commands: true,
  llm_qa: true,
  allow_private: true,
  allow_group: true,
  send_only_allow_group: false,
  group_require_at_or_prefix: true,
  owner_only: true,
  command_prefix: '/',
})

const ownerQqInput = ref('')
const ownerQqTouched = ref(false)
const prefixTouched = ref(false)

const onlineOnebotInstances = computed<OneBotOnlineInstance[]>(() =>
  (status.value?.onebot?.instances ?? []).filter((inst) => inst.connected),
)

const ownerQqSource = computed<'panel' | 'file' | 'none'>(() => {
  const src = info.value?.owner_qq_source
  if (src === 'panel' || src === 'file' || src === 'none') return src
  if (editable.value && 'owner.qq' in editable.value) return 'panel'
  return info.value?.owner_qq ? 'file' : 'none'
})

const ownerQqError = computed(() => {
  const trimmed = ownerQqInput.value.trim()
  if (!trimmed) return ''
  if (!/^\d{5,12}$/.test(trimmed)) {
    return 'QQ 号须为 5–12 位纯数字'
  }
  return ''
})

const prefixError = computed(() => {
  const raw = botForm.value.command_prefix
  if (!raw) return '命令前缀不能为空，请输入 1–4 个非空白字符（如 / 或 !）'
  if (/\s/.test(raw)) return '命令前缀不能包含空白字符'
  if (CONTROL_CHAR_RE.test(raw)) return '命令前缀不能包含控制字符'
  const len = Array.from(raw).length
  if (len < 1 || len > 4) return '命令前缀长度须为 1–4 个字符'
  return ''
})

function onebotModeLabel(mode: OneBotOnlineInstance['mode'] | string): string {
  switch (mode) {
    case 'receive_only':
      return '只收不发 · 严格只读'
    case 'bidirectional':
      return '可收可发'
    case 'send_only':
      return '只发不收'
    default:
      return mode || '未知模式'
  }
}

function onebotModeBadge(mode: OneBotOnlineInstance['mode'] | string): string {
  switch (mode) {
    case 'receive_only':
      return 'badge badge-ok'
    case 'bidirectional':
      return 'badge badge-accent'
    case 'send_only':
      return 'badge badge-alt'
    default:
      return 'badge'
  }
}

function syncBotPolicy(d: SettingsResp | null) {
  const b = d?.bot ?? d?.bot_policy ?? {}
  botForm.value = {
    enabled: b.enabled ?? true,
    builtin_commands: b.builtin_commands ?? true,
    llm_qa: b.llm_qa ?? true,
    allow_private: b.allow_private ?? true,
    allow_group: b.allow_group ?? true,
    send_only_allow_group: b.send_only_allow_group ?? false,
    group_require_at_or_prefix: b.group_require_at_or_prefix ?? true,
    owner_only: b.owner_only ?? true,
    command_prefix:
      typeof b.command_prefix === 'string' && b.command_prefix.length > 0 ? b.command_prefix : '/',
  }
}

async function refreshInstances() {
  refreshingStatus.value = true
  try {
    status.value = await api.status()
  } catch (e: any) {
    err.value = e?.message || '刷新 OneBot 实例状态失败'
  } finally {
    refreshingStatus.value = false
  }
}

async function load() {
  loading.value = true
  err.value = ''
  const [settingsRes, statusRes] = await Promise.allSettled([api.settings(), api.status()])
  if (settingsRes.status === 'fulfilled') {
    info.value = settingsRes.value
    editable.value = settingsRes.value.editable || {}
    syncBotPolicy(settingsRes.value)
  } else {
    err.value = settingsRes.reason?.message || '加载机器人配置失败'
  }
  if (statusRes.status === 'fulfilled') {
    status.value = statusRes.value
  }
  loading.value = false
}

async function save() {
  prefixTouched.value = true
  ownerQqTouched.value = true
  err.value = ''
  msg.value = ''
  warn.value = ''
  if (ownerQqError.value) {
    err.value = ownerQqError.value
    return
  }
  if (prefixError.value) {
    err.value = prefixError.value
    return
  }
  saving.value = true
  try {
    const patch: SettingsPatch = {
      bot_enabled: botForm.value.enabled,
      bot_builtin_commands: botForm.value.builtin_commands,
      bot_llm_qa: botForm.value.llm_qa,
      bot_allow_private: botForm.value.allow_private,
      bot_allow_group: botForm.value.allow_group,
      bot_send_only_allow_group: botForm.value.send_only_allow_group,
      bot_group_require_at_or_prefix: botForm.value.group_require_at_or_prefix,
      bot_owner_only: botForm.value.owner_only,
      bot_command_prefix: botForm.value.command_prefix,
    }
    const trimmedQq = ownerQqInput.value.trim()
    if (trimmedQq) {
      patch.owner_qq = trimmedQq
    }
    const r = await api.saveSettings(patch)
    editable.value = r.editable || editable.value
    if (r.warning) warn.value = r.warning
    const d = await api.settings()
    info.value = d
    editable.value = d.editable || editable.value
    syncBotPolicy(d)
    ownerQqInput.value = ''
    ownerQqTouched.value = false
    msg.value = 'QQ 机器人配置已保存并热生效'
  } catch (e: any) {
    err.value = e?.message || '保存配置失败'
  } finally {
    saving.value = false
  }
}

async function clearOwnerQq() {
  if (
    !window.confirm(
      '清除面板中保存的管理员 / 推送接收 QQ？清除后将回退到服务端配置文件中的值（若未配置则为空）。',
    )
  ) {
    return
  }
  clearingOwnerQq.value = true
  err.value = ''
  msg.value = ''
  warn.value = ''
  try {
    const r = await api.saveSettings({ owner_qq: '' })
    editable.value = r.editable || {}
    if (r.warning) warn.value = r.warning
    const d = await api.settings()
    info.value = d
    editable.value = d.editable || editable.value
    ownerQqInput.value = ''
    ownerQqTouched.value = false
    const nextSource = r.owner_qq_source ?? d.owner_qq_source ?? (d.owner_qq ? 'file' : 'none')
    msg.value =
      nextSource === 'file'
        ? '管理员 QQ 面板覆盖已清除（已回退至服务端配置）'
        : '管理员 / 推送接收 QQ 已清除'
  } catch (e: any) {
    err.value = e?.message || '清除失败'
  } finally {
    clearingOwnerQq.value = false
  }
}

async function testPush() {
  testing.value = true
  err.value = ''
  msg.value = ''
  warn.value = ''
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
    <header class="flex flex-wrap items-start justify-between gap-3">
      <div class="min-w-0">
        <div class="flex flex-wrap items-center gap-2">
          <Bot class="h-5 w-5 shrink-0 opacity-85" aria-hidden="true" />
          <h1 class="text-xl font-semibold tracking-tight">QQ 机器人</h1>
          <span :class="botForm.enabled ? 'badge badge-ok' : 'badge'">
            {{ botForm.enabled ? '已开启' : '已关闭' }}
          </span>
        </div>
        <p class="mt-0.5 text-[12px] muted">
          管理 OneBot v11 机器人连接、管理员 QQ、指令策略与智能问答
        </p>
      </div>
      <div class="flex shrink-0 flex-wrap items-center gap-2">
        <button
          type="button"
          class="btn min-h-[40px] shrink-0"
          :disabled="testing || loading"
          @click="testPush"
        >
          {{ testing ? '发送中…' : '测试 QQ 推送' }}
        </button>
        <button
          type="button"
          class="btn btn-primary min-h-[40px] shrink-0"
          :disabled="saving || clearingOwnerQq || loading || Boolean(prefixError) || Boolean(ownerQqError)"
          @click="save"
        >
          <Save class="h-4 w-4 shrink-0" aria-hidden="true" />
          <span>{{ saving ? '保存中…' : '保存配置' }}</span>
        </button>
      </div>
    </header>

    <p v-if="err" role="alert" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">
      {{ err }}
    </p>
    <p
      v-if="msg"
      role="status"
      aria-live="polite"
      class="glass px-4 py-3 text-[13px]"
      style="color: var(--ok)"
    >
      {{ msg }}
    </p>
    <p v-if="warn" role="status" class="glass px-4 py-3 text-[13px]" style="color: var(--warn)">
      {{ warn }}
    </p>

    <div v-if="loading" class="glass px-4 py-10 text-center text-[12px] muted">加载中…</div>

    <template v-else>
      <!-- 区块一：OneBot v11 协议端在线态 -->
      <section class="glass space-y-3 px-4 py-4">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <Radio class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
            <h2 class="text-[13px] font-semibold">OneBot v11 协议端在线态</h2>
          </div>
          <div class="flex items-center gap-2">
            <span class="text-[11.5px] muted">在线 {{ onlineOnebotInstances.length }} 个实例</span>
            <button
              type="button"
              class="btn min-h-[32px] px-2.5 text-[11.5px]"
              :disabled="refreshingStatus"
              @click="refreshInstances"
            >
              <RefreshCw
                class="h-3.5 w-3.5 shrink-0"
                :class="{ 'animate-spin': refreshingStatus }"
                aria-hidden="true"
              />
              <span>刷新</span>
            </button>
          </div>
        </div>

        <ul v-if="onlineOnebotInstances.length" class="grid gap-2.5 sm:grid-cols-2">
          <li
            v-for="inst in onlineOnebotInstances"
            :key="inst.id"
            class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-3"
          >
            <div class="flex flex-wrap items-center gap-1.5">
              <span
                class="inline-block h-2 w-2 shrink-0 rounded-full"
                style="background: var(--ok)"
                aria-hidden="true"
              />
              <span class="truncate font-mono text-[13px] font-medium">{{ inst.id }}</span>
              <span :class="onebotModeBadge(inst.mode)">{{ onebotModeLabel(inst.mode) }}</span>
              <span class="badge badge-ok ml-auto">在线</span>
            </div>
            <div class="mt-2 flex flex-wrap items-center gap-1.5 text-[11.5px] muted">
              <span v-if="inst.self_id" class="font-mono dim">self_id: {{ inst.self_id }}</span>
              <span v-else class="muted">未上报 self_id</span>
              <span v-if="inst.use_for_push" class="badge badge-alt">推送</span>
              <span v-if="inst.bot_enabled" class="badge badge-accent">机器人</span>
              <span v-if="!inst.can_send" class="badge">禁止发送</span>
              <span v-if="inst.connected_at" class="ml-auto text-[11px] muted">
                连接于 {{ fmtTime(inst.connected_at) }}
              </span>
            </div>
          </li>
        </ul>

        <div
          v-else
          class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-4 py-5 text-center"
        >
          <p class="text-[12.5px] leading-relaxed muted">
            当前无在线 QQ OneBot v11 实例；请在桌面端「采集」页添加并启动协议端连接（如 NapCat / LLOneBot / Lagrange）
          </p>
          <RouterLink
            v-if="isDesktop"
            to="/app/collectors"
            class="btn mt-3 inline-flex min-h-[38px]"
          >
            <span>前往采集页</span>
            <ArrowRight class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          </RouterLink>
        </div>
      </section>

      <!-- 区块二：管理员与推送接收账号 -->
      <section class="glass space-y-3 px-4 py-4">
        <h2 class="text-[13px] font-semibold">管理员与推送接收账号</h2>
        <div class="block">
          <label for="bot-owner-qq" class="block text-[11.5px] muted">
            管理员 / 推送接收 QQ
            <span v-if="ownerQqSource === 'panel'" class="badge badge-ok ml-1">来自面板</span>
            <span v-else-if="ownerQqSource === 'file'" class="badge badge-ok ml-1">来自服务端配置</span>
            <span v-else class="badge ml-1">未配置</span>
          </label>
          <div class="mt-1.5 flex gap-2">
            <input
              id="bot-owner-qq"
              v-model="ownerQqInput"
              type="text"
              inputmode="numeric"
              pattern="\d{5,12}"
              maxlength="12"
              autocomplete="off"
              autocorrect="off"
              autocapitalize="none"
              spellcheck="false"
              class="field min-h-[44px] flex-1 font-mono text-[13px]"
              :placeholder="info?.owner_qq ? `${info.owner_qq}（留空表示不修改）` : '输入 5–12 位 QQ 号'"
              :aria-invalid="ownerQqTouched && Boolean(ownerQqError) ? 'true' : 'false'"
              :aria-describedby="
                [
                  'bot-owner-qq-desc',
                  ownerQqSource === 'file' ? 'bot-owner-qq-file-hint' : '',
                  ownerQqTouched && ownerQqError ? 'bot-owner-qq-err' : '',
                ]
                  .filter(Boolean)
                  .join(' ')
              "
              @blur="ownerQqTouched = true"
              @input="
                ownerQqTouched = true;
                msg = '';
                err = '';
              "
            />
            <button
              v-if="ownerQqSource === 'panel'"
              type="button"
              class="btn min-h-[44px] shrink-0"
              :disabled="saving || clearingOwnerQq"
              @click="clearOwnerQq"
            >
              {{ clearingOwnerQq ? '清除中…' : '清除' }}
            </button>
          </div>
          <p
            v-if="ownerQqSource === 'file'"
            id="bot-owner-qq-file-hint"
            class="mt-1.5 text-[11.5px] muted"
          >
            当前值来自服务端配置文件，填入新 QQ 并保存即可覆盖
          </p>
          <p
            v-if="ownerQqTouched && ownerQqError"
            id="bot-owner-qq-err"
            role="alert"
            class="mt-1.5 text-[12px]"
            style="color: var(--danger)"
          >
            {{ ownerQqError }}
          </p>
          <p id="bot-owner-qq-desc" class="mt-1.5 text-[11.5px] leading-5 muted">
            用于接收重要消息的 QQ 私聊推送，并作为开启「仅限管理员 QQ 触发」时的管理账号（拥有
            <code class="font-mono">/status</code> <code class="font-mono">/important</code>
            <code class="font-mono">/search</code> <code class="font-mono">/sources</code>
            <code class="font-mono">/persona</code> 权限）。如尚未接入 QQ 协议端，请在桌面端「采集」页添加 OneBot v11 实例。
          </p>
        </div>
      </section>

      <!-- 区块三：指令与问答策略 -->
      <section class="glass space-y-2.5 px-4 py-4">
        <h2 class="text-[13px] font-semibold">指令与问答策略</h2>

        <!-- 1. 机器人总开关 -->
        <label class="switch-row">
          <span class="min-w-0">
            <span class="block text-[13px] font-medium">机器人总开关</span>
            <span class="block text-[11.5px] muted">关闭后服务端不再响应任何指令或问答（不影响重要消息推送）</span>
          </span>
          <input
            v-model="botForm.enabled"
            type="checkbox"
            role="switch"
            :aria-checked="botForm.enabled ? 'true' : 'false'"
            class="fh-switch mt-0.5"
            @change="msg = ''"
          />
        </label>

        <!-- 2. 内置快捷指令 -->
        <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3">
          <label class="flex cursor-pointer items-start justify-between gap-3">
            <span class="min-w-0">
              <span class="block text-[13px] font-medium">内置快捷指令</span>
              <span class="block text-[11.5px] muted">开启后支持直接触发服务端内置运维与检索指令</span>
            </span>
            <input
              v-model="botForm.builtin_commands"
              type="checkbox"
              role="switch"
              :aria-checked="botForm.builtin_commands ? 'true' : 'false'"
              class="fh-switch mt-0.5"
              @change="msg = ''"
            />
          </label>
          <div class="mt-2.5 flex flex-wrap gap-1.5" aria-label="内置快捷指令速查">
            <span v-for="cmd in BUILTIN_COMMANDS" :key="cmd" class="badge font-mono">
              {{ cmd }}
            </span>
          </div>
        </div>

        <!-- 3. LLM 智能问答 -->
        <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3">
          <label class="flex cursor-pointer items-start justify-between gap-3">
            <span class="min-w-0">
              <span class="flex flex-wrap items-center gap-2 text-[13px] font-medium">
                <span>LLM 智能问答</span>
                <span v-if="!info?.llm?.enabled" class="badge badge-warn">尚未配置模型</span>
              </span>
              <span class="block text-[11.5px] muted">
                仅控制机器人问答功能开关；关闭后仅响应内置指令、不消耗大模型 token
              </span>
            </span>
            <input
              v-model="botForm.llm_qa"
              type="checkbox"
              role="switch"
              :aria-checked="botForm.llm_qa ? 'true' : 'false'"
              class="fh-switch mt-0.5"
              @change="msg = ''"
            />
          </label>
          <div class="mt-2">
            <RouterLink
              to="/admin/settings?tab=model"
              class="inline-flex items-center gap-1 text-[11.5px] font-medium transition-opacity hover:opacity-80"
              style="color: var(--accent)"
            >
              <span>前往「设置 → 模型与分类」配置模型 →</span>
            </RouterLink>
          </div>
        </div>

        <!-- 4-7. 触发范围 -->
        <div class="grid gap-2.5 sm:grid-cols-2">
          <label class="switch-row">
            <span class="min-w-0">
              <span class="block text-[13px] font-medium">允许私聊触发</span>
              <span class="block text-[11.5px] muted">允许在私聊窗口触发指令与问答</span>
            </span>
            <input
              v-model="botForm.allow_private"
              type="checkbox"
              role="switch"
              :aria-checked="botForm.allow_private ? 'true' : 'false'"
              class="fh-switch mt-0.5"
              @change="msg = ''"
            />
          </label>

          <label class="switch-row">
            <span class="min-w-0">
              <span class="block text-[13px] font-medium">允许「可收可发」实例群聊触发</span>
              <span class="block text-[11.5px] muted">在 bidirectional 实例的群聊中响应触发</span>
            </span>
            <input
              v-model="botForm.allow_group"
              type="checkbox"
              role="switch"
              :aria-checked="botForm.allow_group ? 'true' : 'false'"
              class="fh-switch mt-0.5"
              @change="msg = ''"
            />
          </label>

          <label class="switch-row">
            <span class="min-w-0">
              <span class="block text-[13px] font-medium">允许「只发不收」实例群聊触发</span>
              <span class="block text-[11.5px] muted">默认关闭；开启后 send_only 实例也可响应群聊触发</span>
            </span>
            <input
              v-model="botForm.send_only_allow_group"
              type="checkbox"
              role="switch"
              :aria-checked="botForm.send_only_allow_group ? 'true' : 'false'"
              class="fh-switch mt-0.5"
              @change="msg = ''"
            />
          </label>

          <label class="switch-row">
            <span class="min-w-0">
              <span class="block text-[13px] font-medium">群聊须 @机器人 或命中前缀才触发</span>
              <span class="block text-[11.5px] muted">默认开启，避免群内普通聊天误触发回复</span>
            </span>
            <input
              v-model="botForm.group_require_at_or_prefix"
              type="checkbox"
              role="switch"
              :aria-checked="botForm.group_require_at_or_prefix ? 'true' : 'false'"
              class="fh-switch mt-0.5"
              @change="msg = ''"
            />
          </label>
        </div>

        <!-- 8. 仅限管理员 QQ 触发 -->
        <div class="space-y-2 rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3">
          <label class="flex cursor-pointer items-start justify-between gap-3">
            <span class="min-w-0">
              <span class="block text-[13px] font-medium">仅限管理员 QQ 触发</span>
              <span class="block text-[11.5px] muted">默认开启，仅响应上方配置的管理员 QQ 账号</span>
            </span>
            <input
              v-model="botForm.owner_only"
              type="checkbox"
              role="switch"
              :aria-checked="botForm.owner_only ? 'true' : 'false'"
              class="fh-switch mt-0.5"
              @change="msg = ''"
            />
          </label>
          <p
            v-if="!botForm.owner_only"
            class="rounded-lg border px-3 py-2 text-[12px] leading-5"
            style="border-color: var(--warn-line); background: var(--warn-bg); color: var(--warn)"
          >
            非管理员可普通对话及 <code class="font-mono">/help</code> <code class="font-mono">/ping</code> <code class="font-mono">/reset</code>，但 <code class="font-mono">/status</code> <code class="font-mono">/important</code> <code class="font-mono">/search</code> <code class="font-mono">/sources</code> <code class="font-mono">/persona</code> 始终仅限管理员 QQ。
          </p>
        </div>

        <!-- 9. 命令前缀 -->
        <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3">
          <label class="block" for="bot-command-prefix">
            <span class="text-[12.5px] font-medium">命令前缀</span>
            <span id="bot-prefix-hint" class="mt-0.5 block text-[11.5px] muted">
              1–4 个非空白字符（例如 <code class="font-mono">/</code>、<code class="font-mono">!</code>、<code class="font-mono">#</code>）
            </span>
          </label>
          <input
            id="bot-command-prefix"
            v-model="botForm.command_prefix"
            type="text"
            required
            maxlength="4"
            pattern="\S{1,4}"
            class="field mt-2 min-h-[44px] max-w-[200px] font-mono text-[13px]"
            :aria-invalid="prefixTouched && Boolean(prefixError) ? 'true' : 'false'"
            :aria-describedby="
              prefixTouched && prefixError ? 'bot-prefix-hint bot-prefix-err' : 'bot-prefix-hint'
            "
            placeholder="/"
            autocorrect="off"
            autocapitalize="none"
            spellcheck="false"
            @blur="prefixTouched = true"
            @input="
              prefixTouched = true;
              msg = '';
              err = '';
            "
          />
          <p
            v-if="prefixTouched && prefixError"
            id="bot-prefix-err"
            role="alert"
            class="mt-1.5 text-[12px]"
            style="color: var(--danger)"
          >
            {{ prefixError }}
          </p>
        </div>
      </section>

      <!-- 区块四：相关功能快捷入口 -->
      <section aria-label="相关功能快捷入口" class="grid gap-3 sm:grid-cols-2">
        <RouterLink
          to="/admin/personas"
          class="glass lift flex items-center justify-between gap-3 px-4 py-3.5"
        >
          <div class="flex min-w-0 items-center gap-3">
            <Sparkles class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
            <div class="min-w-0">
              <p class="text-[13px] font-medium">角色卡与人设绑定</p>
              <p class="mt-0.5 truncate text-[11.5px] muted">配置对话人设、开场白与群聊/私聊绑定</p>
            </div>
          </div>
          <ArrowRight class="h-4 w-4 shrink-0 muted" aria-hidden="true" />
        </RouterLink>

        <RouterLink
          to="/admin/pushes"
          class="glass lift flex items-center justify-between gap-3 px-4 py-3.5"
        >
          <div class="flex min-w-0 items-center gap-3">
            <BellRing class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
            <div class="min-w-0">
              <p class="text-[13px] font-medium">推送记录与出站审计</p>
              <p class="mt-0.5 truncate text-[11.5px] muted">查看重要消息推送队列与测试推送结果</p>
            </div>
          </div>
          <ArrowRight class="h-4 w-4 shrink-0 muted" aria-hidden="true" />
        </RouterLink>
      </section>
    </template>
  </div>
</template>
