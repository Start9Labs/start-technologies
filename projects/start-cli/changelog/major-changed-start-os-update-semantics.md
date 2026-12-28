---
release-notes: false
---

- StartOS commands take a true/false setting as a value: `wifi set-enabled --enabled true|false`, `server experimental zram --enable true|false`, `host binding set-gua-wan --wan true|false`, and `volumes set-grant --readonly true|false` (or `--revoke`).
- `server set-nut` reads the complete UPS configuration, including `enabled` and any credentials, as JSON on stdin instead of taking `client` or `server` flags and prompting for the password.
- Clearing a StartOS setting takes `--clear`: `net dns set-static <GATEWAY> --clear`, `net gateway set-default-outbound --clear`, `package set-outbound-gateway <PACKAGE> --clear` and `server set-echoip-urls --clear`. Each of them needs a value or `--clear`.
- StartOS options left out keep their saved values: `server set-smtp` keeps the password (`--clear-password`), `server set-keyboard` keeps the keymap, model, variant and options (`--clear-keymap`, `--clear-model`, `--clear-variant`, `--clear-options`), `net acme init` keeps the contacts (`--clear-contact`), `host address domain public add` keeps a re-added domain's authority (`--clear-acme` selects the server's Root CA), and `server registries add` keeps a connected registry's name (`--clear-name`).
- `auth key add` refuses a key that is already enrolled, and `net vhost add-passthrough` refuses a hostname and port that already have a passthrough; remove it first to change it.
