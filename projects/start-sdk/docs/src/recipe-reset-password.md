# Reset a Password

When users lose their admin password, they need a way to generate a new one. A reset action creates a temporary subcontainer, runs the app's password-reset command, and returns the new credentials. This works whether the service is running or stopped, depending on the app.

## Solution

Create an action with `sdk.Action.withoutInput()` that generates a new password using `utils.getDefaultString({ charset, len })`. Use `sdk.SubContainer.withTemp()` to spin up a temporary container, exec the app's password-reset command with `sub.execFail()`, then return the password as a masked, copyable result. A new password does not by itself sign anyone out: find what the reset leaves valid — session cookies and JWTs, API tokens, paired devices — and revoke what the package can (rotate the session-signing key, call upstream's revoke command), then say in the action's `warning` what survives. For multi-user apps, use `sdk.Action.withInput()` with `Value.dynamicSelect` to query the running app for admin users and let the user choose which to reset.

**Reference:** [Actions](actions.md)

## Example

The handler of a no-input action, for an app whose reset command reads the new password from stdin. Keep the password out of command-line arguments, which can appear in process listings and execution errors:

```typescript
async ({ effects }) => {
  const password = utils.getDefaultString({ charset: 'a-z,A-Z,0-9', len: 22 })

  await sdk.SubContainer.withTemp(
    effects,
    { imageId: 'my-app' },
    sdk.Mounts.of().mountVolume({
      volume: sdk.volumes.main,
      subpath: null,
      mountpoint: '/data',
      readonly: false,
    }),
    'reset-password',
    sub => sub.execFail(['my-app', 'reset-password', '--user', 'admin', '--password-stdin'], { input: `${password}\n` }),
  )

  return {
    version: '1',
    title: i18n('Password Reset'),
    message: i18n('Use this password the next time you sign in.'),
    result: { type: 'single', value: password, masked: true, copyable: true, qr: false, launchable: false },
  }
},
```

`execFail` throws when the command exits non-zero. Some reset commands report a failure and still exit `0`: check what yours prints, and throw unless it confirms the reset.
