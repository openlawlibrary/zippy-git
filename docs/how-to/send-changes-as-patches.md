# How to send document changes as patches

This guide shows you how to pass on a commit with `git format-patch` and `git am`, or in a file with `git bundle`, when the commit changes documents.

A patch holds the change to a document's pointer, not the document's parts. So the receiver has to get the parts another way.

## With a remote you both use

1. The sender pushes the commit to a branch. This publishes the parts:

   ```bash
   git push origin my-change
   ```

2. The sender writes the patch and sends it:

   ```bash
   git format-patch -1
   ```

3. The receiver applies it. zippy-git fetches the parts from the remote and rebuilds the document:

   ```bash
   git am 0001-my-change.patch
   ```

## If the parts were not pushed first

`git am` still succeeds, but the document holds its pointer text and zippy-git says that its parts tree is not in this repository. A push of that commit is refused, so nobody else gets a document they can't check out.

Once the sender has pushed the branch, the receiver restores the document:

```bash
git zippy checkout
```

## Without a remote you both use

Send a bundle instead of a patch. It can hold the parts too.

1. The sender packs the branch, here `main`, and the unpushed parts:

   ```bash
   git bundle create change.bundle main refs/zippy/local
   ```

   `refs/zippy/local` holds the parts of **every** unpushed commit in this clone, on all branches. Don't send the bundle to someone who may not see them.

2. The receiver fetches the parts first, then pulls the branch:

   ```bash
   git fetch change.bundle refs/zippy/local:refs/zippy/from-bundle
   git pull change.bundle main
   ```

3. When the receiver has pushed the branch, the parts are published and the extra ref can go:

   ```bash
   git update-ref -d refs/zippy/from-bundle
   ```

A bundle made this way holds only parts that were not pushed. A receiver who lacks the earlier ones too, because they have never fetched from the remote, can't rebuild the documents that need them.
