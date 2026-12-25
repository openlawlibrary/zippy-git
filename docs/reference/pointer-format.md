# Pointer file format 1.0

For each tracked document, git stores a pointer: a UTF-8 text file with one fact per line. `src/pointer.rs` holds the writer and the parser. This page describes 1.0, the only version.

## Example

```
ZIPPY-POINTER git-zippy document; run 'git zippy install', then 'git zippy checkout'
VERSION 1.0
TREE be10c2f9ce2dfb27c12dd4b063685180d95e04eb
HASH da7da6feb0040ed37ce506aa4e8af859fedb97de87a5212b615bd97bdc6df544
PROFILE zlib-6-7-15-0+tune8.4.258.32+full
FALLBACK preflate-rs/0.7.6
DEFAULTS ver=20 flags=0 method=8 time=0 date=33 made=45 cdver=20 cdtime=0 cddate=33 iattr=0 eattr=0 dd=0 lextra= cextra= comment=
ENTRY [Content_Types].xml
ENTRY word/document.xml flush=27118,40102
ENTRY customXml/item1.xml flags=6 profile=zlib-1-9-15-0+sync
ENTRY word/settings.xml deflate=zlib-1-7-15-0 events=6589PS
ENTRY docProps/app.xml preflate=AAAECgAEIAFM...
ENTRY word/odd.xml deflate=zlib-0-8-15-0 residual=1
```

## Lines

Lines appear in this order.

| Line | Required | Content |
|---|---|---|
| `ZIPPY-POINTER ...` | yes | Fixed notice for people who see a pointer instead of a document |
| `VERSION <major>.<minor>` | yes | Always the second line |
| `TREE <oid>` | yes | Git tree holding the unpacked parts |
| `HASH <sha256>` | yes | SHA-256 of the exact document bytes; smudge refuses to write a document that doesn't match |
| `PROFILE <profile>` | yes | The [compression profile](#profile-text) most parts use, or `fallback`, or `original` |
| `FALLBACK preflate-rs/<version>` | when any entry has `preflate=` | The preflate-rs version that made the corrections |
| `ARCHIVE [comment=<hex>] [layout=1]` | when the zip has a comment or a layout patch | The archive comment; `layout=1`: the patch from the writer's output to the original zip's headers and extra bytes is at `.zippy/layout` |
| `DEFAULTS <field>=<value> ...` | yes, except for `original` | Header values an `ENTRY` doesn't repeat |
| `ENTRY <name> [<field>=<value> ...]` | one per zip entry, in archive order | Entry name and anything that differs from `DEFAULTS` |

A `PROFILE original` pointer has only the first five lines; the document is stored whole at `.zippy/original` in the parts tree.

## Header fields

Used on `DEFAULTS` and, where they differ, on `ENTRY`:

| Field | Zip header value |
|---|---|
| `ver` | Version needed to extract (local header) |
| `flags` | General purpose bit flags |
| `method` | Compression method (0 stored, 8 deflate) |
| `time`, `date` | DOS modification time and date (local header) |
| `made` | Version made by |
| `cdver` | Version needed to extract (central directory) |
| `cdtime`, `cddate` | DOS time and date (central directory) |
| `iattr`, `eattr` | Internal and external file attributes |
| `dd` | Data descriptor after the data: 0 none, 1 without signature, 2 with signature |
| `lextra`, `cextra` | Extra field bytes (local, central) |
| `comment` | Entry comment |

`DEFAULTS` holds each field's most common value; a tie goes to the first entry in archive order.

## Entry fields

At most one of `flush=`/`breaks=`, `preflate=`, `deflate=`, `codec=`, `opaque=` and `raw=` appears on an entry.

| Field | Meaning |
|---|---|
| `profile=<profile>` | This part uses another [profile](#profile-text) than the `PROFILE` line. Never combined with `preflate=`, `deflate=` or `raw=`. |
| `flush=<gaps>` | Word: uncompressed offsets of the full flushes inside the part |
| `breaks=<gaps>` | Other producers: uncompressed offsets where blocks were cut early |
| `preflate=<base64>` | preflate-rs corrections for this part |
| `deflate=<engine>-<level>-<memLevel>-<windowBits>-<strategy>` | A compressor model clean deduced for this part; engine `zlib` or `ng` (zlib-ng 2.2) |
| `events=<gaps>` | With `deflate=`: where the producer flushed. Each gap is followed by the flushes at that offset: `B` Z_BLOCK, `P` partial, `S` sync, `F` full |
| `codec=<name>` | A bzip2 or LZMA part: `bzip2-<level>` or `lzma-<preset>[e]-<header hex>` |
| `residual=1` | With `deflate=` or `codec=`: the model is close but not exact; the patch to the original stream is at `.zippy/residual/<name>` (`.zippy/residual/.zippy/part/<n>` with `part=`) |
| `part=<n>` | The entry's name can't be a path in the tree (a duplicate, another part's folder, `.` or `..`, a leading `/`, a `\` or `:`, a name git reserves such as `.git*` and its NTFS short forms, a path under `.zippy`, more than 32 path components); its plain bytes are at `.zippy/part/<n>[.ext]`. `n` is the entry's position, from 0 |
| `opaque=1` | The entry can't be unpacked (encrypted, unsupported method, damaged); its stored bytes are at `.zippy/opaque/<n>` |
| `raw=1` | Read but no longer written: the original compressed bytes are at `.zippy/raw/<name>` |

`flush=`, `breaks=` and `events=` list gaps: the first number is the offset from the start of the part, each next one the distance from the previous one.

## Profile text

A profile is written as what the compressor does, not as a name, so a reader needs no table of profiles to rebuild a document:

```
<engine>-<level>-<memLevel>-<windowBits>-<strategy>[+tune<a>.<b>.<c>.<d>][+sync|+full]
```

| Piece | Meaning |
|---|---|
| `engine` | `zlib`, or `ng` for zlib-ng 2.2 |
| `level`, `memLevel`, `windowBits`, `strategy` | `deflateInit2` arguments: 0-9, 1-9, 9-15, 0-4 |
| `+tune<a>.<b>.<c>.<d>` | `deflateTune(good_length, max_lazy, nice_length, max_chain)` after init |
| `+sync` | A sync flush before finishing |
| `+full` | A full flush after every piece the part was written in (the entry's `flush=` offsets) and before finishing |

Examples: `zlib-6-8-15-0` (Python `zipfile`, LibreOffice), `zlib-1-9-15-0+sync` (parts SharePoint adds), `zlib-6-7-15-0+tune8.4.258.32+full` (desktop Word), `ng-6-8-15-0` (Word for the web).

Each profile has exactly one spelling: numbers without leading zeros, the pieces in the order above. A reader refuses any other text, including a piece it does not know. `git zippy profiles` prints the profiles clean chooses from with the names people know them by; the names are never written to a pointer.

`breaks=` is only valid with a plain zlib profile at window 15 (no `+tune`, `+sync` or `+full`); `flush=` only with `+full`.

## Encoding

- **Names:** bytes outside printable ASCII, space, and `%` are written as `%XX`.
- **Byte fields:** lowercase hex. A run of 4 or more zero bytes is written `(N)`.

## Limits

A reader refuses a pointer that exceeds any of these, and clean stores a document whole (`PROFILE original`) rather than write one:

- 1 MiB of pointer text;
- 65,534 `ENTRY` lines;
- 65,535 bytes in one byte field, and 64 MiB for the extra fields and comments of all entries together;
- two entries that read the same part (a repeated name without `part=`);
- an LZMA dictionary above 256 MiB in a `codec=`;
- a `TREE` that is not a tree object.
- an entry name longer than 65,535 bytes, or (without `part=`) with more than 36 folder levels;
- a profile whose `tune` values are outside zlib's own: good length and max lazy 0 to 258, nice length 1 to 258, max chain 1 to 4096;
- a parts tree that lists a folder the entries name more than once.

clean also stops describing a part in detail, and stores it by a simpler tier, when: its deflate stream has more than 65,536 blocks (no preflate corrections) or more than 4,096 block ends or flush points (no fit); a fit has compressed 64 times the part's size plus 1 MiB (less for a part under 4 KiB: 320 times its size); an LZMA dictionary is over 64 MiB (no codec model; reading allows 256 MiB). Per document: the compressor search runs on at most 128 MiB of parts, largest first (`ZIPPY_MAX_SEARCH_MB`); the first 8 compressor models found are tried first on later parts; 32 MiB of bzip2 and LZMA parts are searched for their settings, and later ones get the first candidate and a residual; the layout patch spends a fixed amount of work on real diffs and writes the remaining gaps as plain replacements.

`git zippy verify`, `prune`, `sync` and the hooks read at most 5,000,000 changed files and 512 folder levels of one commit; a commit beyond that is reported and not read.

A checkout opens only the files of the parts tree that the pointer's entries name, at most 36 folder levels deep and 262,140 files, and reads at most 4 GiB of parts for one document (more when `ZIPPY_MAX_UNPACKED_MB` is larger).

## Versioning

- A minor version may only add information an older reader can safely ignore without rebuilding different bytes.
- Anything that changes how a document is rebuilt is a new major version.
- A reader refuses a major version newer than its own.
- **A reader accepts every earlier major version.** Build N will check out documents stored with pointers 1.0 to N, byte for byte (1.0 is the only version so far). The test suite keeps a set of documents, pointers and parts for each version (`tests/golden/<version>/`) and every build must rebuild all of them.
- An unchanged document keeps the pointer it has, whatever its version. A document gets a pointer of the current version when it is edited, or on `ZIPPY_FULL_CLEAN=1 git add --renormalize .`.
- The compressors are part of the format: `zlib` means the bundled zlib and `ng` means zlib-ng 2.2.5, because other releases can compress the same data to other bytes. Both are built into the binary, so nothing on the machine can change them. A release that writes other bytes needs a new pointer version, and documents are rewritten to it with `ZIPPY_FULL_CLEAN=1 git add --renormalize .`. That rewrites the current documents only: earlier commits keep their pointers, so the build must also keep the older compressor for reading them.
- The fallback tool is part of this promise: a pointer with a `FALLBACK preflate-rs/<version>` line needs that exact version (this build has 0.7.6 and refuses any other), so a build that moves to a newer preflate-rs must keep the older one for reading. preflate-rs 0.7.6 stays in every later build for reading: when a newer version is adopted for writing, it is added next to 0.7.6, which is never removed, so a 1.0 pointer with `FALLBACK preflate-rs/0.7.6` checks out with every future build.

## Pointers from before 1.0 was final

Builds made while the format was still changing wrote `VERSION 1.0` pointers that name a profile (`PROFILE msword`) instead of describing it. No released build wrote them, and this build does not read them: the document keeps its pointer text at checkout, and checkout and `git zippy verify` report `pointer of another format` with what to do. To rewrite such a pointer, check the document out with the build that wrote the pointer (or put a copy of the document at its path), then run with the current build:

```bash
git add --renormalize -- <path>
```
