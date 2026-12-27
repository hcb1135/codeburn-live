/// "What is using the quota right now": sessions whose transcript was appended
/// inside a short liveness window, with the context each one is holding. Feeds
/// the optional `liveSessions` block of the menubar payload; the app renders
/// only what it finds here.
import { open, readdir, stat } from 'node:fs/promises'
import { homedir } from 'node:os'
import { basename, dirname, join } from 'node:path'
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
// 实测 protobuf step_payload 含思考+正文+元数据包装，约 6.8 bytes/token。
const AGY_STREAM_BYTES_PER_TOKEN = 6.8
const antigravityStreamSamples = new Map<string, {
  stepIdx: number
  payloadBytes: number
  sampledAtMs: number
  smoothedTps: number
}>()

/// 从步骤 metadata protobuf 的 field 1（Timestamp submessage 或 ISO 字符串）提取开始时间戳。
function readStepStartMsFromMetadata(raw: Uint8Array | string | null | undefined): number {
  if (!raw) return 0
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
      if (fieldNum === 1) {
        const n = Number(v.val)
        return n < 1e12 ? n * 1000 : n
      }
    } else if (wireType === 2) {
      const lenV = readVarint(buf, offset)
      if (!lenV) break
      const len = Number(lenV.val)
      offset = lenV.next
      if (offset + len > buf.length) break
      const slice = buf.subarray(offset, offset + len)
      offset += len
      if (fieldNum === 1) {
        const asText = new TextDecoder('utf-8', { fatal: false }).decode(slice)
        const parsed = Date.parse(asText)
        if (!Number.isNaN(parsed) && parsed > 0) return parsed
        // Timestamp submessage: field 1 = seconds, field 2 = nanos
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
      }
    } else if (wireType === 1) offset += 8
    else if (wireType === 5) offset += 4
    else break
  }
  return 0
}

function measureAntigravityStreamingTps(dbPath: string, key: string, nowMs: number): number | undefined {
  if (!isSqliteAvailable()) return undefined
  let db: ReturnType<typeof openDatabase> | null = null
  try {
    db = openDatabase(dbPath)
    const rows = db.query<{ idx: number; status: number; plen: number; metadata: Uint8Array | string | null }>(
      'SELECT idx, status, length(step_payload) AS plen, metadata FROM steps WHERE step_type = 15 ORDER BY idx DESC LIMIT 1',
    )
    const latest = rows[0]
    if (!latest || latest.status !== 2) {
      antigravityStreamSamples.delete(key)
      return undefined
    }
    const plen = Number(latest.plen) || 0
    const prev = antigravityStreamSamples.get(key)
    let tps: number | undefined

    if (prev && prev.stepIdx === latest.idx) {
      const dtMs = nowMs - prev.sampledAtMs
      const deltaBytes = plen - prev.payloadBytes
      if (deltaBytes > 0 && dtMs >= 250) {
        const instant = clampLiveTps(deltaBytes / AGY_STREAM_BYTES_PER_TOKEN, dtMs)
        if (instant !== undefined) {
          tps = prev.smoothedTps > 0
            ? Math.round((prev.smoothedTps * 0.35 + instant * 0.65) * 10) / 10
            : instant
        }
      } else if (prev.smoothedTps > 0 && dtMs <= 6000) {
        // 短间隔内尚未刷出新字节时短暂延续平滑值，避免瞬断
        tps = prev.smoothedTps
      }
    }

    if (tps === undefined && plen > 64) {
      const startMs = readStepStartMsFromMetadata(latest.metadata)
      if (startMs > 0 && nowMs > startMs) {
        tps = clampLiveTps(plen / AGY_STREAM_BYTES_PER_TOKEN, nowMs - startMs)
      }
    }

    if (plen > 0 || prev) {
      antigravityStreamSamples.set(key, {
        stepIdx: latest.idx,
        payloadBytes: plen,
        sampledAtMs: nowMs,
        smoothedTps: tps ?? prev?.smoothedTps ?? 0,
      })
    }
    // 清理过期流式追踪条目
    for (const [k, v] of antigravityStreamSamples) {
      if (nowMs - v.sampledAtMs > 60_000) antigravityStreamSamples.delete(k)
    }
    return tps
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
}

/// Pure core: liveness and parent/sub-agent folding, newest first.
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
  let prevEntryMs = 0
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
      // 继续回溯找同一条 assistant 消息或紧邻上一条事件的时间戳以估算单步耗时
      if (latestAssistantOut > 0 && latestAssistantStartMs === 0 && Number.isFinite(entryMs)) {
        const msgId = (assistant as { id?: string } | null)?.id ?? null
        if (assistant && latestAssistantMsgId && msgId === latestAssistantMsgId) {
          prevEntryMs = entryMs
        } else {
          latestAssistantStartMs = prevEntryMs > 0 && prevEntryMs < latestAssistantEndMs ? prevEntryMs : entryMs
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
    // 正在生成中的子智能体速度叠加到父会话总速度中
    if (sidechain.tokensPerSecond && nowMs - sidechain.mtimeMs <= LIVE_GENERATING_WINDOW_SECONDS * 1000) {
      const parentActive = nowMs - parent.lastActivityMs <= LIVE_GENERATING_WINDOW_SECONDS * 1000
      const base = parentActive ? (parent.tokensPerSecond ?? 0) : 0
      parent.tokensPerSecond = Math.round((base + sidechain.tokensPerSecond) * 10) / 10
    }
  }

  const [kimiInputs, dshInputs, antigravityInputs, codexInputs, zcodeInputs] = await Promise.all([
    collectKimicodeInputs(nowMs, windowMs),
    collectLiveDshInputs(nowMs, windowMs),
    collectLiveAntigravityInputs(nowMs, windowMs),
    collectLiveCodexInputs(nowMs, windowMs),
    collectLiveZcodeInputs(nowMs, windowMs),
  ])
  return [...inputs.values(), ...kimiInputs, ...dshInputs, ...antigravityInputs, ...codexInputs, ...zcodeInputs]
}

/// What the tail of the main wire file says about the session: the model it
/// last asked for, the context Kimi itself measured after the last turn, and
/// the window it asked for. Tail-only, like the Claude scanner: a running wire
/// file reaches tens of MB and only the end matters.
async function kimicodeTail(wirePath: string): Promise<{ model: string | null; contextTokens: number | null; contextWindow: number | null }> {
  const out = { model: null as string | null, contextTokens: null as number | null, contextWindow: null as number | null }
  let text = ''
  try {
    text = await readTail(wirePath, TAIL_BYTES)
  } catch {
    return out
  }
  const lines = text.split('\n')
  for (let index = lines.length - 1; index >= 0; index -= 1) {
    const line = lines[index]
    if (!line || !line.trim()) continue
    let record: { type?: unknown; model?: unknown; maxTokens?: unknown; tokens?: unknown }
    try {
      record = JSON.parse(line) as typeof record
    } catch {
      continue
    }
    if (record.type === 'llm.request' && out.model === null) {
      if (typeof record.model === 'string' && record.model) out.model = record.model
      if (typeof record.maxTokens === 'number' && record.maxTokens > 0) out.contextWindow = record.maxTokens
    } else if (record.type === 'token_counting.measured' && out.contextTokens === null) {
      if (typeof record.tokens === 'number' && record.tokens >= 0) out.contextTokens = record.tokens
    }
    if (out.model !== null && out.contextTokens !== null) break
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
    const tail = await kimicodeTail(join(sessionDir, 'agents', 'main', 'wire.jsonl'))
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
      const match = /^(.+?)\.(?:db(?:-wal|-shm)?|pb)$/i.exec(entry.name)
      if (!match) return
      const cascadeId = match[1]!
      const filePath = join(convDir, entry.name)
      const info = await stat(filePath).catch(() => null)
      if (!info?.isFile()) return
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
    let tokensPerSecond: number | undefined
    const lastActivityMs = Math.max(s.mtimeMs, tInfo.mtimeMs)

    const tail = await readTail(transcriptPath, TAIL_BYTES).catch(() => '')
    const lines = tail.split('\n')
    let nextStepMs: number | null = null
    for (let i = lines.length - 1; i >= 0; i -= 1) {
      const line = lines[i]
      if (!line || !line.trim()) continue
      let rec: { type?: unknown; created_at?: unknown; model?: unknown; input_tokens?: unknown; cache_read_tokens?: unknown; output_tokens?: unknown }
      try {
        rec = JSON.parse(line) as typeof rec
      } catch {
        continue
      }
      const createdMs = typeof rec.created_at === 'string' ? Date.parse(rec.created_at) : Number.NaN
      if (model === null && typeof rec.model === 'string' && rec.model) {
        model = rec.model
      }
      if (contextTokens === null && typeof rec.input_tokens === 'number') {
        const inp = typeof rec.input_tokens === 'number' ? rec.input_tokens : 0
        const cache = typeof rec.cache_read_tokens === 'number' ? rec.cache_read_tokens : 0
        const out = typeof rec.output_tokens === 'number' ? rec.output_tokens : 0
        if (inp + cache + out > 0) contextTokens = inp + cache + out
      }
      // Antigravity 的 PLANNER_RESPONSE.output_tokens 已完整包含思考(thinking)与正文输出；
      // created_at 为开始生成时间，结束时间取下一条 step 的 created_at 或 transcript.jsonl 落盘 mtimeMs（避免受 .db WAL checkpoint 干扰）。
      if (tokensPerSecond === undefined && rec.type === 'PLANNER_RESPONSE' && typeof rec.output_tokens === 'number' && rec.output_tokens > 0 && Number.isFinite(createdMs)) {
        const endMs = nextStepMs !== null && nextStepMs > createdMs
          ? nextStepMs
          : (tInfo.mtimeMs > createdMs ? tInfo.mtimeMs : 0)
        if (endMs > createdMs) {
          tokensPerSecond = clampLiveTps(rec.output_tokens, endMs - createdMs)
        }
      }
      if (Number.isFinite(createdMs)) {
        nextStepMs = createdMs
      }
      if (model !== null && contextTokens !== null && tokensPerSecond !== undefined) break
    }

    // 正在流式生成中（最近 15s 有写入）时，读取 SQLite in-flight step_payload 增量实现零延迟实时测速
    if (nowMs - lastActivityMs <= LIVE_GENERATING_WINDOW_SECONDS * 1000) {
      const dbPath = join(home, '.gemini', s.dirName, 'conversations', `${s.id}.db`)
      const streamingTps = measureAntigravityStreamingTps(dbPath, `${s.dirName}:${s.id}`, nowMs)
      if (streamingTps !== undefined) {
        tokensPerSecond = streamingTps
      }
    }

    if (model === null) {
      model = await getCachedAntigravityModel(s.id)
    }

    inputs.push({
      id: s.id,
      provider: 'antigravity',
      project: s.projectLabel,
      branch: null,
      model,
      contextTokens,
      contextWindow: null,
      startedMs: s.birthtimeMs,
      lastActivityMs,
      subagentActivityMs: [],
      ...(tokensPerSecond !== undefined ? { tokensPerSecond } : {}),
    })
  }))

  return inputs
}

async function collectLiveCodexInputs(
  nowMs: number,
  windowMs: number,
  codexHome: string = process.env['CODEX_HOME'] || join(homedir(), '.codex'),
): Promise<LiveSessionInput[]> {
  const sessionsRoot = join(codexHome, 'sessions')
  const dayDirs: string[] = []
  for (const offsetDays of [0, 1]) {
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
  await Promise.all(candidateFiles.map(async f => {
    let model: string | null = null
    let contextTokens: number | null = null
    let tailTimestampMs = 0
    let latestOutTokens = 0
    let latestOutEndMs = 0
    let latestOutStartMs = 0
    const tail = await readTail(f.path, TAIL_BYTES).catch(() => '')
    const lines = tail.split('\n')
    for (let i = lines.length - 1; i >= 0; i -= 1) {
      const line = lines[i]
      if (!line || !line.trim()) continue
      let rec: { timestamp?: unknown; type?: unknown; payload?: { type?: unknown; model?: unknown; info?: { last_token_usage?: { total_tokens?: unknown; output_tokens?: unknown } } } }
      try {
        rec = JSON.parse(line) as typeof rec
      } catch {
        continue
      }
      const parsedTs = typeof rec.timestamp === 'string' ? Date.parse(rec.timestamp) : Number.NaN
      if (tailTimestampMs === 0 && Number.isFinite(parsedTs)) {
        tailTimestampMs = parsedTs
      }
      if (model === null && typeof rec.payload?.model === 'string' && rec.payload.model) {
        model = rec.payload.model
      }
      if (contextTokens === null && typeof rec.payload?.info?.last_token_usage?.total_tokens === 'number') {
        contextTokens = rec.payload.info.last_token_usage.total_tokens
      }
      // Codex 的 output_tokens 已包含 reasoning_output_tokens
      if (latestOutTokens === 0 && rec.payload?.type === 'token_count' && typeof rec.payload?.info?.last_token_usage?.output_tokens === 'number' && rec.payload.info.last_token_usage.output_tokens > 0 && Number.isFinite(parsedTs)) {
        latestOutTokens = rec.payload.info.last_token_usage.output_tokens
        latestOutEndMs = parsedTs
      } else if (latestOutTokens > 0 && latestOutStartMs === 0 && Number.isFinite(parsedTs) && parsedTs < latestOutEndMs) {
        latestOutStartMs = parsedTs
      }
      if (tailTimestampMs > 0 && model !== null && contextTokens !== null && latestOutStartMs > 0) break
    }
    const tokensPerSecond = latestOutTokens > 0 && latestOutEndMs > latestOutStartMs && latestOutStartMs > 0
      ? clampLiveTps(latestOutTokens, latestOutEndMs - latestOutStartMs)
      : undefined

    const lastActivityMs = Math.max(f.mtimeMs, tailTimestampMs)
    if (nowMs - lastActivityMs > windowMs) return

    let project = 'codex'
    let id = f.name.replace(/\.jsonl$/, '')
    const handle = await open(f.path, 'r').catch(() => null)
    if (handle) {
      try {
        const buf = Buffer.alloc(4096)
        const { bytesRead } = await handle.read(buf, 0, 4096, 0)
        const firstLine = buf.subarray(0, bytesRead).toString('utf-8').split('\n')[0]
        if (firstLine) {
          const meta = JSON.parse(firstLine) as { payload?: { id?: unknown; cwd?: unknown } }
          if (typeof meta.payload?.id === 'string' && meta.payload.id) id = meta.payload.id
          if (typeof meta.payload?.cwd === 'string' && meta.payload.cwd) project = basename(meta.payload.cwd)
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
      model,
      contextTokens,
      contextWindow: null,
      startedMs: f.birthtimeMs,
      lastActivityMs,
      subagentActivityMs: [],
      ...(tokensPerSecond !== undefined ? { tokensPerSecond } : {}),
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
  const fileMtimeMs = Math.max(dbStat.mtimeMs, walStat?.mtimeMs ?? 0)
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
    for (const s of sessions) {
      const usageRows = db.query<{
        model_id: string
        input_tokens: number
        output_tokens: number
        cache_read_input_tokens: number
        cache_creation_input_tokens: number
        started_at: number
        completed_at: number | null
      }>(
        `SELECT model_id, input_tokens, output_tokens, cache_read_input_tokens,
                cache_creation_input_tokens, started_at, completed_at
         FROM model_usage
         WHERE session_id = ?
         ORDER BY started_at DESC, id DESC
         LIMIT 5`,
        [s.id],
      )

      const latestAny = usageRows[0]
      const latestNonZero = usageRows.find(
        r => (r.input_tokens ?? 0) > 0 || (r.output_tokens ?? 0) > 0 || (r.cache_read_input_tokens ?? 0) > 0,
      ) ?? latestAny

      const usageMs = latestAny ? (latestAny.completed_at ?? latestAny.started_at ?? 0) : 0
      const lastActivityMs = Math.max(s.time_updated ?? 0, usageMs)
      if (nowMs - lastActivityMs > windowMs) continue

      const model = latestNonZero?.model_id || null
      let contextTokens: number | null = null
      let tokensPerSecond: number | undefined
      if (latestNonZero) {
        const inp = Math.max(latestNonZero.input_tokens ?? 0, latestNonZero.cache_read_input_tokens ?? 0)
        const out = latestNonZero.output_tokens ?? 0
        const cw = latestNonZero.cache_creation_input_tokens ?? 0
        if (inp + out + cw > 0) contextTokens = inp + out + cw
        if (out > 0 && latestNonZero.started_at > 0) {
          const endAt = latestNonZero.completed_at ?? nowMs
          if (endAt > latestNonZero.started_at) {
            tokensPerSecond = clampLiveTps(out, endAt - latestNonZero.started_at)
          }
        }
      }

      inputs.push({
        id: s.id,
        provider: 'zcode',
        project: s.directory ? basename(s.directory.replace(/\\/g, '/')) : 'zcode',
        branch: null,
        model,
        contextTokens,
        contextWindow: null,
        startedMs: s.time_created || lastActivityMs,
        lastActivityMs,
        subagentActivityMs: [],
        ...(tokensPerSecond !== undefined ? { tokensPerSecond } : {}),
      })
    }
    return inputs
  } catch {
    return []
  } finally {
    db?.close()
  }
}

export async function collectLiveSessions(
  nowMs: number = Date.now(),
  windowSeconds: number = LIVE_WINDOW_SECONDS,
): Promise<LiveSessionsBlock> {
  const inputs = await collectLiveSessionInputs(nowMs, windowSeconds)
  return buildLiveSessions(inputs, nowMs, windowSeconds)
}
