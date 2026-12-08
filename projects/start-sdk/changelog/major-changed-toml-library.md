---
release-notes: false
---

- `FileHelper.toml` and the `TOML` / `toml` exports use `smol-toml` instead of the unmaintained `@iarna/toml`. Strings with more than one control character, or with DEL, now round-trip; the old serializer wrote files it could not read back. Integers beyond `Number.MAX_SAFE_INTEGER` still parse as `bigint` and now write back exactly. Replace `TOML.JsonMap` with `TOML.TomlTable`. The `parse.async`, `parse.stream`, and `stringify.value` helpers are no longer available.
