# photo-org design

How `photo-org` is built and why. For usage, see [README.md](README.md).

## Goals

- Copy photos and videos into a `yyyy/mm` library, one folder per capture month.
- Skip files whose content is already anywhere in the library (or, with `--local`, in their target folder).
- Never delete, move, or overwrite user files.
- Get the same folder for a file on every machine, whatever its local time zone.
- Keep the common case cheap: importing mostly new photos should read each one once.

**Non-goals:** moving or renaming files in place, removing duplicates already in the library, editing metadata, verifying the library's integrity, and running as a background sync service.

## Invariants

| Invariant | Enforced by |
|---|---|
| Existing files are never replaced | `persist_noclobber` on every copy; name clashes get `_1`, `_2`, … suffixes |
| No half-written file is ever visible | Copies are staged as hidden temp files in the target folder, then renamed |
| A copy is never published from a changing source | The source's size and mtime are checked again before the rename; any change fails that file |
| Folder dates do not depend on the host | Every date is computed in `--timezone`, never in the machine's local zone |
| A dry run writes nothing | `Options::dry_run` gates `create_dir_all` and copying |
| No state outside the photos themselves | Duplicate checks are rebuilt from the library on every run |
| Each destination folder is listed at most once per run | The library index is built once up front; with `--local`, a folder's entry in `PerFolder` marks it as listed |

## Module map

```
main.rs          CLI: parse args, print events, set exit code
│
├── organize        The command: walk source, decide, copy
│
├── content_index   A set of destination files: sizes up front, hashes on demand
├── walk            Sorted tree walk that skips hidden entries and one folder
├── capture_date    CaptureDate + DateSource; EXIF/CRW/video date, then file times
│   └── ciff        Capture time from Canon CRW files, which EXIF readers cannot parse
├── file_stamp      Size + mtime, to detect a file changing mid-hash or mid-copy
├── digest          Digest newtype; streaming hash, optionally while copying
├── file_times      Carry mtime (and creation time on macOS/Windows) to the copy
└── media           MediaExtension allowlist, MediaSelection (--only), hidden-name check
```

`organize` reports progress through an `Event` callback rather than printing, so the library stays free of output formatting and is testable. `main.rs` turns events into output lines and exits non-zero if any file failed.

## Key data structures

### Run state

```rust
// organize.rs — one per run
struct Organizer<'a, F> {
    dest: &'a Path,
    options: Options,                             // { dry_run, time_zone: Tz, selection }
    dates: DateReader,                            // reuses one EXIF parser buffer
    index: DestinationIndex,                      // what the destination holds, per DuplicateScope
    claimed: ClaimedPaths,                        // paths given out this run (dry runs create no files)
    reporter: Reporter<F>,                        // forwards Events, keeps Summary
}

enum DestinationIndex {
    Library(ContentIndex),                        // default: whole tree, listed before the first copy
    PerFolder(HashMap<PathBuf, ContentIndex>),    // --local: an entry means "already listed"
}
```

`index` and `claimed` are the only state that grows during a run, and both are dropped when it ends. `PerFolder` is keyed by the full destination folder path, such as `~/Photos/2024/07`.

### Content index

```rust
// content_index.rs
pub struct ContentIndex {
    by_size: HashMap<u64, SizeGroup>,   // every indexed file, by byte size
}

struct SizeGroup {
    hashed: HashMap<Digest, PathBuf>,   // first path seen for each digest
    unhashed: Vec<KnownFile>,           // not needed yet; sorted by name
}

struct KnownFile {
    path: PathBuf,                      // where the file is, or will be, in the destination
    contents_at: PathBuf,               // where to read its bytes: itself, or its source in a dry run
}
```

A typical month folder's index after a few imports (a library index looks the same, with paths from every folder). Most sizes hold a single unhashed file, and only colliding sizes have been hashed:

```
2024/07  by_size:
  3_481_220 → unhashed [IMG_0001.jpg]
  2_907_115 → unhashed [IMG_0002.jpg]
  1_204_998 → hashed   {9f2c…: IMG_0003.jpg, 41ab…: IMG_0003_1.jpg}
```

### Interface types

```rust
pub enum Check {                        // ContentIndex::check result
    Duplicate(PathBuf),                 // the existing file with the same content
    Unique(Option<Digest>),             // Some only if a size collision forced hashing
}

pub enum Contents {                     // ContentIndex::add argument
    Hashed(Digest),                     // real copies: hashed while copying
    Unhashed(PathBuf),                  // dry runs: bytes readable here when needed
}
```

`Option<Digest>` in `Check::Unique` decides how the file is copied. `Some` means `fs::copy` plus the known digest. `None` means `copy_and_hash_atomically`, which reads the file once.

### Value types

| Type | Shape | Role |
|---|---|---|
| `Digest` | `[u8; 32]` | SHA-256 of a file's contents; a newtype, so it can't be confused with other bytes |
| `FileStamp` | `{ modified_at: SystemTime, size_bytes: u64 }` | Taken before a hash or copy; compared afterwards to reject a source that changed |
| `CaptureDate` | `{ date: NaiveDate, source: DateSource }` | Picks the `yyyy/mm` folder |
| `DateSource` | `Embedded \| FileCreated \| FileModified` | Which timestamp was used; shown in every output line |
| `Event` | `Copied \| Duplicate \| Failed` | One per source file (or walk error), sent to the caller |
| `Summary` | `{ copied, duplicates, failed }` | Run totals; `failed > 0` sets a non-zero exit code |
| `MediaExtension` | `&'static str` from the allowlist | A supported extension. It can only be built by looking it up in the allowlist, so an unsupported one cannot exist |
| `MediaSelection` | `All \| Only(BTreeSet<MediaExtension>)` | Which source files a run copies (`--only`); `only([])` is `All` |
| `DuplicateScope` | `Library \| DateFolder` | Which destination files a source file is compared against (`--local` picks `DateFolder`) |

## Duplicate detection

Two files can only have the same content if they have the same size. A size costs one `stat`, while a hash costs reading the whole file. Different photos rarely share an exact size: in a month folder of 1,000 photos spread over a few MB of possible sizes, the chance that even one pair matches is about 10%. So sizes are gathered up front and hashes are computed only when sizes collide, using the [content index](#content-index) above.

- **Scan.** By default, `ContentIndex::of_tree` walks the whole destination once, before the first copy, and puts every visible regular file in `unhashed` under its size. Hidden folders (such as `.Trash`) and the source, if it lives inside the destination, are skipped. With `--local`, `ContentIndex::of_folder` lists just a target folder the first time a run targets it. Either way, nothing is read.
- **Check.** A file whose size has no group is unique, with no hashing. Otherwise, the group's unhashed files are all hashed into `hashed`, then the incoming file is hashed and looked up.
- **Add.** A real copy is hashed while it is copied (`copy_and_hash_atomically`), so it goes straight into `hashed`. A file that was hashed during the check is copied with `fs::copy`, and its known digest is recorded.
- **Order.** Scanned files are sorted by name (the tree walk is depth-first in name order), and `hashed` keeps the first path for each digest. If the folder already contains identical files, the report is the same on every run.
- **Atomic hashing.** `SizeGroup::hash_all` reads every file before changing anything, so a failed read leaves the group as it was.

`ClaimedPaths` exists for dry runs, which reserve names without creating files. `is_free` checks both that set and the disk. The disk check also catches hidden files, which are never compared.

### Dry runs

A dry run must report duplicates and name clashes inside the batch without copying. It adds each unique file with `Contents::Unhashed(source_path)`: the file is recorded under its future destination name, but its bytes are read from the source if a later file of the same size forces a hash. A dry run and a real run therefore make the same decisions.

## `organize` flow

For each media file under the source that `Options::selection` selects (sorted, skipping hidden entries and the destination itself if it is inside the source):

1. **Date.** `DateReader` tries EXIF `DateTimeOriginal`/`CreateDate`, the CIFF capture time for `.crw` files, or the video `CreateDate`. If none is found, it uses the earliest available filesystem creation or modification time, preferring creation time when they match. Times with an offset or in UTC are converted to the configured zone. Naive EXIF times are the camera's clock reading and are used as is. The 1904 and 1970 epoch placeholders count as missing.
2. **Index.** Use the library index, or with `--local` the target folder's index, listing the folder on first use.
3. **Check.** As described above.
4. **Name.** The first free name among `IMG.jpg`, `IMG_1.jpg`, …
5. **Copy.** The copy is staged in the target folder and given the source's timestamps. The source stamp and the copy's size are checked, then the copy is renamed into place without replacing anything.
6. **Add.** Record the new file so that later files in the run are checked against it.

## Key decisions

| Decision | Why | Cost |
|---|---|---|
| No persisted index; sizes first, hashes on demand | No stale caches, corrupt index files, migrations, or save cadence; every decision comes from the bytes on disk; a new import reads almost nothing already in the library | Re-importing photos you already have reads each duplicate and its match, roughly 2× the I/O a hash cache would need. This is rare, so it was accepted |
| Deduplicate across the whole library by default | The same photo can get two different dates (an edited copy, a file whose only date is a file time, a different `--timezone`), and only a library-wide check catches it. Listing sizes costs one `stat` per library file, and size groups that span the library still hash only on a collision | Every run lists the whole library. `--local` lists only target months, for very large libraries or slow storage, at the cost of copying a photo again when it is filed under another month |
| Copy, never move | The source stays an untouched backup until the user deletes it | Needs twice the disk space during import |
| Fixed default zone (`America/Los_Angeles`) | Results are reproducible; the user picks it once per library | A user in another zone must pass `--timezone` every run |
| `--only` filters the source, not the duplicate check | The same bytes can sit under different extensions (`.jpg`/`.jpeg`, `.heic`/`.heif`, `.mov`/`.mp4`), so a selected file is still compared against every file in its folder. Cross-type size collisions are rare, so this costs almost nothing | None in practice |
| Exact extension matching for `--only` | `jpg` selecting `jpeg` too would be a hidden rule that users would have to learn | Users list each spelling they want |
| A small CIFF reader instead of a RAW crate | `nom-exif` cannot read CRW, and the crates that can (such as `rawler`) decode whole images and pull in large dependency trees. Only the capture-time record is needed, and the format is fixed: Canon stopped using it in 2004 | About 200 lines to maintain. Every offset is bounds-checked and nesting depth is capped. A malformed file falls back to file times |
| Single-threaded | The work is bound by disk I/O; output order is simple and deterministic | Hashing does not use multiple cores on fast SSDs |

An earlier version kept a `.sha256.json` per folder, keyed by filename and reused when size and mtime matched. It was removed because the cache only paid off on re-imports. Meanwhile, it made the first run over an existing library hash every file in each folder it touched, and it missed edits that kept size and mtime. Old index files are hidden and therefore ignored.

## Canon CRW dates

CRW files use CIFF, not TIFF. The file starts with a 26-byte header (byte order `II`/`MM`, header length, `HEAPCCDR` signature). A *heap* follows and runs to the end of the file. A heap's last four bytes give the offset of its record table: a `u16` count, then 10-byte records (`u16` type, `u32` length, `u32` offset). Records with data type `0x2800` or `0x3000` are nested heaps. `ciff::captured_time` walks the tables depth-first until it finds record `0x180e`. Real cameras put that record in the `ImageProps` heap. Its first `u32` is the camera clock as seconds since 1970, either stored in the heap or inline in the record (storage bits `0x4000`). It records no zone, so, like a naive EXIF time, it is used as is. A zero value counts as missing. Only the record tables are read, never the image data.

## Failure handling

- **Per-file errors** (unreadable file, source changed during copy, unreadable destination folder or library entry) become `Event::Failed`. An unreadable library entry is left out of the index, so the worst case is an extra copy, never a lost one. The run continues, and the command exits non-zero at the end.
- **Fatal errors** (source is not a directory, destination cannot be created) abort before any work starts.
- **Crash mid-run:** every published copy is complete, and the next run simply sees it on disk. Staged temp files are hidden and ignored, so the worst case is leftover clutter.
- **Two concurrent runs on one library:** `persist_noclobber` still prevents overwrites. Each run can miss the other's new files, so the same photo may be copied twice under different names.

## Testing

Pure logic (date selection, placeholder filtering, candidate names, extension parsing and selection, CIFF parsing of synthetic files, including malformed ones) and `ContentIndex` (lazy hashing, first-name ordering, failed reads, folder and tree scans) have unit tests in their modules. Filesystem behavior (dedup in both scopes, a source inside the destination, name reservation, suffixing, dry-run parity, `--only` filtering, CRW dating, ignoring old index files, timestamp carry-over, refusing changed sources) is tested against `tempfile` directories. No test touches real user data.

## Formal specification

[spec/](spec/README.md) is a Lean 4 model of this design with machine-checked proofs (`cd spec && lake build`). It proves the following, assuming that equal size plus equal SHA-256 means equal contents:
- Lazy hashing gives exactly the same answers as comparing every file.
- `check` reads nothing when a file's size is new to the folder.
- A run never overwrites, removes, or duplicates a file, and every source's contents end up in their folder.
- A second run copies nothing.
- A dry run reports exactly the events of a real run and writes nothing.

The model describes `--local`, where each folder is deduplicated on its own; the default library-wide scope is covered by the Rust tests. The model also leaves out I/O errors, capture dates, and file system details, which the Rust tests cover. See the spec README for how the model maps to the code.

## Future work

- An optional persistent hash cache, if re-imports onto slow storage (a NAS or USB drive) turn out to hurt.
- Cleaning up stray staging files left by a crash.
