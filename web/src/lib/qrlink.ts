const B45 = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:'

export function base45Encode(bytes: Uint8Array): string {
  let out = ''
  for (let i = 0; i < bytes.length; i += 2) {
    if (i + 1 < bytes.length) {
      let x = bytes[i] * 256 + bytes[i + 1]
      const c = x % 45
      x = (x - c) / 45
      const d = x % 45
      out += B45[c] + B45[d] + B45[(x - d) / 45]
    } else {
      const x = bytes[i]
      out += B45[x % 45] + B45[Math.floor(x / 45)]
    }
  }
  return out
}

export function base45Decode(text: string): Uint8Array | null {
  const out = new Uint8Array(Math.floor(text.length / 3) * 2 + (text.length % 3 === 2 ? 1 : 0))
  if (text.length % 3 === 1) return null
  let o = 0
  for (let i = 0; i < text.length; i += 3) {
    const c = B45.indexOf(text[i])
    const d = B45.indexOf(text[i + 1])
    if (c < 0 || d < 0) return null
    if (i + 2 < text.length) {
      const e = B45.indexOf(text[i + 2])
      if (e < 0) return null
      const x = c + d * 45 + e * 2025
      if (x > 0xffff) return null
      out[o++] = x >> 8
      out[o++] = x & 0xff
    } else {
      const x = c + d * 45
      if (x > 0xff) return null
      out[o++] = x
    }
  }
  return out
}

export function payloadFor(seq: number, size: number): Uint8Array {
  let s = (seq * 2654435761) >>> 0
  const out = new Uint8Array(size)
  for (let i = 0; i < size; i++) {
    s = (s + 0x6d2b79f5) >>> 0
    let t = s
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    out[i] = (t ^ (t >>> 14)) & 0xff
  }
  return out
}

const HEADER = 11

export function encodeFrame(seq: number, fps: number, size: number): string {
  return `V${String(fps).padStart(2, '0')}${String(seq).padStart(8, '0')}${base45Encode(payloadFor(seq, size))}`
}

export type Frame = { seq: number; fps: number; bytes: number; intact: boolean }

export function decodeFrame(text: string): Frame | null {
  if (text.length < HEADER || text[0] !== 'V' || !/^\d{10}$/.test(text.slice(1, HEADER))) return null
  const fps = Number(text.slice(1, 3))
  const seq = Number(text.slice(3, HEADER))
  const data = base45Decode(text.slice(HEADER))
  if (!data) return { seq, fps, bytes: 0, intact: false }
  const want = payloadFor(seq, data.length)
  const intact = data.every((b, i) => b === want[i])
  return { seq, fps, bytes: data.length, intact }
}
