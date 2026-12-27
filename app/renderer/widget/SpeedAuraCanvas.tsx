import { useEffect, useRef } from 'react'

/// 最高层级裂纹闪电触发阈值（tok/s）：全 Agent 实时生成总速度达到并超过该值时，在胶囊与实时面板表面裂开覆盖式细裂纹闪电
export const LIGHTNING_THRESHOLD_TPS = 500

export type SpeedAuraProfile = {
  /// 0..1 连续归一化能量强度（无级平滑，无阶跃硬切）
  intensity: number
  /// 绕轮廓转速（圈 / 秒），随速度连续平滑爬升
  lapsPerSec: number
  /// 3 条流光轨道各自的连续透明度 [0..1]（渐入渐出，绝不硬切闪现）
  trackAlphas: [number, number, number]
  /// 轮廓流光拖尾占周长比例（连续变化）
  trailFraction: number
  /// 光条线宽倍率（恒定为 1.0，不以光条粗细区分速度，避免全速过粗过曝遮挡信息）
  widthScale: number
  /// 底座轮廓微光透明度（克制柔和）
  rimAlpha: number
  /// 每秒抛射的边缘微电火花数（连续变化）
  sparkRatePerSec: number
  /// >= 500 tok/s 时的覆盖式裂纹闪电强度（0 = 无裂纹闪电，0..1 连续增强）
  lightningPower: number
  /// 每秒裂纹电流涌动与再击穿频率（tps < 500 时严格为 0）
  lightningRatePerSec: number
  /// 同屏目标裂纹闪电网络数（tps < 500 时严格为 0）
  lightningMaxBolts: number
  /// 连续 RGB 插值得到的主题色与辅助色（无分档跳色）
  primaryColor: string
  secondaryColor: string
  coreColor: string
  primaryRgb: [number, number, number]
  secondaryRgb: [number, number, number]
  /// 仅用于提示语的友好阶段名
  stageLabel: string
}

type Rgb = [number, number, number]

function clamp01(v: number): number {
  return Math.max(0, Math.min(1, v))
}

function lerp(a: number, b: number, t: number): number {
  return a + (b - a) * t
}

function smoothstep(edge0: number, edge1: number, x: number): number {
  if (edge1 <= edge0) return x >= edge1 ? 1 : 0
  const t = clamp01((x - edge0) / (edge1 - edge0))
  return t * t * (3 - 2 * t)
}

function lerpRgb(a: Rgb, b: Rgb, t: number): Rgb {
  return [
    Math.round(lerp(a[0], b[0], t)),
    Math.round(lerp(a[1], b[1], t)),
    Math.round(lerp(a[2], b[2], t)),
  ]
}

function rgbCss(c: Rgb, alpha = 1): string {
  return alpha >= 1 ? `rgb(${c[0]}, ${c[1]}, ${c[2]})` : `rgba(${c[0]}, ${c[1]}, ${c[2]}, ${alpha.toFixed(3)})`
}

const PRIMARY_STOPS: ReadonlyArray<{ tps: number; rgb: Rgb }> = [
  { tps: 0, rgb: [56, 189, 248] },    // 电光天蓝 #38bdf8
  { tps: 90, rgb: [34, 211, 238] },   // 极光青 #22d3ee
  { tps: 220, rgb: [99, 102, 241] },  // 电感靛 #6366f1
  { tps: 370, rgb: [192, 132, 252] }, // 高能紫 #c084fc
  { tps: 500, rgb: [103, 232, 249] }, // 雷霆极青 #67e8f9
  { tps: 800, rgb: [186, 230, 253] }, // 冰白电青 #bae6fd（克制高光，避免过曝发白）
]

const SECONDARY_STOPS: ReadonlyArray<{ tps: number; rgb: Rgb }> = [
  { tps: 0, rgb: [14, 165, 233] },    // 深天蓝 #0ea5e9
  { tps: 110, rgb: [129, 140, 248] }, // 紫靛 #818cf8
  { tps: 260, rgb: [168, 85, 247] },  // 霓虹紫 #a855f7
  { tps: 430, rgb: [244, 114, 182] }, // 炽粉紫 #f472b6
  { tps: 520, rgb: [250, 204, 21] },  // 雷霆金 #facc15
  { tps: 850, rgb: [254, 240, 138] }, // 浅雷金 #fef08a
]

function sampleColorRamp(stops: ReadonlyArray<{ tps: number; rgb: Rgb }>, tps: number): Rgb {
  if (tps <= stops[0]!.tps) return stops[0]!.rgb
  for (let i = 1; i < stops.length; i++) {
    const prev = stops[i - 1]!
    const next = stops[i]!
    if (tps <= next.tps) {
      const t = (tps - prev.tps) / Math.max(1e-6, next.tps - prev.tps)
      return lerpRgb(prev.rgb, next.rgb, t)
    }
  }
  return stops[stops.length - 1]!.rgb
}

/**
 * 全连续无级变速能量配置：
 * - 绕轮廓转速、色温、多轨淡入淡出、拖尾长度、微火花均随实时总 tok/s 平滑连续变化；
 * - widthScale 恒定为 1.0（不以光条粗细区分速度，全速也保持精致纤细不过曝）；
 * - 超过 500 tok/s 后激活覆盖在胶囊/实时面板最高层级的纤细树状裂纹闪电。
 */
export function computeAuraProfile(rawTps: number): SpeedAuraProfile {
  const tps = Number.isFinite(rawTps) && rawTps > 0 ? rawTps : 0
  const primaryRgb = sampleColorRamp(PRIMARY_STOPS, tps)
  const secondaryRgb = sampleColorRamp(SECONDARY_STOPS, tps)

  if (tps <= 0.4) {
    return {
      intensity: 0,
      lapsPerSec: 0,
      trackAlphas: [0, 0, 0],
      trailFraction: 0,
      widthScale: 1,
      rimAlpha: 0,
      sparkRatePerSec: 0,
      lightningPower: 0,
      lightningRatePerSec: 0,
      lightningMaxBolts: 0,
      primaryColor: rgbCss(primaryRgb),
      secondaryColor: rgbCss(secondaryRgb),
      coreColor: '#ffffff',
      primaryRgb,
      secondaryRgb,
      stageLabel: '待机',
    }
  }

  // 对数 + 线性混合能量曲线：低速灵敏可读，高速持续平滑攀升
  const logNorm = clamp01(Math.log1p(tps / 26) / Math.log1p(720 / 26))
  const linNorm = clamp01(tps / 680)
  const intensity = clamp01(logNorm * 0.56 + linNorm * 0.44)

  // 绕轮廓旋转速度（圈/秒）：从 0.38 圈/秒 无级平滑加速到 3.15 圈/秒
  const lapsPerSec = 0.38 + 2.77 * Math.pow(intensity, 1.28)

  // 三条纤细流光轨道按 smoothstep 透明度平滑淡入淡出，彻底消除硬切
  const trackAlphas: [number, number, number] = [
    smoothstep(0.4, 10, tps),
    smoothstep(65, 195, tps),
    smoothstep(260, 455, tps),
  ]

  const trailFraction = lerp(0.22, 0.42, intensity)
  // 恒定光条粗细：速度仅通过转速、色相、轨道数与 500+ 裂纹闪电表达，不增粗光带
  const widthScale = 1.0
  // 清晰柔和的底座轮廓光环，提亮但不泛白遮字
  const rimAlpha = lerp(0.18, 0.44, intensity)
  const sparkRatePerSec = smoothstep(35, 560, tps) * 52

  // 严格在 >= 500 tok/s 时激活最高层级瞬态裂纹闪电（快速劈开、快速消散），随 500 -> 860+ tok/s 连续加密增强
  let lightningPower = 0
  let lightningRatePerSec = 0
  let lightningMaxBolts = 0
  if (tps >= LIGHTNING_THRESHOLD_TPS) {
    const over = clamp01((tps - LIGHTNING_THRESHOLD_TPS) / 360)
    lightningPower = 0.36 + 0.64 * Math.pow(over, 0.78)
    lightningRatePerSec = lerp(3.2, 7.8, over)
    lightningMaxBolts = Math.min(4, Math.max(2, Math.round(lerp(2, 4, over))))
  }

  const stageLabel = tps >= LIGHTNING_THRESHOLD_TPS
    ? '裂纹闪电'
    : tps >= 300
      ? '超频流光'
      : tps >= 120
        ? '高速流光'
        : '流光运行'

  return {
    intensity,
    lapsPerSec,
    trackAlphas,
    trailFraction,
    widthScale,
    rimAlpha,
    sparkRatePerSec,
    lightningPower,
    lightningRatePerSec,
    lightningMaxBolts,
    primaryColor: rgbCss(primaryRgb),
    secondaryColor: rgbCss(secondaryRgb),
    coreColor: '#ffffff',
    primaryRgb,
    secondaryRgb,
    stageLabel,
  }
}

export type PerimeterSample = {
  x: number
  y: number
  /// 指向卡片内部的单位法向量
  nx: number
  ny: number
  /// 顺时针单位切向量
  tx: number
  ty: number
}

/**
 * 精确等弧长采样圆角矩形外轮廓（顺时针从顶边左切点开始）。
 * 无论 48×176 细长胶囊还是 400×600 实时小窗，物理线速度绝对均匀贴合轮廓。
 */
export function sampleRoundedRectPerimeter(
  width: number,
  height: number,
  radius: number,
  inset: number,
  uRaw: number,
): PerimeterSample {
  const w = Math.max(4, width - inset * 2)
  const h = Math.max(4, height - inset * 2)
  const r = Math.max(0, Math.min(radius - inset, w / 2, h / 2))
  const left = inset
  const top = inset
  const right = left + w
  const bottom = top + h

  const topLen = Math.max(0, w - 2 * r)
  const rightLen = Math.max(0, h - 2 * r)
  const arcLen = (Math.PI / 2) * r
  const perimeter = 2 * (topLen + rightLen) + 4 * arcLen
  if (perimeter <= 0) {
    return { x: left, y: top, nx: 0, ny: 1, tx: 1, ty: 0 }
  }

  let u = uRaw % 1
  if (u < 0) u += 1
  let d = u * perimeter

  if (d <= topLen) {
    return { x: left + r + d, y: top, nx: 0, ny: 1, tx: 1, ty: 0 }
  }
  d -= topLen

  if (d <= arcLen && r > 0) {
    const a = -Math.PI / 2 + d / r
    const cos = Math.cos(a)
    const sin = Math.sin(a)
    return { x: right - r + cos * r, y: top + r + sin * r, nx: -cos, ny: -sin, tx: -sin, ty: cos }
  }
  d -= arcLen

  if (d <= rightLen) {
    return { x: right, y: top + r + d, nx: -1, ny: 0, tx: 0, ty: 1 }
  }
  d -= rightLen

  if (d <= arcLen && r > 0) {
    const a = d / r
    const cos = Math.cos(a)
    const sin = Math.sin(a)
    return { x: right - r + cos * r, y: bottom - r + sin * r, nx: -cos, ny: -sin, tx: -sin, ty: cos }
  }
  d -= arcLen

  if (d <= topLen) {
    return { x: right - r - d, y: bottom, nx: 0, ny: -1, tx: -1, ty: 0 }
  }
  d -= topLen

  if (d <= arcLen && r > 0) {
    const a = Math.PI / 2 + d / r
    const cos = Math.cos(a)
    const sin = Math.sin(a)
    return { x: left + r + cos * r, y: bottom - r + sin * r, nx: -cos, ny: -sin, tx: -sin, ty: cos }
  }
  d -= arcLen

  if (d <= rightLen) {
    return { x: left, y: bottom - r - d, nx: 1, ny: 0, tx: 0, ty: -1 }
  }
  d -= rightLen

  const a = r > 0 ? Math.PI + Math.min(d, arcLen) / r : Math.PI
  const cos = Math.cos(a)
  const sin = Math.sin(a)
  return { x: left + r + cos * r, y: top + r + sin * r, nx: -cos, ny: -sin, tx: -sin, ty: cos }
}

type Pt = { x: number; y: number }

type Spark = {
  x: number
  y: number
  vx: number
  vy: number
  life: number
  maxLife: number
  size: number
  color: string
}

export type CrackSegment = {
  x0: number
  y0: number
  x1: number
  y1: number
  /// 距边缘击穿源头的归一化深度 [0..1]，用于平滑裂开蔓延与愈合收束
  d0: number
  d1: number
  /// 分支层级：0=主裂纹，1=一级主分叉，2=二级毛细龟裂纹
  order: 0 | 1 | 2
  width: number
}

export type LightningCrackTree = {
  breach: Pt
  breachU: number
  segments: CrackSegment[]
  hueColor: string
  accentColor: string
  age: number
  maxAge: number
  flickerSeed: number
}

function clampCoord(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v))
}

function randRange(min: number, max: number, rng: () => number): number {
  return min + (max - min) * rng()
}

/**
 * 程序化生成“玻璃高压雷击纤细裂纹闪电”树状网络（>= 500 tok/s 覆盖在最高层级）：
 * 整体线条纤细锐利，在胶囊（48×176）上进一步微细化，清晰呈现裂纹闪电质感同时绝不遮挡文字。
 */
export function createLightningCrackTree(
  w: number,
  h: number,
  r: number,
  breachU: number,
  power: number,
  rng: () => number = Math.random,
): LightningCrackTree {
  const isCompact = w <= 96
  const inset = isCompact ? 1.1 : 1.4
  const breachSample = sampleRoundedRectPerimeter(w, h, r, inset, breachU)
  const breach: Pt = { x: breachSample.x, y: breachSample.y }
  const segments: CrackSegment[] = []

  // 主裂纹方向：结合内法线与指向面板中心的向量，使裂纹自然向玻璃表面内部蔓延
  const cx = w * 0.5 + (rng() - 0.5) * w * 0.32
  const cy = h * 0.5 + (rng() - 0.5) * h * 0.32
  const toCenterAngle = Math.atan2(cy - breach.y, cx - breach.x)
  const normalAngle = Math.atan2(breachSample.ny, breachSample.nx)
  const mixX = Math.cos(normalAngle) * 0.38 + Math.cos(toCenterAngle) * 0.62
  const mixY = Math.sin(normalAngle) * 0.38 + Math.sin(toCenterAngle) * 0.62
  const rootAngle = Math.atan2(mixY, mixX) + randRange(-0.26, 0.26, rng)

  const diag = Math.hypot(w, h)
  const maxReach = isCompact
    ? diag * randRange(0.38, 0.62, rng) * (0.82 + 0.22 * power)
    : diag * randRange(0.40, 0.66, rng) * (0.82 + 0.22 * power)

  const growBranch = (
    start: Pt,
    angle: number,
    length: number,
    dStart: number,
    dSpan: number,
    order: 0 | 1 | 2,
    width: number,
  ): void => {
    const stepCount = order === 0
      ? (isCompact ? 10 : 14)
      : order === 1
        ? (isCompact ? 5 : 7)
        : (isCompact ? 3 : 4)
    const baseStep = length / stepCount
    let cur = start
    let curAngle = angle
    let zigzagSign = rng() < 0.5 ? 1 : -1

    for (let i = 0; i < stepCount; i++) {
      // 玻璃电击裂纹尖锐折角：高频细腻折线，还原晶莹脆裂质感
      const kinkMag = order === 0
        ? randRange(0.18, 0.50, rng)
        : order === 1
          ? randRange(0.24, 0.60, rng)
          : randRange(0.28, 0.72, rng)
      if (i > 0) {
        curAngle += zigzagSign * kinkMag
        if (rng() < 0.74) zigzagSign = -zigzagSign
      }
      const stepLen = baseStep * randRange(0.72, 1.30, rng)
      const nx = clampCoord(cur.x + Math.cos(curAngle) * stepLen, 1.5, w - 1.5)
      const ny = clampCoord(cur.y + Math.sin(curAngle) * stepLen, 1.5, h - 1.5)
      const next: Pt = { x: nx, y: ny }

      const frac0 = i / stepCount
      const frac1 = (i + 1) / stepCount
      const d0 = clamp01(dStart + dSpan * frac0)
      const d1 = clamp01(dStart + dSpan * frac1)
      const taper = 1 - frac0 * (order === 0 ? 0.42 : 0.55)

      segments.push({
        x0: cur.x,
        y0: cur.y,
        x1: next.x,
        y1: next.y,
        d0,
        d1,
        order,
        width: Math.max(0.25, width * taper),
      })

      if (order === 0 && i >= 1 && i <= stepCount - 2) {
        const spawnChance = isCompact ? 0.50 : 0.60
        if (rng() < spawnChance + power * 0.14) {
          const side = rng() < 0.5 ? 1 : -1
          const forkAngle = curAngle + side * randRange(0.46, 1.05, rng)
          const forkLen = length * randRange(0.24, 0.50, rng) * (1 - frac0 * 0.35)
          const forkSpan = Math.min(1 - d1, dSpan * randRange(0.30, 0.52, rng))
          growBranch(next, forkAngle, forkLen, d1, Math.max(0.12, forkSpan), 1, width * 0.64)
        }
      } else if (order === 1 && i >= 1 && i <= stepCount - 2) {
        const microChance = isCompact ? 0.34 : 0.48
        if (rng() < microChance + power * 0.12) {
          const side = rng() < 0.5 ? 1 : -1
          const microAngle = curAngle + side * randRange(0.48, 1.18, rng)
          const microLen = length * randRange(0.30, 0.56, rng)
          const microSpan = Math.min(1 - d1, dSpan * 0.44)
          growBranch(next, microAngle, microLen, d1, Math.max(0.08, microSpan), 2, width * 0.54)
        }
      }

      if (
        (next.x <= 2 || next.x >= w - 2 || next.y <= 2 || next.y >= h - 2)
        && i >= 2
      ) {
        break
      }
      cur = next
    }
  }

  // 保持极细裂纹闪电基准宽度（不加粗，胶囊版进一步微细化）
  const baseWidth = isCompact ? 0.72 : 1.15
  growBranch(breach, rootAngle, maxReach, 0, 0.92, 0, baseWidth)

  const spurCount = isCompact ? 2 : 3
  for (let s = 0; s < spurCount; s++) {
    const side = s % 2 === 0 ? 1 : -1
    const spurAngle = rootAngle + side * randRange(0.55, 1.15, rng)
    const spurLen = maxReach * randRange(0.15, 0.30, rng)
    growBranch(breach, spurAngle, spurLen, 0.02, 0.34, 1, baseWidth * 0.64)
  }

  const palettes: ReadonlyArray<[string, string]> = [
    ['#67e8f9', '#fde047'], // 高压电青 + 雷霆金脉冲
    ['#38bdf8', '#c084fc'], // 极光电蓝 + 雷紫脉冲
    ['#a855f7', '#67e8f9'], // 高能雷紫 + 极青脉冲
    ['#facc15', '#67e8f9'], // 雷金裂纹 + 炽青脉冲
  ]
  const [hueColor, accentColor] = palettes[Math.floor(rng() * palettes.length)]!

  return {
    breach,
    breachU: ((breachU % 1) + 1) % 1,
    segments,
    hueColor,
    accentColor,
    age: 0,
    // 快速出现、快速消失（0.15~0.28s 瞬态劈裂闪烁，绝不长留屏幕）
    maxAge: randRange(0.15, 0.28, rng),
    flickerSeed: rng() * 100,
  }
}

/// 在轮廓上选择与现有裂纹击穿点尽量分散的新位置，使裂纹自然分布于整个面板表面
function pickSpreadBreachU(existing: ReadonlyArray<LightningCrackTree>, hintU: number): number {
  if (existing.length === 0) return ((hintU % 1) + 1) % 1
  let bestU = ((hintU % 1) + 1) % 1
  let bestMinDist = -1
  for (let attempt = 0; attempt < 8; attempt++) {
    const candidate = (hintU + attempt / 8 + (Math.random() - 0.5) * 0.08 + 1) % 1
    let minDist = 1
    for (const tree of existing) {
      const raw = Math.abs(candidate - tree.breachU)
      const cyclic = Math.min(raw, 1 - raw)
      if (cyclic < minDist) minDist = cyclic
    }
    if (minDist > bestMinDist) {
      bestMinDist = minDist
      bestU = candidate
    }
  }
  return bestU
}

/// 使用真圆弧绘制圆角矩形，与 CSS border-radius 及 sampleRoundedRectPerimeter 完全同心重合（避免 quadraticCurveTo 抛物线偏差）
function drawRoundedRectStroke(
  ctx: CanvasRenderingContext2D,
  w: number,
  h: number,
  r: number,
  inset: number,
): void {
  const x = inset
  const y = inset
  const rw = Math.max(2, w - inset * 2)
  const rh = Math.max(2, h - inset * 2)
  const rr = Math.max(0, Math.min(r - inset, rw / 2, rh / 2))
  ctx.beginPath()
  ctx.moveTo(x + rr, y)
  ctx.lineTo(x + rw - rr, y)
  if (rr > 0) ctx.arc(x + rw - rr, y + rr, rr, -Math.PI / 2, 0, false)
  ctx.lineTo(x + rw, y + rh - rr)
  if (rr > 0) ctx.arc(x + rw - rr, y + rh - rr, rr, 0, Math.PI / 2, false)
  ctx.lineTo(x + rr, y + rh)
  if (rr > 0) ctx.arc(x + rr, y + rh - rr, rr, Math.PI / 2, Math.PI, false)
  ctx.lineTo(x, y + rr)
  if (rr > 0) ctx.arc(x + rr, y + rr, rr, Math.PI, Math.PI * 1.5, false)
  ctx.closePath()
  ctx.stroke()
}

/// 按当前裂纹生长进度 reach (0..1) 裁剪单条裂纹线段，实现平滑“裂开蔓延”与“愈合收束”
function traceClippedCrackSegment(
  ctx: CanvasRenderingContext2D,
  seg: CrackSegment,
  reach: number,
): boolean {
  if (seg.d0 >= reach) return false
  if (seg.d1 <= reach) {
    ctx.moveTo(seg.x0, seg.y0)
    ctx.lineTo(seg.x1, seg.y1)
    return true
  }
  const span = Math.max(1e-5, seg.d1 - seg.d0)
  const frac = clamp01((reach - seg.d0) / span)
  ctx.moveTo(seg.x0, seg.y0)
  ctx.lineTo(lerp(seg.x0, seg.x1, frac), lerp(seg.y0, seg.y1, frac))
  return true
}

/**
 * 渲染“首尾自然流线过渡 + 边缘柔焦透明渐变 + 无突兀圆形光球”的贴边流光带：
 * - 彻底取消头部独立圆球光斑，改为顺着圆弧轮廓平滑起峰、前段自然收尖渐隐至 0 透明；
 * - 宽幅外晕层略向内偏移，保证外侧柔和渐变不被容器边缘硬裁切，主光束紧贴精确同心轮廓。
 */
function drawFeatheredOrbitRibbon(
  ctx: CanvasRenderingContext2D,
  pts: ReadonlyArray<PerimeterSample>,
  color: string,
  trackAlpha: number,
  intensity: number,
  isCompact: boolean,
  overlapAtten: number,
): void {
  const totalPts = pts.length - 1
  if (totalPts < 4) return

  // 恒定适中纤细宽度（不随速度加粗），inwardOffset 让宽柔雾向玻璃内侧舒展而不被外边界硬切
  const layers: ReadonlyArray<{
    width: number
    alpha: number
    tailPow: number
    peakFrac: number
    inwardOffset: number
    color: string
    composite: GlobalCompositeOperation
    startFrac: number
    maxAlpha: number
  }> = isCompact
    ? [
        { width: 6.4, alpha: 0.062, tailPow: 1.9, peakFrac: 0.84, inwardOffset: 0.9, color, composite: 'source-over', startFrac: 0.0, maxAlpha: 0.09 },
        { width: 4.4, alpha: 0.135, tailPow: 1.75, peakFrac: 0.85, inwardOffset: 0.55, color, composite: 'lighter', startFrac: 0.0, maxAlpha: 0.19 },
        { width: 2.9, alpha: 0.29, tailPow: 1.6, peakFrac: 0.86, inwardOffset: 0.25, color, composite: 'lighter', startFrac: 0.02, maxAlpha: 0.39 },
        { width: 1.85, alpha: 0.64, tailPow: 1.5, peakFrac: 0.87, inwardOffset: 0.0, color, composite: 'lighter', startFrac: 0.05, maxAlpha: 0.80 },
        { width: 1.0, alpha: 0.72, tailPow: 1.7, peakFrac: 0.88, inwardOffset: 0.0, color: '#ffffff', composite: 'lighter', startFrac: 0.42, maxAlpha: 0.78 },
      ]
    : [
        { width: 8.8, alpha: 0.068, tailPow: 1.9, peakFrac: 0.84, inwardOffset: 1.1, color, composite: 'source-over', startFrac: 0.0, maxAlpha: 0.10 },
        { width: 6.0, alpha: 0.15, tailPow: 1.75, peakFrac: 0.85, inwardOffset: 0.65, color, composite: 'lighter', startFrac: 0.0, maxAlpha: 0.21 },
        { width: 3.9, alpha: 0.33, tailPow: 1.6, peakFrac: 0.86, inwardOffset: 0.30, color, composite: 'lighter', startFrac: 0.02, maxAlpha: 0.43 },
        { width: 2.45, alpha: 0.70, tailPow: 1.5, peakFrac: 0.87, inwardOffset: 0.0, color, composite: 'lighter', startFrac: 0.05, maxAlpha: 0.85 },
        { width: 1.3, alpha: 0.78, tailPow: 1.7, peakFrac: 0.88, inwardOffset: 0.0, color: '#ffffff', composite: 'lighter', startFrac: 0.40, maxAlpha: 0.82 },
      ]

  const energyGain = (0.90 + 0.18 * intensity) * overlapAtten * trackAlpha
  const chunkStep = 2

  ctx.save()
  ctx.lineCap = 'butt'
  ctx.lineJoin = 'round'
  ctx.shadowBlur = 0

  for (const layer of layers) {
    ctx.globalCompositeOperation = layer.composite
    ctx.strokeStyle = layer.color
    const off = layer.inwardOffset

    for (let i = 0; i < totalPts; i += chunkStep) {
      const end = Math.min(totalPts, i + chunkStep)
      const frac = (i + end) * 0.5 / totalPts
      if (frac <= layer.startFrac) continue
      const localFrac = (frac - layer.startFrac) / Math.max(1e-4, 1 - layer.startFrac)
      const peak = (layer.peakFrac - layer.startFrac) / Math.max(1e-4, 1 - layer.startFrac)

      // 尾部平滑渐入 -> 前段自然峰值 -> 头部沿轨道顺滑收尖渐隐至 0（零圆球、零硬端面）
      let env: number
      let widthEnv: number
      if (localFrac <= peak) {
        const u = clamp01(localFrac / Math.max(1e-4, peak))
        env = Math.pow(u, layer.tailPow)
        widthEnv = 0.38 + 0.62 * Math.pow(u, 0.52)
      } else {
        const v = clamp01((1 - localFrac) / Math.max(1e-4, 1 - peak))
        const smoothV = v * v * (3 - 2 * v)
        env = Math.pow(smoothV, 1.1)
        widthEnv = 0.24 + 0.76 * Math.pow(v, 0.55)
      }

      const segAlpha = Math.min(layer.maxAlpha, layer.alpha * env * energyGain)
      if (segAlpha < 0.003) continue

      ctx.globalAlpha = segAlpha
      ctx.lineWidth = Math.max(0.35, layer.width * widthEnv)
      ctx.beginPath()
      const p0 = pts[i]!
      ctx.moveTo(p0.x + p0.nx * off, p0.y + p0.ny * off)
      for (let k = i + 1; k <= end; k++) {
        const pk = pts[k]!
        ctx.lineTo(pk.x + pk.nx * off, pk.y + pk.ny * off)
      }
      ctx.stroke()
    }
  }

  ctx.restore()
}

export function SpeedAuraCanvas({
  tokensPerSecond,
  borderRadius,
}: {
  tokensPerSecond: number
  borderRadius: number
}) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null)
  const targetTpsRef = useRef<number>(tokensPerSecond)
  const targetRadiusRef = useRef<number>(borderRadius)
  const wakeupRef = useRef<(() => void) | null>(null)

  targetTpsRef.current = Number.isFinite(tokensPerSecond) && tokensPerSecond > 0 ? tokensPerSecond : 0
  targetRadiusRef.current = borderRadius

  useEffect(() => {
    if (targetTpsRef.current > 0.4) {
      wakeupRef.current?.()
    }
  }, [tokensPerSecond])

  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas) return
    const ctx = canvas.getContext('2d')
    if (!ctx) return

    let rafId: number | null = null
    let lastTime = performance.now()

    // 二阶惯性平滑状态：保证速度快慢变化具备真实加速/滑行过渡，绝不生硬跳变
    let smoothedTps = targetTpsRef.current
    let tpsVelocity = 0
    let currentLapsPerSec = computeAuraProfile(smoothedTps).lapsPerSec
    // 500+ 裂纹闪电瞬态强度平滑过渡（确保进出 500 阈值自然衔接）
    let smoothedCrackLevel = computeAuraProfile(smoothedTps).lightningPower
    let phase = 0
    let sparkBudget = 0
    let crackBudget = 0
    const sparks: Spark[] = []
    const crackTrees: LightningCrackTree[] = []

    const syncCanvasSize = (): { w: number; h: number; r: number } => {
      const parent = canvas.parentElement
      const rect = (parent ?? canvas).getBoundingClientRect()
      const w = rect.width > 0 ? rect.width : (parent ? parent.clientWidth : canvas.clientWidth)
      const h = rect.height > 0 ? rect.height : (parent ? parent.clientHeight : canvas.clientHeight)
      const dpr = Math.min(window.devicePixelRatio || 1, 2)
      const pw = Math.max(1, Math.round(w * dpr))
      const ph = Math.max(1, Math.round(h * dpr))
      if (canvas.width !== pw || canvas.height !== ph) {
        canvas.width = pw
        canvas.height = ph
      }
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
      // 实时读取父容器实际渲染的 border-radius，与胶囊/展开面板及形变动画每一帧完全同心贴合
      let r = targetRadiusRef.current
      if (parent) {
        const computed = parseFloat(window.getComputedStyle(parent).borderTopLeftRadius)
        if (Number.isFinite(computed) && computed > 0) {
          r = computed
        } else {
          const widthFrac = clamp01((w - 48) / (400 - 48))
          r = lerp(24, 14, widthFrac)
        }
      }
      r = Math.min(r, w / 2, h / 2)
      return { w, h, r }
    }

    const renderFrame = (now: number) => {
      rafId = null
      if (document.visibilityState !== 'visible') return

      const dt = Math.min(0.05, Math.max(0.001, (now - lastTime) / 1000))
      lastTime = now

      const target = targetTpsRef.current
      // 临界阻尼弹簧平滑：加速迅捷自然，减速优雅滑行，绝不生硬跳变
      const accel = target >= smoothedTps
      const omega = accel ? 3.6 : 2.15
      const diff = target - smoothedTps
      const springForce = diff * omega * omega
      const dampingForce = tpsVelocity * 2 * omega
      tpsVelocity += (springForce - dampingForce) * dt
      smoothedTps = Math.max(0, smoothedTps + tpsVelocity * dt)
      if (target <= 0.4 && smoothedTps < 0.45 && Math.abs(tpsVelocity) < 0.5) {
        smoothedTps = 0
        tpsVelocity = 0
      }

      const { w, h, r } = syncCanvasSize()
      const profile = computeAuraProfile(smoothedTps)

      // 绕轮廓角速度与 500+ 裂纹覆盖度再叠加一层惯性过渡
      currentLapsPerSec += (profile.lapsPerSec - currentLapsPerSec) * Math.min(1, dt * 5.2)
      if (profile.intensity === 0 && currentLapsPerSec < 0.02) currentLapsPerSec = 0

      const crackRate = profile.lightningPower > smoothedCrackLevel ? 5.0 : 3.2
      smoothedCrackLevel += (profile.lightningPower - smoothedCrackLevel) * Math.min(1, dt * crackRate)
      if (profile.lightningPower === 0 && smoothedCrackLevel < 0.01) {
        smoothedCrackLevel = 0
      }

      ctx.clearRect(0, 0, w, h)

      // 彻底空闲（目标速度与平滑速度均已归零）且所有残余粒子与瞬态裂纹播完后才停止 rAF，零 CPU/GPU 占用
      if (
        target <= 0.4
        && smoothedTps <= 0.4
        && profile.intensity === 0
        && smoothedCrackLevel === 0
        && sparks.length === 0
        && crackTrees.length === 0
      ) {
        return
      }

      if (w < 4 || h < 4) {
        rafId = requestAnimationFrame(renderFrame)
        return
      }

      phase = (phase + dt * currentLapsPerSec) % 1
      const isCompact = w <= 96
      // 主光束紧贴真实外轮廓内侧（.morph-card 无实体 border 占宽，与外轮廓严格同心）
      const inset = isCompact ? 1.25 : 1.55

      // =========================================================================
      // 第 1 层：纤细柔边、贴合外轮廓绕圈转动的渐变流光（恒定粗细，明亮防过曝）
      // =========================================================================
      const activeHeads: Array<{ u: number; x: number; y: number; nx: number; ny: number; tx: number; ty: number; alpha: number }> = []

      // 1A. 柔和明亮的轮廓底座细微光环
      if (profile.rimAlpha > 0.005) {
        const pulseSpeed = 0.0032 + profile.intensity * 0.0055
        const pulse = 0.86 + 0.14 * Math.sin(now * pulseSpeed)
        ctx.save()
        ctx.globalCompositeOperation = 'lighter'
        ctx.strokeStyle = profile.primaryColor
        ctx.globalAlpha = profile.rimAlpha * 0.82 * pulse
        ctx.lineWidth = isCompact ? 1.45 : 1.85
        ctx.shadowColor = profile.primaryColor
        ctx.shadowBlur = isCompact ? 6 : 9
        drawRoundedRectStroke(ctx, w, h, r, inset)
        ctx.restore()
      }

      // 1B. 恒定适中宽度、边缘透明羽化的多轨绕圈流光（1 -> 2 -> 3 轨平滑淡入，重叠自动防过曝）
      const [a0, a1, a2] = profile.trackAlphas
      const overlapAtten = 1 / (1 + 0.26 * (a1 + a2))
      const trackDefs: Array<{ offset: number; alpha: number; color: string }> = [
        { offset: 0, alpha: a0, color: profile.primaryColor },
        { offset: lerp(0.5, 1 / 3, a2), alpha: a1, color: profile.secondaryColor },
        { offset: 2 / 3, alpha: a2, color: smoothedCrackLevel > 0.05 ? '#fde047' : '#c084fc' },
      ]

      const trailSamples = isCompact ? 72 : 104

      for (const track of trackDefs) {
        if (track.alpha <= 0.01) continue
        const headU = (phase + track.offset) % 1
        const pts: PerimeterSample[] = []
        for (let s = 0; s <= trailSamples; s++) {
          const frac = s / trailSamples
          const u = headU - profile.trailFraction * (1 - frac)
          pts.push(sampleRoundedRectPerimeter(w, h, r, inset, u))
        }
        // 火花与击穿锚点取在流光亮度峰值处（87% 位置），而非已淡隐的最尖端
        const peakSample = pts[Math.floor(trailSamples * 0.87)]!
        activeHeads.push({ u: headU - profile.trailFraction * 0.13, alpha: track.alpha, ...peakSample })

        drawFeatheredOrbitRibbon(
          ctx,
          pts,
          track.color,
          track.alpha,
          profile.intensity,
          isCompact,
          overlapAtten,
        )
      }

      // 1C. 克制微细的边缘飞溅电火花
      ctx.save()
      ctx.globalCompositeOperation = 'lighter'
      if (profile.sparkRatePerSec > 0 && activeHeads.length > 0) {
        sparkBudget += dt * profile.sparkRatePerSec
        while (sparkBudget >= 1) {
          sparkBudget -= 1
          if (sparks.length >= (isCompact ? 14 : 32)) break
          const host = activeHeads[Math.floor(Math.random() * activeHeads.length)]!
          const spd = (isCompact ? 16 : 30) + Math.random() * (22 + profile.intensity * 46)
          const back = -(0.55 + Math.random() * 0.65)
          const inward = 0.2 + Math.random() * 0.65
          const maxLife = 0.18 + Math.random() * 0.22
          const palette = smoothedCrackLevel > 0.05
            ? ['#ffffff', '#67e8f9', '#fde047', '#c084fc']
            : ['#ffffff', profile.primaryColor, profile.secondaryColor]
          sparks.push({
            x: host.x + host.nx * 1.1,
            y: host.y + host.ny * 1.1,
            vx: (host.tx * back + host.nx * inward) * spd,
            vy: (host.ty * back + host.ny * inward) * spd,
            life: maxLife,
            maxLife,
            size: isCompact ? (0.75 + Math.random() * 0.65) : (0.95 + Math.random() * 0.9),
            color: palette[Math.floor(Math.random() * palette.length)]!,
          })
        }
      }

      for (let i = sparks.length - 1; i >= 0; i--) {
        const sp = sparks[i]!
        sp.life -= dt
        if (sp.life <= 0) {
          sparks.splice(i, 1)
          continue
        }
        sp.x += sp.vx * dt
        sp.y += sp.vy * dt
        sp.vx *= Math.pow(0.18, dt)
        sp.vy *= Math.pow(0.18, dt)
        const lr = sp.life / sp.maxLife
        ctx.fillStyle = sp.color
        ctx.globalAlpha = lr * 0.84
        ctx.shadowColor = sp.color
        ctx.shadowBlur = isCompact ? 4 : 5
        ctx.beginPath()
        ctx.arc(sp.x, sp.y, sp.size * (0.45 + 0.55 * lr), 0, Math.PI * 2)
        ctx.fill()
      }
      ctx.restore()

      // =========================================================================
      // 第 2 层（最高层级表层覆盖）：>= 500 tok/s 瞬态纤细裂纹闪电（快速劈开、快速消散）
      // =========================================================================
      if (profile.lightningPower > 0 && profile.lightningRatePerSec > 0) {
        const maxConcurrent = isCompact ? 3 : 4
        crackBudget += dt * profile.lightningRatePerSec
        while (crackBudget >= 1) {
          crackBudget -= 1
          if (crackTrees.length >= maxConcurrent) break
          const hostU = activeHeads.length > 0
            ? activeHeads[Math.floor(Math.random() * activeHeads.length)]!.u
            : Math.random()
          const breachU = pickSpreadBreachU(crackTrees, hostU)
          const tree = createLightningCrackTree(w, h, r, breachU, profile.lightningPower)
          crackTrees.push(tree)
        }
      } else {
        crackBudget = 0
      }

      // 绘制瞬态纤细裂纹闪电：45ms 迅猛劈开 -> 高频电光闪耀 -> 0.15~0.28s 内干脆消散
      if (crackTrees.length > 0) {
        const levelNorm = Math.max(0.35, clamp01(smoothedCrackLevel))
        for (let i = crackTrees.length - 1; i >= 0; i--) {
          const tree = crackTrees[i]!
          tree.age += dt
          if (tree.age >= tree.maxAge) {
            crackTrees.splice(i, 1)
            continue
          }

          // 极速劈开蔓延（45ms 达全长）
          const reach = clamp01(tree.age / 0.045)
          // 快速衰减消散（配合轻微高频电闪脉冲）
          const lifeRemain = clamp01(1 - tree.age / tree.maxAge)
          const flicker = lifeRemain > 0.65
            ? 1
            : (0.55 + 0.45 * Math.abs(Math.sin(now * 0.14 + tree.flickerSeed)))
          const maxOpacity = isCompact ? 0.88 : 0.96
          const treeAlpha = Math.pow(lifeRemain, 1.35) * flicker * maxOpacity * (0.65 + 0.35 * levelNorm)
          if (treeAlpha <= 0.01) continue

          ctx.save()
          ctx.lineCap = 'round'
          ctx.lineJoin = 'miter'

          // 遍 1 (source-over)：极纤细玻璃蚀痕底衬（仅主干）
          ctx.globalCompositeOperation = 'source-over'
          ctx.strokeStyle = 'rgba(3, 8, 22, 0.34)'
          ctx.globalAlpha = treeAlpha * 0.58
          ctx.lineWidth = isCompact ? 0.85 : 1.35
          ctx.shadowBlur = 0
          ctx.beginPath()
          for (const seg of tree.segments) {
            if (seg.order !== 0) continue
            traceClippedCrackSegment(ctx, seg, reach)
          }
          ctx.stroke()

          // 遍 2 (lighter)：轻柔外层电晕（保持纤细不加粗）
          ctx.globalCompositeOperation = 'lighter'
          ctx.strokeStyle = tree.hueColor
          ctx.globalAlpha = treeAlpha * (isCompact ? 0.30 : 0.36)
          ctx.lineWidth = isCompact ? 1.45 : 2.35
          ctx.shadowColor = tree.hueColor
          ctx.shadowBlur = isCompact ? 4 : 7
          ctx.beginPath()
          for (const seg of tree.segments) {
            if (seg.order > 1) continue
            traceClippedCrackSegment(ctx, seg, reach)
          }
          ctx.stroke()

          // 遍 3 (lighter)：纤细彩色裂纹电脉（胶囊 0.72/0.46/0.30px，面板 1.15/0.74/0.46px）
          ctx.shadowBlur = isCompact ? 2.5 : 4.5
          for (const order of [0, 1, 2] as const) {
            ctx.strokeStyle = order === 2 ? tree.accentColor : tree.hueColor
            ctx.globalAlpha = treeAlpha * (order === 0 ? 0.94 : order === 1 ? 0.80 : 0.62)
            ctx.lineWidth = order === 0
              ? (isCompact ? 0.72 : 1.15)
              : order === 1
                ? (isCompact ? 0.46 : 0.74)
                : (isCompact ? 0.30 : 0.46)
            ctx.beginPath()
            for (const seg of tree.segments) {
              if (seg.order !== order) continue
              traceClippedCrackSegment(ctx, seg, reach)
            }
            ctx.stroke()
          }

          // 遍 4 (lighter)：发丝级纯白锐利电芯（胶囊 0.40/0.28/0.20px，面板 0.64/0.42/0.28px）
          ctx.strokeStyle = '#ffffff'
          ctx.shadowColor = '#ffffff'
          ctx.shadowBlur = isCompact ? 1.5 : 2.5
          for (const order of [0, 1, 2] as const) {
            ctx.globalAlpha = treeAlpha * (order === 0 ? 0.96 : order === 1 ? 0.82 : 0.58)
            ctx.lineWidth = order === 0
              ? (isCompact ? 0.40 : 0.64)
              : order === 1
                ? (isCompact ? 0.28 : 0.42)
                : (isCompact ? 0.20 : 0.28)
            ctx.beginPath()
            for (const seg of tree.segments) {
              if (seg.order !== order) continue
              traceClippedCrackSegment(ctx, seg, reach)
            }
            ctx.stroke()
          }

          // 击穿瞬态微星芒（仅初劈瞬间闪现，不滞留）
          if (lifeRemain > 0.45) {
            const breachR = (isCompact ? 4.2 : 7.8) * lifeRemain
            const bGrad = ctx.createRadialGradient(
              tree.breach.x, tree.breach.y, 0.3,
              tree.breach.x, tree.breach.y, breachR,
            )
            bGrad.addColorStop(0, 'rgba(255, 255, 255, 0.90)')
            bGrad.addColorStop(0.35, tree.hueColor)
            bGrad.addColorStop(1, 'rgba(103, 232, 249, 0)')
            ctx.fillStyle = bGrad
            ctx.globalAlpha = treeAlpha * 0.82
            ctx.shadowBlur = 0
            ctx.beginPath()
            ctx.arc(tree.breach.x, tree.breach.y, breachR, 0, Math.PI * 2)
            ctx.fill()
          }

          ctx.restore()
        }
      }

      rafId = requestAnimationFrame(renderFrame)
    }

    const startLoop = () => {
      if (rafId !== null || document.visibilityState !== 'visible') return
      lastTime = performance.now()
      rafId = requestAnimationFrame(renderFrame)
    }

    wakeupRef.current = startLoop

    const onVisibility = () => {
      if (document.visibilityState === 'visible') {
        if (targetTpsRef.current > 0.4 || smoothedTps > 0.4 || smoothedCrackLevel > 0.01) startLoop()
      } else if (rafId !== null) {
        cancelAnimationFrame(rafId)
        rafId = null
      }
    }

    document.addEventListener('visibilitychange', onVisibility)
    if (targetTpsRef.current > 0.4) startLoop()

    return () => {
      wakeupRef.current = null
      document.removeEventListener('visibilitychange', onVisibility)
      if (rafId !== null) cancelAnimationFrame(rafId)
    }
  }, [])

  return (
    <canvas
      ref={canvasRef}
      className="speed-aura-canvas"
      aria-hidden="true"
    />
  )
}
