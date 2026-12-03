---
release-notes: true
---

- Declare `smtp: true` and read the SMTP server the user assigns to the service with `sdk.getSmtp(effects)`, reactively. Move credentials stored through `smtpInputSpec` into StartOS once with `sdk.smtp.importLegacy` in the migration of the first version that declares it. Requires StartOS 0.4.3 and an SMTP-capable Start CLI 3.0.0 or later.
