// 回归测试：Windows NTFS 下 Codex 跨天会话 rollout 文件的 mtime 常冻结在创建时间，
// 即使文件持续追加写入跨越零点也不更新 LastWriteTime。验证冷缓存与热缓存增量追加两种场景下，
// dateRange 为当日时均不会被 mtime 预过滤误跳过，而真正历史旧文件仍能正确跳过。

import { describe, it, expect, beforeEach, afterAll, vi } from 'vitest'
import { mkdir, rm, utimes, writeFile } from 'fs/promises'
import { join } from 'path'

import { clearSessionCache, parseAllSessions } from '../src/parser.js'
import { clearCodexMemCaches } from '../src/codex-cache.js'
import { isCacheComplete } from '../src/session-cache.js'
import { readCacheOnDisk } from './fixtures/session-cache-io.js'

const testRoot = vi.hoisted(() => {
  const base = process.env['TEMP'] || process.env['TMP'] || process.env['TMPDIR'] || '/tmp'
  const root = `${base}/codex-stale-mtime-${process.pid}-${Date.now()}`
  process.env['HOME'] = `${root}/home`
  process.env['USERPROFILE'] = `${root}/home`
  process.env['CODEX_HOME'] = `${root}/codex`
  process.env['CODEBURN_CACHE_DIR'] = `${root}/cache`
  process.env['CODEBURN_WSL'] = '0'
  return root
})

const CODEX_HOME = join(testRoot, 'codex')
const CACHE_DIR = join(testRoot, 'cache')

const DAY1_CREATED = new Date('2026-12-29T09:47:33.000Z')
const DAY2_START = new Date('2026-12-30T00:00:00.000Z')
const DAY2_END = new Date('2026-12-30T23:59:59.999Z')

function sessionMetaLine(id: string): string {
  return JSON.stringify({
    timestamp: '2026-12-29T09:47:33.000Z',
    type: 'session_meta',
    payload: { id, cwd: '/workspace/socialproject', originator: 'Codex Desktop' },
  })
}

function turnContextLine(ts: string, model = 'gpt-6.3-astra'): string {
  return JSON.stringify({
    timestamp: ts,
    type: 'turn_context',
    payload: { model, cwd: '/workspace/socialproject' },
  })
}

function usageRecordLine(ts: string, responseId: string, outTokens = 120): string {
  return JSON.stringify({
    timestamp: ts,
    type: 'token_usage_record',
    payload: {
      response_id: responseId,
      usage: {
        input_tokens: 10000,
        cached_input_tokens: 8000,
        cache_write_input_tokens: 0,
        output_tokens: outTokens,
        reasoning_output_tokens: 10,
        total_tokens: 10000 + outTokens,
      },
    },
  })
}

function countCodexCalls(projects: Awaited<ReturnType<typeof parseAllSessions>>): number {
  let calls = 0
  for (const p of projects) {
    for (const s of p.sessions) {
      for (const t of s.turns) {
        for (const c of t.assistantCalls) {
          if (c.provider === 'codex') calls++
        }
      }
    }
  }
  return calls
}

beforeEach(async () => {
  await rm(CACHE_DIR, { recursive: true, force: true })
  await rm(CODEX_HOME, { recursive: true, force: true })
  process.env['HOME'] = join(testRoot, 'home')
  process.env['USERPROFILE'] = join(testRoot, 'home')
  process.env['CODEX_HOME'] = CODEX_HOME
  process.env['CODEBURN_CACHE_DIR'] = CACHE_DIR
  process.env['CODEBURN_WSL'] = '0'
  clearSessionCache()
  clearCodexMemCaches()
})

afterAll(async () => {
  await rm(testRoot, { recursive: true, force: true })
})

describe('codex stale-mtime cross-day rollout parsing', () => {
  it('parses an uncached cross-day rollout whose mtime is frozen on the previous day', async () => {
    const dir = join(CODEX_HOME, 'sessions', '2026', '12', '29')
    await mkdir(dir, { recursive: true })
    const file = join(dir, 'rollout-2026-12-29T17-47-13-01a2c132-0000-0000-0000-000000000001.jsonl')
    const lines = [
      sessionMetaLine('01a2c132-0000-0000-0000-000000000001'),
      turnContextLine('2026-12-29T09:47:34.000Z'),
      usageRecordLine('2026-12-29T09:48:00.000Z', 'resp_day1_1'),
      usageRecordLine('2026-12-30T01:10:00.000Z', 'resp_day2_1'),
      usageRecordLine('2026-12-30T02:20:00.000Z', 'resp_day2_2'),
    ]
    await writeFile(file, lines.join('\n') + '\n', 'utf-8')
    await utimes(file, DAY1_CREATED, DAY1_CREATED)

    const projects = await parseAllSessions({ start: DAY2_START, end: DAY2_END }, 'codex')
    expect(countCodexCalls(projects)).toBe(2)
  })

  it('re-parses a warm-cached cross-day rollout when size grows while mtime stays frozen', async () => {
    const dir = join(CODEX_HOME, 'sessions', '2026', '12', '29')
    await mkdir(dir, { recursive: true })
    const file = join(dir, 'rollout-2026-12-29T17-47-13-01a2c132-0000-0000-0000-000000000002.jsonl')

    // 首次解析：跨过零点后刚落下第 1 条记录，mtime 仍停在昨日创建时间
    const initial = [
      sessionMetaLine('01a2c132-0000-0000-0000-000000000002'),
      turnContextLine('2026-12-29T09:47:34.000Z'),
      usageRecordLine('2026-12-29T09:48:00.000Z', 'resp_prev_1'),
      usageRecordLine('2026-12-30T00:00:01.000Z', 'resp_today_1'),
    ]
    await writeFile(file, initial.join('\n') + '\n', 'utf-8')
    await utimes(file, DAY1_CREATED, DAY1_CREATED)

    const first = await parseAllSessions({ start: DAY2_START, end: DAY2_END }, 'codex')
    expect(countCodexCalls(first)).toBe(1)

    // 模拟一上午持续追加写入，文件体积增大但 Windows NTFS mtime 纹丝不动
    const grown = [
      ...initial,
      usageRecordLine('2026-12-30T01:30:00.000Z', 'resp_today_2', 200),
      usageRecordLine('2026-12-30T02:45:00.000Z', 'resp_today_3', 300),
    ]
    await writeFile(file, grown.join('\n') + '\n', 'utf-8')
    await utimes(file, DAY1_CREATED, DAY1_CREATED)

    clearSessionCache()
    clearCodexMemCaches()

    const second = await parseAllSessions({ start: DAY2_START, end: DAY2_END }, 'codex')
    expect(countCodexCalls(second)).toBe(3)
  })

  it('still skips genuinely historical rollouts whose tail timestamp predates the range', async () => {
    const dir = join(CODEX_HOME, 'sessions', '2026', '12', '20')
    await mkdir(dir, { recursive: true })
    const file = join(dir, 'rollout-2026-12-20T10-00-00-01a2c132-0000-0000-0000-000000000003.jsonl')
    const oldTime = new Date('2026-12-20T10:00:00.000Z')
    const lines = [
      sessionMetaLine('01a2c132-0000-0000-0000-000000000003'),
      turnContextLine('2026-12-20T10:00:01.000Z'),
      usageRecordLine('2026-12-20T10:05:00.000Z', 'resp_old_1'),
    ]
    await writeFile(file, lines.join('\n') + '\n', 'utf-8')
    await utimes(file, oldTime, oldTime)

    const projects = await parseAllSessions({ start: DAY2_START, end: DAY2_END }, 'codex')
    expect(countCodexCalls(projects)).toBe(0)

    const raw = await readCacheOnDisk()
    expect(Object.keys(raw.providers['codex']?.files ?? {}).length).toBe(0)
    expect(isCacheComplete(raw, 'codex', DAY2_START.getTime())).toBe(true)
    expect(isCacheComplete(raw, 'codex')).toBe(false)
  })
})
