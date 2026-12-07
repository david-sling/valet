import type { Frame } from './qrlink'

export type FrameMeta = { version?: string; ecc?: string; modulePx?: number }

export type Segment = {
  size: number
  fps: number
  version?: string
  ecc?: string
  firstAt: number
  lastAt: number
  seqs: Set<number>
  lo: number
  hi: number
  corrupt: number
  perSecond: number[]
  modulePx: number[]
}

export type Summary = {
  size: number
  fps: number
  version?: string
  ecc?: string
  seconds: number
  codes: number
  span: number
  missed: number
  longestGap: number
  corrupt: number
  avg: number
  best: number
  modulePx?: number
  series: number[]
}

const KB = 1024
const BEST_WINDOW = 5

export class Receiver {
  segments: Segment[] = []
  scanMs: number[] = []
  scanTimes: number[] = []
  scansTotal = 0
  scansZoomed = 0
  corrupt = 0
  firstCodeAt?: number

  constructor(public startedAt: number) {}

  scanned(ms: number, now: number, zoomed = false) {
    this.scansTotal++
    if (zoomed) this.scansZoomed++
    this.scanMs.push(ms)
    if (this.scanMs.length > 300) this.scanMs.shift()
    this.scanTimes.push(now)
    while (this.scanTimes.length && now - this.scanTimes[0] > 1000) this.scanTimes.shift()
  }

  got(f: Frame, meta: FrameMeta, now: number) {
    let seg = this.segments.at(-1)
    if (!seg || seg.size !== f.bytes || seg.fps !== f.fps) {
      if (!f.intact) {
        this.corrupt++
        return
      }
      seg = { size: f.bytes, fps: f.fps, firstAt: now, lastAt: now, seqs: new Set(), lo: f.seq, hi: f.seq, corrupt: 0, perSecond: [], modulePx: [] }
      this.segments.push(seg)
    }
    if (!f.intact) {
      seg.corrupt++
      this.corrupt++
      return
    }
    this.firstCodeAt ??= now
    if (meta.version) seg.version = meta.version
    if (meta.ecc) seg.ecc = meta.ecc
    if (meta.modulePx) {
      seg.modulePx.push(meta.modulePx)
      if (seg.modulePx.length > 50) seg.modulePx.shift()
    }
    if (seg.seqs.has(f.seq)) return
    seg.seqs.add(f.seq)
    seg.lo = Math.min(seg.lo, f.seq)
    seg.hi = Math.max(seg.hi, f.seq)
    seg.lastAt = now
    const sec = Math.floor((now - seg.firstAt) / 1000)
    seg.perSecond[sec] = (seg.perSecond[sec] ?? 0) + f.bytes
  }

  current() {
    return this.segments.at(-1)
  }

  summary(seg: Segment, now: number): Summary {
    const whole = Math.max(0, Math.floor((Math.min(now, seg.lastAt + 1000) - seg.firstAt) / 1000))
    const series = Array.from({ length: whole }, (_, i) => (seg.perSecond[i] ?? 0) / KB)
    let best = 0
    const from = series.length > BEST_WINDOW ? 1 : 0
    for (let i = from; i + BEST_WINDOW <= series.length; i++) {
      best = Math.max(best, series.slice(i, i + BEST_WINDOW).reduce((a, b) => a + b, 0) / BEST_WINDOW)
    }
    let longestGap = 0
    let gap = 0
    for (let s = seg.lo; s <= seg.hi; s++) {
      gap = seg.seqs.has(s) ? 0 : gap + 1
      longestGap = Math.max(longestGap, gap)
    }
    const span = seg.hi - seg.lo + 1
    const seconds = (seg.lastAt - seg.firstAt) / 1000 + 1 / seg.fps
    return {
      size: seg.size,
      fps: seg.fps,
      version: seg.version,
      ecc: seg.ecc,
      seconds,
      codes: seg.seqs.size,
      span,
      missed: 1 - seg.seqs.size / span,
      longestGap,
      corrupt: seg.corrupt,
      avg: (seg.seqs.size * seg.size) / KB / seconds,
      best,
      modulePx: seg.modulePx.length ? median(seg.modulePx) : undefined,
      series,
    }
  }

  rateNow(now: number) {
    const seg = this.current()
    if (!seg) return 0
    const sec = Math.floor((now - seg.firstAt) / 1000)
    let sum = 0
    for (let i = sec - BEST_WINDOW; i < sec; i++) sum += seg.perSecond[i] ?? 0
    return sum / KB / Math.min(BEST_WINDOW, Math.max(1, sec))
  }

  scans() {
    const sorted = [...this.scanMs].sort((a, b) => a - b)
    return { perSec: this.scanTimes.length, p50: pct(sorted, 0.5), p95: pct(sorted, 0.95), zoomed: this.scansTotal ? this.scansZoomed / this.scansTotal : 0 }
  }
}

function pct(sorted: number[], p: number) {
  return sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))] : 0
}

function median(xs: number[]) {
  return pct([...xs].sort((a, b) => a - b), 0.5)
}

type Rule = [RegExp, (m: RegExpExecArray) => string]

function pick(ua: string, rules: Rule[], fallback: string) {
  for (const [re, name] of rules) {
    const m = re.exec(ua)
    if (m) return name(m)
  }
  return fallback
}

export function describeDevice(ua: string) {
  const os = pick(
    ua,
    [
      [/iPhone OS ([\d_]+)/, (m) => `iOS ${m[1].replace(/_/g, '.')}`],
      [/iPad/, () => 'iPadOS'],
      [/Android ([\d.]+)/, (m) => `Android ${m[1]}`],
      [/Mac OS X/, () => 'macOS'],
      [/Windows NT/, () => 'Windows'],
    ],
    'other OS',
  )
  const browser = pick(
    ua,
    [
      [/EdgA?\/(\d+)/, (m) => `Edge ${m[1]}`],
      [/CriOS\/(\d+)/, (m) => `Chrome ${m[1]}`],
      [/(?:FxiOS|Firefox)\/(\d+)/, (m) => `Firefox ${m[1]}`],
      [/Chrome\/(\d+)/, (m) => `Chrome ${m[1]}`],
      [/Version\/([\d.]+).*Safari/, (m) => `Safari ${m[1]}`],
    ],
    'other browser',
  )
  return `${os} · ${browser}`
}
