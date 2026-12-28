import { InitKind, InitScript } from '@start9labs/start-core/inits'
import * as T from '@start9labs/start-core/types'
import {
  FullProgressTracker,
  PhaseHandle,
} from '@start9labs/start-core/util/FullProgressTracker'
import * as child_process from 'child_process'
import * as fs from 'fs/promises'
import * as path from 'path'

import { Mounts } from '../mainFn/Mounts'
import { Affine, asError } from '../util'
import { CommandOptions, execFile, SubContainer } from '../util/SubContainer'
import { Volume } from '../util/Volume'

const BACKUP_HOST_PATH = '/media/startos/backup'
const BACKUP_VOLUMES_PATH = `${BACKUP_HOST_PATH}/volumes`
const BACKUP_CONTAINER_MOUNT = '/backup-target'
const MARIADB_SHUTDOWN_TIMEOUT = 120_000

const sleep = (ms: number) => new Promise(r => setTimeout(r, ms))

const settles = (p: Promise<unknown>, ms: number) =>
  Promise.race([
    p.then(() => true),
    new Promise<boolean>(r => setTimeout(() => r(false), ms)),
  ])

async function withLogTail<M extends T.SDKManifest>(
  sub: SubContainer<M>,
  logFile: string,
  e: unknown,
): Promise<Error> {
  const error = asError(e)
  const tail = await sub
    .execFail(['tail', '-n', '20', logFile], { user: 'root' })
    .then(
      ({ stdout }) => String(stdout).trim(),
      () => '',
    )
  if (tail) error.message += `\n${tail}`
  return error
}

/** A password value, or a function that returns one. Functions are resolved when a backup or restore hook runs. */
export type LazyPassword = string | (() => string | Promise<string>) | null

async function resolvePassword(pw: LazyPassword): Promise<string | null> {
  if (pw === null) return null
  return typeof pw === 'function' ? pw() : pw
}

/** Configuration for PostgreSQL dump-based backup */
export type PgDumpConfig<M extends T.SDKManifest> = {
  /** Image ID of the PostgreSQL container (e.g. 'postgres') */
  imageId: keyof M['images'] & T.ImageId
  /** Volume ID containing the PostgreSQL data directory */
  dbVolume: M['volumes'][number]
  /** Volume mountpoint (e.g. '/var/lib/postgresql') */
  mountpoint: string
  /** Subpath from mountpoint to PGDATA (e.g. '/data', '/18/docker') */
  pgdataPath: string
  /** PostgreSQL database name to dump */
  database: string
  /** PostgreSQL user */
  user: string
  /** PostgreSQL password (for restore). Can be a string, a function that returns one (resolved lazily after volumes are restored), or null for trust auth. */
  password: LazyPassword
  /** Additional initdb arguments (e.g. ['--data-checksums']) */
  initdbArgs?: string[]
  /** Additional options passed to `pg_ctl start -o` (e.g. '-c shared_preload_libraries=vectorchord'). Appended after `-c listen_addresses=`. */
  pgOptions?: string
  /** Milliseconds to wait for PostgreSQL to accept connections before failing (default 60000). Also passed to `pg_ctl` as `-t`, bounding its own wait for startup and for the shutdown checkpoint. Raise for large clusters that need longer to start, run crash recovery, or shut down. */
  readyTimeout?: number
}

/** Options for rebuilding a MySQL data volume from a logical dump. */
export type MysqlDumpConfig<M extends T.SDKManifest> = {
  /** Manifest image containing the MySQL server and client tools. */
  imageId: keyof M['images'] & T.ImageId
  /** Volume rebuilt from the logical dump during restore. */
  dbVolume: M['volumes'][number]
  /** Mount point for the database volume inside the image. */
  datadir: string
  /** Database included in the logical dump. */
  database: string
  /** Account used to create the dump and recreated on restore. */
  user: string
  /** Dump-account password, resolved after volumes return on restore. Non-null values also configure root. */
  password: LazyPassword
  /** Backup readiness probe; defaults to `mysqladmin ping` as the dump account. */
  readyCommand?: string[]
  /** Appended after `--bind-address=127.0.0.1`. */
  mysqldOptions?: string[]
  /** Readiness timeout in milliseconds; defaults to 30,000. */
  readyTimeout?: number
  engine?: 'mysql'
}

/** Options for rebuilding a MariaDB data volume from a logical dump. */
export type MariadbDumpConfig<M extends T.SDKManifest> = {
  /** Manifest image containing the MariaDB server and client tools. */
  imageId: keyof M['images'] & T.ImageId
  /** Volume rebuilt from the logical dump during restore. */
  dbVolume: M['volumes'][number]
  /** Mount point for the database volume inside the image. */
  datadir: string
  /** Database included in the logical dump. */
  database: string
  /** Account used to create the dump and recreated on restore. */
  user: string
  /** Dump-account password, resolved after volumes return on restore. Non-null values also configure root. */
  password: LazyPassword
  /** Backup readiness probe; defaults to `mariadb-admin ping` as the dump account. */
  readyCommand?: string[]
  /** Appended after `--bind-address=127.0.0.1`. */
  mariadbdOptions?: string[]
  /** Readiness timeout in milliseconds; defaults to 30,000. */
  readyTimeout?: number
  mysqldOptions?: never
}

const sqlString = (s: string) =>
  `'${s.replace(/\\/g, '\\\\').replace(/'/g, "''")}'`
const sqlIdent = (s: string) => `\`${s.replace(/`/g, '``')}\``

/**
 * SQL run as root on a freshly initialized data directory, before the dump is replayed into it.
 * The `'%'` accounts match what the images create on first start; services connect over TCP, which `'localhost'` never matches.
 */
function mysqlGrantSql(
  database: string,
  user: string,
  password: string | null,
) {
  const identifiedBy =
    password === null ? '' : ` IDENTIFIED BY ${sqlString(password)}`
  // A GRANT names a LIKE pattern.
  const databasePattern = sqlIdent(database.replace(/[\\_%]/g, '\\$&'))
  return [
    `SET @@SESSION.sql_mode = REPLACE(@@SESSION.sql_mode, 'NO_BACKSLASH_ESCAPES', '');`,
    `CREATE DATABASE IF NOT EXISTS ${sqlIdent(database)};`,
    ...["'localhost'", "'%'"].flatMap(host => [
      `CREATE USER IF NOT EXISTS ${sqlString(user)}@${host}${identifiedBy};`,
      `GRANT ALL ON ${databasePattern}.* TO ${sqlString(user)}@${host};`,
    ]),
    ...(password === null
      ? []
      : [
          `ALTER USER 'root'@'localhost'${identifiedBy};`,
          `CREATE USER IF NOT EXISTS 'root'@'%'${identifiedBy};`,
          `GRANT ALL PRIVILEGES ON *.* TO 'root'@'%' WITH GRANT OPTION;`,
        ]),
    'FLUSH PRIVILEGES;',
  ].join(' ')
}

const passwordEnv = (pw: string | null): CommandOptions['env'] =>
  pw === null ? {} : { MYSQL_PWD: pw }

const importSql = (client: string, database: string, file: string) => [
  'sh',
  '-c',
  `exec ${client} -u root --database="$1" < "$2"`,
  'sh',
  database,
  file,
]

/**
 * Bind-mount the host backup directory (`/media/startos/backup`) into a
 * SubContainer's rootfs.
 *
 * Native 0.4 packages mount at the SDK's `/backup-target`; legacy
 * SystemForEmbassy packages pass the manifest-declared mountpoint so the
 * docker backup/restore procedure finds its `backup`-type volume where it
 * expects. Both paths share this single rbind so legacy backups go through
 * the same mechanism as native ones.
 */
export async function mountBackupTarget(
  rootfs: string,
  containerPath: string = BACKUP_CONTAINER_MOUNT,
) {
  const normalized = containerPath.startsWith('/')
    ? containerPath
    : `/${containerPath}`
  const target = `${rootfs}${normalized}`
  await fs.mkdir(target, { recursive: true })
  await execFile('mount', ['--rbind', BACKUP_HOST_PATH, target])
}

/** Default rsync options used for backup and restore operations */
export const DEFAULT_OPTIONS: T.SyncOptions = {
  delete: true,
  exclude: [],
}
/**
 * Default progress weight of each rsync sync phase. rsync dominates a backup's
 * runtime, so it dominates the progress bar relative to the pre/post hooks.
 */
export const DEFAULT_SYNC_WEIGHT = 80
/** Default progress weight of a pre/post backup or restore hook phase. */
export const DEFAULT_HOOK_WEIGHT = 10
/** A single source-to-destination sync pair for backup and restore */
export type BackupSync<Volumes extends string> = {
  dataPath: `/media/startos/volumes/${Volumes}/${string}`
  backupPath: `/media/startos/backup/${string}`
  options?: Partial<T.SyncOptions>
  backupOptions?: Partial<T.SyncOptions>
  restoreOptions?: Partial<T.SyncOptions>
  /** Progress weight of this sync's phase (default {@link DEFAULT_SYNC_WEIGHT}). */
  weight?: number
}

/** Effects type narrowed for backup/restore contexts, preventing reuse outside that scope */
export type BackupEffects = T.Effects & Affine<'Backups'>

/** A pre/post backup or restore hook, given a handle to its own progress phase. */
export type BackupHook = (
  effects: BackupEffects,
  progress: PhaseHandle,
) => Promise<void>

/**
 * Configures backup and restore operations using rsync.
 *
 * Supports syncing entire volumes or custom path pairs, with optional pre/post hooks
 * for both backup and restore phases. Implements {@link InitScript} so it can be used
 * as a restore-init step in `setupInit`.
 *
 * @typeParam M - The service manifest type
 */
export class Backups<M extends T.SDKManifest> implements InitScript {
  private constructor(
    private options = DEFAULT_OPTIONS,
    private restoreOptions: Partial<T.SyncOptions> = {},
    private backupOptions: Partial<T.SyncOptions> = {},
    private backupSet = [] as BackupSync<M['volumes'][number]>[],
  ) {}

  private preBackup?: BackupHook
  private postBackup?: BackupHook
  private preRestore?: BackupHook
  private postRestore?: BackupHook
  private preBackupWeight = DEFAULT_HOOK_WEIGHT
  private postBackupWeight = DEFAULT_HOOK_WEIGHT
  private preRestoreWeight = DEFAULT_HOOK_WEIGHT
  private postRestoreWeight = DEFAULT_HOOK_WEIGHT

  /**
   * Create a Backups configuration that backs up entire volumes by name.
   * Each volume is synced to a corresponding directory under `/media/startos/backup/volumes/`.
   * @param volumeNames - One or more volume IDs from the manifest
   */
  static ofVolumes<M extends T.SDKManifest = never>(
    ...volumeNames: Array<M['volumes'][number]>
  ): Backups<M> {
    return Backups.ofSyncs(
      ...volumeNames.map(srcVolume => ({
        dataPath: `/media/startos/volumes/${srcVolume}/` as const,
        backupPath: `/media/startos/backup/volumes/${srcVolume}/` as const,
      })),
    )
  }

  /**
   * Create a Backups configuration from explicit source/destination sync pairs.
   * @param syncs - Array of `{ dataPath, backupPath }` objects with optional per-sync options
   */
  static ofSyncs<M extends T.SDKManifest = never>(
    ...syncs: BackupSync<M['volumes'][number]>[]
  ) {
    return syncs.reduce((acc, x) => acc.addSync(x), new Backups<M>())
  }

  /**
   * Create an empty Backups configuration with custom default rsync options.
   * Chain `.addVolume()` or `.addSync()` to add sync targets.
   * @param options - Partial rsync options to override defaults (e.g. `{ exclude: ['cache'] }`)
   */
  static withOptions<M extends T.SDKManifest = never>(
    options?: Partial<T.SyncOptions>,
  ) {
    return new Backups<M>({ ...DEFAULT_OPTIONS, ...options })
  }

  /**
   * Configure PostgreSQL dump-based backup for a volume.
   *
   * Instead of rsyncing the raw PostgreSQL data directory (which is slow and error-prone),
   * this uses `pg_dump` to create a logical dump before backup and `pg_restore` to rebuild
   * the database after restore.
   *
   * The dump is staged in the subcontainer's `/tmp` and copied to the backup
   * target, so it needs transient room for one copy of the dump.
   *
   * @returns A configured Backups instance with pre/post hooks. Chain `.addVolume()` or
   * `.addSync()` to include additional volumes/paths in the backup.
   */
  static withPgDump<M extends T.SDKManifest = never>(
    config: PgDumpConfig<M>,
  ): Backups<M> {
    const {
      imageId,
      dbVolume,
      mountpoint,
      pgdataPath,
      database,
      user,
      password,
      initdbArgs = [],
      pgOptions,
      readyTimeout = 60_000,
    } = config
    const pgdata = `${mountpoint}${pgdataPath}`
    const pgCtlTimeout = String(Math.ceil(readyTimeout / 1000))
    const dumpFile = `${BACKUP_CONTAINER_MOUNT}/${database}-db.dump`
    // pg_dump's writes are silently dropped on the backup-fs FUSE mount —
    // pg_dump exits 0 but the file stays 0 bytes. `cp` writes through the
    // FUSE correctly, so we dump to a non-FUSE path inside the subcontainer
    // rootfs and `cp` the result through. Likewise on restore, `cp` the dump
    // off the FUSE before pg_restore reads it.
    const tmpDumpFile = `/tmp/${database}-db.dump`
    // PostgreSQL must not hold pg_ctl's output streams open.
    const pgLogFile = '/tmp/postgres.log'

    function dbMounts() {
      return Mounts.of<M>().mountVolume({
        volume: new Volume(dbVolume),
        mountpoint: mountpoint,
        readonly: false,
        subpath: null,
      })
    }

    async function startPg(sub: SubContainer<M>, label: string) {
      await sub.exec(['rm', '-f', `${pgdata}/postmaster.pid`], {
        user: 'postgres',
      })
      await sub.exec(['mkdir', '-p', '/var/run/postgresql'], {
        user: 'root',
      })
      await sub.exec(['chown', 'postgres:postgres', '/var/run/postgresql'], {
        user: 'root',
      })
      console.log(`[${label}] starting postgres`)
      const pgStartOpts = pgOptions
        ? `-c listen_addresses= ${pgOptions}`
        : '-c listen_addresses='
      try {
        await sub.execFail(
          [
            'pg_ctl',
            'start',
            '-D',
            pgdata,
            '-t',
            pgCtlTimeout,
            '-l',
            pgLogFile,
            '-o',
            pgStartOpts,
          ],
          { user: 'postgres', timeout: null },
        )
        for (let elapsed = 0; elapsed < readyTimeout; elapsed += 1000) {
          const { exitCode } = await sub.exec(['pg_isready', '-U', user], {
            user: 'postgres',
          })
          if (exitCode === 0) {
            console.log(`[${label}] postgres is ready`)
            return
          }
          await sleep(1000)
        }
        throw new Error(
          `PostgreSQL failed to become ready within ${readyTimeout / 1000} seconds`,
        )
      } catch (e) {
        throw await withLogTail(sub, pgLogFile, e)
      }
    }

    return new Backups<M>()
      .setPreBackup(async effects => {
        await SubContainer.withTemp<M, void, BackupEffects>(
          effects,
          { imageId },
          dbMounts() as any,
          'pg-dump',
          async sub => {
            console.log('[pg-dump] mounting backup target')
            await mountBackupTarget(sub.rootfs)
            await sub.execFail(['touch', tmpDumpFile], { user: 'root' })
            await sub.execFail(['chown', 'postgres:postgres', tmpDumpFile], {
              user: 'root',
            })
            await startPg(sub, 'pg-dump')
            console.log('[pg-dump] dumping database')
            await sub.execFail(
              ['pg_dump', '-U', user, '-Fc', '-f', tmpDumpFile, database],
              { user: 'postgres', timeout: null },
            )
            console.log('[pg-dump] copying dump to backup target')
            await sub.execFail(['cp', tmpDumpFile, dumpFile], {
              user: 'root',
              timeout: null,
            })
            console.log('[pg-dump] stopping postgres')
            await sub.execFail(
              ['pg_ctl', 'stop', '-D', pgdata, '-w', '-t', pgCtlTimeout],
              { user: 'postgres', timeout: null },
            )
            console.log('[pg-dump] complete')
          },
        )
      })
      .setPostRestore(async effects => {
        const resolvedPassword = await resolvePassword(password)
        await SubContainer.withTemp<M, void, BackupEffects>(
          effects,
          { imageId },
          dbMounts() as any,
          'pg-restore',
          async sub => {
            await mountBackupTarget(sub.rootfs)
            // Stage the dump off the FUSE before pg_restore reads it — see
            // the comment on `tmpDumpFile` above.
            await sub.execFail(['cp', dumpFile, tmpDumpFile], {
              user: 'root',
              timeout: null,
            })
            await sub.execFail(['chown', 'postgres:postgres', tmpDumpFile], {
              user: 'root',
            })
            await sub.execFail(
              ['chown', '-R', 'postgres:postgres', mountpoint],
              { user: 'root', timeout: null },
            )
            await sub.execFail(
              ['initdb', '-D', pgdata, '-U', user, ...initdbArgs],
              { user: 'postgres', timeout: null },
            )
            await startPg(sub, 'pg-restore')
            await sub.execFail(['createdb', '-U', user, database], {
              user: 'postgres',
            })
            await sub.execFail(
              [
                'pg_restore',
                '-U',
                user,
                '-d',
                database,
                '--no-owner',
                '--no-privileges',
                tmpDumpFile,
              ],
              { user: 'postgres', timeout: null },
            )
            if (resolvedPassword !== null) {
              await sub.execFail(
                [
                  'psql',
                  '-U',
                  user,
                  '-d',
                  database,
                  '-c',
                  `ALTER USER ${user} WITH PASSWORD '${resolvedPassword}'`,
                ],
                { user: 'postgres' },
              )
            }
            await sub.execFail(
              ['pg_ctl', 'stop', '-D', pgdata, '-w', '-t', pgCtlTimeout],
              { user: 'postgres', timeout: null },
            )
          },
        )
      })
  }

  /**
   * Backs up a MySQL database as a logical dump and rebuilds it on restore.
   *
   * Chain `.addVolume()` or `.addSync()` for additional backup content.
   */
  static withMysqlDump<M extends T.SDKManifest = never>(
    config: MysqlDumpConfig<M>,
  ): Backups<M> {
    const {
      imageId,
      dbVolume,
      datadir,
      database,
      user,
      password,
      readyCommand,
      mysqldOptions = [],
      readyTimeout = 30_000,
    } = config
    const dumpFile = `${BACKUP_CONTAINER_MOUNT}/${database}-db.dump`
    // See the comment on `tmpDumpFile` in withPgDump — backup-fs FUSE
    // silently drops mysqldump's writes, so stage the dump in the
    // subcontainer rootfs and `cp` through.
    const tmpDumpFile = '/tmp/db.sql'
    // Daemonization alone leaves MySQL's output streams open.
    const mysqlLogFile = '/tmp/mysqld.log'

    function dbMounts() {
      return Mounts.of<M>().mountVolume({
        volume: new Volume(dbVolume),
        mountpoint: datadir,
        readonly: false,
        subpath: null,
      })
    }

    async function waitForMysql(
      sub: SubContainer<M>,
      cmd: string[],
      env: CommandOptions['env'],
    ) {
      const deadline = Date.now() + readyTimeout
      while (Date.now() < deadline) {
        const { exitCode } = await sub.exec(cmd, {
          env,
          timeout: deadline - Date.now(),
        })
        if (exitCode === 0) return
        await sleep(1000)
      }
      throw new Error(
        `MySQL failed to become ready within ${readyTimeout / 1000} seconds`,
      )
    }

    async function startMysql(sub: SubContainer<M>) {
      try {
        await sub.execFail(
          [
            'sh',
            '-c',
            'log=$1; shift; exec "$@" > "$log" 2>&1',
            'sh',
            mysqlLogFile,
            'mysqld',
            '--user=mysql',
            `--datadir=${datadir}`,
            '--bind-address=127.0.0.1',
            '--daemonize',
            ...mysqldOptions,
          ],
          { user: 'root', timeout: null },
        )
      } catch (e) {
        throw await withLogTail(sub, mysqlLogFile, e)
      }
    }

    async function stopMysql(sub: SubContainer<M>) {
      // A zombie ('Z') or vanished PID is a stopped mysqld.
      await sub.execFail(
        [
          'sh',
          '-c',
          [
            'PID="$(cat /var/run/mysqld/mysqld.pid)"',
            'kill "$PID" 2>/dev/null || exit 0',
            'i=0',
            'while [ -e "/proc/$PID" ]; do',
            '  case "$(cut -d" " -f3 "/proc/$PID/stat" 2>/dev/null)" in Z|"") break ;; esac',
            '  i=$((i + 1))',
            '  [ "$i" -ge 600 ] && { kill -9 "$PID" 2>/dev/null; break; }',
            '  sleep 0.2',
            'done',
          ].join('\n'),
        ],
        { user: 'root', timeout: null },
      )
    }

    return new Backups<M>()
      .setPreBackup(async effects => {
        const pw = await resolvePassword(password)
        const ready = readyCommand ?? [
          'mysqladmin',
          'ping',
          '-u',
          user,
          '--silent',
        ]
        await SubContainer.withTemp<M, void, BackupEffects>(
          effects,
          { imageId },
          dbMounts() as any,
          'mysql-dump',
          async sub => {
            await mountBackupTarget(sub.rootfs)
            await sub.exec(['mkdir', '-p', '/var/run/mysqld'], {
              user: 'root',
            })
            await sub.exec(['chown', 'mysql:mysql', '/var/run/mysqld'], {
              user: 'root',
            })
            await sub.execFail(['chown', '-R', 'mysql:mysql', datadir], {
              user: 'root',
              timeout: null,
            })
            try {
              await startMysql(sub)
              await waitForMysql(sub, ready, passwordEnv(pw))
              await sub.execFail(
                [
                  'mysqldump',
                  '-u',
                  user,
                  '--single-transaction',
                  `--result-file=${tmpDumpFile}`,
                  '--',
                  database,
                ],
                { user: 'root', env: passwordEnv(pw), timeout: null },
              )
              await sub.execFail(['cp', tmpDumpFile, dumpFile], {
                user: 'root',
                timeout: null,
              })
            } finally {
              await stopMysql(sub)
            }
          },
        )
      })
      .setPostRestore(async effects => {
        const pw = await resolvePassword(password)
        await SubContainer.withTemp<M, void, BackupEffects>(
          effects,
          { imageId },
          dbMounts() as any,
          'mysql-restore',
          async sub => {
            await mountBackupTarget(sub.rootfs)
            await sub.exec(['mkdir', '-p', '/var/run/mysqld'], {
              user: 'root',
            })
            await sub.exec(['chown', 'mysql:mysql', '/var/run/mysqld'], {
              user: 'root',
            })
            await sub.execFail(
              [
                'mysqld',
                '--initialize-insecure',
                '--user=mysql',
                `--datadir=${datadir}`,
              ],
              { user: 'root', timeout: null },
            )
            try {
              await startMysql(sub)
              // After fresh init, root has no password
              await waitForMysql(
                sub,
                ['mysqladmin', 'ping', '-u', 'root', '--silent'],
                {},
              )
              await sub.execFail(
                [
                  'mysql',
                  '-u',
                  'root',
                  '-e',
                  mysqlGrantSql(database, user, pw),
                ],
                { user: 'root' },
              )
              await sub.execFail(['cp', dumpFile, tmpDumpFile], {
                user: 'root',
                timeout: null,
              })
              await sub.execFail(importSql('mysql', database, tmpDumpFile), {
                user: 'root',
                env: passwordEnv(pw),
                timeout: null,
              })
            } finally {
              await stopMysql(sub)
            }
          },
        )
      })
  }

  /**
   * Backs up a MariaDB database as a compressed logical dump and rebuilds it on restore.
   *
   * Chain `.addVolume()` or `.addSync()` for additional backup content.
   */
  static withMariadbDump<M extends T.SDKManifest = never>(
    config: MariadbDumpConfig<M>,
  ): Backups<M> {
    const {
      imageId,
      dbVolume,
      datadir,
      database,
      user,
      password,
      readyCommand,
      mariadbdOptions = [],
      readyTimeout = 30_000,
    } = config
    const dumpFile = `${BACKUP_CONTAINER_MOUNT}/${database}.sql.gz`
    const tmpSqlFile = '/tmp/db.sql'
    const tmpDumpFile = `${tmpSqlFile}.gz`

    function dbMounts() {
      return Mounts.of<M>().mountVolume({
        volume: new Volume(dbVolume),
        mountpoint: datadir,
        readonly: false,
        subpath: null,
      })
    }

    async function runMariadb(
      sub: SubContainer<M>,
      ready: string[],
      readyEnv: CommandOptions['env'],
      fn: () => Promise<void>,
    ) {
      await sub.exec(['mkdir', '-p', '/var/run/mysqld'], { user: 'root' })
      await sub.exec(['chown', 'mysql:mysql', '/var/run/mysqld'], {
        user: 'root',
      })
      const deadline = Date.now() + readyTimeout
      let exited: Error | null = null
      const running = sub
        .exec(
          [
            'mariadbd',
            '--user=mysql',
            `--datadir=${datadir}`,
            '--bind-address=127.0.0.1',
            ...mariadbdOptions,
          ],
          { user: 'root', timeout: null },
        )
        .then(
          ({ exitCode, stderr }) => {
            exited = new Error(
              `mariadbd exited (${exitCode}): ${String(stderr)}`,
            )
          },
          e => {
            exited = asError(e)
          },
        )
      try {
        while (Date.now() < deadline) {
          if (exited) throw exited
          const { exitCode } = await sub.exec(ready, {
            user: 'root',
            env: readyEnv,
            timeout: deadline - Date.now(),
          })
          if (exitCode === 0) return await fn()
          await sleep(1000)
        }
        if (exited) throw exited
        throw new Error(
          `MariaDB failed to become ready within ${readyTimeout / 1000} seconds`,
        )
      } finally {
        await sub.exec(['pkill', '-TERM', 'mariadbd'], { user: 'root' })
        if (!(await settles(running, MARIADB_SHUTDOWN_TIMEOUT))) {
          await sub.exec(['pkill', '-KILL', 'mariadbd'], { user: 'root' })
          if (!(await settles(running, 10_000)))
            throw new Error('mariadbd did not exit after SIGKILL')
        }
      }
    }

    return new Backups<M>()
      .setPreBackup(async effects => {
        const pw = await resolvePassword(password)
        const ready = readyCommand ?? [
          'mariadb-admin',
          'ping',
          '-u',
          user,
          '--silent',
        ]
        await SubContainer.withTemp<M, void, BackupEffects>(
          effects,
          { imageId },
          dbMounts() as any,
          'mariadb-dump',
          async sub => {
            await mountBackupTarget(sub.rootfs)
            await runMariadb(sub, ready, passwordEnv(pw), async () => {
              await sub.execFail(
                [
                  'mariadb-dump',
                  '-u',
                  user,
                  '--single-transaction',
                  `--result-file=${tmpSqlFile}`,
                  '--',
                  database,
                ],
                { user: 'root', env: passwordEnv(pw), timeout: null },
              )
              await sub.execFail(['gzip', '-1', tmpSqlFile], {
                user: 'root',
                timeout: null,
              })
              await sub.execFail(['cp', tmpDumpFile, dumpFile], {
                user: 'root',
                timeout: null,
              })
            })
          },
        )
      })
      .setPostRestore(async effects => {
        const pw = await resolvePassword(password)
        await SubContainer.withTemp<M, void, BackupEffects>(
          effects,
          { imageId },
          dbMounts() as any,
          'mariadb-restore',
          async sub => {
            await mountBackupTarget(sub.rootfs)
            // mariadb-install-db requires an empty data directory.
            await sub.execFail(['find', datadir, '-mindepth', '1', '-delete'], {
              user: 'root',
              timeout: null,
            })
            await sub.execFail(
              ['mariadb-install-db', '--user=mysql', `--datadir=${datadir}`],
              { user: 'root', timeout: null },
            )
            await sub.execFail(['cp', dumpFile, tmpDumpFile], {
              user: 'root',
              timeout: null,
            })
            await sub.execFail(['gunzip', tmpDumpFile], {
              user: 'root',
              timeout: null,
            })
            // The initialized root account authenticates over the local socket.
            await runMariadb(
              sub,
              ['mariadb-admin', 'ping', '-u', 'root', '--silent'],
              {},
              async () => {
                await sub.execFail(
                  [
                    'mariadb',
                    '-u',
                    'root',
                    '-e',
                    mysqlGrantSql(database, user, pw),
                  ],
                  { user: 'root' },
                )
                await sub.execFail(importSql('mariadb', database, tmpSqlFile), {
                  user: 'root',
                  env: passwordEnv(pw),
                  timeout: null,
                })
              },
            )
          },
        )
      })
  }

  /**
   * Override the default rsync options for both backup and restore.
   * @param options - Partial rsync options to merge with current defaults
   */
  setOptions(options?: Partial<T.SyncOptions>) {
    this.options = {
      ...this.options,
      ...options,
    }
    return this
  }

  /**
   * Override rsync options used only during backup (not restore).
   * @param options - Partial rsync options for the backup phase
   */
  setBackupOptions(options?: Partial<T.SyncOptions>) {
    this.backupOptions = {
      ...this.backupOptions,
      ...options,
    }
    return this
  }

  /**
   * Override rsync options used only during restore (not backup).
   * @param options - Partial rsync options for the restore phase
   */
  setRestoreOptions(options?: Partial<T.SyncOptions>) {
    this.restoreOptions = {
      ...this.restoreOptions,
      ...options,
    }
    return this
  }

  /**
   * Register a hook to run before backup rsync begins (e.g. dump a database).
   * @param fn - Async function receiving backup-scoped effects and a progress tracker for this hook
   */
  setPreBackup(fn: BackupHook, weight: number = DEFAULT_HOOK_WEIGHT) {
    this.preBackup = fn
    this.preBackupWeight = weight
    return this
  }

  /**
   * Register a hook to run after backup rsync completes.
   * @param fn - Async function receiving backup-scoped effects and a progress tracker for this hook
   */
  setPostBackup(fn: BackupHook, weight: number = DEFAULT_HOOK_WEIGHT) {
    this.postBackup = fn
    this.postBackupWeight = weight
    return this
  }

  /**
   * Register a hook to run before restore rsync begins.
   * @param fn - Async function receiving backup-scoped effects and a progress tracker for this hook
   */
  setPreRestore(fn: BackupHook, weight: number = DEFAULT_HOOK_WEIGHT) {
    this.preRestore = fn
    this.preRestoreWeight = weight
    return this
  }

  /**
   * Register a hook to run after restore rsync completes.
   * @param fn - Async function receiving backup-scoped effects and a progress tracker for this hook
   */
  setPostRestore(fn: BackupHook, weight: number = DEFAULT_HOOK_WEIGHT) {
    this.postRestore = fn
    this.postRestoreWeight = weight
    return this
  }

  /**
   * Add a volume to the backup set by its ID.
   * @param volume - The volume ID from the manifest
   * @param options - Optional per-volume rsync overrides
   */
  addVolume(
    volume: M['volumes'][number],
    options?: Partial<{
      options: T.SyncOptions
      backupOptions: T.SyncOptions
      restoreOptions: T.SyncOptions
      weight: number
    }>,
  ) {
    return this.addSync({
      dataPath: `/media/startos/volumes/${volume}/` as const,
      backupPath: `/media/startos/backup/volumes/${volume}/` as const,
      ...options,
    })
  }

  /**
   * Add a custom sync pair to the backup set.
   * @param sync - A `{ dataPath, backupPath }` object with optional per-sync rsync options
   */
  addSync(sync: BackupSync<M['volumes'][number]>) {
    this.backupSet.push(sync)
    return this
  }

  /**
   * Execute the backup: runs pre-hook, rsyncs all configured paths, saves the data version, then runs post-hook.
   * @param effects - The effects context
   */
  async createBackup(effects: T.Effects) {
    const tracker = new FullProgressTracker(progress =>
      effects.setBackupProgress({ progress }),
    )
    const preHook = this.preBackup
      ? tracker.addPhase('pre-backup', this.preBackupWeight)
      : undefined
    const syncs = this.backupSet.map(s =>
      tracker.addPhase(
        `rsync:${s.backupPath}`,
        s.weight ?? DEFAULT_SYNC_WEIGHT,
      ),
    )
    const postHook = this.postBackup
      ? tracker.addPhase('post-backup', this.postBackupWeight)
      : undefined

    if (preHook) {
      await this.preBackup!(effects as BackupEffects, preHook)
      preHook.complete()
    }

    let changedBytes = 0
    let changedBytesUnavailable = !!(this.preBackup || this.postBackup)
    for (let i = 0; i < this.backupSet.length; i++) {
      const item = this.backupSet[i]!
      const phase = syncs[i]!
      phase.start()
      phase.setTotal(100)
      phase.setDone(0)

      const rsyncResults = await runRsync({
        srcPath: item.dataPath,
        dstPath: item.backupPath,
        options: {
          ...this.options,
          ...this.backupOptions,
          ...item.options,
          ...item.backupOptions,
        },
      })
      // Progress stays below 100% until rsync exits.
      const interval = setInterval(async () => {
        const pct = await rsyncResults.progress()
        phase.setDone(Math.min(99, Math.floor(pct)))
      }, 500)
      try {
        const transferred = await rsyncResults.wait()
        if (transferred === null) {
          changedBytesUnavailable = true
        } else {
          changedBytes += transferred
        }
      } finally {
        clearInterval(interval)
      }
      phase.complete()
    }

    await pruneBackupVolumes(
      BACKUP_VOLUMES_PATH,
      this.backupSet.map(s => s.backupPath),
    )

    const dataVersion = await effects.getDataVersion()
    if (dataVersion)
      await fs.writeFile('/media/startos/backup/dataVersion.txt', dataVersion, {
        encoding: 'utf-8',
      })
    if (postHook) {
      await this.postBackup!(effects as BackupEffects, postHook)
      postHook.complete()
    }
    // The OS completes this phase after writing the s9pk image.
    await tracker.sync()
    return {
      changedBytes:
        changedBytesUnavailable || !Number.isSafeInteger(changedBytes)
          ? null
          : changedBytes,
    }
  }

  async init(
    effects: T.Effects,
    kind: InitKind,
    progress?: FullProgressTracker,
  ): Promise<void> {
    if (kind === 'restore') {
      await this.restoreBackup(effects, progress)
    }
  }

  /**
   * Execute the restore: runs pre-hook, rsyncs all configured paths from backup to data, restores the data version, then runs post-hook.
   * Restore runs as part of init, so progress reports through the init tracker.
   * @param effects - The effects context
   * @param progress - Tracker from the init harness (falls back to a no-op tracker)
   */
  async restoreBackup(effects: T.Effects, progress?: FullProgressTracker) {
    // Restore runs as part of init, so progress reports through the init
    // tracker passed in. When called directly, fall back to a tracker wired to
    // setInitProgress. Phase updates auto-sync; we flush at the end.
    const tracker =
      progress ??
      new FullProgressTracker(p => effects.setInitProgress({ progress: p }))
    const preHook = this.preRestore
      ? tracker.addPhase('pre-restore', this.preRestoreWeight)
      : undefined
    const syncs = this.backupSet.map(s =>
      tracker.addPhase(
        `restore:${s.dataPath}`,
        s.weight ?? DEFAULT_SYNC_WEIGHT,
      ),
    )
    const postHook = this.postRestore
      ? tracker.addPhase('post-restore', this.postRestoreWeight)
      : undefined

    if (preHook) {
      await this.preRestore!(effects as BackupEffects, preHook)
      preHook.complete()
    }

    for (let i = 0; i < this.backupSet.length; i++) {
      const item = this.backupSet[i]!
      const phase = syncs[i]!
      phase.start()
      phase.setTotal(100)
      phase.setDone(0)

      const rsyncResults = await runRsync({
        srcPath: item.backupPath,
        dstPath: item.dataPath,
        options: {
          ...this.options,
          ...this.restoreOptions,
          ...item.options,
          ...item.restoreOptions,
        },
      })
      const interval = setInterval(async () => {
        const pct = await rsyncResults.progress()
        phase.setDone(Math.min(99, Math.floor(pct)))
      }, 500)
      try {
        await rsyncResults.wait()
      } finally {
        clearInterval(interval)
      }
      phase.complete()
    }
    const dataVersion = await fs
      .readFile('/media/startos/backup/dataVersion.txt', {
        encoding: 'utf-8',
      })
      .catch(_ => null)
    if (dataVersion) await effects.setDataVersion({ version: dataVersion })
    if (postHook) {
      await this.postRestore!(effects as BackupEffects, postHook)
      postHook.complete()
    }
    await tracker.sync()
    return
  }
}

/**
 * Removes entries of the backup's volumes directory disjoint from every backup path.
 * Leaves a volumes root that is not a real directory untouched.
 */
export async function pruneBackupVolumes(
  volumesDir: string,
  backupPaths: string[],
) {
  const kept = new Set<string>()
  for (const backupPath of backupPaths) {
    const parts = path.posix.relative(volumesDir, backupPath).split('/')
    const volume = parts[0]!
    if (volume === '' || parts.every(part => part === '..')) return
    if (volume !== '..') kept.add(volume)
  }
  const metadata = await fs.lstat(volumesDir).catch(e => {
    if (e?.code === 'ENOENT') return undefined
    throw e
  })
  if (!metadata?.isDirectory()) return
  const entries = await fs.readdir(volumesDir)
  for (const entry of entries) {
    if (!kept.has(entry)) {
      await fs.rm(path.posix.join(volumesDir, entry), {
        recursive: true,
        force: true,
      })
    }
  }
}

export function rsyncArgs(
  srcPath: string,
  dstPath: string,
  options: T.SyncOptions,
) {
  return [
    ...(options.delete ? ['--delete', '--delete-excluded'] : []),
    ...options.exclude.map(x => `--exclude=${x}`),
    '-rlptgoAXH',
    '--partial',
    '--inplace',
    '--timeout=300',
    '--info=progress2',
    '--stats',
    // --no-inc-recursive's full pre-scan times out large backups.
    srcPath,
    dstPath,
  ]
}

async function runRsync(rsyncOptions: {
  srcPath: string
  dstPath: string
  options: T.SyncOptions
}): Promise<{
  id: () => Promise<string>
  wait: () => Promise<number | null>
  progress: () => Promise<number>
}> {
  const { srcPath, dstPath, options } = rsyncOptions

  await fs.mkdir(dstPath, { recursive: true })

  const spawned = child_process.spawn(
    'rsync',
    rsyncArgs(srcPath, dstPath, options),
    { detached: true, env: { ...process.env, LC_ALL: 'C' } },
  )
  let percentage = 0.0
  let stdoutTail = ''
  spawned.stdout.on('data', (data: unknown) => {
    const output = String(data)
    stdoutTail = `${stdoutTail}${output}`.slice(-64 * 1024)
    const lines = output.replace(/\r/g, '\n').split('\n')
    for (const line of lines) {
      const parsed = /([0-9.]+)%/.exec(line)?.[1]
      if (!parsed) {
        if (line) console.log(line)
        continue
      }
      // rsync's percentage falls as incremental recursion finds more files.
      percentage = Math.max(percentage, Number.parseFloat(parsed))
    }
  })

  let stderr = ''

  spawned.stderr.on('data', (data: string | Buffer) => {
    const errString = data.toString('utf-8')
    stderr += errString
    console.error(`Backups.runAsync`, asError(errString))
  })

  const id = async () => {
    const pid = spawned.pid
    if (pid === undefined) {
      throw new Error('rsync process has no pid')
    }
    return String(pid)
  }
  const waitPromise = new Promise<number | null>((resolve, reject) => {
    spawned.once('error', reject)
    spawned.once('close', code => {
      if (code === 0) {
        resolve(parseRsyncTransferredBytes(stdoutTail))
      } else {
        reject(new Error(`rsync exited with code ${code}\n${stderr}`))
      }
    })
  })
  const wait = () => waitPromise
  const progress = () => Promise.resolve(percentage)
  return { id, wait, progress }
}

export function parseRsyncTransferredBytes(output: string): number | null {
  const transferred =
    /^Total transferred file size:\s*([0-9,]+) bytes\s*$/m.exec(output)?.[1]
  if (!transferred) return null
  const value = Number.parseInt(transferred.replaceAll(',', ''), 10)
  return Number.isSafeInteger(value) ? value : null
}
