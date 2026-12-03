# SMTP

Add third-party SMTP servers to StartOS so that services like Nextcloud, Vaultwarden, and Gitea can send email notifications. SMTP servers are managed under **System > SMTP**, and each service that sends email is assigned one of them on its own page.

> [!WARNING]
> This guide is _not_ for using StartOS as an email server. It is for granting StartOS the simple ability to _send_ emails through a 3rd party SMTP server. To run your own mail server, see [Self-Hosting with Stalwart](/email-guides/self-hosting.html).

## Getting SMTP Credentials

You need credentials from a provider that will send mail for you. [SMTP Credentials](/email-guides/smtp-credentials.html) in the Email Guides walks through getting them from Forward Email (which we recommend), Amazon SES, Gmail, Mailgun, Proton Mail and SendGrid.

## Adding an SMTP Server

1. Navigate to `System > SMTP` and click **Add**.

1. Optionally give the server a **Label**; it defaults to the server's host.

1. Select your provider, or **Other** for any provider not listed, and enter your credentials. Choosing a listed provider pre-fills its host and defaults to TLS on port 465; to use STARTTLS instead, set **Connection Security** to **STARTTLS** and the **Port** becomes **587**. The **Default from** address may include a display name, e.g. `Your Name <you@yourdomain.com>`.

1. Hit "Save".

1. From the server's menu, choose **Send test email** and send yourself a test. Remember to check your spam folder. If the email goes to spam, mark it as not spam.

You can add as many servers as you like. The **Used by** column shows services assigned to each server. Removing the server migrated from the old system-wide setting also turns off mail for services still using that setting.

## Assigning a Server to a Service

1. Go to the service's dashboard and open **Email**. Only services that support it show this page.

1. Choose an **SMTP server**, or **None** to turn the service's email off. **Add a server** adds a new one and assigns it in one step.

1. Optionally set a **From address for this service**, replacing the server's default from address.

The server you choose replaces any email settings made inside the service itself.

When a service is updated to a version that supports this page, the SMTP settings it already had are added to the list of servers and assigned to it automatically, so it keeps sending mail. Identical settings used by several services become one server. Once moved, these settings live in StartOS and are not part of a [backup](backups.md#what-a-backup-does-not-include).
