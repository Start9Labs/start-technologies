---
release-notes: false
---

- Services can stack directories of their own volumes as read-only layers over a subcontainer's image, and keep a subcontainer's writable layer in a volume directory after it is destroyed. Files in a kept layer keep the volume's ordinary ownership. StartOS refuses a subcontainer whose kept layer overlaps a layer directory another running subcontainer uses.
