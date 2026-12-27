// @vitest-environment node
import { EventEmitter } from 'node:events'
import { describe, it, expect, vi, beforeEach } from 'vitest'

const {
  createdOptions,
  loadURLMock,
  loadFileMock,
  openExternalMock,
  spawnMock,
  setBoundsMock,
  setIgnoreMouseEventsMock,
  setAlwaysOnTopMock,
  powerMonitorEmitter,
  screenEmitter,
  cursorPoint,
} = vi.hoisted(() => {
  const { EventEmitter: EE } = require('node:events') as typeof import('node:events')
  return {
    createdOptions: [] as Array<Record<string, unknown>>,
    loadURLMock: vi.fn(async () => {}),
    loadFileMock: vi.fn(async () => {}),
    openExternalMock: vi.fn(async () => {}),
    spawnMock: vi.fn(),
    setBoundsMock: vi.fn(),
    setIgnoreMouseEventsMock: vi.fn(),
    setAlwaysOnTopMock: vi.fn(),
    powerMonitorEmitter: new EE(),
    screenEmitter: new EE(),
    cursorPoint: { x: 0, y: 0 },
  }
})

const workArea = { x: 0, y: 0, width: 1920, height: 1040 }

vi.mock('electron', () => ({
  app: {
    isPackaged: false,
    getLoginItemSettings: () => ({ openAtLogin: false }),
    setLoginItemSettings: vi.fn(),
  },
  powerMonitor: powerMonitorEmitter,
  BrowserWindow: class MockBrowserWindow extends EventEmitter {
    private bounds = { x: 1516, y: 412, width: 400, height: 600 }
    webContents = {
      on: vi.fn(),
      setWindowOpenHandler: vi.fn(),
      send: vi.fn(),
    }
    isDestroyed = () => false
    isVisible = () => true
    isAlwaysOnTop = () => true
    show = vi.fn()
    showInactive = vi.fn()
    getBounds = () => this.bounds
    setBounds = (b: { x: number; y: number; width: number; height: number }) => {
      this.bounds = b
      setBoundsMock(b)
    }
    setMinimumSize = vi.fn()
    setResizable = vi.fn()
    setAlwaysOnTop = setAlwaysOnTopMock
    setVisibleOnAllWorkspaces = vi.fn()
    setIgnoreMouseEvents = setIgnoreMouseEventsMock
    loadURL = loadURLMock
    loadFile = loadFileMock
    constructor(opts: Record<string, unknown>) {
      super()
      createdOptions.push(opts)
    }
  },
  screen: Object.assign(screenEmitter, {
    getPrimaryDisplay: () => ({ workArea }),
    getDisplayMatching: () => ({ workArea }),
    getCursorScreenPoint: () => ({ ...cursorPoint }),
  }),
  shell: { openExternal: openExternalMock },
  Menu: { buildFromTemplate: vi.fn(() => ({})) },
  nativeImage: { createFromPath: vi.fn(() => ({})), createEmpty: vi.fn(() => ({})) },
  Tray: class MockTray {
    setToolTip = vi.fn()
    setContextMenu = vi.fn()
    on = vi.fn()
    popUpContextMenu = vi.fn()
  },
}))

vi.mock('node:child_process', () => ({
  spawn: (...args: unknown[]) => spawnMock(...args),
}))

vi.mock('./cli', () => ({
  resolveTarget: () => ({ kind: 'external', bin: 'codeburn' }),
}))

import {
  COLLAPSED_SIZE,
  computeExpandedBounds,
  createWidgetWindow,
  EDGE_SNAP_MARGIN,
  EXPANDED_SIZE,
  isWidgetMode,
  snapBoundsToWorkAreaEdge,
  WebDashboardLauncher,
} from './widget'

describe('widget mode', () => {
  beforeEach(() => {
    createdOptions.length = 0
    loadURLMock.mockClear()
    loadFileMock.mockClear()
    openExternalMock.mockClear()
    spawnMock.mockClear()
    setBoundsMock.mockClear()
    setIgnoreMouseEventsMock.mockClear()
    setAlwaysOnTopMock.mockClear()
    powerMonitorEmitter.removeAllListeners()
    screenEmitter.removeAllListeners()
    cursorPoint.x = 0
    cursorPoint.y = 0
  })

  it('detects --widget flag or CODEBURN_WIDGET=1', () => {
    expect(isWidgetMode(['node', 'main.js', '--widget'], {})).toBe(true)
    expect(isWidgetMode(['node', 'main.js'], { CODEBURN_WIDGET: '1' })).toBe(true)
    expect(isWidgetMode(['node', 'main.js'], {})).toBe(false)
  })

  it('creates a frameless transparent collapsed pill window and expands to 400x600 on hover', () => {
    const { controller } = createWidgetWindow({
      preloadPath: '/tmp/preload.js',
      devServerUrl: 'http://127.0.0.1:5173',
      rendererHtmlPath: '/tmp/widget.html',
    })

    expect(createdOptions).toHaveLength(1)
    const opts = createdOptions[0]
    expect(opts.frame).toBe(false)
    expect(opts.transparent).toBe(true)
    expect(opts.hasShadow).toBe(false)
    expect(opts.skipTaskbar).toBe(true)
    expect(opts.alwaysOnTop).toBe(true)
    expect(opts.width).toBe(EXPANDED_SIZE.width)
    expect(opts.height).toBe(EXPANDED_SIZE.height)
    expect(loadURLMock).toHaveBeenCalledWith('http://127.0.0.1:5173/widget.html')
    expect(setIgnoreMouseEventsMock).toHaveBeenCalledWith(true, { forward: true })

    expect(controller.isExpanded()).toBe(false)
    expect(controller.setExpanded(true)).toEqual({
      expanded: true,
      anchorLeft: 352,
      anchorTop: 0,
    })
    expect(setIgnoreMouseEventsMock).toHaveBeenLastCalledWith(false)

    expect(controller.setExpanded(false)).toEqual({
      expanded: false,
      anchorLeft: 352,
      anchorTop: 0,
    })
    expect(setIgnoreMouseEventsMock).toHaveBeenLastCalledWith(true, { forward: true })
  })

  it('snaps dragged pill bounds to screen edges when within threshold', () => {
    const workArea = { x: 0, y: 0, width: 1920, height: 1040 }
    expect(snapBoundsToWorkAreaEdge({ x: 18, y: 300, width: 56, height: 216 }, workArea)).toEqual({
      x: EDGE_SNAP_MARGIN,
      y: 300,
      width: 56,
      height: 216,
    })
    expect(snapBoundsToWorkAreaEdge({ x: 1850, y: 810, width: 56, height: 216 }, workArea)).toEqual({
      x: 1920 - 56 - EDGE_SNAP_MARGIN,
      y: 1040 - 216 - EDGE_SNAP_MARGIN,
      width: 56,
      height: 216,
    })
  })

  it('expands leftward when the pill is parked near the right screen edge', () => {
    const bounds = computeExpandedBounds(
      { x: 1822, y: 400, width: 56, height: 216 },
      { x: 0, y: 0, width: 1920, height: 1040 },
    )
    expect(bounds).toEqual({ x: 1478, y: 400, width: 400, height: 600 })
  })

  it('starts codeburn web once, opens it in browser, and reuses the running server', async () => {
    const child = new EventEmitter() as EventEmitter & {
      stdout: EventEmitter
      stderr: EventEmitter
      exitCode: number | null
      killed: boolean
      kill: () => void
    }
    child.stdout = new EventEmitter()
    child.stderr = new EventEmitter()
    child.exitCode = null
    child.killed = false
    child.kill = vi.fn(() => {
      child.killed = true
      child.exitCode = 0
    })

    spawnMock.mockReturnValueOnce(child)

    const launcher = new WebDashboardLauncher()
    const first = launcher.open()
    child.stdout.emit('data', Buffer.from('\n  CodeBurn dashboard at http://127.0.0.1:3847\n'))

    await expect(first).resolves.toEqual({ url: 'http://127.0.0.1:3847' })
    expect(openExternalMock).toHaveBeenCalledWith('http://127.0.0.1:3847')
    expect(spawnMock).toHaveBeenCalledTimes(1)

    // Second click reuses the already-running server without spawning again
    await expect(launcher.open()).resolves.toEqual({ url: 'http://127.0.0.1:3847' })
    expect(spawnMock).toHaveBeenCalledTimes(1)
    expect(openExternalMock).toHaveBeenCalledTimes(2)

    launcher.stop()
    expect(child.kill).toHaveBeenCalledTimes(1)
  })

  it('does not lock hover-expand on OS-originated move events without will-move, and recovers after lock/unlock screen', () => {
    vi.useFakeTimers()
    try {
      const { win, controller } = createWidgetWindow({
        preloadPath: '/tmp/preload.js',
        devServerUrl: 'http://127.0.0.1:5173',
        rendererHtmlPath: '/tmp/widget.html',
      })
      const emitterWin = win as unknown as EventEmitter
      controller.startHoverTracking()

      // 1. OS emits `move` during lock/display reconfiguration without `will-move` / `moved`
      emitterWin.emit('move')

      // Place cursor inside collapsed pill (x: 1516 + 352 = 1868..1916, y: 412..588)
      cursorPoint.x = 1890
      cursorPoint.y = 480
      vi.advanceTimersByTime(100)
      expect(controller.isExpanded()).toBe(true)

      // 2. Simulate user starting a drag right as Win+L locks the screen (no `moved` arrives)
      emitterWin.emit('will-move')
      powerMonitorEmitter.emit('lock-screen')
      expect(controller.isExpanded()).toBe(false)

      // Unlock screen -> should clear stuck drag state, re-sync passthrough & screen-saver topmost
      setAlwaysOnTopMock.mockClear()
      setIgnoreMouseEventsMock.mockClear()
      powerMonitorEmitter.emit('unlock-screen')
      expect(setIgnoreMouseEventsMock).toHaveBeenCalledWith(false)
      expect(setIgnoreMouseEventsMock).toHaveBeenLastCalledWith(true, { forward: true })
      expect(setAlwaysOnTopMock).toHaveBeenCalledWith(true, 'screen-saver')

      // Hovering over the pill after unlock must expand again immediately
      cursorPoint.x = 1890
      cursorPoint.y = 480
      vi.advanceTimersByTime(100)
      expect(controller.isExpanded()).toBe(true)

      controller.stopHoverTracking()
    } finally {
      vi.useRealTimers()
    }
  })
})
