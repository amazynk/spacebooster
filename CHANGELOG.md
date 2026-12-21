# Changelog

## 0.1.1

The first version with Linux packages: an AppImage, a `.deb` and a tarball,
for x86-64.

- Linux: the Space map showed nothing, because every file was taken for
  another drive's.
- Linux: searching for duplicates no longer marks the files it reads as
  opened today, so the next scan still lists old files as old.
- Linux: a sparse file is compared by its content when looking for duplicates.
- Windows: a hard link is no longer offered as a duplicate copy.
- The tests run on Linux, macOS and Windows.

## 0.1.0

The first public version.

- A desktop app and a command line in one program, for macOS.
- Finds caches, system leftovers, old installers, the Trash, apps you don't
  use, large files, exact duplicates and synced files you can keep online
  only. Personal files are listed, never ticked.
- Goals for photos, video, games, music, AI models and development tools.
- Cleaning moves items to quarantine (the Safety net) for 30 days, and Undo
  puts a cleanup back.
- A Space map of any folder or drive, usable from the keyboard.
- Optional reminders when a drive is almost full.
- English, German, Spanish, French and Dutch. The translations are
  machine-assisted and waiting for review.
