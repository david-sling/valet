import { describe, expect, it } from 'vitest'
import { base45Decode, base45Encode, decodeFrame, encodeFrame } from './qrlink'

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
    expect(decodeFrame(text)).toEqual({ seq: 42, fps: 8, bytes: 300, intact: true })
    const flipped = text.slice(0, -3) + (text.endsWith('000') ? '111' : '000')
    expect(decodeFrame(flipped)?.intact).toBe(false)
  })
})
