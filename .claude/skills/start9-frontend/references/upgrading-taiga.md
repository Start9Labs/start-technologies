# Upgrading Taiga

Most bumps change nothing an app can see. Prove that from Taiga's own changes, and look further
only where they point.

1. **List what the app takes from Taiga:** what it imports, the `--tui-*` variables it sets, and
   every place its CSS reaches into Taiga's markup (`::ng-deep`, a Taiga element or class
   selector).
2. **Read what changed in those**, across every release between the two versions: the release
   notes, and Taiga's source, old against new.
3. **Keep only what could change how the app looks or behaves.** Two kinds are easy to miss: a
   changed browser-support test, whose fallback is what another engine renders, and anything
   the app's own CSS overrides. With nothing kept, move the pins, run the app's checks, and the
   bump is done.
4. **For each thing kept,** see how the other Start9 UIs use it and what their own bumps changed
   for it, then look at the screens and interactions it touches, before and after, in the
   browser engine it concerns.
5. Move every `@taiga-ui/*` pin to the same exact version. Fix what broke, and remove a
   workaround the new version makes unnecessary. Refactor nothing else.

The PR names the two versions, what step 3 kept and what came of each, and each visible change
Taiga itself made.
