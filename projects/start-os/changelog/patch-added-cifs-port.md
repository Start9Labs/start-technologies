---
release-notes: true
---

- CIFS backup targets and shared volumes accept a port, so StartOS can back up to an SMB share that doesn't listen on 445, such as Samba on another StartOS server.
- Calls to the legacy `backup.target.cifs.update` RPC must include `port`: pass a port number, or `null` to use the default SMB connection. Use `backup.target.update-cifs` to keep the saved port by omission.
