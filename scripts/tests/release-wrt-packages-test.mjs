import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { REPO } from './fixtures.mjs'
import { openpgpKey } from './openpgp-fixture.mjs'

const BUILD = 'abc1234'
const RUN_SHA = BUILD + 'f'.repeat(33)
const ARCHES = 'aarch64_cortex-a53 aarch64_generic'
const IMAGES = [
  `startwrt-1.6.0-${BUILD}_spacemit-k1-sdcard.img.gz`,
  `startwrt-1.6.0-${BUILD}_spacemit-k1-sysupgrade.img.gz`,
]
const PACKAGES = [
  `startwrt-1.6.0-${BUILD}_aarch64_cortex-a53.apk`,
  `startwrt-1.6.0-${BUILD}_aarch64_generic.apk`,
]
const PACKAGE_LIST = PACKAGES.join('\n')

function releaseAssets(names) {
  return names.map(asset => ({
    state: 'uploaded',
    ...(typeof asset === 'string' ? { name: asset } : asset),
  }))
}

const json = value => `printf '%s\\n' '${JSON.stringify(value)}'`

// Runs git in a fixture repository, unsigned, failing the test on error.
const fixtureGit =
  repo =>
  (...args) => {
    const result = spawnSync(
      'git',
      [
        '-C',
        repo,
        '-c',
        'user.name=t',
        '-c',
        'user.email=t@t',
        '-c',
        'commit.gpgsign=false',
        '-c',
        'tag.gpgsign=false',
        ...args,
      ],
      { encoding: 'utf8' },
    )
    assert.equal(result.status, 0, result.stderr)
    return result
  }

// Runs manage-release.sh's functions in a release dir holding the named files.
function release(t, files, body) {
  const dir = mkdtempSync(join(tmpdir(), 'wrt-packages-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  for (const file of files) writeFileSync(join(dir, file), file)
  const result = spawnSync(
    'bash',
    [
      '-c',
      `
set -euo pipefail
source <(awk '/^SUBCOMMAND=/{exit} {print}' scripts/manage-release.sh)
REPO_ROOT="$PWD"; PROJECT=start-wrt; KIND=wrt; VERSION=1.6.0; TAG=start-wrt/v1.6.0
REPO=Start9Labs/start-technologies
release_dir() { echo "${dir}"; }
b3sum() { sha256sum "$@"; }
cd "${dir}"
${body}
`,
    ],
    { cwd: REPO, encoding: 'utf8' },
  )
  return { ...result, dir, files: () => readdirSync(dir).sort() }
}

const run = (names, sha = RUN_SHA) => `
BIN="$(mktemp -d)"
trap 'rm -rf "$BIN"' EXIT
cat > "$BIN/gha-artifact-download.sh" <<'SH'
#!/bin/bash
set -e
echo "run-download $2 $3" >&2
found=0
for name in ${names.join(' ')}; do
    [[ $name == $3 ]] || continue
    touch "$4/$name"
    found=1
done
if [ "$found" = 0 ]; then exit 3; fi
SH
cat > "$BIN/gha-run-commit.sh" <<'SH'
#!/bin/bash
echo ${sha}
SH
chmod +x "$BIN"/*.sh
SCRIPT_DIR="$BIN"
RUN_ID=42
`

test('the release files are the images, then the packages', t => {
  const { status, stdout, stderr } = release(
    t,
    [...PACKAGES, ...IMAGES],
    'release_files',
  )
  assert.equal(status, 0, stderr)
  assert.deepEqual(stdout.trim().split('\n'), [...IMAGES, ...PACKAGES])
})

test('a published name carries its build hash', t => {
  const { status, stdout, stderr } = release(
    t,
    [],
    `
wrt_build_hash startwrt-1.6.0-abc1234_spacemit-k1-sdcard.img.gz
wrt_build_hash startwrt-1.6.0-rc.1-abc1234_spacemit-k1-sdcard.img.gz
wrt_build_hash startwrt-1.5.0-abc1234_spacemit-k1-sdcard.img.gz
wrt_build_hash startwrt-1.6.0-abc1234.img.gz
echo end`,
  )
  assert.equal(status, 0, stderr)
  assert.equal(stdout, 'abc1234\nend\n')
})

test('the package architectures come from the tagged tree, and none before the package existed', t => {
  const repo = mkdtempSync(join(tmpdir(), 'wrt-arches-'))
  t.after(() => rmSync(repo, { recursive: true, force: true }))
  const git = fixtureGit(repo)
  const buildMk = join(repo, 'projects/start-wrt/build.mk')
  git('init', '-q')
  mkdirSync(join(repo, 'projects/start-wrt'), { recursive: true })
  writeFileSync(buildMk, 'STARTWRT_DIR := x\n')
  git('add', '.')
  git('commit', '-qm', 'before')
  const before = git('rev-parse', 'HEAD').stdout.trim()
  writeFileSync(
    buildMk,
    `STARTWRT_DIR := x\nSTARTWRT_APK_ARCHES := ${ARCHES}\n`,
  )
  git('commit', '-qam', 'after')
  const after = git('rev-parse', 'HEAD').stdout.trim()
  const { status, stdout, stderr } = release(
    t,
    [],
    `REPO_ROOT=${repo}
echo "before=[$(wrt_package_arches ${before})]"
echo "after=[$(wrt_package_arches ${after})]"`,
  )
  assert.equal(status, 0, stderr)
  assert.equal(stdout, `before=[]\nafter=[${ARCHES}]\n`)
})

const OTHER_SHA = 'def5678' + 'e'.repeat(33)

for (const [name, builds, runSha, message] of [
  ['no build', '', RUN_SHA, 'no build commit'],
  ['two builds', 'abc1234 def5678', RUN_SHA, 'must come from one build'],
  [
    'images of another build than the release commit',
    'def5678',
    RUN_SHA,
    'built from def5678, but start-wrt/v1.6.0 names commit abc1234',
  ],
  [
    'a run of another commit than the images',
    BUILD,
    OTHER_SHA,
    'Run 42 built commit def5678',
  ],
]) {
  test(`the packages are refused from ${name}`, t => {
    const { status, stderr } = release(
      t,
      [],
      `
gh() { return 1; }
${run([], runSha)}
pull_wrt_packages "${builds}" ${RUN_SHA} '${PACKAGE_LIST}'`,
    )
    assert.notEqual(status, 0)
    assert.match(stderr, new RegExp(message))
  })
}

test('a version without packages pulls none and clears stale ones', t => {
  const { status, stderr, files } = release(
    t,
    ['startwrt-1.6.0-0000000_aarch64_generic.apk'],
    `
gh() { echo "gh $*" >&2; exit 9; }
resolve_gha_run() { echo resolved >&2; exit 9; }
pull_wrt_packages ${BUILD} ${RUN_SHA} ''`,
  )
  assert.equal(status, 0, stderr)
  assert.deepEqual(files(), [])
})

test('the packages come from the run that built the registered images', t => {
  const { status, stderr, files } = release(
    t,
    ['startwrt-1.6.0-0000000_aarch64_generic.apk'],
    `
gh() { return 1; }
${run(PACKAGES)}
pull_wrt_packages ${BUILD} ${RUN_SHA} '${PACKAGE_LIST}'`,
  )
  assert.equal(status, 0, stderr)
  assert.match(stderr, /run-download 42 startwrt-1\.6\.0-abc1234_\*\.apk/)
  assert.deepEqual(
    files().filter(file => file.endsWith('.apk')),
    PACKAGES,
  )
})

test('a run missing an architecture is refused', t => {
  const { status, stderr } = release(
    t,
    [],
    `
gh() { return 1; }
${run(PACKAGES.slice(0, 1))}
pull_wrt_packages ${BUILD} ${RUN_SHA} '${PACKAGE_LIST}'`,
  )
  assert.notEqual(status, 0)
  assert.match(stderr, /missing startwrt-1\.6\.0-abc1234_aarch64_generic\.apk/)
})

test('a release that carries every package is their source, without a run', t => {
  const { status, stderr, files, dir } = release(
    t,
    [],
    `
gh() {
    case "$1 $2" in
        "release view") ${json({ assets: releaseAssets(['CHANGELOG.md', ...PACKAGES]) })} ;;
        "release download") echo "release-download $*" >&2; touch "\${@: -2:1}" ;;
        *) exit 9 ;;
    esac
}
resolve_gha_run() { echo resolved >&2; exit 9; }
pull_wrt_packages ${BUILD} ${RUN_SHA} '${PACKAGE_LIST}'`,
  )
  assert.equal(status, 0, stderr)
  for (const name of PACKAGES) {
    assert.match(
      stderr,
      new RegExp(
        `release-download release download -R \\S+ start-wrt/v1\\.6\\.0 -p ${name} --clobber`,
      ),
    )
  }
  assert.doesNotMatch(stderr, /-p startwrt-\*|resolved/)
  assert.deepEqual(
    files().filter(file => !file.startsWith('.')),
    PACKAGES,
  )
  assert.equal(readFileSync(join(dir, '.gha-commit'), 'utf8').trim(), RUN_SHA)
})

test('a release carrying the packages of another commit is refused', t => {
  const { status, stderr } = release(
    t,
    [],
    `
gh() {
    case "$1 $2" in
        "release view") ${json({ assets: releaseAssets(PACKAGES) })} ;;
        *) echo "gh $*" >&2; exit 9 ;;
    esac
}
pull_wrt_packages ${BUILD} ${OTHER_SHA} '${PACKAGE_LIST}'`,
  )
  assert.notEqual(status, 0)
  assert.match(
    stderr,
    /built from abc1234, but start-wrt\/v1\.6\.0 names commit def5678/,
  )
  assert.doesNotMatch(stderr, /^gh /m)
})

test('an unfinished package upload leaves the set to the run', t => {
  const assets = releaseAssets([
    PACKAGES[0],
    { name: PACKAGES[1], state: 'starter' },
  ])
  const { status, stderr, files } = release(
    t,
    [],
    `
gh() {
    case "$1 $2" in
        "release view") ${json({ assets })} ;;
        *) echo "gh $*" >&2; exit 9 ;;
    esac
}
${run(PACKAGES)}
pull_wrt_packages ${BUILD} ${RUN_SHA} '${PACKAGE_LIST}'`,
  )
  assert.equal(status, 0, stderr)
  assert.match(stderr, /run-download 42/)
  assert.deepEqual(
    files().filter(file => file.endsWith('.apk')),
    PACKAGES,
  )
})

test('pull with CLEAN=1 keeps the images it downloads', t => {
  const { status, stderr, files, dir } = release(
    t,
    [],
    `
CLEAN=1 RUN_ID=42
load_registry_index() { :; }
asset_url() {
    case "$2" in
        img) echo "https://cdn.example/v1.6.0/${IMAGES[0]}" ;;
        squashfs) echo "https://cdn.example/v1.6.0/${IMAGES[1]}" ;;
    esac
}
matches_commitment() { return 1; }
start-cli() { echo image > "\${@: -1}/download"; }
gh() { return 1; }
release_commit_sha() { echo ${RUN_SHA}; }
wrt_package_arches() { echo ${ARCHES}; }
${run(PACKAGES)}
cmd_pull`,
  )
  assert.equal(status, 0, stderr)
  assert.deepEqual(
    files().filter(file => !file.startsWith('.')),
    [...PACKAGES, ...IMAGES].sort(),
  )
  assert.equal(readFileSync(join(dir, '.gha-commit'), 'utf8').trim(), RUN_SHA)
})

test('pull refuses a registered image whose name carries no build', t => {
  const { status, stderr } = release(
    t,
    [],
    `
load_registry_index() { :; }
asset_url() {
    case "$2" in
        img) echo "https://cdn.example/v1.6.0/${IMAGES[0]}" ;;
        squashfs) echo "https://cdn.example/v1.6.0/hand-registered.img.gz" ;;
    esac
}
start-cli() { exit 9; }
cmd_pull`,
  )
  assert.notEqual(status, 0)
  assert.match(
    stderr,
    /'squashfs' asset \(hand-registered\.img\.gz\) names no build commit/,
  )
})

test('register indexes the images and never the packages', t => {
  const { status, stdout, stderr } = release(
    t,
    [...IMAGES, ...PACKAGES],
    `
registry_notes() { echo '{"releaseNotes":"Notes."}'; }
check_registry_notes_cli() { :; }
start-cli() { echo "start-cli \${@: -2:1}"; }
cmd_register`,
  )
  assert.equal(status, 0, stderr)
  const indexed = stdout
    .split('\n')
    .filter(line => line.startsWith('start-cli '))
    .slice(1)
  assert.deepEqual(indexed, [
    `start-cli startwrt-1.6.0-${BUILD}_spacemit-k1-sdcard.img`,
    `start-cli startwrt-1.6.0-${BUILD}_spacemit-k1-sysupgrade.squashfs`,
  ])
})

test('push uploads the images and never the packages', t => {
  const { status, stdout, stderr } = release(
    t,
    [...IMAGES, ...PACKAGES],
    `
enter_release_dir() { :; }
s3cmd() { echo "s3cmd \${@: -2:1}"; }
cmd_push`,
  )
  assert.equal(status, 0, stderr)
  assert.deepEqual(
    stdout.split('\n').filter(line => line.startsWith('s3cmd ')),
    IMAGES.map(file => `s3cmd ${file}`),
  )
})

test('the release body lists the packages apart from the images', t => {
  const { status, stdout, stderr } = release(
    t,
    [...IMAGES, ...PACKAGES],
    `
load_registry_index() { :; }
asset_url() { echo "https://cdn.example/v1.6.0/$2"; }
generated_sections`,
  )
  assert.equal(status, 0, stderr)
  assert.match(stdout, /## OpenWrt Packages/)
  assert.match(stdout, /installing-openwrt\.html/)
  const [images, packages] = stdout
    .split('## StartWRT packages Checksums')
    .map(part => part.split('## StartWRT Checksums').at(-1))
  for (const file of IMAGES) assert.match(images, new RegExp(file))
  for (const file of PACKAGES) {
    assert.doesNotMatch(images, new RegExp(file))
    assert.match(packages, new RegExp(file))
  }
})

test('a release without packages has no packages section', t => {
  const { status, stdout, stderr } = release(
    t,
    IMAGES,
    `
load_registry_index() { :; }
asset_url() { echo "https://cdn.example/v1.6.0/$2"; }
generated_sections`,
  )
  assert.equal(status, 0, stderr)
  assert.doesNotMatch(stdout, /OpenWrt Packages|packages Checksums/)
})

// Drafting stops at seed_notes, past the package check.
const draft = arches => `
COMMIT=${RUN_SHA}
tag_commit_sha() { echo ${RUN_SHA}; }
git() { return 1; }
wrt_package_arches() { echo ${arches}; }
seed_notes() { echo reached-notes >&2; exit 0; }
gh() { echo "gh $*" >&2; exit 9; }
cmd_create_gh_release`

test('the GitHub release is not drafted without every package', t => {
  for (const files of [IMAGES, [...IMAGES, PACKAGES[0]]]) {
    const { status, stderr } = release(t, files, draft(ARCHES))
    assert.equal(status, 1, stderr)
    assert.match(stderr, /not the release's set/)
    assert.doesNotMatch(stderr, /reached-notes|^gh /m)
  }
})

test('the GitHub release is drafted with every package', t => {
  const { status, stderr } = release(t, [...IMAGES, ...PACKAGES], draft(ARCHES))
  assert.equal(status, 0, stderr)
  assert.match(stderr, /reached-notes/)
})

test('a version whose tree builds no packages drafts without them', t => {
  const { status, stderr } = release(t, IMAGES, draft(''))
  assert.equal(status, 0, stderr)
  assert.match(stderr, /reached-notes/)
})

// A repository whose build.mk lists the architectures given for each commit, in order.
function history(t, ...trees) {
  const repo = mkdtempSync(join(tmpdir(), 'wrt-history-'))
  t.after(() => rmSync(repo, { recursive: true, force: true }))
  const git = fixtureGit(repo)
  git('init', '-q')
  mkdirSync(join(repo, 'projects/start-wrt'), { recursive: true })
  const shas = trees.map((mk, i) => {
    writeFileSync(join(repo, 'projects/start-wrt/build.mk'), mk)
    git('add', '.')
    git('commit', '-qm', `tree ${i}`)
    return git('rev-parse', 'HEAD').stdout.trim()
  })
  return { repo, git, shas }
}

const BUILDS_PACKAGES = `STARTWRT_APK_ARCHES := ${ARCHES}\nstart-wrt-apk: x\n`

test('the release commit is the existing tag, then COMMIT, then HEAD', t => {
  const { repo, git, shas } = history(t, BUILDS_PACKAGES, 'STARTWRT_DIR := x\n')
  const [tagged, head] = shas
  const resolve = env => {
    const { status, stdout, stderr } = release(
      t,
      [],
      `REPO_ROOT=${repo}; ${env}
release_commit_sha`,
    )
    assert.equal(status, 0, stderr)
    return stdout.trim()
  }
  assert.equal(resolve(''), head)
  assert.equal(resolve(`COMMIT=${tagged}`), tagged)
  git('tag', 'start-wrt/v1.6.0', tagged)
  assert.equal(resolve(''), tagged)
  assert.equal(resolve('FORCE=1'), head)
})

for (const source of ['GitHub release', 'CI run']) {
  test(`pull uses the tagged commit when downloading packages from the ${source}`, t => {
    const { repo, git, shas } = history(
      t,
      BUILDS_PACKAGES,
      'STARTWRT_DIR := x\n',
    )
    const [tagged] = shas
    git('tag', 'start-wrt/v1.6.0', tagged)
    const build = tagged.slice(0, 7)
    const images = IMAGES.map(name => name.replace(BUILD, build))
    const packages = PACKAGES.map(name => name.replace(BUILD, build))
    const fromRun = source === 'CI run'
    const assets = releaseAssets(fromRun ? [] : packages)
    const { status, stderr, files, dir } = release(
      t,
      [],
      `REPO_ROOT=${repo}
load_registry_index() { :; }
asset_url() {
    case "$2" in
        img) echo "https://cdn.example/v1.6.0/${images[0]}" ;;
        squashfs) echo "https://cdn.example/v1.6.0/${images[1]}" ;;
    esac
}
matches_commitment() { return 0; }
gh() {
    case "$1 $2" in
        "release view") ${json({ assets })} ;;
        "release download") touch "\${@: -2:1}" ;;
        *) exit 9 ;;
    esac
}
${run(fromRun ? packages : [], tagged)}
cmd_pull`,
    )
    assert.equal(status, 0, stderr)
    assert.equal(stderr.includes('run-download'), fromRun)
    assert.deepEqual(
      files().filter(file => file.endsWith('.apk')),
      packages,
    )
    assert.equal(readFileSync(join(dir, '.gha-commit'), 'utf8').trim(), tagged)
  })
}

test('a tree that builds packages without a parseable list fails closed', t => {
  const { repo, shas } = history(
    t,
    'start-wrt-apk: x\nSTARTWRT_APK_ARCHES = a b\n',
  )
  for (const [sha, message] of [
    [shas[0], "builds packages but has no 'STARTWRT_APK_ARCHES :=' line"],
    ['f'.repeat(40), 'Cannot read projects/start-wrt/build.mk'],
  ]) {
    const { status, stderr } = release(
      t,
      [],
      `REPO_ROOT=${repo}
wrt_package_arches ${sha}`,
    )
    assert.notEqual(status, 0)
    assert.match(stderr, new RegExp(message))
  }
})

test('the list parses however its assignment is spaced', t => {
  const { repo, shas } = history(
    t,
    `start-wrt-apk: x\nSTARTWRT_APK_ARCHES :=${ARCHES}\n`,
    `start-wrt-apk: x\nSTARTWRT_APK_ARCHES:=  ${ARCHES}\n`,
  )
  for (const sha of shas) {
    const { status, stdout, stderr } = release(
      t,
      [],
      `REPO_ROOT=${repo}
wrt_package_arches ${sha}`,
    )
    assert.equal(status, 0, stderr)
    assert.equal(stdout.trim(), ARCHES)
  }
})

test("this checkout's build.mk yields its package architectures", t => {
  const mk = readFileSync(join(REPO, 'projects/start-wrt/build.mk'), 'utf8')
  const listed = mk.match(/^STARTWRT_APK_ARCHES\s*:=(.*)$/m)
  assert.ok(listed, 'build.mk lists no STARTWRT_APK_ARCHES')
  const { status, stdout, stderr } = release(t, [], 'wrt_package_arches HEAD')
  assert.equal(status, 0, stderr)
  assert.equal(stdout.trim(), listed[1].trim())
  assert.notEqual(stdout.trim(), '')
})

const pullGha = (arches, names) => `
${run([...IMAGES, ...names])}
tag_commit_sha() { echo ${RUN_SHA}; }
wrt_package_arches() { echo ${arches}; }
cmd_pull_gha`

test('pull-gha takes the packages its run built', t => {
  const { status, stderr, files } = release(t, [], pullGha(ARCHES, PACKAGES))
  assert.equal(status, 0, stderr)
  assert.match(stderr, /run-download 42 startwrt-\*\.apk/)
  assert.deepEqual(
    files().filter(file => file.endsWith('.apk')),
    PACKAGES,
  )
})

test('pull-gha accepts image-only runs of a tree with package targets', t => {
  const { status, stderr, files } = release(t, [], pullGha(ARCHES, []))
  assert.equal(status, 0, stderr)
  assert.deepEqual(
    files().filter(file => file.endsWith('.img.gz')),
    IMAGES,
  )
  assert.deepEqual(
    files().filter(file => file.endsWith('.apk')),
    [],
  )
})

test('pull-gha refuses a run missing a package', t => {
  const { status, stderr } = release(
    t,
    [],
    pullGha(ARCHES, PACKAGES.slice(0, 1)),
  )
  assert.notEqual(status, 0)
  assert.match(stderr, /missing startwrt-1\.6\.0-abc1234_aarch64_generic\.apk/)
})

test('pull-gha of a tree without packages downloads none', t => {
  const { status, stderr } = release(t, [], pullGha('', []))
  assert.equal(status, 0, stderr)
  assert.doesNotMatch(stderr, /\.apk/)
})

for (const [label, apks, expected, signatureState = 'uploaded'] of [
  ['every upload is complete', PACKAGES, 'draft=1 sign=1\n'],
  ['a package is missing', PACKAGES.slice(0, 1), 'draft= sign=\n'],
  [
    'a package upload is unfinished',
    [PACKAGES[0], { name: PACKAGES[1], state: 'starter' }],
    'draft= sign=\n',
  ],
  [
    'the signature upload is unfinished',
    PACKAGES,
    'draft=1 sign=\n',
    'starter',
  ],
]) {
  test(`release progress with notes and changelog: ${label}`, t => {
    const draft = {
      isDraft: true,
      body: '<summary>Full changelog</summary>',
      assets: releaseAssets([
        'CHANGELOG.md',
        'release-notes.json',
        { name: 'signatures.tar.gz', state: signatureState },
        ...apks,
      ]),
    }
    const { status, stdout, stderr } = release(
      t,
      [],
      `
git() { :; }
existing_tag_sha() { return 1; }
tag_commit_sha() { echo ${RUN_SHA}; }
wrt_package_arches() { echo ${ARCHES}; }
missing_registry_assets() { echo img; }
gh() { ${json(draft)}; }
detect_progress
printf 'draft=%s sign=%s\\n' "\${DONE[create-gh-release]:-}" "\${DONE[sign]:-}"`,
    )
    assert.equal(status, 0, stderr)
    assert.equal(stdout, expected)
  })
}

test('repairing a draft preserves identical packages and drops stale assets before replacing packages', t => {
  const stale = 'startwrt-1.6.0-0000000_aarch64_generic.apk'
  const digest = 'c'.repeat(64)
  const assets = releaseAssets([
    'CHANGELOG.md',
    'signatures.tar.gz',
    stale,
    { name: PACKAGES[0], digest: `sha256:${digest}` },
    { name: PACKAGES[1], state: 'starter' },
  ])
  const { status, stderr } = release(
    t,
    [...IMAGES, ...PACKAGES],
    `
COMMIT=${RUN_SHA}
tag_commit_sha() { echo ${RUN_SHA}; }
git() { return 1; }
wrt_package_arches() { echo ${ARCHES}; }
seed_notes() { :; }
edit_notes_bundle() { :; }
release_body() { :; }
node() { :; }
sha256_of() { echo ${digest}; }
gh() {
    case "$*" in
        *"--json isDraft"*) return 0 ;;
        *"--json apiUrl"*) echo https://api.example/releases/1 ;;
        "api https://api.example/releases/1") ${json({ assets })} ;;
        "release delete-asset"*) echo "deleted \${@: -2:1}" >&2 ;;
        "release upload"*) echo "uploaded $*" >&2 ;;
        "release edit"*) ;;
        *) echo "gh $*" >&2; exit 9 ;;
    esac
}
cmd_create_gh_release`,
  )
  assert.equal(status, 0, stderr)
  const actions = stderr
    .split('\n')
    .filter(line => /^(deleted|uploaded) /.test(line))
  assert.deepEqual(actions.slice(0, 2), [
    'deleted signatures.tar.gz',
    `deleted ${stale}`,
  ])
  assert.ok(actions[2].includes(PACKAGES[1]), stderr)
  assert.ok(!actions[2].includes(PACKAGES[0]), stderr)
  assert.ok(actions[3].includes('release-notes.json'), stderr)
})

const APK_KEY_TOOL = 'projects/start-wrt/build/apk-key.mjs'

// A feed signing key: a P-521 signing subkey in the public keyring, and its secret as apk takes it.
function feedKey(t) {
  const key = openpgpKey(t)
  key.addSigningSubkey()
  const keyring = key.keyring()
  const secret = spawnSync(
    'node',
    [join(REPO, APK_KEY_TOOL), 'secret', keyring],
    {
      input: key.gpg('--export-secret-subkeys', key.primary),
      encoding: 'utf8',
    },
  )
  assert.equal(secret.status, 0, secret.stderr)
  const pem = join(key.env.GNUPGHOME, 'apk.key.pem')
  writeFileSync(pem, secret.stdout, { mode: 0o600 })
  return { key: pem, keyring }
}

// A tree that builds packages, trusting the feed keyring when there is one.
function feedTree(t, keyring) {
  const feed = keyring
    ? 'STARTWRT_FEED_URL := https://feed.example.invalid/apk/stable\nSTARTWRT_FEED_KEYRING := apt/start9.gpg\n'
    : ''
  const { repo, git } = history(t, BUILDS_PACKAGES + feed)
  if (keyring) {
    mkdirSync(join(repo, 'apt'), { recursive: true })
    mkdirSync(join(repo, 'projects/start-wrt/build'), { recursive: true })
    copyFileSync(keyring, join(repo, 'apt/start9.gpg'))
    copyFileSync(join(REPO, APK_KEY_TOOL), join(repo, APK_KEY_TOOL))
    git('add', '.')
    git('commit', '-qm', 'feed key')
  }
  const sha = git('rev-parse', 'HEAD').stdout.trim()
  const packages = ARCHES.split(' ').map(
    arch => `startwrt-1.6.0-${sha.slice(0, 7)}_${arch}.apk`,
  )
  return { repo, sha, packages }
}

const FEED_STUBS = `
wrt_sign_feed() { echo "sign $1 \${*:3}" >&2; mkdir -p "$2"; }
wrt_upload_feed() { echo "upload $2" >&2; }
s3cmd() {
  [ "$1" = put ] || return 2
  echo "receipt $3 $(<"$2")" >&2
}`

test('a release publishes its feed between promoting the images and signing', t => {
  const { status, stdout, stderr } = release(t, [], 'release_steps')
  assert.equal(status, 0, stderr)
  assert.match(stdout, /\bindex feed sign\b/)
})

test('a tree whose packages trust no feed key publishes none and needs none', t => {
  const { repo } = feedTree(t)
  const { status, stdout, stderr } = release(
    t,
    [],
    `REPO_ROOT=${repo}${FEED_STUBS}
cmd_feed
wrt_feed_published && echo published`,
  )
  assert.equal(status, 0, stderr)
  assert.match(stdout, /Skipping feed/)
  assert.match(stdout, /^published$/m)
  assert.doesNotMatch(stderr, /sign|upload/)
})

test('only the key the packages trust signs their feed', t => {
  const trusted = feedKey(t)
  const other = feedKey(t)
  const { repo, sha, packages } = feedTree(t, trusted.keyring)
  for (const [key, message] of [
    [other.key, /is not the key start-wrt\/v1\.6\.0's packages trust/],
    [join(tmpdir(), 'no-such-key.pem'), /No feed signing key at/],
  ]) {
    const { status, stderr } = release(
      t,
      packages,
      `REPO_ROOT=${repo}${FEED_STUBS}
STARTWRT_APK_KEY=${key}
cmd_feed`,
    )
    assert.notEqual(status, 0)
    assert.match(stderr, message)
    assert.doesNotMatch(stderr, /^(sign|upload) /m)
  }
  const { status, stderr, dir } = release(
    t,
    packages,
    `REPO_ROOT=${repo}${FEED_STUBS}
STARTWRT_APK_KEY=${trusted.key}
cmd_feed`,
  )
  assert.equal(status, 0, stderr)
  assert.match(
    stderr,
    new RegExp(
      `^sign ${trusted.key} ${packages.map(p => join(dir, p)).join(' ')}$`,
      'm',
    ),
  )
  const uploaded = 'upload s3://startwrt-images/apk/stable'
  const receipt = `receipt s3://startwrt-images/apk/stable/published/1.6.0/${sha} ${sha}`
  assert.deepEqual(stderr.trim().split('\n').slice(-2), [uploaded, receipt])
})

test('an incomplete upload leaves no publication receipt', t => {
  const { key, keyring } = feedKey(t)
  const { repo, packages } = feedTree(t, keyring)
  const { status, stderr } = release(
    t,
    packages,
    `REPO_ROOT=${repo}${FEED_STUBS}
STARTWRT_APK_KEY=${key}
wrt_upload_feed() { return 7; }
cmd_feed`,
  )
  assert.equal(status, 7, stderr)
  assert.doesNotMatch(stderr, /^receipt /m)
})

test('a feed keyring without a P-521 signing subkey stops the feed', t => {
  const { key } = feedKey(t)
  const { repo, packages } = feedTree(t, openpgpKey(t).keyring())
  const { status, stderr } = release(
    t,
    packages,
    `REPO_ROOT=${repo}${FEED_STUBS}
STARTWRT_APK_KEY=${key}
cmd_feed`,
  )
  assert.notEqual(status, 0)
  assert.match(stderr, /no P-521 signing subkey/)
  assert.match(stderr, /Cannot derive the feed key from apt\/start9\.gpg/)
  assert.doesNotMatch(stderr, /^(sign|upload) /m)
})

test('the feed waits for every package of the release', t => {
  const { key, keyring } = feedKey(t)
  const { repo, packages } = feedTree(t, keyring)
  const { status, stderr } = release(
    t,
    packages.slice(1),
    `REPO_ROOT=${repo}${FEED_STUBS}
STARTWRT_APK_KEY=${key}
cmd_feed`,
  )
  assert.notEqual(status, 0)
  assert.match(stderr, new RegExp(`${packages[0]} is missing; run pull first`))
  assert.doesNotMatch(stderr, /^(sign|upload) /m)
})

test('the receipt identifies a release independently of the live index', t => {
  const { keyring } = feedKey(t)
  const { repo, sha } = feedTree(t, keyring)
  for (const [receipt, liveVersion, expected] of [
    [`1.6.0/${sha}`, '1.6.1-r9', 'published'],
    [`1.6.0/${OTHER_SHA}`, '1.6.0-r9', 'unpublished'],
    [`1.6.1/${sha}`, '1.6.0-r9', 'unpublished'],
    ['', '1.6.0-r9', 'unpublished'],
  ]) {
    const { status, stdout, stderr } = release(
      t,
      [],
      `REPO_ROOT=${repo}
s3cmd() {
  [ "$1" = get ] && [ "$2" = "s3://startwrt-images/apk/stable/published/${receipt}" ] && [ "$3" = - ] && echo '${sha}'
}
curl() { echo '${liveVersion}'; }
if wrt_feed_published; then echo published; else echo unpublished; fi`,
    )
    assert.equal(status, 0, stderr)
    assert.equal(stdout.trim(), expected)
  }
})
