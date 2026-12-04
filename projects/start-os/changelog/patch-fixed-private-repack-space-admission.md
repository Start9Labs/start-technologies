---
release-notes: false
---

- Private OS repacks preserve their editable workspace after failed builds or space admission and remove incomplete output before retrying. Interrupted builds do not publish a partial OS image. OS updates clear their owned stale download and abandoned repack output before checking available space and identify unreadable images that block safe pruning.
