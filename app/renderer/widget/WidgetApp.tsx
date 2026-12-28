import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import antigravityIcon from '../assets/providers/antigravity.png'
import claudeIcon from '../assets/providers/claude.svg'
import clineIcon from '../assets/providers/cline.svg'
import codewhaleIcon from '../assets/providers/codewhale.svg'
import codexIcon from '../assets/providers/openai-dark.svg'
import copilotIcon from '../assets/providers/copilot-dark.svg'
import crushIcon from '../assets/providers/crush.png'
import cursorIcon from '../assets/providers/cursor-dark.svg'
import devinIcon from '../assets/providers/devin.png'
import droidIcon from '../assets/providers/droid.png'
import dshIcon from '../assets/providers/dsh.png'
import forgeIcon from '../assets/providers/forge.png'
import geminiIcon from '../assets/providers/gemini.svg'
import gooseIcon from '../assets/providers/goose.png'
import grokIcon from '../assets/providers/grok-dark.svg'
import hermesIcon from '../assets/providers/hermes.png'
import ibmBobIcon from '../assets/providers/ibm-bob.svg'
import kiloCodeIcon from '../assets/providers/kilo-code.png'
import kimiIcon from '../assets/providers/kimi.svg'
import kiroIcon from '../assets/providers/kiro.png'
import mistralVibeIcon from '../assets/providers/mistral-vibe.svg'
import muxIcon from '../assets/providers/mux.png'
import openclawIcon from '../assets/providers/openclaw.jpg'
import opencodeIcon from '../assets/providers/opencode-dark.svg'
import piIcon from '../assets/providers/pi.png'
import qwenIcon from '../assets/providers/qwen-dark.svg'
import vercelGatewayIcon from '../assets/providers/vercel-gateway.png'
import warpIcon from '../assets/providers/warp.jpg'
import zcodeIcon from '../assets/providers/zcode.jpg'
import zedIcon from '../assets/providers/zed.jpg'
import zerostackIcon from '../assets/providers/zerostack.png'
import { BUILD_DATE } from '../lib/build'
import type { LiveSession, MenubarPayload, Period, TopModel } from '../lib/types'
import { LIGHTNING_THRESHOLD_TPS, SpeedAuraCanvas, computeAuraProfile } from './SpeedAuraCanvas'

type SortMetric = 'calls' | 'tokens' | 'cost'
type MorphPhase = 'collapsed' | 'expanding-start' | 'expanded' | 'collapsing'

const PILL_W = 48
const PILL_H = 176
const PANEL_W = 400
const PANEL_H = 600

const PERIOD_OPTIONS: Array<{ value: Period; label: string }> = [
  { value: 'today', label: '今日' },
  { value: 'week', label: '近7天' },
  { value: 'month', label: '本月' },
  { value: 'all', label: '全部' },
]

const CADENCE_OPTIONS = [
  { value: 2000, label: '2s' },
  { value: 3000, label: '3s' },
  { value: 5000, label: '5s' },
  { value: 10000, label: '10s' },
]

const PROVIDER_LABELS: Record<string, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  cursor: 'Cursor',
  'cursor-agent': 'Cursor Agent',
  dsh: 'DeepSeek Harness',
  antigravity: 'Antigravity',
  copilot: 'GitHub Copilot',
  gemini: 'Gemini CLI',
  kimi: 'Kimi CLI',
  kimicode: 'Kimi Code',
  opencode: 'OpenCode',
  cline: 'Cline',
  'kilo-code': 'KiloCode',
  devin: 'Devin',
  goose: 'Goose',
  pi: 'Pi',
  droid: 'Droid',
  qwen: 'Qwen',
  warp: 'Warp',
  zcode: 'ZCode',
  zed: 'Zed',
}

const PROVIDER_ICONS: Record<string, string> = {
  antigravity: antigravityIcon,
  claude: claudeIcon,
  cline: clineIcon,
  'cline-cli': clineIcon,
  codewhale: codewhaleIcon,
  codex: codexIcon,
  copilot: copilotIcon,
  crush: crushIcon,
  cursor: cursorIcon,
  'cursor-agent': cursorIcon,
  devin: devinIcon,
  droid: droidIcon,
  dsh: dshIcon,
  forge: forgeIcon,
  gemini: geminiIcon,
  goose: gooseIcon,
  grok: grokIcon,
  grokbot: grokIcon,
  hermes: hermesIcon,
  'ibm-bob': ibmBobIcon,
  'kilo-code': kiloCodeIcon,
  kimi: kimiIcon,
  kimicode: kimiIcon,
  kiro: kiroIcon,
  'mistral-vibe': mistralVibeIcon,
  mux: muxIcon,
  openclaw: openclawIcon,
  opencode: opencodeIcon,
  pi: piIcon,
  qwen: qwenIcon,
  'vercel-gateway': vercelGatewayIcon,
  warp: warpIcon,
  zcode: zcodeIcon,
  zed: zedIcon,
  zerostack: zerostackIcon,
}

function HarnessGlyph({ provider }: { provider: string }) {
  const src = PROVIDER_ICONS[provider]
  if (src) {
    return <img className="pill-harness-img" src={src} alt={formatProviderName(provider)} />
  }
  return (
    <span style={{ fontSize: 12, fontWeight: 750, color: '#bae6fd' }}>
      {formatProviderName(provider).slice(0, 2).toUpperCase()}
    </span>
  )
}

function formatCallsCompact(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0'
  if (n >= 10_000) return `${(n / 1_000).toFixed(1)}K`
  return n.toLocaleString()
}

function formatProviderName(id: string): string {
  return PROVIDER_LABELS[id] ?? id.replace(/[-_]+/g, ' ').replace(/\b\w/g, c => c.toUpperCase())
}

function formatCost(usd: number): string {
  if (!Number.isFinite(usd) || usd <= 0) return '$0.00'
  if (usd < 0.01) return `$${usd.toFixed(4)}`
  if (usd < 100) return `$${usd.toFixed(2)}`
  return `$${usd.toFixed(1)}`
}

function formatTokens(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0'
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`
  return String(Math.round(n))
}

function formatCtxCompact(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0'
  if (n >= 1_000_000) {
    const m = n / 1_000_000
    return Math.abs(m - Math.round(m)) < 0.05 ? `${Math.round(m)}M` : `${m.toFixed(1)}M`
  }
  if (n >= 100_000) return `${Math.round(n / 1_000)}K`
  if (n >= 1_000) {
    const k = n / 1_000
    return Math.abs(k - Math.round(k)) < 0.05 ? `${Math.round(k)}K` : `${k.toFixed(1)}K`
  }
  return String(Math.round(n))
}

function modelTotalTokens(m: TopModel): number {
  return (m.inputTokens ?? 0) + (m.outputTokens ?? 0) + (m.cacheReadTokens ?? 0) + (m.cacheWriteTokens ?? 0)
}

function formatIdle(seconds: number): string {
  if (seconds <= 2) return '刚刚'
  if (seconds < 60) return `${seconds}s`
  return `${Math.floor(seconds / 60)}m`
}

const GENERATING_HOLD_SECONDS = 10
const GENERATING_DECAY_END_SECONDS = 15

function evalLiveSessionRate(
  session: LiveSession,
  nowMs: number,
): { idleSeconds: number; isGenerating: boolean; decayedTps: number } {
  const ms = Date.parse(session.lastActivityAt)
  const idleF = Number.isFinite(ms) ? Math.max(0, (nowMs - ms) / 1000) : session.idleSeconds
  const idleSeconds = Math.round(idleF)
  if (idleF >= GENERATING_DECAY_END_SECONDS) {
    return { idleSeconds, isGenerating: false, decayedTps: 0 }
  }
  const decay = idleF <= GENERATING_HOLD_SECONDS
    ? 1
    : Math.max(0, Math.min(1, (GENERATING_DECAY_END_SECONDS - idleF) / (GENERATING_DECAY_END_SECONDS - GENERATING_HOLD_SECONDS)))
  const raw = typeof session.tokensPerSecond === 'number' && Number.isFinite(session.tokensPerSecond) && session.tokensPerSecond > 0
    ? Math.round(session.tokensPerSecond * decay * 10) / 10
    : 0
  const decayedTps = raw >= 0.5 ? raw : 0
  return {
    idleSeconds,
    isGenerating: idleF <= GENERATING_HOLD_SECONDS || decayedTps >= 0.5,
    decayedTps,
  }
}

function formatTps(tps: number): string {
  if (!Number.isFinite(tps) || tps < 0.5) return '0'
  if (tps >= 100) return String(Math.round(tps))
  return tps.toFixed(1)
}

function formatTime(date: Date): string {
  return date.toTimeString().slice(0, 8)
}

export function WidgetApp() {
  const [period, setPeriod] = useState<Period>('today')
  const [sortBy, setSortBy] = useState<SortMetric>('calls')
  const [cadenceMs, setCadenceMs] = useState<number>(2000)
  const [payload, setPayload] = useState<MenubarPayload | null>(null)
  const [loading, setLoading] = useState<boolean>(true)
  const [syncing, setSyncing] = useState<boolean>(false)
  const [lastSync, setLastSync] = useState<Date | null>(null)
  const [errorMsg, setErrorMsg] = useState<string | null>(null)
  const [openingWeb, setOpeningWeb] = useState<boolean>(false)
  const [refreshingPricing, setRefreshingPricing] = useState<boolean>(false)
  const [pricingNotice, setPricingNotice] = useState<string | null>(null)
  const pricingNoticeTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const [nowMs, setNowMs] = useState<number>(() => Date.now())
  const [morphPhase, setMorphPhase] = useState<MorphPhase>('collapsed')
  const [anchor, setAnchor] = useState<{ left: number; top: number }>({ left: 0, top: 0 })
  const [appVersion, setAppVersion] = useState<string>(() => window.codeburn?.appVersion ?? '')
  const [featuredProvider, setFeaturedProvider] = useState<string | null>(null)
  const providerOrderRef = useRef<string[]>([])
  const lastActivityByProviderRef = useRef<Map<string, number>>(new Map())
  const lastSwitchAtRef = useRef<number>(0)
  const lastAutoRotateAtRef = useRef<number>(Date.now())
  const collapseEndTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const rafRef = useRef<number | null>(null)

  // Track previous ranks and call counts for live highlight / rank-up indicators.
  const prevRanksRef = useRef<Map<string, number>>(new Map())
  const prevCallsRef = useRef<Map<string, number>>(new Map())
  const prevDiffPeriodRef = useRef<Period>(period)
  const [bumpedModels, setBumpedModels] = useState<Set<string>>(new Set())
  const [rankUps, setRankUps] = useState<Set<string>>(new Set())
  const inFlightRef = useRef<boolean>(false)
  const [demoSpeedTps, setDemoSpeedTps] = useState<number | null>(null)
  const demoTimersRef = useRef<{ interval: ReturnType<typeof setInterval> | null; timeout: ReturnType<typeof setTimeout> | null }>({
    interval: null,
    timeout: null,
  })

  const clearTimers = useCallback(() => {
    if (collapseEndTimerRef.current !== null) {
      clearTimeout(collapseEndTimerRef.current)
      collapseEndTimerRef.current = null
    }
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current)
      rafRef.current = null
    }
  }, [])

  useEffect(() => {
    if (appVersion) return
    void window.codeburn?.getUpdateStatus?.().then(st => {
      if (st?.currentVersion) setAppVersion(st.currentVersion)
    }).catch(() => {})
  }, [appVersion])

  useEffect(() => {
    void window.codeburn?.widgetGetExpanded?.().then(st => {
      if (st) {
        setAnchor({ left: st.anchorLeft, top: st.anchorTop })
        setMorphPhase(st.expanded ? 'expanded' : 'collapsed')
      }
    }).catch(() => {})

    const unsubscribe = window.codeburn?.onWidgetMorph?.(st => {
      clearTimers()
      setAnchor({ left: st.anchorLeft, top: st.anchorTop })
      if (st.expanded) {
        setMorphPhase('expanded')
      } else {
        setMorphPhase(prev => {
          if (prev === 'collapsed') return 'collapsed'
          collapseEndTimerRef.current = setTimeout(() => {
            setMorphPhase('collapsed')
          }, 300)
          return 'collapsing'
        })
      }
    })

    return () => {
      unsubscribe?.()
      clearTimers()
    }
  }, [clearTimers])

  // 托盘菜单“测试速度光效”预览通道：支持全段平滑变速演示与定速测试，结束自动切回真实速度
  useEffect(() => {
    const clearDemoTimers = () => {
      if (demoTimersRef.current.interval !== null) {
        clearInterval(demoTimersRef.current.interval)
        demoTimersRef.current.interval = null
      }
      if (demoTimersRef.current.timeout !== null) {
        clearTimeout(demoTimersRef.current.timeout)
        demoTimersRef.current.timeout = null
      }
    }

    const rampKeyframes: ReadonlyArray<[number, number]> = [
      [0, 20],
      [2.2, 115],
      [4.8, 330],
      [7.0, 520],
      [9.4, 760],
      [11.4, 540],
      [13.2, 130],
      [14.6, 0],
    ]

    const sampleRamp = (elapsedSec: number): number => {
      if (elapsedSec <= rampKeyframes[0]![0]) return rampKeyframes[0]![1]
      for (let i = 1; i < rampKeyframes.length; i++) {
        const [t0, v0] = rampKeyframes[i - 1]!
        const [t1, v1] = rampKeyframes[i]!
        if (elapsedSec <= t1) {
          const frac = (elapsedSec - t0) / Math.max(0.001, t1 - t0)
          return Math.round((v0 + (v1 - v0) * frac) * 10) / 10
        }
      }
      return 0
    }

    const unsubscribe = window.codeburn?.onWidgetDemoSpeed?.(cmd => {
      clearDemoTimers()
      if (cmd.mode === 'stop') {
        setDemoSpeedTps(null)
        return
      }
      if (cmd.mode === 'constant') {
        const tps = typeof cmd.tps === 'number' && Number.isFinite(cmd.tps) ? Math.max(0, cmd.tps) : 680
        const durationMs = typeof cmd.durationMs === 'number' && cmd.durationMs > 0 ? cmd.durationMs : 12_000
        setDemoSpeedTps(tps)
        demoTimersRef.current.timeout = setTimeout(() => {
          setDemoSpeedTps(null)
          demoTimersRef.current.timeout = null
        }, durationMs)
        return
      }
      const startedAt = Date.now()
      setDemoSpeedTps(sampleRamp(0))
      demoTimersRef.current.interval = setInterval(() => {
        const elapsedSec = (Date.now() - startedAt) / 1000
        if (elapsedSec >= 15.0) {
          clearDemoTimers()
          setDemoSpeedTps(null)
          return
        }
        setDemoSpeedTps(sampleRamp(elapsedSec))
      }, 100)
    })

    return () => {
      unsubscribe?.()
      clearDemoTimers()
    }
  }, [])

  const fetchSnapshot = useCallback(async (targetPeriod: Period, background: boolean) => {
    if (inFlightRef.current) return
    inFlightRef.current = true
    setSyncing(true)
    try {
      const data = await window.codeburn.getOverview(targetPeriod, 'all', undefined, null, background, 'local')
      setPayload(data)
      setLastSync(new Date())
      setErrorMsg(null)
    } catch (err) {
      const msg = err && typeof err === 'object' && 'message' in err ? String((err as { message: unknown }).message) : String(err)
      setErrorMsg(msg || '数据获取失败')
    } finally {
      inFlightRef.current = false
      setLoading(false)
      setSyncing(false)
    }
  }, [])

  // Initial load & period change
  useEffect(() => {
    setLoading(true)
    void fetchSnapshot(period, false)
  }, [period, fetchSnapshot])

  // Periodic background refresh (pauses when window is hidden/minimized)
  useEffect(() => {
    const tick = () => {
      if (document.visibilityState === 'visible') {
        void fetchSnapshot(period, true)
      }
    }
    const timer = setInterval(tick, cadenceMs)
    const onVisibility = () => {
      if (document.visibilityState === 'visible') {
        void fetchSnapshot(period, true)
      }
    }
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [period, cadenceMs, fetchSnapshot])

  const liveSessions: LiveSession[] = useMemo(
    () => payload?.liveSessions?.sessions ?? [],
    [payload],
  )

  // Tick every second while visible and there are live sessions
  // so idleSeconds and live token speed decay smoothly even between memoized backend snapshots.
  useEffect(() => {
    if (liveSessions.length === 0) return
    setNowMs(Date.now())
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible') {
        setNowMs(Date.now())
      }
    }, 1000)
    return () => clearInterval(timer)
  }, [liveSessions.length])

  const rankedModels = useMemo(() => {
    const list = [...(payload?.current?.topModels ?? [])]
    list.sort((a, b) => {
      if (sortBy === 'tokens') return modelTotalTokens(b) - modelTotalTokens(a)
      if (sortBy === 'cost') return b.cost - a.cost
      return b.calls - a.calls
    })
    return list
  }, [payload, sortBy])

  // Detect rank ups & call count increases (only within the same period)
  useEffect(() => {
    if (rankedModels.length === 0) return

    const periodChanged = prevDiffPeriodRef.current !== period
    prevDiffPeriodRef.current = period

    const nextRanks = new Map<string, number>()
    const nextCalls = new Map<string, number>()
    const newlyBumped = new Set<string>()
    const newlyUp = new Set<string>()

    rankedModels.forEach((m, idx) => {
      const rank = idx + 1
      nextRanks.set(m.name, rank)
      nextCalls.set(m.name, m.calls)

      if (!periodChanged) {
        const oldRank = prevRanksRef.current.get(m.name)
        const oldCalls = prevCallsRef.current.get(m.name)
        if (oldCalls !== undefined && m.calls > oldCalls) {
          newlyBumped.add(m.name)
        }
        if (oldRank !== undefined && rank < oldRank) {
          newlyUp.add(m.name)
        }
      }
    })

    prevRanksRef.current = nextRanks
    prevCallsRef.current = nextCalls

    if (periodChanged) {
      setBumpedModels(new Set())
      setRankUps(new Set())
      return
    }

    if (newlyBumped.size > 0 || newlyUp.size > 0) {
      setBumpedModels(newlyBumped)
      setRankUps(newlyUp)
      const t = setTimeout(() => {
        setBumpedModels(new Set())
        setRankUps(new Set())
      }, 1500)
      return () => clearTimeout(t)
    }
  }, [rankedModels, period])

  const maxMetricValue = useMemo(() => {
    if (rankedModels.length === 0) return 1
    const vals = rankedModels.map(m =>
      sortBy === 'tokens' ? modelTotalTokens(m) : sortBy === 'cost' ? m.cost : m.calls,
    )
    return Math.max(1e-6, ...vals)
  }, [rankedModels, sortBy])

  const totalMetricValue = useMemo(() => {
    return rankedModels.reduce((acc, m) => {
      if (sortBy === 'tokens') return acc + modelTotalTokens(m)
      if (sortBy === 'cost') return acc + m.cost
      return acc + m.calls
    }, 0)
  }, [rankedModels, sortBy])

  const handleOpenWeb = async () => {
    if (openingWeb) return
    setOpeningWeb(true)
    setErrorMsg(null)
    try {
      await window.codeburn?.widgetOpenWebDashboard?.()
    } catch (err) {
      const msg = err && typeof err === 'object' && 'message' in err ? String((err as { message: unknown }).message) : String(err)
      setErrorMsg(msg || '无法打开 Web 完整页面')
    } finally {
      setOpeningWeb(false)
    }
  }

  const showPricingNotice = useCallback((msg: string) => {
    setPricingNotice(msg)
    if (pricingNoticeTimerRef.current !== null) clearTimeout(pricingNoticeTimerRef.current)
    pricingNoticeTimerRef.current = setTimeout(() => {
      setPricingNotice(null)
      pricingNoticeTimerRef.current = null
    }, 6000)
  }, [])

  const handleRefreshPricing = useCallback(async () => {
    if (refreshingPricing || !window.codeburn?.refreshPricing) return
    setRefreshingPricing(true)
    setErrorMsg(null)
    showPricingNotice('正在联网更新模型价格…')
    try {
      const res = await window.codeburn.refreshPricing()
      if (!res.ok) {
        setErrorMsg(res.error || '更新模型价格失败')
        setPricingNotice(null)
      } else {
        const total = (res.primaryCount ?? 0) + (res.fallbackCount ?? 0)
        const src = res.sources?.length ? res.sources.join('/') : 'online'
        showPricingNotice(`价格已更新 · ${total} 模型 (${src})`)
        await fetchSnapshot(period, false)
      }
    } catch (err) {
      const msg = err && typeof err === 'object' && 'message' in err ? String((err as { message: unknown }).message) : String(err)
      setErrorMsg(msg || '更新模型价格失败')
      setPricingNotice(null)
    } finally {
      setRefreshingPricing(false)
    }
  }, [refreshingPricing, period, fetchSnapshot, showPricingNotice])

  useEffect(() => {
    const unsub = window.codeburn?.onPricingRefreshed?.(res => {
      if (!res.ok) {
        setErrorMsg(res.error || '更新模型价格失败')
        return
      }
      const total = (res.primaryCount ?? 0) + (res.fallbackCount ?? 0)
      const src = res.sources?.length ? res.sources.join('/') : 'online'
      setErrorMsg(null)
      showPricingNotice(`价格已更新 · ${total} 模型 (${src})`)
      void fetchSnapshot(period, false)
    })
    return () => {
      unsub?.()
      if (pricingNoticeTimerRef.current !== null) clearTimeout(pricingNoticeTimerRef.current)
    }
  }, [period, fetchSnapshot, showPricingNotice])

  const totalCost = payload?.current?.cost ?? 0
  const totalCalls = payload?.current?.calls ?? 0
  const totalTokens =
    (payload?.current?.inputTokens ?? 0) +
    (payload?.current?.outputTokens ?? 0) +
    (payload?.current?.cacheReadTokens ?? 0) +
    (payload?.current?.cacheWriteTokens ?? 0)
  const isHydrating = payload?.hydration && !payload.hydration.complete
  const { generatingCount, liveTotalTps } = useMemo(() => {
    let genCount = 0
    let sessionSum = 0
    for (const s of liveSessions) {
      const ev = evalLiveSessionRate(s, nowMs)
      if (ev.isGenerating) genCount += 1
      sessionSum += ev.decayedTps
    }
    const total = sessionSum >= 0.5 ? Math.round(sessionSum * 10) / 10 : 0
    return { generatingCount: genCount, liveTotalTps: total }
  }, [liveSessions, nowMs])

  const isDemoSpeed = demoSpeedTps !== null
  const effectiveTps = demoSpeedTps !== null ? demoSpeedTps : liveTotalTps
  // 当有任务刚启动写作但暂未测出 tok/s 时，仅给流光背景提供温和启动基线，绝不把虚假数字展示到界面
  const auraTps = effectiveTps >= 0.5 ? effectiveTps : (generatingCount > 0 ? 16 : 0)
  const auraProfile = useMemo(() => computeAuraProfile(auraTps), [auraTps])
  const isLightningOverdrive = effectiveTps >= LIGHTNING_THRESHOLD_TPS
  const auraCssVars = useMemo(() => {
    const [pr, pg, pb] = auraProfile.primaryRgb
    const [sr, sg, sb] = auraProfile.secondaryRgb
    const borderAlpha = 0.28 + auraProfile.intensity * 0.52
    const glowAlpha = auraProfile.intensity * 0.65
    return {
      '--aura-primary': auraProfile.primaryColor,
      '--aura-secondary': auraProfile.secondaryColor,
      '--aura-border': `rgba(${pr}, ${pg}, ${pb}, ${borderAlpha.toFixed(3)})`,
      '--aura-glow': `rgba(${pr}, ${pg}, ${pb}, ${glowAlpha.toFixed(3)})`,
      '--aura-glow-2': `rgba(${sr}, ${sg}, ${sb}, ${(glowAlpha * 0.72).toFixed(3)})`,
      '--aura-badge-bg': `rgba(${pr}, ${pg}, ${pb}, ${(0.14 + auraProfile.intensity * 0.16).toFixed(3)})`,
      '--aura-pulse-dur': `${(1.85 - auraProfile.intensity * 1.25).toFixed(2)}s`,
    } as React.CSSProperties
  }, [auraProfile])

  // 保持 3D 圆柱物理槽位顺序稳定，避免新活动到达导致相邻图标互换座位
  const activeProviders = useMemo(() => {
    const present = new Set<string>()
    for (const s of liveSessions) present.add(s.provider)
    const list = providerOrderRef.current.filter(p => present.has(p))
    for (const s of liveSessions) {
      if (!list.includes(s.provider)) {
        list.push(s.provider)
      }
    }
    providerOrderRef.current = list
    return list
  }, [liveSessions])

  // 活动优先切换：仅当某 Harness 触发新请求或新启动时立即切换（2 秒防抖冷却），并重置自动轮播倒计时
  useEffect(() => {
    if (activeProviders.length === 0) {
      lastActivityByProviderRef.current.clear()
      setFeaturedProvider(null)
      return
    }

    const latestByProvider = new Map<string, number>()
    for (const s of liveSessions) {
      const ms = Date.parse(s.lastActivityAt)
      if (!Number.isFinite(ms)) continue
      const prev = latestByProvider.get(s.provider) ?? 0
      if (ms > prev) latestByProvider.set(s.provider, ms)
    }

    let triggeredProvider: string | null = null
    let triggeredMs = -1
    for (const [provider, ms] of latestByProvider) {
      const prevMs = lastActivityByProviderRef.current.get(provider)
      if (prevMs === undefined || ms > prevMs) {
        if (ms > triggeredMs) {
          triggeredMs = ms
          triggeredProvider = provider
        }
      }
    }
    lastActivityByProviderRef.current = latestByProvider

    setFeaturedProvider(current => {
      if (!current || !activeProviders.includes(current)) {
        const now = Date.now()
        lastSwitchAtRef.current = now
        lastAutoRotateAtRef.current = now
        return triggeredProvider ?? activeProviders[0]!
      }
      if (triggeredProvider) {
        const now = Date.now()
        if (triggeredProvider === current) {
          lastAutoRotateAtRef.current = now
          return current
        }
        if (now - lastSwitchAtRef.current >= 2000) {
          lastSwitchAtRef.current = now
          lastAutoRotateAtRef.current = now
          return triggeredProvider
        }
      }
      return current
    })
  }, [activeProviders, liveSessions])

  // 自动轮播：胶囊收起且存在多个活跃 Harness 时，空闲 4.2 秒平滑向前 3D 滚动展示
  useEffect(() => {
    if (activeProviders.length <= 1 || morphPhase !== 'collapsed') return
    const timer = setInterval(() => {
      const now = Date.now()
      if (now - lastAutoRotateAtRef.current < 4200) return
      lastAutoRotateAtRef.current = now
      setFeaturedProvider(current => {
        const curIdx = current ? Math.max(0, activeProviders.indexOf(current)) : 0
        return activeProviders[(curIdx + 1) % activeProviders.length] ?? current
      })
    }, 400)
    return () => clearInterval(timer)
  }, [activeProviders, morphPhase])

  const carouselIdx = featuredProvider ? Math.max(0, activeProviders.indexOf(featuredProvider)) : 0

  const isPanelTarget = morphPhase === 'expanded'
  const cardStyle: React.CSSProperties = isPanelTarget
    ? { ...auraCssVars, left: 0, top: 0, width: PANEL_W, height: PANEL_H, borderRadius: 14, backgroundColor: 'rgba(8, 14, 28, 0.64)' }
    : { ...auraCssVars, left: anchor.left, top: anchor.top, width: PILL_W, height: PILL_H, borderRadius: 24, backgroundColor: 'rgba(8, 14, 28, 0.80)' }

  const morphClass =
    morphPhase === 'expanded'
      ? 'morph-card animate-expand'
      : morphPhase === 'collapsing'
        ? 'morph-card animate-collapse'
        : 'morph-card'

  const showPill = morphPhase === 'collapsed' || morphPhase === 'collapsing'
  const showPanel = morphPhase !== 'collapsed'
  const pillVisible = morphPhase === 'collapsed' || morphPhase === 'collapsing'

  return (
    <div className="morph-viewport">
      <div
        className={morphClass}
        data-active-aura={auraTps >= 0.5 ? 'true' : 'false'}
        data-lightning={isLightningOverdrive ? 'true' : 'false'}
        style={cardStyle}
        onContextMenu={e => e.preventDefault()}
      >
        {showPill && (
          <div
            className={`morph-layer-pill${morphPhase === 'collapsing' ? ' revealing' : ''}`}
            style={{
              opacity: pillVisible ? 1 : 0,
              pointerEvents: pillVisible ? 'auto' : 'none',
            }}
          >
            <div
              className="pill-shell"
              title={
                effectiveTps > 0
                  ? `${isDemoSpeed ? '[光效演示] ' : ''}全 Agent 实时生成总速 ${formatTps(effectiveTps)} tok/s（${auraProfile.stageLabel}）· 悬停展开 CodeBurn Live 面板`
                  : '悬停展开 CodeBurn Live 面板'
              }
            >
              <div className={`pill-orb${generatingCount > 0 || effectiveTps > 0 ? ' active' : ''}${isLightningOverdrive ? ' lightning' : ''}`}>
                <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.8" strokeLinecap="round" strokeLinejoin="round">
                  {generatingCount > 0 || effectiveTps > 0 ? (
                    <path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z" />
                  ) : (
                    <path d="M20 6 9 17l-5-5" />
                  )}
                </svg>
              </div>

              <div
                className="pill-harness-stage"
                title={
                  activeProviders.length > 0
                    ? activeProviders.map(formatProviderName).join(' · ')
                    : '暂无活跃 Harness'
                }
              >
                {activeProviders.length === 0 ? (
                  <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="rgba(165, 184, 212, 0.72)" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                    <circle cx="12" cy="12" r="9" />
                    <path d="M12 7v5l3 2" />
                  </svg>
                ) : (
                  activeProviders.map((provider, idx) => {
                    const total = activeProviders.length
                    // 3D 轨道环绕景深（卡片始终正对用户，不做 Y 轴旋转）：仅通过近大远小缩放与低层级压暗区分层次
                    let transform = 'translate3d(0px, 0px, 0px) scale(1)'
                    let opacity = 1
                    let zIndex = 4
                    let filter = 'brightness(1)'

                    if (total === 2) {
                      const offset = (idx - carouselIdx + total) % total
                      if (offset === 0) {
                        transform = 'translate3d(-2px, 0px, 0px) scale(1)'
                        opacity = 1
                        zIndex = 4
                        filter = 'brightness(1)'
                      } else {
                        transform = 'translate3d(8.8px, -1.6px, 0px) scale(0.66)'
                        opacity = 0.82
                        zIndex = 2
                        filter = 'brightness(0.58)'
                      }
                    } else if (total >= 3) {
                      let rel = ((idx - carouselIdx) % total + total) % total
                      if (rel >= total / 2) rel -= total
                      const theta = (rel / total) * Math.PI * 2
                      const sinT = Math.sin(theta)
                      const cosT = Math.cos(theta)
                      const depth = (cosT + 1) * 0.5
                      const back = 1 - depth
                      const dx = sinT * 11.6
                      const dy = -1.6 * back
                      const scale = 0.66 + 0.34 * depth
                      transform = `translate3d(${dx.toFixed(2)}px, ${dy.toFixed(2)}px, 0px) scale(${scale.toFixed(3)})`
                      opacity = total === 3
                        ? 0.62 + 0.38 * Math.pow(depth, 0.7)
                        : 0.28 + 0.72 * Math.pow(depth, 0.85)
                      zIndex = Math.round(depth * 10) + 1
                      const brightness = 1 - Math.pow(back, 0.85) * 0.50
                      filter = `brightness(${brightness.toFixed(2)})`
                    }

                    return (
                      <div
                        key={provider}
                        className="pill-harness-stack-item"
                        style={{ transform, opacity, zIndex, filter }}
                      >
                        <HarnessGlyph provider={provider} />
                      </div>
                    )
                  })
                )}
              </div>

              <div className="pill-metrics">
                <div className="pill-metric-row">
                  <span className="pill-metric-val">{formatCost(totalCost)}</span>
                  <span className="pill-metric-sub">今日</span>
                </div>

                <div className="pill-metric-row">
                  <span className="pill-metric-val">{formatTokens(totalTokens)}</span>
                  <span className="pill-metric-sub">Tok</span>
                </div>

                {effectiveTps >= 0.5 ? (
                  <div
                    className={`pill-metric-row pill-speed-row${isLightningOverdrive ? ' lightning' : ''}`}
                    title={`${isDemoSpeed ? '[光效演示] ' : ''}全 Agent 实时生成总速 ${formatTps(effectiveTps)} tok/s（含输出与思考）· 今日总请求 ${totalCalls.toLocaleString()} 次`}
                  >
                    <span className="pill-metric-val pill-speed-val">
                      {formatTps(effectiveTps)}
                    </span>
                    <span className="pill-metric-sub pill-speed-sub">{isDemoSpeed ? '演示' : 'tok/s'}</span>
                  </div>
                ) : (
                  <div className="pill-metric-row" title={`今日总请求 ${totalCalls.toLocaleString()} 次`}>
                    <span className="pill-metric-val">{formatCallsCompact(totalCalls)}</span>
                    <span className="pill-metric-sub">请求</span>
                  </div>
                )}
              </div>
            </div>
          </div>
        )}

        {showPanel && (
          <div
            className={`morph-layer-panel${isPanelTarget ? '' : ' hiding'}`}
            style={{
              opacity: isPanelTarget ? 1 : 0,
              pointerEvents: isPanelTarget ? 'auto' : 'none',
            }}
          >
            <div className="widget-shell">
      {/* Frameless draggable titlebar */}
      <header className="widget-titlebar">
        <div className="widget-brand">
          <span className="widget-logo">C</span>
          <span className="widget-title">CodeBurn Live</span>
          {appVersion && (
            <span
              className="widget-version"
              title={BUILD_DATE ? `客户端版本 v${appVersion} · 构建于 ${BUILD_DATE}` : `客户端版本 v${appVersion}`}
            >
              v{appVersion}
            </span>
          )}
        </div>
        <div className="titlebar-right">
          {effectiveTps >= 0.5 && (
            <span
              className={`speed-pill${isLightningOverdrive ? ' lightning' : ''}`}
              title={`${isDemoSpeed ? '[光效演示模式] ' : ''}当前全部活跃 Agent 实时生成总速（含输出与思考 Token）· ${generatingCount} 个活跃生成任务 · ${auraProfile.stageLabel}${isLightningOverdrive ? '（已触发 500+ 最高层裂纹闪电）' : ''}`}
            >
              <span className="speed-bolt" aria-hidden="true">⚡</span>
              <span>{formatTps(effectiveTps)}</span>
              <span className="speed-unit">tok/s</span>
              {isDemoSpeed && <span className="speed-demo-tag">演示</span>}
            </span>
          )}
          <span className="live-pill">
            <span className={`live-dot${syncing ? ' syncing' : ''}`} />
            {isHydrating ? '索引中' : syncing ? '同步中' : '实时'}
          </span>
        </div>
      </header>

      {/* Summary & controls */}
      <div className="summary-bar">
        <div className="summary-metrics">
          <span className="summary-cost">{formatCost(totalCost)}</span>
          <span className="summary-calls">
            {totalCalls.toLocaleString()} 次调用 · {formatTokens(totalTokens)} tok
          </span>
        </div>

        <div className="summary-controls">
          <select
            className="glass-select"
            value={period}
            onFocus={() => void window.codeburn?.widgetSetHoldOpen?.(true)}
            onBlur={() => void window.codeburn?.widgetSetHoldOpen?.(false)}
            onChange={e => setPeriod(e.target.value as Period)}
            aria-label="统计周期"
          >
            {PERIOD_OPTIONS.map(opt => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>

          <select
            className="glass-select"
            value={cadenceMs}
            onFocus={() => void window.codeburn?.widgetSetHoldOpen?.(true)}
            onBlur={() => void window.codeburn?.widgetSetHoldOpen?.(false)}
            onChange={e => setCadenceMs(Number(e.target.value))}
            aria-label="刷新间隔"
            title="自动刷新频率"
          >
            {CADENCE_OPTIONS.map(opt => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>

          <button
            type="button"
            className={`refresh-btn price-refresh-btn${refreshingPricing ? ' busy' : ''}`}
            title={refreshingPricing ? '正在联网更新模型价格…' : '在线更新最新模型价格 (LiteLLM / models.dev / OpenRouter / genai-prices)'}
            disabled={refreshingPricing}
            onClick={() => void handleRefreshPricing()}
          >
            $
          </button>

          <button
            type="button"
            className="refresh-btn"
            title="立即刷新"
            onClick={() => void fetchSnapshot(period, false)}
          >
            ↻
          </button>
        </div>
      </div>

      {/* Scrollable content */}
      <main className="widget-body">
        {/* Active Harnesses */}
        <section>
          <div className="section-head">
            <span className="section-title">
              ⚡ 正在执行的 Harness
              <span className="count-badge">{liveSessions.length}</span>
            </span>
          </div>

          {liveSessions.length === 0 ? (
            <div className="empty-card">
              {loading ? '正在扫描本地会话…' : '当前暂无活跃任务（最近 10 分钟内无写入）'}
            </div>
          ) : (
            <div className="harness-list">
              {liveSessions.map(session => {
                const { idleSeconds, isGenerating, decayedTps } = evalLiveSessionRate(session, nowMs)
                const ctxPct =
                  session.contextTokens != null && session.contextWindow != null && session.contextWindow > 0
                    ? Math.min(100, Math.round((session.contextTokens / session.contextWindow) * 100))
                    : null

                return (
                  <div
                    key={`${session.provider}:${session.id}`}
                    className={`harness-card${isGenerating ? ' generating' : ''}`}
                  >
                    <div className="harness-top">
                      <div className="harness-name-wrap">
                        <span className="harness-name">{formatProviderName(session.provider)}</span>
                        {session.model && (
                          <span className="model-chip" title={session.model}>
                            {session.model}
                          </span>
                        )}
                        {session.subagentCount && session.subagentCount > 0 && (
                          <span
                            className="subagent-chip"
                            title={
                              session.subagentModels?.length
                                ? `Subagent 模型: ${session.subagentModels.join(', ')}`
                                : `包含 ${session.subagentCount} 个活跃 Subagent`
                            }
                          >
                            Subagent ×{session.subagentCount}
                          </span>
                        )}
                      </div>
                      <span className={`status-tag ${isGenerating ? 'running' : 'waiting'}`}>
                        {isGenerating
                          ? (decayedTps >= 0.5
                            ? `● 生成中 · ${formatTps(decayedTps)} t/s`
                            : `● 生成中 · ${formatIdle(idleSeconds)}`)
                          : `○ 等待 · ${formatIdle(idleSeconds)}`}
                      </span>
                    </div>

                    <div className="harness-meta">
                      <span className="harness-project" title={`${session.project}${session.branch ? ` · ${session.branch}` : ''}`}>
                        {session.project || '未知项目'}
                        {session.branch ? ` · ${session.branch}` : ''}
                      </span>

                      {ctxPct !== null && (
                        <span className={`ctx-wrap${ctxPct >= 85 ? ' high' : ''}`} title={`上下文 ${formatTokens(session.contextTokens ?? 0)} / ${formatTokens(session.contextWindow ?? 0)} (${ctxPct}%)`}>
                          <span className="ctx-ratio">
                            Ctx {formatCtxCompact(session.contextTokens ?? 0)}/{formatCtxCompact(session.contextWindow ?? 0)}
                          </span>
                          <span className="ctx-bar">
                            <span className="ctx-fill" style={{ width: `${ctxPct}%` }} />
                          </span>
                          <span>{ctxPct}%</span>
                        </span>
                      )}
                    </div>
                  </div>
                )
              })}
            </div>
          )}
        </section>

        {/* Model Call Ranking */}
        <section>
          <div className="section-head">
            <span className="section-title">
              🏆 模型调用量排名
              <span className="count-badge">{rankedModels.length}</span>
            </span>

            <div className="sort-pills">
              <button
                type="button"
                className={`sort-pill${sortBy === 'calls' ? ' active' : ''}`}
                onClick={() => setSortBy('calls')}
              >
                次数
              </button>
              <button
                type="button"
                className={`sort-pill${sortBy === 'tokens' ? ' active' : ''}`}
                onClick={() => setSortBy('tokens')}
              >
                Token
              </button>
              <button
                type="button"
                className={`sort-pill${sortBy === 'cost' ? ' active' : ''}`}
                onClick={() => setSortBy('cost')}
              >
                花费
              </button>
            </div>
          </div>

          {rankedModels.length === 0 ? (
            <div className="empty-card">
              {loading ? '正在加载模型统计…' : '当前周期暂无模型调用记录'}
            </div>
          ) : (
            <div className="model-list">
              {rankedModels.map((model, index) => {
                const rank = index + 1
                const tokens = modelTotalTokens(model)
                const val = sortBy === 'tokens' ? tokens : sortBy === 'cost' ? model.cost : model.calls
                const barWidth = Math.max(4, Math.round((val / maxMetricValue) * 100))
                const sharePct = totalMetricValue > 0 ? ((val / totalMetricValue) * 100).toFixed(1) : '0.0'
                const isBumped = bumpedModels.has(model.name)
                const isRankUp = rankUps.has(model.name)

                const primaryLabel =
                  sortBy === 'tokens'
                    ? `${formatTokens(tokens)} tok`
                    : sortBy === 'cost'
                      ? formatCost(model.cost)
                      : `${model.calls.toLocaleString()} 次`

                return (
                  <div key={model.name} className={`model-row${isBumped ? ' bumped' : ''}`}>
                    <div className="model-row-top">
                      <div className="model-rank-name">
                        <span className={`rank-num${rank <= 3 ? ` top${rank}` : ''}`}>{rank}</span>
                        <span className="model-name" title={model.name}>
                          {model.name}
                        </span>
                        {isRankUp && <span className="rank-up">▲</span>}
                      </div>
                      <span className="model-primary-val">{primaryLabel}</span>
                    </div>

                    <div className="model-bar-track">
                      <div className="model-bar-fill" style={{ width: `${barWidth}%` }} />
                    </div>

                    <div className="model-row-sub">
                      <span>占比 {sharePct}%</span>
                      <span>
                        {model.calls.toLocaleString()} 次 · {formatTokens(tokens)} tok · {formatCost(model.cost)}
                      </span>
                    </div>
                  </div>
                )
              })}
            </div>
          )}
        </section>
      </main>

      {/* Footer with "查看完整数据" */}
      <footer className="widget-footer">
        <span className={`footer-status${errorMsg ? ' error' : ''}`} title={errorMsg ?? pricingNotice ?? undefined}>
          {errorMsg
            ? errorMsg
            : pricingNotice
              ? pricingNotice
              : lastSync
                ? `上次同步 ${formatTime(lastSync)}`
                : '准备就绪'}
        </span>

        <button
          type="button"
          className="open-web-btn"
          disabled={openingWeb}
          onClick={handleOpenWeb}
        >
          {openingWeb ? '正在启动 Web…' : '查看完整数据 ↗'}
        </button>
      </footer>
            </div>
          </div>
        )}
        <SpeedAuraCanvas
          tokensPerSecond={auraTps}
          borderRadius={isPanelTarget ? 14 : 24}
        />
      </div>
    </div>
  )
}
