import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'

import {
  approvePairing,
  fetchDevices,
  fetchPricingStatus,
  PERIODS,
  refreshPricingCatalog,
  shareStatus,
  startShare,
  stopShare,
  type DeviceUsage,
  type Payload,
  type Period,
} from '@/lib/api'
import { cn, fmtNum, fmtTokens, formatSessionCount, usd } from '@/lib/utils'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { MetricCard } from '@/components/MetricCard'
import { BarList, type BarItem } from '@/components/BarList'
import { DataTable } from '@/components/DataTable'
import { GranularUsageChart, DeviceUsageChart, type Unit } from '@/components/UsageChart'
import { DeviceSearchModal } from '@/components/DeviceSearchModal'
import { ContextExplorer } from '@/components/ContextExplorer'
import { WorkflowPanel, hasWorkflowContent } from '@/components/WorkflowPanel'
import { Punchcard } from '@/components/Punchcard'

const n = (v: number | undefined): number => v ?? 0

function Panel({
  title,
  action,
  children,
}: {
  title: string
  action?: ReactNode
  children: ReactNode
}) {
  return (
    <Card className="px-5 py-4">
      <div className="mb-3.5 flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-[11px] font-semibold uppercase tracking-[0.12em] text-heading">{title}</h2>
        {action}
      </div>
      {children}
    </Card>
  )
}

function SideLink({ active, onClick, children }: { active: boolean; onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        'flex items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-[13.5px] transition-colors max-md:min-h-9',
        active ? 'bg-interactive-secondary font-medium text-foreground' : 'font-light text-muted-foreground hover:text-foreground',
      )}
    >
      <span className={cn('h-1.5 w-1.5 shrink-0 rounded-full', active ? 'bg-primary' : 'bg-transparent')} />
      <span className="truncate">{children}</span>
    </button>
  )
}

function Switch({ on }: { on: boolean }) {
  return (
    <span
      className={cn(
        'relative inline-flex h-4 w-7 shrink-0 items-center rounded-full transition-colors',
        on ? 'bg-primary' : 'bg-interactive-secondary ring-1 ring-inset ring-border',
      )}
    >
      <span className={cn('inline-block h-3 w-3 transform rounded-full bg-card shadow-sm transition-transform', on ? 'translate-x-3.5' : 'translate-x-0.5')} />
    </span>
  )
}

function Stat({ label: lbl, value }: { label: string; value: string }) {
  return (
    <div className="flex items-center justify-between text-sm">
      <span className="text-tertiary-foreground">{lbl}</span>
      <span className="tabular-nums text-foreground">{value}</span>
    </div>
  )
}

function IndexingNotice({ payload }: { payload?: Payload }) {
  const hydration = payload?.hydration
  if (!hydration || hydration.complete) return null
  return (
    <div role="status" className="mb-3 border-l-2 border-primary px-2.5 py-1 text-[12px] text-muted-foreground">
      正在索引历史数据 · 已索引 {Math.min(hydration.indexedFiles, hydration.totalFiles)}/{hydration.totalFiles} 个文件 · 下方汇总覆盖当前已索引部分
    </div>
  )
}

type ModelSortOption = 'cost-desc' | 'speed-desc' | 'tokens-desc' | 'in-desc' | 'out-desc' | 'cache-desc' | 'calls-desc' | 'savings-desc' | 'name-asc'
type ProjectSortOption = 'cost-desc' | 'tokens-desc' | 'sessions-desc' | 'avg-desc' | 'name-asc'
type SessionSortOption = 'speed-desc' | 'speed-asc' | 'cost-desc' | 'tokens-desc' | 'out-desc' | 'time-desc'

function formatDurationSec(ms?: number): string {
  if (!ms || ms <= 0) return '—'
  const sec = ms / 1000
  if (sec < 60) return `${sec.toFixed(1)}s`
  const min = Math.floor(sec / 60)
  const rem = Math.round(sec % 60)
  return `${min}m ${rem}s`
}

function formatSessionTime(iso?: string): string {
  if (!iso) return '—'
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return iso.split('T')[0] ?? '—'
  const pad = (v: number) => String(v).padStart(2, '0')
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`
}

const ACTIVITY_LABELS_ZH: Record<string, string> = {
  coding: '代码编写',
  exploration: '代码探索',
  debugging: '问题调试',
  conversation: '常规对话',
  delegation: '子任务委派',
  planning: '方案规划',
  'feature dev': '功能开发',
  feature: '功能开发',
  refactoring: '代码重构',
  testing: '测试验证',
  git: 'Git 操作',
  'build/deploy': '构建部署',
  brainstorming: '头脑风暴',
  general: '综合任务',
}

function formatActivityName(name: string): string {
  return ACTIVITY_LABELS_ZH[name.toLowerCase()] ?? name
}

function DeviceView({ payload, isRemote, unit }: { payload?: Payload; isRemote: boolean; unit: Unit }) {
  const c = payload?.current
  const [modelSort, setModelSort] = useState<ModelSortOption>('cost-desc')
  const [projectSort, setProjectSort] = useState<ProjectSortOption>('cost-desc')
  const [sessionSort, setSessionSort] = useState<SessionSortOption>('speed-desc')
  const [sessionSearch, setSessionSearch] = useState('')
  const [sessionProviderFilter, setSessionProviderFilter] = useState('all')
  const [showAllSessions, setShowAllSessions] = useState(false)
  const [showDetailedTokens, setShowDetailedTokens] = useState(true)
  const [includeCache, setIncludeCache] = useState(true)

  const cacheWrite = c?.cacheWriteTokens ?? 0
  const cacheRead = c?.cacheReadTokens ?? 0
  const totalGrossTokens = (c?.inputTokens ?? 0) + (c?.outputTokens ?? 0) + cacheRead + cacheWrite
  const totalNetTokens = (c?.inputTokens ?? 0) + (c?.outputTokens ?? 0)

  const { toolBars, toolBarsTotal } = useMemo(() => {
    if (!c) return { toolBars: [] as BarItem[], toolBarsTotal: 0 }
    const details = (c.providerDetails ?? []).filter((p) => p.hasUsage || p.cost > 0 || p.calls > 0)
    if (details.length > 0) {
      if (unit === 'tokens') {
        const items = details
          .map((p) => {
            const tok = (p.inputTokens ?? 0) + (p.outputTokens ?? 0) + (includeCache ? (p.cacheReadTokens ?? 0) : 0)
            return { name: p.label, value: tok, display: fmtTokens(tok) }
          })
          .filter((i) => i.value > 0)
          .sort((a, b) => b.value - a.value)
        if (items.length > 0) {
          return { toolBars: items, toolBarsTotal: items.reduce((s, i) => s + i.value, 0) }
        }
      }
      const totalCost = details.reduce((s, p) => s + p.cost, 0)
      if (totalCost > 0) {
        const items = details
          .filter((p) => p.cost > 0 || p.calls > 0)
          .sort((a, b) => b.cost - a.cost || b.calls - a.calls)
          .map((p) => ({
            name: p.label,
            value: p.cost > 0 ? p.cost : 0,
            display: p.cost > 0 ? usd(p.cost) : `${fmtNum(p.calls)} 次`,
          }))
        return { toolBars: items, toolBarsTotal: totalCost }
      }
      // 纯免费 / 本地模型（花费全为 0）时按调用次数展示，避免误空白
      const items = details
        .filter((p) => p.calls > 0)
        .sort((a, b) => b.calls - a.calls)
        .map((p) => ({ name: p.label, value: p.calls, display: `${fmtNum(p.calls)} 次` }))
      return { toolBars: items, toolBarsTotal: items.reduce((s, i) => s + i.value, 0) }
    }

    const items = Object.entries(c.providers)
      .filter(([, v]) => v > 0)
      .sort((a, b) => b[1] - a[1])
      .map(([k, v]) => ({ name: k, value: v, display: usd(v) }))
    return { toolBars: items, toolBarsTotal: c.cost }
  }, [c, unit, includeCache])

  const { activityBars, activityBarsTotal } = useMemo(() => {
    if (!c) return { activityBars: [] as BarItem[], activityBarsTotal: 0 }
    const active = c.topActivities.filter((a) => a.cost > 0 || a.turns > 0)
    const totalCost = active.reduce((s, a) => s + a.cost, 0)
    if (totalCost > 0) {
      const items = active
        .filter((a) => a.cost > 0)
        .map((a) => ({ name: formatActivityName(a.name), value: a.cost, display: usd(a.cost) }))
      return { activityBars: items, activityBarsTotal: totalCost }
    }
    const items = active
      .filter((a) => a.turns > 0)
      .sort((a, b) => b.turns - a.turns)
      .map((a) => ({ name: formatActivityName(a.name), value: a.turns, display: `${fmtNum(a.turns)} 轮` }))
    return { activityBars: items, activityBarsTotal: items.reduce((s, i) => s + i.value, 0) }
  }, [c])

  const workflowPanel = c && hasWorkflowContent(c) ? (
    <Panel title="工作流分析">
      <WorkflowPanel current={c} />
    </Panel>
  ) : null
  const timeline = payload?.history.timeline

  // Models processed with token details & sorting
  const processedModels = useMemo(() => {
    if (!c?.topModels) return []
    const list = [...c.topModels].filter((m) => m.cost > 0 || ((m.inputTokens ?? 0) + (m.outputTokens ?? 0) + (m.cacheReadTokens ?? 0)) > 0)
    list.sort((a, b) => {
      const aIn = a.inputTokens ?? 0
      const aOut = a.outputTokens ?? 0
      const aRead = a.cacheReadTokens ?? 0
      const aWrite = a.cacheWriteTokens ?? 0
      const aGross = aIn + aOut + aRead + aWrite
      const aNet = aIn + aOut
      const aTok = includeCache ? aGross : aNet
      const aCache = aRead + aWrite

      const bIn = b.inputTokens ?? 0
      const bOut = b.outputTokens ?? 0
      const bRead = b.cacheReadTokens ?? 0
      const bWrite = b.cacheWriteTokens ?? 0
      const bGross = bIn + bOut + bRead + bWrite
      const bNet = bIn + bOut
      const bTok = includeCache ? bGross : bNet
      const bCache = bRead + bWrite

      switch (modelSort) {
        case 'cost-desc':
          return b.cost - a.cost
        case 'speed-desc':
          return (b.tokensPerSecond ?? -1) - (a.tokensPerSecond ?? -1)
        case 'tokens-desc':
          return bTok - aTok
        case 'in-desc':
          return bIn - aIn
        case 'out-desc':
          return bOut - aOut
        case 'cache-desc':
          return bCache - aCache
        case 'calls-desc':
          return b.calls - a.calls
        case 'savings-desc':
          return (b.savingsUSD ?? 0) - (a.savingsUSD ?? 0)
        case 'name-asc':
          return a.name.localeCompare(b.name, 'zh-CN')
        default:
          return b.cost - a.cost
      }
    })
    return list
  }, [c?.topModels, modelSort, includeCache])

  // Projects processed with token calculations & sorting
  const processedProjects = useMemo(() => {
    if (!c?.topProjects) return []
    const list = c.topProjects.map((p) => {
      const inTok = p.inputTokens ?? (p.sessionDetails?.reduce((sum, s) => sum + (s.inputTokens ?? 0), 0) ?? 0)
      const outTok = p.outputTokens ?? (p.sessionDetails?.reduce((sum, s) => sum + (s.outputTokens ?? 0), 0) ?? 0)
      const readTok = p.cacheReadTokens ?? (p.sessionDetails?.reduce((sum, s) => sum + (s.cacheReadTokens ?? 0), 0) ?? 0)
      const writeTok = p.cacheWriteTokens ?? (p.sessionDetails?.reduce((sum, s) => sum + (s.cacheWriteTokens ?? 0), 0) ?? 0)
      const grossTok = inTok + outTok + readTok + writeTok
      const netTok = inTok + outTok
      const totalTok = includeCache ? grossTok : netTok
      return {
        ...p,
        computedInTok: inTok,
        computedOutTok: outTok,
        computedReadTok: readTok,
        computedWriteTok: writeTok,
        computedGrossTok: grossTok,
        computedNetTok: netTok,
        computedTotalTok: totalTok,
      }
    })

    list.sort((a, b) => {
      switch (projectSort) {
        case 'cost-desc':
          return b.cost - a.cost
        case 'tokens-desc':
          return b.computedTotalTok - a.computedTotalTok
        case 'sessions-desc':
          return b.sessions - a.sessions
        case 'avg-desc':
          return (b.avgCostPerSession ?? 0) - (a.avgCostPerSession ?? 0)
        case 'name-asc':
          return a.name.localeCompare(b.name, 'zh-CN')
        default:
          return b.cost - a.cost
      }
    })
    return list
  }, [c?.topProjects, projectSort, includeCache])

  const sessionProviders = useMemo(() => {
    const set = new Set<string>()
    for (const s of c?.sessionItems ?? []) {
      if (s.provider) set.add(s.provider)
    }
    return [...set].sort((a, b) => a.localeCompare(b, 'zh-CN'))
  }, [c?.sessionItems])

  const processedSessions = useMemo(() => {
    const raw = c?.sessionItems ?? []
    const q = sessionSearch.trim().toLowerCase()
    const filtered = raw.filter((s) => {
      if (sessionProviderFilter !== 'all' && s.provider !== sessionProviderFilter) return false
      if (!q) return true
      return (
        (s.title || '').toLowerCase().includes(q)
        || (s.sessionId || '').toLowerCase().includes(q)
        || (s.project || '').toLowerCase().includes(q)
        || (s.provider || '').toLowerCase().includes(q)
        || s.models.some((m) => m.toLowerCase().includes(q))
      )
    })

    const mapped = filtered.map((s) => {
      const grossTok = (s.inputTokens ?? 0) + (s.outputTokens ?? 0) + (s.cacheReadTokens ?? 0) + (s.cacheWriteTokens ?? 0)
      const netTok = (s.inputTokens ?? 0) + (s.outputTokens ?? 0)
      const displayTok = includeCache ? grossTok : netTok
      return { ...s, grossTok, netTok, displayTok }
    })

    mapped.sort((a, b) => {
      switch (sessionSort) {
        case 'speed-desc': {
          const aTps = a.tokensPerSecond ?? -1
          const bTps = b.tokensPerSecond ?? -1
          if (bTps !== aTps) return bTps - aTps
          return b.cost - a.cost
        }
        case 'speed-asc': {
          const aTps = a.tokensPerSecond ?? Number.POSITIVE_INFINITY
          const bTps = b.tokensPerSecond ?? Number.POSITIVE_INFINITY
          if (aTps !== bTps) return aTps - bTps
          return b.cost - a.cost
        }
        case 'cost-desc':
          return b.cost - a.cost
        case 'tokens-desc':
          return b.displayTok - a.displayTok
        case 'out-desc':
          return (b.outputTokens ?? 0) - (a.outputTokens ?? 0)
        case 'time-desc':
        default:
          return (b.startedAt || '').localeCompare(a.startedAt || '')
      }
    })
    return mapped
  }, [c?.sessionItems, sessionSearch, sessionProviderFilter, sessionSort, includeCache])

  const overallActiveTps = useMemo(() => {
    let dur = 0
    let gen = 0
    for (const s of processedSessions) {
      if (s.activeDurationMs && s.activeDurationMs > 0 && s.activeGeneratedTokens && s.activeGeneratedTokens > 0) {
        dur += s.activeDurationMs
        gen += s.activeGeneratedTokens
      }
    }
    return dur > 0 && gen > 0 ? gen / (dur / 1000) : null
  }, [processedSessions])

  return (
    <>
      <Card className="mb-3 overflow-hidden">
        <div className="flex items-end justify-between px-5 pt-4">
          <div>
            <div className="text-xs text-tertiary-foreground">
              {c ? `${fmtNum(c.calls)} 次调用 · ${formatSessionCount(c.sessions, c.sessionCountBasis)} · 缓存命中率 ${(c.cacheHitPercent || 0).toFixed(1)}%` : ' '}
            </div>
            <div className="mt-1 font-display text-4xl tracking-tight tabular-nums text-primary">
              {c ? (unit === 'tokens' ? fmtTokens(includeCache ? totalGrossTokens : totalNetTokens) : usd(c.cost)) : <Skeleton className="h-10 w-36" />}
            </div>
          </div>
        </div>
        <div className="mt-3 h-64 px-2 pb-2">
          {!payload ? <Skeleton className="mx-3 mb-3 h-[228px]" /> : (
            <GranularUsageChart daily={payload.history.daily} timeline={payload.history.timeline} unit={unit} />
          )}
        </div>
      </Card>

      <div className="mb-3 grid grid-cols-2 gap-3 sm:grid-cols-4">
        {c ? (
          <>
            <MetricCard label="总消费" value={usd(c.cost)} accent />
            <MetricCard
              label={includeCache ? "总 Token (含缓存)" : "净 Token (不含缓存)"}
              value={fmtTokens(includeCache ? totalGrossTokens : totalNetTokens)}
              sub={`输入 ${fmtTokens(c.inputTokens)} / 缓存读 ${fmtTokens(cacheRead)} / 输出 ${fmtTokens(c.outputTokens)}`}
            />
            <MetricCard label="调用次数" value={fmtNum(c.calls)} />
            <MetricCard label="会话数" value={formatSessionCount(c.sessions, c.sessionCountBasis)} />
            <MetricCard label="缓存命中率" value={`${(c.cacheHitPercent || 0).toFixed(1)}%`} />
            <MetricCard label="缓存写入 Token" value={fmtTokens(cacheWrite)} />
            <MetricCard label="缓存读取 Token" value={fmtTokens(cacheRead)} />
            <MetricCard label="单次命中率" value={c.oneShotRate == null ? '—' : `${Math.round(c.oneShotRate * 100)}%`} />
          </>
        ) : (
          Array.from({ length: 8 }).map((_, i) => <Skeleton key={i} className="h-20" />)
        )}
      </div>

      <div className="mb-3 grid gap-3 lg:grid-cols-2">
        <Panel title="按工具统计">
          <BarList items={toolBars} total={toolBarsTotal} emptyText="当前时间段内暂无工具用量记录" />
        </Panel>

        <Panel
          title="热门模型"
          action={
            <div className="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                onClick={() => setIncludeCache(!includeCache)}
                className={cn(
                  'rounded border px-1.5 py-0.5 text-[10px] font-medium transition-colors',
                  includeCache
                    ? 'border-primary/50 bg-primary/10 text-primary'
                    : 'border-border bg-card text-tertiary-foreground hover:text-foreground'
                )}
                title={includeCache ? '当前：总 Token 包含缓存读取与写入。点击切换为仅新鲜输入输出' : '当前：仅输入+输出。点击切换为包含缓存'}
              >
                {includeCache ? '✓ 含缓存命中' : '不含缓存'}
              </button>
              <button
                type="button"
                onClick={() => setShowDetailedTokens(!showDetailedTokens)}
                className="rounded border border-border px-1.5 py-0.5 text-[10px] text-tertiary-foreground transition-colors hover:text-foreground"
                title="切换是否显示 Token 明细列"
              >
                {showDetailedTokens ? '精简列' : '完整Token列'}
              </button>
              <select
                value={modelSort}
                onChange={(e) => setModelSort(e.target.value as ModelSortOption)}
                className="rounded border border-border bg-card px-1.5 py-0.5 text-[11px] text-foreground focus:border-primary focus:outline-none"
              >
                <option value="cost-desc">排序: 花费最高</option>
                <option value="speed-desc">排序: 速度最快 (Tok/s)</option>
                <option value="tokens-desc">排序: 总Token最多{includeCache ? '(含缓存)' : ''}</option>
                <option value="in-desc">排序: 输入Token最多</option>
                <option value="out-desc">排序: 输出Token最多</option>
                <option value="cache-desc">排序: 缓存Token最多</option>
                <option value="calls-desc">排序: 调用次数最多</option>
                <option value="savings-desc">排序: 节省金额最多</option>
                <option value="name-asc">排序: 模型名称</option>
              </select>
            </div>
          }
        >
          <DataTable
            columns={[
              { key: 'name', label: '模型' },
              { key: 'cost', label: '花费', num: true },
              { key: 'tps', label: '速度', num: true },
              { key: 'tokens', label: includeCache ? '总 Token (含缓存)' : '净 Token', num: true },
              ...(showDetailedTokens
                ? [
                    { key: 'inOut', label: '输入 / 输出', num: true },
                    { key: 'cache', label: '缓存(读/写)', num: true },
                  ]
                : []),
              { key: 'calls', label: '调用', num: true },
              { key: 'savings', label: '节省', num: true },
            ]}
            rows={processedModels.slice(0, 10).map((m) => {
              const inTok = m.inputTokens ?? 0
              const outTok = m.outputTokens ?? 0
              const cRead = m.cacheReadTokens ?? 0
              const cWrite = m.cacheWriteTokens ?? 0
              const grossTok = inTok + outTok + cRead + cWrite
              const netTok = inTok + outTok
              const displayTok = includeCache ? grossTok : netTok
              return {
                name: m.name,
                cost: usd(m.cost),
                _raw_cost: m.cost,
                tps: m.tokensPerSecond != null ? (
                  <span
                    className="font-medium text-chart-2"
                    title={`有效生成: ${fmtNum(m.activeGeneratedTokens ?? 0)} Token\n模型活跃耗时: ${formatDurationSec(m.activeDurationMs)}\n平均有效速度: ${m.tokensPerSecond.toFixed(1)} tok/s`}
                  >
                    {m.tokensPerSecond.toFixed(1)} <span className="text-[10px] font-normal text-tertiary-foreground">tok/s</span>
                  </span>
                ) : '—',
                _raw_tps: m.tokensPerSecond ?? -1,
                tokens: (
                  <div
                    className="flex flex-col items-end leading-tight"
                    title={`【${m.name}】Token 明细:\n• 处理总量(含缓存): ${fmtNum(grossTok)}\n• 缓存命中读取: ${fmtNum(cRead)}\n• 缓存写入创建: ${fmtNum(cWrite)}\n• 新鲜输入: ${fmtNum(inTok)}\n• 模型输出: ${fmtNum(outTok)}`}
                  >
                    <span className="font-medium text-foreground">{fmtTokens(displayTok)}</span>
                    {includeCache && cRead > 0 && (
                      <span className="text-[10px] text-chart-2 font-normal">
                        含读 {fmtTokens(cRead)}
                      </span>
                    )}
                  </div>
                ),
                _raw_tokens: displayTok,
                inOut: (inTok > 0 || outTok > 0) ? (
                  <span className="text-[11px]" title={`输入: ${fmtNum(inTok)} / 输出: ${fmtNum(outTok)}`}>
                    <span className="text-foreground">{fmtTokens(inTok)}</span>
                    <span className="text-tertiary-foreground"> / </span>
                    <span className="text-foreground">{fmtTokens(outTok)}</span>
                  </span>
                ) : '—',
                _raw_inOut: inTok + outTok,
                cache: (cRead > 0 || cWrite > 0) ? (
                  <span className="text-[11px]" title={`缓存读(命中): ${fmtNum(cRead)} / 缓存写: ${fmtNum(cWrite)}`}>
                    <span className="text-chart-2 font-medium">{fmtTokens(cRead)}</span>
                    <span className="text-tertiary-foreground"> / </span>
                    <span className="text-chart-4">{fmtTokens(cWrite)}</span>
                  </span>
                ) : '—',
                _raw_cache: cRead + cWrite,
                calls: fmtNum(m.calls),
                _raw_calls: m.calls,
                savings: usd(m.savingsUSD),
                _raw_savings: m.savingsUSD,
              }
            })}
          />
          {(c?.unpricedModels ?? []).length > 0 && (() => {
            const unpriced = c!.unpricedModels!
            const tokens = unpriced.reduce((s, m) => s + m.tokens, 0)
            const headline = unpriced.length === 1
              ? `1 个模型按 $0 计算 · ${fmtTokens(tokens)} Token — 费用未知而非零: ${unpriced[0].model}`
              : `${unpriced.length} 个模型按 $0 计算 · ${fmtTokens(tokens)} Token — 费用未知而非零`
            return (
              <div className="mt-3 border-t border-border pt-3 text-xs text-tertiary-foreground">
                {headline}
                <span className="text-tertiary-foreground/80">
                  {' '}(可通过 <code>codeburn model-alias</code> / <code>price-override</code> 设置定价)
                </span>
              </div>
            )
          })()}
        </Panel>
      </div>

      <div className={cn('mb-3 grid gap-3', workflowPanel && 'lg:grid-cols-2')}>
        <Panel title="模型效率">
          <DataTable
            columns={[
              { key: 'name', label: '模型' },
              { key: 'costPerEdit', label: '单次编辑成本', num: true },
              { key: 'oneShot', label: '单次命中率', num: true },
            ]}
            emptyText="当前时间段内暂无代码编辑轮次"
            rows={(c?.modelEfficiency ?? []).slice(0, 10).map((m) => ({
              name: m.name,
              costPerEdit: usd(m.costPerEdit),
              _raw_costPerEdit: m.costPerEdit,
              oneShot: `${Math.round(m.oneShotRate)}%`,
              _raw_oneShot: m.oneShotRate,
            }))}
          />
        </Panel>
        {workflowPanel}
      </div>

      {timeline && (
        <div className="mb-3">
          <Panel title="支出热力图">
            <Punchcard timeline={timeline} />
          </Panel>
        </div>
      )}

      <div className="mb-3 grid gap-3 lg:grid-cols-2">
        <Panel
          title="热门项目"
          action={
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                onClick={() => setIncludeCache(!includeCache)}
                className={cn(
                  'rounded border px-1.5 py-0.5 text-[10px] font-medium transition-colors',
                  includeCache
                    ? 'border-primary/50 bg-primary/10 text-primary'
                    : 'border-border bg-card text-tertiary-foreground hover:text-foreground'
                )}
                title={includeCache ? '当前包含缓存' : '当前不含缓存'}
              >
                {includeCache ? '含缓存' : '净Token'}
              </button>
              <select
                value={projectSort}
                onChange={(e) => setProjectSort(e.target.value as ProjectSortOption)}
                className="rounded border border-border bg-card px-1.5 py-0.5 text-[11px] text-foreground focus:border-primary focus:outline-none"
              >
                <option value="cost-desc">排序: 消费最高</option>
                <option value="tokens-desc">排序: Token 最多{includeCache ? '(含缓存)' : ''}</option>
                <option value="sessions-desc">排序: 会话数最多</option>
                <option value="avg-desc">排序: 单次均费最高</option>
                <option value="name-asc">排序: 项目名称</option>
              </select>
            </div>
          }
        >
          {isRemote ? (
            <p className="py-6 text-center text-sm text-tertiary-foreground">
              项目与会话明细保存在远端设备上，仅汇总总额进行共享。
            </p>
          ) : (
            <DataTable
              columns={[
                { key: 'name', label: '项目' },
                { key: 'cost', label: '花费', num: true },
                { key: 'tokens', label: includeCache ? '总 Token (含缓存)' : '净 Token', num: true },
                { key: 'sessions', label: '会话数', num: true },
                { key: 'avgCost', label: '均费/会话', num: true },
              ]}
              rows={processedProjects.slice(0, 10).map((p) => {
                const displayTok = includeCache ? p.computedGrossTok : p.computedNetTok
                return {
                  name: p.name,
                  cost: usd(p.cost),
                  _raw_cost: p.cost,
                  tokens: (
                    <div
                      className="flex flex-col items-end leading-tight"
                      title={`【${p.name}】Token 明细:\n• 处理总量(含缓存): ${fmtNum(p.computedGrossTok)}\n• 缓存命中读取: ${fmtNum(p.computedReadTok)}\n• 缓存写入创建: ${fmtNum(p.computedWriteTok)}\n• 新鲜输入: ${fmtNum(p.computedInTok)}\n• 模型输出: ${fmtNum(p.computedOutTok)}`}
                    >
                      <span className="font-medium text-foreground">{fmtTokens(displayTok)}</span>
                      {includeCache && p.computedReadTok > 0 && (
                        <span className="text-[10px] text-chart-2 font-normal">
                          含读 {fmtTokens(p.computedReadTok)}
                        </span>
                      )}
                    </div>
                  ),
                  _raw_tokens: displayTok,
                  sessions: formatSessionCount(p.sessions, p.sessionCountBasis),
                  _raw_sessions: p.sessions,
                  avgCost: p.sessionCountBasis === 'identity' && p.avgCostPerSession != null ? usd(p.avgCostPerSession) : '—',
                  _raw_avgCost: p.avgCostPerSession ?? 0,
                }
              })}
            />
          )}
        </Panel>

        <Panel title="按活动类型">
          <BarList items={activityBars} total={activityBarsTotal} emptyText="当前时间段内暂无活动分类记录" />
        </Panel>
      </div>

      {!isRemote && (
        <div className="mb-3">
          <Panel
            title={
              overallActiveTps != null
                ? `会话明细与 Token 速度 · 共 ${processedSessions.length} 个会话 · 均速 ${overallActiveTps.toFixed(1)} tok/s`
                : `会话明细与 Token 速度 · 共 ${processedSessions.length} 个会话`
            }
            action={
              <div className="flex flex-wrap items-center gap-1.5">
                <input
                  type="text"
                  value={sessionSearch}
                  onChange={(e) => setSessionSearch(e.target.value)}
                  placeholder="搜索会话标题 / ID / 项目 / 模型..."
                  className="w-44 rounded border border-border bg-card px-2 py-0.5 text-[11px] text-foreground placeholder:text-tertiary-foreground focus:border-primary focus:outline-none sm:w-56"
                />
                {sessionProviders.length > 1 && (
                  <select
                    value={sessionProviderFilter}
                    onChange={(e) => setSessionProviderFilter(e.target.value)}
                    className="rounded border border-border bg-card px-1.5 py-0.5 text-[11px] text-foreground focus:border-primary focus:outline-none"
                  >
                    <option value="all">全部工具</option>
                    {sessionProviders.map((prov) => (
                      <option key={prov} value={prov}>{prov}</option>
                    ))}
                  </select>
                )}
                <select
                  value={sessionSort}
                  onChange={(e) => setSessionSort(e.target.value as SessionSortOption)}
                  className="rounded border border-border bg-card px-1.5 py-0.5 text-[11px] text-foreground focus:border-primary focus:outline-none"
                >
                  <option value="speed-desc">排序: 速度最快 (Tok/s ↓)</option>
                  <option value="speed-asc">排序: 速度最慢 (Tok/s ↑)</option>
                  <option value="cost-desc">排序: 花费最高</option>
                  <option value="tokens-desc">排序: 总 Token 最多{includeCache ? '(含缓存)' : ''}</option>
                  <option value="out-desc">排序: 输出 Token 最多</option>
                  <option value="time-desc">排序: 时间最新</option>
                </select>
              </div>
            }
          >
            <DataTable
              columns={[
                { key: 'session', label: '会话 / 时间' },
                { key: 'providerProject', label: '工具 / 项目' },
                { key: 'model', label: '模型' },
                { key: 'tps', label: '生成速度 (Tok/s)', num: true },
                { key: 'cost', label: '花费', num: true },
                { key: 'tokens', label: includeCache ? '总 Token (含缓存)' : '净 Token', num: true },
                { key: 'outTok', label: '输出 Token', num: true },
                { key: 'calls', label: '调用', num: true },
              ]}
              rows={(showAllSessions ? processedSessions : processedSessions.slice(0, 20)).map((s) => {
                const shortId = s.sessionId ? s.sessionId.slice(0, 8) : '—'
                const displayTitle = s.title?.trim() ? s.title.trim() : `会话 ${shortId}`
                const primaryModel = s.models[0] ?? '—'
                const extraModels = s.models.length > 1 ? ` +${s.models.length - 1}` : ''
                const basisLabel = s.tpsBasis === 'exact'
                  ? '精确测量（已剔除工具等待与空闲停顿）'
                  : '端到端流式时间戳估算（已剔除工具执行与轮间空闲）'
                return {
                  session: (
                    <div
                      className="flex max-w-[260px] flex-col leading-tight sm:max-w-[340px]"
                      title={`标题/首问: ${displayTitle}\n会话 ID: ${s.sessionId || '未知'}\n开始时间: ${s.startedAt || '未知'}`}
                    >
                      <span className="truncate font-medium text-foreground">{displayTitle}</span>
                      <span className="mt-0.5 text-[10px] text-tertiary-foreground">
                        {formatSessionTime(s.startedAt)} · <code className="text-[10px]">{shortId}</code>
                      </span>
                    </div>
                  ),
                  _raw_session: s.startedAt || '',
                  providerProject: (
                    <div className="flex flex-col leading-tight" title={`工具: ${s.provider}\n项目: ${s.project}`}>
                      <span className="text-xs font-medium text-foreground">{s.project || '—'}</span>
                      <span className="text-[10px] text-tertiary-foreground">{s.provider}</span>
                    </div>
                  ),
                  _raw_providerProject: `${s.provider} ${s.project}`,
                  model: (
                    <span className="text-xs text-foreground" title={s.models.join(', ')}>
                      {primaryModel}
                      {extraModels && <span className="text-[10px] text-tertiary-foreground">{extraModels}</span>}
                    </span>
                  ),
                  _raw_model: primaryModel,
                  tps: s.tokensPerSecond != null ? (
                    <div
                      className="flex flex-col items-end leading-tight"
                      title={`【生成速度明细】\n• 速度: ${s.tokensPerSecond.toFixed(1)} tok/s\n• 有效生成(含思考): ${fmtNum(s.activeGeneratedTokens ?? 0)} Token\n• 模型活跃耗时: ${formatDurationSec(s.activeDurationMs)}\n• 测算口径: ${basisLabel}`}
                    >
                      <span className={cn('font-semibold tabular-nums', s.tpsBasis === 'exact' ? 'text-chart-2' : 'text-foreground')}>
                        {s.tpsBasis === 'estimated' ? '~' : ''}{s.tokensPerSecond.toFixed(1)}
                        <span className="ml-0.5 text-[10px] font-normal text-tertiary-foreground">tok/s</span>
                      </span>
                      <span className="text-[10px] text-tertiary-foreground">
                        {s.tpsBasis === 'exact' ? '精确' : '估算'} · {formatDurationSec(s.activeDurationMs)}
                      </span>
                    </div>
                  ) : (
                    <span className="text-tertiary-foreground" title="该会话缺少流式/步骤时间戳或无有效生成 Token">—</span>
                  ),
                  _raw_tps: s.tokensPerSecond ?? -1,
                  cost: usd(s.cost),
                  _raw_cost: s.cost,
                  tokens: (
                    <div
                      className="flex flex-col items-end leading-tight"
                      title={`处理总量(含缓存): ${fmtNum(s.grossTok)}\n缓存读取: ${fmtNum(s.cacheReadTokens)}\n缓存写入: ${fmtNum(s.cacheWriteTokens)}\n新鲜输入: ${fmtNum(s.inputTokens)}\n模型输出: ${fmtNum(s.outputTokens)}`}
                    >
                      <span className="font-medium text-foreground">{fmtTokens(s.displayTok)}</span>
                      {includeCache && s.cacheReadTokens > 0 && (
                        <span className="text-[10px] font-normal text-chart-2">含读 {fmtTokens(s.cacheReadTokens)}</span>
                      )}
                    </div>
                  ),
                  _raw_tokens: s.displayTok,
                  outTok: fmtTokens(s.outputTokens),
                  _raw_outTok: s.outputTokens,
                  calls: fmtNum(s.calls),
                  _raw_calls: s.calls,
                }
              })}
            />
            {processedSessions.length > 20 && (
              <div className="mt-3 flex items-center justify-between border-t border-border pt-2.5 text-xs text-tertiary-foreground">
                <span>
                  当前显示 {showAllSessions ? processedSessions.length : Math.min(20, processedSessions.length)} / {processedSessions.length} 个会话
                </span>
                <button
                  type="button"
                  onClick={() => setShowAllSessions(!showAllSessions)}
                  className="rounded border border-border px-2.5 py-1 text-xs text-foreground transition-colors hover:border-primary hover:text-primary"
                >
                  {showAllSessions ? '收起至前 20 条' : `展开全部 (${processedSessions.length} 条)`}
                </button>
              </div>
            )}
          </Panel>
        </div>
      )}

      <div className="mb-3 grid gap-3 lg:grid-cols-2">
        <Panel title="子智能体 (Subagents)">
          <DataTable
            columns={[
              { key: 'name', label: '子智能体' },
              { key: 'calls', label: '调用', num: true },
              { key: 'cost', label: '花费', num: true },
            ]}
            emptyText="当前时间段内未调用子智能体"
            rows={(c?.subagents ?? []).slice(0, 10).map((s) => ({
              name: s.name,
              calls: fmtNum(s.calls),
              _raw_calls: s.calls,
              cost: usd(s.cost),
              _raw_cost: s.cost,
            }))}
          />
        </Panel>
        <Panel title="技能 (Skills)">
          <DataTable
            columns={[
              { key: 'name', label: '技能' },
              { key: 'turns', label: '轮数', num: true },
              { key: 'cost', label: '花费', num: true },
            ]}
            emptyText="当前时间段内未触发技能 (Skills)"
            rows={(c?.skills ?? []).slice(0, 10).map((s) => ({
              name: s.name,
              turns: fmtNum(s.turns),
              _raw_turns: s.turns,
              cost: usd(s.cost),
              _raw_cost: s.cost,
            }))}
          />
        </Panel>
      </div>

      <div className="mb-3 grid gap-3 lg:grid-cols-2">
        <Panel title="MCP 服务">
          <DataTable
            columns={[
              { key: 'name', label: '服务' },
              { key: 'calls', label: '调用次数', num: true },
            ]}
            emptyText="当前时间段内未调用 MCP 服务"
            rows={(c?.mcpServers ?? []).slice(0, 10).map((m) => ({
              name: m.name,
              calls: fmtNum(m.calls),
              _raw_calls: m.calls,
            }))}
          />
        </Panel>
        <Panel title="节省与损耗分析">
          {c ? (
            <div className="flex flex-col gap-3 py-1">
              <Stat label="本地模型节省金额" value={usd(c.localModelSavings?.totalUSD)} />
              <Stat
                label={`重试成本${c.retryTax?.retries ? ` (共 ${fmtNum(c.retryTax.retries)} 次重试)` : ''}`}
                value={usd(c.retryTax?.totalUSD)}
              />
              <Stat label="路由损耗 (潜在节省)" value={usd(c.routingWaste?.totalSavingsUSD)} />
            </div>
          ) : (
            <Skeleton className="h-20" />
          )}
        </Panel>
      </div>

      <Panel title="工具调用列表">
        <DataTable
          columns={[
            { key: 'name', label: '工具组件' },
            { key: 'calls', label: '调用次数', num: true },
          ]}
          emptyText="当前时间段内暂无工具调用记录"
          rows={(c?.tools ?? []).slice(0, 20).map((t) => ({
            name: t.name,
            calls: fmtNum(t.calls),
            _raw_calls: t.calls,
          }))}
        />
      </Panel>
    </>
  )
}

function CombinedView({ devices, unit }: { devices: DeviceUsage[]; unit: Unit }) {
  const [includeCache, setIncludeCache] = useState(true)

  const rows = devices.map((d) => {
    const c = d.payload?.current
    const inTok = n(c?.inputTokens)
    const outTok = n(c?.outputTokens)
    const cacheRead = n(c?.cacheReadTokens)
    const cacheWrite = n(c?.cacheWriteTokens)
    const grossTok = inTok + outTok + cacheRead + cacheWrite
    const netTok = inTok + outTok
    const tokens = includeCache ? grossTok : netTok
    return {
      name: d.name,
      local: d.local,
      cost: n(c?.cost),
      tokens,
      grossTok,
      netTok,
      inTok,
      outTok,
      cacheRead,
      cacheWrite,
      calls: n(c?.calls),
      sessions: n(c?.sessions),
      error: d.error,
    }
  })
  const total = rows.reduce(
    (a, r) => ({
      cost: a.cost + r.cost,
      tokens: a.tokens + r.tokens,
      inTok: a.inTok + r.inTok,
      outTok: a.outTok + r.outTok,
      cacheRead: a.cacheRead + r.cacheRead,
      cacheWrite: a.cacheWrite + r.cacheWrite,
      calls: a.calls + r.calls,
      sessions: a.sessions + r.sessions
    }),
    { cost: 0, tokens: 0, inTok: 0, outTok: 0, cacheRead: 0, cacheWrite: 0, calls: 0, sessions: 0 },
  )
  const reachable = devices.filter((d) => d.payload).length

  const providers = new Map<string, number>()
  const models = new Map<string, number>()
  const activities = new Map<string, number>()
  for (const d of devices) {
    const c = d.payload?.current
    if (!c) continue
    for (const [k, v] of Object.entries(c.providers)) providers.set(k, (providers.get(k) ?? 0) + v)
    for (const m of c.topModels) models.set(m.name, (models.get(m.name) ?? 0) + m.cost)
    for (const a of c.topActivities) activities.set(a.name, (activities.get(a.name) ?? 0) + a.cost)
  }
  const toolBars: BarItem[] = [...providers.entries()]
    .filter(([, v]) => v > 0)
    .sort((a, b) => b[1] - a[1])
    .map(([k, v]) => ({ name: k, value: v, display: usd(v) }))
  const modelBars: BarItem[] = [...models.entries()]
    .filter(([, v]) => v > 0)
    .sort((a, b) => b[1] - a[1])
    .slice(0, 8)
    .map(([k, v]) => ({ name: k, value: v, display: usd(v) }))
  const taskBars: BarItem[] = [...activities.entries()]
    .filter(([, v]) => v > 0)
    .sort((a, b) => b[1] - a[1])
    .map(([k, v]) => ({ name: formatActivityName(k), value: v, display: usd(v) }))

  return (
    <>
      <Card className="mb-3 overflow-hidden">
        <div className="flex items-end justify-between px-5 pt-4">
          <div>
            <div className="text-xs text-tertiary-foreground">{`${reachable} 台设备 · ${fmtNum(total.calls)} 次调用`}</div>
            <div className="mt-1 font-display text-4xl tracking-tight tabular-nums text-primary">
              {unit === 'tokens' ? fmtTokens(total.tokens) : usd(total.cost)}
            </div>
          </div>
        </div>
        <div className="mt-3 h-64 px-2 pb-2">
          <DeviceUsageChart devices={devices} unit={unit} />
        </div>
      </Card>

      <div className="mb-3 grid grid-cols-2 gap-3 sm:grid-cols-4">
        <MetricCard label="总消费" value={usd(total.cost)} accent />
        <MetricCard
          label={includeCache ? "总 Token (含缓存)" : "净 Token (不含缓存)"}
          value={fmtTokens(total.tokens)}
          sub={`输入 ${fmtTokens(total.inTok)} / 缓存读 ${fmtTokens(total.cacheRead)} / 输出 ${fmtTokens(total.outTok)}`}
        />
        <MetricCard label="调用总数" value={fmtNum(total.calls)} />
        <MetricCard label="会话总数" value={fmtNum(total.sessions)} />
        <MetricCard label="缓存写入" value={fmtTokens(total.cacheWrite)} />
        <MetricCard label="缓存读取" value={fmtTokens(total.cacheRead)} />
        <MetricCard label="在线设备数" value={String(reachable)} />
      </div>

      <Panel
        title="按设备明细"
        action={
          <button
            type="button"
            onClick={() => setIncludeCache(!includeCache)}
            className={cn(
              'rounded border px-1.5 py-0.5 text-[10px] font-medium transition-colors',
              includeCache
                ? 'border-primary/50 bg-primary/10 text-primary'
                : 'border-border bg-card text-tertiary-foreground hover:text-foreground'
            )}
            title={includeCache ? '当前包含缓存' : '当前不含缓存'}
          >
            {includeCache ? '含缓存' : '净Token'}
          </button>
        }
      >
        <DataTable
          columns={[
            { key: 'device', label: '设备名称' },
            { key: 'cost', label: '消费金额', num: true },
            { key: 'tokens', label: includeCache ? '总 Token (含缓存)' : '净 Token', num: true },
            { key: 'inOut', label: '输入 / 输出', num: true },
            { key: 'cache', label: '缓存(读/写)', num: true },
            { key: 'calls', label: '调用次数', num: true },
            { key: 'sessions', label: '会话数', num: true },
          ]}
          rows={rows.map((r) => ({
            device: r.name + (r.local ? ' · 本机' : ''),
            cost: r.error ? <span className="text-tertiary-foreground">无法连接</span> : usd(r.cost),
            _raw_cost: r.cost,
            tokens: r.error ? '—' : (
              <div className="flex flex-col items-end leading-tight">
                <span className="font-medium text-foreground">{fmtTokens(r.tokens)}</span>
                {includeCache && r.cacheRead > 0 && (
                  <span className="text-[10px] text-chart-2 font-normal">
                    含读 {fmtTokens(r.cacheRead)}
                  </span>
                )}
              </div>
            ),
            _raw_tokens: r.tokens,
            inOut: r.error ? '—' : `${fmtTokens(r.inTok)} / ${fmtTokens(r.outTok)}`,
            _raw_inOut: r.inTok + r.outTok,
            cache: r.error ? '—' : `${fmtTokens(r.cacheRead)} / ${fmtTokens(r.cacheWrite)}`,
            _raw_cache: r.cacheRead + r.cacheWrite,
            calls: r.error ? '—' : fmtNum(r.calls),
            _raw_calls: r.calls,
            sessions: r.error ? '—' : fmtNum(r.sessions),
            _raw_sessions: r.sessions,
          }))}
        />
      </Panel>

      <div className="mt-3 grid gap-3 lg:grid-cols-2">
        <Panel title="按任务类型 (全部设备)">
          <BarList items={taskBars} total={total.cost} />
        </Panel>
        <Panel title="按工具统计 (全部设备)">
          <BarList items={toolBars} total={total.cost} />
        </Panel>
      </div>

      <div className="mt-3">
        <Panel title="热门模型 (全部设备)">
          <BarList items={modelBars} total={total.cost} />
        </Panel>
      </div>
    </>
  )
}

function ThemeToggle() {
  const [dark, setDark] = useState(() => document.documentElement.classList.contains('dark'))
  const toggle = () => {
    const next = !dark
    setDark(next)
    document.documentElement.classList.toggle('dark', next)
    try {
      localStorage.setItem('codeburn-theme', next ? 'dark' : 'light')
    } catch {
      // ignore
    }
  }
  return (
    <button
      type="button"
      onClick={toggle}
      aria-label={dark ? '切换为亮色模式' : '切换为深色模式'}
      title={dark ? '切换为亮色模式' : '切换为深色模式'}
      className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md border border-border bg-card text-tertiary-foreground transition-colors hover:bg-interactive-secondary hover:text-foreground max-md:h-9 max-md:w-9 max-md:shrink-0"
    >
      {dark ? (
        <svg viewBox="0 0 16 16" width="15" height="15" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
          <path d="M14 8.53A6 6 0 1 1 7.47 2 4.67 4.67 0 0 0 14 8.53Z" />
        </svg>
      ) : (
        <svg viewBox="0 0 16 16" width="15" height="15" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
          <circle cx="8" cy="8" r="3.1" />
          <path d="M8 1.8v1.7M8 12.5v1.7M1.8 8h1.7M12.5 8h1.7M3.5 3.5l1.2 1.2M11.3 11.3l1.2 1.2M12.5 3.5l-1.2 1.2M4.7 11.3l-1.2 1.2" />
        </svg>
      )}
    </button>
  )
}

export function App() {
  const [page, setPage] = useState<'usage' | 'context'>('usage')
  const [period, setPeriod] = useState<Period>('today')
  const [provider, setProvider] = useState('all')
  const [view, setView] = useState<string>('all')
  const [unit, setUnit] = useState<Unit>('cost')
  const [searchOpen, setSearchOpen] = useState(false)
  const [sidebarOpen, setSidebarOpen] = useState(false)
  const [responded, setResponded] = useState<Set<string>>(new Set())
  const [refreshingPricing, setRefreshingPricing] = useState(false)
  const [pricingFeedback, setPricingFeedback] = useState<string | null>(null)

  const qc = useQueryClient()

  // 心跳与页面关闭自动停止服务 (Web Worker 防休眠保活 + 多事件唤醒)
  useEffect(() => {
    const tabId = Math.random().toString(36).slice(2) + Date.now().toString(36)

    const sendHeartbeat = () => {
      fetch(`/api/heartbeat?tabId=${tabId}`, { cache: 'no-store' }).catch(() => {})
    }

    sendHeartbeat()

    // 1. 使用内嵌 Web Worker 计时器，彻底免疫浏览器后台标签页休眠或主线程节流
    let worker: Worker | null = null
    try {
      const workerBlob = new Blob([
        `let timer = setInterval(() => postMessage('tick'), 3000);`
      ], { type: 'application/javascript' })
      const workerUrl = URL.createObjectURL(workerBlob)
      worker = new Worker(workerUrl)
      worker.onmessage = () => sendHeartbeat()
    } catch {
      // 兼容不支持 Blob Worker 的沙箱
    }

    // 2. 主线程定时器作为双重保险
    const fallbackTimer = setInterval(sendHeartbeat, 3000)

    // 3. 标签页切回前台、获取焦点或发生交互时立即补发心跳
    const onWakeup = () => sendHeartbeat()
    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') sendHeartbeat()
    }

    window.addEventListener('focus', onWakeup)
    window.addEventListener('visibilitychange', onVisibilityChange)
    window.addEventListener('click', onWakeup, { passive: true })

    // 4. 真正关闭页面时通知后端注销此标签页
    const handleClose = () => {
      const closeUrl = `/api/close?tabId=${tabId}`
      if (navigator.sendBeacon) {
        navigator.sendBeacon(closeUrl)
      } else {
        fetch(closeUrl, { keepalive: true }).catch(() => {})
      }
    }
    window.addEventListener('beforeunload', handleClose)
    window.addEventListener('pagehide', handleClose)

    return () => {
      if (worker) worker.terminate()
      clearInterval(fallbackTimer)
      window.removeEventListener('focus', onWakeup)
      window.removeEventListener('visibilitychange', onVisibilityChange)
      window.removeEventListener('click', onWakeup)
      window.removeEventListener('beforeunload', handleClose)
      window.removeEventListener('pagehide', handleClose)
      handleClose()
    }
  }, [])

  const { data, isError, error, refetch } = useQuery({
    queryKey: ['devices', period, provider],
    queryFn: () => fetchDevices(period, provider),
    initialData: () => (period === 'today' && provider === 'all' ? window.__CODEBURN_BOOTSTRAP__ : undefined),
    retry: 2,
    refetchOnWindowFocus: true,
    initialDataUpdatedAt: 0,
    refetchInterval: (q) => ((q.state.data?.devices?.some((d) => !d.local) ?? false) ? 20000 : false),
  })

  const { data: shareInfo } = useQuery({
    queryKey: ['share'],
    queryFn: shareStatus,
    refetchInterval: (q) => (q.state.data?.sharing ? 2500 : 8000),
  })

  const { data: pricingInfo, refetch: refetchPricingStatus } = useQuery({
    queryKey: ['pricing-status'],
    queryFn: fetchPricingStatus,
    staleTime: 60_000,
  })

  const handleRefreshPricing = async () => {
    if (refreshingPricing) return
    setRefreshingPricing(true)
    setPricingFeedback(null)
    try {
      const res = await refreshPricingCatalog()
      if (!res.ok) {
        setPricingFeedback(res.error || '更新失败')
      } else {
        const total = (res.primaryCount ?? 0) + (res.fallbackCount ?? 0)
        setPricingFeedback(`已更新 (${total})`)
        await Promise.all([refetchPricingStatus(), qc.invalidateQueries({ queryKey: ['devices'] })])
      }
    } catch {
      setPricingFeedback('更新失败')
    } finally {
      setRefreshingPricing(false)
      setTimeout(() => setPricingFeedback(null), 5000)
    }
  }

  const refreshShare = () => qc.invalidateQueries({ queryKey: ['share'] })
  const toggleShare = async () => {
    if (shareInfo?.sharing) await stopShare()
    else await startShare(shareInfo?.always ?? false)
    refreshShare()
  }
  const toggleAlways = async () => {
    await startShare(!(shareInfo?.always ?? false))
    refreshShare()
  }
  const respondPairing = async (id: string, approve: boolean) => {
    setResponded((s) => new Set(s).add(id))
    await approvePairing(id, approve)
    refreshShare()
    void refetch()
  }
  const pending = (shareInfo?.pending ?? []).filter((p) => !responded.has(p.id))

  const devices = (data?.devices ?? []).filter((d) => d.payload)
  const local = devices.find((d) => d.local)
  const multi = devices.some((d) => !d.local)
  const viewing = view === 'all' ? undefined : devices.find((d) => d.id === view)
  const primary = viewing ?? local
  const c0 = primary?.payload?.current

  const autoPeriod = useRef(true)
  useEffect(() => {
    const sessions = local?.payload?.current?.sessions
    if (!autoPeriod.current || sessions === undefined) return
    autoPeriod.current = false
    if (period === 'today' && sessions === 0) setPeriod('week')
  }, [local, period])

  const allDevicesCache = qc.getQueryData<{ devices: DeviceUsage[] }>(['devices', period, 'all'])
  const allLocalCurrent = useMemo(() => {
    if (provider === 'all') return c0
    const cachedLocal = (allDevicesCache?.devices ?? []).find((d) => d.local && d.payload)
    return cachedLocal?.payload?.current ?? c0
  }, [provider, c0, allDevicesCache])

  const providerOptions = useMemo(() => {
    const src = allLocalCurrent ?? c0
    if (!src) return [] as Array<{ id: string; label: string }>
    if (src.providerDetails && src.providerDetails.length > 0) {
      return [...src.providerDetails]
        .filter((p) => p.hasUsage || p.cost > 0 || p.calls > 0)
        .sort((a, b) => b.cost - a.cost || b.calls - a.calls)
        .map((p) => ({ id: p.id, label: p.label }))
    }
    const aliasMap: Record<string, string> = {
      'deepseek harness': 'dsh',
      'deepseek-harness': 'dsh',
      'claude code': 'claude',
      'cursor agent': 'cursor-agent',
      'cline cli': 'cline-cli',
      'ibm bob': 'ibm-bob',
      'kilo code': 'kilo-code',
      'kimi code': 'kimicode',
    }
    return Object.entries(src.providers)
      .filter(([, v]) => v > 0)
      .sort((a, b) => b[1] - a[1])
      .map(([k]) => ({ id: aliasMap[k.toLowerCase()] ?? k, label: k }))
  }, [allLocalCurrent, c0])

  useEffect(() => {
    if (view !== 'all' && data && !devices.some((d) => d.id === view)) setView('all')
  }, [view, devices, data])

  useEffect(() => {
    if (provider !== 'all' && c0 && providerOptions.length > 0 && !providerOptions.some((p) => p.id === provider)) {
      setProvider('all')
    }
  }, [provider, providerOptions, c0])

  useEffect(() => {
    const mql = window.matchMedia('(prefers-color-scheme: dark)')
    const apply = () => {
      let saved: string | null = null
      try {
        saved = localStorage.getItem('codeburn-theme')
      } catch {
        // ignore
      }
      if (saved !== 'dark' && saved !== 'light') {
        document.documentElement.classList.toggle('dark', mql.matches)
      }
    }
    mql.addEventListener('change', apply)
    return () => mql.removeEventListener('change', apply)
  }, [])

  const showCombined = multi && view === 'all'
  const viewTitle = showCombined ? '全部设备汇总' : (primary ? primary.name + (primary.local ? ' · 本机' : '') : '加载中…')
  const label = local?.payload?.current?.label ?? ''

  return (
    <div className="min-h-screen bg-outer-background p-2.5 max-md:min-h-[100dvh]">
      <div className="flex h-[calc(100vh-20px)] flex-col gap-2.5 max-md:h-[calc(100dvh-20px)]">
        <header className="flex h-12 shrink-0 items-center gap-4 rounded-md border border-border bg-card px-5 shadow-[0_2px_8px_rgba(0,0,0,0.03)] dark:shadow-[0_2px_8px_rgba(0,0,0,0.5)] max-md:h-auto max-md:flex-wrap max-md:gap-3 max-md:px-3 max-md:py-2">
          <button
            type="button"
            onClick={() => setSidebarOpen(true)}
            aria-label="打开侧边菜单"
            aria-expanded={sidebarOpen}
            aria-controls="dashboard-sidebar"
            className="-ml-0.5 flex h-9 w-9 shrink-0 items-center justify-center rounded-md text-foreground transition-colors hover:bg-interactive-secondary md:hidden"
          >
            <svg viewBox="0 0 16 16" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
              <path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11" />
            </svg>
          </button>
          <div className="flex shrink-0 items-center gap-2">
            <img src="/codeburn-logo.png" alt="CodeBurn" className="h-6 w-6" />
            <span className="text-lg font-semibold tracking-[-0.02em] text-foreground">
              Code<span className="text-brand">Burn</span>
            </span>
            <span className="ml-1 text-[11px] font-light uppercase tracking-[0.14em] text-tertiary-foreground max-sm:hidden">用量分析</span>
          </div>

          <div className="ml-6 flex shrink-0 rounded-md border border-border bg-interactive-secondary p-0.5 max-md:ml-2">
            {(['usage', 'context'] as const).map((pg) => (
              <button
                key={pg}
                type="button"
                onClick={() => setPage(pg)}
                className={cn(
                  'rounded-[5px] px-3 py-1 text-xs font-medium whitespace-nowrap transition-colors',
                  page === pg ? 'bg-active-primary text-foreground shadow-sm' : 'text-tertiary-foreground hover:text-foreground',
                )}
              >
                {pg === 'usage' ? '用量统计' : '上下文洞察'}
              </button>
            ))}
          </div>

          <div className="ml-auto flex min-w-0 items-center gap-2 overflow-x-auto [-ms-overflow-style:none] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden max-md:ml-0 max-md:w-full max-md:basis-full">
            {page === 'usage' && (
              <>
                <div className="flex shrink-0 rounded-md border border-border bg-interactive-secondary p-0.5">
                  {PERIODS.map((p) => (
                    <button
                      key={p.key}
                      type="button"
                      onClick={() => { autoPeriod.current = false; setPeriod(p.key) }}
                      className={cn(
                        'rounded-[5px] px-3 py-1 text-xs font-medium whitespace-nowrap transition-colors max-md:inline-flex max-md:min-h-9 max-md:items-center max-md:justify-center',
                        period === p.key ? 'bg-active-primary text-foreground shadow-sm' : 'text-tertiary-foreground hover:text-foreground',
                      )}
                    >
                      {p.label}
                    </button>
                  ))}
                </div>
                <div className="flex shrink-0 rounded-md border border-border bg-interactive-secondary p-0.5">
                  {(['cost', 'tokens'] as Unit[]).map((u) => (
                    <button
                      key={u}
                      type="button"
                      onClick={() => setUnit(u)}
                      className={cn(
                        'rounded-[5px] px-3 py-1 text-xs font-medium whitespace-nowrap transition-colors max-md:inline-flex max-md:min-h-9 max-md:items-center max-md:justify-center',
                        unit === u ? 'bg-active-primary text-foreground shadow-sm' : 'text-tertiary-foreground hover:text-foreground',
                      )}
                    >
                      {u === 'cost' ? '金额' : 'Token'}
                    </button>
                  ))}
                </div>
                <select
                  value={provider}
                  onChange={(e) => setProvider(e.target.value)}
                  className="shrink-0 rounded-md border border-border bg-card px-3 py-1.5 text-xs text-foreground outline-none max-md:min-h-9"
                >
                  <option value="all">全部工具</option>
                  {providerOptions.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.label}
                    </option>
                  ))}
                </select>
              </>
            )}
            <button
              type="button"
              disabled={refreshingPricing}
              onClick={() => void handleRefreshPricing()}
              title={
                pricingInfo
                  ? `价格源: ${pricingInfo.sources.join(', ')}\n模型数: ${pricingInfo.primaryCount} 主表 + ${pricingInfo.fallbackCount} 兜底\n上次同步: ${pricingInfo.updatedAt ? new Date(pricingInfo.updatedAt).toLocaleString() : '内置快照'}\n点击立即联网更新最新模型价格`
                  : '点击立即联网更新最新模型价格'
              }
              className={cn(
                'shrink-0 rounded-md border border-border bg-interactive-secondary px-2.5 py-1.5 text-xs font-medium whitespace-nowrap text-foreground transition-colors hover:bg-active-primary disabled:opacity-60',
              )}
            >
              {refreshingPricing ? '更新价格中…' : pricingFeedback ? pricingFeedback : '更新价格'}
            </button>
            <ThemeToggle />
          </div>
        </header>

        <div className="flex min-h-0 flex-1 gap-2.5">
          {sidebarOpen && (
            <button
              type="button"
              aria-label="关闭菜单"
              onClick={() => setSidebarOpen(false)}
              className="fixed inset-0 z-30 bg-black/40 md:hidden"
            />
          )}
          <aside
            id="dashboard-sidebar"
            className={cn(
              'flex w-60 shrink-0 flex-col gap-5 overflow-y-auto rounded-md border border-border bg-card p-5',
              'max-md:fixed max-md:inset-y-0 max-md:left-0 max-md:z-40 max-md:rounded-none max-md:shadow-2xl max-md:transition-[transform,visibility] max-md:duration-200 max-md:ease-out',
              sidebarOpen ? 'max-md:visible max-md:translate-x-0' : 'max-md:invisible max-md:-translate-x-full',
            )}
          >
            <button
              type="button"
              aria-label="关闭菜单"
              onClick={() => setSidebarOpen(false)}
              className="absolute right-3 top-3 flex h-9 w-9 items-center justify-center rounded-md text-tertiary-foreground transition-colors hover:bg-interactive-secondary hover:text-foreground md:hidden"
            >
              <svg viewBox="0 0 16 16" width="15" height="15" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
                <path d="M4 4l8 8M12 4l-8 8" />
              </svg>
            </button>
            {page === 'usage' && (
              <>
                <div className="flex flex-col gap-1">
                  <p className="mb-1 px-2.5 text-[11px] font-semibold uppercase tracking-[0.12em] text-heading">设备列表</p>
                  {multi && (
                    <SideLink active={view === 'all'} onClick={() => { setView('all'); setSidebarOpen(false) }}>
                      全部设备汇总
                    </SideLink>
                  )}
                  {devices.map((d) => (
                    <SideLink
                      key={d.id}
                      active={view === d.id || (!multi && view === 'all' && d.local)}
                      onClick={() => { setView(d.id); setSidebarOpen(false) }}
                    >
                      {d.name}
                      {d.local ? ' · 本机' : ''}
                    </SideLink>
                  ))}
                  {devices.length === 0 && <p className="px-2.5 py-1 text-xs text-tertiary-foreground">加载中…</p>}
                </div>

                <button
                  type="button"
                  onClick={() => { setSearchOpen(true); setSidebarOpen(false) }}
                  className="flex items-center justify-center gap-2 rounded-md border border-border px-3 py-2 text-xs font-medium text-foreground transition-colors hover:bg-interactive-secondary max-md:min-h-9"
                >
                  <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
                    <circle cx="7" cy="7" r="4.5" />
                    <path d="M10.5 10.5L14 14" />
                  </svg>
                  搜索局域网设备
                </button>
              </>
            )}

            <div className="border-t border-border pt-4">
              <p className="mb-2 px-2.5 text-[11px] font-semibold uppercase tracking-[0.12em] text-heading">设备共享</p>
              <button
                type="button"
                onClick={() => void toggleShare()}
                className="flex w-full items-center justify-between rounded-md px-2.5 py-1.5 text-[13.5px] text-foreground transition-colors hover:bg-interactive-secondary max-md:min-h-9"
              >
                <span>共享此本机设备</span>
                <Switch on={!!shareInfo?.sharing} />
              </button>
              {shareInfo?.sharing && (
                <div className="mt-1.5 px-2.5">
                  <p className="text-[11px] leading-relaxed text-tertiary-foreground">
                    局域网内显示为 &ldquo;{shareInfo.name}&rdquo; · 已配对 {shareInfo.peers} 台设备
                  </p>
                  <label className="mt-2 flex cursor-pointer items-center gap-2 text-xs text-muted-foreground">
                    <input
                      type="checkbox"
                      checked={shareInfo.always}
                      onChange={() => void toggleAlways()}
                      className="h-3.5 w-3.5 accent-primary"
                    />
                    始终保持共享状态
                  </label>
                </div>
              )}
            </div>

            <div className="mt-auto border-t border-border pt-4">
              <p className="text-[11px] leading-relaxed text-tertiary-foreground">
                纯本地运行。数据不出本机；仅在您信任的多台局域网设备间同步汇总。
              </p>
              <div className="mt-3 flex items-center gap-1">
                <a
                  href="https://codeburn.app/"
                  target="_blank"
                  rel="noreferrer"
                  title="codeburn.app 官网"
                  className="flex h-7 w-7 items-center justify-center rounded-md text-tertiary-foreground transition-colors hover:bg-interactive-secondary hover:text-foreground"
                >
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.6">
                    <circle cx="12" cy="12" r="9" />
                    <path d="M3 12h18" />
                    <path d="M12 3c2.5 2.7 2.5 15.3 0 18M12 3c-2.5 2.7-2.5 15.3 0 18" />
                  </svg>
                </a>
                <a
                  href="https://discord.com/invite/w2sw8mCqep"
                  target="_blank"
                  rel="noreferrer"
                  title="Discord 社区"
                  className="flex h-7 w-7 items-center justify-center rounded-md text-tertiary-foreground transition-colors hover:bg-interactive-secondary hover:text-foreground"
                >
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor">
                    <path d="M20.317 4.369A19.79 19.79 0 0 0 16.558 3c-.2.36-.43.85-.59 1.23a18.27 18.27 0 0 0-5.93 0A12.6 12.6 0 0 0 9.44 3 19.7 19.7 0 0 0 5.68 4.37C2.9 8.46 2.14 12.45 2.52 16.38a19.9 19.9 0 0 0 6.07 3.08c.49-.67.93-1.38 1.3-2.13-.71-.27-1.4-.6-2.04-.99.17-.13.34-.26.5-.4 3.93 1.84 8.18 1.84 12.06 0 .17.14.33.27.5.4-.65.39-1.33.72-2.05.99.38.75.81 1.46 1.3 2.13a19.9 19.9 0 0 0 6.07-3.08c.45-4.55-.77-8.5-3.2-12.01zM9.69 14.5c-1.18 0-2.15-1.08-2.15-2.42 0-1.33.95-2.42 2.15-2.42 1.2 0 2.17 1.09 2.15 2.42 0 1.34-.95 2.42-2.15 2.42zm4.62 0c-1.18 0-2.15-1.08-2.15-2.42 0-1.33.95-2.42 2.15-2.42 1.2 0 2.17 1.09 2.15 2.42 0 1.34-.94 2.42-2.15 2.42z" />
                  </svg>
                </a>
                <a
                  href="https://x.com/_codeburn"
                  target="_blank"
                  rel="noreferrer"
                  title="关注 X"
                  className="flex h-7 w-7 items-center justify-center rounded-md text-tertiary-foreground transition-colors hover:bg-interactive-secondary hover:text-foreground"
                >
                  <svg viewBox="0 0 24 24" width="13" height="13" fill="currentColor">
                    <path d="M18.244 2.25h3.308l-7.227 8.26 8.502 11.24h-6.65l-5.214-6.817L4.99 21.75H1.68l7.73-8.835L1.254 2.25H8.08l4.713 6.231zm-1.161 17.52h1.833L7.084 4.126H5.117z" />
                  </svg>
                </a>
              </div>
            </div>
          </aside>

          <main className="min-w-0 flex-1 overflow-y-auto pr-0.5">
            <div className="mb-3 flex items-baseline justify-between">
              <h1 className="font-display text-xl tracking-tight text-foreground">{page === 'context' ? '上下文洞察' : viewTitle}</h1>
              <span className="text-xs text-tertiary-foreground">{page === 'usage' ? label : ''}</span>
            </div>

            {page === 'usage' && <IndexingNotice payload={primary?.payload} />}

            {page === 'context' ? (
              <ContextExplorer />
            ) : showCombined ? (
              <CombinedView devices={devices} unit={unit} />
            ) : (
              <DeviceView payload={primary?.payload} isRemote={!!viewing && !viewing.local} unit={unit} />
            )}

            {page === 'usage' && isError && (
              <div className="mt-4 flex items-center justify-between rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">
                <span>与本地服务连接断开: {String((error as Error)?.message || '请求超时')}</span>
                <button
                  type="button"
                  onClick={() => void refetch()}
                  className="rounded bg-destructive/20 px-3 py-1 font-medium transition-colors hover:bg-destructive/30"
                >
                  点击重新加载
                </button>
              </div>
            )}
          </main>
        </div>
      </div>

      {searchOpen && <DeviceSearchModal onClose={() => setSearchOpen(false)} onPaired={() => void refetch()} />}

      {pending.length > 0 && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/30 p-4">
          <div className="w-full max-w-sm overflow-hidden rounded-lg border border-border bg-card shadow-[0_24px_60px_-20px_rgba(0,0,0,0.35)]">
            <div className="border-b border-border px-5 py-3.5">
              <h2 className="text-sm font-semibold text-foreground">收到设备配对请求</h2>
            </div>
            <div className="flex flex-col gap-3 px-5 py-4">
              {pending.map((p) => (
                <div key={p.id} className="rounded-md border border-border px-3.5 py-3">
                  <p className="text-sm text-foreground">
                    &ldquo;{p.name}&rdquo; 请求与本机配对。
                  </p>
                  <p className="mt-1 text-xs text-tertiary-foreground">
                    请核对其他设备上的配对码: <span className="font-mono text-foreground">{p.code}</span>
                  </p>
                  <div className="mt-3 flex gap-2">
                    <button
                      type="button"
                      onClick={() => void respondPairing(p.id, true)}
                      className="rounded-md bg-primary px-3 py-1.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90"
                    >
                      同意
                    </button>
                    <button
                      type="button"
                      onClick={() => void respondPairing(p.id, false)}
                      className="rounded-md border border-border px-3 py-1.5 text-xs text-tertiary-foreground transition-colors hover:text-foreground"
                    >
                      拒绝
                    </button>
                  </div>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
    </div>
  )
}
