<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import {
  Activity,
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  Eye,
  EyeOff,
  Play,
  RefreshCw,
  Save,
  Square,
  Terminal,
  Wifi,
} from 'lucide-vue-next'
import { fmtTime } from '../api'
import {
  getCollectorLogs,
  getCollectorsStatus,
  getDesktopConfig,
  isTauriEnv,
  probeWxBridge,
  saveCollectorConfig,
  startQqRelay,
  stopQqRelay,
  type DesktopCollectorsStatus,
  type DesktopPublicConfig,
  type RelayUserConfig,
  type WechatUserConfig,
} from '../desktop'

const router = useRouter()
const tauriDesktop = isTauriEnv()

const status = ref<DesktopCollectorsStatus | null>(null)
const logs = ref<string[]>([])
const loading = ref(true)
const relayBusy = ref(false)
const wxBusy = ref(false)
const saving = ref(false)
const logsLoading = ref(false)
const showRelayConfig = ref(false)
const showLogs = ref(false)
const showToken = ref(false)
const wsCopied = ref(false)

const msg = ref('')
const err = ref('')

const relayForm = ref<RelayUserConfig>({
  enabled: true,
  auto_start: true,
  listen: '127.0.0.1:6198',
  account: 'small',
  collector_token: '',
  upstream: '',
})

const hasCollectorToken = ref(false)
const collectorTokenMasked = ref('')

const wechatForm = ref<WechatUserConfig>({
  enabled: false,
  bridge_url: 'http://127.0.0.1:9000',
})

function applyPublicConfig(cfg: DesktopPublicConfig) {
  relayForm.value = {
    enabled: cfg.relay.enabled,
    auto_start: cfg.relay.auto_start,
    listen: cfg.relay.listen ?? '127.0.0.1:6198',
    account: cfg.relay.account ?? 'small',
    collector_token: '',
    upstream: cfg.relay.upstream ?? '',
  }
  hasCollectorToken.value = Boolean(cfg.relay.has_collector_token)
  collectorTokenMasked.value = cfg.relay.collector_token_masked || ''
  wechatForm.value = {
    enabled: cfg.wechat.enabled,
    bridge_url: cfg.wechat.bridge_url ?? 'http://127.0.0.1:9000',
  }
}

async function loadAll() {
  if (!tauriDesktop) {
    loading.value = false
    return
  }
  loading.value = true
  err.value = ''
  try {
    const [cfg, st] = await Promise.all([getDesktopConfig(), getCollectorsStatus()])
    if (cfg) {
      applyPublicConfig(cfg)
    }
    if (st) {
      status.value = st
    }
  } catch (e: any) {
    err.value = e?.message || '读取采集端状态失败'
  } finally {
    loading.value = false
  }
}

async function refreshLogs() {
  if (!tauriDesktop) return
  logsLoading.value = true
  try {
    const lines = await getCollectorLogs()
    logs.value = lines.slice(-80)
  } catch (e: any) {
    err.value = e?.message || '读取采集日志失败'
  } finally {
    logsLoading.value = false
  }
}

async function toggleLogs() {
  showLogs.value = !showLogs.value
  if (showLogs.value && !logs.value.length) {
    await refreshLogs()
  }
}

async function onToggleRelay() {
  if (!status.value || relayBusy.value) return
  relayBusy.value = true
  err.value = ''
  msg.value = ''
  try {
    status.value = status.value.qq_relay.running ? await stopQqRelay() : await startQqRelay()
    msg.value = status.value.qq_relay.running ? 'QQ 采集转存已启动' : 'QQ 采集转存已停止'
  } catch (e: any) {
    err.value = e?.message || '操作 QQ 采集转存失败'
  } finally {
    relayBusy.value = false
  }
}

async function onSaveConfig() {
  saving.value = true
  err.value = ''
  msg.value = ''
  try {
    const cfg = await saveCollectorConfig({
      relay: {
        ...relayForm.value,
        listen: (relayForm.value.listen ?? '').trim() || '127.0.0.1:6198',
        account: (relayForm.value.account ?? '').trim() || 'small',
        collector_token: (relayForm.value.collector_token ?? '').trim(),
        upstream: (relayForm.value.upstream ?? '').trim(),
      },
      wechat: {
        ...wechatForm.value,
        bridge_url: (wechatForm.value.bridge_url ?? '').trim() || 'http://127.0.0.1:9000',
      },
    })
    applyPublicConfig(cfg)
    const st = await getCollectorsStatus()
    if (st) status.value = st
    msg.value = '采集配置已保存'
  } catch (e: any) {
    err.value = e?.message || '保存采集配置失败'
  } finally {
    saving.value = false
  }
}

async function onProbeWechat() {
  wxBusy.value = true
  err.value = ''
  msg.value = ''
  try {
    // 先保存当前的桥地址再探测
    const cfg = await saveCollectorConfig({
      relay: {
        ...relayForm.value,
        listen: (relayForm.value.listen ?? '').trim() || '127.0.0.1:6198',
        account: (relayForm.value.account ?? '').trim() || 'small',
        collector_token: (relayForm.value.collector_token ?? '').trim(),
        upstream: (relayForm.value.upstream ?? '').trim(),
      },
      wechat: {
        ...wechatForm.value,
        bridge_url: (wechatForm.value.bridge_url ?? '').trim() || 'http://127.0.0.1:9000',
      },
    })
    applyPublicConfig(cfg)
    status.value = await probeWxBridge()
    msg.value = status.value.wechat.reachable
      ? 'wx-bridge 连通正常'
      : status.value.wechat.last_error || 'wx-bridge 未连通'
  } catch (e: any) {
    err.value = e?.message || '检测微信桥失败'
  } finally {
    wxBusy.value = false
  }
}

async function copyWsUrl() {
  const url = status.value?.qq_relay.ws_url
  if (!url) return
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(url)
    } else {
      const ta = document.createElement('textarea')
      ta.value = url
      ta.style.position = 'fixed'
      ta.style.opacity = '0'
      document.body.appendChild(ta)
      ta.select()
      document.execCommand('copy')
      ta.remove()
    }
    wsCopied.value = true
    window.setTimeout(() => {
      wsCopied.value = false
    }, 2000)
  } catch {
    err.value = '复制失败，请手动选中地址复制'
  }
}

onMounted(loadAll)
</script>

<template>
  <div class="mx-auto max-w-3xl space-y-4 stagger">
    <header class="flex items-end justify-between gap-3">
      <div class="min-w-0">
        <h1 class="text-xl font-semibold tracking-tight">本机采集中心</h1>
        <p class="text-[12px] muted">管理 Windows 桌面端内嵌 QQ Relay 与微信采集桥</p>
      </div>
      <button
        v-if="tauriDesktop"
        type="button"
        class="btn min-h-[44px] shrink-0"
        :disabled="loading"
        @click="loadAll"
      >
        <RefreshCw
          class="h-4 w-4 shrink-0"
          :class="{ 'animate-spin': loading }"
          aria-hidden="true"
        />
        <span>刷新</span>
      </button>
    </header>

    <section v-if="!tauriDesktop" class="glass space-y-3 px-6 py-10 text-center">
      <p class="text-sm font-medium">本机采集中心仅在桌面客户端可用</p>
      <p class="text-[12px] muted">
        当前处于普通网页浏览器中，无法直接启停本机 QQ Relay 或检测本地微信采集桥。
      </p>
      <div class="pt-1">
        <button
          type="button"
          class="btn btn-primary min-h-[44px]"
          @click="router.push('/app/feed')"
        >
          返回分类信息流
        </button>
      </div>
    </section>

    <template v-else>
      <p v-if="err" role="alert" class="glass px-4 py-3 text-[13px]" style="color: var(--danger)">
        {{ err }}
      </p>
      <p v-if="msg" role="status" aria-live="polite" class="glass px-4 py-3 text-[13px]" style="color: var(--ok)">
        {{ msg }}
      </p>

      <div v-if="loading && !status" class="glass px-6 py-10 text-center text-[13px] muted">
        正在读取本机采集状态…
      </div>

      <template v-else-if="status">
        <!-- 卡片 1：QQ 采集转存（内嵌 Relay） -->
        <section class="glass space-y-4 px-4 py-4">
          <div class="flex flex-wrap items-center justify-between gap-3">
            <div class="min-w-0">
              <div class="flex flex-wrap items-center gap-2">
                <Activity class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
                <h2 class="text-[14px] font-semibold">QQ 采集转存（内嵌 Relay）</h2>
                <span :class="status.qq_relay.running ? 'badge badge-ok' : 'badge'">
                  {{ status.qq_relay.running ? '运行中' : '已停止' }}
                </span>
                <span v-if="!status.qq_relay.configured" class="badge badge-warn">
                  未配置令牌
                </span>
              </div>
              <p class="mt-1 text-[11.5px] muted">
                <template v-if="status.qq_relay.last_heartbeat_at">
                  最后心跳 {{ fmtTime(status.qq_relay.last_heartbeat_at) }}
                </template>
                <template v-else>尚未上报心跳</template>
              </p>
            </div>

            <button
              type="button"
              class="btn min-h-[44px] shrink-0"
              :class="status.qq_relay.running ? 'btn-danger' : 'btn-primary'"
              :disabled="relayBusy"
              @click="onToggleRelay"
            >
              <Square v-if="status.qq_relay.running" class="h-4 w-4 shrink-0" aria-hidden="true" />
              <Play v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>
                {{
                  relayBusy
                    ? '处理中…'
                    : status.qq_relay.running
                      ? '停止采集'
                      : '启动采集'
                }}
              </span>
            </button>
          </div>

          <!-- 4 格实时统计 -->
          <dl class="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2.5">
              <dt class="text-[11px] muted">待发送</dt>
              <dd class="mt-0.5 text-lg font-semibold tabular-nums">{{ status.qq_relay.pending }}</dd>
            </div>
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2.5">
              <dt class="text-[11px] muted">已转发</dt>
              <dd class="mt-0.5 text-lg font-semibold tabular-nums" style="color: var(--ok)">
                {{ status.qq_relay.forwarded }}
              </dd>
            </div>
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2.5">
              <dt class="text-[11px] muted">发送失败</dt>
              <dd class="mt-0.5 text-lg font-semibold tabular-nums" style="color: var(--warn)">
                {{ status.qq_relay.failed }}
              </dd>
            </div>
            <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3 py-2.5">
              <dt class="text-[11px] muted">死信队列</dt>
              <dd class="mt-0.5 text-lg font-semibold tabular-nums" style="color: var(--danger)">
                {{ status.qq_relay.dead }}
              </dd>
            </div>
          </dl>

          <p
            v-if="status.qq_relay.last_error"
            class="rounded-xl border px-3 py-2 text-[12px]"
            style="color: var(--danger); border-color: var(--danger-line); background: var(--danger-bg)"
          >
            最近错误：{{ status.qq_relay.last_error }}
          </p>

          <!-- OneBot 反向 WS 接入地址 -->
          <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="min-w-0 flex-1">
                <div class="text-[11px] muted">本地 OneBot 反向 WS 接入地址（填进 NapCat / Lagrange）</div>
                <div class="mt-1 truncate font-mono text-[13px]">
                  {{ status.qq_relay.ws_url || `ws://${relayForm.listen}/onebot/${relayForm.account}` }}
                </div>
              </div>
              <button type="button" class="btn min-h-[40px] shrink-0" @click="copyWsUrl">
                <Check v-if="wsCopied" class="h-4 w-4 shrink-0" aria-hidden="true" />
                <Copy v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span>{{ wsCopied ? '已复制' : '复制地址' }}</span>
              </button>
            </div>
          </div>

          <!-- 可折叠配置表单 -->
          <div class="border-t border-[var(--line)] pt-3">
            <button
              type="button"
              class="inline-flex min-h-[40px] items-center gap-1.5 text-[13px] font-medium dim hover:text-[var(--fg)]"
              :aria-expanded="showRelayConfig"
              @click="showRelayConfig = !showRelayConfig"
            >
              <ChevronUp v-if="showRelayConfig" class="h-4 w-4 shrink-0" aria-hidden="true" />
              <ChevronDown v-else class="h-4 w-4 shrink-0" aria-hidden="true" />
              <span>{{ showRelayConfig ? '收起 Relay 参数配置' : '展开 Relay 参数配置' }}</span>
            </button>

            <form
              v-if="showRelayConfig"
              class="mt-3 space-y-3"
              @submit.prevent="onSaveConfig"
            >
              <div class="grid gap-3 sm:grid-cols-2">
                <label class="block">
                  <span class="text-[11px] muted">本地监听地址</span>
                  <input
                    v-model="relayForm.listen"
                    type="text"
                    class="field mt-1 min-h-[44px] font-mono text-[13px]"
                    placeholder="127.0.0.1:6198"
                  />
                </label>
                <label class="block">
                  <span class="text-[11px] muted">采集账号标识</span>
                  <select v-model="relayForm.account" class="field mt-1 min-h-[44px]">
                    <option value="small">small（小号采集）</option>
                    <option value="big">big（大号）</option>
                  </select>
                </label>
              </div>

              <label class="block">
                <span class="text-[11px] muted">采集令牌（collector_token）</span>
                <div class="mt-1 flex gap-2">
                  <input
                    v-model="relayForm.collector_token"
                    :type="showToken ? 'text' : 'password'"
                    class="field min-h-[44px] flex-1 font-mono text-[13px]"
                    :placeholder="
                      hasCollectorToken
                        ? '留空保留原令牌，输入新值将覆盖'
                        : '与服务端配置的 collector_token 一致'
                    "
                    autocorrect="off"
                    autocapitalize="none"
                    spellcheck="false"
                  />
                  <button
                    type="button"
                    class="btn min-h-[44px] shrink-0"
                    :aria-label="showToken ? '隐藏令牌' : '显示令牌'"
                    @click="showToken = !showToken"
                  >
                    <EyeOff v-if="showToken" class="h-4 w-4" aria-hidden="true" />
                    <Eye v-else class="h-4 w-4" aria-hidden="true" />
                  </button>
                </div>
                <p v-if="hasCollectorToken" class="mt-1 text-[11.5px] muted">
                  已配置令牌（<code class="font-mono">{{ collectorTokenMasked || '****' }}</code>），留空保存将保留原令牌，填写新值将覆盖。
                </p>
              </label>

              <label class="block">
                <span class="text-[11px] muted">上游反向 WS 地址（可选，留空仅走 HTTP 批量上报）</span>
                <input
                  v-model="relayForm.upstream"
                  type="text"
                  class="field mt-1 min-h-[44px] font-mono text-[13px]"
                  placeholder="wss://hub.example.com/onebot/small"
                />
              </label>

              <div class="flex flex-wrap gap-4 pt-1">
                <label class="inline-flex min-h-[40px] cursor-pointer items-center gap-2 text-[13px]">
                  <input
                    v-model="relayForm.enabled"
                    type="checkbox"
                    class="h-4 w-4 accent-[var(--accent)]"
                  />
                  <span>启用 QQ Relay</span>
                </label>
                <label class="inline-flex min-h-[40px] cursor-pointer items-center gap-2 text-[13px]">
                  <input
                    v-model="relayForm.auto_start"
                    type="checkbox"
                    class="h-4 w-4 accent-[var(--accent)]"
                  />
                  <span>随客户端自动启动</span>
                </label>
              </div>

              <div class="flex justify-end">
                <button type="submit" class="btn btn-primary min-h-[44px]" :disabled="saving">
                  <Save class="h-4 w-4 shrink-0" aria-hidden="true" />
                  <span>{{ saving ? '保存中…' : '保存配置' }}</span>
                </button>
              </div>
            </form>
          </div>
        </section>

        <!-- 卡片 2：微信采集 -->
        <section class="glass space-y-4 px-4 py-4">
          <div class="flex flex-wrap items-center justify-between gap-3">
            <div class="min-w-0">
              <div class="flex flex-wrap items-center gap-2">
                <Wifi class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
                <h2 class="text-[14px] font-semibold">微信采集（wx-bridge）</h2>
                <span
                  :class="
                    !wechatForm.enabled
                      ? 'badge'
                      : status.wechat.reachable
                        ? 'badge badge-ok'
                        : 'badge badge-warn'
                  "
                >
                  {{
                    !wechatForm.enabled
                      ? '未启用'
                      : status.wechat.reachable
                        ? '已连通'
                        : '未连通'
                  }}
                </span>
              </div>
              <p class="mt-1 text-[11.5px] muted">
                <template v-if="status.wechat.last_checked_at">
                  最近检测 {{ fmtTime(status.wechat.last_checked_at) }}
                </template>
                <template v-else>尚未检测本地桥连通性</template>
              </p>
            </div>

            <button
              type="button"
              class="btn min-h-[44px] shrink-0"
              :disabled="wxBusy"
              @click="onProbeWechat"
            >
              <RefreshCw
                class="h-4 w-4 shrink-0"
                :class="{ 'animate-spin': wxBusy }"
                aria-hidden="true"
              />
              <span>{{ wxBusy ? '检测中…' : '检测连通' }}</span>
            </button>
          </div>

          <form class="space-y-3" @submit.prevent="onSaveConfig">
            <label class="inline-flex min-h-[40px] cursor-pointer items-center gap-2 text-[13px]">
              <input
                v-model="wechatForm.enabled"
                type="checkbox"
                class="h-4 w-4 accent-[var(--accent)]"
              />
              <span>启用本地微信采集桥</span>
            </label>

            <div class="flex flex-col gap-2 sm:flex-row">
              <input
                v-model="wechatForm.bridge_url"
                type="url"
                class="field min-h-[44px] flex-1 font-mono text-[13px]"
                placeholder="http://127.0.0.1:9000"
                aria-label="微信采集桥地址"
              />
              <button type="submit" class="btn btn-primary min-h-[44px] shrink-0" :disabled="saving">
                <Save class="h-4 w-4 shrink-0" aria-hidden="true" />
                <span>保存配置</span>
              </button>
            </div>
          </form>

          <p
            v-if="status.wechat.last_error"
            class="rounded-xl border px-3 py-2 text-[12px]"
            style="color: var(--warn); border-color: var(--warn-line); background: var(--warn-bg)"
          >
            检测结果：{{ status.wechat.last_error }}
          </p>

          <div class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-3.5 py-2.5 text-[12px] leading-5 muted">
            当前阶段通过本机 <code class="font-mono">wx-bridge</code> 转发微信消息；面向微信 4.x 的原生采集插槽已预留接口，后续版本升级客户端即可无缝启用。
          </div>
        </section>

        <!-- 实时采集日志面板 -->
        <section class="glass px-4 py-3.5">
          <div class="flex items-center justify-between gap-2">
            <button
              type="button"
              class="inline-flex min-h-[40px] items-center gap-2 text-[13px] font-medium"
              :aria-expanded="showLogs"
              @click="toggleLogs"
            >
              <Terminal class="h-4 w-4 shrink-0 opacity-80" aria-hidden="true" />
              <span>采集运行日志（最近 80 条）</span>
              <ChevronUp v-if="showLogs" class="h-4 w-4 shrink-0 muted" aria-hidden="true" />
              <ChevronDown v-else class="h-4 w-4 shrink-0 muted" aria-hidden="true" />
            </button>
            <button
              v-if="showLogs"
              type="button"
              class="btn min-h-[38px] shrink-0"
              :disabled="logsLoading"
              @click="refreshLogs"
            >
              <RefreshCw
                class="h-3.5 w-3.5 shrink-0"
                :class="{ 'animate-spin': logsLoading }"
                aria-hidden="true"
              />
              <span>刷新日志</span>
            </button>
          </div>

          <div v-if="showLogs" class="mt-3">
            <pre
              v-if="logs.length"
              class="max-h-72 overflow-auto rounded-xl border border-[var(--line)] bg-[var(--field-bg)] p-3 font-mono text-[11.5px] leading-5 whitespace-pre-wrap break-all dim"
            >{{ logs.join('\n') }}</pre>
            <p v-else class="rounded-xl border border-[var(--line)] bg-[var(--field-bg)] px-4 py-6 text-center text-[12px] muted">
              暂无采集日志
            </p>
          </div>
        </section>
      </template>
    </template>
  </div>
</template>
