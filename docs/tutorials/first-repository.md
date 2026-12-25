# Your first zippy repository

In this tutorial we will set up zippy-git, put a Word document under version control, change one word in it, and see that git stores only that change. Then we will clone the repository as a colleague would and get back exactly the same document.

It takes about 15 minutes, plus a few minutes to build. You need Linux, macOS or WSL with `git` 2.11 or newer, Rust 1.89 or newer (`cargo`) with a C compiler and CMake, and Python 3. Everything happens in a new folder, `~/zippy-tutorial`, so nothing else on your machine is affected except your `~/.gitconfig`.

## Get the extension

Make a folder for the tutorial:

```bash
mkdir ~/zippy-tutorial && cd ~/zippy-tutorial
```

Put the source of zippy-git (the folder with `Cargo.toml`) in `~/zippy-tutorial/zippy`, build it, and put the binary on your `PATH`:

```bash
cargo build --release --manifest-path zippy/Cargo.toml
mkdir -p ~/.local/bin && ln -s ~/zippy-tutorial/zippy/target/release/git-zippy ~/.local/bin/git-zippy
```

The build takes a few minutes the first time. The binary needs nothing else at run time.

We also need a way to write and edit a Word document from the command line. `python-docx` does that; it is only for this tutorial:

```bash
python3 -m venv .venv
.venv/bin/pip install python-docx
```

Check that git can find it:

```bash
git zippy version
```

```
git-zippy 0.1.0
```

If git says `'zippy' is not a git command`, `~/.local/bin` is not on your `PATH`. Add `export PATH="$HOME/.local/bin:$PATH"` to your shell profile, open a new terminal, and go back into `~/zippy-tutorial`.

## Install the filter

Tell git to use zippy-git:

```bash
git zippy install
```

```
git zippy 0.1.0: filter configured (~/.gitconfig), binary /home/you/zippy-tutorial/zippy/target/release/git-zippy
```

zippy-git is now configured for every repository on this machine, the way `git lfs install` works.

## Create a repository

A real project has a shared remote on a server. Here, a bare repository in a folder plays that part:

```bash
git init --bare origin.git
git clone file://$HOME/zippy-tutorial/origin.git my-docs
cd my-docs
```

Git warns that you cloned an empty repository. That's fine.

Now tell zippy-git which files are documents:

```bash
git zippy track "*.docx"
```

```
Tracking "*.docx"
Ignoring office lock files in .gitignore: ~$* .~lock.*# (commit it: git add .gitignore)
Commit .gitattributes so every clone gets it: git add .gitattributes
```

Look at what it wrote:

```bash
cat .gitattributes
```

```
*.docx filter=zippy merge=binary -text
```

Every `.docx` in this repository will now go through zippy-git. It also wrote a `.gitignore` that keeps the lock files Word and LibreOffice leave next to an open document out of the repository.

## Add a document

Create a short Word document:

```bash
~/zippy-tutorial/.venv/bin/python -c "
import docx
d = docx.Document()
d.add_heading('Meeting notes', 1)
d.add_paragraph('The budget is 100 euros.')
d.save('notes.docx')"
```

You can open `notes.docx` in Word or LibreOffice if you like; it is an ordinary document. Add it, together with `.gitattributes` and `.gitignore`:

```bash
git add .gitattributes .gitignore notes.docx
```

```
[zippy] set up this repository (hooks, container fetch)
[zippy]   refspecs: 1 added
```

The first time zippy-git runs in a repository it sets the repository up. Now look at what git actually stored for the document:

```bash
git show :notes.docx
```

```
ZIPPY-POINTER git-zippy document; run 'git zippy install', then 'git zippy checkout'
VERSION 1.0
TREE 56a8cc1ef50b0f0fcb6dd982724008a2b1d8cc8c
HASH 0af049211ce081aa7d8dada04bd3155dd73c1d9220854d27e6369c23cf65fc0f
PROFILE zlib-6-8-15-0
DEFAULTS ver=20 flags=0 method=8 ...
ENTRY [Content_Types].xml
ENTRY _rels/.rels
...
ENTRY word/document.xml
...
```

Your `TREE` and `HASH` values will differ. Notice that git didn't store the document's bytes. It stored a short text file, the **pointer**. `TREE` names a git tree that holds the document's unpacked contents. `HASH` is the SHA-256 of your exact `notes.docx`. `PROFILE zlib-6-8-15-0` records how the document was compressed (zlib at level 6, as python-docx does), so it can be rebuilt exactly.

Commit:

```bash
git commit -m "Add meeting notes"
```

The commit records the unpacked document in `refs/zippy/local`, which keeps it on your machine until you push.

## Look inside the stored document

The tree on the `TREE` line is an ordinary git tree. List it:

```bash
git ls-tree $(git show :notes.docx | sed -n 's/^TREE //p')
```

```
100644 blob 42b46334...	[Content_Types].xml
040000 tree 8c77e155...	_rels
040000 tree 28eec049...	customXml
040000 tree 6bb4ca2d...	docProps
040000 tree 6efe731c...	word
```

These are the files inside the `.docx` zip, uncompressed. Git is good at storing files like these.

## Change one word

Change the budget from 100 to 120:

```bash
~/zippy-tutorial/.venv/bin/python -c "
import docx
d = docx.Document('notes.docx')
p = d.paragraphs[1]
p.text = p.text.replace('100', '120')
d.save('notes.docx')"
git add notes.docx
```

Now compare the unpacked contents of the two versions. Save the two tree ids first:

```bash
OLD=$(git show HEAD:notes.docx | sed -n 's/^TREE //p')
NEW=$(git show :notes.docx | sed -n 's/^TREE //p')
git diff --stat $OLD $NEW
```

```
 word/document.xml | 2 +-
 1 file changed, 1 insertion(+), 1 deletion(-)
```

Of all the files inside the document, only `word/document.xml` changed. That one small file is all the new history git needs to store. Without zippy-git, git would store a whole new compressed copy of the document.

Commit and push:

```bash
git commit -m "Raise the budget"
git push origin main
```

The push sends two things: your branch, and `refs/zippy/parts`, which keeps the unpacked documents of the pushed commits reachable.

## Clone it as a colleague

Go back to the tutorial folder and clone the repository again, as if you were a colleague on another machine:

```bash
cd ~/zippy-tutorial
git clone file://$HOME/zippy-tutorial/origin.git colleague
```

```
[zippy] set up this repository (hooks, container fetch)
[zippy]   refspecs: 1 added
[zippy] parts tree 89af5922974d fetched with the origin container
```

During the checkout, zippy-git fetched the unpacked document and rebuilt `notes.docx`. Check that it is the same file, byte for byte:

```bash
sha256sum colleague/notes.docx my-docs/notes.docx
```

```
0b3c27f7...d8f3  colleague/notes.docx
0b3c27f7...d8f3  my-docs/notes.docx
```

The two hashes are equal. Finally, ask zippy-git to check the clone:

```bash
cd colleague
git zippy verify
```

```
1 pointer(s) at HEAD: 1 ok, 0 problem(s)
```

## What you have done

You installed zippy-git, tracked `.docx` files in a repository, and committed a document. You saw that git stores a pointer plus the unpacked parts, that a one-word edit changes a single part, and that a clone rebuilds the document byte-identical.

From here:

- To use zippy-git in a real project, see [How to start tracking documents](../how-to/track-documents.md).
- To learn why unpacking saves so much space, read [About storing zip documents in git](../explanation/why-unpack.md).
- To remove the tutorial, run `git zippy uninstall` outside any repository, then delete `~/zippy-tutorial` and `~/.local/bin/git-zippy`.
