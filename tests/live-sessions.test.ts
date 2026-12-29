import { describe, expect, it } from 'vitest'
import { mkdir, mkdtemp, utimes, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { delimiter, join, resolve } from 'node:path'
import {
  LIVE_WINDOW_SECONDS,
  TAIL_BYTES,
  advanceAntigravityStreamSample,
  buildLiveSessions,
  collectKimicodeInputs,
  collectLiveSessionInputs,
  filterExitedProviderSessions,
  parseAntigravityExecutorContextWindow,
  parseAntigravityTrajectoryWorkspace,
  parseCodexTail,
  resolveLiveContextWindow,
  scanTranscript,
  type LiveSessionInput,
} from '../src/live-sessions.js'
import { collectLiveDshInputs } from '../src/providers/dsh.js'
import { claudeConfigSourceId } from '../src/providers/claude.js'

const NOW = Date.parse('2026-09-01T12:00:00.000Z')

function input(over: Partial<LiveSessionInput> = {}): LiveSessionInput {
  return {
    id: 'session-a',
    provider: 'claude',
    project: 'codeburn',
    branch: 'main',
    model: 'Opus 4.8',
    contextTokens: 100_000,
    contextWindow: 200_000,
    startedMs: NOW - 3_600_000,
    lastActivityMs: NOW - 10_000,
    subagentActivityMs: [],
    ...over,
  }
}

describe('buildLiveSessions', () => {
  it('keeps sessions touched inside the window and drops older ones', () => {
    const block = buildLiveSessions([
      input({ id: 'fresh', lastActivityMs: NOW - 10_000 }),
      input({ id: 'stale', lastActivityMs: NOW - 3_600_000 }),
    ], NOW, LIVE_WINDOW_SECONDS)
    expect(block.sessions.map(s => s.id)).toEqual(['fresh'])
    expect(block.windowSeconds).toBe(LIVE_WINDOW_SECONDS)
  })

  it('counts a session idle for minutes as still live, at ten minutes wide', () => {
    expect(LIVE_WINDOW_SECONDS).toBe(600)
    // A session waiting on the user for five minutes is still open, not gone.
    const block = buildLiveSessions([
      input({ id: 'thinking', lastActivityMs: NOW - 5_000 }),
      input({ id: 'waiting', lastActivityMs: NOW - 300_000 }),
    ], NOW, LIVE_WINDOW_SECONDS)
    expect(block.sessions.map(s => s.id)).toEqual(['thinking', 'waiting'])
    expect(block.sessions.map(s => s.idleSeconds)).toEqual([5, 300])
  })

  it('reports idle from the sub-agent that kept the session alive', () => {
    const block = buildLiveSessions([
      input({ lastActivityMs: NOW - 400_000, subagentActivityMs: [NOW - 20_000] }),
    ], NOW, LIVE_WINDOW_SECONDS)
    expect(block.sessions[0]!.idleSeconds).toBe(20)
  })

  it('keeps a parent alive while only its sub-agent is writing', () => {
    const block = buildLiveSessions([
      input({ id: 'parent', lastActivityMs: NOW - 3_600_000, subagentActivityMs: [NOW - 5_000] }),
    ], NOW, LIVE_WINDOW_SECONDS)
    expect(block.sessions).toHaveLength(1)
    // The sub-agent's write is the session's last activity.
    expect(block.sessions[0]!.lastActivityAt).toBe(new Date(NOW - 5_000).toISOString())
  })

  it('ignores a sub-agent that is itself stale', () => {
    const block = buildLiveSessions([
      input({ lastActivityMs: NOW - 3_600_000, subagentActivityMs: [NOW - 3_700_000] }),
    ], NOW, LIVE_WINDOW_SECONDS)
    expect(block.sessions).toEqual([])
  })

  it('sorts newest first and carries the context fields through', () => {
    const block = buildLiveSessions([
      input({ id: 'older', lastActivityMs: NOW - 60_000 }),
      input({ id: 'newer', lastActivityMs: NOW - 1_000, contextTokens: 42, contextWindow: 1_000_000 }),
    ], NOW, LIVE_WINDOW_SECONDS)
    expect(block.sessions.map(s => s.id)).toEqual(['newer', 'older'])
    expect(block.sessions[0]).toMatchObject({ contextTokens: 42, contextWindow: 1_000_000, branch: 'main' })
  })

  it('treats a missing timestamp as not live rather than as the epoch', () => {
    expect(buildLiveSessions([input({ lastActivityMs: 0 })], NOW, LIVE_WINDOW_SECONDS).sessions).toEqual([])
  })

  it('carries the config source a session runs under, and drops it for other providers (#1523)', () => {
    const block = buildLiveSessions([
      input({ id: 'claude-session', claudeConfigSourceId: 'claude-config:abc123' }),
      input({ id: 'kimicode-session', provider: 'kimicode' }),
    ], NOW, LIVE_WINDOW_SECONDS)
    expect(block.sessions.find(s => s.id === 'claude-session')).toMatchObject({
      claudeConfigSourceId: 'claude-config:abc123',
    })
    expect(block.sessions.find(s => s.id === 'kimicode-session')!.claudeConfigSourceId).toBeUndefined()
  })
})

describe('collectLiveSessionInputs', () => {
  it('tags each live Claude session with its own config directory (#1523)', async () => {
    const home = await mkdtemp(join(tmpdir(), 'live-profiles-'))
    const personal = join(home, '.claude')
    const work = join(home, '.claude-work')
    for (const dir of [personal, work]) {
      await mkdir(join(dir, 'projects', 'users-x-codeburn'), { recursive: true })
    }
    const now = Date.now()
    for (const [dir, id] of [[personal, 's1'], [work, 's2']] as const) {
      await writeFile(join(dir, 'projects', 'users-x-codeburn', `${id}.jsonl`), `${JSON.stringify({
        type: 'user', sessionId: id, cwd: '/Users/x/codeburn', gitBranch: 'main',
      })}\n`)
    }
    const previous = process.env.CLAUDE_CONFIG_DIRS
    // A real Claude Desktop install on the test machine must not leak into the assertions.
    const previousDesktop = process.env.CODEBURN_DESKTOP_SESSIONS_DIR
    process.env.CLAUDE_CONFIG_DIRS = [personal, work].join(delimiter)
    process.env.CODEBURN_DESKTOP_SESSIONS_DIR = join(home, 'no-desktop-sessions')
    try {
      const inputs = await collectLiveSessionInputs(now, LIVE_WINDOW_SECONDS)
      const claude = inputs.filter(input => input.provider === 'claude')
      expect(claude.map(input => input.id).sort()).toEqual(['s1', 's2'])
      expect(claude.find(input => input.id === 's1')!.claudeConfigSourceId)
        .toBe(claudeConfigSourceId(resolve(personal)))
      expect(claude.find(input => input.id === 's2')!.claudeConfigSourceId)
        .toBe(claudeConfigSourceId(resolve(work)))
    } finally {
      if (previous === undefined) delete process.env.CLAUDE_CONFIG_DIRS
      else process.env.CLAUDE_CONFIG_DIRS = previous
      if (previousDesktop === undefined) delete process.env.CODEBURN_DESKTOP_SESSIONS_DIR
      else process.env.CODEBURN_DESKTOP_SESSIONS_DIR = previousDesktop
    }
  })
})

describe('scanTranscript', () => {
  async function transcript(lines: unknown[]): Promise<string> {
    const dir = await mkdtemp(join(tmpdir(), 'live-sessions-'))
    const path = join(dir, 'abc123.jsonl')
    await writeFile(path, lines.map(l => JSON.stringify(l)).join('\n'))
    return path
  }

  it('reads branch, model and the last assistant context', async () => {
    const path = await transcript([
      { type: 'user', sessionId: 's1', cwd: '/Users/x/codeburn', gitBranch: 'feat/dock' },
      {
        type: 'assistant',
        message: {
          role: 'assistant',
          model: 'claude-opus-4-5-20260101',
          usage: { input_tokens: 10, cache_read_input_tokens: 90_000, cache_creation_input_tokens: 1_000, output_tokens: 500 },
        },
      },
    ])
    const scan = await scanTranscript(path)
    expect(scan.sessionId).toBe('s1')
    expect(scan.cwd).toBe('/Users/x/codeburn')
    expect(scan.branch).toBe('feat/dock')
    expect(scan.contextTokens).toBe(91_510)
    expect(scan.contextWindow).toBe(200_000)
    expect(scan.model).toBeTruthy()
  })

  it('takes the last assistant turn, not the largest', async () => {
    const usage = (input: number) => ({
      type: 'assistant',
      message: { role: 'assistant', model: 'claude-sonnet-4-5', usage: { input_tokens: input } },
    })
    const scan = await scanTranscript(await transcript([usage(150_000), usage(20_000)]))
    expect(scan.contextTokens).toBe(20_000)
  })

  it('widens the window when the session outgrew 200k', async () => {
    const scan = await scanTranscript(await transcript([
      { type: 'assistant', message: { role: 'assistant', model: 'claude-sonnet-4-5', usage: { input_tokens: 300_000 } } },
      { type: 'assistant', message: { role: 'assistant', model: 'claude-sonnet-4-5', usage: { input_tokens: 250_000 } } },
    ]))
    expect(scan.contextWindow).toBe(1_000_000)
  })

  it('flags a sidechain and degrades with no usage at all', async () => {
    const scan = await scanTranscript(await transcript([
      { type: 'user', sessionId: 'parent-1', isSidechain: true, cwd: '/Users/x/atlas' },
    ]))
    expect(scan.isSidechain).toBe(true)
    expect(scan.sessionId).toBe('parent-1')
    expect(scan.contextTokens).toBeNull()
    expect(scan.contextWindow).toBeNull()
    expect(scan.model).toBeNull()
  })

  it('reads only the last 256 KB, so anything older than the tail is not seen', async () => {
    expect(TAIL_BYTES).toBe(256 * 1024)
    const usage = {
      type: 'assistant',
      message: { role: 'assistant', model: 'claude-sonnet-4-5', usage: { input_tokens: 4242 } },
    }
    // One real turn, then enough filler to push it clear out of the tail window.
    const filler = { type: 'user', cwd: '/Users/x/codeburn', gitBranch: 'main', pad: 'x'.repeat(2000) }
    const fillerCount = Math.ceil(TAIL_BYTES / JSON.stringify(filler).length) + 20
    const dir = await mkdtemp(join(tmpdir(), 'live-sessions-'))
    const path = join(dir, 'long.jsonl')
    await writeFile(path, [usage, ...Array(fillerCount).fill(filler)].map(l => JSON.stringify(l)).join('\n'))

    const scan = await scanTranscript(path)
    // The identity fields still resolve, because they repeat on every entry.
    expect(scan.branch).toBe('main')
    // The assistant turn is beyond the tail, so no context is reported at all
    // rather than a stale figure read from the head of a huge file.
    expect(scan.contextTokens).toBeNull()
    expect(scan.contextWindow).toBeNull()
  })

  it('still finds a turn that sits just inside the tail', async () => {
    const filler = { type: 'user', cwd: '/Users/x/codeburn', gitBranch: 'main', pad: 'x'.repeat(2000) }
    const fillerCount = Math.floor(TAIL_BYTES / JSON.stringify(filler).length / 2)
    const usage = {
      type: 'assistant',
      message: { role: 'assistant', model: 'claude-sonnet-4-5', usage: { input_tokens: 4242 } },
    }
    const dir = await mkdtemp(join(tmpdir(), 'live-sessions-'))
    const path = join(dir, 'short.jsonl')
    await writeFile(path, [usage, ...Array(fillerCount).fill(filler)].map(l => JSON.stringify(l)).join('\n'))
    expect((await scanTranscript(path)).contextTokens).toBe(4242)
  })

  it('survives malformed lines and an unreadable file', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'live-sessions-'))
    const path = join(dir, 'broken.jsonl')
    await writeFile(path, '{not json\n{"type":"user","gitBranch":"main"}\n')
    expect((await scanTranscript(path)).branch).toBe('main')
    expect((await scanTranscript(join(dir, 'missing.jsonl'))).contextTokens).toBeNull()
  })
})

describe('collectKimicodeInputs', () => {
  const WINDOW_MS = LIVE_WINDOW_SECONDS * 1000

  async function wire(sessionDir: string, agent: string, mtimeMs: number, lines: unknown[] = []): Promise<void> {
    const dir = join(sessionDir, 'agents', agent)
    await mkdir(dir, { recursive: true })
    const path = join(dir, 'wire.jsonl')
    await writeFile(path, lines.map(l => JSON.stringify(l)).join('\n'))
    await utimes(path, new Date(mtimeMs), new Date(mtimeMs))
  }

  async function session(root: string, workDirKey: string, name: string, state: string): Promise<string> {
    const dir = join(root, 'sessions', workDirKey, name)
    await mkdir(dir, { recursive: true })
    await writeFile(join(dir, 'state.json'), state)
    return dir
  }

  async function store(): Promise<string> {
    const root = await mkdtemp(join(tmpdir(), 'kimi-live-'))
    const live = await session(root, 'wd_atlas_aaaaaaaaaaaa', 'session_live-1', JSON.stringify({
      id: 'session_live-1',
      cwd: '/Users/x/Projects/atlas',
      createdAt: NOW - 3_600_000,
    }))
    await wire(live, 'main', NOW - 30_000, [
      { type: 'llm.request', model: 'k2', modelAlias: 'kimi-code/k2', time: NOW - 120_000 },
      { type: 'llm.request', model: 'k3', modelAlias: 'kimi-code/k3', maxTokens: 1_048_576, time: NOW - 30_000 },
      { type: 'usage.record', model: 'kimi-code/k3', usage: { output: 12 }, time: NOW - 30_000 },
      { type: 'token_counting.measured', tokens: 664_620, time: NOW - 30_000 },
    ])
    await wire(live, 'agent-0', NOW - 5_000, [{ type: 'llm.request', model: 'k3' }])

    const stale = await session(root, 'wd_atlas_aaaaaaaaaaaa', 'session_stale-1', JSON.stringify({ cwd: '/Users/x/Projects/atlas' }))
    await wire(stale, 'main', NOW - 3_600_000, [{ type: 'llm.request', model: 'k3' }])

    const broken = await session(root, 'wd_doors_bbbbbbbbbbbb', 'session_broken-1', '{not json')
    await wire(broken, 'main', NOW - 3_600_000, [{ type: 'llm.request', model: 'k3' }])
    return root
  }

  it('reports only the session whose wire was touched inside the window', async () => {
    const inputs = await collectKimicodeInputs(NOW, WINDOW_MS, [await store()])
    expect(inputs).toHaveLength(1)
    expect(inputs[0]).toMatchObject({
      id: 'live-1',
      provider: 'kimicode',
      project: 'atlas',
      branch: null,
      model: 'k3',
      contextTokens: 664_620,
      contextWindow: 1_048_576,
      startedMs: NOW - 3_600_000,
      lastActivityMs: NOW - 30_000,
      subagentActivityMs: [NOW - 5_000],
    })
    // The sub-agent wrote more recently than the session itself, so it is the
    // session's last activity.
    expect(buildLiveSessions(inputs, NOW, LIVE_WINDOW_SECONDS).sessions[0]!.idleSeconds).toBe(5)
  })

  it('keeps a session whose own wire went quiet while a sub-agent runs', async () => {
    const root = await mkdtemp(join(tmpdir(), 'kimi-live-'))
    const dir = await session(root, 'wd_atlas_aaaaaaaaaaaa', 'session_delegating', JSON.stringify({ cwd: '/Users/x/atlas' }))
    await wire(dir, 'main', NOW - 3_600_000, [{ type: 'llm.request', model: 'k3' }])
    await wire(dir, 'agent-1', NOW - 9_000)
    const inputs = await collectKimicodeInputs(NOW, WINDOW_MS, [root])
    expect(inputs.map(i => i.id)).toEqual(['delegating'])
    expect(buildLiveSessions(inputs, NOW, LIVE_WINDOW_SECONDS).sessions).toHaveLength(1)
  })

  it('falls back to the work-dir key when state.json is unreadable', async () => {
    const root = await mkdtemp(join(tmpdir(), 'kimi-live-'))
    const dir = await session(root, 'wd_doors_bbbbbbbbbbbb', 'session_nostate', '{not json')
    await wire(dir, 'main', NOW - 20_000, [{ type: 'llm.request', model: 'k3' }])
    const inputs = await collectKimicodeInputs(NOW, WINDOW_MS, [root])
    expect(inputs).toHaveLength(1)
    expect(inputs[0]).toMatchObject({ project: 'doors', model: 'k3' })
    expect(inputs[0]!.startedMs).toBeGreaterThan(0)
  })

  it('ignores a wire.jsonl buried in an agent blob or file-history tree', async () => {
    const root = await mkdtemp(join(tmpdir(), 'kimi-live-'))
    const dir = await session(root, 'wd_atlas_aaaaaaaaaaaa', 'session_decoys', JSON.stringify({ cwd: '/Users/x/atlas' }))
    await wire(dir, 'main', NOW - 20_000, [{ type: 'llm.request', model: 'k3' }])
    await wire(dir, join('main', 'blobs'), NOW - 1_000)
    await wire(dir, join('main', 'file-history', 'src'), NOW - 1_000)
    const inputs = await collectKimicodeInputs(NOW, WINDOW_MS, [root])
    expect(inputs.map(i => i.id)).toEqual(['decoys'])
    expect(inputs[0]!.subagentActivityMs).toEqual([])
    expect(inputs[0]!.lastActivityMs).toBe(NOW - 20_000)
  })

  it('stays silent on a store that is not there', async () => {
    const root = await mkdtemp(join(tmpdir(), 'kimi-live-'))
    expect(await collectKimicodeInputs(NOW, WINDOW_MS, [join(root, 'missing')])).toEqual([])
  })
})

describe('buildLiveSessions real-time token speed rollup', () => {
  it('sums tokensPerSecond across all concurrently generating agents and excludes idle ones', () => {
    const block = buildLiveSessions([
      input({ id: 'agy-main', provider: 'antigravity', lastActivityMs: NOW - 3_000, tokensPerSecond: 112.4 }),
      input({ id: 'agy-sub', provider: 'antigravity', lastActivityMs: NOW - 5_000, tokensPerSecond: 95.6 }),
      input({ id: 'codex-1', provider: 'codex', lastActivityMs: NOW - 8_000, tokensPerSecond: 42.0 }),
      input({ id: 'claude-idle', provider: 'claude', lastActivityMs: NOW - 60_000, tokensPerSecond: 88.0 }),
    ], NOW, LIVE_WINDOW_SECONDS)

    expect(block.activeGeneratingCount).toBe(3)
    expect(block.totalTokensPerSecond).toBeCloseTo(250.0)
    expect(block.sessions.find(s => s.id === 'agy-main')?.tokensPerSecond).toBe(112.4)
    expect(block.sessions.find(s => s.id === 'claude-idle')?.tokensPerSecond).toBeUndefined()
  })

  it('does not swallow short-interval Antigravity stream deltas or stall forever', () => {
    const t0 = NOW
    const s0 = advanceAntigravityStreamSample(undefined, 10, 500, t0 - 1000, t0)
    const s1 = advanceAntigravityStreamSample(s0.sample, 10, 900, t0 - 1000, t0 + 180)
    expect(s1.sample.anchorBytes).toBe(500)
    expect(s1.sample.anchorAtMs).toBe(t0)

    const s2 = advanceAntigravityStreamSample(s1.sample, 10, 1300, t0 - 1000, t0 + 360)
    expect(s2.tps).toBeGreaterThan(400)
    expect(s2.sample.anchorBytes).toBe(1300)

    // 空轮询在 6s 内短暂保持平滑值，但绝不重置 lastProgressAtMs
    const s3 = advanceAntigravityStreamSample(s2.sample, 10, 1300, t0 - 1000, t0 + 860)
    expect(s3.tps).toBe(s2.tps)
    expect(s3.sample.lastProgressAtMs).toBe(t0 + 360)

    // 停滞超过 6s 必须归零
    const s4 = advanceAntigravityStreamSample(s3.sample, 10, 1300, t0 - 1000, t0 + 7000)
    expect(s4.tps).toBeUndefined()
  })

  it('computes modern Codex TPS from token_usage_record and step boundaries', () => {
    const tail = [
      JSON.stringify({ timestamp: '2026-12-28T03:16:41.164Z', type: 'response_item', payload: { type: 'custom_tool_call_output' } }),
      JSON.stringify({ timestamp: '2026-12-28T03:16:41.166Z', type: 'event_msg', payload: { type: 'token_count', info: { last_token_usage: { output_tokens: 142, total_tokens: 54571 } } } }),
      JSON.stringify({ timestamp: '2026-12-28T03:16:47.674Z', type: 'event_msg', payload: { type: 'item_completed' } }),
      JSON.stringify({ timestamp: '2026-12-28T03:16:47.678Z', type: 'response_item', payload: { type: 'message', role: 'assistant' } }),
      JSON.stringify({ timestamp: '2026-12-28T03:16:47.680Z', type: 'token_usage_record', payload: { model: 'gpt-6.3-astra', usage: { output_tokens: 204, total_tokens: 54897 } } }),
      JSON.stringify({ timestamp: '2026-12-28T03:16:47.681Z', type: 'event_msg', payload: { type: 'token_count', info: { model_context_window: 258400, last_token_usage: { output_tokens: 204, total_tokens: 54897 } } } }),
      JSON.stringify({ timestamp: '2026-12-28T03:16:47.707Z', type: 'event_msg', payload: { type: 'task_complete' } }),
    ].join('\n')
    const parsed = parseCodexTail(tail)
    expect(parsed.turnEnded).toBe(true)
    expect(parsed.model).toBe('gpt-6.3-astra')
    expect(parsed.contextWindow).toBe(258400)
    expect(parsed.tokensPerSecond).toBeGreaterThan(30)
    expect(parsed.tokensPerSecond).toBeLessThan(33)
  })

  it('resolves accurate live context windows across DeepSeek V4/Flash, GLM-5, Codex and Gemini', () => {
    expect(resolveLiveContextWindow('gpt-6.3-astra', 78_712, 258_400)).toBe(258_400)
    expect(resolveLiveContextWindow('deepseek-flash', 492_872)).toBe(1_000_000)
    expect(resolveLiveContextWindow('deepseek-v4.1-flash', 121_353)).toBe(1_000_000)
    expect(resolveLiveContextWindow('deepseek-chat', 60_000)).toBe(128_000)
    expect(resolveLiveContextWindow('GLM-5.4', 58_250)).toBe(200_000)
    expect(resolveLiveContextWindow('GLM-5.4', 250_000)).toBe(1_000_000)
    expect(resolveLiveContextWindow('gemini-4-neon-xhigh', 392_871)).toBe(1_000_000)
    // Antigravity executor_metadata #10.#2.#5 = 512000 权威上限
    const execPb = new Uint8Array([0x52, 6, 0x12, 4, 0x28, 0x80, 0xa0, 0x1f])
    const agyWin = parseAntigravityExecutorContextWindow(execPb)
    expect(agyWin).toBe(512_000)
    expect(resolveLiveContextWindow('gemini-4-neon-xhigh', 476_934, agyWin)).toBe(512_000)
  })

  it('parses Antigravity trajectory_metadata_blob workspace and git branch', () => {
    const enc = new TextEncoder()
    const pbBytes = (field: number, data: Uint8Array): Uint8Array => {
      const out: number[] = []
      let tag = (field << 3) | 2
      while (tag >= 0x80) {
        out.push((tag & 0x7f) | 0x80)
        tag >>>= 7
      }
      out.push(tag)
      let len = data.length
      while (len >= 0x80) {
        out.push((len & 0x7f) | 0x80)
        len >>>= 7
      }
      out.push(len)
      return new Uint8Array([...out, ...data])
    }
    const concat = (...arrs: Uint8Array[]): Uint8Array => {
      const total = arrs.reduce((s, a) => s + a.length, 0)
      const res = new Uint8Array(total)
      let off = 0
      for (const a of arrs) {
        res.set(a, off)
        off += a.length
      }
      return res
    }

    const ws1 = concat(
      pbBytes(1, enc.encode('file:///d:/program%20files/CodeBurn')),
      pbBytes(4, enc.encode('main')),
    )
    expect(parseAntigravityTrajectoryWorkspace(pbBytes(1, ws1))).toEqual({
      project: 'CodeBurn',
      branch: 'main',
    })

    const wsCn = pbBytes(1, enc.encode('file:///f:/WorkSpace/%E6%B5%8B%E8%AF%95%E9%A1%B9%E7%9B%AE'))
    const ws2 = pbBytes(1, enc.encode('file:///f:/WorkSpace/SocialProject'))
    expect(parseAntigravityTrajectoryWorkspace(concat(pbBytes(1, wsCn), pbBytes(1, ws2)))).toEqual({
      project: '测试项目 +1',
      branch: null,
    })

    expect(parseAntigravityTrajectoryWorkspace(pbBytes(7, enc.encode('file:///f%3A/WorkSpace/FitX_Games')))).toEqual({
      project: 'FitX_Games',
      branch: null,
    })

    expect(parseAntigravityTrajectoryWorkspace(pbBytes(18, enc.encode('outside-of-project')))).toEqual({
      project: '无工作区',
      branch: null,
    })
  })

  it('uses full turn duration for multi-chunk Claude assistant messages with same id', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'claude-tps-'))
    const path = join(dir, 'multi.jsonl')
    await writeFile(path, [
      JSON.stringify({ type: 'user', sessionId: 's1', cwd: '/repo', gitBranch: 'main', timestamp: '2026-09-01T12:00:00.000Z' }),
      JSON.stringify({ type: 'assistant', timestamp: '2026-09-01T12:00:29.500Z', message: { id: 'msg_1', role: 'assistant', model: 'claude-sonnet-4-6', usage: { input_tokens: 1000, output_tokens: 2950 } } }),
      JSON.stringify({ type: 'assistant', timestamp: '2026-09-01T12:00:30.000Z', message: { id: 'msg_1', role: 'assistant', model: 'claude-sonnet-4-6', usage: { input_tokens: 1000, output_tokens: 3000 } } }),
    ].join('\n'))
    const scan = await scanTranscript(path)
    // 3000 tok / 30s = 100 tok/s，而非错误使用 0.5s 算出的 2000 tok/s
    expect(scan.tokensPerSecond).toBeCloseTo(100.0, 1)
  })

  it('filters empty DSH sessions, handles second-resolution stream times, and drops exited harness processes', async () => {
    const root = await mkdtemp(join(tmpdir(), 'dsh-live-'))
    const emptyDir = join(root, 'sessions', 'proj-a', 'session-empty')
    const activeDir = join(root, 'sessions', 'proj-b', 'session-real')
    await mkdir(emptyDir, { recursive: true })
    await mkdir(activeDir, { recursive: true })

    await writeFile(join(emptyDir, 'session.v4.jsonl'), [
      JSON.stringify({ type: 'session', version: 4, id: 'empty', cwd: '/proj-a' }),
      JSON.stringify({ type: 'permission/preset', time: NOW - 3000 }),
      JSON.stringify({ type: 'model/selection', time: NOW - 1000 }),
    ].join('\n'))

    const nowSec = Math.floor(NOW / 1000)
    await writeFile(join(activeDir, 'session.v4.jsonl'), [
      JSON.stringify({ type: 'session', version: 4, id: 'real', cwd: '/proj-b', createdAt: NOW - 60_000 }),
      JSON.stringify({
        type: 'assistant/message',
        time: nowSec - 4,
        data: {
          model: 'deepseek-flash',
          usage: { inputTokens: 1000, outputTokens: 500 },
          stream: [{ type: 'chunk', time: nowSec - 9 }, { type: 'chunk', time: nowSec - 4 }],
        },
      }),
      JSON.stringify({ type: 'turn/end', time: NOW - 3900 }),
      JSON.stringify({ type: 'model/selection', time: NOW - 500 }),
    ].join('\n'))

    const inputs = await collectLiveDshInputs(NOW, LIVE_WINDOW_SECONDS * 1000, root)
    expect(inputs.map(i => i.id)).toEqual(['real'])
    expect(inputs[0]!.tokensPerSecond).toBeCloseTo(100.0, 1)
    expect(inputs[0]!.contextWindow).toBe(1_000_000)
    expect(inputs[0]!.lastActivityMs).toBe(NOW - 3900)
    expect(inputs[0]!.turnEnded).toBe(true)

    // 进程退出后立即移除，不再滞留 10 分钟
    expect(filterExitedProviderSessions(inputs, new Set(['explorer.exe']), NOW)).toEqual([])
    expect(filterExitedProviderSessions(inputs, new Set(['deepseek harness.exe']), NOW)).toHaveLength(1)
  })
})
