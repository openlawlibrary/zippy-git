# How to add a compression profile

Add a profile when documents from some program keep landing on the slower tiers (`deflate=`, `preflate=` in their pointers) and you know, or can find, the compressor settings that program uses. A profile is data: one entry in `src/compression/profiles.json`. No code changes, and no pointer format change: a pointer writes the settings themselves, so every existing build can already check out documents stored with your new profile. The table is compiled into the binary, so the entry takes effect when you build.

This guide assumes you can build the extension and run its test suite.

## 1. Find the settings

Add a sample document in a scratch repository and read its pointer:

```bash
git zippy track "*.docx"
git add sample.docx
git cat-file -p :sample.docx | grep -c ' deflate='
git cat-file -p :sample.docx | grep -o ' deflate=[^ ]*' | sort | uniq -c
```

- Most parts show the same `deflate=zlib-<level>-<memLevel>-<windowBits>-<strategy>` with no `events=`: those four numbers are the profile.
- They also show `events=<n>S` at the very end of each part: the program flushes before finishing; use `"flush": "sync"`.
- Parts show `preflate=` only: the program does not use zlib or zlib-ng with settings the search covers. A table entry cannot describe it; stop here and keep the fallback.

## 2. Add the entry

Append to the `profiles` list in `src/compression/profiles.json`:

```json
{"name": "acme-writer", "engine": "zlib", "level": 4, "memlevel": 8, "wbits": 15, "strategy": 0, "flush": "none",
 "producers": "Acme Writer 12 (docx export)"}
```

| Key | Values |
|---|---|
| `name` | A label for people: logs and `git zippy profiles`. Never written to a pointer. |
| `engine` | `zlib` or `ng` (zlib-ng 2.2) |
| `level`, `memlevel`, `wbits`, `strategy` | zlib's `deflateInit2` arguments: 0-9, 1-9, 9-15, 0-4 |
| `tune` | Optional: the four `deflateTune` arguments |
| `flush` | `none`; `sync` (a sync flush before finishing); `full` (a full flush after each piece, as desktop Word writes) |
| `producers` | Which programs write this |

Append; do not insert or reorder. Clean tries profiles in list order, so a new entry in the middle can change which pointer an existing document gets.

A table with a duplicate name, two entries for the same compressor, an unknown key or an out-of-range value is refused: `cargo test` fails, and the binary stops with the reason when it loads the table.

## 3. Check it

```bash
cargo build --release && cargo test --release
git zippy profiles          # the new line: zlib-4-8-15-0   acme-writer
```

Add the sample again with `ZIPPY_FULL_CLEAN=1 git add --renormalize sample.docx`; its pointer now reads `PROFILE zlib-4-8-15-0` with bare `ENTRY` lines.

## 4. Pin it with a golden pointer

The tests live in the [`docx-git-extension-python`](https://github.com/openlawlibrary/docx-git-extension-python) repository. There, add a case to `CASES` in `tests/integration/test_golden.py` that builds a document the way the program does (see `_sharepoint_like` for a pattern; never commit a real document), then:

```bash
pytest tests/integration/test_golden.py --zippy <build dir> --zippy-install="" --update-golden
git status tests/golden      # only your new case may appear
```

If any existing golden pointer changed, your entry changed what clean writes for other documents: move it to the end of the list or drop it.

## What you must not do

- **Change or remove an entry** that has shipped. Documents already stored still check out (their pointers carry the settings), but unchanged documents would get different pointers on a full re-clean, and two people adding the same document with different builds would conflict.
