# About byte-identical rebuilds

zippy-git promises that the document you check out is the exact bytes you committed. This page explains why that is hard, and how the pieces of zippy-git work together to keep the promise.

## The difficulty: compression isn't unique

Unpacking a zip is easy; packing it again identically is not. Deflate, the compression used inside `.docx` files, allows many valid encodings of the same data. Which one you get depends on the compressor library, its version, the compression level, its memory setting, and when the program chose to flush or end a block. Word, LibreOffice, Aspose, SharePoint and Word for the web each make different choices, and some mix several within one document.

The zip structure around the compressed data varies too: timestamps, attribute fields, version numbers, extra fields, entry order and comments.

So to rebuild a document, zippy-git must know not only the content but exactly how the program that wrote it would have compressed and packed it.

## Recording the zip structure

The pointer records every zip header field needed to write the archive again, entry by entry. Most entries in a document share the same values, so the pointer writes the common values once on a `DEFAULTS` line and only differences on each `ENTRY` line. This keeps pointers short and readable.

Before trusting this description, clean checks it: it lays the archive out again with the same writer smudge uses, using the original compressed bytes, and compares the result with the document byte for byte. If anything doesn't match (zip64 records, data hidden between entries, disagreeing headers), clean records the difference as a **layout patch**: only the bytes outside the parts' data, so it stays small and doesn't change when a part is edited. Entries whose names can't be paths in a git tree (duplicates, `..`, `.git`) are kept under a numbered name instead. Only a file that isn't a readable zip at all is stored whole.

## Recording the compression: profiles

For the compressed data, zippy-git relies on **profiles**: known settings that reproduce what a given program writes. Clean tries them against each part and records which one matched. Smudge then rebuilds each part once with that profile, without searching. That keeps checkout fast and predictable.

Most documents come from a single program, so clean first looks for one profile that fits every part. Documents touched by more than one program, such as a Word document that SharePoint later updated, get a profile per part.

Some programs end compressed blocks at points that depend on their internal buffers. zippy-git fits those **block breaks** and records their positions on the entry, so the rebuild ends blocks in the same places.

A pointer records a profile as what the compressor does (`zlib-6-8-15-0`: zlib, level 6, memory level 8, ...), not as a name. So a build needs no table of profiles to check a document out, and a profile added later needs no new pointer format. The table of known profiles only decides what clean tries; an entry is not changed once released, because unchanged documents would then get different pointers when they are stored again.

## When no profile fits

Not every compressor is known. Most are zlib or zlib-ng underneath, with some settings and some pattern of flushes, and both can be recovered: clean tries the settings until one reproduces the stream, and reads the flushes from the stream itself, since each kind leaves a recognisable empty block. The pointer then names the settings (`deflate=`) and the flushes (`events=`), and the part rebuilds with nothing extra stored.

For parts no such model reproduces, zippy-git uses a fallback: **preflate-rs**, compiled into the binary, models the compressed stream and records only how the real stream differs from its prediction, typically a few dozen bytes. Clean checks every correction by rebuilding the stream before recording it. Because the correction format can change between preflate-rs releases, the pointer records the version, and smudge refuses to use any other.

If even that fails, the part gets the closest model plus a **residual**: a patch holding only the bytes the model gets wrong. Compressed bytes are never kept as they are, because one edit re-encodes the rest of the stream and every version would cost the whole part again. Parts that can't be unpacked at all (encrypted, or an unsupported compression method) keep their stored bytes, and a file that isn't a readable zip is stored **whole**. These last two tiers can cost more space but mean every document can be committed and checked out.

## The final check

Every pointer carries the SHA-256 of the original document. Smudge computes the hash of what it rebuilt and, if it doesn't match, writes the pointer text instead of a document. A wrong document is never written.

Clean runs the same check before it hands a new pointer to git: it rebuilds the document from the parts it just stored, as a checkout would. A pointer that fails is replaced by one that stores the document whole, so a pointer that can't be checked out isn't committed in the first place.

A document that can't be rebuilt, for this or any other reason (parts missing, offline), doesn't stop the rest: git finishes the checkout, every other document is written, and when git is done zippy-git lists the documents that hold pointer text, with the reason. `git zippy checkout` rebuilds them once the cause is fixed, and `git zippy verify` reports them until then.

## Consequence: clean must be deterministic

The same document must always produce the same pointer, on every machine. Otherwise `git status` would show unchanged documents as modified on some machines. This is why everything that decides the bytes is part of the binary, at a fixed version: zlib, zlib-ng, preflate-rs and the table of profiles. Nothing is taken from the machine (a system zlib may be another version, or zlib-ng in disguise, and compress differently), so machines with the same zippy-git version write the same pointer.

To avoid unnecessary work, and keep pointers stable across upgrades, clean reuses the pointer already in the index when a document's bytes still match its `HASH`. The hash alone isn't trusted for this, since a pointer may have arrived with someone else's commit: the pointer is reused only once it has rebuilt the document in this clone.
