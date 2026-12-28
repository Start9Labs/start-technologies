# Run a MySQL/MariaDB Sidecar

Some upstream services require MySQL or MariaDB instead of PostgreSQL. Each engine has its own health checks and lifecycle tools.

## Solution

Configure the database daemon with `--bind-address=127.0.0.1` and pass its database and password environment variables. Health-check MySQL by execing `mysql -e 'SELECT 1'`; MariaDB images can use their `healthcheck.sh` script. Back up the database by copying its volume with `sdk.Backups.ofVolumes()`; see [Databases: copy the volume or dump it](recipe-backups.md#databases-copy-the-volume-or-dump-it) for when `withMysqlDump()` or `withMariadbDump()` is the better choice. After a dump restore, a MariaDB daemon whose ready check is `healthcheck.sh` runs the official image's entrypoint with `MARIADB_AUTO_UPGRADE=1`, which adds the `healthcheck` users on its next start.

**Reference:** [Main](main.md) · [Initialization](init.md) · [Backups](recipe-backups.md)

## Example

```typescript
const mysqlSub = sdk.SubContainer.of(
  effects,
  { imageId: 'mysql' },
  sdk.Mounts.of().mountVolume({
    volume: sdk.volumes.db,
    subpath: null,
    mountpoint: '/var/lib/mysql',
    readonly: false,
  }),
  'mysql-sub',
)

return sdk.Daemons.of(effects)
  .addDaemon('mysql', {
    subcontainer: mysqlSub,
    exec: {
      command: sdk.useEntrypoint(['--bind-address=127.0.0.1']),
      env: { MYSQL_ROOT_PASSWORD: dbPassword, MYSQL_DATABASE: 'my-app' },
    },
    ready: {
      display: null,
      fn: async () => {
        const { exitCode } = await mysqlSub.exec(['mysql', '-h', '127.0.0.1', '-u', 'root', '-e', 'SELECT 1'], {
          env: { MYSQL_PWD: dbPassword },
        })
        return exitCode === 0 ? { result: 'success', message: null } : { result: 'starting', message: null }
      },
    },
    requires: [],
  })
  .addDaemon('app', {
    // ...
    requires: ['mysql'],
  })
```
