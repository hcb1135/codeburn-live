import { createReadStream } from 'fs'
import { readdir, readFile, mkdir, stat, open, rename, unlink } from 'fs/promises'
import { createInterface } from 'readline'
import { randomBytes } from 'crypto'
import { basename, dirname, join, resolve } from 'path'
import { homedir } from 'os'
import { fileURLToPath } from 'url'

import { extractBashCommands, isReadShapedBashCommand } from '../bash-utils.js'
import { getCodeburnCacheDir, readExistingTextFile } from '../cache-dir.js'
import { calculateCost, ownValue } from '../models.js'
import { isSqliteAvailable, isSqliteBusyError, openDatabase } from '../sqlite.js'
import type { ToolCall } from '../types.js'
import { isWslUncPath, wslHomes } from '../wsl.js'
import type { ProbeRoot, Provider, SessionSource, SessionParser, ParsedProviderCall } from './types.js'

type AntigravityConversationRoot = {
  dir: string
  project: string
  extensions: readonly string[]
}

function wslDistroLabel(path: string): string | undefined {
  const match = /^\\\\wsl(?:\$|\.localhost)\\([^\\]+)(?:\\|$)/i.exec(path)
  if (!match?.[1]) return undefined
  const distro = match[1]
  const shortMatch = /^Debian_(.+)$/i.exec(distro)
  return shortMatch?.[1] ? `WSL-${shortMatch[1]}` : `WSL-${distro}`
}

function rootsForHome(home: string, projectOverride?: string): AntigravityConversationRoot[] {
  return [
    {
      dir: join(home, '.gemini', 'antigravity', 'conversations'),
      project: projectOverride ?? 'antigravity',
      extensions: ['.pb', '.db'],
    },
    {
      dir: join(home, '.gemini', 'antigravity-cli', 'conversations'),
      project: projectOverride ?? 'antigravity-cli',
      extensions: ['.pb', '.db'],
    },
    {
      dir: join(home, '.gemini', 'antigravity-cli', 'implicit'),
      project: projectOverride ?? 'antigravity-cli',
      extensions: ['.pb'],
    },
    {
      dir: join(home, '.gemini', 'antigravity-ide', 'conversations'),
      project: projectOverride ?? 'antigravity-ide',
      extensions: ['.pb', '.db'],
    },
    {
      dir: join(home, '.gemini', 'antigravity-ide', 'implicit'),
      project: projectOverride ?? 'antigravity-ide',
      extensions: ['.pb'],
    },
  ]
}

// Computed on each call rather than frozen at module load so discovery honors
// the current home directory (env overrides in tests, and any runtime change)
// as well as currently running WSL distros (CODEBURN_WSL=running by default).
function conversationRoots(): readonly AntigravityConversationRoot[] {
  const roots = rootsForHome(homedir())
  for (const wslHome of wslHomes()) {
    roots.push(...rootsForHome(wslHome, wslDistroLabel(wslHome)))
  }
  return roots
}
const CACHE_VERSION = 13
export const ANTIGRAVITY_CACHE_VERSION = CACHE_VERSION
export const ANTIGRAVITY_LEGACY_CACHE_FILE = 'antigravity-results.json'
export function antigravityCacheFileName(version = CACHE_VERSION): string {
  return `antigravity-results.v${version}.json`
}

export type ServerInfo = {
  port: number
  csrfToken: string
}

type ServerCandidate = ServerInfo & {
  appDataDir?: 'antigravity' | 'antigravity-cli' | 'antigravity-ide'
}

type ModelMap = Record<string, string>

type UsageEntry = {
  model: string
  inputTokens: string
  outputTokens: string
  thinkingOutputTokens?: string
  responseOutputTokens?: string
  cacheReadTokens?: string
  cacheWriteTokens?: string
  apiProvider: string
  responseId?: string
}

export type GeneratorMetadata = {
  stepIndices?: number[]
  chatModel?: {
    model: string
    usage: UsageEntry
    chatStartMetadata?: {
      createdAt?: string
    }
  }
}

type ModelMapResponse = {
  models?: Record<string, { model?: string; displayName?: string }>
  response?: {
    models?: Record<string, { model?: string; displayName?: string }>
  }
}

type GeneratorMetadataResponse = {
  generatorMetadata?: GeneratorMetadata[]
  response?: {
    generatorMetadata?: GeneratorMetadata[]
  }
}

type StatusLineCurrentUsage = {
  input_tokens?: number
  output_tokens?: number
  cache_creation_input_tokens?: number
  cache_read_input_tokens?: number
}

type StatusLinePayload = {
  conversation_id?: string
  session_id?: string
  model?: string | {
    id?: string
    display_name?: string
  }
  context_window?: {
    current_usage?: StatusLineCurrentUsage | null
  }
}

type StatusLineEvent = {
  at: string
  conversationId: string
  sessionId?: string
  model: string
  usage: {
    inputTokens: number
    outputTokens: number
    cacheCreationInputTokens: number
    cacheReadInputTokens: number
  }
}

type CachedCascade = {
  mtimeMs: number
  sizeBytes: number
  calls: ParsedProviderCall[]
}

type AntigravityCache = {
  version: number
  cascades: Record<string, CachedCascade>
}

type ProtoField = {
  number: number
  wireType: number
  value?: bigint
  bytes?: Uint8Array
}

type ProtoVarint = {
  value: bigint
  offset: number
}

type AntigravityGenMetadataRow = {
  idx: number
  data: Uint8Array | string
}

type AntigravityStepRow = {
  idx: number
  step_type?: number | null
  metadata: Uint8Array | string | null
  step_payload?: Uint8Array | string | null
}

type AntigravityUserTurn = {
  idx: number
  prompt: string
}

type TurnTools = {
  tools: string[]
  bashCommands: string[]
  toolSequence: ToolCall[][]
  skills?: string[]
  subagentTypes?: string[]
}

type AntigravityCacheState = { cache: AntigravityCache; dirty: boolean }
const cacheStates = new Map<string, AntigravityCacheState>()
const previousVersionCascades = new Map<string, Record<string, CachedCascade>>()

// Dropped by the resident RSS guard. A dirty state holds cascades not yet on
// disk, so it stays resident until its own flush publishes it.
export function clearAntigravityCacheStates(): void {
  previousVersionCascades.clear()
  for (const [dir, state] of cacheStates) {
    if (!state.dirty) cacheStates.delete(dir)
  }
}

const protoTextDecoder = new TextDecoder('utf-8', { fatal: false })

const SERVER_PORT_FLAGS = ['https_server_port', 'extension_server_port', 'https-server-port', 'extension-server-port']
const CSRF_TOKEN_FLAGS = ['csrf_token', 'extension_server_csrf_token', 'csrf-token', 'extension-server-csrf-token']
const APP_DATA_DIR_FLAGS = ['app_data_dir', 'app-data-dir']

function currentCacheDir(): string {
  return resolve(getCodeburnCacheDir())
}

function getCachePath(cacheDir: string): string {
  return join(cacheDir, antigravityCacheFileName())
}

function getLegacyCachePath(cacheDir: string): string {
  return join(cacheDir, ANTIGRAVITY_LEGACY_CACHE_FILE)
}

function isCurrentCache(cache: AntigravityCache): boolean {
  return cache.version === CACHE_VERSION && !!cache.cascades && typeof cache.cascades === 'object'
}

export function getAntigravityStatusLineEventsPath(): string {
  return join(getCodeburnCacheDir(), 'antigravity-statusline.jsonl')
}

function getFlagValue(line: string, names: string[]): string | null {
  for (const name of names) {
    const match = line.match(new RegExp(`--${name}(?:=|\\s+)(?:"([^"]+)"|'([^']+)'|([^\\s]+))`, 'i'))
    const value = match?.[1] ?? match?.[2] ?? match?.[3]
    if (value && !value.startsWith('--')) return value
  }
  return null
}

function isLikelyCsrfToken(value: string): boolean {
  return value.length >= 16 && /^[A-Za-z0-9._~:/+=-]+$/.test(value)
}

function normalizeAppDataDir(value: string | null): 'antigravity' | 'antigravity-cli' | 'antigravity-ide' | undefined {
  if (!value) return undefined
  const normalized = value.replace(/\\/g, '/').toLowerCase()
  if (normalized.includes('antigravity-ide')) return 'antigravity-ide'
  if (normalized.includes('antigravity-cli')) return 'antigravity-cli'
  if (normalized.includes('antigravity')) return 'antigravity'
  return undefined
}

export function extractAntigravityAppDataDirFromLine(line: string): 'antigravity' | 'antigravity-cli' | 'antigravity-ide' | undefined {
  return normalizeAppDataDir(getFlagValue(line, APP_DATA_DIR_FLAGS))
}

function parseAntigravityServerCandidateFromLine(line: string): ServerCandidate | null {
  const lower = line.toLowerCase()
  if (!lower.includes('language_server') || !lower.includes('antigravity')) return null

  const rawPort = getFlagValue(line, SERVER_PORT_FLAGS)
  const csrfToken = getFlagValue(line, CSRF_TOKEN_FLAGS)
  if (!rawPort || !csrfToken) return null
  if (!isLikelyCsrfToken(csrfToken)) return null

  const port = Number(rawPort)
  if (!Number.isInteger(port) || port < 0 || port > 65535) return null

  return {
    port,
    csrfToken,
    appDataDir: extractAntigravityAppDataDirFromLine(line),
  }
}

export function parseAntigravityServerInfoFromLine(line: string): ServerInfo | { port: 0; csrfToken: string } | null {
  const candidate = parseAntigravityServerCandidateFromLine(line)
  return candidate ? { port: candidate.port, csrfToken: candidate.csrfToken } : null
}

export function parseAntigravityServerInfo(lines: string[]): ServerInfo | null {
  for (const line of lines) {
    const server = parseAntigravityServerInfoFromLine(line)
    if (server) return server
  }
  return null
}

// Antigravity's own model-map config sometimes hasn't caught up with a new
// model yet, so both the config key and displayName can still be the raw
// placeholder id (e.g. "MODEL_PLACEHOLDER_M26"). Falling through to that
// value as the "canonical" model would leak an internal placeholder as a
// model name; 'unknown' is what this file already uses when no model can be
// resolved at all (see antigravitySqliteModel).
const MODEL_PLACEHOLDER_PATTERN = /^MODEL_PLACEHOLDER_/

export function dropPlaceholderModelId(model: string | undefined): string {
  if (!model) return 'unknown'
  return MODEL_PLACEHOLDER_PATTERN.test(model) ? 'unknown' : model
}

function getCanonicalModelId(key: string, displayName?: string): string {
  if (displayName) {
    const lower = displayName.toLowerCase()
    if (lower.includes('3.5 flash')) {
      if (lower.includes('high')) return 'gemini-3.5-flash-high'
      if (lower.includes('medium')) return 'gemini-3.5-flash-medium'
      if (lower.includes('low')) return 'gemini-3.5-flash-low'
      return 'gemini-3.5-flash'
    }
    if (lower.includes('3.1 pro')) {
      if (lower.includes('high')) return 'gemini-3.1-pro-high'
      if (lower.includes('low')) return 'gemini-3.1-pro-low'
      return 'gemini-3.1-pro'
    }
    if (lower.includes('3.1 flash')) {
      if (lower.includes('image')) return 'gemini-3.1-flash-image'
      if (lower.includes('lite')) return 'gemini-3.1-flash-lite'
      return 'gemini-3.1-flash'
    }
    if (lower.includes('3 flash')) {
      return 'gemini-3-flash'
    }
    if (lower.includes('3 pro')) {
      return 'gemini-3-pro'
    }
  }
  return dropPlaceholderModelId(key)
}

export function extractAntigravityModelMap(resp: unknown): ModelMap {
  if (!resp || typeof resp !== 'object') return {}
  const data = resp as ModelMapResponse
  const models = data.response?.models ?? data.models
  const map = new Map<string, string>()
  if (!models) return {}
  for (const [key, info] of Object.entries(models)) {
    if (info && typeof info === 'object' && typeof info.model === 'string') {
      const canonicalKey = getCanonicalModelId(key, info.displayName)
      map.set(info.model, canonicalKey)
    }
  }
  return Object.fromEntries(map)
}

export function extractAntigravityGeneratorMetadata(resp: unknown): GeneratorMetadata[] {
  if (!resp || typeof resp !== 'object') return []
  const data = resp as GeneratorMetadataResponse
  const metadata = data.response?.generatorMetadata ?? data.generatorMetadata
  return Array.isArray(metadata) ? metadata : []
}

async function loadCache(cacheDir: string): Promise<AntigravityCacheState> {
  const inMemory = cacheStates.get(cacheDir)
  if (inMemory) return inMemory
  const versioned = await readExistingTextFile(getCachePath(cacheDir))
  if (versioned.status === 'ok') {
    try {
      const cache = JSON.parse(versioned.text) as AntigravityCache
      if (isCurrentCache(cache)) {
        const state = { cache, dirty: false }
        cacheStates.set(cacheDir, state)
        return state
      }
    } catch { /* present but invalid */ }
    const invalid: AntigravityCacheState = {
      cache: { version: CACHE_VERSION, cascades: {} },
      dirty: false,
    }
    cacheStates.set(cacheDir, invalid)
    return invalid
  }
  if (versioned.status === 'unreadable') {
    const invalid: AntigravityCacheState = {
      cache: { version: CACHE_VERSION, cascades: {} },
      dirty: false,
    }
    cacheStates.set(cacheDir, invalid)
    return invalid
  }
  // Versioned file is absent (ENOENT). Adopt the unsuffixed file only when its
  // version matches — old binaries still own that path; we never write or delete it.
  try {
    const raw = await readFile(getLegacyCachePath(cacheDir), 'utf-8')
    const cache = JSON.parse(raw) as AntigravityCache
    if (isCurrentCache(cache)) {
      const state = { cache, dirty: false }
      cacheStates.set(cacheDir, state)
      return state
    }
  } catch { /* no legacy cache or invalid */ }
  const state: AntigravityCacheState = {
    cache: { version: CACHE_VERSION, cascades: {} },
    dirty: false,
  }
  cacheStates.set(cacheDir, state)
  return state
}

// A cache-version bump drops every .pb cascade, and .pb files are readable
// only through the RPC, so with Antigravity closed they would vanish until it
// is next opened. Serve the previous version's entry meanwhile; mtimeMs -1
// makes the next run with the server up re-fetch it.
async function adoptPreviousVersionCascade(cacheDir: string, state: AntigravityCacheState, cascadeId: string): Promise<CachedCascade | undefined> {
  let cascades = previousVersionCascades.get(cacheDir)
  if (!cascades) {
    cascades = {}
    try {
      const cache = JSON.parse(await readFile(join(cacheDir, antigravityCacheFileName(CACHE_VERSION - 1)), 'utf-8')) as AntigravityCache
      if (cache.version === CACHE_VERSION - 1 && cache.cascades && typeof cache.cascades === 'object') cascades = cache.cascades
    } catch { /* no previous cache */ }
    previousVersionCascades.set(cacheDir, cascades)
  }
  const previous = cascades[cascadeId]
  if (!previous?.calls?.length) return undefined
  const adopted = { mtimeMs: -1, sizeBytes: previous.sizeBytes, calls: previous.calls }
  state.cache.cascades[cascadeId] = adopted
  state.dirty = true
  return adopted
}

async function flushCache(liveCascadeIds?: Set<string>, cacheDir = currentCacheDir()): Promise<void> {
  const state = cacheStates.get(cacheDir)
  if (!state) return
  const memCache = state.cache
  // If the caller supplied liveCascadeIds, we must run the eviction step
  // even when no cascade was added or updated this run; otherwise deleted
  // .pb files would persist in the cache forever once it stops getting
  // dirty writes. Mark the cache dirty when an eviction happens so the
  // file write below proceeds.
  if (liveCascadeIds) {
    for (const id of Object.keys(memCache.cascades)) {
      if (!liveCascadeIds.has(id)) {
        delete memCache.cascades[id]
        state.dirty = true
      }
    }
  }
  if (!state.dirty) return
  try {
    await mkdir(cacheDir, { recursive: true })
    const finalPath = getCachePath(cacheDir)
    const tempPath = `${finalPath}.${randomBytes(8).toString('hex')}.tmp`
    const handle = await open(tempPath, 'w', 0o600)
    try {
      await handle.writeFile(JSON.stringify(memCache), { encoding: 'utf-8' })
      await handle.sync()
    } finally {
      await handle.close()
    }
    try {
      await rename(tempPath, finalPath)
    } catch {
      try { await unlink(tempPath) } catch { /* cleanup */ }
    }
    state.dirty = false
  } catch { /* best-effort */ }
}

export function antigravityAppDataDirFromSourcePath(path: string): 'antigravity' | 'antigravity-cli' | 'antigravity-ide' {
  const lower = path.replace(/\\/g, '/').toLowerCase()
  if (lower.includes('/.gemini/antigravity-ide/')) return 'antigravity-ide'
  if (lower.includes('/.gemini/antigravity-cli/')) return 'antigravity-cli'
  return 'antigravity'
}

// Strip Antigravity-specific suffixes so the pricing DB can match
const PRICING_ALIASES: Record<string, string> = {
  'gemini-pro': 'gemini-3.1-pro',
  'gemini-3-flash-a': 'gemini-3-flash-preview',
  'gemini-3-flash-d': 'gemini-3-flash-preview',
}

export function normalizePricingModel(model: string | undefined): string {
  if (!model) return 'unknown'
  const stripped = model.replace(/-(high|medium|low|agent)$/, '')
  return ownValue(PRICING_ALIASES, stripped) ?? stripped
}

function readProtoVarint(data: Uint8Array, startOffset: number): ProtoVarint | null {
  let value = 0n
  let shift = 0n
  let offset = startOffset

  while (offset < data.length) {
    const byte = BigInt(data[offset]!)
    offset += 1
    value |= (byte & 0x7fn) << shift
    if ((byte & 0x80n) === 0n) return { value, offset }
    shift += 7n
    if (shift > 70n) return null
  }

  return null
}

function parseProtoFields(data: Uint8Array): ProtoField[] {
  const fields: ProtoField[] = []
  let offset = 0

  while (offset < data.length) {
    const key = readProtoVarint(data, offset)
    if (!key) break
    offset = key.offset

    const fieldNumber = Number(key.value >> 3n)
    const wireType = Number(key.value & 0x7n)
    if (!Number.isSafeInteger(fieldNumber) || fieldNumber <= 0) break

    if (wireType === 0) {
      const value = readProtoVarint(data, offset)
      if (!value) break
      fields.push({ number: fieldNumber, wireType, value: value.value })
      offset = value.offset
      continue
    }

    if (wireType === 1) {
      if (offset + 8 > data.length) break
      fields.push({ number: fieldNumber, wireType, bytes: data.subarray(offset, offset + 8) })
      offset += 8
      continue
    }

    if (wireType === 2) {
      const length = readProtoVarint(data, offset)
      if (!length) break
      offset = length.offset
      const byteLength = Number(length.value)
      if (!Number.isSafeInteger(byteLength) || byteLength < 0 || offset + byteLength > data.length) break
      fields.push({ number: fieldNumber, wireType, bytes: data.subarray(offset, offset + byteLength) })
      offset += byteLength
      continue
    }

    if (wireType === 5) {
      if (offset + 4 > data.length) break
      fields.push({ number: fieldNumber, wireType, bytes: data.subarray(offset, offset + 4) })
      offset += 4
      continue
    }

    break
  }

  return fields
}

function firstProtoField(fields: readonly ProtoField[], fieldNumber: number): ProtoField | undefined {
  return fields.find(field => field.number === fieldNumber)
}

function protoFieldText(field: ProtoField | undefined): string | undefined {
  if (!field?.bytes || field.bytes.length === 0) return undefined
  const text = protoTextDecoder.decode(field.bytes)
  if (!text || /[\u0000-\u0008\u000E-\u001F\u007F\uFFFD]/.test(text)) return undefined
  return text
}

function protoFieldPositiveInteger(field: ProtoField | undefined): number {
  if (field?.value === undefined) return 0
  const value = Number(field.value)
  return Number.isSafeInteger(value) && value > 0 ? value : 0
}

function protoFieldBytes(field: ProtoField | undefined): Uint8Array | undefined {
  return field?.bytes
}

function isAntigravityResponseId(value: string): boolean {
  return /^[^\s]+$/.test(value)
}

function antigravitySqliteResponseId(usageFields: readonly ProtoField[], fallback: string): string {
  const responseId = protoFieldText(firstProtoField(usageFields, 11))
  return responseId && isAntigravityResponseId(responseId) ? responseId : fallback
}

function genMetadataDataBytes(value: Uint8Array | string): Uint8Array {
  return typeof value === 'string'
    ? new TextEncoder().encode(value)
    : value
}

function antigravitySqliteMetadataAttributes(chatFields: readonly ProtoField[]): Map<string, string> {
  const attributes = new Map<string, string>()
  for (const field of chatFields) {
    if (field.number !== 20) continue
    const pairFields = parseProtoFields(protoFieldBytes(field) ?? new Uint8Array())
    const key = protoFieldText(firstProtoField(pairFields, 1))
    const value = protoFieldText(firstProtoField(pairFields, 2))
    if (key && value) attributes.set(key, value)
  }
  return attributes
}

// The standalone app (2.19) writes only the placeholder enum and a generic
// "gemini-pro-default" into gen_metadata, no display name. These are the ids
// its own GetAvailableModels catalog resolved those placeholders to on 6 Oct
// 2026 (the same ids the RPC path derives). A later app build can repoint a
// placeholder, so calls resolved here are flagged as estimated.
const PLACEHOLDER_MODELS: Record<string, string> = {
  MODEL_PLACEHOLDER_M16: 'gemini-3.1-pro-high',
  MODEL_PLACEHOLDER_M37: 'gemini-3.1-pro-high',
  MODEL_PLACEHOLDER_M36: 'gemini-3.1-pro-low',
  MODEL_PLACEHOLDER_M84: 'gemini-3.5-flash-high',
  MODEL_PLACEHOLDER_M18: 'gemini-3-flash',
  MODEL_PLACEHOLDER_M318: 'gemini-3.8-flash-high',
  MODEL_PLACEHOLDER_M319: 'gemini-3.8-flash-medium',
  MODEL_PLACEHOLDER_M320: 'gemini-3.8-flash-low',
  MODEL_PLACEHOLDER_M35: 'claude-sonnet-4-6',
  MODEL_PLACEHOLDER_M26: 'claude-opus-4-6-thinking',
}

function antigravitySqliteModel(chatFields: readonly ProtoField[]): { model: string; estimated: boolean } {
  const attributes = antigravitySqliteMetadataAttributes(chatFields)
  const displayName = protoFieldText(firstProtoField(chatFields, 21))
  const placeholderModel = ownValue(PLACEHOLDER_MODELS, attributes.get('model_enum') ?? '')
  if (!displayName && placeholderModel) return { model: placeholderModel, estimated: true }
  const rawModel = protoFieldText(firstProtoField(chatFields, 19))
    ?? attributes.get('model_enum')
    ?? displayName
    ?? 'unknown'

  return { model: getCanonicalModelId(rawModel, displayName), estimated: false }
}

// Decode a proto field that carries a time into an ISO-8601 string. Antigravity
// may encode ChatStartMetadata.created_at as an ISO string, a Timestamp
// submessage (seconds in field 1), or a bare unix varint. Returns '' when the
// field is absent or unparseable so the caller can fall back.
function protoTimestampToMs(field: ProtoField | undefined): number {
  if (!field) return 0
  const text = protoFieldText(field)
  if (text) {
    const parsed = Date.parse(text)
    if (!Number.isNaN(parsed) && parsed > 0) return parsed
  }
  if (field.bytes) {
    const tsFields = parseProtoFields(field.bytes)
    const seconds = firstProtoField(tsFields, 1)?.value
    if (seconds !== undefined) {
      const nanos = firstProtoField(tsFields, 2)?.value ?? 0n
      const ms = Number(seconds) * 1000 + Math.floor(Number(nanos) / 1e6)
      if (Number.isSafeInteger(ms) && ms > 0) return ms
    }
  }
  if (field.value !== undefined) {
    const raw = Number(field.value)
    const ms = raw < 1e12 ? raw * 1000 : raw
    if (Number.isSafeInteger(ms) && ms > 0) return ms
  }
  return 0
}

function protoTimestampToIso(field: ProtoField | undefined): string {
  const ms = protoTimestampToMs(field)
  return ms > 0 ? new Date(ms).toISOString() : ''
}

// ChatStartMetadata lives at chatModel(#1).#9; its created_at is #4. Not every
// gen_metadata row carries it, so this returns '' when missing.
function antigravitySqliteCreatedAt(chatFields: readonly ProtoField[]): string {
  const metadataBytes = protoFieldBytes(firstProtoField(chatFields, 9))
  if (!metadataBytes) return ''
  return protoTimestampToIso(firstProtoField(parseProtoFields(metadataBytes), 4))
}

const SKILL_MD_PATTERN = /(?:^|[\\/])([^\\/]+)[\\/]SKILL\.md$/i

const toolNameMap: Record<string, string> = {
  invoke_subagent: 'Agent',
  manage_task: 'TodoWrite',
  search_web: 'WebSearch',
  read_url_content: 'WebFetch',
}

/**
 * Normalizes Antigravity tool calls to the canonical Codeburn format (`mcp__<server>__<tool>`).
 *
 * Antigravity emits MCP tool calls in two distinct shapes:
 * 1. Eager: `mcp_<server>_<tool>` (single underscore delimiter between prefix, server, and tool).
 * 2. Lazy: `call_mcp_tool` with JSON arguments `{ ServerName: "...", ToolName: "..." }`.
 *
 * Both are normalized to `mcp__<server>__<tool>` so they match `extractMcpTools`,
 * attribute properly to MCP inventory, and deduplicate cleanly in dashboards.
 */
export function normalizeAntigravityToolCall(toolName: string, args?: Record<string, unknown> | null): string {
  if (!toolName) return ''

  if (toolName === 'call_mcp_tool') {
    const rawServer = args?.['ServerName'] ?? args?.['server_name'] ?? args?.['serverName'] ?? args?.['server'] ?? args?.['Server']
    const server = typeof rawServer === 'string' ? rawServer.trim() : ''
    const rawTool = args?.['ToolName'] ?? args?.['tool_name'] ?? args?.['toolName'] ?? args?.['tool'] ?? args?.['Tool']
    const tool = typeof rawTool === 'string' ? rawTool.trim() : ''
    if (server && tool) {
      return `mcp__${server}__${tool}`
    }
    return 'call_mcp_tool'
  }

  if (toolName.startsWith('mcp__')) {
    return toolName
  }

  if (toolName.startsWith('mcp_')) {
    const rest = toolName.slice(4)
    // ponytail: first-underscore split misattributes servers whose names contain '_'; upgrade: longest-prefix match against mcp_config.json server keys
    const sep = rest.indexOf('_')
    if (sep > 0 && sep < rest.length - 1) {
      const server = rest.slice(0, sep)
      const tool = rest.slice(sep + 1)
      return `mcp__${server}__${tool}`
    }
    return toolName
  }

  return toolName
}

function extractFilePathFromArgs(args: Record<string, unknown> | null): string {
  if (!args) return ''
  for (const key of ['AbsolutePath', 'Path', 'TargetFile', 'file_path', 'path', 'filePath']) {
    const val = args[key]
    if (typeof val === 'string' && val.trim()) return val.trim()
  }
  return ''
}

function resolveMaybeRelativePath(filePath: string, cwd: unknown): string {
  if (!filePath) return ''
  if (/^(?:[a-zA-Z]:[\\/]|\/|\\\\)/.test(filePath)) return filePath
  if (typeof cwd === 'string' && cwd.trim()) return join(cwd.trim(), filePath)
  return filePath
}

function extractAntigravityToolFromStep(metadataBytes: Uint8Array, turn: TurnTools): void {
  const fields = parseProtoFields(metadataBytes)
  const stepCalls: ToolCall[] = []
  for (const field of fields) {
    if (field.number !== 4 || !field.bytes) continue

    const toolFields = parseProtoFields(field.bytes)
    const toolName = protoFieldText(firstProtoField(toolFields, 2))
    if (!toolName || toolName === 'send_message') continue

    const rawArgs = protoFieldText(firstProtoField(toolFields, 3))
    let args: Record<string, unknown> | null = null
    if (rawArgs) {
      try {
        const parsed = JSON.parse(rawArgs)
        if (parsed && typeof parsed === 'object') args = parsed as Record<string, unknown>
      } catch { /* ignore malformed json */ }
    }

    if (toolName === 'call_mcp_tool') {
      const normalized = normalizeAntigravityToolCall(toolName, args)
      turn.tools.push(normalized)
      const innerArgs = args?.['Arguments'] && typeof args['Arguments'] === 'object'
        ? args['Arguments'] as Record<string, unknown>
        : null
      if (normalized === 'mcp__agy-fast__fast_apply_edits' && Array.isArray(innerArgs?.['edits'])) {
        const cwd = innerArgs['cwd']
        let added = false
        for (const editItem of innerArgs['edits']) {
          if (editItem && typeof editItem === 'object' && typeof (editItem as { path?: unknown }).path === 'string') {
            const p = resolveMaybeRelativePath((editItem as { path: string }).path.trim(), cwd)
            if (p) {
              stepCalls.push({ tool: normalized, file: p })
              added = true
            }
          }
        }
        if (!added) stepCalls.push({ tool: normalized })
      } else {
        const filePath = extractFilePathFromArgs(innerArgs)
        stepCalls.push(filePath ? { tool: normalized, file: filePath } : { tool: normalized })
      }
      continue
    }

    if (toolName === 'run_command') {
      turn.tools.push(toolName)
      const cmd = typeof args?.['CommandLine'] === 'string' ? args['CommandLine'].trim() : ''
      if (cmd) turn.bashCommands.push(...extractBashCommands(cmd))
      // 严禁把原始 CommandLine 写入持久化对象（避免敏感参数落盘）；仅对纯只读命令打安全标记
      stepCalls.push(cmd && isReadShapedBashCommand(cmd) ? { tool: toolName, command: 'rg' } : { tool: toolName })
      continue
    }

    if (toolName === 'view_file' || toolName === 'read_file') {
      turn.tools.push(toolName)
      const path = extractFilePathFromArgs(args)
      if (path) {
        const match = path.match(SKILL_MD_PATTERN)
        if (match?.[1]) {
          if (!turn.skills) turn.skills = []
          turn.skills.push(match[1])
        }
      }
      stepCalls.push(path ? { tool: toolName, file: path } : { tool: toolName })
      continue
    }

    if (toolName === 'invoke_subagent') {
      const mapped = toolNameMap[toolName]!
      turn.tools.push(mapped)
      stepCalls.push({ tool: mapped })
      if (Array.isArray(args?.['Subagents'])) {
        for (const sa of args['Subagents']) {
          if (sa && typeof sa === 'object') {
            const typeOrRole = typeof sa['TypeName'] === 'string' && sa['TypeName']
              ? sa['TypeName']
              : typeof sa['Role'] === 'string' ? sa['Role'] : ''
            if (typeOrRole) {
              if (!turn.subagentTypes) turn.subagentTypes = []
              turn.subagentTypes.push(typeOrRole)
            }
          }
        }
      } else {
        const typeOrRole = typeof args?.['TypeName'] === 'string' && args['TypeName'].trim()
          ? args['TypeName'].trim()
          : typeof args?.['Role'] === 'string' ? args['Role'].trim() : ''
        if (typeOrRole) {
          if (!turn.subagentTypes) turn.subagentTypes = []
          turn.subagentTypes.push(typeOrRole)
        }
      }
      continue
    }

    if (toolName === 'swarm') {
      turn.tools.push(toolName)
      stepCalls.push({ tool: toolName })
      if (args?.['action'] === 'add' && typeof args?.['name'] === 'string' && args['name'].trim()) {
        if (!turn.subagentTypes) turn.subagentTypes = []
        turn.subagentTypes.push(`swarm:${args['name'].trim()}`)
      }
      continue
    }

    const canonical = ownValue(toolNameMap, toolName) ?? normalizeAntigravityToolCall(toolName, args)
    turn.tools.push(canonical)
    if (canonical === 'mcp__agy-fast__fast_apply_edits' && Array.isArray(args?.['edits'])) {
      const cwd = args['cwd']
      let added = false
      for (const editItem of args['edits']) {
        if (editItem && typeof editItem === 'object' && typeof (editItem as { path?: unknown }).path === 'string') {
          const p = resolveMaybeRelativePath((editItem as { path: string }).path.trim(), cwd)
          if (p) {
            stepCalls.push({ tool: canonical, file: p })
            added = true
          }
        }
      }
      if (!added) stepCalls.push({ tool: canonical })
    } else {
      const filePath = extractFilePathFromArgs(args)
      stepCalls.push(filePath ? { tool: canonical, file: filePath } : { tool: canonical })
    }
  }
  if (stepCalls.length > 0) turn.toolSequence.push(stepCalls)
}

function decodePackedVarints(data: Uint8Array): number[] {
  const values: number[] = []
  let offset = 0
  while (offset < data.length) {
    const res = readProtoVarint(data, offset)
    if (!res) break
    values.push(Number(res.value))
    offset = res.offset
  }
  return values
}

// ModelUsageStats' output total (field 3, thinking + response) wins over its
// split when it is present: an absent split (proto3 omits unset fields) takes
// the total as response, and a split that disagrees, even one whose thinking
// alone exceeds the total or one beside an explicit 0, is cut back to it. An
// absent or unreadable total (undefined) keeps the split. Returns
// [response, thinking].
function reconcileOutputSplit(total: number | undefined, thinking: number, response: number): [number, number] {
  if (total === undefined || response + thinking === total) return [response, thinking]
  const kept = Math.min(thinking, total)
  return [total - kept, kept]
}

function buildCallFromSqliteGenMetadataRow(
  cascadeId: string,
  row: AntigravityGenMetadataRow,
  rootFields: readonly ProtoField[],
  turnTools?: TurnTools,
  firstStepTimestamp = '',
  userMessage = '',
  activeDurationMs?: number,
  turnId?: string,
): ParsedProviderCall | null {
  const chatFields = parseProtoFields(protoFieldBytes(firstProtoField(rootFields, 1)) ?? new Uint8Array())
  const usageFields = parseProtoFields(protoFieldBytes(firstProtoField(chatFields, 4)) ?? new Uint8Array())
  if (usageFields.length === 0) return null

  // exa.codeium_common_pb.ModelUsageStats: 1 model enum, 2 input (uncached),
  // 3 output (thinking + response), 4 cache write, 5 cache read,
  // 9 thinking output, 10 response output, 11 response id.
  const inputTokens = protoFieldPositiveInteger(firstProtoField(usageFields, 2))
  const totalOutputTokens = protoFieldPositiveInteger(firstProtoField(usageFields, 3))
  const cacheWriteTokens = protoFieldPositiveInteger(firstProtoField(usageFields, 4))
  const cacheReadTokens = protoFieldPositiveInteger(firstProtoField(usageFields, 5))
  const [responseTokens, thinkingTokens] = reconcileOutputSplit(
    firstProtoField(usageFields, 3)?.value !== undefined ? totalOutputTokens : undefined,
    protoFieldPositiveInteger(firstProtoField(usageFields, 9)),
    protoFieldPositiveInteger(firstProtoField(usageFields, 10)),
  )

  if (inputTokens === 0 && totalOutputTokens === 0) return null

  const responseId = antigravitySqliteResponseId(usageFields, String(row.idx))
  const { model, estimated } = antigravitySqliteModel(chatFields)
  const pricingModel = normalizePricingModel(model)
  const generatedTokens = responseTokens + thinkingTokens
  const costUSD = calculateCost(pricingModel, inputTokens, generatedTokens, cacheWriteTokens, cacheReadTokens, 0, 'standard', 0, 'antigravity')
  const validDuration = activeDurationMs !== undefined && activeDurationMs > 0 && generatedTokens > 0

  return {
    provider: 'antigravity',
    model,
    inputTokens,
    outputTokens: responseTokens,
    cacheCreationInputTokens: cacheWriteTokens,
    cacheReadInputTokens: cacheReadTokens,
    cachedInputTokens: 0,
    reasoningTokens: thinkingTokens,
    webSearchRequests: 0,
    costUSD,
    ...(estimated ? { costIsEstimated: true } : {}),
    ...(validDuration ? { activeDurationMs, activeGeneratedTokens: generatedTokens } : {}),
    tools: turnTools?.tools ?? [],
    bashCommands: turnTools?.bashCommands ?? [],
    ...(turnTools?.toolSequence && turnTools.toolSequence.length > 0 ? { toolSequence: turnTools.toolSequence } : {}),
    ...(turnTools?.skills && turnTools.skills.length > 0 ? { skills: turnTools.skills } : {}),
    ...(turnTools?.subagentTypes && turnTools.subagentTypes.length > 0 ? { subagentTypes: turnTools.subagentTypes } : {}),
    timestamp: antigravitySqliteCreatedAt(chatFields) || firstStepTimestamp,
    speed: 'standard',
    deduplicationKey: `antigravity:${cascadeId}:${responseId}`,
    userMessage,
    ...(turnId ? { turnId } : {}),
    sessionId: cascadeId,
  }
}

function buildCallsFromSqliteGenMetadata(
  cascadeId: string,
  rows: AntigravityGenMetadataRow[],
  stepMap: Map<number, AntigravityStepRow>,
  userMessage = '',
  userTurns: readonly AntigravityUserTurn[] = [],
): ParsedProviderCall[] {
  const calls: ParsedProviderCall[] = []
  const seenResponseIds = new Set<string>()
  let lastMatchedTurn: AntigravityUserTurn | undefined

  const resolveUserTurn = (firstStepIdx: number | undefined): { turnId?: string; prompt: string } => {
    if (userTurns.length === 0) return { prompt: userMessage }
    let matched: AntigravityUserTurn | undefined
    if (firstStepIdx !== undefined) {
      for (let i = userTurns.length - 1; i >= 0; i--) {
        if (userTurns[i]!.idx <= firstStepIdx) {
          matched = userTurns[i]
          break
        }
      }
    }
    matched = matched ?? lastMatchedTurn ?? userTurns[0]
    if (!matched) return { prompt: userMessage }
    lastMatchedTurn = matched
    const isOpeningTurn = matched.idx === userTurns[0]!.idx
    const prompt = isOpeningTurn ? (userMessage || matched.prompt) : (matched.prompt || userMessage)
    return { turnId: `${cascadeId}:u${matched.idx}`, prompt }
  }

  for (const row of rows) {
    const rootFields = parseProtoFields(genMetadataDataBytes(row.data))
    const stepIndices: number[] = []
    for (const field of rootFields) {
      if (field.number === 2 && field.bytes) {
        stepIndices.push(...decodePackedVarints(field.bytes))
      }
    }

    // Resolve steps through gen_metadata.stepIndices. Steps not referenced
    // by gen_metadata represent in-flight actions (status=2) or aborted sessions
    // (status=9) without finalized token accounting, which are omitted until committed.
    const turnTools: TurnTools = { tools: [], bashCommands: [], toolSequence: [] }
    let plannerDurationMs: number | undefined
    for (const stepIdx of stepIndices) {
      const step = stepMap.get(stepIdx)
      if (step?.metadata) {
        const metaBytes = genMetadataDataBytes(step.metadata)
        extractAntigravityToolFromStep(metaBytes, turnTools)
        if (plannerDurationMs === undefined) {
          const metaFields = parseProtoFields(metaBytes)
          // Planner generation steps carry ModelUsageStats at #9 (or are stepIndices[0] with #1..#7).
          if (firstProtoField(metaFields, 9) || stepIdx === stepIndices[0]) {
            const startMs = protoTimestampToMs(firstProtoField(metaFields, 1))
            const endMs = protoTimestampToMs(firstProtoField(metaFields, 7) ?? firstProtoField(metaFields, 8))
            if (startMs > 0 && endMs > startMs && endMs - startMs <= 30 * 60 * 1000) {
              plannerDurationMs = endMs - startMs
            }
          }
        }
      }
    }

    // The standalone app leaves out ChatStartMetadata.created_at; the
    // generation's first step carries the same time (steps.metadata #1, a
    // Timestamp), which matches created_at to the second where both exist.
    const firstStepIdx = stepIndices.length > 0 ? stepIndices[0] : undefined
    const firstStep = firstStepIdx !== undefined ? stepMap.get(firstStepIdx) : undefined
    const firstStepTimestamp = firstStep?.metadata
      ? protoTimestampToIso(firstProtoField(parseProtoFields(genMetadataDataBytes(firstStep.metadata)), 1))
      : ''
    const { turnId, prompt } = resolveUserTurn(firstStepIdx)

    const call = buildCallFromSqliteGenMetadataRow(
      cascadeId,
      row,
      rootFields,
      turnTools,
      firstStepTimestamp,
      prompt,
      plannerDurationMs,
      turnId,
    )
    if (!call) continue
    if (seenResponseIds.has(call.deduplicationKey)) continue
    seenResponseIds.add(call.deduplicationKey)
    calls.push(call)
  }

  return calls
}

export const MAX_USER_TEXT_LENGTH = 500

export function cleanAntigravityUserPrompt(raw: string): string {
  if (!raw) return ''
  const match = /<USER_REQUEST>([\s\S]*?)(?:<\/USER_REQUEST>|$)/i.exec(raw)
  const text = (match ? match[1] : raw)?.trim() ?? ''
  return text.slice(0, MAX_USER_TEXT_LENGTH)
}

async function readPromptFromTranscriptFile(filePath: string): Promise<string> {
  let stream: ReturnType<typeof createReadStream> | undefined
  let rl: ReturnType<typeof createInterface> | undefined
  try {
    const s = await stat(filePath).catch(() => null)
    if (!s || !s.isFile()) return ''
    stream = createReadStream(filePath, { encoding: 'utf-8' })
    stream.on('error', () => {})
    rl = createInterface({ input: stream, crlfDelay: Infinity })
    let linesChecked = 0
    for await (const line of rl) {
      linesChecked++
      if (linesChecked > 50) break
      if (!line.includes('"USER_INPUT"')) continue
      try {
        const data = JSON.parse(line) as { type?: string; content?: unknown }
        if (data.type === 'USER_INPUT') {
          if (typeof data.content === 'string') {
            const clean = cleanAntigravityUserPrompt(data.content)
            if (clean) return clean
          } else if (Array.isArray(data.content)) {
            for (const item of data.content) {
              if (typeof item === 'string') {
                const clean = cleanAntigravityUserPrompt(item)
                if (clean) return clean
              } else if (item && typeof item === 'object' && 'text' in item && typeof (item as { text: unknown }).text === 'string') {
                const clean = cleanAntigravityUserPrompt((item as { text: string }).text)
                if (clean) return clean
              }
            }
          }
        }
      } catch {}
    }
  } catch {
    return ''
  } finally {
    rl?.close()
    stream?.destroy()
  }
  return ''
}

export async function extractAntigravityTranscriptPrompt(cascadeId: string, sourcePath?: string): Promise<string> {
  const home = homedir()
  const candidates: string[] = []
  if (sourcePath) {
    candidates.push(join(dirname(sourcePath), '..', 'brain', cascadeId, '.system_generated', 'logs', 'transcript.jsonl'))
    candidates.push(join(home, '.gemini', antigravityAppDataDirFromSourcePath(sourcePath), 'brain', cascadeId, '.system_generated', 'logs', 'transcript.jsonl'))
  }
  candidates.push(join(home, '.gemini', 'antigravity', 'brain', cascadeId, '.system_generated', 'logs', 'transcript.jsonl'))
  candidates.push(join(home, '.gemini', 'antigravity-ide', 'brain', cascadeId, '.system_generated', 'logs', 'transcript.jsonl'))
  candidates.push(join(home, '.gemini', 'antigravity-cli', 'brain', cascadeId, '.system_generated', 'logs', 'transcript.jsonl'))

  for (const filePath of new Set(candidates)) {
    const prompt = await readPromptFromTranscriptFile(filePath)
    if (prompt) return prompt
  }
  return ''
}

function decodeAntigravityUserPayload(payload: Uint8Array | string | null | undefined): string {
  if (!payload) return ''
  const rootFields = parseProtoFields(genMetadataDataBytes(payload))
  const tag19 = firstProtoField(rootFields, 19)
  if (!tag19) return ''
  const subFields = parseProtoFields(protoFieldBytes(tag19) ?? new Uint8Array())
  const tag2 = firstProtoField(subFields, 2)
  if (!tag2) return ''
  const rawPrompt = protoFieldText(tag2) ?? ''
  return cleanAntigravityUserPrompt(rawPrompt)
}

export function extractAntigravitySqlitePrompt(db: ReturnType<typeof openDatabase>): string {
  try {
    const rows = db.query<{ step_payload?: Uint8Array }>(
      'SELECT step_payload FROM steps WHERE idx = 0 OR step_type = 14 ORDER BY idx LIMIT 1',
    )
    if (rows.length === 0 || !rows[0]?.step_payload) return ''
    return decodeAntigravityUserPayload(rows[0].step_payload)
  } catch {
    return ''
  }
}

export async function extractAntigravityUserPrompt(
  cascadeId: string,
  sourcePath?: string,
  db?: ReturnType<typeof openDatabase> | null,
): Promise<string> {
  const transcriptPrompt = await extractAntigravityTranscriptPrompt(cascadeId, sourcePath)
  if (transcriptPrompt) return transcriptPrompt
  if (db) {
    return extractAntigravitySqlitePrompt(db)
  }
  if (sourcePath && sourcePath.toLowerCase().endsWith('.db') && isSqliteAvailable()) {
    try {
      const autoDb = openDatabase(sourcePath)
      try {
        return extractAntigravitySqlitePrompt(autoDb)
      } finally {
        autoDb.close()
      }
    } catch {}
  }
  return ''
}

async function parseSqliteGenMetadataCalls(filePath: string, cascadeId: string): Promise<ParsedProviderCall[]> {
  if (!filePath.toLowerCase().endsWith('.db')) return []
  if (!isSqliteAvailable()) return []

  let db: ReturnType<typeof openDatabase> | null = null
  try {
    db = openDatabase(filePath)
    const rows = db.query<AntigravityGenMetadataRow>('SELECT idx, data FROM gen_metadata ORDER BY idx')
    if (rows.length === 0) return []

    const userMessage = await extractAntigravityUserPrompt(cascadeId, filePath, db)

    const stepMap = new Map<number, AntigravityStepRow>()
    const userTurns: AntigravityUserTurn[] = []
    try {
      const cols = new Set(db.query<{ name: string }>('PRAGMA table_info(steps)').map(c => c.name))
      const selectCols = ['idx', 'metadata']
      if (cols.has('step_type')) selectCols.push('step_type')
      if (cols.has('step_payload')) selectCols.push('step_payload')
      const stepRows = db.query<AntigravityStepRow>(`SELECT ${selectCols.join(', ')} FROM steps ORDER BY idx`)
      for (const step of stepRows) {
        stepMap.set(step.idx, step)
        if (step.step_type === 14) {
          userTurns.push({
            idx: step.idx,
            prompt: decodeAntigravityUserPayload(step.step_payload),
          })
        }
      }
    } catch (err) {
      if (isSqliteBusyError(err)) throw err
    }

    return buildCallsFromSqliteGenMetadata(cascadeId, rows, stepMap, userMessage, userTurns)
  } catch (err) {
    // Let a transient lock propagate so the run retries this file on the next
    // refresh instead of treating it as empty (see parser.ts busy handling).
    if (isSqliteBusyError(err)) throw err
    return []
  } finally {
    db?.close()
  }
}

function parseFiniteToken(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0
    ? Math.floor(value)
    : 0
}

function usageSignature(event: StatusLineEvent): string {
  const u = event.usage
  return [
    event.model,
    u.inputTokens,
    u.outputTokens,
    u.cacheCreationInputTokens,
    u.cacheReadInputTokens,
  ].join(':')
}

function usageHasTokens(usage: StatusLineEvent['usage']): boolean {
  return (
    usage.inputTokens > 0 ||
    usage.outputTokens > 0 ||
    usage.cacheCreationInputTokens > 0 ||
    usage.cacheReadInputTokens > 0
  )
}

function usageIsMonotonic(current: StatusLineEvent['usage'], previous: StatusLineEvent['usage']): boolean {
  return (
    current.inputTokens >= previous.inputTokens &&
    current.outputTokens >= previous.outputTokens &&
    current.cacheCreationInputTokens >= previous.cacheCreationInputTokens &&
    current.cacheReadInputTokens >= previous.cacheReadInputTokens
  )
}

function usageDelta(current: StatusLineEvent['usage'], previous: StatusLineEvent['usage']): StatusLineEvent['usage'] {
  return {
    inputTokens: current.inputTokens - previous.inputTokens,
    outputTokens: current.outputTokens - previous.outputTokens,
    cacheCreationInputTokens: current.cacheCreationInputTokens - previous.cacheCreationInputTokens,
    cacheReadInputTokens: current.cacheReadInputTokens - previous.cacheReadInputTokens,
  }
}

export function antigravityCascadeIdFromPath(path: string): string {
  return basename(path).replace(/\.(pb|db)$/i, '')
}

export function buildCallsFromGeneratorMetadata(
  cascadeId: string,
  metadata: GeneratorMetadata[],
  modelMap: ModelMap,
  userMessage = '',
): ParsedProviderCall[] {
  const results: ParsedProviderCall[] = []

  for (let i = 0; i < metadata.length; i++) {
    const entry = metadata[i]!
    const usage = entry.chatModel?.usage
    if (!usage) continue

    const inputTokens = parseInt(usage.inputTokens ?? '0', 10)
    const outputTokens = parseInt(usage.outputTokens ?? '0', 10)
    const [responseTokens, thinkingTokens] = reconcileOutputSplit(
      usage.outputTokens !== undefined && Number.isFinite(outputTokens) ? outputTokens : undefined,
      parseInt(usage.thinkingOutputTokens ?? '0', 10),
      parseInt(usage.responseOutputTokens ?? '0', 10),
    )
    const cacheReadTokens = parseInt(usage.cacheReadTokens ?? '0', 10)
    const cacheWriteTokens = parseInt(usage.cacheWriteTokens ?? '0', 10)

    if (inputTokens === 0 && outputTokens === 0) continue

    const responseId = usage.responseId || String(i)
    const dedupKey = `antigravity:${cascadeId}:${responseId}`

    const rawModel = usage.model || entry.chatModel?.model || ''
    const model = dropPlaceholderModelId(ownValue(modelMap, rawModel) ?? rawModel)
    const pricingModel = normalizePricingModel(model)
    const timestamp = entry.chatModel?.chatStartMetadata?.createdAt ?? ''
    const costUSD = calculateCost(pricingModel, inputTokens, responseTokens + thinkingTokens, cacheWriteTokens, cacheReadTokens, 0, 'standard', 0, 'antigravity')

    results.push({
      provider: 'antigravity',
      model,
      inputTokens,
      outputTokens: responseTokens,
      cacheCreationInputTokens: cacheWriteTokens,
      cacheReadInputTokens: cacheReadTokens,
      cachedInputTokens: 0,
      reasoningTokens: thinkingTokens,
      webSearchRequests: 0,
      costUSD,
      tools: [],
      bashCommands: [],
      timestamp,
      speed: 'standard',
      deduplicationKey: dedupKey,
      userMessage,
      sessionId: cascadeId,
    })
  }

  return results
}

function isConversationFile(file: string, extensions: readonly string[]): boolean {
  const lowerFile = file.toLowerCase()
  return extensions.some(ext => lowerFile.endsWith(ext))
}

export function isAntigravityStatusLineEventsPath(path: string): boolean {
  return path === getAntigravityStatusLineEventsPath()
}

export async function discoverAntigravitySessionSources(
  roots?: readonly AntigravityConversationRoot[],
): Promise<SessionSource[]> {
  // The statusline JSONL is a synthetic source only appended for the real
  // default roots, not when a caller passes an explicit (test) root set.
  const includeStatusLineEvents = roots === undefined
  const effectiveRoots = roots ?? conversationRoots()
  const sources: SessionSource[] = []
  for (const root of effectiveRoots) {
    let files: string[]
    try {
      files = await readdir(root.dir)
    } catch {
      continue
    }

    for (const file of files.sort()) {
      if (!isConversationFile(file, root.extensions)) continue
      const path = join(root.dir, file)
      const s = await stat(path).catch(() => null)
      if (!s?.isFile()) continue
      sources.push({
        path,
        project: root.project,
        provider: 'antigravity',
      })
    }
  }

  if (includeStatusLineEvents) {
    const statusLinePath = getAntigravityStatusLineEventsPath()
    const statusLineStat = await stat(statusLinePath).catch(() => null)
    if (statusLineStat?.isFile()) {
      sources.push({
        path: statusLinePath,
        project: 'antigravity-cli',
        provider: 'antigravity',
      })
    }
  }

  return sources
}

function parseStatusLinePayload(input: unknown): StatusLineEvent | null {
  if (!input || typeof input !== 'object') return null
  const payload = input as StatusLinePayload
  if (typeof payload.conversation_id !== 'string' || payload.conversation_id.length === 0) return null
  const usage = payload.context_window?.current_usage
  if (!usage) return null

  const event: StatusLineEvent = {
    at: new Date().toISOString(),
    conversationId: payload.conversation_id,
    sessionId: typeof payload.session_id === 'string' ? payload.session_id : undefined,
    model: typeof payload.model === 'string'
      ? payload.model
      : payload.model?.id ?? payload.model?.display_name ?? 'unknown',
    usage: {
      inputTokens: parseFiniteToken(usage.input_tokens),
      outputTokens: parseFiniteToken(usage.output_tokens),
      cacheCreationInputTokens: parseFiniteToken(usage.cache_creation_input_tokens),
      cacheReadInputTokens: parseFiniteToken(usage.cache_read_input_tokens),
    },
  }

  const u = event.usage
  if (u.inputTokens === 0 && u.outputTokens === 0 && u.cacheCreationInputTokens === 0 && u.cacheReadInputTokens === 0) {
    return null
  }
  if (event.model === 'unknown') return null
  return event
}

export async function recordAntigravityStatusLinePayload(input: unknown): Promise<boolean> {
  const event = parseStatusLinePayload(input)
  if (!event) return false

  const path = getAntigravityStatusLineEventsPath()
  await mkdir(getCodeburnCacheDir(), { recursive: true, mode: 0o700 })
  const fd = await open(path, 'a', 0o600)
  try {
    await fd.appendFile(`${JSON.stringify(event)}\n`, { encoding: 'utf-8' })
  } finally {
    await fd.close()
  }
  return true
}

function parseStatusLineEvent(input: unknown): StatusLineEvent | null {
  if (!input || typeof input !== 'object') return null
  const event = input as StatusLineEvent
  if (typeof event.at !== 'string' || Number.isNaN(new Date(event.at).getTime())) return null
  if (typeof event.conversationId !== 'string' || event.conversationId.length === 0) return null
  if (typeof event.model !== 'string' || event.model.length === 0) return null
  if (!event.usage || typeof event.usage !== 'object') return null

  const usage = {
    inputTokens: parseFiniteToken(event.usage.inputTokens),
    outputTokens: parseFiniteToken(event.usage.outputTokens),
    cacheCreationInputTokens: parseFiniteToken(event.usage.cacheCreationInputTokens),
    cacheReadInputTokens: parseFiniteToken(event.usage.cacheReadInputTokens),
  }

  if (
    usage.inputTokens === 0 &&
    usage.outputTokens === 0 &&
    usage.cacheCreationInputTokens === 0 &&
    usage.cacheReadInputTokens === 0
  ) return null

  return {
    at: event.at,
    conversationId: event.conversationId,
    sessionId: typeof event.sessionId === 'string' ? event.sessionId : undefined,
    model: event.model,
    usage,
  }
}

function hasRpcCacheForConversation(seenKeys: Set<string>, conversationId: string): boolean {
  const prefix = `antigravity:${conversationId}:`
  for (const key of seenKeys) {
    if (key.startsWith(prefix)) return true
  }
  return false
}

async function parseStatusLineCalls(source: SessionSource, seenKeys: Set<string>): Promise<ParsedProviderCall[]> {
  const raw = await readFile(source.path, 'utf-8').catch(() => '')
  const runsByConversation = new Map<string, Array<{ event: StatusLineEvent; signature: string; count: number }>>()

  for (const line of raw.split(/\r?\n/)) {
    if (!line.trim()) continue
    let parsed: unknown
    try {
      parsed = JSON.parse(line)
    } catch {
      continue
    }

    const event = parseStatusLineEvent(parsed)
    if (!event) continue
    if (hasRpcCacheForConversation(seenKeys, event.conversationId)) continue

    const signature = usageSignature(event)
    const runs = runsByConversation.get(event.conversationId) ?? []
    const lastRun = runs.at(-1)
    if (lastRun?.signature === signature) {
      lastRun.count += 1
      lastRun.event = event
    } else {
      runs.push({ event, signature, count: 1 })
      runsByConversation.set(event.conversationId, runs)
    }
  }

  const results: ParsedProviderCall[] = []

  for (const runs of runsByConversation.values()) {
    let turnIndex = 0
    let previousSnapshotUsage: StatusLineEvent['usage'] | null = null
    for (let i = 0; i < runs.length; i++) {
      const run = runs[i]!
      const isLastRun = i === runs.length - 1
      if (run.count === 1 && !isLastRun) continue

      const event = run.event
      const signature = run.signature
      const billableUsage = previousSnapshotUsage && usageIsMonotonic(event.usage, previousSnapshotUsage)
        ? usageDelta(event.usage, previousSnapshotUsage)
        : event.usage
      previousSnapshotUsage = event.usage
      if (!usageHasTokens(billableUsage)) continue

      const dedupKey = `antigravity-statusline:${event.conversationId}:${turnIndex}:${signature}`
      turnIndex += 1
      if (seenKeys.has(dedupKey)) continue

      const u = billableUsage
      const costUSD = calculateCost(
        normalizePricingModel(event.model),
        u.inputTokens,
        u.outputTokens,
        u.cacheCreationInputTokens,
        u.cacheReadInputTokens,
        0,
      )

      results.push({
        provider: 'antigravity',
        model: event.model,
        inputTokens: u.inputTokens,
        outputTokens: u.outputTokens,
        cacheCreationInputTokens: u.cacheCreationInputTokens,
        cacheReadInputTokens: u.cacheReadInputTokens,
        cachedInputTokens: 0,
        // StatusLine current_usage exposes aggregate output tokens, not a
        // separate thinking/response split. Preserve the exact total instead
        // of inventing a breakdown.
        reasoningTokens: 0,
        webSearchRequests: 0,
        costUSD,
        tools: [],
        bashCommands: [],
        timestamp: event.at,
        speed: 'standard',
        deduplicationKey: dedupKey,
        userMessage: '',
        sessionId: event.conversationId,
        project: source.project,
      })
    }
  }

  return results
}

export function shouldReparseAntigravitySource(path: string, cachedTurnCount: number): boolean {
  if (cachedTurnCount === 0) return true
  const entry = cacheStates.get(currentCacheDir())?.cache.cascades[antigravityCascadeIdFromPath(path)]
  if (entry?.mtimeMs === -1) return true
  return isAntigravityStatusLineEventsPath(path)
}

// Loads the results cache before the session cache decides which sources to
// reparse, so a cascade served from the previous cache version is retried.
export async function preloadAntigravityCache(cacheDir: string): Promise<void> {
  await loadCache(resolve(cacheDir))
}

async function findCascadeSource(cascadeId: string): Promise<SessionSource | null> {
  const sources = await discoverAntigravitySessionSources()
  return sources.find(source => {
    const lower = source.path.replace(/\\/g, '/').toLowerCase()
    return (lower.includes('/.gemini/antigravity-cli/') || lower.includes('/.gemini/antigravity-ide/')) &&
      antigravityCascadeIdFromPath(source.path) === cascadeId
  }) ?? null
}

export async function snapshotAntigravityStatusLinePayload(input: unknown): Promise<boolean> {
  const event = parseStatusLinePayload(input)
  if (!event) return false

  const cascadeId = event.conversationId
  const source = await findCascadeSource(cascadeId)
  if (!source) return false

  const s = await stat(source.path).catch(() => null)
  if (!s) return false

  const cacheDir = currentCacheDir()
  const state = await loadCache(cacheDir)
  const cache = state.cache
  const cached = cache.cascades[cascadeId]
  if (cached && cached.mtimeMs === s.mtimeMs && cached.sizeBytes === s.size && cached.calls.length > 0) {
    return true
  }

  // 仅使用纯本地只读 SQLite 解析，不探测宿主进程、不调用任何本地内部 RPC
  try {
    const snapshotCalls = await parseSqliteGenMetadataCalls(source.path, cascadeId)
    if (snapshotCalls.length === 0) return false
    assignStableTimestamps(snapshotCalls, cached?.calls, new Date(s.mtimeMs).toISOString())
    cache.cascades[cascadeId] = {
      mtimeMs: s.mtimeMs,
      sizeBytes: s.size,
      calls: snapshotCalls,
    }
    state.dirty = true
    await flushCache(undefined, cacheDir)
    return cache.cascades[cascadeId]!.calls.length > 0
  } catch {
    return false
  }
}

function extractPosixWorkspaceFromUrl(rawUrl: string): string | undefined {
  try {
    const parsed = new URL(rawUrl)
    if (parsed.protocol !== 'file:') return undefined
    const pathname = decodeURIComponent(parsed.pathname).replace(/\/+$/, '')
    if (!pathname || pathname === '/') return undefined
    // WSL mounted project directory: /mnt/projects/<ProjectName>_<PID>
    const mountedMatch = /^\/mnt\/projects\/([^/]+?)(?:_\d+)?(?:\/|$)/.exec(pathname)
    if (mountedMatch?.[1]) return `/mnt/projects/${mountedMatch[1]}`
    // WSL /mnt/<drive>/... mapped back to Windows drive path
    const driveMatch = /^\/mnt\/([a-zA-Z])\/(.+)$/.exec(pathname)
    if (driveMatch?.[1] && driveMatch[2]) {
      return `${driveMatch[1].toUpperCase()}:\\${driveMatch[2].replace(/\//g, '\\')}`
    }
    return pathname
  } catch {
    return undefined
  }
}

async function extractWorkspacePath(filePath: string): Promise<string | undefined> {
  let text = ''
  if (filePath.endsWith('.db') && isSqliteAvailable()) {
    try {
      const db = openDatabase(filePath)
      const rows = db.query<{ data: Uint8Array }>('SELECT data FROM trajectory_metadata_blob')
      db.close()
      const textDecoder = new TextDecoder('utf-8', { fatal: false })
      text = rows.map(r => textDecoder.decode(r.data)).join(' ')
    } catch { /* ignore and fallback */ }
  }

  if (!text) {
    try {
      text = await readFile(filePath, 'utf-8')
    } catch {
      return undefined
    }
  }

  const match = text.match(/file:\/\/\/[^\x00-\x1F\x7F"'\s]+/i)
  if (!match) return undefined

  if (isWslUncPath(filePath)) {
    return extractPosixWorkspaceFromUrl(match[0])
  }

  try {
    return fileURLToPath(match[0])
  } catch {
    return extractPosixWorkspaceFromUrl(match[0])
  }
}

function sanitizeProject(path: string): string {
  return basename(path.replace(/\\/g, '/'))
}

function applyAntigravityProject(call: ParsedProviderCall, source: SessionSource, projectPath: string | undefined): void {
  const distroLabel = wslDistroLabel(source.path)
  if (projectPath) {
    const baseName = sanitizeProject(projectPath)
    if (distroLabel) {
      // Non-path display label in projectPath prevents unsanitizePath('-') from
      // splitting hyphens AND prevents cross-provider merging with host paths.
      const label = /^(HH|CB)$/i.test(baseName) || baseName.toLowerCase() === distroLabel.toLowerCase()
        ? `[${distroLabel}]`
        : `[${distroLabel}] ${baseName}`
      call.project = label
      call.projectPath = label
    } else {
      call.projectPath = projectPath
      call.project = baseName
    }
    return
  }

  if (distroLabel) {
    const label = `[${distroLabel}]`
    call.project = label
    call.projectPath = label
    return
  }

  call.project = source.project
}

// gen_metadata rows and RPC entries without a real ChatStartMetadata.created_at
// carry no per-call timestamp. Left empty, those calls are dropped by the
// date-range filters in parser.ts (`if (!callTs) continue`), so each needs a
// fallback. The fallback must be *stable* across file rewrites: the generic
// session-cache persists whatever timestamp is emitted, and a non-durable
// source is cleared and reparsed whenever its mtime changes, so stamping the
// current mtime on every reparse would retro-date the whole session forward.
//
// assignStableTimestamps carries forward the timestamp already recorded for a
// dedup key (its first-seen time, held in the durable Antigravity cache) and
// only falls back to the current file mtime for genuinely new calls. Real
// timestamps (created_at) are preserved untouched. This runs on the fresh-parse
// paths whose result is written back to the cache.
function assignStableTimestamps(
  calls: ParsedProviderCall[],
  priorCalls: readonly ParsedProviderCall[] | undefined,
  firstSeenTimestamp: string,
): void {
  const priorByKey = new Map<string, string>()
  for (const prior of priorCalls ?? []) {
    if (prior.timestamp) priorByKey.set(prior.deduplicationKey, prior.timestamp)
  }
  for (const call of calls) {
    if (call.timestamp) continue
    call.timestamp = priorByKey.get(call.deduplicationKey) ?? firstSeenTimestamp
  }
}

// Emit-time safety net for cache-hit / cached-fallback paths, where the calls
// already carry stable timestamps from a prior parse. Applied to a copy so the
// cache is never mutated; only fills a still-empty timestamp defensively.
function withFallbackTimestamp(call: ParsedProviderCall, fallbackTimestamp: string): ParsedProviderCall {
  return call.timestamp ? call : { ...call, timestamp: fallbackTimestamp }
}

function createParser(source: SessionSource, seenKeys: Set<string>): SessionParser {
  return {
    async *parse(): AsyncGenerator<ParsedProviderCall> {
      if (isAntigravityStatusLineEventsPath(source.path)) {
        for (const call of await parseStatusLineCalls(source, seenKeys)) {
          seenKeys.add(call.deduplicationKey)
          yield call
        }
        return
      }

      const cascadeId = antigravityCascadeIdFromPath(source.path)
      const state = await loadCache(currentCacheDir())
      const cache = state.cache

      const s = await stat(source.path).catch(() => null)
      if (!s) return

      const projectPath = await extractWorkspacePath(source.path)
      const fallbackTimestamp = new Date(s.mtimeMs).toISOString()

      const cached = cache.cascades[cascadeId]
      if (cached && cached.mtimeMs === s.mtimeMs && cached.sizeBytes === s.size && cached.calls.length > 0) {
        for (const call of cached.calls) {
          applyAntigravityProject(call, source, projectPath)
          if (seenKeys.has(call.deduplicationKey)) continue
          seenKeys.add(call.deduplicationKey)
          yield withFallbackTimestamp(call, fallbackTimestamp)
        }
        return
      }

      const sqliteResults = await parseSqliteGenMetadataCalls(source.path, cascadeId)
      if (sqliteResults.length > 0) {
        assignStableTimestamps(sqliteResults, cached?.calls, fallbackTimestamp)
        for (const call of sqliteResults) {
          applyAntigravityProject(call, source, projectPath)
        }

        cache.cascades[cascadeId] = {
          mtimeMs: s.mtimeMs,
          sizeBytes: s.size,
          calls: sqliteResults,
        }
        state.dirty = true

        for (const call of sqliteResults) {
          if (seenKeys.has(call.deduplicationKey)) continue
          seenKeys.add(call.deduplicationKey)
          yield call
        }
        return
      }

      // 仅使用纯本地只读 .db 解析与既有磁盘缓存，彻底禁用宿主进程扫描与 127.0.0.1 内部 RPC 回退
      const fallback = cached ?? (source.path.toLowerCase().endsWith('.pb')
        ? await adoptPreviousVersionCascade(currentCacheDir(), state, cascadeId)
        : undefined)
      if (fallback) {
        for (const call of fallback.calls) {
          applyAntigravityProject(call, source, projectPath)
          if (seenKeys.has(call.deduplicationKey)) continue
          seenKeys.add(call.deduplicationKey)
          yield withFallbackTimestamp(call, fallbackTimestamp)
        }
      }
    },
  }
}

const modelDisplayNames: Record<string, string> = {
  'gemini-pro-agent': 'Gemini Pro',
  'gemini-3-pro': 'Gemini 3 Pro',
  'gemini-3.1-pro-high': 'Gemini 3.1 Pro',
  'gemini-3.1-pro-low': 'Gemini 3.1 Pro (Low)',
  'gemini-3-flash': 'Gemini 3 Flash',
  'gemini-3-flash-agent': 'Gemini 3 Flash',
  'gemini-3.5-flash': 'Gemini 3.5 Flash',
  'gemini-3.5-flash-high': 'Gemini 3.5 Flash',
  'gemini-3.5-flash-medium': 'Gemini 3.5 Flash',
  'gemini-3.5-flash-low': 'Gemini 3.5 Flash',
  'Gemini 3.5 Flash (High)': 'Gemini 3.5 Flash',
  'Gemini 3.5 Flash (Medium)': 'Gemini 3.5 Flash',
  'Gemini 3.5 Flash (Low)': 'Gemini 3.5 Flash',
  'gemini-3.8-flash': 'Gemini 3.8 Flash',
  'gemini-3.8-flash-high': 'Gemini 3.8 Flash',
  'gemini-3.8-flash-medium': 'Gemini 3.8 Flash',
  'gemini-3.8-flash-low': 'Gemini 3.8 Flash',
  'gemini-3.1-flash-image': 'Gemini 3.1 Flash',
  'gemini-3.1-flash-lite': 'Gemini 3.1 Flash Lite',
  'claude-opus-4-6-thinking': 'Opus 4.6',
  'claude-sonnet-4-6': 'Sonnet 4.6',
}

export function createAntigravityProvider(): Provider {
  return {
    name: 'antigravity',
    displayName: 'Antigravity',

    modelDisplayName(model: string): string {
      return ownValue(modelDisplayNames, model) ?? model
    },

    toolDisplayName(rawTool: string): string {
      return normalizeAntigravityToolCall(rawTool)
    },

    async probeRoots(): Promise<ProbeRoot[]> {
      return [
        ...conversationRoots().map(root => ({ path: root.dir, label: 'conversations' })),
        { path: getAntigravityStatusLineEventsPath(), label: 'statusline' },
      ]
    },

    async discoverSessions(): Promise<SessionSource[]> {
      return discoverAntigravitySessionSources()
    },

    createSessionParser(source: SessionSource, seenKeys: Set<string>): SessionParser {
      return createParser(source, seenKeys)
    },
  }
}

export async function flushAntigravityCache(liveCascadeIds?: Set<string>, cacheDir?: string): Promise<void> {
  await flushCache(liveCascadeIds, cacheDir ? resolve(cacheDir) : currentCacheDir())
}

export const antigravity = createAntigravityProvider()

let cachedLiveModels: { path: string; mtimeMs: number; models: Map<string, string> } | null = null

export async function getCachedAntigravityModel(cascadeId: string): Promise<string | null> {
  const dir = currentCacheDir()
  const inMemory = cacheStates.get(dir)?.cache.cascades?.[cascadeId]
  if (inMemory?.calls?.length) {
    const last = inMemory.calls[inMemory.calls.length - 1]
    if (last?.model) return last.model
  }

  const cachePath = getCachePath(dir)
  const info = await stat(cachePath).catch(() => null)
  if (!info?.isFile()) return null

  if (!cachedLiveModels || cachedLiveModels.path !== cachePath || cachedLiveModels.mtimeMs !== info.mtimeMs) {
    try {
      const raw = JSON.parse(await readFile(cachePath, 'utf-8')) as AntigravityCache
      const models = new Map<string, string>()
      if (isCurrentCache(raw)) {
        for (const [id, entry] of Object.entries(raw.cascades)) {
          const last = entry?.calls?.[entry.calls.length - 1]
          if (last?.model) models.set(id, last.model)
        }
      }
      cachedLiveModels = { path: cachePath, mtimeMs: info.mtimeMs, models }
    } catch {
      return null
    }
  }

  return cachedLiveModels.models.get(cascadeId) ?? null
}
