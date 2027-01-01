# Upgrading Taiga

Most bumps change nothing an app can see. Prove that from Taiga's own changes, and look further
only where they point.

1. **Find the consumers of the pins.** Read the workspace and app `FRONTEND.md` files. Include
   every app and shared library that resolves Taiga from the manifest being upgraded.
2. **List what those consumers take from Taiga:** what they import, the `--tui-*` variables
   they set, and every place their CSS reaches into Taiga's markup (`::ng-deep`, a Taiga element
   or class selector).
3. **Read what changed in those**, across every release between the two versions: the release
   notes, and Taiga's source, old against new. Keep only what could change how a consumer
   looks or behaves. Two kinds are easy to miss: a changed browser-support test, whose fallback
   is what another engine renders, and anything the consumers' own CSS overrides.
4. **Update the dependencies.** Move packages that Taiga releases together to the same exact
   version. Keep independently released companions on their own exact versions compatible with
   the target release. Update the lockfile.
5. **For each thing kept,** see how other Start9 UIs use it and what their own bumps changed
   for it, then compare the affected consumers' screens and interactions before and after in
   the browser engine it concerns. Fix what broke, and remove a workaround the new version
   makes unnecessary. Refactor nothing else.
6. Run the checks for all affected consumers. With nothing kept in step 3, the dependency
   update and checks are the whole bump.

Report a Taiga bug upstream and mark each workaround for it with a comment that starts
`Workaround: taiga-ui#<issue>`. On every bump, `grep -rn 'Workaround: taiga-ui#'` in the
consumers and drop each one whose fix the new version carries.

The PR names the two versions, what step 3 kept and what came of each, and each visible change
Taiga itself made.
