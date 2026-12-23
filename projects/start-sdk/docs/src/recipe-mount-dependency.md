# Mount Volumes from Another Service

Some services need read-only access to files from another service — media files from a file manager, credentials a node publishes for its dependents. Mount a dependency's volume into your container.

## Solution

In the `Mounts` chain in `setupMain()`, use `.mountDependency()` typed against the dependency's manifest. Specify the dependency's `volumeId`, a `subpath` (or `null` for the whole volume), a `mountpoint` in your container, and `readonly: true`. In `dependencies.ts`, declare the dependency with `kind: 'exists'` (if you just need the files) or `kind: 'running'` (if the dependency must be active).

**Mount the narrowest thing the dependency publishes for dependents, never its data volume to reach one file in it.** `readonly` stops writes, not reads: everything on the mount — wallets, seeds, its `store.json`, the credentials it holds for other services — is readable by your image, and a Unix socket on it still gives you the full RPC. For a credential (an RPC cookie, macaroon, rune), mount the tier on the dependency's `public` volume that grants only what you need (`volumeId: 'public', subpath: 'readonly'`); if the dependency publishes none, add one to it first (see [Publishing credentials for dependents](dependencies.md#publishing-credentials-for-dependents)). Read the credential where it is mounted. Don't copy it onto your own volume or into your config file, where every backup of your service carries it; fix an ownership mismatch with [`idmap`](main.md#remapping-ownership-idmap) on the mount, and hand the app a credential it wants inline through an environment variable.

To check whether a dependency folder can be mounted, try a read-only mount in `sdk.SubContainer.withTemp()`. A missing `subpath` fails without creating it; a read-write mount creates the folder and succeeds. A failed probe does not establish that the folder is missing. Use the boolean only when the integration can be skipped on any probe error. For a required folder, let the error propagate so setup reports the cause.

```typescript
const canMount = (effects: T.Effects, subpath: string) =>
  sdk.SubContainer.withTemp(
    effects,
    { imageId: 'my-app' },
    sdk.Mounts.of().mountDependency({
      dependencyId: 'my-dependency',
      volumeId: 'public',
      subpath,
      mountpoint: '/mnt/check',
      readonly: true,
    }),
    'check-mount',
    async () => true,
  ).catch(() => false)
```

**Reference:** [Dependencies](dependencies.md#reaching-a-dependency) · [Volume Mounts](main.md#volume-mounts)
