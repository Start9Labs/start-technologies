# Set Up SMTP / Email

Services that send email (notifications, password resets, invites) take their SMTP server from StartOS. The user keeps a list of servers in StartOS and assigns one to each service; the package never asks for credentials itself.

## Solution

Declare `smtp: true` in the manifest. Read the assigned server with `sdk.getSmtp(effects).const()` in `setupMain`, or in a reactive init handler for an app configured by file, and pass it to the app, clearing the app's own mail settings when it returns `null`. A package that stored credentials through the deprecated `smtpInputSpec` imports them once with `sdk.smtp.importLegacy` in the `up` migration of its first version that declares `smtp: true`.

**Reference:** [SMTP](smtp.md) · [Manifest](manifest.md) · [Main](main.md)
