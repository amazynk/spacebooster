# Design references

`gallery/` holds window screenshots of the component gallery (`spacebooster app --gallery`),
one per section, light and dark.

Regenerate on macOS (needs Screen Recording permission for the terminal):

```bash
for t in light dark; do for i in 0 1 2 3 4 5 6; do
  SPACEBOOSTER_GALLERY_SECTION=$i SPACEBOOSTER_GALLERY_THEME=$t ./target/debug/spacebooster app --gallery &
  sleep 2.5; screencapture -x -o -l "$(swift docs/design/winid.swift Components)" "docs/design/gallery/$i-$t.png"; kill $!
done; done
```

`winid.swift` prints the window number of the first on-screen window whose title contains its
argument (`CGWindowListCopyWindowInfo`).

Screenshots of the app's own screens are taken on a made-up home folder
(`docs/design/sample-home.sh`), never on your own. `SPACEBOOSTER_PAGE=<name>`
(home, results, duplicates, large, map, apps, quarantine, settings) opens the app on that
screen once start-up is done, e.g. after `--summary` has started a search:

```bash
SPACEBOOSTER_PAGE=results ./target/debug/spacebooster app --summary
```

A goal's screen opens with `app --goal <id>` (`downloads`, `large`, … as `spacebooster clean`
lists them); it starts a search when none has run.
