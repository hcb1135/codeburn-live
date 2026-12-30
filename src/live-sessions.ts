/// "What is using the quota right now": sessions whose transcript was appended
/// inside a short liveness window, with the context each one is holding. Feeds
/// the optional `liveSessions` block of the menubar payload; the app renders
/// only what it finds here.
import { execFile } from 'node:child_process'
import { open, readdir, stat } from 'node:fs/promises'
import { homedir } from 'node:os'
import { basename, dirname, join } from 'node:path'
import { promisify } from 'node:util'
import { getClaudeConfigDirs, getDesktopSessionsDirs, claudeConfigSourceId, claudeDesktopSourceId } from './providers/claude.js'
import { getCachedAntigravityModel } from './providers/antigravity.js'
import { collectLiveDshInputs } from './providers/dsh.js'
import { kimicodeHomes, projectFromWorkDir, readState as readKimicodeState } from './providers/kimicode.js'
import { reportedContextWindow } from './context-tree.js'
import { modelRowKey } from './models.js'
import { isSqliteAvailable, openDatabase } from './sqlite.js'
import type { ApiUsage, AssistantMessageContent, JournalEntry } from './types.js'

export const LIVE_WINDOW_SECONDS = 600
/// 判定会话处于「正在生成中」的活跃窗口（秒）；超过此时间后实时速度不再计入总生成速度。
export const LIVE_GENERATING_WINDOW_SECONDS = 15

/// 夹限瞬时生成速度，过滤时间戳重叠或时钟抖动导致的异常尖峰。
function clampLiveTps(tokens: number, durationMs: number): number | undefined {
  if (!Number.isFinite(tokens) || tokens <= 0) return undefined
  if (!Number.isFinite(durationMs) || durationMs < 250 || durationMs > 10 * 60 * 1000) return undefined
  const tps = tokens / (durationMs / 1000)
  if (!Number.isFinite(tps) || tps < 0.5) return undefined
  return Math.round(Math.min(tps, 2000) * 10) / 10
}

// Antigravity 流式生成中（step_type=15, status=2）的实时字节增量采样表：
// 实测增量 protobuf step_payload 约 3.5~4.2 bytes/token，含约 450B 固定包头。
const AGY_STREAM_BYTES_PER_TOKEN = 4.0
const AGY_STREAM_HEADER_OVERHEAD_BYTES = 450
const AGY_STREAM_MIN_DT_MS = 250
const AGY_STREAM_STALL_EXPIRY_MS = 6_000
const EXITED_PROCESS_GRACE_MS = 5_000
const execFileAsync = promisify(execFile)

export type AgyStreamSample = {
  stepIdx: number
  anchorBytes: number
  anchorAtMs: number
  lastProgressAtMs: number
  smoothedTps: number
}

const antigravityStreamSamples = new Map<string, AgyStreamSample>()
type AgyDbMeta = {
  mtimeMs: number
  contextWindow: number | null
  project: string | null
  branch: string | null
}
const antigravityDbMetaCache = new Map<string, AgyDbMeta>()

/// 从 Antigravity SQLite `executor_metadata.data` protobuf 提取权威上下文上限（路径 #10.#2.#5，实测为 256000 / 512000）
export function parseAntigravityExecutorContextWindow(raw: Uint8Array | string | null | undefined): number | null {
  if (!raw) return null
  const buf = typeof raw === 'string' ? new TextEncoder().encode(raw) : raw
  const readVarint = (b: Uint8Array, pos: number): { val: bigint; next: number } | null => {
    let val = 0n
    let shift = 0n
    let i = pos
    while (i < b.length) {
      const byte = b[i++]!
      val |= BigInt(byte & 0x7f) << shift
      if ((byte & 0x80) === 0) return { val, next: i }
      shift += 7n
      if (shift > 63n) return null
    }
    return null
  }
  const findBytes = (b: Uint8Array, target: number): Uint8Array | null => {
    let off = 0
    while (off < b.length) {
      const tag = readVarint(b, off)
      if (!tag) return null
      off = tag.next
      const fn = Number(tag.val >> 3n)
      const wt = Number(tag.val & 7n)
      if (wt === 0) {
        const v = readVarint(b, off)
        if (!v) return null
        off = v.next
      } else if (wt === 2) {
        const l = readVarint(b, off)
        if (!l) return null
        off = l.next
        const len = Number(l.val)
        if (off + len > b.length) return null
        const slice = b.subarray(off, off + len)
        off += len
        if (fn === target) return slice
      } else if (wt === 1) off += 8
      else if (wt === 5) off += 4
      else return null
    }
    return null
  }
  const findVarint = (b: Uint8Array, target: number): number | null => {
    let off = 0
    while (off < b.length) {
      const tag = readVarint(b, off)
      if (!tag) return null
      off = tag.next
      const fn = Number(tag.val >> 3n)
      const wt = Number(tag.val & 7n)
      if (wt === 0) {
        const v = readVarint(b, off)
        if (!v) return null
        off = v.next
        if (fn === target) return Number(v.val)
      } else if (wt === 2) {
        const l = readVarint(b, off)
        if (!l) return null
        off = l.next + Number(l.val)
      } else if (wt === 1) off += 8
      else if (wt === 5) off += 4
      else return null
    }
    return null
  }
  const f10 = findBytes(buf, 10)
  if (!f10) return null
  const f2 = findBytes(f10, 2)
  if (!f2) return null
  const limit = findVarint(f2, 5)
  return limit !== null && limit >= 16_000 && limit <= 10_000_000 ? limit : null
}

function workspaceUriToProjectName(rawUri: string): string | null {
  const trimmed = rawUri.trim()
  if (!trimmed) return null
  const noQf = trimmed.split(/[?#]/, 1)[0] ?? trimmed
  const stripped = noQf.replace(/^file:\/\//i, '')
  let decoded = stripped
  try {
    decoded = decodeURIComponent(stripped)
  } catch {
    decoded = stripped
  }
  const parts = decoded.replace(/\\/g, '/').replace(/\/+$/, '').split('/').filter(Boolean)
  const last = parts[parts.length - 1]?.trim()
  return last || null
}

/// 从 Antigravity SQLite `trajectory_metadata_blob.data` protobuf 提取工作区项目名与 Git 分支
/// - 顶层 #1 (repeated): #1.#1 工作区 URI、#1.#2 git 根 URI、#1.#4 Git 分支
/// - 顶层 #7: 兜底工作区 URI
/// - 顶层 #18: 项目 ID，无工作区会话固定为 `"outside-of-project"`
export function parseAntigravityTrajectoryWorkspace(
  raw: Uint8Array | string | null | undefined,
): { project: string | null; branch: string | null } {
  if (!raw) return { project: null, branch: null }
  const buf = typeof raw === 'string' ? new TextEncoder().encode(raw) : raw
  const decoder = new TextDecoder('utf-8', { fatal: false })
  const readVarint = (b: Uint8Array, pos: number): { val: bigint; next: number } | null => {
    let val = 0n
    let shift = 0n
    let i = pos
    while (i < b.length) {
      const byte = b[i++]!
      val |= BigInt(byte & 0x7f) << shift
      if ((byte & 0x80) === 0) return { val, next: i }
      shift += 7n
      if (shift > 63n) return null
    }
    return null
  }
  const parseWorkspaceMsg = (b: Uint8Array): { project: string | null; branch: string | null } => {
    let off = 0
    let primaryUri: string | null = null
    let gitRootUri: string | null = null
    let branch: string | null = null
    while (off < b.length) {
      const tag = readVarint(b, off)
      if (!tag) break
      off = tag.next
      const fn = Number(tag.val >> 3n)
      const wt = Number(tag.val & 7n)
      if (wt === 0) {
        const v = readVarint(b, off)
        if (!v) break
        off = v.next
      } else if (wt === 2) {
        const l = readVarint(b, off)
        if (!l) break
        off = l.next
        const len = Number(l.val)
        if (off + len > b.length) break
        const slice = b.subarray(off, off + len)
        off += len
        const text = decoder.decode(slice).trim()
        if (text) {
          if (fn === 1 && primaryUri === null) primaryUri = text
          else if (fn === 2 && gitRootUri === null) gitRootUri = text
          else if (fn === 4 && branch === null) branch = text
        }
      } else if (wt === 1) off += 8
      else if (wt === 5) off += 4
      else break
    }
    const project =
      (primaryUri ? workspaceUriToProjectName(primaryUri) : null) ??
      (gitRootUri ? workspaceUriToProjectName(gitRootUri) : null)
    return { project, branch }
  }

  let off = 0
  const projects: string[] = []
  let branch: string | null = null
  let fallbackProject: string | null = null
  let isOutsideOfProject = false

  while (off < buf.length) {
    const tag = readVarint(buf, off)
    if (!tag) break
    off = tag.next
    const fn = Number(tag.val >> 3n)
    const wt = Number(tag.val & 7n)
    if (wt === 0) {
      const v = readVarint(buf, off)
      if (!v) break
      off = v.next
    } else if (wt === 2) {
      const l = readVarint(buf, off)
      if (!l) break
      off = l.next
      const len = Number(l.val)
      if (off + len > buf.length) break
      const slice = buf.subarray(off, off + len)
      off += len
      if (fn === 1) {
        const parsed = parseWorkspaceMsg(slice)
        if (parsed.project && !projects.some(x => x.toLowerCase() === parsed.project!.toLowerCase())) {
          projects.push(parsed.project)
        }
        if (branch === null && parsed.branch) branch = parsed.branch
      } else if (fn === 7 && fallbackProject === null) {
        fallbackProject = workspaceUriToProjectName(decoder.decode(slice))
      } else if (fn === 18) {
        if (decoder.decode(slice).trim() === 'outside-of-project') {
          isOutsideOfProject = true
        }
      }
    } else if (wt === 1) off += 8
    else if (wt === 5) off += 4
    else break
  }

  const project =
    projects.length === 1
      ? projects[0]!
      : projects.length > 1
        ? `${projects[0]!} +${projects.length - 1}`
        : fallbackProject ?? (isOutsideOfProject ? '无工作区' : null)

  return { project, branch }
}

function lookupAntigravityDbMeta(
  dbPath: string,
  key: string,
  mtimeMs: number,
): { contextWindow: number | null; project: string | null; branch: string | null } {
  const cached = antigravityDbMetaCache.get(key)
  if (cached && cached.mtimeMs === mtimeMs) {
    return { contextWindow: cached.contextWindow, project: cached.project, branch: cached.branch }
  }
  const prev = cached ?? { mtimeMs: 0, contextWindow: null, project: null, branch: null }
  if (!isSqliteAvailable()) {
    return { contextWindow: prev.contextWindow, project: prev.project, branch: prev.branch }
  }
  let db: ReturnType<typeof openDatabase> | null = null
  const result = {
    contextWindow: prev.contextWindow,
    project: prev.project,
    branch: prev.branch,
  }
  try {
    db = openDatabase(dbPath)
    try {
      const rows = db.query<{ data: Uint8Array | string | null }>(
        'SELECT data FROM executor_metadata ORDER BY idx DESC LIMIT 1',
      )
      const win = parseAntigravityExecutorContextWindow(rows[0]?.data)
      if (win !== null) result.contextWindow = win
    } catch {
      // executor_metadata 不存在或为空时不影响工作区读取
    }
    try {
      const rows = db.query<{ data: Uint8Array | string | null }>(
        "SELECT data FROM trajectory_metadata_blob ORDER BY (id = 'main') DESC LIMIT 1",
      )
      const ws = parseAntigravityTrajectoryWorkspace(rows[0]?.data)
      if (ws.project !== null) result.project = ws.project
      if (ws.branch !== null) result.branch = ws.branch
    } catch {
      // 旧库无 trajectory_metadata_blob 表时安全回退
    }
    if (antigravityDbMetaCache.size > 256) antigravityDbMetaCache.clear()
    antigravityDbMetaCache.set(key, { mtimeMs, ...result })
    return result
  } catch {
    return result
  } finally {
    db?.close()
  }
}

type AgyStepMetaInfo = {
  startMs: number
  endMs: number
  outputTokens: number
}

/// 从步骤 metadata protobuf 提取 #1 开始时间、#7/#8 结束时间与 #9.#3 输出总 token。
function parseAntigravityStepMetadata(raw: Uint8Array | string | null | undefined): AgyStepMetaInfo {
  const info: AgyStepMetaInfo = { startMs: 0, endMs: 0, outputTokens: 0 }
  if (!raw) return info
  const buf = typeof raw === 'string' ? new TextEncoder().encode(raw) : raw
  let offset = 0
  const readVarint = (b: Uint8Array, pos: number): { val: bigint; next: number } | null => {
    let val = 0n
    let shift = 0n
    let i = pos
    while (i < b.length) {
      const byte = b[i++]!
      val |= BigInt(byte & 0x7f) << shift
      if ((byte & 0x80) === 0) return { val, next: i }
      shift += 7n
      if (shift > 63n) return null
    }
    return null
  }
  const decodeTsSlice = (slice: Uint8Array): number => {
    const asText = new TextDecoder('utf-8', { fatal: false }).decode(slice)
    const parsed = Date.parse(asText)
    if (!Number.isNaN(parsed) && parsed > 0) return parsed
    let subOff = 0
    let secs: bigint | undefined
    let nanos = 0n
    while (subOff < slice.length) {
      const st = readVarint(slice, subOff)
      if (!st) break
      subOff = st.next
      const fn = Number(st.val >> 3n)
      const wt = Number(st.val & 7n)
      if (wt === 0) {
        const sv = readVarint(slice, subOff)
        if (!sv) break
        subOff = sv.next
        if (fn === 1) secs = sv.val
        else if (fn === 2) nanos = sv.val
      } else if (wt === 2) {
        const sl = readVarint(slice, subOff)
        if (!sl) break
        subOff = sl.next + Number(sl.val)
      } else if (wt === 1) subOff += 8
      else if (wt === 5) subOff += 4
      else break
    }
    if (secs !== undefined) {
      const ms = Number(secs) * 1000 + Math.floor(Number(nanos) / 1e6)
      if (Number.isSafeInteger(ms) && ms > 0) return ms
    }
    return 0
  }
  const decodeUsageOutput = (slice: Uint8Array): number => {
    let subOff = 0
    let totalOut: number | undefined
    let thinkingOut = 0
    let respOut = 0
    while (subOff < slice.length) {
      const st = readVarint(slice, subOff)
      if (!st) break
      subOff = st.next
      const fn = Number(st.val >> 3n)
      const wt = Number(st.val & 7n)
      if (wt === 0) {
        const sv = readVarint(slice, subOff)
        if (!sv) break
        subOff = sv.next
        const n = Number(sv.val)
        if (fn === 3) totalOut = n
        else if (fn === 9) thinkingOut = n
        else if (fn === 10) respOut = n
      } else if (wt === 2) {
        const sl = readVarint(slice, subOff)
        if (!sl) break
        subOff = sl.next + Number(sl.val)
      } else if (wt === 1) subOff += 8
      else if (wt === 5) subOff += 4
      else break
    }
    return totalOut ?? (thinkingOut + respOut)
  }

  while (offset < buf.length) {
    const tag = readVarint(buf, offset)
    if (!tag) break
    offset = tag.next
    const fieldNum = Number(tag.val >> 3n)
    const wireType = Number(tag.val & 7n)
    if (wireType === 0) {
      const v = readVarint(buf, offset)
      if (!v) break
      offset = v.next
      const n = Number(v.val)
      const ms = n < 1e12 ? n * 1000 : n
      if (fieldNum === 1 && info.startMs === 0) info.startMs = ms
      else if ((fieldNum === 7 || fieldNum === 8) && info.endMs === 0) info.endMs = ms
    } else if (wireType === 2) {
      const lenV = readVarint(buf, offset)
      if (!lenV) break
      const len = Number(lenV.val)
      offset = lenV.next
      if (offset + len > buf.length) break
      const slice = buf.subarray(offset, offset + len)
      offset += len
      if (fieldNum === 1 && info.startMs === 0) info.startMs = decodeTsSlice(slice)
      else if ((fieldNum === 7 || fieldNum === 8) && info.endMs === 0) info.endMs = decodeTsSlice(slice)
      else if (fieldNum === 9 && info.outputTokens === 0) info.outputTokens = decodeUsageOutput(slice)
    } else if (wireType === 1) offset += 8
    else if (wireType === 5) offset += 4
    else break
  }
  return info
}

/// 纯函数推进流式字节增量采样，防止短轮询吞字节、空轮询推高尖峰与停滞永不过期。
export function advanceAntigravityStreamSample(
  prev: AgyStreamSample | undefined,
  stepIdx: number,
  plen: number,
  startMs: number,
  nowMs: number,
): { tps: number | undefined; sample: AgyStreamSample; activeMs: number } {
  if (prev && prev.stepIdx === stepIdx) {
    const deltaBytes = plen - prev.anchorBytes
    const dtMs = nowMs - prev.anchorAtMs
    if (deltaBytes > 0 && dtMs >= AGY_STREAM_MIN_DT_MS) {
      const instant = clampLiveTps(deltaBytes / AGY_STREAM_BYTES_PER_TOKEN, dtMs)
      const nextSmooth = instant !== undefined
        ? (prev.smoothedTps > 0 ? Math.round((prev.smoothedTps * 0.35 + instant * 0.65) * 10) / 10 : instant)
        : prev.smoothedTps
      const sample: AgyStreamSample = {
        stepIdx,
        anchorBytes: plen,
        anchorAtMs: nowMs,
        lastProgressAtMs: nowMs,
        smoothedTps: nextSmooth,
      }
      return { tps: nextSmooth > 0 ? nextSmooth : undefined, sample, activeMs: nowMs }
    }
    if (deltaBytes > 0) {
      const sample: AgyStreamSample = { ...prev, lastProgressAtMs: nowMs }
      const fallback = prev.smoothedTps > 0
        ? prev.smoothedTps
        : (plen > AGY_STREAM_HEADER_OVERHEAD_BYTES && startMs > 0 && nowMs > startMs
          ? clampLiveTps((plen - AGY_STREAM_HEADER_OVERHEAD_BYTES) / AGY_STREAM_BYTES_PER_TOKEN, nowMs - startMs)
          : undefined)
      return { tps: fallback, sample, activeMs: nowMs }
    }
    const stallMs = nowMs - prev.lastProgressAtMs
    const tps = prev.smoothedTps > 0 && stallMs <= AGY_STREAM_STALL_EXPIRY_MS ? prev.smoothedTps : undefined
    return { tps, sample: prev, activeMs: prev.lastProgressAtMs }
  }

  const initialTps = plen > AGY_STREAM_HEADER_OVERHEAD_BYTES + 64 && startMs > 0 && nowMs > startMs
    ? clampLiveTps((plen - AGY_STREAM_HEADER_OVERHEAD_BYTES) / AGY_STREAM_BYTES_PER_TOKEN, nowMs - startMs)
    : undefined
  const sample: AgyStreamSample = {
    stepIdx,
    anchorBytes: plen,
    anchorAtMs: nowMs,
    lastProgressAtMs: nowMs,
    smoothedTps: initialTps ?? 0,
  }
  return { tps: initialTps, sample, activeMs: nowMs }
}

type AgySqliteProbe =
  | { kind: 'streaming'; tps: number | undefined; activeMs: number }
  | { kind: 'completed'; endMs: number; tps: number | undefined }

function inspectAntigravitySqliteStep(dbPath: string, key: string, nowMs: number): AgySqliteProbe | undefined {
  if (!isSqliteAvailable()) return undefined
  let db: ReturnType<typeof openDatabase> | null = null
  try {
    db = openDatabase(dbPath)
    const rows = db.query<{ idx: number; status: number; plen: number; metadata: Uint8Array | string | null }>(
      'SELECT idx, status, length(step_payload) AS plen, metadata FROM steps WHERE step_type = 15 ORDER BY idx DESC LIMIT 1',
    )
    const latest = rows[0]
    if (!latest) {
      antigravityStreamSamples.delete(key)
      return undefined
    }
    const meta = parseAntigravityStepMetadata(latest.metadata)
    if (latest.status === 2) {
      const plen = Number(latest.plen) || 0
      const { tps, sample, activeMs } = advanceAntigravityStreamSample(
        antigravityStreamSamples.get(key),
        latest.idx,
        plen,
        meta.startMs,
        nowMs,
      )
      antigravityStreamSamples.set(key, sample)
      for (const [k, v] of antigravityStreamSamples) {
        if (nowMs - v.lastProgressAtMs > 60_000) antigravityStreamSamples.delete(k)
      }
      return { kind: 'streaming', tps, activeMs }
    }

    antigravityStreamSamples.delete(key)
    const genWinMs = LIVE_GENERATING_WINDOW_SECONDS * 1000
    const tps = meta.outputTokens > 0 && meta.startMs > 0 && meta.endMs > meta.startMs && (nowMs - meta.endMs) <= genWinMs
      ? clampLiveTps(meta.outputTokens, meta.endMs - meta.startMs)
      : undefined
    return { kind: 'completed', endMs: meta.endMs, tps }
  } catch {
    return undefined
  } finally {
    db?.close()
  }
}

/// Only the tail of a live transcript is read, and it is scanned backwards only
/// as far as the last assistant turn. A long-running session's file reaches tens
/// of MB and this runs on every payload build; the fields we want (last model,
/// last usage, current branch) all sit at the end.
export const TAIL_BYTES = 256 * 1024

export type LiveSession = {
  id: string
  /// Provider catalog id, matching the dock ring the session runs under.
  provider: string
  /// For Claude sessions, the config directory (or Claude Desktop bucket) the
  /// transcript belongs to. Absent on non-Claude providers.
  claudeConfigSourceId?: string
  project: string
  /// Git branch of the last turn, the second half of the row's title. Null when
  /// the transcript never named one (non-Claude tools, or a non-repo cwd).
  branch: string | null
  /// Short display name of the model that answered last.
  model: string | null
  /// Tokens the next turn would resend, and the window they are measured against.
  /// Both null when the tail held no assistant usage, so the app omits the ring.
  contextTokens: number | null
  contextWindow: number | null
  startedAt: string
  lastActivityAt: string
  /// Seconds since this session last wrote, at the moment the payload was
  /// built. A session can be live but waiting on the user, which reads very
  /// differently from one that is generating.
  idleSeconds: number
  /// Number of active sub-agents folded into this parent session.
  subagentCount?: number
  /// Distinct models used by active sub-agents under this session.
  subagentModels?: string[]
  /// 实时生成速度（tok/s，含输出与思考/推理 token）；仅在近期活跃生成时上报。
  tokensPerSecond?: number
}

export type LiveSessionsBlock = {
  windowSeconds: number
  sessions: LiveSession[]
  /// 当前所有正在生成中 Agent 的实时生成总速度之和（tok/s，含输出与思考）。
  totalTokensPerSecond?: number
  /// 当前正在生成中的 Agent 会话数。
  activeGeneratingCount?: number
}

export type LiveSessionInput = {
  id: string
  provider: string
  claudeConfigSourceId?: string
  project: string
  branch: string | null
  model: string | null
  contextTokens: number | null
  contextWindow: number | null
  startedMs: number
  lastActivityMs: number
  /// Last-activity time of each sub-agent run belonging to this session.
  subagentActivityMs: number[]
  /// Models reported by active sub-agent runs belonging to this session.
  subagentModels?: string[]
  /// 该会话最近一步或正在流式输出中的生成速度（tok/s，含输出与思考 token）。
  tokensPerSecond?: number
  /// 该会话最新实质事件是否已明确进入结束态（如 DSH turn/end、Codex task_complete）。
  turnEnded?: boolean
}

/// Pure core: liveness and parent/sub-agent folding, newest first.
export function resolveLiveContextWindow(
  model: string | null | undefined,
  contextTokens: number | null | undefined,
  explicitWindow?: number | null,
): number | null {
  if (typeof explicitWindow === 'number' && Number.isFinite(explicitWindow) && explicitWindow > 0) {
    return explicitWindow
  }
  if (typeof contextTokens !== 'number' || !Number.isFinite(contextTokens) || contextTokens <= 0) {
    return null
  }
  const m = (model ?? '').toLowerCase()
  let inferred = 200_000
  if (m.includes('gemini')) {
    inferred = contextTokens > 1_050_000 ? 2_000_000 : 1_000_000
  } else if (
    m.includes('claude')
    || m.includes('opus')
    || m.includes('sonnet')
    || m.includes('haiku')
    || m.includes('fable')
    || m.includes('mythos')
  ) {
    inferred = reportedContextWindow(m, contextTokens)
  } else if (m.includes('deepseek')) {
    inferred = (m.includes('flash') || m.includes('v4') || contextTokens > 135_000) ? 1_000_000 : 128_000
  } else if (m.includes('glm-') || m.includes('glm4') || m.includes('glm5')) {
    inferred = contextTokens > 210_000 ? 1_000_000 : 200_000
  } else if (m.includes('gpt-6') || m.includes('gpt-5.4') || m.includes('gpt-5.5') || m.includes('gpt-5.6')) {
    inferred = contextTokens > 280_000 ? 1_000_000 : 272_000
  } else if (m.includes('gpt-5') || m.includes('o3') || m.includes('o4') || m.includes('codex')) {
    inferred = contextTokens > 220_000 ? 1_000_000 : 200_000
  } else if (m.includes('kimi') || m === 'k2' || m === 'k3' || m.startsWith('k2-') || m.startsWith('k3-')) {
    inferred = contextTokens > 260_000 ? 1_000_000 : 256_000
  }
  if (contextTokens > inferred) {
    if (contextTokens <= 200_000) return 200_000
    if (contextTokens <= 1_000_000) return 1_000_000
    return 2_000_000
  }
  return inferred
}

export function buildLiveSessions(
  inputs: LiveSessionInput[],
  nowMs: number,
  windowSeconds: number = LIVE_WINDOW_SECONDS,
): LiveSessionsBlock {
  const windowMs = windowSeconds * 1000
  const isLive = (ms: number) => ms > 0 && nowMs - ms <= windowMs
  // A session working through a sub-agent leaves its own transcript untouched
  // for as long as that agent runs, so its sub-agents count as its activity.
  const activityOf = (input: LiveSessionInput) => Math.max(input.lastActivityMs, ...input.subagentActivityMs)
  let totalTps = 0
  let activeGeneratingCount = 0
  const sessions = inputs
    .filter(input => isLive(activityOf(input)))
    .map(input => {
      const liveSubagents = input.subagentActivityMs.filter(ms => isLive(ms)).length
      const subModels = input.subagentModels ? [...new Set(input.subagentModels.filter(Boolean))] : []
      const lastMs = activityOf(input)
      const idleSeconds = Math.max(0, Math.round((nowMs - lastMs) / 1000))
      const rawTps = typeof input.tokensPerSecond === 'number' && Number.isFinite(input.tokensPerSecond) && input.tokensPerSecond > 0
        ? Math.round(input.tokensPerSecond * 10) / 10
        : undefined
      const isGenerating = idleSeconds <= LIVE_GENERATING_WINDOW_SECONDS
      if (isGenerating) {
        activeGeneratingCount += 1
        if (rawTps !== undefined) totalTps += rawTps
      }
      return {
        id: input.id,
        provider: input.provider,
        ...(input.claudeConfigSourceId ? { claudeConfigSourceId: input.claudeConfigSourceId } : {}),
        project: input.project,
        branch: input.branch,
        model: input.model,
        contextTokens: input.contextTokens,
        contextWindow: input.contextWindow,
        startedAt: new Date(input.startedMs).toISOString(),
        lastActivityAt: new Date(lastMs).toISOString(),
        idleSeconds,
        ...(liveSubagents > 0 ? { subagentCount: liveSubagents } : {}),
        ...(liveSubagents > 0 && subModels.length > 0 ? { subagentModels: subModels } : {}),
        ...(isGenerating && rawTps !== undefined ? { tokensPerSecond: rawTps } : {}),
      }
    })
    .sort((a, b) => b.lastActivityAt.localeCompare(a.lastActivityAt))
  const roundedTotal = Math.round(totalTps * 10) / 10
  return {
    windowSeconds,
    sessions,
    ...(roundedTotal > 0 ? { totalTokensPerSecond: roundedTotal } : {}),
    ...(activeGeneratingCount > 0 ? { activeGeneratingCount } : {}),
  }
}

async function readTail(filePath: string, maxBytes: number): Promise<string> {
  const handle = await open(filePath, 'r')
  try {
    const { size } = await handle.stat()
    const start = size > maxBytes ? size - maxBytes : 0
    const buffer = Buffer.alloc(size - start)
    if (buffer.length === 0) return ''
    await handle.read(buffer, 0, buffer.length, start)
    const text = buffer.toString('utf8')
    // A mid-file start almost certainly lands inside a line; drop that fragment.
    return start > 0 ? text.slice(text.indexOf('\n') + 1) : text
  } finally {
    await handle.close()
  }
}

/// Tokens the next request would carry: everything the model reads back plus
/// what it just wrote. Mirrors the reported-context sum in context-tree.ts.
function contextOf(usage: ApiUsage): number {
  return (usage.input_tokens ?? 0)
    + (usage.cache_read_input_tokens ?? 0)
    + (usage.cache_creation_input_tokens ?? 0)
    + (usage.output_tokens ?? 0)
}

function assistantMessage(entry: JournalEntry): AssistantMessageContent | null {
  const message = entry.message
  if (!message || typeof message !== 'object') return null
  const candidate = message as Partial<AssistantMessageContent>
  if (candidate.role !== 'assistant' || !candidate.usage) return null
  return candidate as AssistantMessageContent
}

type ScannedFile = {
  sessionId: string
  cwd: string
  isSidechain: boolean
  branch: string | null
  model: string | null
  contextTokens: number | null
  contextWindow: number | null
  tokensPerSecond?: number
}

/// Reads one live transcript tail and walks it backwards, stopping at the last
/// assistant turn. Never throws: an unreadable or unexpected file yields a bare
/// record rather than taking the payload down.
export async function scanTranscript(filePath: string): Promise<ScannedFile> {
  const result: ScannedFile = {
    sessionId: basename(filePath).replace(/\.jsonl$/, ''),
    cwd: '',
    isSidechain: false,
    branch: null,
    model: null,
    contextTokens: null,
    contextWindow: null,
  }
  let text = ''
  try {
    text = await readTail(filePath, TAIL_BYTES)
  } catch {
    return result
  }
  const lines = text.split('\n')
  let needsIdentity = true
  let needsUsage = true
  let latestAssistantOut = 0
  let latestAssistantEndMs = 0
  let latestAssistantStartMs = 0
  let latestAssistantMsgId: string | null = null
  // Backwards: the newest turn wins for every field, so the first hit going up
  // is the answer and there is no reason to parse the rest of the tail.
  for (let index = lines.length - 1; index >= 0; index -= 1) {
    if (!needsIdentity && !needsUsage && latestAssistantStartMs > 0) break
    const line = lines[index]
    if (!line || !line.trim()) continue
    let entry: JournalEntry
    try {
      entry = JSON.parse(line) as JournalEntry
    } catch {
      continue
    }
    const entryMs = typeof entry.timestamp === 'string' ? Date.parse(entry.timestamp) : Number.NaN
    if (needsIdentity) {
      if (typeof entry.sessionId === 'string' && entry.sessionId) result.sessionId = entry.sessionId
      if (typeof entry.cwd === 'string' && entry.cwd) result.cwd = entry.cwd
      if (entry.isSidechain === true) result.isSidechain = true
      if (typeof entry.gitBranch === 'string' && entry.gitBranch) result.branch = entry.gitBranch
      // cwd and branch travel together on every user/assistant entry, so one
      // entry carrying them settles identity.
      if (result.cwd && result.branch) needsIdentity = false
    }
    const assistant = assistantMessage(entry)
    if (!needsUsage) {
      // 同 message.id 的分片共享累计 output_tokens，必须跳过同一条消息的早期分片，回溯到消息开始前的上一事件
      if (latestAssistantOut > 0 && latestAssistantStartMs === 0 && Number.isFinite(entryMs)) {
        const msgId = (assistant as { id?: string } | null)?.id ?? null
        if (assistant && latestAssistantMsgId && msgId === latestAssistantMsgId) {
          continue
        }
        if (entryMs < latestAssistantEndMs) {
          latestAssistantStartMs = entryMs
        }
      }
      continue
    }
    if (!assistant) continue
    const context = contextOf(assistant.usage)
    if (context <= 0) continue
    result.contextTokens = context
    const rawModel = typeof assistant.model === 'string' ? assistant.model : ''
    if (rawModel) result.model = modelRowKey(rawModel)
    // ponytail: the window comes from this one turn, so a session that compacted
    // below 220k on a 1M model reads as 200k until its next big turn. Track a
    // running max again if that misreport ever matters.
    result.contextWindow = reportedContextWindow(rawModel, context)
    // Claude 的 output_tokens 已包含思考(thinking)与正文输出
    const outTok = assistant.usage.output_tokens ?? 0
    if (outTok > 0 && Number.isFinite(entryMs)) {
      latestAssistantOut = outTok
      latestAssistantEndMs = entryMs
      latestAssistantMsgId = (assistant as { id?: string }).id ?? null
    }
    needsUsage = false
  }
  if (latestAssistantOut > 0 && latestAssistantEndMs > latestAssistantStartMs && latestAssistantStartMs > 0) {
    result.tokensPerSecond = clampLiveTps(latestAssistantOut, latestAssistantEndMs - latestAssistantStartMs)
  }
  return result
}

/// Claude nests sub-agent transcripts under their parent's own directory
/// (`<parent-session-id>/subagents/...`), so the parent file is that directory
/// plus `.jsonl`. Returns null for any other shape.
function parentTranscriptPath(sidechainPath: string): string | null {
  const normalized = sidechainPath.replace(/\\/g, '/')
  const marker = normalized.lastIndexOf('/subagents/')
  if (marker <= 0) return null
  return `${sidechainPath.slice(0, marker)}.jsonl`
}

type FileTimes = { path: string; mtimeMs: number; birthtimeMs: number; sourceId: string }

/// Transcript roots, straight from the Claude config rather than through the
/// provider registry. `discoverAllSessions` walks every provider's tree and
/// costs about half a second on a large history; this block only ever reads
/// Claude transcripts, and it runs on every payload build. Each root carries
/// the config source id its transcripts belong to.
async function transcriptRoots(): Promise<Array<{ root: string; sourceId: string }>> {
  const configured = await getClaudeConfigDirs().catch(() => [])
  return [
    ...configured.map(dir => ({ root: join(dir, 'projects'), sourceId: claudeConfigSourceId(dir) })),
    ...getDesktopSessionsDirs().map(dir => ({ root: dir, sourceId: claudeDesktopSourceId(dir) })),
  ]
}

/// Every transcript touched inside the window. One recursive listing per root,
/// then a stat per file: nothing is opened until it is known to be live.
async function liveTranscripts(nowMs: number, windowMs: number): Promise<FileTimes[]> {
  const paths: Array<{ path: string; sourceId: string }> = []
  for (const { root, sourceId } of await transcriptRoots()) {
    const entries = await readdir(root, { recursive: true, withFileTypes: true }).catch(() => [])
    for (const entry of entries) {
      if (!entry.isFile() || !entry.name.endsWith('.jsonl')) continue
      paths.push({ path: join(entry.parentPath, entry.name), sourceId })
    }
  }
  const stats = await Promise.all(paths.map(async ({ path, sourceId }) => {
    const info = await stat(path).catch(() => null)
    if (!info?.isFile()) return null
    if (nowMs - info.mtimeMs > windowMs) return null
    return { path, mtimeMs: info.mtimeMs, birthtimeMs: info.birthtimeMs || info.mtimeMs, sourceId }
  }))
  return stats.filter((entry): entry is FileTimes => entry !== null)
}

/// Walks the live transcripts and builds the pure-core inputs. Sidechain
/// (sub-agent) transcripts fold into their parent session: they keep it alive
/// while it waits on them.
export async function collectLiveSessionInputs(
  nowMs: number,
  windowSeconds: number,
): Promise<LiveSessionInput[]> {
  const windowMs = windowSeconds * 1000
  const inputs = new Map<string, LiveSessionInput>()
  type PendingSidechain = { sessionId: string; mtimeMs: number; path: string; sourceId: string; model: string | null; tokensPerSecond?: number }
  const pendingSidechains: PendingSidechain[] = []

  const toInput = (scan: ScannedFile, times: FileTimes, fallbackProject: string): LiveSessionInput => ({
    id: scan.sessionId,
    provider: 'claude',
    claudeConfigSourceId: times.sourceId,
    project: scan.cwd ? basename(scan.cwd) : fallbackProject,
    branch: scan.branch,
    model: scan.model,
    contextTokens: scan.contextTokens,
    contextWindow: scan.contextWindow,
    startedMs: times.birthtimeMs,
    lastActivityMs: times.mtimeMs,
    subagentActivityMs: [],
    ...(scan.tokensPerSecond !== undefined ? { tokensPerSecond: scan.tokensPerSecond } : {}),
  })

  /// A parent whose own transcript is idle because its sub-agent is doing the
  /// work. Its file is not live, so read it here to recover its details. The
  /// parent lives in the same transcript tree as the sidechain, so it carries
  /// the sidechain's config source id.
  const loadIdleParent = async (sidechain: PendingSidechain): Promise<LiveSessionInput | null> => {
    const parentPath = parentTranscriptPath(sidechain.path)
    if (!parentPath) return null
    const info = await stat(parentPath).catch(() => null)
    if (!info?.isFile()) return null
    const scan = await scanTranscript(parentPath)
    return toInput(
      scan,
      { path: parentPath, mtimeMs: info.mtimeMs, birthtimeMs: info.birthtimeMs || info.mtimeMs, sourceId: sidechain.sourceId },
      basename(parentPath).replace(/\.jsonl$/, ''),
    )
  }

  for (const file of await liveTranscripts(nowMs, windowMs)) {
    const scan = await scanTranscript(file.path)
    const isSubagentPath = /[\\/]subagents[\\/]/i.test(file.path)
    if (scan.isSidechain || isSubagentPath) {
      pendingSidechains.push({
        sessionId: scan.sessionId,
        mtimeMs: file.mtimeMs,
        path: file.path,
        sourceId: file.sourceId,
        model: scan.model,
        tokensPerSecond: scan.tokensPerSecond,
      })
      continue
    }
    inputs.set(scan.sessionId, toInput(scan, file, basename(file.path).replace(/\.jsonl$/, '')))
  }

  // Claude writes the PARENT session id into every sidechain line, so the scan's
  // session id is the parent to attach to.
  const subTpsByParent = new Map<string, number>()
  for (const sidechain of pendingSidechains) {
    let parent = inputs.get(sidechain.sessionId)
    if (!parent) {
      const recovered = await loadIdleParent(sidechain)
      if (!recovered) continue
      parent = recovered
      inputs.set(parent.id, parent)
    }
    parent.subagentActivityMs.push(sidechain.mtimeMs)
    if (sidechain.model) {
      parent.subagentModels = parent.subagentModels ?? []
      parent.subagentModels.push(sidechain.model)
    }
    // 累加所有正在生成中的子智能体速度（避免父会话空闲时多子智能体互相覆盖）
    if (sidechain.tokensPerSecond && nowMs - sidechain.mtimeMs <= LIVE_GENERATING_WINDOW_SECONDS * 1000) {
      subTpsByParent.set(parent.id, (subTpsByParent.get(parent.id) ?? 0) + sidechain.tokensPerSecond)
    }
  }
  for (const [parentId, subSum] of subTpsByParent) {
    const parent = inputs.get(parentId)
    if (!parent) continue
    const parentActive = nowMs - parent.lastActivityMs <= LIVE_GENERATING_WINDOW_SECONDS * 1000
    const base = parentActive ? (parent.tokensPerSecond ?? 0) : 0
    parent.tokensPerSecond = Math.round((base + subSum) * 10) / 10
  }

  const [kimiInputs, dshInputs, antigravityInputs, codexInputs, zcodeInputs] = await Promise.all([
    collectKimicodeInputs(nowMs, windowMs),
    collectLiveDshInputs(nowMs, windowMs),
    collectLiveAntigravityInputs(nowMs, windowMs),
    collectLiveCodexInputs(nowMs, windowMs),
    collectLiveZcodeInputs(nowMs, windowMs),
  ])
  for (const d of dshInputs) {
    if (d.contextWindow == null && d.contextTokens != null && d.contextTokens > 0) {
      d.contextWindow = resolveLiveContextWindow(d.model, d.contextTokens)
    }
  }
  return [...inputs.values(), ...kimiInputs, ...dshInputs, ...antigravityInputs, ...codexInputs, ...zcodeInputs]
}

/// What the tail of the main wire file says about the session: the model it
/// last asked for, the context Kimi itself measured after the last turn, and
/// the window it asked for. Tail-only, like the Claude scanner: a running wire
/// file reaches tens of MB and only the end matters.
async function kimicodeTail(
  wirePath: string,
  nowMs: number,
): Promise<{ model: string | null; contextTokens: number | null; contextWindow: number | null; tokensPerSecond?: number }> {
  const out: { model: string | null; contextTokens: number | null; contextWindow: number | null; tokensPerSecond?: number } = {
    model: null,
    contextTokens: null,
    contextWindow: null,
  }
  let text = ''
  try {
    text = await readTail(wirePath, TAIL_BYTES)
  } catch {
    return out
  }
  const lines = text.split('\n')
  let latestOut = 0
  let latestOutMs = 0
  let reqStartMs = 0
  for (let index = lines.length - 1; index >= 0; index -= 1) {
    const line = lines[index]
    if (!line || !line.trim()) continue
    let record: { type?: unknown; model?: unknown; maxTokens?: unknown; tokens?: unknown; time?: unknown; usage?: { output?: unknown; output_tokens?: unknown } }
    try {
      record = JSON.parse(line) as typeof record
    } catch {
      continue
    }
    const rawTime = typeof record.time === 'number' && Number.isFinite(record.time) && record.time > 0
      ? (record.time < 1e12 ? record.time * 1000 : record.time)
      : 0
    if (record.type === 'llm.request') {
      if (out.model === null) {
        if (typeof record.model === 'string' && record.model) out.model = record.model
        if (typeof record.maxTokens === 'number' && record.maxTokens > 0) out.contextWindow = record.maxTokens
      }
      if (latestOut > 0 && reqStartMs === 0 && rawTime > 0 && rawTime < latestOutMs) {
        reqStartMs = rawTime
      }
    } else if (record.type === 'usage.record' && latestOut === 0) {
      const o = typeof record.usage?.output === 'number'
        ? record.usage.output
        : (typeof record.usage?.output_tokens === 'number' ? record.usage.output_tokens : 0)
      if (o > 0 && rawTime > 0) {
        latestOut = o
        latestOutMs = rawTime
      }
    } else if (record.type === 'token_counting.measured' && out.contextTokens === null) {
      if (typeof record.tokens === 'number' && record.tokens >= 0) out.contextTokens = record.tokens
    }
    if (out.model !== null && out.contextTokens !== null && reqStartMs > 0) break
  }
  if (latestOut > 0 && reqStartMs > 0 && latestOutMs > reqStartMs && (nowMs - latestOutMs) <= LIVE_GENERATING_WINDOW_SECONDS * 1000) {
    out.tokensPerSecond = clampLiveTps(latestOut, latestOutMs - reqStartMs)
  }
  // A measurement without a window (or the reverse) draws nothing; the app
  // needs both to size the ring.
  if (out.contextTokens === null || out.contextWindow === null) { out.contextTokens = null; out.contextWindow = null }
  return out
}

/// Kimi Code keeps a directory per session, the session's own turns in
/// `agents/main/wire.jsonl` and every sub-agent in a sibling agent directory.
/// A missing or unreadable store is silent: no Kimi install means no rows.
export async function collectKimicodeInputs(
  nowMs: number,
  windowMs: number,
  roots: string[] = kimicodeHomes(),
): Promise<LiveSessionInput[]> {
  // Walked level by level rather than recursively: an agent directory also
  // holds `blobs` and `file-history` trees, and descending into those turns a
  // two-thousand-file scan into an eighteen-thousand-entry one.
  const subdirectories = async (path: string): Promise<string[]> =>
    (await readdir(path, { withFileTypes: true }).catch(() => []))
      .filter(entry => entry.isDirectory())
      .map(entry => join(path, entry.name))

  const paths: string[] = []
  await Promise.all(roots.map(async root => {
    await Promise.all((await subdirectories(join(root, 'sessions'))).map(async workDir => {
      await Promise.all((await subdirectories(workDir)).map(async sessionDir => {
        for (const agent of await subdirectories(join(sessionDir, 'agents'))) {
          paths.push(join(agent, 'wire.jsonl'))
        }
      }))
    }))
  }))

  const bySession = new Map<string, { mainMs: number; subagentMs: number[] }>()
  await Promise.all(paths.map(async path => {
    const info = await stat(path).catch(() => null)
    if (!info?.isFile()) return
    const sessionDir = dirname(dirname(dirname(path)))
    const agents = bySession.get(sessionDir) ?? { mainMs: 0, subagentMs: [] }
    if (basename(dirname(path)) === 'main') agents.mainMs = info.mtimeMs
    else if (nowMs - info.mtimeMs <= windowMs) agents.subagentMs.push(info.mtimeMs)
    bySession.set(sessionDir, agents)
  }))

  const inputs: LiveSessionInput[] = []
  for (const [sessionDir, agents] of bySession) {
    const mainIsLive = agents.mainMs > 0 && nowMs - agents.mainMs <= windowMs
    if (!mainIsLive && agents.subagentMs.length === 0) continue
    const state = await readKimicodeState(sessionDir)
    // `createdAt` is absent on stores that never wrote it; the state file itself
    // is created with the session, so its birthtime is the same moment.
    const birthtimeMs = state.createdAtMs
      ? 0
      : (await stat(join(sessionDir, 'state.json')).catch(() => null))?.birthtimeMs ?? 0
    const tail = await kimicodeTail(join(sessionDir, 'agents', 'main', 'wire.jsonl'), nowMs)
    inputs.push({
      id: basename(sessionDir).replace(/^session_/, ''),
      provider: 'kimicode',
      project: projectFromWorkDir(state.cwd || state.workDir || '', basename(dirname(sessionDir))),
      branch: null,
      model: tail.model,
      contextTokens: tail.contextTokens,
      contextWindow: tail.contextWindow,
      startedMs: state.createdAtMs || birthtimeMs,
      lastActivityMs: agents.mainMs,
      subagentActivityMs: agents.subagentMs,
      ...(tail.tokensPerSecond !== undefined ? { tokensPerSecond: tail.tokensPerSecond } : {}),
    })
  }
  return inputs
}

async function collectLiveAntigravityInputs(
  nowMs: number,
  windowMs: number,
  home: string = homedir(),
): Promise<LiveSessionInput[]> {
  const variants: Array<{ dirName: string; projectLabel: string }> = [
    { dirName: 'antigravity', projectLabel: 'antigravity' },
    { dirName: 'antigravity-cli', projectLabel: 'antigravity-cli' },
    { dirName: 'antigravity-ide', projectLabel: 'antigravity-ide' },
  ]

  const sessions = new Map<string, {
    id: string
    dirName: string
    projectLabel: string
    mtimeMs: number
    birthtimeMs: number
  }>()

  await Promise.all(variants.map(async v => {
    const convDir = join(home, '.gemini', v.dirName, 'conversations')
    const entries = await readdir(convDir, { withFileTypes: true }).catch(() => [])
    await Promise.all(entries.map(async entry => {
      if (!entry.isFile()) return
      // 严格排除 .db-shm：SQLite 只读打开会刷新 -shm mtime 导致自激假“生成中”
      const match = /^(.+?)\.(db-wal|db|pb)$/i.exec(entry.name)
      if (!match) return
      const cascadeId = match[1]!
      const ext = match[2]!.toLowerCase()
      const filePath = join(convDir, entry.name)
      const info = await stat(filePath).catch(() => null)
      if (!info?.isFile()) return
      // 0 字节 .db-wal 是 checkpoint 截断后的空文件，不代表活跃写入
      if (ext === 'db-wal' && info.size === 0) return
      if (nowMs - info.mtimeMs > windowMs) return

      const key = `${v.dirName}:${cascadeId}`
      const existing = sessions.get(key)
      const birth = info.birthtimeMs || info.mtimeMs
      if (!existing) {
        sessions.set(key, {
          id: cascadeId,
          dirName: v.dirName,
          projectLabel: v.projectLabel,
          mtimeMs: info.mtimeMs,
          birthtimeMs: birth,
        })
      } else {
        if (info.mtimeMs > existing.mtimeMs) existing.mtimeMs = info.mtimeMs
        if (birth < existing.birthtimeMs) existing.birthtimeMs = birth
      }
    }))
  }))

  const inputs: LiveSessionInput[] = []
  await Promise.all([...sessions.values()].map(async s => {
    const transcriptPath = join(home, '.gemini', s.dirName, 'brain', s.id, '.system_generated', 'logs', 'transcript.jsonl')
    const tInfo = await stat(transcriptPath).catch(() => null)
    // Require a live transcript.jsonl so background .pb/.db timestamp touches
    // without real conversation activity do not appear as active tasks.
    if (!tInfo?.isFile() || nowMs - tInfo.mtimeMs > windowMs) return

    let model: string | null = null
    let contextTokens: number | null = null
    let transcriptTps: number | undefined
    let lastActivityMs = Math.max(s.mtimeMs, tInfo.mtimeMs)
    const genWinMs = LIVE_GENERATING_WINDOW_SECONDS * 1000

    const tail = await readTail(transcriptPath, TAIL_BYTES).catch(() => '')
    const lines = tail.split('\n')
    let nextStepMs: number | null = null
    for (let i = lines.length - 1; i >= 0; i -= 1) {
      const line = lines[i]
      if (!line || !line.trim()) continue
      let rec: { type?: unknown; created_at?: unknown; model?: unknown; input_tokens?: unknown; cache_read_tokens?: unknown; cache_write_tokens?: unknown; output_tokens?: unknown }
      try {
        rec = JSON.parse(line) as typeof rec
      } catch {
        continue
      }
      const recType = typeof rec.type === 'string' ? rec.type : ''
      const createdMs = typeof rec.created_at === 'string' ? Date.parse(rec.created_at) : Number.NaN
      if (model === null && typeof rec.model === 'string' && rec.model) {
        model = rec.model
      }
      if (contextTokens === null && typeof rec.input_tokens === 'number') {
        const inp = typeof rec.input_tokens === 'number' ? rec.input_tokens : 0
        const cache = typeof rec.cache_read_tokens === 'number' ? rec.cache_read_tokens : 0
        const cacheW = typeof rec.cache_write_tokens === 'number' ? rec.cache_write_tokens : 0
        const out = typeof rec.output_tokens === 'number' ? rec.output_tokens : 0
        if (inp + cache + cacheW + out > 0) contextTokens = inp + cache + cacheW + out
      }
      if (transcriptTps === undefined && recType === 'PLANNER_RESPONSE' && typeof rec.output_tokens === 'number' && rec.output_tokens > 0 && Number.isFinite(createdMs)) {
        const endMs = nextStepMs !== null && nextStepMs > createdMs
          ? nextStepMs
          : (tInfo.mtimeMs > createdMs ? tInfo.mtimeMs : 0)
        if (endMs > createdMs && (nowMs - endMs) <= genWinMs) {
          transcriptTps = clampLiveTps(rec.output_tokens, endMs - createdMs)
        }
      }
      // USER_INPUT 往往间隔数分钟，不能作为上一条 PLANNER_RESPONSE 的结束时间戳
      if (recType !== 'USER_INPUT') {
        if (Number.isFinite(createdMs)) nextStepMs = createdMs
      } else {
        nextStepMs = null
      }
      if (model !== null && contextTokens !== null && transcriptTps !== undefined) break
    }

    const dbPath = join(home, '.gemini', s.dirName, 'conversations', `${s.id}.db`)
    let tokensPerSecond = transcriptTps
    if (nowMs - lastActivityMs <= genWinMs) {
      const probe = inspectAntigravitySqliteStep(dbPath, `${s.dirName}:${s.id}`, nowMs)
      if (probe?.kind === 'streaming') {
        tokensPerSecond = probe.tps
        if (probe.activeMs > lastActivityMs) lastActivityMs = probe.activeMs
      } else if (probe?.kind === 'completed' && probe.endMs > 0) {
        tokensPerSecond = probe.tps
      }
    }

    if (model === null) {
      model = await getCachedAntigravityModel(s.id)
    }

    const dbMeta = lookupAntigravityDbMeta(dbPath, `${s.dirName}:${s.id}`, s.mtimeMs)

    inputs.push({
      id: s.id,
      provider: 'antigravity',
      project: dbMeta.project ?? s.projectLabel,
      branch: dbMeta.branch,
      model,
      contextTokens,
      contextWindow: resolveLiveContextWindow(model, contextTokens, dbMeta.contextWindow),
      startedMs: s.birthtimeMs,
      lastActivityMs,
      subagentActivityMs: [],
      ...(tokensPerSecond !== undefined ? { tokensPerSecond } : {}),
    })
  }))

  return inputs
}

export function parseCodexTail(tail: string): {
  model: string | null
  contextTokens: number | null
  contextWindow: number | null
  tailTimestampMs: number
  latestEndMs: number
  tokensPerSecond?: number
  turnEnded: boolean
} {
  let model: string | null = null
  let contextTokens: number | null = null
  let contextWindow: number | null = null
  let tailTimestampMs = 0
  let latestOutTokens = 0
  let latestOutEndMs = 0
  let latestOutStartMs = 0
  let fallbackTcOut = 0
  let fallbackTcEndMs = 0
  let fallbackTcStartMs = 0
  let sawFirstEvent = false
  let turnEnded = false

  const lines = tail.split('\n')
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    const line = lines[i]
    if (!line || !line.trim()) continue
    let rec: {
      timestamp?: unknown
      type?: unknown
      payload?: {
        type?: unknown
        role?: unknown
        model?: unknown
        usage?: { total_tokens?: unknown; output_tokens?: unknown }
        info?: {
          model_context_window?: unknown
          last_token_usage?: { total_tokens?: unknown; output_tokens?: unknown }
        } | null
      }
    }
    try {
      rec = JSON.parse(line) as typeof rec
    } catch {
      continue
    }
    const parsedTs = typeof rec.timestamp === 'string' ? Date.parse(rec.timestamp) : Number.NaN
    const recType = typeof rec.type === 'string' ? rec.type : ''
    const ptype = typeof rec.payload?.type === 'string' ? rec.payload.type : ''

    if (!sawFirstEvent) {
      sawFirstEvent = true
      if (recType === 'event_msg' && ptype === 'task_complete') turnEnded = true
    }
    if (tailTimestampMs === 0 && Number.isFinite(parsedTs)) {
      tailTimestampMs = parsedTs
    }
    if (model === null && typeof rec.payload?.model === 'string' && rec.payload.model) {
      model = rec.payload.model
    }
    if (contextTokens === null) {
      const tot = rec.payload?.info?.last_token_usage?.total_tokens ?? rec.payload?.usage?.total_tokens
      if (typeof tot === 'number') contextTokens = tot
    }
    if (contextWindow === null) {
      const cw = rec.payload?.info?.model_context_window
      if (typeof cw === 'number' && Number.isFinite(cw) && cw > 0) contextWindow = cw
    }

    const isBoundary = (ts: number, endMs: number): boolean => {
      if (ts >= endMs - 50) return false
      if (recType === 'turn_context' || recType === 'token_usage_record') return true
      if (recType === 'response_item') {
        if (ptype === 'custom_tool_call_output' || ptype === 'function_call_output') return true
        if (ptype === 'message' && rec.payload?.role === 'user') return true
      }
      if (recType === 'event_msg') {
        if (
          ptype === 'task_started'
          || ptype === 'user_message'
          || ptype === 'exec_command_end'
          || ptype === 'mcp_tool_call_end'
          || ptype === 'patch_apply_end'
        ) return true
        if (ptype === 'token_count' && rec.payload?.info) return true
      }
      return false
    }

    // 优先使用精确落盘的 token_usage_record（避免被工具耗时延迟的 token_count 以及 1~2ms 邻行误判）
    if (latestOutTokens === 0 && recType === 'token_usage_record' && typeof rec.payload?.usage?.output_tokens === 'number' && rec.payload.usage.output_tokens > 0 && Number.isFinite(parsedTs)) {
      latestOutTokens = rec.payload.usage.output_tokens
      latestOutEndMs = parsedTs
    } else if (latestOutTokens > 0 && latestOutStartMs === 0 && Number.isFinite(parsedTs) && isBoundary(parsedTs, latestOutEndMs)) {
      latestOutStartMs = parsedTs
    }

    if (latestOutTokens === 0 && fallbackTcOut === 0 && recType === 'event_msg' && ptype === 'token_count' && typeof rec.payload?.info?.last_token_usage?.output_tokens === 'number' && rec.payload.info.last_token_usage.output_tokens > 0 && Number.isFinite(parsedTs)) {
      fallbackTcOut = rec.payload.info.last_token_usage.output_tokens
      fallbackTcEndMs = parsedTs
    } else if (latestOutTokens === 0 && fallbackTcOut > 0 && fallbackTcStartMs === 0 && Number.isFinite(parsedTs) && isBoundary(parsedTs, fallbackTcEndMs)) {
      fallbackTcStartMs = parsedTs
    }

    if (tailTimestampMs > 0 && model !== null && contextTokens !== null && contextWindow !== null && (latestOutStartMs > 0 || (latestOutTokens === 0 && fallbackTcStartMs > 0))) break
  }

  const outTok = latestOutTokens > 0 ? latestOutTokens : fallbackTcOut
  const endMs = latestOutTokens > 0 ? latestOutEndMs : fallbackTcEndMs
  const startMs = latestOutTokens > 0 ? latestOutStartMs : fallbackTcStartMs
  const tokensPerSecond = outTok > 0 && endMs > startMs && startMs > 0
    ? clampLiveTps(outTok, endMs - startMs)
    : undefined

  return { model, contextTokens, contextWindow, tailTimestampMs, latestEndMs: endMs, tokensPerSecond, turnEnded }
}

async function collectLiveCodexInputs(
  nowMs: number,
  windowMs: number,
  codexHome: string = process.env['CODEX_HOME'] || join(homedir(), '.codex'),
): Promise<LiveSessionInput[]> {
  const sessionsRoot = join(codexHome, 'sessions')
  const dayDirs: string[] = []
  for (const offsetDays of [0, 1, 2, 3, 4, 5, 6]) {
    const d = new Date(nowMs - offsetDays * 86_400_000)
    const yyyy = String(d.getFullYear())
    const mm = String(d.getMonth() + 1).padStart(2, '0')
    const dd = String(d.getDate()).padStart(2, '0')
    dayDirs.push(join(sessionsRoot, yyyy, mm, dd))
  }

  const candidateFiles: Array<{ path: string; name: string; mtimeMs: number; birthtimeMs: number }> = []
  await Promise.all(dayDirs.map(async dir => {
    const entries = await readdir(dir, { withFileTypes: true }).catch(() => [])
    await Promise.all(entries.map(async entry => {
      if (!entry.isFile() || !entry.name.startsWith('rollout-') || !entry.name.endsWith('.jsonl')) return
      const filePath = join(dir, entry.name)
      const info = await stat(filePath).catch(() => null)
      if (!info?.isFile()) return
      // Windows NTFS delays directory LastWriteTime updates while a handle
      // stays open for hours, so check tail record timestamps for today/yesterday files.
      candidateFiles.push({
        path: filePath,
        name: entry.name,
        mtimeMs: info.mtimeMs,
        birthtimeMs: info.birthtimeMs || info.mtimeMs,
      })
    }))
  }))

  const inputs: LiveSessionInput[] = []
  const genWinMs = LIVE_GENERATING_WINDOW_SECONDS * 1000
  await Promise.all(candidateFiles.map(async f => {
    const tail = await readTail(f.path, TAIL_BYTES).catch(() => '')
    const parsed = parseCodexTail(tail)
    const lastActivityMs = Math.max(f.mtimeMs, parsed.tailTimestampMs)
    if (nowMs - lastActivityMs > windowMs) return

    const tokensPerSecond = parsed.tokensPerSecond !== undefined && parsed.latestEndMs > 0 && (nowMs - parsed.latestEndMs) <= genWinMs
      ? parsed.tokensPerSecond
      : undefined

    let project = 'codex'
    let id = f.name.replace(/\.jsonl$/, '')
    const handle = await open(f.path, 'r').catch(() => null)
    if (handle) {
      try {
        const buf = Buffer.alloc(64 * 1024)
        const { bytesRead } = await handle.read(buf, 0, buf.length, 0)
        const firstLine = buf.subarray(0, bytesRead).toString('utf-8').split('\n')[0]
        if (firstLine) {
          try {
            const meta = JSON.parse(firstLine) as { payload?: { id?: unknown; cwd?: unknown } }
            if (typeof meta.payload?.id === 'string' && meta.payload.id) id = meta.payload.id
            if (typeof meta.payload?.cwd === 'string' && meta.payload.cwd) project = basename(meta.payload.cwd)
          } catch {
            const idMatch = /"id"\s*:\s*"([^"]+)"/.exec(firstLine)
            const cwdMatch = /"cwd"\s*:\s*"((?:\\.|[^"\\])+)"/.exec(firstLine)
            if (idMatch?.[1]) id = idMatch[1]
            if (cwdMatch?.[1]) {
              try { project = basename(JSON.parse(`"${cwdMatch[1]}"`) as string) } catch { /* ignore */ }
            }
          }
        }
      } catch { /* ignore */ } finally {
        await handle.close()
      }
    }

    inputs.push({
      id,
      provider: 'codex',
      project,
      branch: null,
      model: parsed.model,
      contextTokens: parsed.contextTokens,
      contextWindow: resolveLiveContextWindow(parsed.model, parsed.contextTokens, parsed.contextWindow),
      startedMs: f.birthtimeMs,
      lastActivityMs,
      subagentActivityMs: [],
      ...(tokensPerSecond !== undefined ? { tokensPerSecond } : {}),
      ...(parsed.turnEnded ? { turnEnded: true } : {}),
    })
  }))

  return inputs
}

async function collectLiveZcodeInputs(
  nowMs: number,
  windowMs: number,
  dbPath: string = join(homedir(), '.zcode', 'cli', 'db', 'db.sqlite'),
): Promise<LiveSessionInput[]> {
  if (!isSqliteAvailable()) return []
  const cutoffMs = nowMs - windowMs
  const walStat = await stat(`${dbPath}-wal`).catch(() => null)
  const dbStat = await stat(dbPath).catch(() => null)
  if (!dbStat?.isFile()) return []
  const walMtime = walStat && walStat.size > 0 ? walStat.mtimeMs : 0
  const fileMtimeMs = Math.max(dbStat.mtimeMs, walMtime)
  if (fileMtimeMs < cutoffMs) return []

  let db: ReturnType<typeof openDatabase> | null = null
  try {
    db = openDatabase(dbPath)
    const sessions = db.query<{
      id: string
      directory: string
      time_created: number
      time_updated: number
      has_presence: number
    }>(
      `SELECT s.id, s.directory, s.time_created, s.time_updated,
              EXISTS(SELECT 1 FROM session_runtime_presence p WHERE p.session_id = s.id) AS has_presence
       FROM session s
       WHERE s.time_updated >= ?
          OR EXISTS(
            SELECT 1 FROM model_usage m
            WHERE m.session_id = s.id AND COALESCE(m.completed_at, m.started_at) >= ?
          )`,
      [cutoffMs, cutoffMs],
    )
    if (sessions.length === 0) return []

    const inputs: LiveSessionInput[] = []
    const genWinMs = LIVE_GENERATING_WINDOW_SECONDS * 1000
    for (const s of sessions) {
      const usageRows = db.query<{
        model_id: string
        input_tokens: number
        output_tokens: number
        reasoning_tokens: number
        cache_read_input_tokens: number
        cache_creation_input_tokens: number
        started_at: number
        completed_at: number | null
      }>(
        `SELECT model_id, input_tokens, output_tokens, reasoning_tokens, cache_read_input_tokens,
                cache_creation_input_tokens, started_at, completed_at
         FROM model_usage
         WHERE session_id = ?
         ORDER BY started_at DESC, id DESC
         LIMIT 5`,
        [s.id],
      )

      const latestAny = usageRows[0]
      const latestNonZero = usageRows.find(
        r => (r.input_tokens ?? 0) > 0 || (r.output_tokens ?? 0) > 0 || (r.reasoning_tokens ?? 0) > 0 || (r.cache_read_input_tokens ?? 0) > 0,
      ) ?? latestAny

      const usageMs = latestAny ? (latestAny.completed_at ?? latestAny.started_at ?? 0) : 0
      const lastActivityMs = Math.max(s.time_updated ?? 0, usageMs)
      if (nowMs - lastActivityMs > windowMs) continue

      const model = latestNonZero?.model_id || null
      let contextTokens: number | null = null
      if (latestNonZero) {
        // ZCode 按 OpenAI 风格把 cache_read 与 cache_creation 折叠在 input_tokens 内，不可重复叠加 cache_creation
        const cr = latestNonZero.cache_read_input_tokens ?? 0
        const cw = latestNonZero.cache_creation_input_tokens ?? 0
        const promptTok = Math.max(latestNonZero.input_tokens ?? 0, cr + cw)
        const gen = (latestNonZero.output_tokens ?? 0) + (latestNonZero.reasoning_tokens ?? 0)
        if (promptTok + gen > 0) contextTokens = promptTok + gen
      }
      // 仅使用最新一条 model_usage 计算速率，且计入独立的 reasoning_tokens，避免借用历史旧行速率
      let tokensPerSecond: number | undefined
      if (latestAny) {
        const genTok = (latestAny.output_tokens ?? 0) + (latestAny.reasoning_tokens ?? 0)
        const endAt = latestAny.completed_at ?? nowMs
        if (genTok > 0 && latestAny.started_at > 0 && endAt > latestAny.started_at && (nowMs - endAt) <= genWinMs) {
          tokensPerSecond = clampLiveTps(genTok, endAt - latestAny.started_at)
        }
      }
      const turnEnded = Boolean(latestAny && latestAny.completed_at !== null)

      inputs.push({
        id: s.id,
        provider: 'zcode',
        project: s.directory ? basename(s.directory.replace(/\\/g, '/')) : 'zcode',
        branch: null,
        model,
        contextTokens,
        contextWindow: resolveLiveContextWindow(model, contextTokens),
        startedMs: s.time_created || lastActivityMs,
        lastActivityMs,
        subagentActivityMs: [],
        ...(tokensPerSecond !== undefined ? { tokensPerSecond } : {}),
        ...(turnEnded ? { turnEnded: true } : {}),
      })
    }
    return inputs
  } catch {
    return []
  } finally {
    db?.close()
  }
}

let cachedProcNames: { at: number; set: Set<string> } | null = null

export function isHarnessProcessRunning(runningExes: Set<string>, provider: string): boolean {
  const isInstaller = (p: string) => p.includes('uninstall') || p.includes('updater') || p.includes('setup')
  switch (provider) {
    case 'dsh':
      for (const p of runningExes) {
        if (!isInstaller(p) && (p === 'dsh.exe' || p === 'dsh' || p === 'deepseek-harness.exe' || p === 'deepseek-harness' || p.includes('deepseek harness'))) return true
      }
      return false
    case 'codex':
      return runningExes.has('codex.exe') || runningExes.has('codex') || runningExes.has('codex-app.exe')
    case 'zcode':
      for (const p of runningExes) {
        if (!isInstaller(p) && (p === 'zcode.exe' || p === 'zcode' || p === 'zcode-cli.exe' || p.startsWith('zcode'))) return true
      }
      return false
    case 'kimicode':
      return runningExes.has('kimi.exe') || runningExes.has('kimi') || runningExes.has('kimi-code.exe') || runningExes.has('kimicode.exe')
    case 'antigravity':
      for (const p of runningExes) {
        if (!isInstaller(p) && (p === 'antigravity.exe' || p === 'antigravity' || p === 'antigravity-cli.exe' || p === 'antigravity-ide.exe' || p === 'language_server.exe' || p.startsWith('language_server_'))) return true
      }
      return false
    case 'claude':
      return runningExes.has('claude.exe') || runningExes.has('claude') || runningExes.has('claude-code.exe') || runningExes.has('node.exe') || runningExes.has('node')
    default:
      return true
  }
}

export function filterExitedProviderSessions(
  inputs: LiveSessionInput[],
  runningExes: Set<string>,
  nowMs: number,
): LiveSessionInput[] {
  return inputs.filter(inp => {
    if (isHarnessProcessRunning(runningExes, inp.provider)) return true
    if (inp.turnEnded) return false
    const lastMs = Math.max(inp.lastActivityMs, ...inp.subagentActivityMs)
    return lastMs > 0 && (nowMs - lastMs) <= EXITED_PROCESS_GRACE_MS
  })
}

async function detectRunningProcessNames(nowMs: number): Promise<Set<string> | null> {
  if (cachedProcNames && (nowMs - cachedProcNames.at) <= 3_000) {
    return cachedProcNames.set
  }
  try {
    const names = new Set<string>()
    if (process.platform === 'win32') {
      const { stdout } = await execFileAsync('tasklist', ['/FO', 'CSV', '/NH'], { timeout: 1500, windowsHide: true })
      for (const line of stdout.split('\n')) {
        const match = /^"([^"]+)"/.exec(line.trim())
        if (match?.[1]) names.add(match[1].toLowerCase())
      }
    } else {
      const { stdout } = await execFileAsync('ps', ['-eo', 'comm='], { timeout: 1500 })
      for (const line of stdout.split('\n')) {
        const name = basename(line.trim()).toLowerCase()
        if (name) names.add(name)
      }
    }
    if (names.size > 0) {
      cachedProcNames = { at: nowMs, set: names }
      return names
    }
    return null
  } catch {
    return null
  }
}

export async function collectLiveSessions(
  nowMs: number = Date.now(),
  windowSeconds: number = LIVE_WINDOW_SECONDS,
): Promise<LiveSessionsBlock> {
  const [rawInputs, running] = await Promise.all([
    collectLiveSessionInputs(nowMs, windowSeconds),
    detectRunningProcessNames(nowMs),
  ])
  const inputs = running ? filterExitedProviderSessions(rawInputs, running, nowMs) : rawInputs
  return buildLiveSessions(inputs, nowMs, windowSeconds)
}
