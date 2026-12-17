---
release-notes: false
---

- Development and GHA image uploads retain their image reservation through upload and upgrade, recover stale output before admission, and reject incomplete or changed bytes before publishing the next image. Servers without the receiver get the same guarded upload through private temporary helpers.
- Private OS repacks preserve their editable workspace after failed builds or space admission and remove incomplete output before retrying. Interrupted builds do not publish a partial OS image. OS updates clear their owned stale download and abandoned repack output before checking available space and identify unreadable images that block safe pruning. Space admission recovers abandoned repack and upload partials. Failed free-space observations and retained image aliases stop pruning before rollback names are lost without reclaiming space.
