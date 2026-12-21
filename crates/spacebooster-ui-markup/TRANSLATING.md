# Translating Spacebooster

One catalog per language holds everything the app shows:
`translations/<code>/LC_MESSAGES/spacebooster-ui-markup.po` (gettext).

- **The markup's strings** (`@tr(…)` in `ui/`) and **the app's own** (`tr!`, `trn!`, `trc!` in
  `crates/spacebooster-ui/src`) use `{}` for each value in order, `{0}`… for a given one, and `{n}`
  for the count of a plural.
- **The engine's messages** carry a `msgctxt`: their Fluent-style id (`trash-why`). Their
  placeholders have names (`{bytes}`, `{app}`, `{date}`); keep every one, in any order.
- Month abbreviations have the context `month`; the date pattern `{0} {1} {2}` is day, month,
  year and may be reordered.

After changing any source string, refresh the template and every catalog (needs gettext's
`msgmerge`):

```sh
python3 crates/spacebooster-ui-markup/tools/extract.py
```

Then translate the new entries; `cargo test -p spacebooster-ui catalogs_are_complete` fails until
every language has every message with the same placeholders. A new language needs its folder,
an entry in `CATALOGS` (`src/lib.rs`), `LANGUAGES` (`spacebooster-ui/src/i18n.rs`) and in
`LANGUAGES` of `tools/extract.py`.
