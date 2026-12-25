# How to re-clean documents after upgrading zippy-git

This guide shows you how to store documents again with the current version of zippy-git, for example after an upgrade that adds a compression profile.

zippy-git doesn't redo unchanged documents on its own: if a document's bytes match the pointer already in the index, it keeps that pointer. That keeps `git status` fast, and means an upgrade doesn't show every document as modified.

1. Force a full clean of every tracked document:

   ```bash
   ZIPPY_FULL_CLEAN=1 git add --renormalize .
   ```

   To limit it, give a path instead of `.`. Tracked documents that git holds as the documents themselves (committed without zippy-git) are stored unpacked by this too.

2. See what changed:

   ```bash
   git status --short
   ```

   Only documents that are now stored differently show as modified.

3. Commit them:

   ```bash
   git commit -m "Re-store documents with zippy-git <version>"
   ```

Do this with the zippy-git version the other machines that add documents use (`git zippy version`): the compressors and the profile table are part of the binary, so another version may write different pointers.

## Related

- [How to see how documents were stored](inspect-storage.md), to compare the profile counts before and after.
