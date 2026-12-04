---
release-notes: false
---

- Development and GHA image uploads retain their image reservation through upload and upgrade, recover stale output before admission, and reject incomplete or changed bytes before publishing the next image. Older servers without safe upload support reject before upload.
- Private OS repacks preserve their editable workspace after failed builds or space admission and remove incomplete output before retrying. Interrupted builds do not publish a partial OS image. OS updates clear their owned stale download and abandoned repack output before checking available space and identify unreadable images that block safe pruning. Failed or invalid free-space observations stop pruning before rollback images are removed.
