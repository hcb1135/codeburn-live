import { describe, expect, it } from 'vitest'

import {
  LIGHTNING_THRESHOLD_TPS,
  computeAuraProfile,
  createLightningCrackTree,
  sampleRoundedRectPerimeter,
} from './SpeedAuraCanvas'

describe('computeAuraProfile', () => {
  it('stays idle at 0 tok/s with zero animation cost', () => {
    const idle = computeAuraProfile(0)
    expect(idle.intensity).toBe(0)
    expect(idle.lapsPerSec).toBe(0)
    expect(idle.trackAlphas).toEqual([0, 0, 0])
    expect(idle.lightningPower).toBe(0)
    expect(idle.lightningMaxBolts).toBe(0)
  })

  it('transitions continuously without abrupt step jumps across speeds', () => {
    const samples = [10, 50, 120, 220, 350, 499, 500, 650, 900].map(computeAuraProfile)
    for (let i = 1; i < samples.length; i++) {
      expect(samples[i]!.intensity).toBeGreaterThanOrEqual(samples[i - 1]!.intensity)
      expect(samples[i]!.lapsPerSec).toBeGreaterThanOrEqual(samples[i - 1]!.lapsPerSec)
      expect(samples[i]!.widthScale).toBeGreaterThanOrEqual(samples[i - 1]!.widthScale)
    }

    // 相邻速度（例如 99 -> 101, 299 -> 301）各项核心参数必须平滑无硬切跳变
    const p99 = computeAuraProfile(99)
    const p101 = computeAuraProfile(101)
    expect(Math.abs(p101.lapsPerSec - p99.lapsPerSec)).toBeLessThan(0.05)
    expect(Math.abs(p101.trackAlphas[1] - p99.trackAlphas[1])).toBeLessThan(0.05)

    // 速度不以光条粗细区分，widthScale 全速段保持恒定 1.0
    expect(computeAuraProfile(20).widthScale).toBe(1)
    expect(computeAuraProfile(300).widthScale).toBe(1)
    expect(computeAuraProfile(800).widthScale).toBe(1)

    // 副光轨按透明度连续淡入
    expect(computeAuraProfile(30).trackAlphas[1]).toBe(0)
    expect(computeAuraProfile(130).trackAlphas[1]).toBeGreaterThan(0.2)
    expect(computeAuraProfile(130).trackAlphas[1]).toBeLessThan(0.9)
    expect(computeAuraProfile(220).trackAlphas[1]).toBe(1)
  })

  it('activates cracked lightning strictly at >= 500 tok/s and scales up above it', () => {
    expect(LIGHTNING_THRESHOLD_TPS).toBe(500)
    for (const below of [0, 50, 200, 450, 499.9]) {
      const p = computeAuraProfile(below)
      expect(p.lightningPower).toBe(0)
      expect(p.lightningMaxBolts).toBe(0)
      expect(p.lightningRatePerSec).toBe(0)
    }

    const at500 = computeAuraProfile(500)
    const at700 = computeAuraProfile(700)
    const at950 = computeAuraProfile(950)

    expect(at500.lightningPower).toBeGreaterThan(0)
    expect(at500.lightningMaxBolts).toBeGreaterThanOrEqual(2)
    expect(at700.lightningPower).toBeGreaterThan(at500.lightningPower)
    expect(at950.lightningRatePerSec).toBeGreaterThan(at700.lightningRatePerSec)
  })
})

describe('sampleRoundedRectPerimeter', () => {
  it('traces closed perimeter points strictly concentric with both pill and panel contours', () => {
    for (const [w, h, r] of [[48, 176, 24], [400, 600, 14]] as const) {
      const inset = 1.25
      const start = sampleRoundedRectPerimeter(w, h, r, inset, 0)
      const end = sampleRoundedRectPerimeter(w, h, r, inset, 1)
      expect(end.x).toBeCloseTo(start.x, 3)
      expect(end.y).toBeCloseTo(start.y, 3)

      for (let i = 0; i < 64; i++) {
        const pt = sampleRoundedRectPerimeter(w, h, r, inset, i / 64)
        expect(pt.x).toBeGreaterThanOrEqual(inset - 0.05)
        expect(pt.x).toBeLessThanOrEqual(w - inset + 0.05)
        expect(pt.y).toBeGreaterThanOrEqual(inset - 0.05)
        expect(pt.y).toBeLessThanOrEqual(h - inset + 0.05)
        expect(Math.hypot(pt.nx, pt.ny)).toBeCloseTo(1, 3)

        // 胶囊上下两个半圆端盖必须与外轮廓 (24,24) / (24,152) 精确同心
        if (w === 48 && h === 176) {
          if (pt.y <= 24) {
            expect(Math.hypot(pt.x - 24, pt.y - 24)).toBeCloseTo(24 - inset, 3)
          } else if (pt.y >= 152) {
            expect(Math.hypot(pt.x - 24, pt.y - 152)).toBeCloseTo(24 - inset, 3)
          }
        }
      }
    }
  })
})

describe('createLightningCrackTree', () => {
  it('generates multi-order branching cracked lightning inside pill and panel bounds', () => {
    let seed = 42
    const detRng = () => {
      seed = (seed * 1664525 + 1013904223) >>> 0
      return seed / 0x100000000
    }

    for (const [w, h, r] of [[48, 176, 24], [400, 600, 14]] as const) {
      const tree = createLightningCrackTree(w, h, r, 0.25, 0.8, detRng)
      expect(tree.segments.length).toBeGreaterThan(10)
      expect(tree.maxAge).toBeGreaterThanOrEqual(0.15)
      expect(tree.maxAge).toBeLessThanOrEqual(0.30)
      const orders = new Set(tree.segments.map(s => s.order))
      expect(orders.has(0)).toBe(true)
      expect(orders.has(1)).toBe(true)

      for (const seg of tree.segments) {
        expect(seg.x0).toBeGreaterThanOrEqual(1.0)
        expect(seg.x0).toBeLessThanOrEqual(w - 1.0)
        expect(seg.y0).toBeGreaterThanOrEqual(1.0)
        expect(seg.y0).toBeLessThanOrEqual(h - 1.0)
        expect(seg.x1).toBeGreaterThanOrEqual(1.0)
        expect(seg.x1).toBeLessThanOrEqual(w - 1.0)
        expect(seg.y1).toBeGreaterThanOrEqual(1.0)
        expect(seg.y1).toBeLessThanOrEqual(h - 1.0)
        expect(seg.d1).toBeGreaterThanOrEqual(seg.d0)
        expect(seg.d1).toBeLessThanOrEqual(1)
      }
    }
  })
})
