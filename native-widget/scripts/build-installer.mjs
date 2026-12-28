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

const version = readCargoVersion()
const exeSrc = join(nativeDir, 'target', 'release', 'CodeBurn.exe')
const cliSrc = join(repoRoot, 'app', 'build', 'cli')
const iconSrc = join(repoRoot, 'app', 'build', 'widget-icon.ico')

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
