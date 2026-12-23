---
release-notes: false
---

- Updated the OpenWrt base to 25.12.7. It fixes a critical vulnerability in uhttpd, the web server behind LuCI, that let anyone who could reach the router's web interface run commands as root without logging in, and a critical vulnerability in Dynamic DNS updates. It also carries security fixes for dnsmasq, odhcpd, Dropbear, BusyBox, hostapd, procd, Mbed TLS, OpenSSL and musl, and updates SmartDNS to 48.5.
