# Run a Redis/Valkey Cache

Caching layers improve performance for web applications. Valkey (Redis-compatible) runs as a sidecar daemon with no persistent storage — purely ephemeral.

## Solution

Add a Valkey daemon with no persistent volume (ephemeral cache). Bind it to loopback and disable persistence: `valkey-server --bind 127.0.0.1 -::1 --protected-mode yes --save '' --appendonly no`. The official `valkey/valkey` and `redis` images turn `protected-mode` off, so a cache left on its default bind answers every service on the server, unauthenticated (see [Service-to-Service Networking](service-to-service.md)). Health-check by execing `valkey-cli ping` and comparing stdout to `"PONG"`. Use `display: null` to hide the check from the user since it's an internal implementation detail. The app daemon declares `requires: ['valkey']` to start after the cache is ready.

**Reference:** [Main](main.md)

## Example

```typescript
const valkeySub = sdk.SubContainer.of(effects, { imageId: 'valkey' }, sdk.Mounts.of(), 'valkey-sub')

return sdk.Daemons.of(effects)
  .addDaemon('valkey', {
    subcontainer: valkeySub,
    exec: {
      command: ['valkey-server', '--bind', '127.0.0.1', '-::1', '--protected-mode', 'yes', '--save', '', '--appendonly', 'no'],
    },
    ready: {
      display: null,
      fn: async () => {
        const { stdout } = await valkeySub.exec(['valkey-cli', 'ping'])
        return stdout.toString().trim() === 'PONG' ? { result: 'success', message: null } : { result: 'starting', message: null }
      },
    },
    requires: [],
  })
  .addDaemon('app', {
    // ...
    requires: ['valkey'],
  })
```
