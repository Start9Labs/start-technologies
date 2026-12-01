# Trusting Your Root CA

In order to establish a secure (HTTPS) connection with your router on the local network, it is necessary to download and trust your router's Root Certificate Authority (Root CA).

Your router creates its Root CA during setup. Updates that preserve its settings keep its key and existing device trust, but may reissue the certificate with a different fingerprint.

> [!NOTE]
> You must repeat this guide for each device you want to connect to the router's web interface over HTTPS.

## Step 1 - Download

There are two ways to download your router's Root CA.

- ### Option 1: HTTP LAN

  Visit `http://router.lan` (_not_ HTTPS) or your router's LAN IP address (`http://192.168.0.1` by default) and click "Download".

- ### Option 2: StartWRT Dashboard

  If you are logged in, navigate to `System > Settings > General` and click "Download Root CA".

On an iPhone or iPad this downloads a configuration profile; everywhere else it saves the certificate as `startwrt-ca.crt`. When you inspect or install it, the certificate is named "StartWRT Local Root CA" followed by a short random identifier (e.g. "StartWRT Local Root CA 3f8a1b2c") — each router generates a unique one so a reflashed device's new CA won't collide with one you already trust.

## Step 2 - Trust

Select your platform:

{{#tabs global="platform" }}
{{#tab name="Mac" }}

1. Locate your Root CA and double click it. Keychain Access will launch. You will be prompted for your Mac credentials. Select "Modify Keychain".

1. Press Command + Spacebar to launch a program, type in Keychain Access and select the resulting Keychain Access program to open it.

1. In the Keychain Access program, make sure **System** is selected on the left-hand side under **System Keychains**

1. Your router's CA certificate will be displayed among the imported certificates in Keychain Access. Right-click on the imported CA cert and select _Get Info_.

1. The details of your CA certificate will be displayed in a new dialog window. Expand the "Trust" heading, then select "Always Trust" on **Secure Sockets Layer (SSL)** and **X.509 Basic Policy**.

   Click the red (x) button at the top left of the dialog window.

1. You will then be prompted again for your Mac credentials. Click **Update Settings**.

1. You will see your router's CA certificate as trusted now, signified by a blue (+) sign and the CA cert information will now say "This certificate is marked as trusted for all users" in Keychain Access.

1. If using Firefox, Thunderbird, or Librewolf, complete this [final step](#3-mozilla-apps-firefox-thunderbird-librewolf).

{{#endtab }}
{{#tab name="Windows" }}

1. Click the "Start" menu, type `mmc`, and select "Run as administrator" to access the Windows Management Console. When prompted with the "User Account Control" window, select "Yes" to allow this program to run.

1. When the Management Console opens, navigate to `File > Add/Remove Snap-in`.

1. Select "Certificates" in the left side menu, then "Add". This will open another window.

1. Select "Computer account" and click "Next". Leave defaulted options on the next screen and click "Finish".

1. When you return to the "Add or Remove Snap-ins" page, ensure "Certificates (Local Computer)" exists under "Console Root" in the "Selected snap-ins" section, then click "OK".

1. In the left hand menu of the Management Console, navigate to `Certificates (Local Computer) > Trusted Root Certification Authorities > Certificates`.

1. Right click on the "Certificates" directory, then navigate to `All Tasks > Import`.

1. Click "Next" on the first page of the Certificate Import Wizard, then click the [Browse...] button and use the resulting dialog window to navigate to the location on the Windows filesystem where you saved the downloaded Root CA certificate, select that file, then click "Open". Next, click "Next".

1. On the "Certificate Store" window, ensure that it says "Trusted Root Certificate Authorities" and click "Next". Then click "Finish" on the final screen.

1. Select "OK" when the import is successful.

1. Verify your router's Root CA certificate is in the "Certificates" folder.

1. If using Firefox, Thunderbird, or Librewolf, complete this [final step](#3-mozilla-apps-firefox-thunderbird-librewolf).

{{#endtab }}
{{#tab name="iOS" }}

> [!NOTE]
> Download your Root CA in **Safari**. iOS and iPadOS only install certificate profiles downloaded through Safari — Chrome, Firefox, and other browsers cannot complete this step.

1. Tap "Download". Safari will ask permission to download a configuration profile — tap "Allow". When the `Profile Downloaded` dialog appears, tap "Close".

1. Head to _Settings > General > VPN & Device Management_.

1. Under "DOWNLOADED PROFILE", tap your `StartWRT Root CA (router.lan)` profile.

1. Tap "Install" in the top-right corner and enter your passcode if prompted.

1. Your Root CA is self-signed, so iOS warns that the profile is unsigned before continuing. This is expected. Tap "Install" again, then "Install" a final time to confirm.

1. Tap "Done".

1. Go to `Settings > General > About > Certificate Trust Settings` and enable full trust for your Root CA.

1. Tap "Continue".

{{#endtab }}
{{#tab name="Android / Graphene" }}

This guide applies to Android 13+, GrapheneOS, CalyxOS, and LineageOS.

1. Go to `Settings > Security > More security settings > Encryption & credentials > Install a certificate > CA Certificate > Install Anyway`, then select your Root CA certificate.

1. If using Firefox, you must use [Firefox Beta](https://play.google.com/store/apps/details?id=org.mozilla.firefox_beta), then complete [this final step](#3-mozilla-apps-firefox-thunderbird-librewolf).

{{#endtab }}
{{#tab name="ChromeOS" }}

1. Open Chrome and enter `chrome://certificate-manager` in the address bar. (Equivalently: `Settings > Privacy and security > Security > Manage certificates`.)

1. Under "Local certificates", select "Custom", then expand "Installed by you".

1. Click "Import" and select `startwrt-ca.crt` from your Downloads folder.

1. Verify that "StartWRT Local Root CA" (followed by your router's identifier) now appears in the list and is trusted for identifying websites.

> [!NOTE]
> On older ChromeOS versions, "Manage certificates" opens a dialog with an "Authorities" tab instead. Click "Import" there, select the certificate, and check "Trust this certificate for identifying websites".

> [!TIP]
> ChromeOS only imports PEM-encoded certificates. Your Root CA is already PEM-encoded despite its `.crt` extension, so it imports as-is — but if you see a "file type unsupported" error, rename the file to `startwrt-ca.pem` and try again.

Certificates imported here are trusted by the Chrome browser. If you use the Linux development environment (Crostini) on your Chromebook, it keeps its own certificate store — to trust the CA there too, follow the "Debian / Ubuntu" instructions on the Linux tab from inside the Linux terminal.

{{#endtab }}
{{#tab name="Linux" }}

First, open a terminal and move into the directory where you downloaded your Root CA (usually `~/Downloads`):

    cd ~/Downloads

Then add the certificate to your system's trust store using the instructions for your distribution:

{{#tabs global="distro" }}
{{#tab name="Debian / Ubuntu" }}

This should work for most Debian-based systems, such as Debian, Ubuntu, Mint, PopOS etc.

1.  Install the required packages:

        sudo apt update
        sudo apt install -y ca-certificates p11-kit

1.  Add your Root CA to your OS trust store:

        sudo mkdir -p /usr/share/ca-certificates/start9
        sudo cp "startwrt-ca.crt" /usr/share/ca-certificates/start9/
        sudo bash -c "echo 'start9/startwrt-ca.crt' >> /etc/ca-certificates.conf"
        sudo update-ca-certificates

    If successful, you will see the output `1 added`.

1.  If you use a Chromium browser, such as Chrome or Brave, import your Root CA into the browser as well. On Debian-based systems, Chromium browsers use their own certificate store.
    1. Enter `chrome://certificate-manager` in the address bar, or `brave://certificate-manager` in Brave.

    1. Under "Local certificates", select "Custom", then expand "Installed by you".

    1. Click "Import" and select `startwrt-ca.crt` from your Downloads folder.

    1. Verify that "StartWRT Local Root CA" (followed by your router's identifier) now appears under "Trusted Certificates".

    Repeat this in every Chromium browser and browser profile you use.

{{#endtab }}
{{#tab name="Arch / Garuda" }}

1.  Add your Root CA to your OS trust store:

        sudo pacman -S ca-certificates
        sudo cp "startwrt-ca.crt" /etc/ca-certificates/trust-source/anchors/
        sudo update-ca-trust

    Despite no output from the last command, you can test your app right away.

{{#endtab }}
{{#tab name="CentOS / Fedora" }}

1.  Add your Root CA to your OS trust store:

        sudo dnf install ca-certificates
        sudo cp "startwrt-ca.crt" /etc/pki/ca-trust/source/anchors/
        sudo update-ca-trust

    There will be no output if the `update-ca-trust` command completes successfully.

{{#endtab }}
{{#endtabs }}

If using Firefox, Thunderbird, or Librewolf, complete this [final step](#3-mozilla-apps-firefox-thunderbird-librewolf).

{{#endtab }}
{{#endtabs }}

## 3. Mozilla Apps (Firefox, Thunderbird, Librewolf)

Mozilla apps use their own certificate store and need extra configuration to trust your Root CA. Complete the steps above for your OS first, then follow the steps below.

For more background, see Mozilla's [blog post on why they maintain their own root certificate store](https://blog.mozilla.org/security/2019/02/14/why-does-mozilla-maintain-our-own-root-certificate-store/).

{{#tabs global="platform-mozilla" }}
{{#tab name="Mac / Windows" }}

1. Open the app and enter `about:config` in the URL bar. Accept any warnings that appear.

1. Search for `security.enterprise_roots.enabled` and set the value to "true".

1. Restart the app.

{{#endtab }}
{{#tab name="Android / Graphene" }}

> [!WARNING]
> The regular Firefox app will not work. You must use [Firefox Beta](https://play.google.com/store/apps/details?id=org.mozilla.firefox_beta).

1. Go to `Menu > Settings > About Firefox` and tap the Firefox icon 5 times to enable "developer mode".

1. Go back to `Menu > Settings > Secret Settings` (at the bottom), and tap "Use third party CA certificates".

{{#endtab }}
{{#tab name="Linux" }}

{{#tabs global="distro-mozilla" }}
{{#tab name="Debian / Ubuntu" }}

1.  In the hamburger menu, click "Settings". Search for `security devices` and select "Security Devices..."

1.  When the Device Manager dialog window opens, click "Load".

1.  Give the Module Name a title, such as "System CA Trust Module". For the Module filename, paste in `/usr/lib/x86_64-linux-gnu/pkcs11/p11-kit-trust.so` and hit "OK".

    > [!TIP]
    > The path to p11-kit-trust.so will be slightly different if your processor's architecture is not x86_64.

1.  Verify that the new module shows up on the left hand side and click "OK" in the bottom right.

1.  Restart the app.

{{#endtab }}
{{#tab name="Arch / Garuda / CentOS / Fedora" }}

No special steps required.

{{#endtab }}
{{#endtabs }}

{{#endtab }}
{{#endtabs }}
