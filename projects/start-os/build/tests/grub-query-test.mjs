import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { execFileSync, spawnSync } from 'node:child_process'
import test from 'node:test'

const binary = '/output/startos-grub-query'
test('corresponding source contains native query, patch and exact compile recipe', () => {
  const archive = '/output/startos-source.tar.gz'
  const extract = name =>
    execFileSync('tar', ['-xOzf', archive, `./${name}`], { encoding: 'utf8' })
  assert.match(extract('grub-core/kern/emu/query.c'), /grub_emu_query_finish/)
  assert.match(
    extract('debian/patches/startos-read-only-query.patch'),
    /get_default_entry_index/,
  )
  assert.match(extract('startos-query-build.sh'), /--with-platform=emu/)
  assert.match(extract('COPYING'), /GNU GENERAL PUBLIC LICENSE/)
})
function fixture(t) {
  const root = fs.mkdtempSync('/query/menu-')
  fs.chmodSync(root, 0o700)
  const output = path.join(root, 'result')
  fs.mkdirSync(output, { mode: 0o700 })
  const first = path.join(root, 'old kernel')
  const second = path.join(root, 'new-kernel')
  fs.writeFileSync(first, 'metadata-only first\n')
  fs.writeFileSync(second, 'metadata-only second\n')
  const entries = `
menuentry 'first Linux' --id first {
  linux '${first}' marker=first
}
menuentry 'second Linux' --id second {
  linux '${second}' marker=second 'quoted=two words'
}
submenu 'Advanced' --id advanced {
  menuentry 'nested Linux' --id nested {
    linux '${first}' marker=nested
  }
}
`
  const config = text => fs.writeFileSync(path.join(root, 'grub.cfg'), text)
  const run = (extra = [], directory = output, operation = 'query-linux') =>
    spawnSync(
      binary,
      [
        '--root=host',
        `--directory=${root}`,
        '--device-map=/dev/null',
        `--${operation}=${directory}`,
        ...extra,
      ],
      { encoding: 'utf8', timeout: 10000, stdio: ['ignore', 'pipe', 'pipe'] },
    )
  const read = name => fs.readFileSync(path.join(output, name))
  t.after(() => fs.rmSync(root, { recursive: true, force: true }))
  const permanent = (extra = []) => run(extra, output, 'query-permanent-linux')
  return { root, output, first, second, entries, config, run, permanent, read }
}
test('native hostfs errors return negative counts without changing destination bytes', t => {
  const f = fixture(t)
  const result = spawnSync(
    '/output/grub-hostfs-read-test',
    [f.first, f.output],
    { encoding: 'utf8', timeout: 10000 },
  )
  assert.equal(result.error, undefined)
  assert.equal(result.signal, null, result.stderr)
  assert.equal(result.status, 0, result.stderr)
})
function configurations(f) {
  return f
    .read('configuration-paths')
    .toString()
    .split('\0')
    .filter(Boolean)
    .map((name, index) => ({ name, bytes: f.read(`configuration-${index}`) }))
}
function createEnvironment(file, assignments = []) {
  execFileSync('/usr/bin/grub-editenv', [file, 'create'])
  if (assignments.length)
    execFileSync('/usr/bin/grub-editenv', [file, 'set', ...assignments])
  return fs.readFileSync(file)
}
function signEnvironment(f, file) {
  const home = path.join(f.root, 'gnupg')
  fs.mkdirSync(home, { mode: 0o700 })
  const gpg = args =>
    execFileSync(
      '/usr/bin/gpg',
      [
        '--homedir',
        home,
        '--batch',
        '--pinentry-mode',
        'loopback',
        '--passphrase',
        '',
        ...args,
      ],
      { timeout: 120000, stdio: ['ignore', 'pipe', 'pipe'] },
    )
  try {
    gpg([
      '--quick-generate-key',
      'GRUB fixture <query@example.invalid>',
      'rsa2048',
      'sign',
      '0',
    ])
    fs.writeFileSync(path.join(f.root, 'environment.pub'), gpg(['--export']))
    gpg(['--digest-algo', 'SHA256', '--detach-sign', file])
  } finally {
    execFileSync('/usr/bin/gpgconf', ['--homedir', home, '--kill', 'all'])
  }
  return path.join(f.root, 'environment.pub')
}
function nativeHeader(defaultEntry = 'saved', settings = {}) {
  return execFileSync('/etc/grub.d/00_header', [], {
    encoding: 'utf8',
    env: {
      ...process.env,
      pkgdatadir: '/usr/share/grub',
      GRUB_DEFAULT: defaultEntry,
      GRUB_TIMEOUT: '0',
      GRUB_TERMINAL_INPUT: 'console',
      GRUB_TERMINAL_OUTPUT: 'console',
      ...settings,
    },
  })
}
function startosGrubScript(name) {
  const postinst = fs.readFileSync('/startos-postinst', 'utf8')
  const start = `cat > /etc/grub.d/${name} <<-'GRUBEOF'\n`
  const begin = postinst.indexOf(start)
  assert.notEqual(begin, -1)
  const end = postinst.indexOf('\n\tGRUBEOF', begin + start.length)
  assert.notEqual(end, -1)
  return execFileSync('/bin/sh', [], {
    input: postinst.slice(begin + start.length, end).replace(/^\t/gm, ''),
    encoding: 'utf8',
  })
}
for (const [name, configuration, message] of [
  [
    'graphical header',
    f => {
      fs.mkdirSync(path.join(f.root, 'fonts'))
      fs.copyFileSync(
        '/usr/share/grub/unicode.pf2',
        path.join(f.root, 'fonts/unicode.pf2'),
      )
      return nativeHeader('0', { GRUB_TERMINAL_OUTPUT: 'gfxterm' })
    },
    /no suitable video mode/i,
  ],
  [
    'conditional serial',
    () => startosGrubScript('01_serial'),
    /can't find command.*serial/i,
  ],
  [
    'installer search without a device',
    () => startosGrubScript('07_startos_installer'),
    /no such device/i,
  ],
]) {
  test(`unsupported StartOS ${name} refuses a complete query result`, t => {
    const f = fixture(t)
    f.config(configuration(f) + f.entries)
    rejected(f, f.permanent(), message)
  })
}
function environments(f) {
  return f
    .read('environment-paths')
    .toString()
    .split('\0')
    .filter(Boolean)
    .map((name, index) => ({
      name,
      original: f.read(`environment-${index}-original`),
      current: f.read(`environment-${index}-current`),
    }))
}
function expectedEnvironment(f, original, assignments, removed = []) {
  const file = path.join(f.root, 'expected-env')
  fs.writeFileSync(file, original)
  if (assignments.length)
    execFileSync('/usr/bin/grub-editenv', [file, 'set', ...assignments])
  if (removed.length)
    execFileSync('/usr/bin/grub-editenv', [file, 'unset', ...removed])
  return fs.readFileSync(file)
}
function success(f, result, selection = 'native') {
  assert.equal(result.error, undefined)
  assert.equal(result.signal, null)
  assert.equal(result.status, 0, result.stderr)
  assert.equal(result.stdout, '')
  assert.equal(f.read('version').toString(), '1\n')
  assert.equal(f.read('selection').toString(), `${selection}\n`)
  assert.ok(fs.existsSync(path.join(f.output, 'environment-paths')))
  assert.ok(fs.existsSync(path.join(f.output, 'configuration-paths')))
  for (const name of fs.readdirSync(f.output)) {
    assert.equal(fs.statSync(path.join(f.output, name)).mode & 0o777, 0o600)
  }
}
function rejected(f, result, message) {
  assert.equal(result.error, undefined)
  assert.equal(result.signal, null)
  assert.notEqual(result.status, 0)
  assert.match(result.stderr, message)
  assert.equal(fs.existsSync(path.join(f.output, 'version')), false)
}
for (const [label, selector, kernel, chosen] of [
  ['numeric', '1', 'second', 'second'],
  ['title', 'second Linux', 'second', 'second'],
  ['identifier', 'first', 'first', 'first'],
  ['nested identifier', 'advanced>nested', 'first', 'advanced>nested'],
  ['native invalid-selector fallback', '9999', 'first', 'first'],
]) {
  test(`native configured ${label} selection`, t => {
    const f = fixture(t)
    f.config(`set default='${selector}'\n${f.entries}`)
    success(f, f.run())
    assert.deepEqual(f.read('kernel'), fs.readFileSync(f[kernel]))
    assert.equal(f.read('chosen').toString(), chosen)
  })
}
test('compiled query context cannot be forged by configuration variables', t => {
  const f = fixture(t)
  f.config(`set grub_cpu=forged\nset grub_platform=efi\n${f.entries}`)
  success(f, f.run())
  const cpu = process.arch === 'arm64' ? 'arm64' : 'x86_64'
  assert.deepEqual(f.read('context'), Buffer.from(`${cpu}\0emu\0`))
})
test('native parser expands sourced functions and preserves argument bytes', t => {
  const f = fixture(t)
  fs.writeFileSync(
    path.join(f.root, 'settings.cfg'),
    `
set selected=second
set message='two words'
function arguments {
  linux '${f.second}' "value=$message" 'quote="x"' 'slash=\\x' '' 'line=one\ntwo'
}
`,
  )
  f.config(
    `source "$prefix/settings.cfg"\nset default=$selected\nmenuentry First --id first { linux '${f.first}'; }\nmenuentry Second --id second { arguments; }`,
  )
  success(f, f.run())
  assert.deepEqual(
    f.read('arguments'),
    Buffer.from(
      [
        f.second,
        'value=two words',
        'quote="x"',
        'slash=\\x',
        '',
        'line=one\ntwo',
        '',
      ].join('\0'),
    ),
  )
  assert.equal(
    f.read('command-line').toString(),
    '"value=two words" quote=\\"x\\" slash=\\\\x  line=one\ntwo',
  )
})
test('genuine installed header and environment choose saved entry without mutation', t => {
  const f = fixture(t)
  const envFile = path.join(f.root, 'grubenv')
  execFileSync('/usr/bin/grub-editenv', [envFile, 'create'])
  execFileSync('/usr/bin/grub-editenv', [
    envFile,
    'set',
    'saved_entry=advanced>nested',
  ])
  const header = nativeHeader()
  const original = fs.readFileSync(envFile)
  const mtime = fs.statSync(envFile, { bigint: true }).mtimeNs
  f.config(header + f.entries)
  success(f, f.run())
  assert.equal(f.read('chosen').toString(), 'advanced>nested')
  assert.deepEqual(fs.readFileSync(envFile), original)
  assert.equal(fs.statSync(envFile, { bigint: true }).mtimeNs, mtime)
})
test('retained configuration keeps exact logical bytes after source removal', t => {
  const f = fixture(t)
  const text = `# retained comment\r\nset default=second\r\n${f.entries}\n# final comment without newline`
  f.config(text)
  const original = path.join(f.root, 'grub.cfg')
  fs.chmodSync(original, 0o600)
  const mtime = fs.statSync(original, { bigint: true }).mtimeNs
  success(f, f.run())
  assert.equal(fs.statSync(original, { bigint: true }).mtimeNs, mtime)
  assert.equal(fs.statSync(original).mode & 0o777, 0o600)
  fs.unlinkSync(original)
  const [configuration] = configurations(f)
  assert.deepEqual(configuration.bytes, Buffer.from(text))
  assert.ok(configuration.name.endsWith('/grub.cfg'))
  assert.equal(f.read('chosen').toString(), 'second')
})
test('nested native source and dot retain ordered configuration inputs', t => {
  const f = fixture(t)
  const first = `source \"$config_directory/child.cfg\"\n`
  const second = `set default=second\n`
  fs.writeFileSync(path.join(f.root, 'parent.cfg'), first)
  fs.writeFileSync(path.join(f.root, 'child.cfg'), second)
  f.config(`. \"$prefix/parent.cfg\"\n${f.entries}`)
  success(f, f.run())
  const inputs = configurations(f)
  assert.equal(inputs.length, 3)
  assert.deepEqual(
    inputs.slice(1).map(x => x.bytes),
    [Buffer.from(first), Buffer.from(second)],
  )
  assert.ok(inputs[1].name.endsWith('/parent.cfg'))
  assert.ok(inputs[2].name.endsWith('/child.cfg'))
  assert.equal(f.read('chosen').toString(), 'second')
})
test('repeated native source evaluations retain distinct ordered observations', t => {
  const f = fixture(t)
  const text = 'set visits=\"${visits}x\"\n'
  fs.writeFileSync(path.join(f.root, 'repeat.cfg'), text)
  f.config(
    `source \"$prefix/repeat.cfg\"\nsource \"$prefix/repeat.cfg\"\nmenuentry Linux { linux '${f.first}' visits=$visits; }`,
  )
  success(f, f.run())
  assert.equal(f.read('command-line').toString(), 'visits=xx')
  const inputs = configurations(f)
  assert.equal(inputs.length, 3)
  assert.equal(inputs[1].name, inputs[2].name)
  assert.deepEqual(inputs[1].bytes, Buffer.from(text))
  assert.deepEqual(inputs[2].bytes, Buffer.from(text))
})
test('native configuration aliases preserve their opened path and contents', t => {
  const f = fixture(t)
  const text = 'set default=second\n'
  fs.writeFileSync(path.join(f.root, 'target.cfg'), text)
  fs.symlinkSync('target.cfg', path.join(f.root, 'alias.cfg'))
  f.config(`source \"$prefix/alias.cfg\"\n${f.entries}`)
  success(f, f.run())
  const input = configurations(f)[1]
  assert.ok(input.name.endsWith('/alias.cfg'))
  assert.deepEqual(input.bytes, Buffer.from(text))
  assert.equal(fs.readlinkSync(path.join(f.root, 'alias.cfg')), 'target.cfg')
})
test('empty native source produces a retained empty configuration', t => {
  const f = fixture(t)
  fs.writeFileSync(path.join(f.root, 'empty.cfg'), '')
  f.config(`source \"$prefix/empty.cfg\"\n${f.entries}`)
  success(f, f.run())
  assert.equal(configurations(f).length, 2)
  assert.deepEqual(configurations(f)[1].bytes, Buffer.alloc(0))
})
test('native compression filters retain the logical configuration actually parsed', t => {
  const f = fixture(t)
  const text = Buffer.from('set default=second\n# compressed configuration\n')
  const compressed = execFileSync('/usr/bin/gzip', ['-c'], { input: text })
  fs.writeFileSync(path.join(f.root, 'settings.cfg.gz'), compressed)
  f.config(`source \"$prefix/settings.cfg.gz\"\n${f.entries}`)
  success(f, f.run())
  assert.deepEqual(configurations(f)[1].bytes, text)
  assert.deepEqual(
    fs.readFileSync(path.join(f.root, 'settings.cfg.gz')),
    compressed,
  )
  assert.equal(f.read('chosen').toString(), 'second')
})
test('whole native configuration buffer exceeds the ordinary streaming cache limit', t => {
  const f = fixture(t)
  const text = `${'# retained large configuration padding\n'.repeat(32000)}set default=second\n${f.entries}`
  assert.ok(Buffer.byteLength(text) > 1048576)
  f.config(text)
  success(f, f.run())
  assert.deepEqual(configurations(f)[0].bytes, Buffer.from(text))
  assert.equal(f.read('chosen').toString(), 'second')
})
test('native branch selection does not invent unused configuration inputs', t => {
  const f = fixture(t)
  f.config(`if false; then source \"$prefix/unused.cfg\"; fi\n${f.entries}`)
  success(f, f.run())
  assert.equal(configurations(f).length, 1)
})
test('nested configfile boot retains the complete unexecuted parent tail', t => {
  const f = fixture(t)
  const child = `set default=second\n${f.entries}`
  fs.writeFileSync(path.join(f.root, 'boot.cfg'), child)
  const text = `configfile \"$prefix/boot.cfg\"\n${'# unexecuted parent tail\n'.repeat(5000)}nonexistent_parent_tail_command\n`
  f.config(text)
  success(f, f.run())
  const inputs = configurations(f)
  assert.equal(inputs.length, 2)
  assert.deepEqual(inputs[0].bytes, Buffer.from(text))
  assert.deepEqual(inputs[1].bytes, Buffer.from(child))
  assert.equal(f.read('chosen').toString(), 'second')
})
test('native configuration paths retain non-UTF8 and newline bytes', t => {
  const f = fixture(t)
  const name = Buffer.concat([
    Buffer.from(`${f.root}/source-`),
    Buffer.from([255, 10]),
    Buffer.from('.cfg'),
  ])
  const contents = Buffer.from('set default=second\n')
  fs.writeFileSync(name, contents)
  f.config(
    Buffer.concat([
      Buffer.from('source \"'),
      name,
      Buffer.from(`\"\n${f.entries}`),
    ]),
  )
  success(f, f.run())
  assert.ok(f.read('configuration-paths').includes(name))
  assert.deepEqual(f.read('configuration-1'), contents)
  assert.equal(f.read('chosen').toString(), 'second')
})
test('native escaped submenu identifiers retain chosen scope', t => {
  const f = fixture(t)
  f.config(
    `set default='ad>>v>leaf'\nsubmenu Advanced --id 'ad>v' { menuentry Nested --id leaf { linux '${f.first}' nested=yes; } }`,
  )
  success(f, f.run())
  assert.equal(f.read('chosen').toString(), 'ad>>v>leaf')
})
test('native kernel replacement retires previous query loader state', t => {
  const f = fixture(t)
  f.config(
    `menuentry Linux --id linux { linux '${f.first}' old=yes; linux '${f.second}' replacement=yes; }`,
  )
  success(f, f.run())
  assert.deepEqual(f.read('kernel'), fs.readFileSync(f.second))
  assert.deepEqual(
    f.read('arguments'),
    Buffer.from(`${f.second}\0replacement=yes\0`),
  )
})
test('native initrd owner assembles multiple files with its alignment', t => {
  const f = fixture(t)
  const a = path.join(f.root, 'early'),
    b = path.join(f.root, 'initrd')
  fs.writeFileSync(a, Buffer.from([1, 2, 3]))
  fs.writeFileSync(b, Buffer.from([4, 5]))
  f.config(
    `menuentry Linux --id linux { linux '${f.first}'; initrd '${a}' '${b}'; }`,
  )
  success(f, f.run())
  assert.deepEqual(f.read('initrd'), Buffer.from([1, 2, 3, 0, 4, 5]))
})
for (const [label, code, message] of [
  [
    'runtime command failure',
    'nonexistent_runtime_command',
    /unknown command|cannot find command|failed/i,
  ],
  [
    'missing selected kernel',
    "menuentry Missing { linux '/query/absent-kernel'; }",
    /absent-kernel|file not found/i,
  ],
  ['non-Linux entry', 'menuentry Other { true; }', /without a Linux boot/],
  ['empty menu', 'set default=0', /did not select a Linux entry/],
  [
    'malformed configuration',
    'menuentry Broken {',
    /syntax|failed|select a Linux entry/i,
  ],
  ['reboot command', 'reboot', /./],
]) {
  test(`query rejects ${label} without interactive fallback`, t => {
    const f = fixture(t)
    f.config(code)
    rejected(f, f.run(), message)
  })
}
test('errors after loading a kernel cannot commit a successful query', t => {
  const f = fixture(t)
  f.config(
    `menuentry Linux { linux '${f.first}'; nonexistent_runtime_command; }`,
  )
  rejected(f, f.run(), /failed/i)
})
test('save_env and load_env share private native state while source bytes and mtime survive', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, [
    'saved_entry=first',
    'untouched=preserve',
  ])
  const mtime = fs.statSync(file, { bigint: true }).mtimeNs
  f.config(
    `load_env\nset saved_entry=second\nsave_env saved_entry\nunset saved_entry\nload_env saved_entry\nset default=$saved_entry\n${f.entries}`,
  )
  success(f, f.run())
  assert.equal(f.read('chosen').toString(), 'second')
  const [state] = environments(f)
  assert.deepEqual(state.original, original)
  assert.deepEqual(
    state.current,
    expectedEnvironment(f, original, ['saved_entry=second']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
  assert.equal(fs.statSync(file, { bigint: true }).mtimeNs, mtime)
})
test('genuine installed savedefault updates only private environment state', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, ['saved_entry=second'])
  f.config(
    nativeHeader('0') +
      `menuentry First --id first { savedefault; linux '${f.first}' saved=$saved_entry; }`,
  )
  success(f, f.run())
  assert.deepEqual(
    environments(f)[0].current,
    expectedEnvironment(f, original, ['saved_entry=first']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
})
test('authorized record-failure configuration saves and reloads native private state', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file)
  f.config(
    `load_env\nfunction record_failure { set recordfail=1; save_env recordfail; }\nmenuentry Linux { record_failure; unset recordfail; load_env recordfail; linux '${f.first}' recorded=$recordfail; }`,
  )
  success(f, f.run())
  assert.equal(f.read('command-line').toString(), 'recorded=1')
  assert.deepEqual(
    environments(f)[0].current,
    expectedEnvironment(f, original, ['recordfail=1']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
})
test('ordinary native file reads observe private saved environment bytes', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, ['marker=before'])
  expectedEnvironment(f, original, ['marker=after'])
  f.config(
    `load_env\nset marker=after\nsave_env marker\nif cmp "$prefix/grubenv" '${f.root}/expected-env'; then set default=second; else set default=first; fi\n${f.entries}`,
  )
  success(f, f.run())
  assert.equal(f.read('chosen').toString(), 'second')
  assert.deepEqual(fs.readFileSync(file), original)
})
for (const kind of ['hardlink', 'symlink', 'dot-path']) {
  test(`private environment follows native ${kind} aliases`, t => {
    const f = fixture(t)
    const file = path.join(f.root, 'grubenv')
    const original = createEnvironment(file, ['saved_entry=first'])
    let alias = path.join(f.root, 'alias-env')
    if (kind === 'hardlink') fs.linkSync(file, alias)
    else if (kind === 'symlink') fs.symlinkSync(file, alias)
    else {
      fs.mkdirSync(path.join(f.root, 'subdirectory'))
      alias = `${f.root}/subdirectory/../grubenv`
    }
    f.config(
      `load_env\nset saved_entry=second\nsave_env saved_entry\nunset saved_entry\nload_env -f '${alias}'\nset default=$saved_entry\n${f.entries}`,
    )
    success(f, f.run())
    assert.equal(f.read('chosen').toString(), 'second')
    assert.equal(environments(f).length, 1)
    assert.deepEqual(fs.readFileSync(alias), original)
    assert.deepEqual(
      environments(f)[0].current,
      expectedEnvironment(f, original, ['saved_entry=second']),
    )
  })
}
test('identical independent environment files keep separate private state', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv'),
    other = path.join(f.root, 'other-env')
  const original = createEnvironment(file, ['saved_entry=first'])
  fs.writeFileSync(other, original)
  f.config(
    `load_env\nset saved_entry=second\nsave_env saved_entry\nunset saved_entry\nload_env -f '${other}'\nset default=$saved_entry\n${f.entries}`,
  )
  success(f, f.run())
  assert.equal(f.read('chosen').toString(), 'first')
  const states = environments(f)
  assert.equal(states.length, 2)
  assert.deepEqual(
    states.find(x => x.name.endsWith('/other-env')).current,
    original,
  )
  assert.deepEqual(
    states.find(x => x.name.endsWith('/grubenv')).current,
    expectedEnvironment(f, original, ['saved_entry=second']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
  assert.deepEqual(fs.readFileSync(other), original)
})
test('native whitelist reload preserves unrelated runtime variables', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, [
    'marker=before',
    'unrelated=persisted',
  ])
  f.config(
    `load_env\nset marker=after\nsave_env marker\nset unrelated=runtime\nunset marker\nload_env marker\nmenuentry Linux { linux '${f.first}' marker=$marker unrelated=$unrelated; }`,
  )
  success(f, f.run())
  assert.equal(
    f.read('command-line').toString(),
    'marker=after unrelated=runtime',
  )
  assert.deepEqual(
    environments(f)[0].current,
    expectedEnvironment(f, original, ['marker=after']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
})
test('native save preserves empty values and deletes unset names privately', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, [
    'removed=before',
    'empty=before',
    'kept=original',
  ])
  f.config(
    `load_env\nunset removed\nset empty=\nsave_env removed empty\n${f.entries}`,
  )
  success(f, f.run())
  assert.deepEqual(
    environments(f)[0].current,
    expectedEnvironment(f, original, ['empty='], ['removed']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
})
test('save before load creates a private snapshot without altering the source', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, ['saved_entry=first'])
  f.config(
    `set saved_entry=second\nsave_env saved_entry\nunset saved_entry\nload_env\nset default=$saved_entry\n${f.entries}`,
  )
  success(f, f.run())
  assert.equal(f.read('chosen').toString(), 'second')
  assert.deepEqual(environments(f)[0].original, original)
  assert.deepEqual(fs.readFileSync(file), original)
})
test('oversized native save fails without writing the original environment', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, ['marker=original'])
  f.config(
    `load_env\nset marker=changed\nset oversized='${'x'.repeat(2048)}'\nsave_env marker oversized\n${f.entries}`,
  )
  rejected(f, f.run(), /environment block too small/)
  assert.deepEqual(fs.readFileSync(file), original)
})
test('invalid environment bytes reject before any result commitment', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = Buffer.from('not an environment block')
  fs.writeFileSync(file, original)
  f.config(`set marker=changed\nsave_env marker\n${f.entries}`)
  rejected(f, f.run(), /invalid environment block/)
  assert.deepEqual(fs.readFileSync(file), original)
})
test('verified environment file wrappers retain private source identity', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, ['saved_entry=first'])
  const key = signEnvironment(f, file)
  f.config(
    `trust --skip-sig '${key}'\nset check_signatures=enforce\nload_env\nset saved_entry=second\nsave_env saved_entry\nunset saved_entry\nload_env --skip-sig\nset default=$saved_entry\nset check_signatures=no\n${f.entries}`,
  )
  success(f, f.run())
  assert.equal(f.read('chosen').toString(), 'second')
  assert.deepEqual(environments(f)[0].original, original)
  assert.deepEqual(
    environments(f)[0].current,
    expectedEnvironment(f, original, ['saved_entry=second']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
})
test('native signature verification sees private modified bytes rather than unchanged originals', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, ['saved_entry=first'])
  const key = signEnvironment(f, file)
  f.config(
    `trust --skip-sig '${key}'\nset check_signatures=enforce\nload_env\nset saved_entry=second\nsave_env saved_entry\nload_env\nset check_signatures=no\n${f.entries}`,
  )
  rejected(f, f.run(), /signature|verification/i)
  assert.deepEqual(fs.readFileSync(file), original)
})
test('generic native one-shot evaluation exports both states without consuming live intent', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, [
    'saved_entry=first',
    'next_entry=second',
  ])
  f.config(
    nativeHeader() +
      `menuentry First --id first { savedefault; linux '${f.first}'; }\nmenuentry Second --id second { savedefault; linux '${f.second}'; }`,
  )
  success(f, f.run())
  assert.equal(f.read('chosen').toString(), 'second')
  assert.deepEqual(environments(f)[0].original, original)
  assert.deepEqual(
    environments(f)[0].current,
    expectedEnvironment(f, original, ['next_entry=']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
})
for (const [label, selector, expected, kernel] of [
  ['numeric default', '1', 'second', 'second'],
  ['title default', 'first Linux', 'first', 'first'],
  ['saved nested default', 'saved', 'advanced>nested', 'first'],
]) {
  test(`permanent query preserves ${label} despite pending one-shot intent`, t => {
    const f = fixture(t)
    const file = path.join(f.root, 'grubenv')
    const original = createEnvironment(file, [
      'saved_entry=advanced>nested',
      'next_entry=missing-one-shot',
    ])
    const mtime = fs.statSync(file, { bigint: true }).mtimeNs
    f.config(nativeHeader(selector) + f.entries)
    success(f, f.permanent(), 'permanent')
    assert.equal(f.read('chosen').toString(), expected)
    assert.deepEqual(f.read('kernel'), fs.readFileSync(f[kernel]))
    assert.deepEqual(environments(f)[0].original, original)
    assert.deepEqual(environments(f)[0].current, original)
    assert.deepEqual(fs.readFileSync(file), original)
    assert.equal(fs.statSync(file, { bigint: true }).mtimeNs, mtime)
  })
}
test('permanent query keeps selected arguments and native initrd assembly', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, ['next_entry=second'])
  const early = path.join(f.root, 'early')
  const initrd = path.join(f.root, 'main')
  fs.writeFileSync(early, 'EARLY')
  fs.writeFileSync(initrd, 'MAIN')
  f.config(
    nativeHeader('first') +
      `menuentry First --id first { linux '${f.first}' 'value=two words' '' 'slash=\\x'; initrd '${early}' '${initrd}'; }\nmenuentry Second --id second { linux '${f.second}' one-shot; }`,
  )
  success(f, f.permanent(), 'permanent')
  assert.equal(f.read('chosen').toString(), 'first')
  assert.deepEqual(
    f.read('arguments'),
    Buffer.from([f.first, 'value=two words', '', 'slash=\\x', ''].join('\0')),
  )
  assert.equal(
    f.read('command-line').toString(),
    '"value=two words"  slash=\\\\x',
  )
  assert.deepEqual(f.read('initrd'), Buffer.from('EARLY\0\0\0MAIN'))
  assert.deepEqual(environments(f)[0].current, original)
  assert.deepEqual(fs.readFileSync(file), original)
})
test('permanent one-shot exclusion survives assignment unset and nested configfile contexts', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, [
    'saved_entry=first',
    'next_entry=second',
  ])
  fs.writeFileSync(
    path.join(f.root, 'child.cfg'),
    `unset next_entry\nload_env next_entry saved_entry\nset next_entry=second\nif [ -n "$next_entry" ]; then set default=$next_entry; else set default=$saved_entry; fi\n${f.entries}`,
  )
  f.config(
    `set next_entry=second\nexport next_entry\nconfigfile "$prefix/child.cfg"`,
  )
  success(f, f.permanent(), 'permanent')
  assert.equal(f.read('chosen').toString(), 'first')
  assert.equal(configurations(f).length, 2)
  assert.deepEqual(environments(f)[0].current, original)
  assert.deepEqual(fs.readFileSync(file), original)
})
test('permanent query retains genuine savedefault effects without consuming next_entry', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'grubenv')
  const original = createEnvironment(file, [
    'saved_entry=first',
    'next_entry=first',
  ])
  f.config(
    nativeHeader('second') +
      `menuentry First --id first { linux '${f.first}'; }\nmenuentry Second --id second { savedefault; linux '${f.second}'; }`,
  )
  success(f, f.permanent(), 'permanent')
  assert.equal(f.read('chosen').toString(), 'second')
  assert.deepEqual(
    environments(f)[0].current,
    expectedEnvironment(f, original, ['saved_entry=second']),
  )
  assert.deepEqual(fs.readFileSync(file), original)
})
test('native and permanent query operations cannot be combined in either order', t => {
  const f = fixture(t)
  f.config(f.entries)
  rejected(
    f,
    f.run([`--query-permanent-linux=${f.output}`]),
    /specified more than once/,
  )
  rejected(
    f,
    f.permanent([`--query-linux=${f.output}`]),
    /specified more than once/,
  )
})
test('permanent query keeps native runtime errors fatal', t => {
  const f = fixture(t)
  f.config(`missing_permanent_command\n${f.entries}`)
  rejected(f, f.permanent(), /error|command/i)
})
test('unidentified disk-backed environments reject instead of inventing snapshot identity', t => {
  const f = fixture(t)
  const file = path.join(f.root, 'disk-env')
  const original = createEnvironment(file)
  f.config(`loopback owned '${file}'\nload_env -f '(owned)0+2'\n${f.entries}`)
  rejected(f, f.run(), /requires regular hostfs identity/)
  assert.deepEqual(fs.readFileSync(file), original)
})
test('interactive input rejects without reading standard input', t => {
  const f = fixture(t)
  f.config(`read answer\n${f.entries}`)
  rejected(f, f.run(), /requires interactive input/)
})
test('missing secondary initrd cannot become a partial successful result', t => {
  const f = fixture(t)
  f.config(
    `menuentry Linux { linux '${f.first}'; initrd '${f.first}' '/query/missing-initrd'; }`,
  )
  rejected(f, f.run(), /missing-initrd|file not found/)
})
test('result creation never overwrites an existing leaf', t => {
  const f = fixture(t)
  f.config(f.entries)
  fs.writeFileSync(path.join(f.output, 'kernel'), 'retain existing bytes')
  rejected(f, f.run(), /cannot create Linux query result/)
  assert.equal(f.read('kernel').toString(), 'retain existing bytes')
})
test('result directories must be private tmpfs owned by the caller', t => {
  const f = fixture(t)
  f.config(f.entries)
  fs.chmodSync(f.output, 0o755)
  rejected(f, f.run(), /owner-private tmpfs/)
})
test('native partition writes reject before changing an owned disk image', t => {
  const f = fixture(t)
  const disk = Buffer.alloc(4096)
  disk[450] = 0x83
  disk.writeUInt32LE(1, 454)
  disk.writeUInt32LE(7, 458)
  disk[510] = 0x55
  disk[511] = 0xaa
  const image = path.join(f.root, 'disk.img')
  fs.writeFileSync(image, disk)
  f.config(
    `loopback owned '${image}'\nparttool (owned,msdos1) boot+\n${f.entries}`,
  )
  rejected(f, f.run(), /attempted a disk write/)
  assert.deepEqual(fs.readFileSync(image), disk)
})
test('owner-private disk-backed output is rejected before writes', t => {
  const f = fixture(t)
  f.config(f.entries)
  rejected(f, f.run([], '/disk-output'), /owner-private tmpfs/)
})
test('output directory symlinks reject before evaluating configuration', t => {
  const f = fixture(t)
  f.config(f.entries)
  fs.rmdirSync(f.output)
  fs.symlinkSync(f.root, f.output)
  rejected(f, f.run(), /cannot open Linux query directory/)
})
test('dedicated query executable rejects ordinary emulator operation', t => {
  const f = fixture(t)
  f.config(f.entries)
  const result = spawnSync(
    binary,
    ['--root=host', `--directory=${f.root}`, '--device-map=/dev/null'],
    {
      encoding: 'utf8',
      timeout: 10000,
      stdio: ['ignore', 'pipe', 'pipe'],
    },
  )
  rejected(f, result, /requires --query-linux/)
})
test('query refuses kexec mode before evaluating configuration', t => {
  const f = fixture(t)
  f.config(f.entries)
  rejected(f, f.run(['--kexec']), /cannot use kexec/)
})
