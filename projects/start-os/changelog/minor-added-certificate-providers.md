---
release-notes: true
---

- Import your own certificates, wildcard certificates included, with `start-cli net certificate import`, and choose them as a domain's certificate provider. StartOS serves the provider's longest-lived certificate covering each name and removes expired certificates automatically.
- Private domains can use Let's Encrypt or an imported certificate instead of the server's root CA. Let's Encrypt for a private domain needs public DNS and port 443 forwarded on one of your gateways.
