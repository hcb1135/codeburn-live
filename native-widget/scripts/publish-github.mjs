import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const nativeDir = resolve(here, '..')
const repoRoot = resolve(nativeDir, '..')

function parseArgs(argv) {
  const opts = {
    publish: false,
    draft: false,
    prerelease: false,
    writeLocalConfig: true,
    repo: process.env.CODEBURN_GITHUB_REPO || '',
    notes: '',
    token: process.env.GITHUB_TOKEN || process.env.GH_TOKEN || '',
  }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === '--publish') opts.publish = true
    else if (a === '--draft') opts.draft = true
    else if (a === '--prerelease') opts.prerelease = true
    else if (a === '--no-local-config') opts.writeLocalConfig = false
    else if (a === '--repo' && argv[i + 1]) opts.repo = argv[++i]
    else if (a === '--notes' && argv[i + 1]) opts.notes = argv[++i]
    else if (a === '--token' && argv[i + 1]) opts.token = argv[++i]
  }
  return opts
}

function readCargoVersion() {
  const toml = readFileSync(join(nativeDir, 'Cargo.toml'), 'utf8')
  const m = toml.match(/^version\s*=\s*"([^"]+)"/m)
  if (!m) throw new Error('Cannot read version from native-widget/Cargo.toml')
  return m[1]
}

function parseRepoSlug(raw) {
  const s = String(raw || '').trim()
  if (!s) return ''
  const mHttps = /^https?:\/\/github\.com\/([^/]+)\/([^/]+?)(?:\.git)?(?:\/.*)?$/i.exec(s)
  if (mHttps) return `${mHttps[1]}/${mHttps[2]}`
  const mSsh = /^git@github\.com:([^/]+)\/([^/]+?)(?:\.git)?$/i.exec(s)
  if (mSsh) return `${mSsh[1]}/${mSsh[2]}`
  if (/^[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/.test(s)) return s.replace(/\.git$/i, '')
  return ''
}

function detectOriginRepo() {
  try {
    const url = execFileSync('git', ['remote', 'get-url', 'origin'], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    }).trim()
    return parseRepoSlug(url)
  } catch {
    return ''
  }
}

function sha256File(path) {
  const hash = createHash('sha256')
  hash.update(readFileSync(path))
  return hash.digest('hex')
}

async function ghApi(url, token, init = {}) {
  const res = await fetch(url, {
    ...init,
    headers: {
      Accept: 'application/vnd.github+json',
      Authorization: `Bearer ${token}`,
      'User-Agent': 'CodeBurn-Release-Publisher',
      'X-GitHub-Api-Version': '2022-11-28',
      ...(init.headers || {}),
    },
  })
  return res
}

async function ensureRelease(repo, tag, version, notes, opts) {
  const byTag = await ghApi(
    `https://api.github.com/repos/${repo}/releases/tags/${encodeURIComponent(tag)}`,
    opts.token,
  )
  if (byTag.status === 200) {
    const existing = await byTag.json()
    const patched = await ghApi(
      `https://api.github.com/repos/${repo}/releases/${existing.id}`,
      opts.token,
      {
        method: 'PATCH',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          name: `CodeBurn Live ${tag}`,
          body: notes,
          draft: opts.draft,
          prerelease: opts.prerelease,
        }),
      },
    )
    if (!patched.ok) {
      throw new Error(`更新 Release 失败 (${patched.status}): ${await patched.text()}`)
    }
    return patched.json()
  }

  const created = await ghApi(`https://api.github.com/repos/${repo}/releases`, opts.token, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      tag_name: tag,
      name: `CodeBurn Live ${tag}`,
      body: notes,
      draft: opts.draft,
      prerelease: opts.prerelease,
      make_latest: 'true',
    }),
  })
  if (!created.ok) {
    throw new Error(`创建 Release 失败 (${created.status}): ${await created.text()}`)
  }
  return created.json()
}

async function uploadAsset(repo, release, fileName, contentBuffer, contentType, token) {
  // 幂等覆盖：如该版本下已存在同名附件，先删除再上传
  const existing = (release.assets || []).find((a) => a.name === fileName)
  if (existing) {
    const delRes = await ghApi(
      `https://api.github.com/repos/${repo}/releases/assets/${existing.id}`,
      token,
      { method: 'DELETE' },
    )
    if (!delRes.ok && delRes.status !== 404) {
      throw new Error(`删除旧附件 ${fileName} 失败 (${delRes.status})`)
    }
  }

  const uploadBase = String(release.upload_url || '').replace(/\{[^}]*\}$/, '')
  const uploadUrl = `${uploadBase}?name=${encodeURIComponent(fileName)}`
  const upRes = await ghApi(uploadUrl, token, {
    method: 'POST',
    headers: {
      'Content-Type': contentType,
      'Content-Length': String(contentBuffer.length),
    },
    body: contentBuffer,
  })
  if (!upRes.ok) {
    throw new Error(`上传附件 ${fileName} 失败 (${upRes.status}): ${await upRes.text()}`)
  }
  return upRes.json()
}

const opts = parseArgs(process.argv.slice(2))
const version = readCargoVersion()
const tag = `v${version}`
const fileName = `CodeBurn-Setup-${version}.exe`
const installerSrc = join(nativeDir, 'release', fileName)

if (!existsSync(installerSrc)) {
  throw new Error(
    `Missing installer ${installerSrc}. Run "node native-widget/scripts/build-installer.mjs" first.`,
  )
}

const repo = parseRepoSlug(opts.repo) || detectOriginRepo()
if (!repo) {
  console.error('[github-release] 缺少 GitHub 仓库名。请通过 --repo <用户名>/<仓库名> 或配置 git remote origin 指定。')
  console.error('  示例: node native-widget/scripts/publish-github.mjs --repo yourname/codeburn-live --publish')
  process.exit(1)
}

const size = statSync(installerSrc).size
const sha256 = sha256File(installerSrc)
const downloadUrl = `https://github.com/${repo}/releases/download/${tag}/${encodeURIComponent(fileName)}`
const manifestUrl = `https://github.com/${repo}/releases/latest/download/latest.json`
const notes = opts.notes || `CodeBurn Live ${tag} 原生极速版更新`

const manifest = {
  version,
  fileName,
  url: downloadUrl,
  sha256,
  size,
  publishedAt: new Date().toISOString(),
  notes,
}

const bundleDir = join(nativeDir, 'release', 'github')
mkdirSync(bundleDir, { recursive: true })
const manifestPath = join(bundleDir, 'latest.json')
const installerBundlePath = join(bundleDir, fileName)
writeFileSync(manifestPath, JSON.stringify(manifest, null, 2) + '\n', 'utf8')
copyFileSync(installerSrc, installerBundlePath)

console.log(`[github-release] repo:     ${repo}`)
console.log(`[github-release] asset:    ${fileName} (${(size / (1024 * 1024)).toFixed(2)} MB)`)
console.log(`[github-release] sha256:   ${sha256}`)
console.log(`[github-release] manifest: ${manifestPath}`)
console.log(`[github-release] feed url: ${manifestUrl}`)

if (opts.writeLocalConfig) {
  const cfgDir = join(homedir(), '.config', 'codeburn')
  mkdirSync(cfgDir, { recursive: true })
  const cfgPath = join(cfgDir, 'updater.json')
  writeFileSync(
    cfgPath,
    JSON.stringify({ githubRepo: repo, updateUrl: manifestUrl, autoCheck: true }, null, 2) + '\n',
    'utf8',
  )
  console.log(`[github-release] 已写入本机更新源配置: ${cfgPath}`)
}

if (!opts.publish) {
  console.log('\n[github-release] 本地发布产物已就绪（100% 免费、免绑卡）：')
  console.log(`  - 方式 A（网页手动发布）：前往 https://github.com/${repo}/releases/new 创建 Tag "${tag}"，上传：`)
  console.log(`      1) ${installerBundlePath}`)
  console.log(`      2) ${manifestPath}`)
  console.log('  - 方式 B（命令行全自动发布）：配置 GitHub Token 后运行：')
  console.log(`      $env:GITHUB_TOKEN="ghp_你的Token"`)
  console.log(`      node native-widget/scripts/publish-github.mjs --repo ${repo} --publish --notes "${notes}"`)
  process.exit(0)
}

if (!opts.token) {
  throw new Error('缺少 GITHUB_TOKEN（或 GH_TOKEN）环境变量，无法调用 GitHub Releases API 自动上传')
}

console.log(`[github-release] 正在创建/更新 Release ${tag} 并上传附件...`)
const release = await ensureRelease(repo, tag, version, notes, opts)
await uploadAsset(
  repo,
  release,
  fileName,
  readFileSync(installerBundlePath),
  'application/octet-stream',
  opts.token,
)
await uploadAsset(
  repo,
  release,
  'latest.json',
  readFileSync(manifestPath),
  'application/json',
  opts.token,
)

console.log(`\n[github-release] PUBLISH SUCCESS!`)
console.log(`  Release Page:    ${release.html_url}`)
console.log(`  Update Manifest: ${manifestUrl}`)
console.log(`  下次打包固化更新源可先设置: $env:CODEBURN_GITHUB_REPO="${repo}"`)
