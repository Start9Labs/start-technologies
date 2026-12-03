---
release-notes: false
---

- Reinstalling StartOS while keeping a data drive carries over settings only from the previous installation that used that drive, never from an unrelated old installation on the target disk. Settings now carry over when the kept data drive is separate from the OS drive, too. Any other StartOS data on the OS drive is overwritten, and the installer warns before it does. When a drive holds more than one set of StartOS data, the installer asks which one to keep. Thanks to dritzps for reporting this.
