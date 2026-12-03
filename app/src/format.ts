import type { Kind, Need, Risk } from '@valet/protocol'

export const KINDS: Kind[] = ['Run level', 'Files', 'Programs', 'Network', 'Environment', 'Processes', 'Admin rights']
export const RISK_WORD: Record<Risk, string> = { low: 'Low', medium: 'Medium', high: 'High', critical: 'Critical' }
export const SESSION_MINUTES = 60

// What the app calls the person's computer and the check it runs before allowing anything risky
export const WINDOWS = typeof navigator !== 'undefined' && /Windows/i.test(navigator.userAgent)
export const PLATFORM = WINDOWS
  ? { verify: 'Windows Hello', machine: 'this PC', os: 'Windows' }
  : { verify: 'Touch ID', machine: 'this Mac', os: 'macOS' }

export const VERB: Record<string, string> = {
  run_command: 'run a command',
  read_file: 'read a file',
  write_file: 'change a file',
  list_dir: 'list a folder',
  tail_log: 'read a log',
  list_processes: 'list your running programs',
  start_job: 'run a command in the background',
  stop_job: 'stop a background job',
}

export const clock = (t: number) =>
  new Date(t).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', second: '2-digit' })
export const hhmm = (t: number) => new Date(t).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' })

const sameDay = (a: Date, b: Date) => a.toDateString() === b.toDateString()
export function day(t: number) {
  const d = new Date(t)
  const label = sameDay(d, new Date())
    ? 'Today'
    : sameDay(d, new Date(Date.now() - 86_400_000))
      ? 'Yesterday'
      : d.toLocaleDateString('en-GB', { day: 'numeric', month: 'short' })
  return `${label}, ${hhmm(t)}`
}
export const RUN_AS_YOU_RISK =
  `Commands run as you, outside the sandbox: each can read and change any of your files, use the internet and install software, whatever else is switched off. You confirm each one with ${PLATFORM.verify}.`

export function took(ms: number, whole = false) {
  if (ms < 1000 && !whole) return `${ms} ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 && !whole ? 1 : 0)} s`
  const s = Math.floor(ms / 1000)
  return `${Math.floor(s / 60)} min ${String(s % 60).padStart(2, '0')} s`
}

export const minutes = (ms: number) => `${Math.max(1, Math.round(ms / 60_000))} min`

const VERBS: Record<string, string> = {
  read: 'Read',
  write: 'Change',
  run: 'Run',
  connect: 'Connect to',
  list: 'See',
  signal: 'Stop',
  elevate: 'Use admin rights for',
}

// A permission as a short sentence: "Read config.json", "Run log". `code` marks the literal name, set in mono.
export function describe(g: Need): { verb: string; obj: string; code: boolean } {
  if (g.kind === 'Run level') return { verb: 'Ask to run commands', obj: 'outside the sandbox, as you', code: false }
  if (g.kind === 'Admin rights' && g.access === 'as administrator')
    return { verb: 'Run', obj: 'as administrator, outside the sandbox', code: false }
  const verb = VERBS[g.access] ?? g.access
  const base = (p: string) => p.split('/').filter(Boolean).pop() ?? p
  if (g.scope === '*' || g.scope === '~/**') {
    const any: Record<Kind, string> = {
      Files: 'any of your files',
      Programs: 'any program',
      Network: 'any server',
      Environment: 'your environment variables',
      Processes: 'your running programs',
      'Admin rights': 'anything',
      'Run level': 'outside the sandbox',
    }
    return { verb, obj: any[g.kind], code: false }
  }
  if (g.kind === 'Processes') return { verb, obj: 'your running programs', code: false }
  if (g.kind === 'Network') return { verb, obj: g.scope.replace(/:443$/, ''), code: true }
  if (g.scope.endsWith('/**')) {
    const parts = g.scope.slice(0, -3).split('/').filter(Boolean)
    return { verb: `${verb} anything in`, obj: `${parts.slice(-2).join('/')}/`, code: true }
  }
  return { verb, obj: base(g.scope), code: true }
}
