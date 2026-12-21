import type { SDKManifest } from '@start9labs/start-core/types'
import { Backups } from '../backup/Backups'
import type { BackupHook } from '../backup/Backups'
import { ExitError, SubContainer } from '../util/SubContainer'

jest.mock('child_process', () => ({
  ...jest.requireActual('child_process'),
  execFile: jest.fn(
    (
      _file: string,
      _args: string[],
      callback: (error: null, stdout: string, stderr: string) => void,
    ) => callback(null, '', ''),
  ),
}))

jest.mock('fs/promises', () => ({
  ...jest.requireActual('fs/promises'),
  mkdir: jest.fn(),
}))

const result = { exitCode: 0, stdout: Buffer.alloc(0), stderr: Buffer.alloc(0) }

afterEach(() => jest.restoreAllMocks())

function fakeSubcontainer() {
  let stopServer: (() => void) | undefined
  const server = new Promise<typeof result>(resolve => {
    stopServer = () => resolve(result)
  })
  const exec = jest.fn(async (command: string[]) => {
    if (command[0] === 'mariadbd') return server
    if (command[0] === 'pkill') stopServer?.()
    return result
  })
  return {
    rootfs: '/tmp/start-sdk-backup-test',
    exec,
    execFail: jest.fn(async (_command: string[]) => result),
  }
}

async function runDumpHook<M extends SDKManifest>(
  backups: Backups<M>,
  hook: 'preBackup' | 'postRestore',
  fake = fakeSubcontainer(),
) {
  jest.spyOn(SubContainer, 'withTemp').mockImplementationOnce((async (
    ...args: unknown[]
  ) => {
    const fn = args[4] as (sub: typeof fake) => Promise<void>
    await fn(fake)
  }) as typeof SubContainer.withTemp)

  const hooks = backups as unknown as Record<typeof hook, BackupHook>
  await hooks[hook]({} as never, {} as never)
  return fake
}

function grantSql(fake: ReturnType<typeof fakeSubcontainer>) {
  const command = fake.execFail.mock.calls
    .map(([c]) => c)
    .find(c => c.includes('-e'))
  return command?.[command.indexOf('-e') + 1] ?? ''
}

async function expectLeadingHyphenImport(
  backups: Backups<any>,
  client: 'mysql' | 'mariadb',
) {
  const fake = await runDumpHook(backups, 'postRestore')
  expect(fake.execFail).toHaveBeenCalledWith(
    [
      'sh',
      '-c',
      `exec ${client} -u root --database="$1" < "$2"`,
      'sh',
      '--help',
      '/tmp/db.sql',
    ],
    expect.objectContaining({ user: 'root', timeout: null }),
  )
}

describe('MySQL and MariaDB dump restore', () => {
  beforeEach(() => {
    jest.clearAllMocks()
    jest.useFakeTimers()
  })

  afterEach(() => {
    jest.clearAllTimers()
    jest.useRealTimers()
  })

  test('keeps the MySQL engine discriminator for compatibility', () => {
    const config = {
      imageId: 'database',
      dbVolume: 'database',
      datadir: '/var/lib/mysql',
      database: 'app',
      user: 'app',
      password: 'secret',
    }
    const mysql = { ...config, engine: 'mysql' as const }
    const mariadb = { ...config }

    Backups.withMysqlDump<any>(mysql)
    Backups.withMariadbDump<any>(mariadb)
    // @ts-expect-error MariaDB configurations use withMariadbDump.
    Backups.withMysqlDump<any>({ ...mariadb, engine: 'mariadb' })
    // @ts-expect-error withMariadbDump selects the engine.
    Backups.withMariadbDump<any>({ ...mariadb, engine: 'mariadb' })
  })

  test('binds a leading-hyphen MySQL database as the import database', async () => {
    await expectLeadingHyphenImport(
      Backups.withMysqlDump<any>({
        imageId: 'database',
        dbVolume: 'database',
        datadir: '/var/lib/mysql',
        database: '--help',
        user: 'app',
        password: 'secret',
        engine: 'mysql',
      }),
      'mysql',
    )
  })

  test('binds a leading-hyphen MariaDB database as the import database', async () => {
    await expectLeadingHyphenImport(
      Backups.withMariadbDump<any>({
        imageId: 'database',
        dbVolume: 'database',
        datadir: '/var/lib/mysql',
        database: '--help',
        user: 'app',
        password: 'secret',
      }),
      'mariadb',
    )
  })

  test('MariaDB restore leaves no passwordless account', async () => {
    const fake = await runDumpHook(
      Backups.withMariadbDump<any>({
        imageId: 'database',
        dbVolume: 'database',
        datadir: '/var/lib/mysql',
        database: 'app',
        user: 'app',
        password: 'secret',
      }),
      'postRestore',
    )
    expect(fake.execFail).toHaveBeenCalledWith(
      [
        'mariadb-install-db',
        '--user=mysql',
        '--datadir=/var/lib/mysql',
        '--skip-test-db',
        '--auth-root-authentication-method=normal',
      ],
      { user: 'root', timeout: null },
    )
    const sql = grantSql(fake)
    const drop = sql.indexOf(
      "DELETE FROM mysql.global_priv WHERE User = 'root' AND Host <> 'localhost'; FLUSH PRIVILEGES;",
    )
    expect(drop).toBeGreaterThanOrEqual(0)
    expect(drop).toBeLessThan(
      sql.indexOf("CREATE USER IF NOT EXISTS 'root'@'%'"),
    )
  })

  test.each([
    [
      'MySQL',
      Backups.withMysqlDump<any>({
        imageId: 'database',
        dbVolume: 'database',
        datadir: '/var/lib/mysql',
        database: 'app',
        user: 'app',
        password: 'secret',
        engine: 'mysql',
      }),
    ],
    [
      'MariaDB',
      Backups.withMariadbDump<any>({
        imageId: 'database',
        dbVolume: 'database',
        datadir: '/var/lib/mysql',
        database: 'app',
        user: 'app',
        password: 'secret',
      }),
    ],
  ])('%s restore creates TCP-reachable accounts', async (_, backups) => {
    const sql = grantSql(await runDumpHook(backups, 'postRestore'))
    for (const account of ["'app'@'localhost'", "'app'@'%'", "'root'@'%'"]) {
      expect(sql).toContain(`CREATE USER IF NOT EXISTS ${account}`)
    }
    expect(sql).toContain("GRANT ALL ON `app`.* TO 'app'@'%';")
    expect(sql).toContain(
      "GRANT ALL PRIVILEGES ON *.* TO 'root'@'%' WITH GRANT OPTION;",
    )
  })
})

const pgBackups = Backups.withPgDump<SDKManifest>({
  imageId: 'database',
  dbVolume: 'database',
  mountpoint: '/var/lib/postgresql',
  pgdataPath: '/data',
  database: 'app',
  user: 'app',
  password: null,
})

const mysqlBackups = Backups.withMysqlDump<SDKManifest>({
  imageId: 'database',
  dbVolume: 'database',
  datadir: '/var/lib/mysql',
  database: 'app',
  user: 'app',
  password: null,
  mysqldOptions: ['--skip-log-error'],
})

const pgStart = ([program, action]: string[]) =>
  program === 'pg_ctl' && action === 'start'
const mysqlStart = (argv: string[]) => argv.includes('--daemonize')

test.each([
  ['preBackup', 'pg_dump'],
  ['postRestore', 'pg_restore'],
] as const)('redirects PostgreSQL output in %s', async (hook, binary) => {
  const fake = await runDumpHook(pgBackups, hook)
  const commands = fake.execFail.mock.calls.map(([argv]) => argv)
  const pgCtl = commands.find(pgStart)
  expect(pgCtl?.[pgCtl.indexOf('-l') + 1]).toBe('/tmp/postgres.log')
  expect(commands.some(([program]) => program === binary)).toBe(true)
})

test.each(['preBackup', 'postRestore'] as const)(
  'redirects MySQL output without overriding its log options in %s',
  async hook => {
    const fake = await runDumpHook(mysqlBackups, hook)
    const launches = fake.execFail.mock.calls
      .map(([argv]) => argv)
      .filter(mysqlStart)
    expect(launches).toEqual([
      [
        'sh',
        '-c',
        'log=$1; shift; exec "$@" > "$log" 2>&1',
        'sh',
        '/tmp/mysqld.log',
        'mysqld',
        '--user=mysql',
        '--datadir=/var/lib/mysql',
        '--bind-address=127.0.0.1',
        '--daemonize',
        '--skip-log-error',
      ],
    ])
  },
)

describe.each([
  {
    name: 'PostgreSQL',
    backups: pgBackups,
    startsServer: pgStart,
    program: 'pg_ctl',
    logFile: '/tmp/postgres.log',
  },
  {
    name: 'MySQL',
    backups: mysqlBackups,
    startsServer: mysqlStart,
    program: 'sh',
    logFile: '/tmp/mysqld.log',
  },
])(
  '$name dump startup failure',
  ({ backups, startsServer, program, logFile }) => {
    test.each(['could not load library', null])(
      'preserves the startup error with log output %s',
      async log => {
        const fake = fakeSubcontainer()
        const failure = new ExitError(program, {
          exitCode: 1,
          exitSignal: null,
          timedOutAfter: null,
          stdout: '',
          stderr: 'could not start server',
        })
        const message = failure.message
        fake.execFail.mockImplementation(async argv => {
          if (startsServer(argv)) throw failure
          if (argv[0] === 'tail') {
            if (log === null) throw new Error('log file unavailable')
            return { ...result, stdout: Buffer.from(`${log}\n`) }
          }
          return result
        })

        const expected = log === null ? message : `${message}\n${log}`
        const startup = runDumpHook(backups, 'preBackup', fake)
        await expect(startup).rejects.toBe(failure)
        expect(failure.message).toBe(expected)
        expect(fake.execFail).toHaveBeenCalledWith(
          ['tail', '-n', '20', logFile],
          { user: 'root' },
        )
      },
    )
  },
)
