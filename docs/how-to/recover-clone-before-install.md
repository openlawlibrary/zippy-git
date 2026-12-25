# How to get documents out of a clone made before installing

This guide is for a repository you cloned on a machine where zippy-git wasn't installed yet. Its documents contain short text files that start with `ZIPPY-POINTER` instead of document contents.

1. [Install zippy-git](install.md) on the machine. Run the install inside the repository: it then lists the files that still hold pointers.

   ```bash
   git zippy install
   ```

2. Replace the pointers with the documents:

   ```bash
   git zippy checkout
   ```

   Only files whose content is exactly the committed pointer are replaced. Your other changes, staged or not, are kept. To restore some documents only, name them: `git zippy checkout notes.docx`.

3. Check that nothing shows as modified:

   ```bash
   git status --short
   ```

> **Note:** If the report says `pointer of another format`, the pointer was written by a build from before format 1.0 was final and this build does not read it. See [Pointers from before 1.0 was final](../reference/pointer-format.md#pointers-from-before-10-was-final).
