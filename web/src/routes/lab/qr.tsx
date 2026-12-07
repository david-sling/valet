import { useEffect, useRef, useState } from 'react'
import { createFileRoute } from '@tanstack/react-router'
import { encode } from 'uqr'
import { prepareZXingModule, readBarcodes } from 'zxing-wasm/reader'
import wasmUrl from 'zxing-wasm/reader/zxing_reader.wasm?url'
import { decodeFrame, encodeFrame, type Kind } from '#/lib/qrlink'
import { Receiver, describeDevice, type Summary } from '#/lib/qrlab'
import labCss from '../../lab.css?url'

export const Route = createFileRoute('/lab/qr')({
  head: () => ({
    meta: [{ title: 'Valet · QR link test' }, { name: 'robots', content: 'noindex' }],
    links: [{ rel: 'stylesheet', href: labCss }],
  }),
  component: QrLab,
})

function QrLab() {
  const [started, setStarted] = useState(false)
  if (started) return <TwoWay />
  return (
    <main className="lab lab-pick">
      <h1>QR link test</h1>
      <p>
        Open this page on both devices and start it on each. Each screen shows codes for the other device's camera while
        its own camera reads the other screen, so both directions are measured at once.
      </p>
      <p>Prop the phone so its screen and front camera face the laptop, 20–40 cm away.</p>
      <button className="lab-big" onClick={() => setStarted(true)}>
        Start
        <span>Turns on this device's camera</span>
      </button>
      <p className="lab-note">The camera only decodes codes on this device. No video leaves it.</p>
    </main>
  )
}

function useWakeLock() {
  useEffect(() => {
    if (!('wakeLock' in navigator)) return
    let lock: WakeLockSentinel | null = null
    let gone = false
    const take = () => {
      if (document.visibilityState !== 'visible') return
      navigator.wakeLock.request('screen').then(
        (l) => {
          if (gone) l.release()
          else lock = l
        },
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
  }, [])
}

const SIZES = [100, 200, 300, 400, 600, 800, 1000, 1200, 1400]
const RATES = [2, 4, 6, 8, 10, 12, 15, 20]
const SCAN_WIDTHS = [640, 960, 1280, 1920]
const HISTORY_SECONDS = 40
const ZOOM_WIDTH = 1280
const ZOOM_MARGIN = 0.4
const ZOOM_PATIENCE = 4
const NATIVE_WIDTH = 1920

type Sent = { size: number; fps: number; ecc: string; version: number; modules: number; cssPx: number; devPx: number; seq: number }
type Camera = { label: string; width?: number; height?: number; fps?: number }

type PeerStats = {
  k: string
  d: number
  u: number
  s: number
  l: number
  g: number
  c: number
  a: number
  b: number
  sc: number
  p5: number
  p9: number
  f?: number
  v?: string
  e?: string
  m?: number
  sw: number
}
type PeerInfo = { o: string; scr: string; cam: string; tx: { b: number; f: number; e: string; v: number; m: number; px: number } }
type PeerHist = { k: string; h: number[] }
type Peer = { stats?: PeerStats; info?: PeerInfo; hist?: PeerHist; at?: number; codesSeen: number }

const enc = new TextEncoder()
const dec = new TextDecoder()
const r1 = (n: number) => Math.round(n * 10) / 10
const r2 = (n: number) => Math.round(n * 100) / 100

function cameraText(c: Camera | null) {
  if (!c) return 'no camera'
  const size = c.width && c.height ? ` ${c.width}×${c.height}` : ''
  const fps = c.fps ? ` @${Math.round(c.fps)} fps` : ''
  return `"${c.label || 'camera'}"${size}${fps}`
}

function isPhone() {
  return typeof window !== 'undefined' && window.matchMedia('(pointer: coarse)').matches && Math.min(window.innerWidth, window.innerHeight) < 600
}

function screenText() {
  return `${window.innerWidth}×${window.innerHeight} @${r2(window.devicePixelRatio || 1)}x`
}

function TwoWay() {
  const [size, setSize] = useState(() => (isPhone() ? 300 : 1000))
  const [fps, setFps] = useState(6)
  const [ecc, setEcc] = useState<'L' | 'M'>('L')
  const [scanWidth, setScanWidth] = useState(960)
  const [cameraChoice, setCameraChoice] = useState('user')
  const [cameras, setCameras] = useState<MediaDeviceInfo[]>([])
  const [error, setError] = useState<string | null>(null)
  const [notes, setNotes] = useState('')
  const [copied, setCopied] = useState(false)
  const [, setTick] = useState(0)
  const [runId, setRunId] = useState(0)

  const canvas = useRef<HTMLCanvasElement>(null)
  const video = useRef<HTMLVideoElement>(null)
  const receiver = useRef(new Receiver(performance.now()))
  const peer = useRef<Peer>({ codesSeen: 0 })
  const sent = useRef<Sent | null>(null)
  const camera = useRef<Camera | null>(null)
  const startedAt = useRef(Date.now())
  useWakeLock()

  useEffect(() => {
    prepareZXingModule({ overrides: { locateFile: (path: string, prefix: string) => (path.endsWith('.wasm') ? wasmUrl : prefix + path) } })
  }, [])

  useEffect(() => {
    receiver.current = new Receiver(performance.now())
    peer.current = { codesSeen: 0 }
    startedAt.current = Date.now()
  }, [runId])

  const statsBlock = (): Uint8Array | undefined => {
    const r = receiver.current
    const seg = r.current()
    if (!seg) return undefined
    const s = r.summary(seg, performance.now())
    const scans = r.scans()
    const block: PeerStats = {
      k: `${s.size}x${s.fps}`,
      d: r1(s.seconds),
      u: s.codes,
      s: s.span,
      l: Math.round(s.missed * 1000),
      g: s.longestGap,
      c: s.corrupt,
      a: r2(s.avg),
      b: r2(s.best),
      sc: scans.perSec,
      p5: Math.round(scans.p50),
      p9: Math.round(scans.p95),
      f: r.firstCodeAt === undefined ? undefined : r1((r.firstCodeAt - r.startedAt) / 1000),
      v: s.version,
      e: s.ecc,
      m: s.modulePx === undefined ? undefined : r1(s.modulePx),
      sw: scanWidth,
    }
    return enc.encode(JSON.stringify(block))
  }

  const histBlock = (): Uint8Array | undefined => {
    const r = receiver.current
    const seg = r.current()
    if (!seg) return undefined
    const s = r.summary(seg, performance.now())
    const h: PeerHist = { k: `${s.size}x${s.fps}`, h: s.series.slice(-HISTORY_SECONDS).map((x) => Math.round(x * 10)) }
    return enc.encode(JSON.stringify(h))
  }

  const infoBlock = (): Uint8Array | undefined => {
    const tx = sent.current
    if (!tx) return undefined
    const info: PeerInfo = {
      o: describeDevice(navigator.userAgent),
      scr: screenText(),
      cam: cameraText(camera.current).slice(0, 60),
      tx: { b: tx.size, f: tx.fps, e: tx.ecc, v: tx.version, m: tx.modules, px: r1(tx.cssPx) },
    }
    return enc.encode(JSON.stringify(info))
  }

  const blocks = useRef({ statsBlock, histBlock, infoBlock })
  blocks.current = { statsBlock, histBlock, infoBlock }

  useEffect(() => {
    const el = canvas.current
    if (!el) return
    const ctx = el.getContext('2d')!
    let seq = sent.current?.seq ?? 0
    const draw = () => {
      const turn = seq % 5
      const kind: Kind = turn === 0 ? 'I' : turn === 2 ? 'H' : 'S'
      const b = blocks.current
      const block = kind === 'I' ? b.infoBlock() : kind === 'H' ? b.histBlock() : b.statsBlock()
      const qr = encode(encodeFrame(seq, fps, size, kind, block), { ecc, border: 0 })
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
      const shown = el.getBoundingClientRect().width
      sent.current = { size, fps, ecc, version: qr.version, modules: qr.size, cssPx: shown / total, devPx: px, seq }
      seq++
    }
    draw()
    const t = setInterval(draw, 1000 / fps)
    return () => clearInterval(t)
  }, [size, fps, ecc])

  useEffect(() => {
    let stream: MediaStream | null = null
    let stopped = false
    const which = cameraChoice === 'user' || cameraChoice === 'environment' ? { facingMode: cameraChoice } : { deviceId: { exact: cameraChoice } }
    if (!navigator.mediaDevices) {
      setError('This browser gives this page no camera. Open it in Safari or Chrome over https.')
      return
    }
    navigator.mediaDevices
      .getUserMedia({ video: { width: { ideal: 1920 }, height: { ideal: 1080 }, frameRate: { ideal: 30 }, ...which }, audio: false })
      .then(async (s) => {
        if (stopped) return s.getTracks().forEach((t) => t.stop())
        stream = s
        setError(null)
        const track = s.getVideoTracks()[0]
        const st = track.getSettings()
        camera.current = { label: track.label, width: st.width, height: st.height, fps: st.frameRate }
        if (receiver.current.firstCodeAt === undefined) receiver.current.startedAt = performance.now()
        const el = video.current!
        el.srcObject = s
        await el.play().catch(() => undefined)
        const all = await navigator.mediaDevices.enumerateDevices()
        setCameras(all.filter((d) => d.kind === 'videoinput'))
      })
      .catch((e: Error) =>
        setError(e.name === 'NotAllowedError' ? 'Camera access is blocked. Allow it for this site in the browser settings, then reload.' : `${e.name}: ${e.message}`),
      )
    return () => {
      stopped = true
      stream?.getTracks().forEach((t) => t.stop())
    }
  }, [cameraChoice])

  useEffect(() => {
    const el = video.current
    if (!el) return
    const work = document.createElement('canvas')
    const ctx = work.getContext('2d', { willReadFrequently: true })!
    let stopped = false
    const next = (fn: () => void) => {
      if ('requestVideoFrameCallback' in el) el.requestVideoFrameCallback(() => fn())
      else setTimeout(fn, 16)
    }
    let roi: { x: number; y: number; w: number; h: number } | null = null
    let misses = 0
    let searches = 0
    const scan = async () => {
      if (stopped) return
      if (el.readyState >= 2 && el.videoWidth) {
        const vw = el.videoWidth
        const vh = el.videoHeight
        const src = roi ?? { x: 0, y: 0, w: vw, h: vh }
        const sharp = !roi && searches++ % 2 === 1
        const scale = Math.min(1, (roi ? ZOOM_WIDTH : sharp ? NATIVE_WIDTH : scanWidth) / src.w)
        const w = Math.round(src.w * scale)
        const h = Math.round(src.h * scale)
        if (work.width !== w || work.height !== h) {
          work.width = w
          work.height = h
        }
        ctx.drawImage(el, src.x, src.y, src.w, src.h, 0, 0, w, h)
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
          const r = receiver.current
          r.scanned(now - t0, now, roi !== null)
          let hitSeen = false
          for (const hit of found) {
            const f = decodeFrame(hit.text)
            if (!f) continue
            hitSeen = true
            const corners = [hit.position.topLeft, hit.position.topRight, hit.position.bottomRight, hit.position.bottomLeft].map((c) => ({
              x: src.x + c.x / scale,
              y: src.y + c.y / scale,
            }))
            const side = Math.hypot(corners[1].x - corners[0].x, corners[1].y - corners[0].y)
            const modules = hit.version ? 17 + 4 * Number(hit.version) : 0
            r.got(f, { version: hit.version, ecc: hit.ecLevel, modulePx: modules ? side / modules : undefined }, now)
            if (f.intact && f.block) readBlock(f.kind, f.block, peer.current)
            const xs = corners.map((c) => c.x)
            const ys = corners.map((c) => c.y)
            const bw = Math.max(...xs) - Math.min(...xs)
            const bh = Math.max(...ys) - Math.min(...ys)
            const x = Math.max(0, Math.min(...xs) - bw * ZOOM_MARGIN)
            const y = Math.max(0, Math.min(...ys) - bh * ZOOM_MARGIN)
            const zw = Math.min(vw - x, bw * (1 + 2 * ZOOM_MARGIN))
            const zh = Math.min(vh - y, bh * (1 + 2 * ZOOM_MARGIN))
            roi = zw * zh < vw * vh * 0.6 ? { x, y, w: zw, h: zh } : null
          }
          if (hitSeen) misses = 0
          else if (roi && ++misses >= ZOOM_PATIENCE) roi = null
        } catch {}
      }
      next(scan)
    }
    next(scan)
    const tick = setInterval(() => setTick((t) => t + 1), 250)
    return () => {
      stopped = true
      clearInterval(tick)
    }
  }, [scanWidth])

  const now = performance.now()
  const r = receiver.current
  const p = peer.current
  const inRate = r.rateNow(now)
  const seg = r.current()
  const peerLive = p.at !== undefined && now - p.at < 3000
  const offered = (size * fps) / 1024

  const report = () =>
    buildReport({
      r,
      p,
      now: performance.now(),
      notes,
      sent: sent.current,
      camera: camera.current,
      scanWidth,
      startedAt: startedAt.current,
    })

  const copy = () => {
    navigator.clipboard?.writeText(report()).then(
      () => {
        setCopied(true)
        setTimeout(() => setCopied(false), 1500)
      },
      () => undefined,
    )
  }

  return (
    <main className="lab lab-duo">
      <div className="lab-qr-wrap">
        <canvas ref={canvas} className="lab-qr" />
      </div>
      <div className="lab-panel">
        {error ? <p className="lab-error">{error}</p> : null}
        <div className="lab-dirs">
          <div>
            <span className="lab-dir">Reading here</span>
            <span>
              <strong>{inRate.toFixed(2)}</strong> KB/s
            </span>
            <span className="lab-sub">{seg ? `${seg.size} B × ${seg.fps}/s · ${seg.seqs.size} codes` : 'no code seen yet'}</span>
          </div>
          <div>
            <span className="lab-dir">Other side reading</span>
            <span>
              <strong>{p.stats ? p.stats.a.toFixed(2) : '–'}</strong> KB/s avg
            </span>
            <span className="lab-sub">
              {p.stats ? `${(p.stats.l / 10).toFixed(1)}% missed · ${p.stats.u} codes` : 'nothing heard back yet'}
              {p.at !== undefined && !peerLive ? ' · lost sight' : ''}
            </span>
          </div>
        </div>
        <video ref={video} className="lab-video" playsInline muted />
        <details className="lab-settings">
          <summary>
            Settings · showing {size} B × {fps}/s ({offered.toFixed(1)} KB/s)
          </summary>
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
              {RATES.map((x) => (
                <option key={x}>{x}</option>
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
          <label>
            Camera
            <select value={cameraChoice} onChange={(e) => setCameraChoice(e.target.value)}>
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
          <span className="lab-meta">
            QR version {sent.current?.version ?? '–'} · {sent.current?.modules ?? '–'} modules · {sent.current ? r1(sent.current.cssPx) : '–'} px each
          </span>
        </details>
        <textarea
          className="lab-notes"
          placeholder="Notes for the report: distance, lighting, which phone and laptop"
          value={notes}
          onChange={(e) => setNotes(e.target.value)}
          rows={2}
        />
        <div className="lab-actions">
          <button className="lab-copy" onClick={copy}>
            {copied ? 'Copied' : 'Copy report'}
          </button>
          <button className="lab-reset" onClick={() => setRunId((n) => n + 1)}>
            Reset
          </button>
        </div>
      </div>
    </main>
  )
}

function readBlock(kind: Kind, block: Uint8Array, peer: Peer) {
  try {
    const data = JSON.parse(dec.decode(block))
    if (kind === 'S') peer.stats = data
    else if (kind === 'I') peer.info = data
    else if (kind === 'H') peer.hist = data
    peer.at = performance.now()
    peer.codesSeen++
  } catch {}
}

type ReportInput = {
  r: Receiver
  p: Peer
  now: number
  notes: string
  sent: Sent | null
  camera: Camera | null
  scanWidth: number
  startedAt: number
}

function pct(x: number) {
  return `${(x * 100).toFixed(1)}%`
}

function series(xs: number[]) {
  return xs.length ? xs.map((x) => x.toFixed(1)).join(' ') : '(under a second)'
}

function segmentLines(s: Summary) {
  const qr = [s.ecc ? `ECC ${s.ecc}` : null, s.version ? `QR v${s.version} (${17 + 4 * Number(s.version)} modules)` : null].filter(Boolean).join(', ')
  return [
    `  ${s.size} B × ${s.fps}/s${qr ? `, ${qr}` : ''}, offered ${((s.size * s.fps) / 1024).toFixed(2)} KB/s`,
    `    ${s.seconds.toFixed(1)} s · ${s.codes} of ${s.span} codes (${pct(s.missed)} missed) · longest gap ${s.longestGap} · ${s.corrupt} corrupt`,
    `    avg ${s.avg.toFixed(2)} KB/s · best ${s.best ? `${s.best.toFixed(2)} KB/s over 5 s` : 'n/a (run under 5 s)'}${s.modulePx ? ` · ${s.modulePx.toFixed(1)} camera px per module` : ''}`,
    `    KB/s each second: ${series(s.series)}`,
  ]
}

function buildReport({ r, p, now, notes, sent, camera, scanWidth, startedAt }: ReportInput) {
  const scans = r.scans()
  const ran = Math.round((Date.now() - startedAt) / 1000)
  const lines = [
    'Valet QR link test · two-way report',
    `${new Date().toLocaleString()} · this page open ${Math.floor(ran / 60)}m ${ran % 60}s`,
  ]
  if (notes.trim()) lines.push(`Notes: ${notes.trim()}`)
  lines.push(
    '',
    'Devices',
    `  This device: ${describeDevice(navigator.userAgent)} · screen ${screenText()} · camera ${cameraText(camera)} · scan width ${scanWidth}`,
    `    ${navigator.userAgent}`,
    p.info
      ? `  Other device: ${p.info.o} · screen ${p.info.scr} · camera ${p.info.cam} · scan width ${p.stats?.sw ?? '?'}`
      : '  Other device: not heard from yet',
  )
  if (p.at !== undefined) lines.push(`    last heard ${((now - p.at) / 1000).toFixed(1)} s ago`)

  lines.push('', 'Other device → this device (read here)')
  if (!r.segments.length) lines.push('  No codes read yet.')
  for (const seg of r.segments) lines.push(...segmentLines(r.summary(seg, now)))
  lines.push(
    `  Scanning: ${scans.perSec}/s · ${scans.p50.toFixed(0)} ms median · ${scans.p95.toFixed(0)} ms p95 · ${pct(scans.zoomed)} zoomed in on the code · ${r.corrupt} corrupt in total`,
    `  First code read ${r.firstCodeAt === undefined ? 'never' : `${((r.firstCodeAt - r.startedAt) / 1000).toFixed(1)} s after the camera started`}`,
  )

  lines.push('', 'This device → other device (as the other device reports it, current settings only)')
  const st = p.stats
  if (!st) lines.push('  Nothing heard back yet: the other device has not read codes from this screen and shown its own.')
  else {
    const [b, f] = st.k.split('x').map(Number)
    const qr = [st.e ? `ECC ${st.e}` : null, st.v ? `QR v${st.v}` : null].filter(Boolean).join(', ')
    lines.push(
      `  ${b} B × ${f}/s${qr ? `, ${qr}` : ''}, offered ${((b * f) / 1024).toFixed(2)} KB/s`,
      `    ${st.d.toFixed(1)} s · ${st.u} of ${st.s} codes (${(st.l / 10).toFixed(1)}% missed) · longest gap ${st.g} · ${st.c} corrupt`,
      `    avg ${st.a.toFixed(2)} KB/s · best ${st.b ? `${st.b.toFixed(2)} KB/s over 5 s` : 'n/a (run under 5 s)'}${st.m ? ` · ${st.m} camera px per module` : ''}`,
    )
    if (p.hist && p.hist.k === st.k) lines.push(`    KB/s each second (last ${p.hist.h.length}): ${series(p.hist.h.map((x) => x / 10))}`)
    lines.push(`  Scanning there: ${st.sc}/s · ${st.p5} ms median · ${st.p9} ms p95${st.f !== undefined ? ` · first code ${st.f} s after its camera started` : ''}`)
  }

  if (sent) {
    lines.push(
      '',
      'Shown on this screen now',
      `  ${sent.size} B × ${sent.fps}/s, ECC ${sent.ecc}, QR v${sent.version} (${sent.modules} modules), ${sent.cssPx.toFixed(1)} px per module (${sent.devPx} device px), code #${sent.seq}`,
    )
  }
  return lines.join('\n')
}
