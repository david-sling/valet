import { useEffect, useRef, useState } from 'react'
import { createFileRoute } from '@tanstack/react-router'
import { encode } from 'uqr'
import { prepareZXingModule, readBarcodes } from 'zxing-wasm/reader'
import wasmUrl from 'zxing-wasm/reader/zxing_reader.wasm?url'
import { decodeFrame, encodeFrame } from '#/lib/qrlink'
import labCss from '../../lab.css?url'

export const Route = createFileRoute('/lab/qr')({
  head: () => ({
    meta: [{ title: 'Valet · QR link test' }, { name: 'robots', content: 'noindex' }],
    links: [{ rel: 'stylesheet', href: labCss }],
  }),
  component: QrLab,
})

type Role = 'show' | 'read'

function QrLab() {
  const [role, setRole] = useState<Role | null>(null)
  if (role === 'show') return <Sender onBack={() => setRole(null)} />
  if (role === 'read') return <Reader onBack={() => setRole(null)} />
  return (
    <main className="lab lab-pick">
      <h1>QR link test</h1>
      <p>Measures how fast data moves from one screen to another device's camera. Open this page on both devices and give each one a role.</p>
      <button className="lab-big" onClick={() => setRole('show')}>
        Show codes
        <span>This screen faces the other device's camera</span>
      </button>
      <button className="lab-big" onClick={() => setRole('read')}>
        Read codes
        <span>This camera points at the other screen</span>
      </button>
      <p className="lab-note">The camera only decodes codes on this device. No video leaves it.</p>
    </main>
  )
}

function useWakeLock(on: boolean) {
  useEffect(() => {
    if (!on || !('wakeLock' in navigator)) return
    let lock: WakeLockSentinel | null = null
    let gone = false
    const take = () => {
      if (document.visibilityState !== 'visible') return
      navigator.wakeLock.request('screen').then(
        (l) => (gone ? l.release() : (lock = l)),
        () => undefined,
      )
    }
    take()
    document.addEventListener('visibilitychange', take)
    return () => {
      gone = true
      document.removeEventListener('visibilitychange', take)
      lock?.release()
    }
  }, [on])
}

const SIZES = [100, 200, 300, 400, 600, 800, 1000, 1400]
const RATES = [2, 4, 6, 8, 10, 12, 15, 20]

function Sender({ onBack }: { onBack: () => void }) {
  const [size, setSize] = useState(300)
  const [fps, setFps] = useState(6)
  const [ecc, setEcc] = useState<'L' | 'M'>('L')
  const [controls, setControls] = useState(true)
  const [info, setInfo] = useState({ version: 0, modules: 0, seq: 0 })
  const canvas = useRef<HTMLCanvasElement>(null)
  useWakeLock(true)

  useEffect(() => {
    const el = canvas.current
    if (!el) return
    const ctx = el.getContext('2d')!
    let seq = 0
    const draw = () => {
      const qr = encode(encodeFrame(seq, fps, size), { ecc, border: 0 })
      const quiet = 3
      const total = qr.size + quiet * 2
      const dpr = window.devicePixelRatio || 1
      const box = el.getBoundingClientRect()
      const px = Math.max(1, Math.floor((Math.min(box.width, box.height) * dpr) / total))
      const side = px * total
      if (el.width !== side) {
        el.width = side
        el.height = side
      }
      ctx.fillStyle = '#fff'
      ctx.fillRect(0, 0, side, side)
      ctx.fillStyle = '#000'
      for (let y = 0; y < qr.size; y++)
        for (let x = 0; x < qr.size; x++) if (qr.data[y][x]) ctx.fillRect((x + quiet) * px, (y + quiet) * px, px, px)
      setInfo({ version: qr.version, modules: qr.size, seq })
      seq++
    }
    draw()
    const t = setInterval(draw, 1000 / fps)
    return () => clearInterval(t)
  }, [size, fps, ecc])

  return (
    <main className="lab lab-show" onClick={() => setControls((c) => !c)}>
      <div className="lab-qr-wrap">
        <canvas ref={canvas} className="lab-qr" />
      </div>
      {controls ? (
        <div className="lab-bar" onClick={(e) => e.stopPropagation()}>
          <button className="lab-link" onClick={onBack}>
            ← Back
          </button>
          <label>
            Bytes per code
            <select value={size} onChange={(e) => setSize(Number(e.target.value))}>
              {SIZES.map((s) => (
                <option key={s}>{s}</option>
              ))}
            </select>
          </label>
          <label>
            Codes per second
            <select value={fps} onChange={(e) => setFps(Number(e.target.value))}>
              {RATES.map((r) => (
                <option key={r}>{r}</option>
              ))}
            </select>
          </label>
          <label>
            Error correction
            <select value={ecc} onChange={(e) => setEcc(e.target.value as 'L' | 'M')}>
              <option>L</option>
              <option>M</option>
            </select>
          </label>
          <span className="lab-meta">
            Version {info.version} · {info.modules}×{info.modules} · sending {((size * fps) / 1024).toFixed(1)} KB/s · #{info.seq}
          </span>
          <span className="lab-meta">Tap the code to hide these controls.</span>
        </div>
      ) : null}
    </main>
  )
}

type Stats = {
  rate: number
  loss: number
  decoded: number
  bad: number
  scanMs: number
  scansPerSec: number
  bytes: number
  sentFps: number
  best: number
}

const WINDOW_MS = 5000
const SCAN_WIDTHS = [640, 960, 1280, 1920]

function Reader({ onBack }: { onBack: () => void }) {
  const video = useRef<HTMLVideoElement>(null)
  const [cameras, setCameras] = useState<MediaDeviceInfo[]>([])
  const [camera, setCamera] = useState<string>('user')
  const [scanWidth, setScanWidth] = useState(960)
  const [error, setError] = useState<string | null>(null)
  const [stats, setStats] = useState<Stats | null>(null)
  const [copied, setCopied] = useState(false)
  useWakeLock(true)

  useEffect(() => {
    prepareZXingModule({ overrides: { locateFile: (path, prefix) => (path.endsWith('.wasm') ? wasmUrl : prefix + path) } })
  }, [])

  useEffect(() => {
    let stream: MediaStream | null = null
    let stopped = false
    const video_ = { width: { ideal: 1920 }, height: { ideal: 1080 }, frameRate: { ideal: 30 } }
    const which = camera === 'user' || camera === 'environment' ? { facingMode: camera } : { deviceId: { exact: camera } }
    navigator.mediaDevices
      ?.getUserMedia({ video: { ...video_, ...which }, audio: false })
      .then(async (s) => {
        if (stopped) return s.getTracks().forEach((t) => t.stop())
        stream = s
        setError(null)
        const el = video.current!
        el.srcObject = s
        await el.play().catch(() => undefined)
        const all = await navigator.mediaDevices.enumerateDevices()
        setCameras(all.filter((d) => d.kind === 'videoinput'))
      })
      .catch((e: Error) =>
        setError(e.name === 'NotAllowedError' ? 'Camera access is blocked. Allow it for this site in the browser settings, then reload.' : `${e.name}: ${e.message}`),
      )
    if (!navigator.mediaDevices) setError('This browser gives this page no camera. Open it in Safari or Chrome over https.')
    return () => {
      stopped = true
      stream?.getTracks().forEach((t) => t.stop())
    }
  }, [camera])

  useEffect(() => {
    const el = video.current
    if (!el) return
    const work = document.createElement('canvas')
    const ctx = work.getContext('2d', { willReadFrequently: true })!
    const seen = new Map<number, { at: number; bytes: number }>()
    let decoded = 0
    let bad = 0
    let scans: number[] = []
    let scanMs = 0
    let lastBytes = 0
    let sentFps = 0
    let best = 0
    let stopped = false

    const next = (fn: () => void) => {
      if ('requestVideoFrameCallback' in el) el.requestVideoFrameCallback(() => fn())
      else setTimeout(fn, 16)
    }

    const scan = async () => {
      if (stopped) return
      if (el.readyState >= 2 && el.videoWidth) {
        const w = Math.min(scanWidth, el.videoWidth)
        const h = Math.round((el.videoHeight * w) / el.videoWidth)
        if (work.width !== w || work.height !== h) {
          work.width = w
          work.height = h
        }
        ctx.drawImage(el, 0, 0, w, h)
        const t0 = performance.now()
        try {
          const found = await readBarcodes(ctx.getImageData(0, 0, w, h), {
            formats: ['QRCode'],
            tryHarder: true,
            tryRotate: false,
            tryInvert: false,
            maxNumberOfSymbols: 1,
          })
          const now = performance.now()
          scanMs = scanMs ? scanMs * 0.8 + (now - t0) * 0.2 : now - t0
          scans.push(now)
          for (const r of found) {
            const f = decodeFrame(r.text)
            if (!f) continue
            if (!f.intact) bad++
            else if (!seen.has(f.seq)) {
              seen.set(f.seq, { at: now, bytes: f.bytes })
              decoded++
              lastBytes = f.bytes
              sentFps = f.fps
            }
          }
        } catch {}
      }
      next(scan)
    }
    next(scan)

    const tick = setInterval(() => {
      const now = performance.now()
      scans = scans.filter((t) => now - t < 1000)
      let bytes = 0
      let lo = Infinity
      let hi = -Infinity
      let n = 0
      for (const [seq, v] of seen) {
        if (now - v.at > WINDOW_MS) {
          seen.delete(seq)
          continue
        }
        bytes += v.bytes
        lo = Math.min(lo, seq)
        hi = Math.max(hi, seq)
        n++
      }
      const rate = bytes / (WINDOW_MS / 1000) / 1024
      best = Math.max(best, rate)
      const loss = n > 1 ? 1 - n / (hi - lo + 1) : 0
      setStats({ rate, loss, decoded, bad, scanMs, scansPerSec: scans.length, bytes: lastBytes, sentFps, best })
    }, 250)

    return () => {
      stopped = true
      clearInterval(tick)
    }
  }, [scanWidth])

  const summary = stats
    ? [
        `QR link test · ${navigator.userAgent}`,
        `camera ${cameras.find((c) => c.deviceId === camera)?.label || camera}, scan width ${scanWidth}`,
        `sender ${stats.bytes} B × ${stats.sentFps}/s`,
        `received ${stats.rate.toFixed(2)} KB/s (best ${stats.best.toFixed(2)}), loss ${(stats.loss * 100).toFixed(0)}%`,
        `scans ${stats.scansPerSec}/s at ${stats.scanMs.toFixed(0)} ms, frames ${stats.decoded}, corrupt ${stats.bad}`,
      ].join('\n')
    : ''

  const copy = () => {
    navigator.clipboard?.writeText(summary).then(
      () => {
        setCopied(true)
        setTimeout(() => setCopied(false), 1500)
      },
      () => undefined,
    )
  }

  return (
    <main className="lab lab-read">
      <video ref={video} className="lab-video" playsInline muted />
      <div className="lab-panel">
        <button className="lab-link" onClick={onBack}>
          ← Back
        </button>
        {error ? <p className="lab-error">{error}</p> : null}
        <div className="lab-rate">
          <strong>{stats ? stats.rate.toFixed(2) : '–'}</strong> KB/s
        </div>
        <dl className="lab-stats">
          <dt>Best</dt>
          <dd>{stats ? `${stats.best.toFixed(2)} KB/s` : '–'}</dd>
          <dt>Missed codes</dt>
          <dd>{stats ? `${(stats.loss * 100).toFixed(0)}%` : '–'}</dd>
          <dt>Sender</dt>
          <dd>{stats?.bytes ? `${stats.bytes} B × ${stats.sentFps}/s` : 'no code seen yet'}</dd>
          <dt>Scans</dt>
          <dd>{stats ? `${stats.scansPerSec}/s · ${stats.scanMs.toFixed(0)} ms each` : '–'}</dd>
          <dt>Codes read</dt>
          <dd>{stats ? `${stats.decoded}${stats.bad ? ` · ${stats.bad} corrupt` : ''}` : '–'}</dd>
        </dl>
        <label>
          Camera
          <select value={camera} onChange={(e) => setCamera(e.target.value)}>
            <option value="user">Front</option>
            <option value="environment">Back</option>
            {cameras.map((c, i) => (
              <option key={c.deviceId || i} value={c.deviceId}>
                {c.label || `Camera ${i + 1}`}
              </option>
            ))}
          </select>
        </label>
        <label>
          Scan width
          <select value={scanWidth} onChange={(e) => setScanWidth(Number(e.target.value))}>
            {SCAN_WIDTHS.map((w) => (
              <option key={w}>{w}</option>
            ))}
          </select>
        </label>
        <button className="lab-copy" onClick={copy} disabled={!stats}>
          {copied ? 'Copied' : 'Copy results'}
        </button>
      </div>
    </main>
  )
}
