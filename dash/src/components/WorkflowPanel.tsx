import type { ReactNode } from 'react'
import type { Current } from '@/lib/api'
import { fmtNum } from '@/lib/utils'

function fmtDuration(ms: number): string {
  if (!isFinite(ms) || ms < 0) return '—'
  if (ms < 1000) return `${Math.round(ms)}毫秒`
  const s = ms / 1000
  if (s < 10) return `${s.toFixed(1)}秒`
  if (s < 60) return `${Math.round(s)}秒`
  const m = Math.floor(s / 60)
  const rs = Math.round(s % 60)
  if (m < 60) return rs ? `${m}分${rs}秒` : `${m}分钟`
  const h = Math.floor(m / 60)
  const rm = m % 60
  return rm ? `${h}小时${rm}分` : `${h}小时`
}

export function hasWorkflowContent(c: Current): boolean {
  const w = c.workflow
  return (
    w?.correctionRate != null ||
    w?.medianTimeToFirstEditMs != null ||
    (w?.corrections ?? 0) > 0 ||
    c.pricingCoverage != null ||
    (c.topReworkedFiles?.length ?? 0) > 0
  )
}

function Row({ label, hint, value }: { label: string; hint?: string; value: ReactNode }) {
  return (
    <div className="flex items-baseline justify-between gap-3 text-sm">
      <span className="text-tertiary-foreground" title={hint}>
        {label}
      </span>
      <span className="shrink-0 tabular-nums">{value}</span>
    </div>
  )
}

export function WorkflowPanel({ current }: { current: Current }) {
  const w = current.workflow
  const reworked = current.topReworkedFiles ?? []
  const coverage = current.pricingCoverage

  const correction =
    w?.correctionRate == null ? (
      <span className="text-tertiary-foreground">—</span>
    ) : (
      <>
        <span className="font-medium text-foreground">{Math.round(w.correctionRate * 100)}%</span>
        <span className="text-tertiary-foreground"> · {fmtNum(w.corrections)} 次</span>
      </>
    )

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-col gap-2.5">
        <Row
          label="纠正率"
          hint="向助手提出纠正提示词的占比与总纠正次数"
          value={correction}
        />
        <Row
          label="首次修改耗时"
          hint="从发出提示词到第一次文件修改的中位数耗时"
          value={
            w?.medianTimeToFirstEditMs == null ? (
              <span className="text-tertiary-foreground">—</span>
            ) : (
              <span className="font-medium text-foreground">{fmtDuration(w.medianTimeToFirstEditMs)}</span>
            )
          }
        />
        {coverage != null && (
          <Row
            label="定价覆盖率"
            hint="已解析出准确单价的调用占比"
            value={<span className="font-medium text-foreground">{Math.floor(coverage * 100)}%</span>}
          />
        )}
      </div>

      {reworked.length > 0 && (
        <div className="border-t border-border pt-3">
          <div className="mb-2 text-[11px] font-medium uppercase tracking-wider text-tertiary-foreground">返工最多文件</div>
          <div className="flex flex-col gap-1.5">
            {reworked.slice(0, 8).map((f, i) => (
              <div key={`${f.path}:${i}`} className="flex items-baseline justify-between gap-3">
                <span className="truncate font-mono text-[12.5px] text-foreground" title={f.path}>
                  {f.path}
                </span>
                <span className="shrink-0 text-xs tabular-nums text-tertiary-foreground">
                  <span className="font-medium text-foreground">{fmtNum(f.edits)}</span> 次编辑 · {fmtNum(f.sessions)} 次会话
                </span>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  )
}
