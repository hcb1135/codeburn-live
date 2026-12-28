import { execFileSync } from 'node:child_process'
import { cpSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const nativeDir = resolve(here, '..')
const repoRoot = resolve(nativeDir, '..')

function readCargoVersion() {
  const toml = readFileSync(join(nativeDir, 'Cargo.toml'), 'utf8')
  const m = toml.match(/^version\s*=\s*"([^"]+)"/m)
  if (!m) throw new Error('Cannot read version from native-widget/Cargo.toml')
  return m[1]
}

function findMakensis() {
  const localAppData = process.env.LOCALAPPDATA || ''
  const cacheRoot = join(localAppData, 'electron-builder', 'Cache')
  if (existsSync(cacheRoot)) {
    for (const d of readdirSync(cacheRoot)) {
      if (!d.startsWith('nsis-')) continue
      const sub = join(cacheRoot, d)
      for (const inner of readdirSync(sub)) {
        const candidate = join(sub, inner, 'makensis.exe')
        if (existsSync(candidate)) return candidate
      }
    }
  }
  for (const p of [
    'C:\\Program Files (x86)\\NSIS\\makensis.exe',
    'C:\\Program Files\\NSIS\\makensis.exe',
  ]) {
    if (existsSync(p)) return p
  }
  throw new Error('makensis.exe not found')
}

function readExeProductVersion(exePath) {
  if (process.platform !== 'win32') return ''
  try {
    const escaped = exePath.replace(/'/g, "''")
    return execFileSync(
      'powershell.exe',
      [
        '-NoProfile',
        '-NonInteractive',
        '-Command',
        `(Get-Item -LiteralPath '${escaped}').VersionInfo.ProductVersion`,
      ],
      { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] },
    ).trim()
  } catch {
    return ''
  }
}

function readPeImports(exePath) {
  const pe = readFileSync(exePath)
  const peOff = pe.readUInt32LE(0x3c)
  const magic = pe.readUInt16LE(peOff + 24)
  const ddOff = peOff + 24 + (magic === 0x20b ? 112 : 96)
  const impRva = pe.readUInt32LE(ddOff + 8)
  if (!impRva) return []
  const numSec = pe.readUInt16LE(peOff + 6)
  const optSize = pe.readUInt16LE(peOff + 20)
  const secOff = peOff + 24 + optSize
  const secs = []
  for (let i = 0; i < numSec; i++) {
    const o = secOff + i * 40
    secs.push({
      vsize: pe.readUInt32LE(o + 8),
      vaddr: pe.readUInt32LE(o + 12),
      rsize: pe.readUInt32LE(o + 16),
      rptr: pe.readUInt32LE(o + 20),
    })
  }
  const rvaToOff = (rva) => {
    for (const s of secs) {
      if (rva >= s.vaddr && rva < s.vaddr + Math.max(s.vsize, s.rsize)) {
        return s.rptr + (rva - s.vaddr)
      }
    }
    return -1
  }
  const dlls = []
  let off = rvaToOff(impRva)
  while (off >= 0 && off + 20 <= pe.length) {
    const origThunk = pe.readUInt32LE(off)
    const nameRva = pe.readUInt32LE(off + 12)
    const firstThunk = pe.readUInt32LE(off + 16)
    if (!origThunk && !nameRva && !firstThunk) break
    const noff = rvaToOff(nameRva)
    if (noff >= 0) {
      const end = pe.indexOf(0, noff)
      if (end > noff) dlls.push(pe.subarray(noff, end).toString('ascii'))
    }
    off += 20
  }
  return dlls
}

function assertNoVcRedistImports(exePath, label) {
  const imports = readPeImports(exePath)
  const forbidden = imports.filter((dll) => /^(vcruntime|msvcp|concrt)\d+/i.test(dll))
  if (forbidden.length > 0) {
    throw new Error(
      `${label} dynamically imports VC++ Redistributable DLL(s): ${forbidden.join(', ')}. Ensure native-widget/.cargo/config.toml enables +crt-static and rebuild!`,
    )
  }
  return imports
}

function resolveBundledNodeExe() {
  const candidate = (process.env.CODEBURN_NODE_EXE || process.execPath || '').trim()
  if (!candidate || !existsSync(candidate)) {
    throw new Error(`Bundled Node.js runtime not found: "${candidate}". Set CODEBURN_NODE_EXE or run with Node.js >= 22.15.0.`)
  }
  const verRaw = execFileSync(candidate, ['-v'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim()
  const m = /^v(\d+)\.(\d+)\.(\d+)/.exec(verRaw)
  if (!m) {
    throw new Error(`Unable to parse Node.js version from ${candidate}: "${verRaw}"`)
  }
  const major = Number(m[1])
  const minor = Number(m[2])
  if (major < 22 || (major === 22 && minor < 15)) {
    throw new Error(`Bundled Node.js must be >= 22.15.0, got ${verRaw} (${candidate})`)
  }
  return { path: candidate, version: verRaw }
}

const version = readCargoVersion()
const exeSrc = join(nativeDir, 'target', 'release', 'CodeBurn.exe')
const cliSrc = join(repoRoot, 'app', 'build', 'cli')
const iconSrc = join(repoRoot, 'app', 'build', 'widget-icon.ico')
const bundleNode = process.env.CODEBURN_BUNDLE_NODE !== '0'

if (!existsSync(exeSrc)) {
  throw new Error(`Missing release binary: ${exeSrc} — run "cargo build --release" first`)
}
const cargoMtimeMs = statSync(join(nativeDir, 'Cargo.toml')).mtimeMs
const exeMtimeMs = statSync(exeSrc).mtimeMs
const exeVersion = readExeProductVersion(exeSrc)
if (exeVersion && exeVersion !== version && exeVersion !== `${version}.0`) {
  throw new Error(
    `Stale release binary: ${exeSrc} reports ProductVersion "${exeVersion}", but native-widget/Cargo.toml is "${version}". Run "cargo build --release" after bumping Cargo.toml!`,
  )
}
if (exeMtimeMs + 1000 < cargoMtimeMs) {
  throw new Error(
    `Stale release binary: ${exeSrc} is older than native-widget/Cargo.toml. Run "cargo build --release" first!`,
  )
}
assertNoVcRedistImports(exeSrc, 'CodeBurn.exe')
if (!existsSync(join(cliSrc, 'dist', 'cli.js'))) {
  throw new Error(`Missing staged CLI: ${cliSrc} — run "npm run build" in root and "npm run stage-cli" in app/ first`)
}

const releaseDir = join(nativeDir, 'release')
const stageDir = join(releaseDir, 'stage')
rmSync(stageDir, { recursive: true, force: true })
mkdirSync(join(stageDir, 'resources'), { recursive: true })

copyFileSync(exeSrc, join(stageDir, 'CodeBurn.exe'))
if (existsSync(iconSrc)) {
  copyFileSync(iconSrc, join(stageDir, 'widget-icon.ico'))
}
for (const doc of ['LICENSE', 'THIRD_PARTY_NOTICES.md']) {
  const docPath = join(repoRoot, doc)
  if (existsSync(docPath)) {
    copyFileSync(docPath, join(stageDir, doc))
  }
}
cpSync(cliSrc, join(stageDir, 'resources', 'cli'), { recursive: true, dereference: true })

if (bundleNode) {
  const nodeInfo = resolveBundledNodeExe()
  assertNoVcRedistImports(nodeInfo.path, 'Bundled node.exe')
  const nodeStageDir = join(stageDir, 'resources', 'node')
  mkdirSync(nodeStageDir, { recursive: true })
  const stagedNodeExe = join(nodeStageDir, 'node.exe')
  copyFileSync(nodeInfo.path, stagedNodeExe)
  const nodeLicense = join(dirname(nodeInfo.path), 'LICENSE')
  if (existsSync(nodeLicense)) {
    copyFileSync(nodeLicense, join(nodeStageDir, 'LICENSE'))
  }
  // 零宿主机 PATH 烟雾验证：确保随包内置 node.exe + resources/cli 在空 PATH 环境下可直接启动
  const cliVer = execFileSync(
    stagedNodeExe,
    [join(stageDir, 'resources', 'cli', 'dist', 'cli.js'), '--version'],
    {
      encoding: 'utf8',
      env: {
        PATH: '',
        SystemRoot: process.env.SystemRoot || 'C:\\Windows',
        TEMP: process.env.TEMP || '',
        TMP: process.env.TMP || '',
        USERPROFILE: process.env.USERPROFILE || '',
      },
      timeout: 15_000,
    },
  ).trim()
  console.log(
    `[native-installer] bundled Node.js ${nodeInfo.version} (${(statSync(stagedNodeExe).size / (1024 * 1024)).toFixed(2)} MB) — empty-PATH CLI smoke ok (v${cliVer})`,
  )
}

const outFile = join(releaseDir, `CodeBurn-Setup-${version}.exe`)
const makensis = findMakensis()
const nsiScript = join(nativeDir, 'installer', 'codeburn-native.nsi')

console.log(`[native-installer] makensis: ${makensis}`)
console.log(`[native-installer] building ${outFile} ...`)

execFileSync(
  makensis,
  [
    '/INPUTCHARSET',
    'UTF8',
    `/DAPP_VERSION=${version}`,
    `/DSTAGE_DIR=${stageDir}`,
    `/DOUT_FILE=${outFile}`,
    `/DICON_FILE=${iconSrc}`,
    nsiScript,
  ],
  { stdio: 'inherit' },
)

const st = statSync(outFile)
console.log(`[native-installer] SUCCESS: ${outFile} (${(st.size / (1024 * 1024)).toFixed(2)} MB)`)
