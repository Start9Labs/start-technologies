---
release-notes: true
---

- Services can serve every subdomain of a domain you add to them, such as `files.example.com` under `example.com`, and show interface addresses at those subdomains. Let's Encrypt certificates are issued for each subdomain as it is first visited; point a wildcard DNS record (`*.example.com`) where the domain points.
- A domain under another service's wildcard domain cannot be added. If one was added before the service became a wildcard host, the wildcard domain stays off until you remove one of the two.
