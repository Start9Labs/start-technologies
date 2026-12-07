import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'

const source = join(dirname(fileURLToPath(import.meta.url)), '..', 's9pk.mk')

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 's9pk-make-test-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const bin = join(root, 'bin')
  for (const directory of [bin, join(root, 'startos', 'manifest')]) {
    mkdirSync(directory, { recursive: true })
  }
  writeFileSync(
    join(root, 'startos', 'manifest', 'index.ts'),
    "id: 'example'\n",
  )
  writeFileSync(join(root, 'startos', 'index.ts'), 'original source')
  writeFileSync(join(root, 'Dockerfile'), 'FROM scratch\n')
  writeFileSync(join(root, 'tsconfig.json'), '{}')
  writeFileSync(join(root, 'package.json'), '{}')
  writeFileSync(join(root, 'package-lock.json'), '{}')
  const sdk = join(root, 'node_modules/@start9labs/start-sdk')
  mkdirSync(sdk, { recursive: true })
  for (const script of ['check-cli.mjs', 'pack.mjs', 'preview-branch.mjs'])
    symlinkSync(join(dirname(source), script), join(sdk, script))
  writeFileSync(
    join(root, 'Makefile'),
    `TS_CHECK := echo typecheck >> steps
FORMAT := echo format >> steps
JS_BUNDLE := mkdir -p javascript && node -e 'const fs = require("node:fs"); fs.writeFileSync("javascript/index.js", "module.exports=" + JSON.stringify({manifest: {sharedVolumes: false}, source: fs.readFileSync("startos/index.ts", "utf8")}))' && echo bundle >> steps
include ${source}
`,
  )
  writeFileSync(
    join(bin, 'start-cli'),
    `#!${process.execPath}
const fs = require('node:fs')
const readBundle = () => require(require('node:path').resolve('javascript/index.js'))
const readIngredients = () => JSON.parse(readBundle().source).ingredients
const args = process.argv.slice(2)
fs.appendFileSync('calls', JSON.stringify(args) + '\\n')
if (args[0] === '-H') args.splice(0, 2)
if (args.join(' ') === 's9pk list-ingredients') {
  console.log('javascript/index.js startos/manifest/index.ts')
  if (process.env.DYNAMIC_INGREDIENTS) {
    if (fs.existsSync('javascript/index.js')) {
      console.log(readIngredients().join('\\n'))
    }
  } else {
    console.log('Dockerfile')
  }
  process.exitCode = Number(process.env.LIST_STATUS || 0)
} else if (args.join(' ') === 'init-key') {
  process.exit(Number(process.env.INIT_STATUS || 0))
} else if (args.join(' ') === 'server device-info --format json') {
  console.log(JSON.stringify({ hardware: { arch: process.env.ARCH || 'aarch64' } }))
  process.exit(Number(process.env.DEVICE_STATUS || 0))
} else if (args[0] === 's9pk' && args[1] === 'inspect') {
  console.log(JSON.stringify({ title: 'Example', version: '1.0.0', images: {}, sdkVersion: 'test', gitHash: 'test' }))
} else if (args[0] === 's9pk' && args[1] === 'pack') {
  if (process.env.DYNAMIC_INGREDIENTS) {
    if (readIngredients().some(path => !fs.existsSync(path))) {
      console.error('Missing current ingredient')
      process.exit(1)
    }
  }
  process.exitCode = Number(process.env.PACK_STATUS || 0)
  if (!process.exitCode) {
    const output = args[args.indexOf('-o') + 1]
    fs.writeFileSync(output, JSON.stringify({
      arch: args.find(arg => arg.startsWith('--arch='))?.slice(7),
      variant: process.env.VARIANT || '',
      bundle: readBundle().source,
      preview: fs.existsSync('javascript/.startos-preview'),
    }))
  }
} else if (args[0] === 's9pk' && args[1] === 'sign') {
  fs.readFileSync(args[2])
  process.exitCode = Number(process.env.SIGN_STATUS || 0)
} else if (args[0] === 'package' && args[1] === 'install') {
  fs.copyFileSync(args[args.indexOf('-s') + 1], 'installed')
  process.exitCode = Number(process.env.INSTALL_STATUS || 0)
} else {
  console.error('Unexpected start-cli invocation: ' + args.join(' '))
  process.exitCode = 1
}
`,
  )
  chmodSync(join(bin, 'start-cli'), 0o755)
  return {
    root,
    make(env = {}, args = ['install']) {
      return spawnSync('make', ['--no-print-directory', ...args], {
        cwd: root,
        encoding: 'utf8',
        env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, ...env },
      })
    },
    calls() {
      return readFileSync(join(root, 'calls'), 'utf8')
        .trim()
        .split('\n')
        .map(line => JSON.parse(line))
    },
    installed() {
      return JSON.parse(readFileSync(join(root, 'installed'), 'utf8'))
    },
    stale(name) {
      utimesSync(join(root, name), new Date(0), new Date(0))
    },
  }
}

test('parallel capability checks wait for dependency checks and do not run after dependency failure', t => {
  const f = fixture(t)
  writeFileSync(
    join(f.root, 'Makefile'),
    readFileSync(join(f.root, 'Makefile'), 'utf8') +
      '\ncheck-deps:\n\t@sleep 0.1; echo "dependency check failed"; exit 1\n',
  )
  mkdirSync(join(f.root, 'javascript'))
  writeFileSync(
    join(f.root, 'javascript/index.js'),
    'module.exports={manifest:{sharedVolumes:true}}',
  )
  const result = f.make({}, ['-j8', 'check-cli'])
  assert.notEqual(result.status, 0)
  assert.match(
    result.stdout,
    /dependency check failed/,
    result.stdout + result.stderr,
  )
  assert.ok(!f.calls().some(args => args[0] === '--version'))
})

function succeeds(result) {
  assert.equal(result.status, 0, result.stdout + result.stderr)
}

for (const arch of ['x86_64', 'aarch64', 'riscv64']) {
  test(`install builds only the server's ${arch} architecture from a clean package`, t => {
    const f = fixture(t)
    succeeds(f.make({ ARCH: arch }))
    assert.deepEqual(f.installed(), {
      arch,
      variant: '',
      bundle: 'original source',
      preview: false,
    })
    assert.deepEqual(
      readdirSync(f.root).filter(name => name.endsWith('.s9pk')),
      [`example_${arch}.s9pk`],
    )
    assert.deepEqual(f.calls().at(-1), [
      'package',
      'install',
      '--trust',
      '-s',
      `example_${arch}.s9pk`,
    ])
  })
}

for (const host of ['prod', 'https://server.local:8443', '']) {
  for (const source of ['environment', 'command line']) {
    test(`install uses ${JSON.stringify(host)} from the ${source} for lookup and trusted installation`, t => {
      const f = fixture(t)
      const env = source === 'environment' ? { HOST: host } : {}
      const args =
        source === 'command line' ? ['install', `HOST=${host}`] : ['install']
      succeeds(f.make(env, args))
      const hostArgs = host ? ['-H', host] : []
      assert.deepEqual(
        f.calls().find(args => args.includes('device-info')),
        [...hostArgs, 'server', 'device-info', '--format', 'json'],
      )
      assert.deepEqual(f.calls().at(-1), [
        ...hostArgs,
        'package',
        'install',
        '--trust',
        '-s',
        'example_aarch64.s9pk',
      ])
      assert.ok(
        f
          .calls()
          .filter(args => args[1] === 'pack')
          .every(args => !args.includes('-H')),
      )
    })
  }
}

test('install reuses an up-to-date artifact without repacking or rebundling', t => {
  const f = fixture(t)
  succeeds(f.make({}, ['example_aarch64.s9pk']))
  succeeds(f.make())
  assert.equal(f.calls().filter(args => args[1] === 'pack').length, 1)
  assert.equal(
    readFileSync(join(f.root, 'steps'), 'utf8'),
    'typecheck\nformat\nbundle\n',
  )
  assert.equal(f.calls().filter(args => args[1] === 'install').length, 1)
})

test('install rebuilds changed TypeScript through the existing build gates', t => {
  const f = fixture(t)
  succeeds(f.make({}, ['example_aarch64.s9pk']))
  f.stale('example_aarch64.s9pk')
  f.stale('javascript/index.js')
  writeFileSync(join(f.root, 'startos', 'index.ts'), 'changed source')
  succeeds(f.make())
  assert.equal(f.installed().bundle, 'changed source')
  assert.equal(f.calls().filter(args => args[1] === 'pack').length, 2)
  assert.equal(
    readFileSync(join(f.root, 'steps'), 'utf8'),
    'typecheck\nformat\nbundle\ntypecheck\nformat\nbundle\n',
  )
})

test('install repacks changed non-TypeScript ingredients without rebundling', t => {
  const f = fixture(t)
  succeeds(f.make({}, ['example_aarch64.s9pk']))
  f.stale('example_aarch64.s9pk')
  writeFileSync(join(f.root, 'Dockerfile'), 'FROM changed\n')
  succeeds(f.make())
  assert.equal(f.calls().filter(args => args[1] === 'pack').length, 2)
  assert.equal(
    readFileSync(join(f.root, 'steps'), 'utf8'),
    'typecheck\nformat\nbundle\n',
  )
})

for (const variantSource of ['default', 'environment', 'command line']) {
  test(`install builds and installs the ${variantSource} VARIANT, ignoring other artifacts`, t => {
    const f = fixture(t)
    for (const name of [
      'example.s9pk',
      variantSource === 'default'
        ? 'example_gpu_aarch64.s9pk'
        : 'example_aarch64.s9pk',
      'example_gpu_x86_64.s9pk',
    ]) {
      writeFileSync(join(f.root, name), 'unrelated artifact')
    }
    const env = variantSource === 'environment' ? { VARIANT: 'gpu' } : {}
    const args =
      variantSource === 'command line'
        ? ['install', 'VARIANT=gpu']
        : ['install']
    succeeds(f.make(env, args))
    assert.deepEqual(f.installed(), {
      arch: 'aarch64',
      variant: variantSource === 'default' ? '' : 'gpu',
      bundle: 'original source',
      preview: false,
    })
    assert.deepEqual(f.calls().at(-1), [
      'package',
      'install',
      '--trust',
      '-s',
      variantSource === 'default'
        ? 'example_aarch64.s9pk'
        : 'example_gpu_aarch64.s9pk',
    ])
  })
}

for (const [name, env] of [
  ['signing key initialization', { INIT_STATUS: '1' }],
  ['device lookup', { DEVICE_STATUS: '1' }],
  ['packing', { PACK_STATUS: '1' }],
]) {
  test(`${name} failure prevents installation`, t => {
    const f = fixture(t)
    assert.notEqual(f.make(env).status, 0)
    assert.equal(
      f.calls().some(args => args[1] === 'install'),
      false,
    )
  })
}

test('a failed rebuild does not install a stale artifact', t => {
  const f = fixture(t)
  succeeds(f.make({}, ['example_aarch64.s9pk']))
  f.stale('example_aarch64.s9pk')
  assert.notEqual(f.make({ PACK_STATUS: '1' }).status, 0)
  assert.equal(
    f.calls().some(args => args[1] === 'install'),
    false,
  )
})

test('installation failures propagate', t => {
  const f = fixture(t)
  assert.notEqual(f.make({ INSTALL_STATUS: '1' }).status, 0)
  assert.equal(
    f.calls().some(args => args[1] === 'install'),
    true,
  )
})

test('universal builds even when a file has the target name', t => {
  const f = fixture(t)
  writeFileSync(join(f.root, 'universal'), 'target name collision')
  succeeds(f.make({}, ['universal']))
  assert.equal(f.calls().filter(args => args[1] === 'pack').length, 1)
})

test('publish runs even when a file has the target name', t => {
  const f = fixture(t)
  writeFileSync(join(f.root, 'publish'), 'target name collision')
  const result = f.make({}, ['-n', 'publish', 'TARGETS='])
  succeeds(result)
  assert.match(result.stdout, /start-cli s9pk publish/)
})

test('sign builds all architectures and endorses every local package with the identity key', t => {
  const f = fixture(t)
  writeFileSync(join(f.root, 'example older.s9pk'), 'existing artifact')
  writeFileSync(join(f.root, 'sign'), 'target name collision')
  succeeds(f.make({ HOST: 'prod' }, ['sign']))
  assert.deepEqual(
    f.calls().filter(args => args[1] === 'sign'),
    [
      ['s9pk', 'sign', 'example older.s9pk'],
      ['s9pk', 'sign', 'example_aarch64.s9pk'],
      ['s9pk', 'sign', 'example_riscv64.s9pk'],
      ['s9pk', 'sign', 'example_x86_64.s9pk'],
    ],
  )
  assert.equal(f.calls().filter(args => args[1] === 'pack').length, 3)
  assert.equal(f.calls().filter(args => args[0] === 'init-key').length, 1)
  assert.equal(
    f.calls().some(args => args.includes('-H') || args[0] === 'package'),
    false,
  )
})

test('sign respects build target and variant overrides and reuses existing artifacts', t => {
  const f = fixture(t)
  const args = ['sign', 'TARGETS=universal', 'VARIANT=gpu']
  succeeds(f.make({}, args))
  succeeds(f.make({}, args))
  assert.deepEqual(
    f.calls().filter(args => args[1] === 'sign'),
    [
      ['s9pk', 'sign', 'example_gpu.s9pk'],
      ['s9pk', 'sign', 'example_gpu.s9pk'],
    ],
  )
  assert.equal(f.calls().filter(args => args[1] === 'pack').length, 1)
})

for (const [name, env] of [
  ['identity key initialization', { INIT_STATUS: '1' }],
  ['packing', { PACK_STATUS: '1' }],
]) {
  test(`${name} failure prevents signing`, t => {
    const f = fixture(t)
    assert.notEqual(f.make(env, ['sign']).status, 0)
    assert.equal(
      f.calls().some(args => args[1] === 'sign'),
      false,
    )
  })
}

test('signing failures propagate and stop before signing the next package', t => {
  const f = fixture(t)
  assert.notEqual(f.make({ SIGN_STATUS: '1' }, ['sign']).status, 0)
  assert.equal(f.calls().filter(args => args[1] === 'sign').length, 1)
})

test('build gate failures prevent packing and installation', t => {
  const f = fixture(t)
  assert.notEqual(f.make({}, ['install', 'TS_CHECK=false']).status, 0)
  assert.equal(
    f.calls().some(args => ['pack', 'install'].includes(args[1])),
    false,
  )
})

for (const target of ['x86', 'universal']) {
  for (const removed of [
    'image/Dockerfile',
    'image',
    'dependency.svg',
    'dependency.s9pk',
  ]) {
    test(`${target} builds on the first attempt after removing ${removed} from the manifest`, t => {
      const f = fixture(t)
      const env = { DYNAMIC_INGREDIENTS: '1' }
      const output = target === 'x86' ? 'example_x86_64.s9pk' : 'example.s9pk'
      mkdirSync(join(f.root, 'image'))
      writeFileSync(join(f.root, 'image', 'Dockerfile'), 'FROM scratch\n')
      writeFileSync(join(f.root, 'dependency.svg'), 'synthetic icon')
      writeFileSync(join(f.root, 'dependency.s9pk'), 'synthetic dependency')
      writeFileSync(
        join(f.root, 'startos', 'index.ts'),
        JSON.stringify({ ingredients: [removed] }),
      )
      succeeds(f.make(env, [target]))
      f.stale('javascript/index.js')
      f.stale(output)
      rmSync(join(f.root, removed), { recursive: true })
      const updated = JSON.stringify({ ingredients: [] })
      writeFileSync(join(f.root, 'startos', 'index.ts'), updated)
      succeeds(f.make(env, [target]))
      assert.equal(
        JSON.parse(readFileSync(join(f.root, output), 'utf8')).bundle,
        updated,
      )
      assert.equal(f.calls().filter(args => args[1] === 'pack').length, 2)
      succeeds(f.make(env, [target]))
      assert.equal(f.calls().filter(args => args[1] === 'pack').length, 2)
      assert.equal(
        readFileSync(join(f.root, 'steps'), 'utf8'),
        'typecheck\nformat\nbundle\ntypecheck\nformat\nbundle\n',
      )
    })
  }
}

for (const target of ['x86', 'universal']) {
  test(`${target} fails when the current manifest still requires a missing ingredient`, t => {
    const f = fixture(t)
    const env = { DYNAMIC_INGREDIENTS: '1' }
    writeFileSync(
      join(f.root, 'startos', 'index.ts'),
      JSON.stringify({ ingredients: ['Dockerfile'] }),
    )
    succeeds(f.make(env, [target]))
    f.stale(target === 'x86' ? 'example_x86_64.s9pk' : 'example.s9pk')
    rmSync(join(f.root, 'Dockerfile'))
    assert.notEqual(f.make(env, [target]).status, 0)
  })
}

for (const target of ['x86', 'universal']) {
  test(`${target} fails closed on a partial ingredient-list failure`, t => {
    const f = fixture(t)
    succeeds(f.make({}, [target]))
    const packs = f.calls().filter(args => args[1] === 'pack').length
    const result = f.make({ LIST_STATUS: '9' }, [target])
    assert.notEqual(result.status, 0)
    assert.match(result.stderr, /list-ingredients.*failed/)
    assert.equal(f.calls().filter(args => args[1] === 'pack').length, packs)
  })
}

test('switching between master and preview branches repacks and toggles the preview marker', t => {
  const f = fixture(t)
  const git = (...args) => {
    const res = spawnSync('git', args, { cwd: f.root, encoding: 'utf8' })
    assert.equal(res.status, 0, res.stderr)
  }
  git('init', '-q', '-b', 'master')
  git('config', 'user.email', 'test@example.com')
  git('config', 'user.name', 'Test')
  git('add', 'startos/manifest/index.ts')
  git('commit', '-qm', 'init')

  succeeds(f.make({}, ['x86']))
  assert.equal(
    JSON.parse(readFileSync(join(f.root, 'example_x86_64.s9pk'), 'utf8'))
      .preview,
    false,
  )

  f.stale('example_x86_64.s9pk')
  git('switch', '-qc', 'preview')
  succeeds(f.make({}, ['x86']))
  assert.equal(
    JSON.parse(readFileSync(join(f.root, 'example_x86_64.s9pk'), 'utf8'))
      .preview,
    true,
  )

  f.stale('example_x86_64.s9pk')
  git('switch', '-q', 'master')
  succeeds(f.make({}, ['x86']))
  assert.equal(
    JSON.parse(readFileSync(join(f.root, 'example_x86_64.s9pk'), 'utf8'))
      .preview,
    false,
  )
})
