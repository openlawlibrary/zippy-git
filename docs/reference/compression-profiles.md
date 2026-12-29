# Compression profiles

A profile is the compressor settings that reproduce a part's compressed bytes exactly. Each pointer records the profile of every part as [profile text](pointer-format.md#profile-text), so checkout rebuilds each part once, without searching and without a table of profiles. The table below is what clean chooses from (`src/compression/profiles.json`, compiled into the binary and printed by `git zippy profiles`); to extend it, see [How to add a compression profile](../how-to/add-a-compression-profile.md).

## Profiles

| In a pointer | Name | Compressor | Producers |
|---|---|---|---|
| `zlib-6-8-15-0` | `python-docx` | zlib level 6, memLevel 8 | python-docx, Python `zipfile`, LibreOffice, Java (Apache POI, docx4j), JSZip, pandoc, Info-ZIP `zip -6` text parts |
| `zlib-6-7-15-0+tune8.4.258.32+full` | `msword` | Word's tuned zlib with full flushes | desktop Word |
| `zlib-5-1-15-0` … `zlib-5-9-15-0` | `aspose-ml#1` … `aspose-ml#9` | zlib level 5, memLevel 1 to 9 | Aspose.Words |
| `zlib-6-9-15-0+sync` | `sharepoint` | zlib 6/9, sync flush before the end | SharePoint, for package parts it rewrites (`[Content_Types].xml`, rels, `docProps/core.xml`) |
| `zlib-1-9-15-0+sync` | `sharepoint-fast` | zlib 1/9, sync flush before the end | SharePoint, for parts it adds (`customXml/*`, `docProps/custom.xml`) |
| `ng-6-8-15-0` | `word-web` | zlib-ng 2.2, level 6 | Word for the web (.NET 9+), saving the document |
| `ng-1-8-15-0` | `word-web-fast` | zlib-ng 2.2, level 1 | Word for the web, for parts it adds |
| `zlib-9-9-15-0` | `infozip-9` | zlib 9/9 with block breaks | Info-ZIP `zip -9` |

The names are labels for people; a pointer holds only the first column. zlib and zlib-ng (2.2.5) are built into the binary, so every machine has every profile.

## Special `PROFILE` values

| Value | Meaning |
|---|---|
| `fallback` | No profile reproduced any part. Each deflated part has a deduced `deflate=` model or `preflate=` corrections. |
| `original` | The document is stored whole at `.zippy/original`: it isn't a zip clean can read (not a zip, no entries, overlapping entries), its pointer would break a [limit](pointer-format.md#limits), or the pointer clean wrote did not rebuild it (clean then prints `stored whole, because ...`). |

## Storage tiers

For each part, clean uses the first tier that reproduces it:

| Tier | Pointer | Extra storage |
|---|---|---|
| 1. Profile | `PROFILE` or `profile=`, maybe `flush=`/`breaks=` | none |
| 2. Deduced compressor | `deflate=`, maybe `events=` | none |
| 3. Fallback corrections | `preflate=` | typically 30–80 bytes per part |
| 4. Closest model + residual | `deflate=` or `codec=`, and `residual=1` | the bytes the model gets wrong, at `.zippy/residual/<name>`; about the part's compressed size only when no model comes near |
| 5. Whole document | `PROFILE original` | the whole document, as in plain git |

bzip2 and LZMA parts go through tiers 2 and 4 with a codec model (`codec=`) instead of a deflate one. A part that can't be unpacked at all (encrypted, Deflate64 or another method, a damaged stream) keeps its stored bytes (`opaque=1`), which cost what they would in plain git; the document's other parts are still unpacked.

What the zip writer doesn't reproduce outside the parts' data - zip64 records, extra bytes before, between or after entries, local and central headers that disagree - goes into a layout patch (`ARCHIVE layout=1`), typically a few hundred bytes.

## How clean picks profiles

1. **One profile for the whole document**, if one fits every part:
   - the full-flush profile (`msword`) when every deflated part ends with or contains a flush;
   - the sync-flush profiles when every part ends with a sync flush;
   - otherwise the plain profiles, tried in order of how much of the largest part each reproduces, with block breaks fitted where needed.
2. **Otherwise, a profile per part**, largest part first: the profiles already used in the document, then every profile the stream's shape allows; exact matches before block-break fits.
3. **Remaining parts** get a deduced compressor model (`src/compression/deduce.rs`): zlib or zlib-ng parameters found by search, plus the flushes read from the stream.
4. **Parts no model reproduces** go to the fallback (preflate-rs, built in); parts it can't model get the closest model and a residual.

The `PROFILE` line gives the profile most parts use; other parts carry `profile=`.
