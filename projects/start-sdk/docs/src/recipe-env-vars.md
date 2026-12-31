# Pass Config via Environment Variables

Some services expect configuration through environment variables rather than config files. StartOS lets you set them in the daemon's `exec.env` object, with values sourced from file models, store.json, or hardcoded strings.

## Solution

Read values from file models or store.json in `setupMain()`, then pass them as the `env` property of the daemon's `exec` config. Values can be read reactively with `.const(effects)` so the daemon restarts when config changes. Hardcoded values like ports and feature flags can be set as plain strings directly in the `env` object.

**Reference:** [Main](main.md#environment-variables) · [File Models](file-models.md)
