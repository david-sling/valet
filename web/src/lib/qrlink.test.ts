import { describe, expect, it } from 'vitest'
import { base45Decode, base45Encode, decodeFrame, encodeFrame } from './qrlink'
import { Receiver } from './qrlab'

describe('qrlink', () => {
  it('round-trips base45 for even and odd lengths', () => {
    for (const n of [0, 1, 2, 3, 255, 256]) {
      const bytes = Uint8Array.from({ length: n }, (_, i) => (i * 37 + 11) & 0xff)
      expect(base45Decode(base45Encode(bytes))).toEqual(bytes)
    }
  })

  it('matches the RFC 9285 examples', () => {
    expect(base45Encode(new TextEncoder().encode('AB'))).toBe('BB8')
    expect(base45Encode(new TextEncoder().encode('Hello!!'))).toBe('%69 VD92EX0')
  })

  it('reads back a frame and spots a changed payload', () => {
    const text = encodeFrame(42, 8, 300)
    expect(decodeFrame(text)).toEqual({ seq: 42, fps: 8, bytes: 300, intact: true, kind: 'N', block: null })
    const flipped = text.slice(0, -3) + (text.endsWith('000') ? '111' : '000')
    expect(decodeFrame(flipped)?.intact).toBe(false)
  })

  it('carries a block inside the frame without changing its size', () => {
    const block = new TextEncoder().encode('{"u":5}')
    const f = decodeFrame(encodeFrame(7, 6, 300, 'S', block))!
    expect(f).toMatchObject({ seq: 7, bytes: 300, intact: true, kind: 'S' })
    expect(new TextDecoder().decode(f.block!)).toBe('{"u":5}')
  })

  it('drops a block that does not fit', () => {
    expect(decodeFrame(encodeFrame(1, 6, 100, 'I', new Uint8Array(150)))).toMatchObject({ kind: 'N', bytes: 100, intact: true })
  })
})

describe('Receiver', () => {
  const frame = (seq: number, size = 1000, fps = 6) => ({ seq, fps, bytes: size, intact: true, kind: 'N' as const, block: null })

  it('counts missed codes, the longest gap and splits runs by sender settings', () => {
    const r = new Receiver(0)
    for (const seq of [10, 11, 13, 14, 18, 19, 20]) r.got(frame(seq), {}, seq * 100)
    r.got(frame(21, 600), {}, 2200)
    const [a, b] = r.segments.map((s) => r.summary(s, 3000))
    expect(a).toMatchObject({ size: 1000, fps: 6, codes: 7, span: 11, longestGap: 3 })
    expect(a.missed).toBeCloseTo(4 / 11)
    expect(b).toMatchObject({ size: 600, codes: 1 })
  })
})
