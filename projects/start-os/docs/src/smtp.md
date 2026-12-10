# SMTP

Add third-party SMTP servers to StartOS so that services like Nextcloud, Vaultwarden, and Gitea can send email notifications. SMTP servers are managed under **System > SMTP Servers**, and each service that sends email is assigned one of them on its own page.

> [!WARNING]
> This guide is _not_ for using StartOS as an email server. It is for granting StartOS the simple ability to _send_ emails through a 3rd party SMTP server. To run your own mail server, see [Self-Hosting with Stalwart](/email-guides/self-hosting.html).

## Getting SMTP Credentials

You need credentials from a provider that will send mail for you. [SMTP Credentials](/email-guides/smtp-credentials.html) in the Email Guides walks through getting them from Forward Email (which we recommend), Amazon SES, Gmail, Mailgun, Proton Mail and SendGrid.

## Adding an SMTP Server

1. Navigate to `System > SMTP Servers` and click **Add**.

1. Optionally give the server a **Label**; it defaults to the server's host.

1. Select your provider, or **Other** for any provider not listed, and enter your credentials. Choosing a listed provider pre-fills its host and defaults to TLS on port 465; to use STARTTLS instead, set **Connection Security** to **STARTTLS** and the **Port** becomes **587**.

1. Hit "Save".

1. From the server's menu, choose **Send test email**, enter an address the server is allowed to send from and your own address, and send yourself a test. Remember to check your spam folder. If the email goes to spam, mark it as not spam.

You can add as many servers as you like, one per account: StartOS refuses a second server with the same host, port, security, username and password. Each server also needs its own label. The **Used by** column shows services assigned to each server. Removing the server migrated from the old system-wide setting also turns off mail for services still using that setting.

## Assigning a Server to a Service

1. Go to the service's dashboard and open **Email**. Only services that support it show this page.

1. Set **SMTP** to **Enabled** and choose an **SMTP server**, or set it to **Disabled** to turn the service's email off. **New SMTP server** at the bottom of the form opens **System > SMTP Servers** to add one.

1. Enter the address the service sends from: the **From domain** (after the @), the **From account** (before the @) and, optionally, a **From name** recipients see beside it. The page shows the address recipients will see. Your SMTP provider must allow sending from it.

1. Hit "Save".

The server you choose replaces any email settings made inside the service itself.

When a service is updated to a version that supports this page, the SMTP settings it already had are added to the list of servers and assigned to it automatically, so it keeps sending mail. A server added this way is labeled with the time it was imported, such as `Imported 2026-12-03 14:05`; rename it to whatever you like. Services that used the same account share one server, each keeping its own from address. Once moved, these settings live in StartOS and are not part of a [backup](backups.md#what-a-backup-does-not-include).
