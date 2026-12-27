import { readdir, stat } from 'fs/promises'
import { existsSync } from 'fs'
import { basename, dirname, join } from 'path'
import { homedir } from 'os'
import { fileURLToPath } from 'url'

import { readSessionLines } from './fs-utils.js'
import { openDatabase, isSqliteAvailable } from './sqlite.js'
import { cleanAntigravityUserPrompt, normalizeAntigravityToolCall } from './providers/antigravity.js'
import {
  add,
  estimateTokens,
  IMAGE_TOKEN_FALLBACK,
  lineToText,
  newAcc,
  snapshot,
  type ContextTreeResult,
  type SessionRef,
  type TitledSessionRef,
} from './context-tree.js'

// Antigravity 本地会话日志（transcript.jsonl）上下文树解析器。
// 对应 ~/.gemini/<appDataDir>/brain/<conversationId>/.system_generated/logs/transcript.jsonl，
// 与 Claude/Codex 共用 ContextTreeResult 结构，便于在 Web 面板「上下文洞察」统一展示。

type AntigravityTranscriptToolCall = {
  name?: unknown
  args?: unknown
}

type AntigravityTranscriptEntry = {
  step_index?: number
  source?: string
  type?: string
  status?: string
  model?: unknown
  input_tokens?: unknown
  cache_read_tokens?: unknown
  output_tokens?: unknown
  content?: unknown
  thinking?: unknown
  error?: unknown
  tool_calls?: unknown
  media?: unknown
}

function antigravityBrainRoots(): Array<{ dir: string; conversationsDir: string; label: string }> {
  const home = homedir()
  return [
    {
      dir: join(home, '.gemini', 'antigravity', 'brain'),
      conversationsDir: join(home, '.gemini', 'antigravity', 'conversations'),
      label: 'antigravity',
    },
    {
      dir: join(home, '.gemini', 'antigravity-ide', 'brain'),
      conversationsDir: join(home, '.gemini', 'antigravity-ide', 'conversations'),
      label: 'antigravity-ide',
    },
    {
      dir: join(home, '.gemini', 'antigravity-cli', 'brain'),
      conversationsDir: join(home, '.gemini', 'antigravity-cli', 'conversations'),
      label: 'antigravity-cli',
    },
  ]
}

function extractTextFromContent(content: unknown): string {
  if (typeof content === 'string') return content
  if (!Array.isArray(content)) return ''
  const parts: string[] = []
  for (const item of content) {
    if (typeof item === 'string') parts.push(item)
    else if (item && typeof item === 'object' && 'text' in item && typeof (item as { text?: unknown }).text === 'string') {
      parts.push((item as { text: string }).text)
    }
  }
  return parts.join('\n')
}

function parseMaybeJsonArgs(raw: unknown): Record<string, unknown> | null {
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
    const obj = raw as Record<string, unknown>
    const normalized: Record<string, unknown> = {}
    for (const [k, v] of Object.entries(obj)) {
      if (typeof v === 'string' && v.startsWith('"') && v.endsWith('"')) {
        try { normalized[k] = JSON.parse(v) } catch { normalized[k] = v }
      } else {
        normalized[k] = v
      }
    }
    return normalized
  }
  return null
}

function resolveProjectNameForSession(conversationsDir: string, sessionId: string, fallback: string): string {
  const dbPath = join(conversationsDir, `${sessionId}.db`)
  if (!existsSync(dbPath) || !isSqliteAvailable()) return fallback
  let db: ReturnType<typeof openDatabase> | null = null
  try {
    db = openDatabase(dbPath)
    const rows = db.query<{ data: Uint8Array }>('SELECT data FROM trajectory_metadata_blob')
    const dec = new TextDecoder('utf-8', { fatal: false })
    const text = rows.map(r => dec.decode(r.data)).join(' ')
    const match = text.match(/file:\/\/\/[^\x00-\x1F\x7F"'\s]+/i)
    if (!match) return fallback
    try {
      const p = fileURLToPath(match[0])
      const name = basename(p.replace(/\\/g, '/'))
      return name || fallback
    } catch {
      const cleaned = decodeURIComponent(match[0]).replace(/\/+$/, '')
      return cleaned.split('/').pop() || fallback
    }
  } catch {
    return fallback
  } finally {
    db?.close()
  }
}

async function readAntigravityTitle(filePath: string): Promise<string> {
  let checked = 0
  try {
    for await (const line of readSessionLines(filePath, undefined, { largeLineAsBuffer: true })) {
      checked++
      if (checked > 60) break
      const text = lineToText(line)
      if (!text || !text.includes('"USER_INPUT"')) continue
      try {
        const entry = JSON.parse(text) as AntigravityTranscriptEntry
        if (entry.type !== 'USER_INPUT') continue
        const raw = extractTextFromContent(entry.content)
        const clean = cleanAntigravityUserPrompt(raw).replace(/\s+/g, ' ').trim()
        if (clean) return clean.length > 120 ? `${clean.slice(0, 119)}…` : clean
      } catch {
        // 忽略单行解析异常
      }
    }
  } catch {
    return ''
  }
  return ''
}

type RawAntigravityCandidate = SessionRef & { conversationsDir: string; fallbackLabel: string }

async function collectAntigravityRefs(): Promise<RawAntigravityCandidate[]> {
  const seen = new Map<string, RawAntigravityCandidate>()
  for (const root of antigravityBrainRoots()) {
    if (!existsSync(root.dir)) continue
    let entries: string[]
    try {
      entries = await readdir(root.dir)
    } catch {
      continue
    }
    for (const sessionId of entries) {
      const transcriptPath = join(root.dir, sessionId, '.system_generated', 'logs', 'transcript.jsonl')
      const info = await stat(transcriptPath).catch(() => null)
      if (!info?.isFile() || info.size === 0) continue
      const existing = seen.get(sessionId)
      if (existing && existing.mtimeMs >= info.mtimeMs) continue
      seen.set(sessionId, {
        filePath: transcriptPath,
        sessionId,
        project: root.label,
        mtimeMs: info.mtimeMs,
        sizeBytes: info.size,
        conversationsDir: root.conversationsDir,
        fallbackLabel: root.label,
      })
    }
  }
  return [...seen.values()].sort((a, b) => b.mtimeMs - a.mtimeMs)
}

export async function listRecentAntigravitySessions(limit = 15): Promise<TitledSessionRef[]> {
  const top = (await collectAntigravityRefs()).slice(0, limit)
  const titles = await Promise.all(top.map(r => readAntigravityTitle(r.filePath)))
  return top.map((r, i) => ({
    filePath: r.filePath,
    sessionId: r.sessionId,
    project: resolveProjectNameForSession(r.conversationsDir, r.sessionId, r.fallbackLabel),
    mtimeMs: r.mtimeMs,
    sizeBytes: r.sizeBytes,
    title: titles[i] ?? '',
  }))
}

export async function findAntigravitySession(idOrPrefix: string): Promise<SessionRef | null> {
  const needle = idOrPrefix.trim()
  if (!needle) return null
  const all = await collectAntigravityRefs()
  const match = all.find(r => r.sessionId === needle) ?? all.find(r => r.sessionId.startsWith(needle))
  if (!match) return null
  return {
    filePath: match.filePath,
    sessionId: match.sessionId,
    project: resolveProjectNameForSession(match.conversationsDir, match.sessionId, match.fallbackLabel),
    mtimeMs: match.mtimeMs,
    sizeBytes: match.sizeBytes,
  }
}

export async function buildAntigravityContextTree(session: SessionRef): Promise<ContextTreeResult> {
  const full = newAcc()
  let segment = newAcc()
  let compactions = 0
  let model = 'unknown'
  let lastReportedContext = 0

  for await (const line of readSessionLines(session.filePath, undefined, { largeLineAsBuffer: true })) {
    const text = lineToText(line)
    if (!text || text.charCodeAt(0) !== 123) continue
    let entry: AntigravityTranscriptEntry
    try {
      entry = JSON.parse(text) as AntigravityTranscriptEntry
    } catch {
      continue
    }

    const accs = [full, segment]
    const type = entry.type

    if (type === 'CHECKPOINT') {
      compactions += 1
      segment = newAcc()
      const cpText = extractTextFromContent(entry.content)
      if (cpText) {
        const tokens = estimateTokens(cpText)
        add(full.userCompactSummary, tokens)
        add(segment.userCompactSummary, tokens)
      }
      continue
    }

    if (type === 'USER_INPUT') {
      for (const acc of accs) {
        acc.userCount += 1
        acc.messages += 1
      }
      const raw = extractTextFromContent(entry.content)
      if (raw) {
        const clean = cleanAntigravityUserPrompt(raw)
        if (clean) {
          const cleanTokens = estimateTokens(clean)
          for (const acc of accs) add(acc.userText, cleanTokens)
          const overheadChars = Math.max(0, raw.length - clean.length)
          if (overheadChars > 0) {
            const metaTokens = Math.ceil(overheadChars / 4)
            for (const acc of accs) add(acc.userMeta, metaTokens)
          }
        } else {
          for (const acc of accs) add(acc.userMeta, estimateTokens(raw))
        }
      }
      if (Array.isArray(entry.media)) {
        for (const _m of entry.media) {
          for (const acc of accs) add(acc.userImage, IMAGE_TOKEN_FALLBACK)
        }
      }
      continue
    }

    if (type === 'SYSTEM_MESSAGE') {
      const sysText = extractTextFromContent(entry.content)
      if (sysText) {
        const tokens = estimateTokens(sysText)
        for (const acc of accs) add(acc.system, tokens)
      }
      continue
    }

    if (type === 'PLANNER_RESPONSE') {
      if (typeof entry.model === 'string' && entry.model.trim()) {
        model = entry.model.trim()
      }
      const inTok = typeof entry.input_tokens === 'number' && Number.isFinite(entry.input_tokens) && entry.input_tokens > 0 ? entry.input_tokens : 0
      const cacheReadTok = typeof entry.cache_read_tokens === 'number' && Number.isFinite(entry.cache_read_tokens) && entry.cache_read_tokens > 0 ? entry.cache_read_tokens : 0
      if (inTok + cacheReadTok > 0) {
        lastReportedContext = inTok + cacheReadTok
      }

      for (const acc of accs) {
        acc.assistantCount += 1
        acc.messages += 1
      }

      const contentText = extractTextFromContent(entry.content)
      if (contentText) {
        const tokens = estimateTokens(contentText)
        for (const acc of accs) add(acc.assistantText, tokens)
      }

      if (typeof entry.thinking === 'string' && entry.thinking) {
        const tokens = estimateTokens(entry.thinking)
        for (const acc of accs) add(acc.assistantReasoning, tokens)
      }

      if (Array.isArray(entry.tool_calls)) {
        for (const rawTc of entry.tool_calls) {
          if (!rawTc || typeof rawTc !== 'object') continue
          const tc = rawTc as AntigravityTranscriptToolCall
          const rawName = typeof tc.name === 'string' && tc.name.trim() ? tc.name.trim() : 'unknown'
          const parsedArgs = parseMaybeJsonArgs(tc.args)
          const toolName = normalizeAntigravityToolCall(rawName, parsedArgs) || rawName
          let argStr = ''
          try {
            argStr = JSON.stringify(tc.args ?? {})
          } catch {
            argStr = ''
          }
          const tokens = estimateTokens(argStr)
          for (const acc of accs) {
            add(acc.toolCall, tokens)
            const stat = acc.byTool.get(toolName) ?? { count: 0, tokens: 0 }
            add(stat, tokens)
            acc.byTool.set(toolName, stat)
          }
        }
      }
      continue
    }

    if (type === 'GENERIC' || type === 'ERROR_MESSAGE') {
      const resultText = extractTextFromContent(entry.content) || (typeof entry.error === 'string' ? entry.error : '')
      if (resultText) {
        const tokens = estimateTokens(resultText)
        for (const acc of accs) add(acc.toolResult, tokens)
      }
      if (Array.isArray(entry.media)) {
        for (const _m of entry.media) {
          for (const acc of accs) add(acc.toolResult, IMAGE_TOKEN_FALLBACK)
        }
      }
    }
  }

  return {
    session: {
      ...session,
      project: session.project || basename(dirname(dirname(dirname(session.filePath)))),
    },
    model,
    compactions,
    reported: lastReportedContext > 0 ? { context: lastReportedContext, window: null } : null,
    effective: snapshot(segment),
    full: snapshot(full),
  }
}
