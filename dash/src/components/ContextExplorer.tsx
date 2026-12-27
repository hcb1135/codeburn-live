import { useEffect, useState, useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'

import {
  fetchContextSessions,
  fetchContextTree,
  type ContextProvider,
  type ContextRow,
  type ContextSessionInfo,
} from '@/lib/api'
import { cn, fmtNum, fmtTokens, label } from '@/lib/utils'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'

const PROVIDERS: Array<{ key: ContextProvider; label: string }> = [
  { key: 'antigravity', label: 'Antigravity' },
  { key: 'codex', label: 'Codex' },
  { key: 'claude', label: 'Claude Code' },
]

function ago(mtimeMs: number): string {
  const mins = Math.max(0, Math.round((Date.now() - mtimeMs) / 60_000))
  if (mins < 60) return `${mins} 分钟前`
  if (mins < 60 * 24) return `${Math.round(mins / 60)} 小时前`
  return `${Math.round(mins / (60 * 24))} 天前`
}

function TreeTable({ rows }: { rows: ContextRow[] }) {
  const max = Math.max(1, ...rows.filter((r) => !r.bold).map((r) => r.tokens))
  return (
    <div className="flex flex-col">
      {rows.map((r, i) => (
        <div key={i} className={cn('relative flex items-center gap-3 rounded-sm px-2 py-[3px]', r.bold && i > 0 && 'mt-2')}>
          {!r.bold && (
            <span
              className="absolute inset-y-[3px] left-0 rounded-sm bg-primary/[0.07]"
              style={{ width: `${Math.max(1, (r.tokens / max) * 100)}%` }}
            />
          )}
          <span
            className={cn('relative min-w-0 flex-1 truncate text-[13px]', r.bold ? 'font-semibold text-foreground' : 'text-muted-foreground')}
            style={{ paddingLeft: r.depth * 16 }}
          >
            {r.label}
          </span>
          <span className="relative w-16 shrink-0 text-right text-xs tabular-nums text-tertiary-foreground">{fmtNum(r.count)}x</span>
          <span className={cn('relative w-20 shrink-0 text-right text-[13px] tabular-nums', r.bold ? 'font-semibold text-foreground' : 'text-foreground')}>
            {fmtTokens(r.tokens)}
          </span>
        </div>
      ))}
    </div>
  )
}

function Chip({ label: lbl, value }: { label: string; value: string }) {
  return (
    <div className="rounded-md border border-border bg-interactive-secondary px-3 py-2">
      <div className="text-[10px] font-semibold uppercase tracking-[0.1em] text-tertiary-foreground">{lbl}</div>
      <div className="mt-0.5 text-sm font-medium tabular-nums text-foreground">{value}</div>
    </div>
  )
}

function SessionDetails({ provider, id }: { provider: ContextProvider; id: string }) {
  const [scope, setScope] = useState<'effective' | 'full'>('effective')
  const { data, isLoading, isError, error } = useQuery({
    queryKey: ['context-tree', provider, id],
    queryFn: () => fetchContextTree(provider, id),
    staleTime: 60_000,
  })

  if (isLoading) {
    return (
      <div className="flex flex-col gap-2 px-4 py-4">
        <Skeleton className="h-14" />
        <Skeleton className="h-40" />
        <p className="text-xs text-tertiary-foreground">正在读取完整转录，大型会话可能需要几秒钟…</p>
      </div>
    )
  }
  if (isError || !data) {
    return <p className="px-4 py-4 text-sm text-tertiary-foreground">加载失败: {String((error as Error)?.message ?? '未知错误')}</p>
  }

  const view = scope === 'full' ? data.full : data.effective
  const rows = scope === 'full' ? data.fullRows : data.effectiveRows
  const window = data.reported?.window ?? null
  const pct = data.reported && window ? Math.min(100, Math.round((data.reported.context / window) * 100)) : null

  return (
    <div className="flex flex-col gap-3 px-4 py-4">
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        <Chip label="消息条数" value={fmtNum(view.messages)} />
        <Chip label="预估 Token" value={fmtTokens(view.tokens)} />
        <Chip
          label="精确上下文"
          value={data.reported ? (window ? `${fmtTokens(data.reported.context)} / ${fmtTokens(window)}` : fmtTokens(data.reported.context)) : '—'}
        />
        <Chip label="压缩次数" value={fmtNum(data.compactions)} />
      </div>

      {pct !== null && (
        <div>
          <div className="mb-1 flex justify-between text-[11px] text-tertiary-foreground">
            <span>{label(data.model)} · 实时上下文占用</span>
            <span className="tabular-nums">{pct}%</span>
          </div>
          <div className="h-1.5 overflow-hidden rounded-full bg-interactive-secondary">
            <div className={cn('h-full rounded-full', pct >= 80 ? 'bg-chart-5' : 'bg-primary')} style={{ width: `${pct}%` }} />
          </div>
        </div>
      )}

      <div className="flex items-center justify-between">
        <div className="flex rounded-md border border-border bg-interactive-secondary p-0.5">
          {(['effective', 'full'] as const).map((s) => (
            <button
              key={s}
              type="button"
              onClick={() => setScope(s)}
              className={cn(
                'rounded-[5px] px-2.5 py-1 text-[11px] font-medium transition-colors',
                scope === s ? 'bg-active-primary text-foreground shadow-sm' : 'text-tertiary-foreground hover:text-foreground',
              )}
            >
              {s === 'effective' ? '当前活跃窗口' : '完整历史记录'}
            </button>
          ))}
        </div>
        <span className="text-[11px] text-tertiary-foreground">Token 数量为预估值；“精确上下文”来源于 API 实际用量</span>
      </div>

      <TreeTable rows={rows} />
    </div>
  )
}

function SessionRow({ s, open, onToggle }: { s: ContextSessionInfo; open: boolean; onToggle: () => void }) {
  return (
    <div className={cn('border-t border-border first:border-t-0', open && 'bg-interactive-secondary/30')}>
      <button type="button" onClick={onToggle} className="flex w-full items-center gap-3 px-4 py-2.5 text-left transition-colors hover:bg-interactive-secondary/50">
        <svg
          viewBox="0 0 16 16"
          width="10"
          height="10"
          className={cn('shrink-0 text-tertiary-foreground transition-transform', open && 'rotate-90')}
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
        >
          <path d="M6 3l5 5-5 5" />
        </svg>
        <span className="shrink-0 font-mono text-xs text-primary">{s.sessionId.slice(0, 8)}</span>
        <span className="min-w-0 flex-1 truncate text-[13px] text-foreground">
          {s.title || <span className="text-tertiary-foreground">未命名会话</span>}
        </span>
        <span className="hidden shrink-0 text-xs text-tertiary-foreground sm:block">{s.project}</span>
        <span className="w-20 shrink-0 text-right text-xs tabular-nums text-tertiary-foreground">{ago(s.mtimeMs)}</span>
        <span className="w-16 shrink-0 text-right text-xs tabular-nums text-tertiary-foreground">{(s.sizeBytes / 1024 / 1024).toFixed(1)}MB</span>
      </button>
      {open && (
        <div className="border-t border-border">
          <SessionDetails provider={s.provider} id={s.sessionId} />
        </div>
      )}
    </div>
  )
}

type SortField = 'time-desc' | 'time-asc' | 'size-desc' | 'size-asc' | 'project' | 'title'

export function ContextExplorer() {
  const [provider, setProvider] = useState<ContextProvider>('antigravity')
  const [userPickedProvider, setUserPickedProvider] = useState(false)
  const [openId, setOpenId] = useState<string | null>(null)
  const [sortField, setSortField] = useState<SortField>('time-desc')
  const [searchQuery, setSearchQuery] = useState('')

  const agyQuery = useQuery({
    queryKey: ['context-sessions', 'antigravity'],
    queryFn: () => fetchContextSessions('antigravity'),
    staleTime: 30_000,
  })
  const codexQuery = useQuery({
    queryKey: ['context-sessions', 'codex'],
    queryFn: () => fetchContextSessions('codex'),
    staleTime: 30_000,
  })
  const claudeQuery = useQuery({
    queryKey: ['context-sessions', 'claude'],
    queryFn: () => fetchContextSessions('claude'),
    staleTime: 30_000,
  })

  const queryByProvider: Record<ContextProvider, typeof agyQuery> = {
    antigravity: agyQuery,
    codex: codexQuery,
    claude: claudeQuery,
  }

  // 未手动切换前，若当前选中的工具没有会话，自动切到首个有会话的工具
  useEffect(() => {
    if (userPickedProvider) return
    const current = queryByProvider[provider]
    if (current.isLoading || (current.data && current.data.length > 0)) return
    for (const p of PROVIDERS) {
      const q = queryByProvider[p.key]
      if (!q.isLoading && q.data && q.data.length > 0) {
        setProvider(p.key)
        setOpenId(null)
        break
      }
    }
  }, [provider, userPickedProvider, agyQuery.isLoading, agyQuery.data, codexQuery.isLoading, codexQuery.data, claudeQuery.isLoading, claudeQuery.data])

  const activeQuery = queryByProvider[provider]
  const { data, isLoading, isError, error } = activeQuery

  const filteredAndSortedSessions = useMemo(() => {
    if (!data) return []
    let list = [...data]
    if (searchQuery.trim()) {
      const q = searchQuery.toLowerCase().trim()
      list = list.filter(
        (s) =>
          s.sessionId.toLowerCase().includes(q) ||
          (s.title && s.title.toLowerCase().includes(q)) ||
          (s.project && s.project.toLowerCase().includes(q)),
      )
    }

    list.sort((a, b) => {
      switch (sortField) {
        case 'time-desc':
          return b.mtimeMs - a.mtimeMs
        case 'time-asc':
          return a.mtimeMs - b.mtimeMs
        case 'size-desc':
          return b.sizeBytes - a.sizeBytes
        case 'size-asc':
          return a.sizeBytes - b.sizeBytes
        case 'project':
          return (a.project || '').localeCompare(b.project || '', 'zh-CN')
        case 'title':
          return (a.title || '').localeCompare(b.title || '', 'zh-CN')
        default:
          return b.mtimeMs - a.mtimeMs
      }
    })
    return list
  }, [data, searchQuery, sortField])

  return (
    <>
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          {PROVIDERS.map((p) => {
            const count = queryByProvider[p.key].data?.length
            return (
              <button
                key={p.key}
                type="button"
                onClick={() => {
                  setUserPickedProvider(true)
                  setProvider(p.key)
                  setOpenId(null)
                }}
                className={cn(
                  'rounded-md border px-3.5 py-1.5 text-xs font-medium transition-colors',
                  provider === p.key
                    ? 'border-primary/40 bg-primary/10 text-foreground'
                    : 'border-border bg-card text-tertiary-foreground hover:text-foreground',
                )}
              >
                {p.label}
                {typeof count === 'number' && (
                  <span className="ml-1.5 text-[10px] tabular-nums opacity-70">{count}</span>
                )}
              </button>
            )
          })}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <input
            type="text"
            placeholder="搜索会话 / 项目..."
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            className="h-8 rounded-md border border-border bg-card px-2.5 text-xs text-foreground placeholder:text-tertiary-foreground focus:border-primary focus:outline-none"
          />

          <select
            value={sortField}
            onChange={(e) => setSortField(e.target.value as SortField)}
            className="h-8 rounded-md border border-border bg-card px-2 text-xs text-foreground focus:border-primary focus:outline-none"
          >
            <option value="time-desc">排序: 最新修改优先</option>
            <option value="time-asc">排序: 最早修改优先</option>
            <option value="size-desc">排序: 会话体积降序</option>
            <option value="size-asc">排序: 会话体积升序</option>
            <option value="project">排序: 按项目名称</option>
            <option value="title">排序: 按会话标题</option>
          </select>
        </div>
      </div>

      <div className="mb-2 text-xs text-tertiary-foreground">
        逐块查看各会话上下文窗口的占用详情与构成
        {data ? ` · 共 ${data.length} 个会话` : ''}
      </div>

      <Card className="overflow-hidden">
        {isLoading && (
          <div className="flex flex-col gap-2 p-4">
            {Array.from({ length: 6 }).map((_, i) => (
              <Skeleton key={i} className="h-9" />
            ))}
          </div>
        )}
        {isError && <p className="px-4 py-6 text-sm text-tertiary-foreground">加载会话失败: {String((error as Error)?.message)}</p>}
        {!isLoading && !isError && filteredAndSortedSessions.length === 0 && (
          <p className="px-4 py-6 text-sm text-tertiary-foreground">
            {data && data.length > 0 ? '未匹配到符合搜索条件的会话。' : '未找到该工具的会话记录。'}
          </p>
        )}
        {filteredAndSortedSessions.map((s) => (
          <SessionRow key={s.sessionId} s={s} open={openId === s.sessionId} onToggle={() => setOpenId(openId === s.sessionId ? null : s.sessionId)} />
        ))}
      </Card>
    </>
  )
}
