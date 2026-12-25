# How to store documents committed without zippy-git unpacked

A document committed on a machine without zippy-git, uploaded through a web interface, or older than zippy-git in the repository is held by git as the document itself. zippy-git leaves such a document alone: it checks out as it is and shows as unmodified. The first time someone changes it, the new version is stored unpacked like any other.

Convert them yourself when you want their next versions to be small without waiting for an edit, or to have every document stored the same way.

## 1. List them

```bash
git zippy verify
```

```
PLAIN DOCUMENT  contract.docx  (committed as the document itself; stored whole until it changes)
12 pointer(s) at HEAD: 12 ok, 0 problem(s); 1 document(s) stored whole
```

These lines are notes; `verify` still exits 0.

## 2. Convert

```bash
git zippy convert                 # every tracked document in the repository
git zippy convert contract.docx   # or only some paths
```

```
converted  contract.docx
1 document(s) staged as pointers; commit them (git commit)
```

Only files with `filter=zippy` are touched. Documents already stored unpacked keep their pointers.

## 3. Commit and push

```bash
git commit -m "Store contract.docx unpacked"
git push
```

The versions already in history stay whole documents; converting does not rewrite history. Everyone else gets the converted document with their next pull, with no step on their side.
