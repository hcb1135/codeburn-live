import { useState, useMemo, type ReactNode } from 'react'
import { cn } from '@/lib/utils'

export type Column = {
  key: string
  label: string
  num?: boolean
  sortable?: boolean
}

function parseSortableValue(val: unknown): number | string {
  if (val == null) return -Infinity
  if (typeof val === 'number') return val
  if (typeof val === 'boolean') return val ? 1 : 0
  if (typeof val === 'string') {
    const s = val.trim()
    if (s === '' || s === '—' || s === '-' || s === 'loading…' || s === 'unreachable') return -Infinity
    // Percentages
    if (s.endsWith('%')) {
      const p = parseFloat(s.slice(0, -1))
      if (!isNaN(p)) return p
    }
    // Money: $12.34 or -$5.00
    if (s.startsWith('$') || s.startsWith('-$')) {
      const cleaned = s.replace(/[$,]/g, '')
      const num = parseFloat(cleaned)
      if (!isNaN(num)) return num
    }
    // Formatted units like 1.5M, 200K, 3.2B
    const unitMatch = s.match(/^(-?\d+(?:\.\d+)?)\s*([KkMmBb])$/)
    if (unitMatch && unitMatch[1] && unitMatch[2]) {
      const n = parseFloat(unitMatch[1])
      const u = unitMatch[2].toUpperCase()
      if (!isNaN(n)) {
        if (u === 'K') return n * 1e3
        if (u === 'M') return n * 1e6
        if (u === 'B') return n * 1e9
      }
    }
    // Plain number with commas like 1,234,567
    const plainNum = parseFloat(s.replace(/,/g, ''))
    if (!isNaN(plainNum) && /^[-+]?[\d,]+(?:\.\d+)?$/.test(s)) {
      return plainNum
    }
    return s.toLowerCase()
  }
  return String(val)
}

export function DataTable({
  columns,
  rows,
  defaultSortKey,
  defaultSortDir = 'desc',
  emptyText = '暂无数据',
}: {
  columns: Column[]
  rows: Array<Record<string, ReactNode>>
  defaultSortKey?: string
  defaultSortDir?: 'asc' | 'desc'
  emptyText?: string
}) {
  const [sortKey, setSortKey] = useState<string | null>(defaultSortKey ?? null)
  const [sortDir, setSortDir] = useState<'asc' | 'desc' | null>(defaultSortKey ? defaultSortDir : null)

  const handleSort = (col: Column) => {
    if (col.sortable === false) return
    if (sortKey === col.key) {
      if (sortDir === 'desc') setSortDir('asc')
      else if (sortDir === 'asc') {
        setSortKey(null)
        setSortDir(null)
      } else {
        setSortDir('desc')
      }
    } else {
      setSortKey(col.key)
      setSortDir(col.num ? 'desc' : 'asc')
    }
  }

  const sortedRows = useMemo(() => {
    if (!sortKey || !sortDir) return rows
    const col = columns.find((c) => c.key === sortKey)
    return [...rows].sort((a, b) => {
      const rawA = a[`_raw_${sortKey}`] ?? a[sortKey]
      const rawB = b[`_raw_${sortKey}`] ?? b[sortKey]
      const valA = parseSortableValue(rawA)
      const valB = parseSortableValue(rawB)

      let cmp = 0
      if (typeof valA === 'number' && typeof valB === 'number') {
        cmp = valA - valB
      } else {
        cmp = String(valA).localeCompare(String(valB), 'zh-CN', { numeric: true })
      }
      return sortDir === 'asc' ? cmp : -cmp
    })
  }, [rows, sortKey, sortDir, columns])

  if (!rows.length) return <div className="py-8 text-center text-sm text-tertiary-foreground">{emptyText}</div>

  return (
    <div className="overflow-x-auto">
      <table className="w-full text-sm">
        <thead>
          <tr>
            {columns.map((c) => {
              const isCurrent = sortKey === c.key
              const isSortable = c.sortable !== false
              return (
                <th
                  key={c.key}
                  onClick={() => isSortable && handleSort(c)}
                  className={cn(
                    'select-none pb-2 text-[11px] font-medium uppercase tracking-wider text-tertiary-foreground transition-colors',
                    c.num ? 'text-right' : 'text-left',
                    isSortable && 'cursor-pointer hover:text-foreground',
                  )}
                  title={isSortable ? '点击按此列排序' : undefined}
                >
                  <span className={cn('inline-flex items-center gap-1', c.num && 'flex-row-reverse')}>
                    <span>{c.label}</span>
                    {isSortable && (
                      <span className={cn('text-[10px] transition-colors', isCurrent ? 'text-primary font-bold' : 'text-tertiary-foreground/30')}>
                        {isCurrent ? (sortDir === 'asc' ? '▲' : '▼') : '↕'}
                      </span>
                    )}
                  </span>
                </th>
              )
            })}
          </tr>
        </thead>
        <tbody>
          {sortedRows.map((r, i) => (
            <tr key={i} className="border-t border-border transition-colors hover:bg-interactive-secondary/30">
              {columns.map((c) => (
                <td key={c.key} className={cn('py-2 tabular-nums', c.num ? 'text-right' : 'text-left')}>
                  {r[c.key]}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}
