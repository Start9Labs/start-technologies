---
release-notes: false
---

- `backup target cifs add` and `volumes create <name> cifs` take `--port` for an SMB share that doesn't listen on 445. `backup target update-cifs` and `volumes update-cifs` take `--port` to change it and `--default-port` to go back to the default; without either, the current port is kept. The legacy `backup target cifs update` replaces the whole definition, so it requires `--port` or `--default-port`.
