import { useMemo, useRef, useState } from 'react'

import type { GranularHistory } from '@/lib/api'
import { usd } from '@/lib/utils'

const WEEKDAYS = ['周一', '周二', '周三', '周四', '周五', '周六', '周日']
const WEEKDAYS_FULL = ['星期一', '星期二', '星期三', '星期四', '星期五', '星期六', '星期日']
const HOURS = Array.from({ length: 24 }, (_, h) => h)

type Cell = { cost: number; covered: boolean }

function pad2(v: number): string {
  return String(v).padStart(2, '0')
}

// Mon-first weekday index from a Date. getDay() is 0=Sun..6=Sat.
function weekdayIndex(d: Date): number {
  return (d.getDay() + 6) % 7
}

// Perceptual ramp: sqrt keeps small spends visible against the largest cell
// instead of collapsing to an invisible dot.
function intensity(cost: number, max: number): number {
  if (max <= 0 || cost <= 0) return 0
  return Math.sqrt(cost / max)
}

export function Punchcard({ timeline }: { timeline: GranularHistory }) {
  const wrapRef = useRef<HTMLDivElement | null>(null)
  const [hover, setHover] = useState<{ x: number; y: number; wd: number; h: number } | null>(null)

  const hasHeatmap = Array.isArray(timeline.hourlyHeatmap) && timeline.hourlyHeatmap.length === 7
  const subDailyPoints = timeline.bucketMinutes < 1440

  const { grid, max, hasBucket } = useMemo(() => {
    const g: Cell[][] = Array.from({ length: 7 }, () => Array.from({ length: 24 }, () => ({ cost: 0, covered: false })))
    let m = 0
    let any = false

    if (hasHeatmap) {
      const hm = timeline.hourlyHeatmap!
      if (subDailyPoints) {
        for (const p of timeline.points) {
          const d = new Date(p.timestamp)
          if (!Number.isFinite(d.getTime())) continue
          g[weekdayIndex(d)]![d.getHours()]!.covered = true
        }
      } else {
        const coveredDays = new Set<number>()
        for (const p of timeline.points) {
          const d = new Date(p.timestamp)
          if (Number.isFinite(d.getTime())) coveredDays.add(weekdayIndex(d))
        }
        const markAll = coveredDays.size === 0 || timeline.points.length >= 7
        for (let wd = 0; wd < 7; wd++) {
          if (markAll || coveredDays.has(wd)) {
            for (let h = 0; h < 24; h++) g[wd]![h]!.covered = true
          }
        }
      }

      for (let wd = 0; wd < 7; wd++) {
        const row = hm[wd]
        if (!Array.isArray(row)) continue
        for (let h = 0; h < 24; h++) {
          const val = Number(row[h] ?? 0)
          if (Number.isFinite(val) && val > 0) {
            g[wd]![h]!.cost = val
            g[wd]![h]!.covered = true
            any = true
            if (val > m) m = val
          }
        }
      }
      if (!any && timeline.points.length > 0) any = true
      return { grid: g, max: m, hasBucket: any }
    }

    for (const p of timeline.points) {
      const d = new Date(p.timestamp)
      if (!Number.isFinite(d.getTime())) continue
      any = true
      const cell = g[weekdayIndex(d)]![d.getHours()]!
      cell.covered = true
      cell.cost += p.cost > 0 ? p.cost : 0
      if (cell.cost > m) m = cell.cost
    }
    return { grid: g, max: m, hasBucket: any }
  }, [timeline, hasHeatmap, subDailyPoints])

  const hourResolved = hasHeatmap || subDailyPoints

  const bucketNote = !subDailyPoints && hasHeatmap
    ? '按小时聚合'
    : timeline.bucketMinutes >= 60
      ? '按小时聚合'
      : `每 ${timeline.bucketMinutes} 分钟`

  if (!hasBucket) {
    return <div className="py-10 text-center text-sm text-tertiary-foreground">当前时间段内暂无带时间戳的用量记录</div>
  }

  if (!hourResolved) {
    return (
      <div className="py-8 text-center text-sm text-tertiary-foreground">
        按小时热力图需要小时级数据，请切换至「今日」或「近7天」查看。
      </div>
    )
  }

  const hovered = hover ? grid[hover.wd]![hover.h]! : null

  return (
    <div>
      <div className="mb-3 flex items-center justify-between gap-3">
        <span className="text-[10px] font-medium uppercase tracking-[0.1em] text-tertiary-foreground">{bucketNote} · 本地时间</span>
        <div className="flex items-center gap-1.5 text-[10px] text-tertiary-foreground">
          <span>较少</span>
          {[0.12, 0.4, 0.7, 1].map((t) => (
            <span
              key={t}
              className="rounded-full"
              style={{
                width: `${5 + t * 7}px`,
                height: `${5 + t * 7}px`,
                background: 'var(--color-primary)',
                opacity: 0.35 + t * 0.65,
              }}
            />
          ))}
          <span>较多</span>
        </div>
      </div>

      <div className="overflow-x-auto">
        <div
          ref={wrapRef}
          className="relative min-w-[560px]"
          onMouseLeave={() => setHover(null)}
        >
          {/* Hour axis */}
          <div className="grid items-center" style={{ gridTemplateColumns: '2.25rem repeat(24, minmax(0, 1fr))' }}>
            <span />
            {HOURS.map((h) => (
              <span key={h} className="pb-1 text-center text-[9.5px] tabular-nums text-tertiary-foreground">
                {h % 3 === 0 ? h : ''}
              </span>
            ))}
          </div>

          {/* Weekday rows */}
          {WEEKDAYS.map((wdLabel, wd) => (
            <div
              key={wdLabel}
              className="grid items-center"
              style={{ gridTemplateColumns: '2.25rem repeat(24, minmax(0, 1fr))' }}
            >
              <span className="pr-2 text-right text-[11px] tabular-nums text-tertiary-foreground">{wdLabel}</span>
              {HOURS.map((h) => {
                const cell = grid[wd]![h]!
                const t = intensity(cell.cost, max)
                const active = hover?.wd === wd && hover?.h === h
                return (
                  <div
                    key={h}
                    className="flex aspect-square items-center justify-center p-[2px]"
                    onMouseEnter={(e) => {
                      if (!cell.covered || !wrapRef.current) return
                      const r = wrapRef.current.getBoundingClientRect()
                      setHover({ x: Math.min(Math.max(e.clientX - r.left, 70), r.width - 70), y: e.clientY - r.top, wd, h })
                    }}
                    onMouseMove={(e) => {
                      if (!cell.covered || !wrapRef.current) return
                      const r = wrapRef.current.getBoundingClientRect()
                      setHover({ x: Math.min(Math.max(e.clientX - r.left, 70), r.width - 70), y: e.clientY - r.top, wd, h })
                    }}
                  >
                    <div
                      className="flex h-full w-full items-center justify-center rounded-[3px]"
                      style={{ background: cell.covered ? 'var(--color-interactive-secondary)' : 'transparent' }}
                    >
                      {cell.cost > 0 ? (
                        <div
                          className="rounded-full ring-1 ring-inset ring-black/5 transition-transform"
                          style={{
                            width: `${22 + t * 70}%`,
                            height: `${22 + t * 70}%`,
                            background: 'var(--color-primary)',
                            opacity: 0.45 + t * 0.55,
                            transform: active ? 'scale(1.18)' : undefined,
                          }}
                        />
                      ) : cell.covered ? (
                        <div className="h-[3px] w-[3px] rounded-full bg-tertiary-foreground opacity-25" />
                      ) : null}
                    </div>
                  </div>
                )
              })}
            </div>
          ))}

          {hover && hovered && (
            <div
              className="pointer-events-none absolute z-10 -translate-x-1/2 rounded-lg border border-border bg-popover px-2.5 py-1.5 text-xs shadow-xl ring-1 ring-black/5"
              // Top rows flip the tooltip below the cursor; the overflow
              // container clips anything above its own top edge.
              style={{ left: hover.x, top: hover.y < 56 ? hover.y + 14 : hover.y - 8, transform: hover.y < 56 ? 'translateX(-50%)' : 'translate(-50%, -100%)' }}
            >
              <div className="font-medium text-foreground">
                {WEEKDAYS_FULL[hover.wd]} {pad2(hover.h)}:00
              </div>
              <div className="tabular-nums text-tertiary-foreground">{usd(hovered.cost)}</div>
            </div>
          )}
        </div>
      </div>
    </div>
  )
}
