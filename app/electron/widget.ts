import { spawn, type ChildProcess } from 'node:child_process'
import { existsSync } from 'node:fs'
import path from 'node:path'
import { app, BrowserWindow, Menu, nativeImage, powerMonitor, screen, shell, Tray } from 'electron'

import { resolveTarget } from './cli'

const WEB_URL_RE = /http:\/\/127\.0\.0\.1:\d+/
const WEB_START_TIMEOUT_MS = 12_000

export const COLLAPSED_SIZE = { width: 48, height: 176 } as const
export const EXPANDED_SIZE = { width: 400, height: 600 } as const

export type WidgetExpandState = {
  expanded: boolean
  anchorLeft: number
  anchorTop: number
}

export const EDGE_SNAP_THRESHOLD = 28
export const EDGE_SNAP_MARGIN = 4

export function getWidgetLoginItemArgs(): { path: string; args: string[] } {
  const args = app.isPackaged ? ['--widget'] : [path.join(__dirname, 'main.js'), '--widget']
  return { path: process.execPath, args }
}

export function getWidgetAutoLaunch(): boolean {
  try {
    const spec = getWidgetLoginItemArgs()
    return app.getLoginItemSettings(spec).openAtLogin
  } catch {
    return false
  }
}

export function setWidgetAutoLaunch(enabled: boolean): boolean {
  try {
    const spec = getWidgetLoginItemArgs()
    app.setLoginItemSettings({
      openAtLogin: Boolean(enabled),
      path: spec.path,
      args: spec.args,
    })
    return app.getLoginItemSettings(spec).openAtLogin
  } catch {
    return false
  }
}

export function createWidgetTray(options: {
  win: BrowserWindow
  controller: WidgetWindowController
  onOpenWeb: () => void
  onRefreshPricing?: () => Promise<void> | void
  onQuit: () => void
}): Tray {
  const iconCandidates = [
    ...(app.isPackaged && process.resourcesPath ? [path.join(process.resourcesPath, 'widget-icon.ico')] : []),
    path.join(__dirname, '..', '..', 'build', 'widget-icon.ico'),
    path.join(__dirname, '..', '..', 'build', 'icon.png'),
  ]
  const iconPath = iconCandidates.find(p => existsSync(p))
  const image = iconPath ? nativeImage.createFromPath(iconPath) : nativeImage.createEmpty()
  const version = typeof app.getVersion === 'function' ? app.getVersion() : ''
  const titleWithVersion = version ? `CodeBurn Live v${version}` : 'CodeBurn Live'
  const tray = new Tray(image)
  tray.setToolTip(titleWithVersion)
  let refreshingPricing = false

  const rebuildMenu = () => {
    const menu = Menu.buildFromTemplate([
      { label: titleWithVersion, enabled: false },
      { type: 'separator' },
      {
        label: options.controller.isExpanded() ? '收起为悬浮胶囊' : '展开实时面板',
        click: () => {
          if (options.win.isDestroyed()) return
          if (!options.win.isVisible()) options.win.show()
          if (options.controller.isExpanded()) {
            options.controller.requestCollapse()
          } else {
            const state = options.controller.setExpanded(true)
            options.win.webContents.send('widget:morph', state)
          }
        },
      },
      {
        label: '查看完整数据 (Web)',
        click: () => options.onOpenWeb(),
      },
      {
        label: '测试速度光效',
        submenu: [
          {
            label: '平滑变速演示 (0 → 760 → 0 tok/s)',
            click: () => {
              if (options.win.isDestroyed()) return
              if (!options.win.isVisible()) options.win.show()
              options.win.webContents.send('widget:demoSpeed', { mode: 'ramp' })
            },
          },
          {
            label: '低速绕圈流光 (90 tok/s · 12秒)',
            click: () => {
              if (options.win.isDestroyed()) return
              if (!options.win.isVisible()) options.win.show()
              options.win.webContents.send('widget:demoSpeed', { mode: 'constant', tps: 90, durationMs: 12_000 })
            },
          },
          {
            label: '高速多轨流光 (340 tok/s · 12秒)',
            click: () => {
              if (options.win.isDestroyed()) return
              if (!options.win.isVisible()) options.win.show()
              options.win.webContents.send('widget:demoSpeed', { mode: 'constant', tps: 340, durationMs: 12_000 })
            },
          },
          {
            label: '超频裂纹闪电 (680 tok/s · 12秒)',
            click: () => {
              if (options.win.isDestroyed()) return
              if (!options.win.isVisible()) options.win.show()
              options.win.webContents.send('widget:demoSpeed', { mode: 'constant', tps: 680, durationMs: 12_000 })
            },
          },
          { type: 'separator' },
          {
            label: '恢复真实实时速度',
            click: () => {
              if (options.win.isDestroyed()) return
              options.win.webContents.send('widget:demoSpeed', { mode: 'stop' })
            },
          },
        ],
      },
      ...(options.onRefreshPricing ? [{
        label: refreshingPricing ? '正在更新模型价格…' : '在线更新模型价格',
        enabled: !refreshingPricing,
        click: () => {
          if (refreshingPricing || !options.onRefreshPricing) return
          refreshingPricing = true
          rebuildMenu()
          void Promise.resolve(options.onRefreshPricing()).finally(() => {
            refreshingPricing = false
            rebuildMenu()
          })
        },
      }] : []),
      { type: 'separator' },
      {
        label: '始终置顶',
        type: 'checkbox',
        checked: !options.win.isDestroyed() && options.win.isAlwaysOnTop(),
        click: item => {
          if (options.win.isDestroyed()) return
          try {
            if (item.checked) {
              options.win.setAlwaysOnTop(true, 'screen-saver')
            } else {
              options.win.setAlwaysOnTop(false)
            }
          } catch { /* ignore */ }
          rebuildMenu()
        },
      },
      {
        label: '开机自启动',
        type: 'checkbox',
        checked: getWidgetAutoLaunch(),
        click: item => {
          setWidgetAutoLaunch(item.checked)
          rebuildMenu()
        },
      },
      { type: 'separator' },
      {
        label: '退出',
        click: () => options.onQuit(),
      },
    ])
    tray.setContextMenu(menu)
  }

  tray.on('click', () => {
    if (options.win.isDestroyed()) return
    if (!options.win.isVisible()) options.win.show()
    const state = options.controller.setExpanded(true)
    options.win.webContents.send('widget:morph', state)
  })
  tray.on('right-click', () => {
    rebuildMenu()
    tray.popUpContextMenu()
  })

  rebuildMenu()
  return tray
}

export function isWidgetMode(
  argv: readonly string[] = process.argv,
  env: NodeJS.ProcessEnv = process.env,
): boolean {
  if (argv.includes('--desktop') || env.CODEBURN_DESKTOP === '1') return false
  return argv.includes('--widget') || env.CODEBURN_WIDGET === '1' || app.isPackaged
}

export function snapBoundsToWorkAreaEdge(
  bounds: { x: number; y: number; width: number; height: number },
  workArea: { x: number; y: number; width: number; height: number },
  threshold: number = EDGE_SNAP_THRESHOLD,
  margin: number = EDGE_SNAP_MARGIN,
): { x: number; y: number; width: number; height: number } {
  const minX = workArea.x + margin
  const maxX = workArea.x + workArea.width - bounds.width - margin
  const minY = workArea.y + margin
  const maxY = workArea.y + workArea.height - bounds.height - margin

  let x = bounds.x
  let y = bounds.y

  if (x - workArea.x <= threshold) {
    x = minX
  } else if (workArea.x + workArea.width - (x + bounds.width) <= threshold) {
    x = maxX
  } else {
    x = Math.max(minX, Math.min(x, maxX))
  }

  if (y - workArea.y <= threshold) {
    y = minY
  } else if (workArea.y + workArea.height - (y + bounds.height) <= threshold) {
    y = maxY
  } else {
    y = Math.max(minY, Math.min(y, maxY))
  }

  return { x: Math.round(x), y: Math.round(y), width: bounds.width, height: bounds.height }
}

export function computeExpandedBounds(
  collapsed: { x: number; y: number; width: number; height: number },
  workArea: { x: number; y: number; width: number; height: number },
): { x: number; y: number; width: number; height: number } {
  const { width, height } = EXPANDED_SIZE
  const maxX = workArea.x + workArea.width - width
  const maxY = workArea.y + workArea.height - height

  let x = collapsed.x
  if (x + width > workArea.x + workArea.width) {
    x = collapsed.x + collapsed.width - width
  }
  x = Math.max(workArea.x, Math.min(x, maxX))

  let y = collapsed.y
  if (y + height > workArea.y + workArea.height) {
    y = collapsed.y + collapsed.height - height
  }
  y = Math.max(workArea.y, Math.min(y, maxY))

  return { x: Math.round(x), y: Math.round(y), width, height }
}

export class WidgetWindowController {
  private expanded = false
  private expanding = false
  private collapsing = false
  private dragging = false
  private screenLocked = false
  private programmaticMove = false
  private anchorLeft: number
  private anchorTop: number
  private pollTimer: ReturnType<typeof setInterval> | null = null
  private expandEndTimer: ReturnType<typeof setTimeout> | null = null
  private collapseEndTimer: ReturnType<typeof setTimeout> | null = null
  private recoveryTimer: ReturnType<typeof setTimeout> | null = null
  private enterTicks = 0
  private leaveTicks = 0
  private holdOpen = false
  private cleanupListeners: Array<() => void> = []

  constructor(
    private readonly win: BrowserWindow,
    initialAnchor: { anchorLeft: number; anchorTop: number } = { anchorLeft: 0, anchorTop: 0 },
  ) {
    this.anchorLeft = initialAnchor.anchorLeft
    this.anchorTop = initialAnchor.anchorTop
  }

  isExpanded(): boolean {
    return this.expanded
  }

  getState(): WidgetExpandState {
    return {
      expanded: this.expanded,
      anchorLeft: this.anchorLeft,
      anchorTop: this.anchorTop,
    }
  }

  setHoldOpen(hold: boolean): void {
    this.holdOpen = hold
    if (hold) this.leaveTicks = 0
  }

  startHoverTracking(): void {
    if (this.pollTimer !== null) return
    this.pollTimer = setInterval(() => this.tickHover(), 40)

    const onWillMove = () => this.onUserMoveStart()
    const onMove = () => this.onUserMoving()
    const onMoved = () => this.onUserMoveEnd()
    const onBlur = () => {
      // If a drag gesture was interrupted by Win+L / Alt+Tab without firing `moved`,
      // clear the stuck drag state when focus leaves the window.
      if (this.dragging) this.recoverFromSystemEvent(false)
    }
    const onLockOrSuspend = () => this.onSystemLock()
    const onUnlockOrResume = () => this.onSystemUnlock()
    const onDisplayChanged = () => this.recoverFromSystemEvent(true)

    this.win.on('will-move', onWillMove)
    this.win.on('move', onMove)
    this.win.on('moved', onMoved)
    this.win.on('blur', onBlur)
    this.cleanupListeners.push(() => {
      if (!this.win.isDestroyed()) {
        this.win.removeListener?.('will-move', onWillMove)
        this.win.removeListener?.('move', onMove)
        this.win.removeListener?.('moved', onMoved)
        this.win.removeListener?.('blur', onBlur)
      }
    })

    if (typeof powerMonitor?.on === 'function') {
      powerMonitor.on('lock-screen', onLockOrSuspend)
      powerMonitor.on('suspend', onLockOrSuspend)
      powerMonitor.on('unlock-screen', onUnlockOrResume)
      powerMonitor.on('resume', onUnlockOrResume)
      this.cleanupListeners.push(() => {
        powerMonitor.removeListener?.('lock-screen', onLockOrSuspend)
        powerMonitor.removeListener?.('suspend', onLockOrSuspend)
        powerMonitor.removeListener?.('unlock-screen', onUnlockOrResume)
        powerMonitor.removeListener?.('resume', onUnlockOrResume)
      })
    }

    if (typeof screen?.on === 'function') {
      screen.on('display-metrics-changed', onDisplayChanged)
      screen.on('display-added', onDisplayChanged)
      screen.on('display-removed', onDisplayChanged)
      this.cleanupListeners.push(() => {
        screen.removeListener?.('display-metrics-changed', onDisplayChanged)
        screen.removeListener?.('display-added', onDisplayChanged)
        screen.removeListener?.('display-removed', onDisplayChanged)
      })
    }

    this.win.once('closed', () => this.stopHoverTracking())
  }

  stopHoverTracking(): void {
    if (this.pollTimer !== null) {
      clearInterval(this.pollTimer)
      this.pollTimer = null
    }
    if (this.expandEndTimer !== null) {
      clearTimeout(this.expandEndTimer)
      this.expandEndTimer = null
    }
    if (this.collapseEndTimer !== null) {
      clearTimeout(this.collapseEndTimer)
      this.collapseEndTimer = null
    }
    if (this.recoveryTimer !== null) {
      clearTimeout(this.recoveryTimer)
      this.recoveryTimer = null
    }
    for (const cleanup of this.cleanupListeners.splice(0)) {
      try { cleanup() } catch { /* ignore */ }
    }
  }

  private clearMorphTimers(): void {
    if (this.expandEndTimer !== null) {
      clearTimeout(this.expandEndTimer)
      this.expandEndTimer = null
    }
    if (this.collapseEndTimer !== null) {
      clearTimeout(this.collapseEndTimer)
      this.collapseEndTimer = null
    }
  }

  private onSystemLock(): void {
    this.screenLocked = true
    this.clearMorphTimers()
    if (this.recoveryTimer !== null) {
      clearTimeout(this.recoveryTimer)
      this.recoveryTimer = null
    }
    this.dragging = false
    this.expanding = false
    this.collapsing = false
    this.holdOpen = false
    this.enterTicks = 0
    this.leaveTicks = 0
  }

  private onSystemUnlock(): void {
    this.screenLocked = false
    this.recoverFromSystemEvent(true)
    // Windows DWM & display monitors often finish settling 200-500ms after unlock-screen.
    if (this.recoveryTimer !== null) clearTimeout(this.recoveryTimer)
    this.recoveryTimer = setTimeout(() => {
      this.recoveryTimer = null
      if (!this.screenLocked) this.recoverFromSystemEvent(true)
    }, 500)
  }

  /// Reset any transient drag/morph state stuck across lock-screen, sleep, or
  /// display-metrics changes, re-snap bounds to the active work area, and
  /// re-assert mouse-passthrough + screen-saver topmost flags with Windows DWM.
  recoverFromSystemEvent(reclampBounds = true): void {
    if (this.win.isDestroyed()) return
    this.screenLocked = false
    this.clearMorphTimers()
    this.dragging = false
    this.expanding = false
    this.collapsing = false
    this.holdOpen = false
    this.enterTicks = 0
    this.leaveTicks = 0

    if (reclampBounds) {
      try {
        const current = this.win.getBounds()
        const workArea = screen.getDisplayMatching(current).workArea
        const rawPill = {
          x: current.x + this.anchorLeft,
          y: current.y + this.anchorTop,
          width: COLLAPSED_SIZE.width,
          height: COLLAPSED_SIZE.height,
        }
        const snappedPill = snapBoundsToWorkAreaEdge(rawPill, workArea)
        const nextExpanded = computeExpandedBounds(snappedPill, workArea)
        this.anchorLeft = Math.max(0, Math.min(snappedPill.x - nextExpanded.x, EXPANDED_SIZE.width - COLLAPSED_SIZE.width))
        this.anchorTop = Math.max(0, Math.min(snappedPill.y - nextExpanded.y, EXPANDED_SIZE.height - COLLAPSED_SIZE.height))

        if (
          nextExpanded.x !== current.x ||
          nextExpanded.y !== current.y ||
          nextExpanded.width !== current.width ||
          nextExpanded.height !== current.height
        ) {
          this.programmaticMove = true
          try {
            this.win.setBounds(nextExpanded)
          } finally {
            this.programmaticMove = false
          }
        }
      } catch { /* ignore transient display query errors */ }
    }

    this.expanded = false
    try {
      if (!this.win.isVisible()) {
        if (typeof this.win.showInactive === 'function') this.win.showInactive()
        else this.win.show()
      }
    } catch { /* ignore */ }
    try {
      // Toggle passthrough off then on to force Windows DWM to re-sync WS_EX_TRANSPARENT
      // after a Winlogon desktop switch.
      this.win.setIgnoreMouseEvents(false)
      this.win.setIgnoreMouseEvents(true, { forward: true })
    } catch { /* ignore */ }
    try {
      if (this.win.isAlwaysOnTop?.()) {
        this.win.setAlwaysOnTop?.(true, 'screen-saver')
      }
    } catch { /* ignore */ }
    this.emitMorph(this.getState())
  }

  private onUserMoveStart(): void {
    if (this.programmaticMove || this.screenLocked || this.win.isDestroyed()) return
    this.enterTicks = 0
    this.leaveTicks = 0
    if (!this.dragging) {
      this.dragging = true
      if (this.expanded || this.expanding) {
        this.expanding = false
        if (this.expandEndTimer !== null) {
          clearTimeout(this.expandEndTimer)
          this.expandEndTimer = null
        }
        try {
          const pt = screen.getCursorScreenPoint()
          const b = this.win.getBounds()
          const localX = pt.x - b.x
          const localY = pt.y - b.y
          this.anchorLeft = Math.round(
            Math.max(0, Math.min(localX - COLLAPSED_SIZE.width / 2, EXPANDED_SIZE.width - COLLAPSED_SIZE.width)),
          )
          this.anchorTop = Math.round(
            Math.max(0, Math.min(localY - 22, EXPANDED_SIZE.height - COLLAPSED_SIZE.height)),
          )
        } catch { /* keep previous anchor */ }
        this.collapsing = true
        this.expanded = false
        this.emitMorph({
          expanded: false,
          anchorLeft: this.anchorLeft,
          anchorTop: this.anchorTop,
        })
      }
    }
  }

  private onUserMoving(): void {
    // Only `will-move` (WM_ENTERSIZEMOVE) starts a user drag gesture.
    // OS-originated `move` events (e.g. Win+L lock screen, monitor hotplug, DWM layout shifts)
    // never fire `moved` (WM_EXITSIZEMOVE), so setting `this.dragging = true` here would
    // permanently deadlock hover-expand and dragging until app restart.
    if (this.programmaticMove || this.win.isDestroyed()) return
  }

  private onUserMoveEnd(): void {
    if (this.programmaticMove || this.win.isDestroyed()) return
    this.dragging = false
    this.collapsing = false
    this.expanding = false

    const current = this.win.getBounds()
    const workArea = screen.getDisplayMatching(current).workArea
    const rawPill = {
      x: current.x + this.anchorLeft,
      y: current.y + this.anchorTop,
      width: COLLAPSED_SIZE.width,
      height: COLLAPSED_SIZE.height,
    }
    const snappedPill = snapBoundsToWorkAreaEdge(rawPill, workArea)
    const nextExpanded = computeExpandedBounds(snappedPill, workArea)
    this.anchorLeft = Math.max(0, Math.min(snappedPill.x - nextExpanded.x, EXPANDED_SIZE.width - COLLAPSED_SIZE.width))
    this.anchorTop = Math.max(0, Math.min(snappedPill.y - nextExpanded.y, EXPANDED_SIZE.height - COLLAPSED_SIZE.height))

    if (nextExpanded.x !== current.x || nextExpanded.y !== current.y) {
      this.programmaticMove = true
      try {
        this.win.setBounds(nextExpanded)
      } finally {
        this.programmaticMove = false
      }
    }

    this.expanded = false
    this.win.setIgnoreMouseEvents(true, { forward: true })
    this.emitMorph(this.getState())
  }

  private emitMorph(state: WidgetExpandState): void {
    if (!this.win.isDestroyed()) {
      this.win.webContents.send('widget:morph', state)
    }
  }

  private tickHover(): void {
    if (this.screenLocked || this.win.isDestroyed() || !this.win.isVisible()) return
    // Never interrupt an in-flight morph animation or drag gesture.
    if (this.expanding || this.collapsing || this.dragging) return

    let pt: { x: number; y: number }
    let b: { x: number; y: number; width: number; height: number }
    try {
      pt = screen.getCursorScreenPoint()
      b = this.win.getBounds()
    } catch {
      return
    }

    if (!this.expanded) {
      this.leaveTicks = 0
      const pillX = b.x + this.anchorLeft
      const pillY = b.y + this.anchorTop
      const insidePill =
        pt.x >= pillX &&
        pt.x <= pillX + COLLAPSED_SIZE.width &&
        pt.y >= pillY &&
        pt.y <= pillY + COLLAPSED_SIZE.height

      if (insidePill) {
        this.enterTicks += 1
        if (this.enterTicks >= 2) {
          this.enterTicks = 0
          this.expanding = true
          const state = this.setExpanded(true)
          this.emitMorph(state)
          if (this.expandEndTimer !== null) clearTimeout(this.expandEndTimer)
          this.expandEndTimer = setTimeout(() => {
            this.expandEndTimer = null
            this.expanding = false
          }, 340)
        }
      } else {
        this.enterTicks = 0
      }
      return
    }

    this.enterTicks = 0
    const insidePanel =
      pt.x >= b.x &&
      pt.x <= b.x + EXPANDED_SIZE.width &&
      pt.y >= b.y &&
      pt.y <= b.y + EXPANDED_SIZE.height

    if (insidePanel || this.holdOpen) {
      this.leaveTicks = 0
      return
    }

    this.leaveTicks += 1
    if (this.leaveTicks >= 2) {
      this.leaveTicks = 0
      this.requestCollapse()
    }
  }

  requestCollapse(): void {
    if (this.win.isDestroyed() || !this.expanded || this.expanding || this.collapsing || this.dragging) return
    this.collapsing = true
    this.emitMorph({
      expanded: false,
      anchorLeft: this.anchorLeft,
      anchorTop: this.anchorTop,
    })
    if (this.collapseEndTimer !== null) clearTimeout(this.collapseEndTimer)
    this.collapseEndTimer = setTimeout(() => {
      this.collapseEndTimer = null
      if (!this.collapsing) return
      this.collapsing = false
      this.setExpanded(false)
    }, 300)
  }

  setExpanded(nextExpanded: boolean): WidgetExpandState {
    if (this.win.isDestroyed()) return this.getState()
    this.screenLocked = false
    this.dragging = false
    if (nextExpanded === this.expanded) return this.getState()

    if (nextExpanded) {
      this.collapsing = false
      this.expanded = true
      this.win.setIgnoreMouseEvents(false)
    } else {
      this.collapsing = false
      this.expanded = false
      this.win.setIgnoreMouseEvents(true, { forward: true })
    }
    return this.getState()
  }
}

export function createWidgetWindow(options: {
  preloadPath: string
  devServerUrl?: string
  rendererHtmlPath: string
  onOpenFullError?: (err: unknown) => void
}): { win: BrowserWindow; controller: WidgetWindowController } {
  const workArea = screen.getPrimaryDisplay().workArea
  const initialPill = {
    x: workArea.x + workArea.width - COLLAPSED_SIZE.width - EDGE_SNAP_MARGIN,
    y: Math.round(workArea.y + Math.max(EDGE_SNAP_MARGIN, (workArea.height - COLLAPSED_SIZE.height) / 2)),
    width: COLLAPSED_SIZE.width,
    height: COLLAPSED_SIZE.height,
  }
  const initialBounds = computeExpandedBounds(initialPill, workArea)
  const anchorLeft = Math.max(0, Math.min(initialPill.x - initialBounds.x, EXPANDED_SIZE.width - COLLAPSED_SIZE.width))
  const anchorTop = Math.max(0, Math.min(initialPill.y - initialBounds.y, EXPANDED_SIZE.height - COLLAPSED_SIZE.height))

  const win = new BrowserWindow({
    x: initialBounds.x,
    y: initialBounds.y,
    width: EXPANDED_SIZE.width,
    height: EXPANDED_SIZE.height,
    minWidth: EXPANDED_SIZE.width,
    minHeight: EXPANDED_SIZE.height,
    frame: false,
    transparent: true,
    backgroundColor: '#00000000',
    hasShadow: false,
    roundedCorners: false,
    resizable: false,
    skipTaskbar: true,
    alwaysOnTop: true,
    show: false,
    ...(process.platform === 'darwin' ? { vibrancy: 'under-window' as const } : {}),
    webPreferences: {
      preload: options.preloadPath,
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      backgroundThrottling: true,
    },
  })

  win.setIgnoreMouseEvents(true, { forward: true })
  const applyTopMost = () => {
    if (win.isDestroyed() || !win.isAlwaysOnTop()) return
    try {
      win.setAlwaysOnTop(true, 'screen-saver')
    } catch { /* ignore */ }
  }
  const controller = new WidgetWindowController(win, { anchorLeft, anchorTop })
  win.once('ready-to-show', () => {
    win.show()
    try {
      win.setVisibleOnAllWorkspaces?.(true, { visibleOnFullScreen: true })
    } catch { /* ignore */ }
    applyTopMost()
    controller.startHoverTracking()
  })
  win.on('blur', applyTopMost)
  win.webContents.on('will-navigate', event => event.preventDefault())
  win.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  win.webContents.on('did-fail-load', (_event, errorCode, errorDescription) => {
    console.error(`Widget renderer failed to load (${errorCode}): ${errorDescription}`)
  })

  if (options.devServerUrl) {
    const base = options.devServerUrl.replace(/\/+$/, '')
    win.loadURL(`${base}/widget.html`).catch(err => console.error('Failed to load widget dev URL:', err))
  } else {
    win.loadFile(options.rendererHtmlPath).catch(err => console.error('Failed to load widget renderer:', err))
  }

  return { win, controller }
}

function buildCliSpawnSpec(args: string[]): {
  command: string
  argv: string[]
  env: NodeJS.ProcessEnv
  shell?: boolean
} | null {
  const repoCli = path.join(__dirname, '..', '..', '..', 'dist', 'cli.js')
  if (existsSync(repoCli)) {
    return {
      command: 'node',
      argv: [repoCli, ...args],
      env: process.env,
    }
  }

  const target = resolveTarget()
  if (!target) return null

  if (target.kind === 'bundled') {
    return {
      command: process.execPath,
      argv: [target.entry, ...args],
      env: { ...process.env, ELECTRON_RUN_AS_NODE: '1' },
    }
  }
  if (target.bin.endsWith('.js') || target.bin.endsWith('.mjs')) {
    return {
      command: 'node',
      argv: [target.bin, ...args],
      env: process.env,
    }
  }
  return {
    command: target.bin,
    argv: args,
    env: process.env,
    shell: process.platform === 'win32' && /\.(cmd|bat)$/i.test(target.bin),
  }
}

export class WebDashboardLauncher {
  private child: ChildProcess | null = null
  private url: string | null = null
  private pending: Promise<string> | null = null

  async open(): Promise<{ url: string }> {
    const url = await this.ensureRunning()
    await shell.openExternal(url)
    return { url }
  }

  private async ensureRunning(): Promise<string> {
    if (this.url && this.child && this.child.exitCode === null && !this.child.killed) {
      return this.url
    }
    if (this.pending) return this.pending

    this.pending = this.startServer().finally(() => {
      this.pending = null
    })
    return this.pending
  }

  private startServer(): Promise<string> {
    const spec = buildCliSpawnSpec(['web', '--no-open', '--port', '3847'])
    if (!spec) {
      return Promise.reject(new Error('CodeBurn CLI binary not found'))
    }

    return new Promise<string>((resolve, reject) => {
      const child = spawn(spec.command, spec.argv, {
        env: spec.env,
        shell: spec.shell ?? false,
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
      })
      this.child = child
      this.url = null

      let settled = false
      let stdoutBuf = ''
      let stderrBuf = ''

      const timer = setTimeout(() => {
        if (settled) return
        settled = true
        this.stop()
        reject(new Error('Timed out waiting for CodeBurn Web Dashboard to start'))
      }, WEB_START_TIMEOUT_MS)

      const finishResolve = (foundUrl: string) => {
        if (settled) return
        settled = true
        clearTimeout(timer)
        this.url = foundUrl
        resolve(foundUrl)
      }

      const finishReject = (err: Error) => {
        if (settled) return
        settled = true
        clearTimeout(timer)
        this.url = null
        this.child = null
        reject(err)
      }

      child.stdout?.on('data', chunk => {
        stdoutBuf += String(chunk)
        const match = stdoutBuf.match(WEB_URL_RE)
        if (match) finishResolve(match[0])
      })

      child.stderr?.on('data', chunk => {
        stderrBuf += String(chunk)
        const match = stderrBuf.match(WEB_URL_RE)
        if (match) finishResolve(match[0])
      })

      child.once('error', err => finishReject(err))
      child.once('exit', code => {
        if (this.child === child) {
          this.child = null
          this.url = null
        }
        if (!settled) {
          const detail = stderrBuf.trim() || `exit code ${code ?? 'unknown'}`
          finishReject(new Error(`CodeBurn Web Dashboard exited early: ${detail}`))
        }
      })
    })
  }

  stop(): void {
    const child = this.child
    this.child = null
    this.url = null
    if (child && child.exitCode === null && !child.killed) {
      try { child.kill() } catch { /* ignore */ }
    }
  }
}
