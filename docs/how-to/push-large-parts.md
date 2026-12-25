# How to push a document with a part over the host's size limit

This guide helps when `git push` fails because one part of a document is too large for the git host. GitHub, for example, rejects files over 100 MB (error `GH001`). A very large document can have a `word/document.xml` of that size, and by default XML parts are stored in git, not LFS.

zippy-git pushes the parts before the branch, so when this happens the branch isn't pushed either.

## Send that document's XML to LFS

It assumes Git LFS is set up for the repository (see [How to keep document images in Git LFS](store-images-in-lfs.md)).

1. Add a line for just that document to `.gitattributes`, **after** the general `*.docx` line, so it takes precedence:

   ```
   *.docx filter=zippy merge=binary -text zippy-lfs=jpg,jpeg,png
   big-report.docx filter=zippy merge=binary -text zippy-lfs=jpg,jpeg,png,xml
   ```

2. Re-add the document:

   ```bash
   git add .gitattributes
   git add --renormalize -- big-report.docx
   git commit --amend    # or a new commit, if the old one was already pushed
   ```

3. Push again.

## The part from the failed attempt

Nothing has to be cleaned up. A push sends the remote only the parts of the commits being pushed, so once the commit with the large part is amended away, that part is no longer sent. It stays in this clone's own `refs/zippy/parts`, which is never pushed as it is. Run `git zippy verify` after the push to check.

## Alternative

Leave the document out of zippy-git: give it a line without `filter=zippy`, or keep it out of the repository.
