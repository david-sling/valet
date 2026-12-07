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
  if (text.length % 3 === 1) return null
  const out = new Uint8Array(Math.floor(text.length / 3) * 2 + (text.length % 3 === 2 ? 1 : 0))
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

export type Kind = 'N' | 'S' | 'I' | 'H'

const HEADER = /^W(\d{2})(\d{8})([NSIH])(\d{3})/
const pad = (n: number, w: number) => String(n).padStart(w, '0')

export function encodeFrame(seq: number, fps: number, size: number, kind: Kind = 'N', block?: Uint8Array): string {
  const b = block && block.length <= size && block.length < 1000 ? block : undefined
  const len = b?.length ?? 0
  const body = new Uint8Array(size)
  if (b) body.set(b)
  body.set(payloadFor(seq, size - len), len)
  return `W${pad(fps, 2)}${pad(seq, 8)}${b ? kind : 'N'}${pad(len, 3)}${base45Encode(body)}`
}

export type Frame = { seq: number; fps: number; bytes: number; intact: boolean; kind: Kind; block: Uint8Array | null }

export function decodeFrame(text: string): Frame | null {
  const m = HEADER.exec(text)
  if (!m) return null
  const fps = Number(m[1])
  const seq = Number(m[2])
  const kind = m[3] as Kind
  const len = Number(m[4])
  const body = base45Decode(text.slice(m[0].length))
  if (!body || body.length < len) return { seq, fps, bytes: 0, intact: false, kind, block: null }
  const want = payloadFor(seq, body.length - len)
  const intact = want.every((b, i) => b === body[len + i])
  return { seq, fps, bytes: body.length, intact, kind, block: kind === 'N' ? null : body.slice(0, len) }
}
